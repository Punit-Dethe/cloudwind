//! Windows clipboard listener (WP-I, `SHELF_PLAN.md` sections 6 & 9).
//!
//! Spawns a dedicated thread owning a hidden message-only window (`HWND_MESSAGE`) registered via
//! `AddClipboardFormatListener`. On `WM_CLIPBOARDUPDATE`:
//! 1. Ignores self-originated updates so copying from the shelf does not re-capture itself. The
//!    primary check is the clipboard sequence number: `clipboard_write.rs` records the sequence
//!    number its own writes produced (`note_self_written`) and the watcher skips updates whose
//!    sequence number is in that set. `WM_CLIPBOARDUPDATE` arrives asynchronously, usually after
//!    the writer's temporary owner window was destroyed, so the owner check (`GetClipboardOwner`
//!    PID == `GetCurrentProcessId`) alone is not reliable; it is kept as a second signal.
//! 2. Resolves `source` from the clipboard owner process first (accurately identifying background /
//!    tray / UWP clipboard producers such as password managers), falling back to `foreground_app()`.
//! 3. Opens the clipboard with retry backoff if another process temporarily holds it.
//! 4. Checks Windows privacy exclusion formats BEFORE reading any content:
//!    - `ExcludeClipboardContentFromMonitorProcessing` (presence => excluded)
//!    - `Clipboard Viewer Ignore` (presence => excluded)
//!    - `CanIncludeInClipboardHistory` (DWORD == 0 => excluded; DWORD != 0 => explicitly allowed)
//!    - `CanUploadToCloudClipboard` (DWORD == 0 => hint only: Cloudwind never uploads clipboard
//!      items to any cloud; when `CanIncludeInClipboardHistory` is absent we conservatively treat
//!      `CanUploadToCloudClipboard = 0` as a sensitivity hint and exclude, whereas an explicit
//!      `CanIncludeInClipboardHistory != 0` permits local capture).
//!
//!    When excluded, NO content format is read and `ClipboardSnapshot { excluded: true, source, .. }`
//!    is emitted immediately.
//! 5. Otherwise reads `CF_HDROP`, `CF_UNICODETEXT`, raw `"HTML Format"`, and image data (preferring
//!    the registered `"PNG"` format, then `CF_DIBV5`, then `CF_DIB`, decoded to RGBA8 with strict
//!    byte and pixel caps).
//! 6. Closes the clipboard before invoking the user callback so other applications are never blocked.
//!
//! Privacy: clipboard text/HTML is never logged.

use std::{
    ffi::OsString,
    io::Cursor,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{mpsc, Mutex, OnceLock},
    thread::{self, JoinHandle},
    time::Duration,
};

use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_CLASS_ALREADY_EXISTS, HGLOBAL, HWND, LPARAM, LRESULT,
            WPARAM,
        },
        Graphics::Gdi::{BI_BITFIELDS, BI_RGB},
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
                GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, RemoveClipboardFormatListener,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
            Threading::{
                GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW,
                PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
        UI::{
            Shell::{DragQueryFileW, HDROP},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
                GetWindowLongPtrW, GetWindowThreadProcessId, PostMessageW, PostQuitMessage,
                RegisterClassExW, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA,
                HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE,
                WM_CLOSE, WM_DESTROY, WNDCLASSEXW,
            },
        },
    },
};

use super::ole::{ffi, os_error};
use crate::{ClipboardSnapshot, Image, PlatformError, Result, SourceApp};

const CLASS_NAME: PCWSTR = w!("CloudwindClipboardListener");
const WM_STOP: u32 = WM_APP + 1;

/// Retry policy when `OpenClipboard` fails because another process holds the clipboard.
const OPEN_CLIPBOARD_ATTEMPTS: u64 = 10;

/// Platform-layer memory caps (protect against OOM / decompression bombs before `capture.rs`
/// applies its user-configurable policy limits).
const MAX_TEXT_RAW_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTML_RAW_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_IMAGE_RAW_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: usize = 25_000_000;
const MAX_CLIPBOARD_FILES: usize = 4096;

static CLASS_REGISTERED: OnceLock<std::result::Result<(), i64>> = OnceLock::new();

/// Clipboard sequence numbers produced by this process's own clipboard writes.
static SELF_WRITTEN: Mutex<SelfWritten> = Mutex::new(SelfWritten::new());

/// A small ring of recent self-written clipboard sequence numbers (0 is never stored).
pub(crate) struct SelfWritten {
    seqs: [u32; 16],
    next: usize,
}

impl SelfWritten {
    pub(crate) const fn new() -> Self {
        Self {
            seqs: [0; 16],
            next: 0,
        }
    }

    pub(crate) fn note(&mut self, seq: u32) {
        if seq == 0 || self.contains(seq) {
            return;
        }
        self.seqs[self.next] = seq;
        self.next = (self.next + 1) % self.seqs.len();
    }

    pub(crate) fn contains(&self, seq: u32) -> bool {
        seq != 0 && self.seqs.contains(&seq)
    }
}

/// Record that this process wrote the clipboard content with sequence number `seq`, so the
/// watcher ignores the matching `WM_CLIPBOARDUPDATE` even when it is delivered late.
pub(crate) fn note_self_written(seq: u32) {
    SELF_WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note(seq);
}

fn is_self_written(seq: u32) -> bool {
    SELF_WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(seq)
}

pub(crate) struct ClipGuardInner {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ClipGuardInner {
    fn drop(&mut self) {
        let hwnd = HWND(self.hwnd as _);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_STOP, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

/// Start listening for Windows clipboard updates on a dedicated thread with a hidden message-only
/// window. Dropping the returned guard removes the clipboard listener and terminates the thread.
pub(crate) fn watch_clipboard(
    cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
) -> Result<ClipGuardInner> {
    let (tx, rx) = mpsc::sync_channel::<Result<isize>>(1);
    let handle = thread::Builder::new()
        .name("cloudwind-clipboard".into())
        .spawn(move || watcher_thread(cb, tx))
        .map_err(PlatformError::Io)?;

    match rx.recv() {
        Ok(Ok(hwnd)) => Ok(ClipGuardInner {
            hwnd,
            thread: Some(handle),
        }),
        Ok(Err(err)) => {
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            let _ = handle.join();
            Err(PlatformError::Os {
                op: "watch_clipboard (watcher startup)",
                code: 0,
            })
        }
    }
}

struct ClipboardFormats {
    exclude_monitor: u32,
    can_include_history: u32,
    can_upload_cloud: u32,
    viewer_ignore: u32,
    html: u32,
    png: u32,
}

impl ClipboardFormats {
    fn register() -> Self {
        unsafe {
            Self {
                exclude_monitor: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                can_upload_cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                viewer_ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                html: RegisterClipboardFormatW(w!("HTML Format")),
                png: RegisterClipboardFormatW(w!("PNG")),
            }
        }
    }
}

struct WatcherState {
    cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
    formats: ClipboardFormats,
    current_pid: u32,
    last_sequence: Option<u32>,
    listener_added: bool,
}

fn ensure_window_class() -> Result<()> {
    let res = CLASS_REGISTERED.get_or_init(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(i64::from(err.0));
            }
        }
        Ok(())
    });
    res.map_err(|code| PlatformError::Os {
        op: "RegisterClassExW (clipboard)",
        code,
    })
}

fn watcher_thread(
    cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
    startup: mpsc::SyncSender<Result<isize>>,
) {
    if let Err(err) = ensure_window_class() {
        let _ = startup.send(Err(err));
        return;
    }

    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            let _ = startup.send(Err(os_error("CreateWindowExW (clipboard)")(err)));
            return;
        }
    };

    let mut state = Box::new(WatcherState {
        cb,
        formats: ClipboardFormats::register(),
        current_pid: unsafe { GetCurrentProcessId() },
        last_sequence: None,
        listener_added: false,
    });

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw mut *state) as isize);
    }

    if let Err(err) = unsafe { AddClipboardFormatListener(hwnd) } {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let _ = startup.send(Err(os_error("AddClipboardFormatListener")(err)));
        return;
    }
    state.listener_added = true;

    let _ = startup.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if ret <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Defensive cleanup if the loop exited without WM_STOP/WM_DESTROY.
    if state.listener_added {
        state.listener_added = false;
        unsafe {
            let _ = RemoveClipboardFormatListener(hwnd);
        }
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            ffi(
                || (),
                || {
                    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WatcherState;
                    if !ptr.is_null() {
                        let state = unsafe { &mut *ptr };
                        handle_clipboard_update(hwnd, state);
                    }
                },
            );
            LRESULT(0)
        }
        WM_STOP | WM_CLOSE => {
            ffi(
                || (),
                || {
                    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WatcherState;
                    if !ptr.is_null() {
                        let state = unsafe { &mut *ptr };
                        if state.listener_added {
                            state.listener_added = false;
                            let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
                        }
                    }
                    let _ = unsafe { DestroyWindow(hwnd) };
                },
            );
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle_clipboard_update(hwnd: HWND, state: &mut WatcherState) {
    // 1. Ignore self-originated updates: a sequence number our own writer recorded, or (second
    //    signal) a clipboard owner window that belongs to this process.
    let owner_pid = clipboard_owner_pid();
    let seq = unsafe { GetClipboardSequenceNumber() };
    if is_self_written(seq) || is_self_owned(owner_pid, state.current_pid) {
        if seq != 0 {
            state.last_sequence = Some(seq);
        }
        return;
    }

    // 2. Resolve source app: prefer the clipboard owner's process (works even when a background
    //    or tray process copies without taking foreground focus), falling back to foreground_app().
    let source = owner_pid
        .and_then(app_for_pid)
        .or_else(super::window::foreground_app);

    // 3. Open the clipboard with retry backoff in case the copying app still holds it briefly.
    let Some(open_guard) = open_clipboard_with_retry(hwnd) else {
        return;
    };

    let sequence = unsafe { GetClipboardSequenceNumber() };
    if sequence != 0 && (state.last_sequence == Some(sequence) || is_self_written(sequence)) {
        drop(open_guard);
        return;
    }
    if sequence != 0 {
        state.last_sequence = Some(sequence);
    }

    // 4. Privacy exclusions FIRST — never touch any content format if excluded.
    let signals = read_privacy_signals(&state.formats);
    if is_excluded_by_privacy(signals) {
        drop(open_guard);
        (state.cb)(ClipboardSnapshot {
            sequence,
            text: None,
            html: None,
            files: Vec::new(),
            image: None,
            source,
            excluded: true,
        });
        return;
    }

    // 5. Read clipboard content formats under strict size/pixel caps.
    let files = read_hdrop();
    let text = read_unicode_text();
    let html = if state.formats.html != 0 {
        read_html_format(state.formats.html)
    } else {
        None
    };
    let image = read_image(&state.formats);

    // Close the clipboard BEFORE running user callback so other apps are never blocked.
    drop(open_guard);

    (state.cb)(ClipboardSnapshot {
        sequence,
        text,
        html,
        files,
        image,
        source,
        excluded: false,
    });
}

fn clipboard_owner_pid() -> Option<u32> {
    let owner = unsafe { GetClipboardOwner() }.ok()?;
    if owner.0.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn app_for_pid(pid: u32) -> Option<SourceApp> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        ok.ok()?;
        let os = OsString::from_wide(&buf[..len as usize]);
        let name = Path::new(&os).file_stem()?.to_string_lossy().into_owned();
        if name.is_empty() {
            return None;
        }
        Some(SourceApp {
            name,
            icon_png: None,
        })
    }
}

struct ClipboardOpenGuard;

impl Drop for ClipboardOpenGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard_with_retry(hwnd: HWND) -> Option<ClipboardOpenGuard> {
    for attempt in 0..OPEN_CLIPBOARD_ATTEMPTS {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return Some(ClipboardOpenGuard);
        }
        thread::sleep(Duration::from_millis(10 + attempt * 5));
    }
    None
}

/// Pure helper: returns `true` when the clipboard owner PID matches our own process.
pub(crate) fn is_self_owned(owner_pid: Option<u32>, current_pid: u32) -> bool {
    owner_pid.is_some_and(|pid| pid != 0 && pid == current_pid)
}

/// Privacy format signals observed on the open clipboard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PrivacySignals {
    /// `ExcludeClipboardContentFromMonitorProcessing` is present.
    pub exclude_from_monitor: bool,
    /// `Clipboard Viewer Ignore` is present.
    pub viewer_ignore: bool,
    /// `CanIncludeInClipboardHistory` DWORD value when present.
    pub can_include_in_history: Option<u32>,
    /// `CanUploadToCloudClipboard` DWORD value when present.
    pub can_upload_to_cloud: Option<u32>,
}

/// Pure privacy-exclusion rule:
/// - `ExcludeClipboardContentFromMonitorProcessing` present => excluded.
/// - `Clipboard Viewer Ignore` present => excluded.
/// - `CanIncludeInClipboardHistory` present => excluded iff value == 0 (if non-zero, local history
///   is explicitly allowed, overriding `CanUploadToCloudClipboard = 0` since Cloudwind is strictly
///   local and never uploads clipboard contents).
/// - `CanUploadToCloudClipboard` == 0 (with `CanIncludeInClipboardHistory` absent) => treated
///   conservatively as a sensitivity hint => excluded.
pub(crate) fn is_excluded_by_privacy(signals: PrivacySignals) -> bool {
    if signals.exclude_from_monitor || signals.viewer_ignore {
        return true;
    }
    if let Some(val) = signals.can_include_in_history {
        return val == 0;
    }
    matches!(signals.can_upload_to_cloud, Some(0))
}

fn read_privacy_signals(formats: &ClipboardFormats) -> PrivacySignals {
    let available = |fmt: u32| fmt != 0 && unsafe { IsClipboardFormatAvailable(fmt) }.is_ok();
    let exclude_from_monitor = available(formats.exclude_monitor);
    let viewer_ignore = available(formats.viewer_ignore);
    if exclude_from_monitor || viewer_ignore {
        return PrivacySignals {
            exclude_from_monitor,
            viewer_ignore,
            ..Default::default()
        };
    }
    let can_include_in_history = if available(formats.can_include_history) {
        // Fail closed (0) if the format is registered but unreadable.
        Some(read_privacy_dword(formats.can_include_history).unwrap_or(0))
    } else {
        None
    };
    let can_upload_to_cloud = if available(formats.can_upload_cloud) {
        Some(read_privacy_dword(formats.can_upload_cloud).unwrap_or(0))
    } else {
        None
    };
    PrivacySignals {
        exclude_from_monitor,
        viewer_ignore,
        can_include_in_history,
        can_upload_to_cloud,
    }
}

fn read_privacy_dword(format: u32) -> Option<u32> {
    read_clipboard_bytes(format, 64, parse_privacy_dword)
}

fn parse_privacy_dword(bytes: &[u8]) -> Option<u32> {
    if bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else if !bytes.is_empty() {
        Some(u32::from(bytes.iter().any(|&b| b != 0)))
    } else {
        None
    }
}

fn read_clipboard_bytes<T>(format: u32, max_bytes: usize, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    if handle.0.is_null() {
        return None;
    }
    let hglobal = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(hglobal) };
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) }.cast::<u8>();
    if ptr.is_null() {
        return None;
    }
    let result = f(unsafe { std::slice::from_raw_parts(ptr, size) });
    let _ = unsafe { GlobalUnlock(hglobal) };
    result
}

fn read_unicode_text() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)) }.is_err() {
        return None;
    }
    read_clipboard_bytes(u32::from(CF_UNICODETEXT.0), MAX_TEXT_RAW_BYTES, parse_unicode_text)
}

fn parse_unicode_text(bytes: &[u8]) -> Option<String> {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn read_html_format(format: u32) -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(format) }.is_err() {
        return None;
    }
    read_clipboard_bytes(format, MAX_HTML_RAW_BYTES, parse_utf8_nul)
}

fn parse_utf8_nul(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

fn read_hdrop() -> Vec<PathBuf> {
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err() {
        return Vec::new();
    }
    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return Vec::new();
    };
    if handle.0.is_null() {
        return Vec::new();
    }
    let hdrop = HDROP(handle.0);
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) } as usize;
    let take = count.min(MAX_CLIPBOARD_FILES);
    let mut paths = Vec::with_capacity(take);
    for i in 0..take {
        let len = unsafe { DragQueryFileW(hdrop, i as u32, None) } as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len + 1];
        let copied = unsafe { DragQueryFileW(hdrop, i as u32, Some(&mut buf)) } as usize;
        if copied > 0 {
            paths.push(PathBuf::from(OsString::from_wide(&buf[..copied])));
        }
    }
    paths
}

fn read_image(formats: &ClipboardFormats) -> Option<Image> {
    // 1. Prefer registered "PNG" format (preserves lossless alpha cleanly).
    if formats.png != 0 && unsafe { IsClipboardFormatAvailable(formats.png) }.is_ok() {
        if let Some(img) = read_clipboard_bytes(formats.png, MAX_IMAGE_RAW_BYTES, decode_png) {
            return Some(img);
        }
    }
    // 2. Fall back to CF_DIBV5 (retains alpha bitmasks).
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_DIBV5.0)) }.is_ok() {
        if let Some(img) =
            read_clipboard_bytes(u32::from(CF_DIBV5.0), MAX_IMAGE_RAW_BYTES, decode_dib)
        {
            return Some(img);
        }
    }
    // 3. Fall back to CF_DIB.
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_DIB.0)) }.is_ok() {
        if let Some(img) =
            read_clipboard_bytes(u32::from(CF_DIB.0), MAX_IMAGE_RAW_BYTES, decode_dib)
        {
            return Some(img);
        }
    }
    None
}

fn check_image_dims(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let pixels = (width as usize).checked_mul(height as usize)?;
    if pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    pixels.checked_mul(4)
}

/// Decode a PNG byte slice into an RGBA8 [`Image`], enforcing dimension and pixel caps before
/// allocating the frame buffer.
pub(crate) fn decode_png(bytes: &[u8]) -> Option<Image> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    let rgba_len = check_image_dims(width, height)?;
    let out_buf_size = reader.output_buffer_size()?;
    if out_buf_size > rgba_len {
        return None;
    }
    let mut buf = vec![0u8; out_buf_size];
    let frame = reader.next_frame(&mut buf).ok()?;
    let data = &buf[..frame.buffer_size()];

    let rgba = match frame.color_type {
        png::ColorType::Rgba => {
            if data.len() != rgba_len {
                return None;
            }
            data.to_vec()
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(rgba_len);
            for px in data.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(rgba_len);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(rgba_len);
            for px in data.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };

    Image::new(width, height, rgba).ok()
}

/// Decode a Windows `CF_DIB` or `CF_DIBV5` buffer (`BITMAPINFOHEADER` / `BITMAPV4HEADER` /
/// `BITMAPV5HEADER` + optional masks/palette + pixel bits) into top-down RGBA8 [`Image`].
pub(crate) fn decode_dib(bytes: &[u8]) -> Option<Image> {
    if bytes.len() < 40 {
        return None;
    }
    let header_size = u32_le(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let raw_w = i32_le(bytes, 4)?;
    let raw_h = i32_le(bytes, 8)?;
    if raw_w <= 0 || raw_h == 0 || raw_h == i32::MIN {
        return None;
    }
    let width = raw_w as u32;
    let height = raw_h.unsigned_abs();
    let top_down = raw_h < 0;
    let rgba_len = check_image_dims(width, height)?;

    let planes = u16_le(bytes, 12)?;
    if planes != 1 {
        return None;
    }
    let bpp = u16_le(bytes, 14)?;
    let compression = u32_le(bytes, 16)?;
    let clr_used = u32_le(bytes, 32)? as usize;

    let mut offset = header_size;
    let (r_mask, g_mask, b_mask, a_mask, has_explicit_alpha) = if compression == BI_BITFIELDS.0 {
        if header_size >= 56 {
            let r = u32_le(bytes, 40)?;
            let g = u32_le(bytes, 44)?;
            let b = u32_le(bytes, 48)?;
            let a = u32_le(bytes, 52)?;
            (r, g, b, a, a != 0)
        } else if header_size >= 52 {
            let r = u32_le(bytes, 40)?;
            let g = u32_le(bytes, 44)?;
            let b = u32_le(bytes, 48)?;
            (r, g, b, 0, false)
        } else {
            // Plain 40-byte BITMAPINFOHEADER: 3 DWORD masks follow immediately.
            let r = u32_le(bytes, offset)?;
            let g = u32_le(bytes, offset + 4)?;
            let b = u32_le(bytes, offset + 8)?;
            offset = offset.checked_add(12)?;
            (r, g, b, 0, false)
        }
    } else if compression == BI_RGB.0 {
        if header_size >= 56 {
            let a = u32_le(bytes, 52)?;
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, a, a != 0)
        } else {
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000, false)
        }
    } else {
        return None;
    };

    // Color table (palette) offset for paletted formats or explicit biClrUsed.
    let palette_entries = if bpp <= 8 {
        if clr_used == 0 {
            1usize << bpp
        } else {
            clr_used.min(256)
        }
    } else {
        clr_used
    };
    let palette_bytes = palette_entries.checked_mul(4)?;
    let palette_end = offset.checked_add(palette_bytes)?;
    if palette_end > bytes.len() {
        return None;
    }
    let palette = &bytes[offset..palette_end];
    let pixel_data = &bytes[palette_end..];

    let row_bits = (width as usize).checked_mul(usize::from(bpp))?;
    let stride = row_bits.checked_add(31)? / 32 * 4;
    let required = stride.checked_mul(height as usize)?;
    if pixel_data.len() < required {
        return None;
    }

    let mut rgba = vec![0u8; rgba_len];
    let w = width as usize;
    let h = height as usize;

    match bpp {
        32 => {
            let mut any_alpha = false;
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w * 4];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                if compression == BI_RGB.0 {
                    for (src_px, dst_px) in row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        let a = if header_size >= 56 && !has_explicit_alpha {
                            255
                        } else {
                            if src_px[3] != 0 {
                                any_alpha = true;
                            }
                            src_px[3]
                        };
                        dst_px[0] = src_px[2];
                        dst_px[1] = src_px[1];
                        dst_px[2] = src_px[0];
                        dst_px[3] = a;
                    }
                } else {
                    for (src_px, dst_px) in row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        let val = u32::from_le_bytes([src_px[0], src_px[1], src_px[2], src_px[3]]);
                        dst_px[0] = extract_masked_channel(val, r_mask);
                        dst_px[1] = extract_masked_channel(val, g_mask);
                        dst_px[2] = extract_masked_channel(val, b_mask);
                        dst_px[3] = if a_mask != 0 {
                            let a = extract_masked_channel(val, a_mask);
                            if a != 0 {
                                any_alpha = true;
                            }
                            a
                        } else {
                            255
                        };
                    }
                }
            }
            // Many Windows apps (Paint, Snipping Tool, browsers) write 32-bpp DIBs with all alpha
            // bytes zeroed to mean opaque XRGB. Upgrade all-zero alpha to 255.
            if (compression == BI_RGB.0 && (header_size < 56 || has_explicit_alpha) && !any_alpha)
                || (compression == BI_BITFIELDS.0 && a_mask != 0 && !any_alpha)
            {
                for px in rgba.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
        24 => {
            if compression != BI_RGB.0 {
                return None;
            }
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w * 3];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                for (src_px, dst_px) in row.chunks_exact(3).zip(dst_row.chunks_exact_mut(4)) {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
            }
        }
        16 => {
            let (rm, gm, bm) = if compression == BI_BITFIELDS.0 {
                (r_mask, g_mask, b_mask)
            } else {
                // Default 16-bpp BI_RGB is 5-5-5.
                (0x7C00, 0x03E0, 0x001F)
            };
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w * 2];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                for (src_px, dst_px) in row.chunks_exact(2).zip(dst_row.chunks_exact_mut(4)) {
                    let val = u32::from(u16::from_le_bytes([src_px[0], src_px[1]]));
                    dst_px[0] = extract_masked_channel(val, rm);
                    dst_px[1] = extract_masked_channel(val, gm);
                    dst_px[2] = extract_masked_channel(val, bm);
                    dst_px[3] = 255;
                }
            }
        }
        8 => {
            if compression != BI_RGB.0 || palette.is_empty() {
                return None;
            }
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                for (&idx, dst_px) in row.iter().zip(dst_row.chunks_exact_mut(4)) {
                    let base = usize::from(idx) * 4;
                    if base + 3 >= palette.len() {
                        return None;
                    }
                    dst_px[0] = palette[base + 2];
                    dst_px[1] = palette[base + 1];
                    dst_px[2] = palette[base];
                    dst_px[3] = 255;
                }
            }
        }
        _ => return None,
    }

    Image::new(width, height, rgba).ok()
}

fn extract_masked_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let raw = u64::from((value & mask) >> shift);
    if bits == 8 {
        raw as u8
    } else {
        let max_val = (1u64 << bits) - 1;
        (raw * 255 + max_val / 2)
            .checked_div(max_val)
            .unwrap_or(0) as u8
    }
}

fn u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let s = bytes.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn i32_le(bytes: &[u8], off: usize) -> Option<i32> {
    let s = bytes.get(off..off + 4)?;
    Some(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    use super::super::ole::last_error;
    use super::*;
    use std::sync::Mutex;
    use windows::Win32::{
        Foundation::HANDLE,
        System::{
            DataExchange::{EmptyClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GMEM_MOVEABLE, GMEM_ZEROINIT},
        },
        UI::Shell::DROPFILES,
    };

    // Serialize ignored tests that touch the real Windows clipboard.
    static CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn encode_test_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(rgba).unwrap();
        }
        out
    }

    fn make_dib_32(w: i32, h: i32, bgra_rows: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; 40];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes());
        buf[4..8].copy_from_slice(&w.to_le_bytes());
        buf[8..12].copy_from_slice(&h.to_le_bytes());
        buf[12..14].copy_from_slice(&1u16.to_le_bytes());
        buf[14..16].copy_from_slice(&32u16.to_le_bytes());
        buf[16..20].copy_from_slice(&BI_RGB.0.to_le_bytes());
        buf.extend_from_slice(bgra_rows);
        buf
    }

    // ---- Pure unit tests (run during normal `cargo test --workspace`) ----

    #[test]
    fn privacy_exclusion_rules() {
        assert!(!is_excluded_by_privacy(PrivacySignals::default()));
        assert!(is_excluded_by_privacy(PrivacySignals {
            exclude_from_monitor: true,
            ..Default::default()
        }));
        assert!(is_excluded_by_privacy(PrivacySignals {
            viewer_ignore: true,
            ..Default::default()
        }));
        assert!(is_excluded_by_privacy(PrivacySignals {
            can_include_in_history: Some(0),
            ..Default::default()
        }));
        assert!(!is_excluded_by_privacy(PrivacySignals {
            can_include_in_history: Some(1),
            ..Default::default()
        }));
        // Cloud hint alone (history format absent) conservatively excludes.
        assert!(is_excluded_by_privacy(PrivacySignals {
            can_upload_to_cloud: Some(0),
            ..Default::default()
        }));
        // Explicit CanIncludeInClipboardHistory = 1 overrides CanUploadToCloudClipboard = 0.
        assert!(!is_excluded_by_privacy(PrivacySignals {
            can_include_in_history: Some(1),
            can_upload_to_cloud: Some(0),
            ..Default::default()
        }));
        // Monitor exclusion still wins even if CanIncludeInClipboardHistory = 1.
        assert!(is_excluded_by_privacy(PrivacySignals {
            exclude_from_monitor: true,
            can_include_in_history: Some(1),
            ..Default::default()
        }));
    }

    #[test]
    fn self_written_ring_remembers_recent_sequences() {
        let mut ring = SelfWritten::new();
        ring.note(0);
        assert!(!ring.contains(0));
        for seq in 1..=16 {
            ring.note(seq);
        }
        assert!((1..=16).all(|seq| ring.contains(seq)));
        ring.note(16); // already present: nothing is evicted
        assert!(ring.contains(1));
        ring.note(17);
        assert!(!ring.contains(1), "the oldest entry is evicted");
        assert!(ring.contains(2) && ring.contains(17));
    }

    #[test]
    fn self_owned_detection() {
        assert!(is_self_owned(Some(1234), 1234));
        assert!(!is_self_owned(Some(5678), 1234));
        assert!(!is_self_owned(None, 1234));
        assert!(!is_self_owned(Some(0), 0));
    }

    #[test]
    fn parse_text_and_privacy_dword() {
        let wide: Vec<u8> = "Hi 雲\0ignored"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(parse_unicode_text(&wide).as_deref(), Some("Hi 雲"));
        assert_eq!(parse_utf8_nul(b"<html>ok</html>\0tail").as_deref(), Some("<html>ok</html>"));
        assert_eq!(parse_privacy_dword(&0u32.to_le_bytes()), Some(0));
        assert_eq!(parse_privacy_dword(&1u32.to_le_bytes()), Some(1));
        assert_eq!(parse_privacy_dword(&[0]), Some(0));
        assert_eq!(parse_privacy_dword(&[1]), Some(1));
        assert_eq!(parse_privacy_dword(&[]), None);
    }

    #[test]
    fn decode_png_roundtrip_and_invalid() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 128, // row 0
            0, 0, 255, 255, 255, 255, 0, 0, // row 1
        ];
        let bytes = encode_test_png(2, 2, &rgba);
        let img = decode_png(&bytes).unwrap();
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(img.rgba, rgba);
        assert!(decode_png(b"not a png").is_none());
    }

    #[test]
    fn decode_dib_32bpp_bottom_up_and_top_down_and_zero_alpha() {
        // Bottom-up 2x2 with all-zero alpha (standard Snipping Tool / Paint XRGB).
        // Row 0 in DIB is bottom row; Row 1 in DIB is top row.
        let bgra = vec![
            // bottom row: blue, white
            255, 0, 0, 0, 255, 255, 255, 0,
            // top row: red, green
            0, 0, 255, 0, 0, 255, 0, 0,
        ];
        let dib = make_dib_32(2, 2, &bgra);
        let img = decode_dib(&dib).unwrap();
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(
            img.rgba,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, // top row: red, green (alpha upgraded to 255)
                0, 0, 255, 255, 255, 255, 255, 255, // bottom row: blue, white
            ]
        );

        // Top-down with real alpha preserved.
        let bgra_alpha = vec![
            0, 0, 255, 100, 0, 255, 0, 200, // row 0
        ];
        let dib_td = make_dib_32(2, -1, &bgra_alpha);
        let img_td = decode_dib(&dib_td).unwrap();
        assert_eq!(img_td.rgba, vec![255, 0, 0, 100, 0, 255, 0, 200]);
    }

    #[test]
    fn decode_dib_24bpp_with_padding_and_malformed_rejected() {
        // 1x2 24-bpp bottom-up: each row is 3 bytes + 1 padding byte = 4 bytes stride.
        let mut buf = vec![0u8; 40];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes());
        buf[4..8].copy_from_slice(&1i32.to_le_bytes());
        buf[8..12].copy_from_slice(&2i32.to_le_bytes());
        buf[12..14].copy_from_slice(&1u16.to_le_bytes());
        buf[14..16].copy_from_slice(&24u16.to_le_bytes());
        buf[16..20].copy_from_slice(&BI_RGB.0.to_le_bytes());
        // bottom pixel: B=10, G=20, R=30 + pad
        buf.extend_from_slice(&[10, 20, 30, 0]);
        // top pixel: B=40, G=50, R=60 + pad
        buf.extend_from_slice(&[40, 50, 60, 0]);

        let img = decode_dib(&buf).unwrap();
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 2);
        assert_eq!(img.rgba, vec![60, 50, 40, 255, 30, 20, 10, 255]);

        // Truncated & oversized rejected safely.
        assert!(decode_dib(&buf[..30]).is_none());
        assert!(decode_dib(&buf[..44]).is_none());
        let mut huge = buf.clone();
        huge[4..8].copy_from_slice(&100_000i32.to_le_bytes());
        assert!(decode_dib(&huge).is_none());
    }

    #[test]
    fn decode_dib_v5_bitfields_and_8bpp_palette() {
        // BITMAPV5HEADER (124 bytes), 1x1 top-down, 32-bpp BI_BITFIELDS with RGBA masks.
        let mut v5 = vec![0u8; 124];
        v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5[4..8].copy_from_slice(&1i32.to_le_bytes());
        v5[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        v5[12..14].copy_from_slice(&1u16.to_le_bytes());
        v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5[16..20].copy_from_slice(&BI_BITFIELDS.0.to_le_bytes());
        v5[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        v5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        v5[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        v5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A
        // Pixel: A=0x80, R=0x11, G=0x22, B=0x33 -> 0x8011_2233
        v5.extend_from_slice(&0x8011_2233u32.to_le_bytes());
        let img = decode_dib(&v5).unwrap();
        assert_eq!(img.rgba, vec![0x11, 0x22, 0x33, 0x80]);

        // 8-bpp paletted 2x1 top-down (2 entries).
        let mut p8 = vec![0u8; 40];
        p8[0..4].copy_from_slice(&40u32.to_le_bytes());
        p8[4..8].copy_from_slice(&2i32.to_le_bytes());
        p8[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        p8[12..14].copy_from_slice(&1u16.to_le_bytes());
        p8[14..16].copy_from_slice(&8u16.to_le_bytes());
        p8[16..20].copy_from_slice(&BI_RGB.0.to_le_bytes());
        p8[32..36].copy_from_slice(&2u32.to_le_bytes()); // biClrUsed = 2
        // Palette: idx 0 = BGR(1,2,3), idx 1 = BGR(4,5,6)
        p8.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        // Pixel row (padded to 4 bytes): [0, 1, 0, 0]
        p8.extend_from_slice(&[0, 1, 0, 0]);
        let img8 = decode_dib(&p8).unwrap();
        assert_eq!(img8.rgba, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    // ---- Windows live clipboard integration tests (#[ignore] to avoid clobbering user clipboard) ----

    struct ClipboardBackup {
        saved_text: Option<String>,
    }

    impl ClipboardBackup {
        fn capture() -> Self {
            let saved_text = open_test_clipboard(None).and_then(|_g| read_unicode_text());
            Self { saved_text }
        }
    }

    impl Drop for ClipboardBackup {
        fn drop(&mut self) {
            if let Some(text) = &self.saved_text {
                let _ = set_clipboard_formats(None, &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(text))]);
            }
        }
    }

    fn open_test_clipboard(owner: Option<HWND>) -> Option<ClipboardOpenGuard> {
        for attempt in 0..20u64 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Some(ClipboardOpenGuard);
            }
            thread::sleep(Duration::from_millis(10 + attempt * 5));
        }
        None
    }

    fn encode_utf16_nul(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn encode_hdrop(paths: &[PathBuf]) -> Vec<u8> {
        use std::os::windows::ffi::OsStrExt;
        let header_size = size_of::<DROPFILES>();
        let mut bytes = vec![0u8; header_size];
        bytes[..4].copy_from_slice(&(header_size as u32).to_le_bytes());
        bytes[16] = 1; // fWide = TRUE
        for p in paths {
            for u in p.as_os_str().encode_wide() {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
            bytes.extend_from_slice(&[0, 0]);
        }
        bytes.extend_from_slice(&[0, 0]);
        bytes
    }

    fn set_clipboard_formats(owner: Option<HWND>, items: &[(u32, Vec<u8>)]) -> Result<()> {
        let _guard = open_test_clipboard(owner).ok_or_else(|| last_error("OpenClipboard (test)"))?;
        unsafe { EmptyClipboard() }.map_err(os_error("EmptyClipboard (test)"))?;
        for (format, data) in items {
            let hglobal = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len().max(1)) }
                .map_err(os_error("GlobalAlloc (test)"))?;
            let ptr = unsafe { GlobalLock(hglobal) }.cast::<u8>();
            if ptr.is_null() {
                return Err(last_error("GlobalLock (test)"));
            }
            if !data.is_empty() {
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
            }
            let _ = unsafe { GlobalUnlock(hglobal) };
            unsafe { SetClipboardData(*format, Some(HANDLE(hglobal.0))) }
                .map_err(os_error("SetClipboardData (test)"))?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_captures_text() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        let expected = "cloudwind-wp-i-text-test-42";
        set_clipboard_formats(
            None,
            &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(expected))],
        )
        .unwrap();

        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!snap.excluded);
        assert_eq!(snap.text.as_deref(), Some(expected));
        assert!(snap.sequence != 0);
        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_honors_exclude_from_monitor_without_reading_content() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        let exclude_fmt =
            unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        assert_ne!(exclude_fmt, 0);

        set_clipboard_formats(
            None,
            &[
                (
                    u32::from(CF_UNICODETEXT.0),
                    encode_utf16_nul("must-not-be-read"),
                ),
                (exclude_fmt, vec![1, 0, 0, 0]),
            ],
        )
        .unwrap();

        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(snap.excluded);
        assert!(snap.text.is_none());
        assert!(snap.html.is_none());
        assert!(snap.files.is_empty());
        assert!(snap.image.is_none());
        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_captures_hdrop_files() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        let paths = vec![
            PathBuf::from(r"C:\Windows\notepad.exe"),
            PathBuf::from(r"C:\Windows\win.ini"),
        ];
        set_clipboard_formats(None, &[(u32::from(CF_HDROP.0), encode_hdrop(&paths))]).unwrap();

        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!snap.excluded);
        assert_eq!(snap.files, paths);
        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_captures_png_and_dib_images() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        // 1. Registered "PNG" format (3x2).
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        assert_ne!(png_fmt, 0);
        let rgba_png = vec![200u8; 3 * 2 * 4];
        let png_bytes = encode_test_png(3, 2, &rgba_png);
        set_clipboard_formats(None, &[(png_fmt, png_bytes)]).unwrap();

        let snap_png = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let img_png = snap_png.image.expect("expected PNG image");
        assert_eq!((img_png.width, img_png.height), (3, 2));
        assert_eq!(img_png.rgba, rgba_png);

        // 2. CF_DIB format (4x3, 32-bpp).
        let bgra_dib = vec![0x33u8; 4 * 3 * 4];
        let dib_bytes = make_dib_32(4, 3, &bgra_dib);
        set_clipboard_formats(None, &[(u32::from(CF_DIB.0), dib_bytes)]).unwrap();

        let snap_dib = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let img_dib = snap_dib.image.expect("expected DIB image");
        assert_eq!((img_dib.width, img_dib.height), (4, 3));

        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_ignores_self_originated_updates() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        // Create a temporary message-only window owned by THIS process to act as clipboard owner.
        let self_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();

        set_clipboard_formats(
            Some(self_hwnd),
            &[(
                u32::from(CF_UNICODETEXT.0),
                encode_utf16_nul("self-originated-must-ignore"),
            )],
        )
        .unwrap();

        // Watcher must ignore the self-owned clipboard update.
        assert!(
            rx.recv_timeout(Duration::from_millis(350)).is_err(),
            "expected self-originated update to be ignored"
        );

        let _ = unsafe { DestroyWindow(self_hwnd) };

        // Prove the watcher is still active by posting an external (NULL-owner) update.
        let sentinel = "external-after-self-ignore";
        set_clipboard_formats(
            None,
            &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(sentinel))],
        )
        .unwrap();
        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(snap.text.as_deref(), Some(sentinel));

        drop(guard);
    }

    /// The shelf's "Copy" path (`set_clipboard_text` / `set_clipboard_files`) destroys its
    /// temporary owner window before the watcher sees `WM_CLIPBOARDUPDATE`; the recorded
    /// sequence number must still suppress the update.
    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_ignores_copy_from_shelf() {
        use super::super::clipboard_write::{set_clipboard_files, set_clipboard_text};

        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        const BUSY: &str = "external-keeps-watcher-busy";
        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            // Hold the watcher thread so the next update is handled only after the shelf
            // writer has already destroyed its temporary owner window (the real-world race).
            let busy = snap.text.as_deref() == Some(BUSY);
            let _ = tx.send(snap);
            if busy {
                thread::sleep(Duration::from_millis(400));
            }
        }))
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("from-shelf.txt");
        std::fs::write(&file, "x").unwrap();
        for round in 0..3 {
            set_clipboard_formats(
                None,
                &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(BUSY))],
            )
            .unwrap();
            let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(snap.text.as_deref(), Some(BUSY));
            if round == 2 {
                set_clipboard_files(std::slice::from_ref(&file)).unwrap();
            } else {
                set_clipboard_text(&format!("copied-from-shelf-{round}")).unwrap();
            }
            if let Ok(snap) = rx.recv_timeout(Duration::from_millis(800)) {
                panic!("copy from the shelf was captured (sequence {})", snap.sequence);
            }
        }

        let sentinel = "external-after-shelf-copy";
        set_clipboard_formats(
            None,
            &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(sentinel))],
        )
        .unwrap();
        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(snap.text.as_deref(), Some(sentinel));
        drop(guard);
    }
}
