use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::OsString,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

use windows::{
    core::{w, BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, HWND, LPARAM},
        Storage::{
            FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
            Packaging::Appx::GetApplicationUserModelId,
        },
        System::Threading::{
            GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{
            EnumChildWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
        },
    },
};

use cloudwind_shelf_core::capture::{encode_rgba_to_png, CaptureImage};

use crate::SourceApp;

const CACHE_CAPACITY: usize = 24;

type AppKey = (PathBuf, Option<String>);
thread_local! {
    static CACHE: RefCell<VecDeque<(AppKey, SourceApp)>> = const { RefCell::new(VecDeque::new()) };
}

/// Pin the process while the event is live so a queued job cannot resolve a recycled PID.
#[derive(Debug, Clone)]
pub struct SourceProcess(Arc<OwnedHandle>);

impl PartialEq for SourceProcess {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SourceProcess {}

impl SourceProcess {
    pub(super) fn open(pid: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        Some(Self(Arc::new(unsafe {
            OwnedHandle::from_raw_handle(handle.0)
        })))
    }

    pub fn resolve(self) -> Option<SourceApp> {
        self.resolve_with_package_requirement(false)
    }

    pub(super) fn resolve_with_package_requirement(
        self,
        require_package: bool,
    ) -> Option<SourceApp> {
        let process = HANDLE(self.0.as_raw_handle());
        let path = process_path(process)?;
        let aumid = app_user_model_id(process);
        if require_package && aumid.is_none() {
            return None;
        }
        let key = (path, aumid);
        if let Some(hit) = CACHE.with_borrow_mut(|cache| {
            let index = cache.iter().position(|(identity, _)| identity == &key)?;
            let entry = cache.remove(index)?;
            let hit = entry.1.clone();
            cache.push_back(entry);
            Some(hit)
        }) {
            return Some(hit);
        }

        let (path, aumid) = (&key.0, key.1.as_deref());
        let stem = path.file_stem()?.to_str()?;
        // A generic Shell broker does not identify the packaged app.
        if aumid.is_none()
            && ["RuntimeBroker", "ApplicationFrameHost", "dllhost"]
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
        {
            return None;
        }
        let (package_name, image) = super::thumbs::source_artwork(path, aumid);
        let name = package_name
            .or_else(|| file_description(path))
            .unwrap_or_else(|| stem.to_owned());
        let icon_png = image.and_then(|image| {
            encode_rgba_to_png(&CaptureImage {
                width: image.width,
                height: image.height,
                rgba: image.rgba,
            })
            .ok()
        });
        let app = SourceApp { name, icon_png };
        CACHE.with_borrow_mut(|cache| {
            if cache.len() == CACHE_CAPACITY {
                cache.pop_front();
            }
            cache.push_back((key, app.clone()));
        });
        Some(app)
    }
}

pub(super) fn window_pid(hwnd: HWND) -> Option<u32> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

pub(super) fn foreground_source() -> Option<SourceProcess> {
    window_pid(unsafe { GetForegroundWindow() }).and_then(SourceProcess::open)
}

/// Older packaged windows can be embedded in an ApplicationFrameHost window.
pub(super) fn foreground_hosts_pid(foreground: HWND, pid: u32) -> bool {
    let mut class = [0; 32];
    let len = unsafe { GetClassNameW(foreground, &mut class) } as usize;
    if !class[..len]
        .iter()
        .copied()
        .eq("ApplicationFrameWindow".encode_utf16())
    {
        return false;
    }

    struct Search {
        pid: u32,
        found: bool,
    }

    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        let search = unsafe { &mut *(param.0 as *mut Search) };
        search.found = window_pid(hwnd) == Some(search.pid);
        BOOL::from(!search.found)
    }

    let mut search = Search { pid, found: false };
    // Enumeration is synchronous and the state is confined to this callback.
    let _ = unsafe {
        EnumChildWindows(
            Some(foreground),
            Some(visit),
            LPARAM((&mut search as *mut Search) as isize),
        )
    };
    search.found
}

pub(super) fn external_drag_source() -> Option<SourceProcess> {
    window_pid(unsafe { GetForegroundWindow() })
        .filter(|&pid| pid != unsafe { GetCurrentProcessId() })
        .and_then(SourceProcess::open)
}

fn process_path(process: HANDLE) -> Option<PathBuf> {
    fn query(process: HANDLE, buf: &mut [u16]) -> windows::core::Result<PathBuf> {
        let mut len = buf.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )?;
        }
        Ok(OsString::from_wide(&buf[..len as usize]).into())
    }

    query(process, &mut [0; 512])
        .or_else(|err| {
            if err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
                return Err(err);
            }
            query(process, &mut vec![0; 32_768])
        })
        .ok()
}

fn app_user_model_id(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let result =
        unsafe { GetApplicationUserModelId(process, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (result == ERROR_SUCCESS && len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

fn file_description(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let filename = PCWSTR(wide.as_ptr());
    let size = unsafe { GetFileVersionInfoSizeW(filename, None) };
    if size == 0 || size > 1024 * 1024 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(filename, None, size, data.as_mut_ptr().cast()) }.ok()?;

    let translations = version_value(&data, w!(r"\VarFileInfo\Translation"), 1).unwrap_or_default();
    translations
        .chunks_exact(4)
        .map(|pair| {
            (
                u16::from_le_bytes([pair[0], pair[1]]),
                u16::from_le_bytes([pair[2], pair[3]]),
            )
        })
        .chain([(0x0409, 1200), (0x0409, 1252)])
        .find_map(|(language, codepage)| {
            let key = format!(r"\StringFileInfo\{language:04x}{codepage:04x}\FileDescription");
            let wide: Vec<u16> = key.encode_utf16().chain([0]).collect();
            let bytes = version_value(&data, PCWSTR(wide.as_ptr()), 2)?;
            let chars: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|&c| c != 0)
                .collect();
            let name = String::from_utf16_lossy(&chars);
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        })
}

// VerQueryValueW returns a pointer into the input version resource.
fn version_value(data: &[u8], key: PCWSTR, unit_size: usize) -> Option<&[u8]> {
    let mut ptr = std::ptr::null_mut();
    let mut len = 0;
    unsafe { VerQueryValueW(data.as_ptr().cast(), key, &mut ptr, &mut len) }
        .as_bool()
        .then_some(())?;
    let start = (ptr as usize).checked_sub(data.as_ptr() as usize)?;
    let end = start.checked_add((len as usize).checked_mul(unit_size)?)?;
    data.get(start..end)
}
