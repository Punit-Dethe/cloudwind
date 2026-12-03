use std::{os::windows::ffi::OsStrExt, path::PathBuf, thread, time::Duration};

use windows::{
    core::w,
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT},
            Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY},
        },
        UI::{
            Shell::DROPFILES,
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
            },
        },
    },
};

use super::clipboard::note_self_written;
use super::ole::{last_error, os_error};
use crate::{PlatformError, Result};

pub(crate) fn set_clipboard_text(text: &str) -> Result<()> {
    write_formats([(CF_UNICODETEXT.0.into(), text_bytes(text)?)])
}

pub(crate) fn set_clipboard_files(paths: &[PathBuf]) -> Result<()> {
    let files = file_list(paths)?;
    let effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    if effect == 0 {
        return Err(last_error("RegisterClipboardFormatW"));
    }
    write_formats([
        (CF_HDROP.0.into(), files),
        (effect, DROPEFFECT_COPY.0.to_le_bytes().to_vec()),
    ])
}

fn text_bytes(text: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    append_wide(&mut bytes, text.encode_utf16())?;
    Ok(bytes)
}

fn file_list(paths: &[PathBuf]) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "clipboard file list is empty".into(),
        ));
    }
    // DROPFILES contains five DWORDs. The file list starts at pFiles, with fWide set.
    let header_size = size_of::<DROPFILES>();
    let mut bytes = vec![0; header_size];
    bytes[..4].copy_from_slice(&(header_size as u32).to_le_bytes());
    bytes[16] = 1;
    for path in paths {
        let absolute = std::path::absolute(path)?;
        append_wide(&mut bytes, absolute.as_os_str().encode_wide())?;
    }
    bytes.extend([0, 0]);
    Ok(bytes)
}

fn append_wide(bytes: &mut Vec<u8>, wide: impl Iterator<Item = u16>) -> Result<()> {
    for unit in wide {
        if unit == 0 {
            return Err(PlatformError::InvalidArgument(
                "clipboard content contains a NUL".into(),
            ));
        }
        bytes.extend(unit.to_le_bytes());
    }
    bytes.extend([0, 0]);
    Ok(())
}

struct GlobalMemory(HGLOBAL);

impl GlobalMemory {
    fn new(bytes: &[u8]) -> Result<Self> {
        let memory = Self(
            unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) }
                .map_err(os_error("GlobalAlloc"))?,
        );
        let pointer = unsafe { GlobalLock(memory.0) };
        if pointer.is_null() {
            return Err(last_error("GlobalLock"));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast(), bytes.len());
            // A zero return can mean the final lock was released.
            let _ = GlobalUnlock(memory.0);
        }
        Ok(memory)
    }

    fn transfer(mut self, format: u32) -> Result<()> {
        unsafe { SetClipboardData(format, Some(HANDLE(self.0 .0))) }
            .map_err(os_error("SetClipboardData"))?;
        // Ownership of a successfully published handle passes to the system.
        self.0 = HGLOBAL::default();
        Ok(())
    }
}

impl Drop for GlobalMemory {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

struct ClipboardOwner(HWND);

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct OpenClipboardGuard;

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn write_formats<const N: usize>(formats: [(u32, Vec<u8>); N]) -> Result<()> {
    let formats = formats
        .into_iter()
        .map(|(id, bytes)| Ok((id, GlobalMemory::new(&bytes)?)))
        .collect::<Result<Vec<_>>>()?;
    // EmptyClipboard requires a real owner for SetClipboardData. Eager data survives it.
    let owner = ClipboardOwner(
        unsafe {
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
        .map_err(os_error("CreateWindowExW (clipboard owner)"))?,
    );
    let mut attempts = 0;
    let _open = loop {
        match unsafe { OpenClipboard(Some(owner.0)) } {
            Ok(()) => break OpenClipboardGuard,
            Err(err) if attempts == 4 => return Err(os_error("OpenClipboard")(err)),
            Err(_) => {
                attempts += 1;
                thread::sleep(Duration::from_millis(5));
            }
        }
    };
    unsafe { EmptyClipboard() }.map_err(os_error("EmptyClipboard"))?;
    for (id, memory) in formats {
        memory.transfer(id)?;
    }
    // Remember the sequence number of our own content so this process's clipboard watcher
    // skips it. WM_CLIPBOARDUPDATE is delivered asynchronously, typically after `owner` is
    // destroyed, so the watcher cannot rely on GetClipboardOwner.
    let open_seq = unsafe { GetClipboardSequenceNumber() };
    note_self_written(open_seq);
    drop(_open);
    // Closing synthesizes formats (CF_TEXT, CF_OEMTEXT, CF_LOCALE for text) and advances the
    // counter by a few steps; the watcher sees that final value.
    let closed_seq = unsafe { GetClipboardSequenceNumber() };
    if is_own_close_step(open_seq, closed_seq) {
        note_self_written(closed_seq);
    }
    Ok(())
}

/// Whether `closed` is within the few counter steps `CloseClipboard` adds after our write
/// (measured: +3 for text, +0 for file lists). A bigger jump means another process wrote in the
/// moment after we closed; that update must not be suppressed.
fn is_own_close_step(open: u32, closed: u32) -> bool {
    open != 0 && closed.wrapping_sub(open) <= 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    #[test]
    fn close_step_bound() {
        assert!(is_own_close_step(10, 10));
        assert!(is_own_close_step(10, 13));
        assert!(is_own_close_step(u32::MAX - 1, 1));
        assert!(!is_own_close_step(10, 40));
        assert!(!is_own_close_step(0, 3));
    }

    #[test]
    fn unicode_text_and_file_list_use_native_formats() {
        assert_eq!(text_bytes("A☁").unwrap(), [65, 0, 1, 38, 0, 0]);
        assert!(text_bytes("a\0b").is_err());
        assert!(file_list(&[]).is_err());
        let paths = [
            PathBuf::from("C:\\one space.txt"),
            PathBuf::from("C:\\二.txt"),
        ];
        let bytes = file_list(&paths).unwrap();
        assert!(bytes.ends_with(&[0, 0, 0, 0]));
        let memory = GlobalMemory::new(&bytes).unwrap();
        let drop = HDROP(memory.0 .0);
        assert_eq!(unsafe { DragQueryFileW(drop, u32::MAX, None) }, 2);
        let mut name = [0u16; 100];
        for (index, path) in paths.iter().enumerate() {
            let len = unsafe { DragQueryFileW(drop, index as u32, Some(&mut name)) };
            assert_eq!(
                String::from_utf16_lossy(&name[..len as usize]),
                path.to_string_lossy()
            );
        }
    }
}
