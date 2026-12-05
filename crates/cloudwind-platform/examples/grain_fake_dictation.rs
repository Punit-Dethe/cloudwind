//! Manual Grain integration helper. Running it replaces the system clipboard.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::{
        core::{w, Error},
        Win32::{
            Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
            System::{
                Com::CoCreateGuid,
                DataExchange::{
                    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                    SetClipboardData,
                },
                Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
                Ole::CF_UNICODETEXT,
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
            },
        },
    };

    struct Owner(HWND);
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    struct Data(HGLOBAL);
    impl Data {
        fn new(bytes: &[u8]) -> windows::core::Result<Self> {
            let data = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }?);
            let ptr = unsafe { GlobalLock(data.0) };
            if ptr.is_null() {
                return Err(Error::from_thread());
            }
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                let _ = GlobalUnlock(data.0);
            }
            Ok(data)
        }

        fn publish(mut self, format: u32) -> windows::core::Result<()> {
            unsafe { SetClipboardData(format, Some(HANDLE(self.0 .0))) }?;
            self.0 = HGLOBAL::default();
            Ok(())
        }
    }
    impl Drop for Data {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                let _ = unsafe { GlobalFree(Some(self.0)) };
            }
        }
    }

    let text = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if text.trim().is_empty() {
        return Err("provide the dictation text as an argument".into());
    }
    let guid = unsafe { CoCreateGuid() }?;
    let id = format!("{guid:?}");
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let marker = serde_json::to_vec(&serde_json::json!({ "v": 1, "id": id, "ts": ts }))?;
    let marker_format = unsafe { RegisterClipboardFormatW(w!("Grain.Dictation.v1")) };
    if marker_format == 0 {
        return Err(Error::from_thread().into());
    }
    let wide = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let text = Data::new(&wide)?;
    let marker = Data::new(&marker)?;
    let owner = Owner(unsafe {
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
    }?);
    unsafe { OpenClipboard(Some(owner.0)) }?;
    let _clipboard = Clipboard;
    unsafe { EmptyClipboard() }?;
    text.publish(CF_UNICODETEXT.0.into())?;
    marker.publish(marker_format)?;
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This example requires Windows.");
}
