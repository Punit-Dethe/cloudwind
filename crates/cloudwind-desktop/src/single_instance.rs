//! Single-instance guard and window activation for `cloudwind-desktop`.
//!
//! Uses a per-API-endpoint Windows named mutex so clicking "Open Cloudwind" or "Send…"
//! while the desktop app is already open brings the existing window to the front and
//! switches it to the requested page instead of opening a duplicate window.

/// Normalize a requested page argument into one of the active top-level pages.
/// Legacy `"devices"` requests route into `"settings"`, where Devices now lives.
pub fn normalize_page(page: &str) -> &'static str {
    match page.trim() {
        "send" => "send",
        "devices" | "settings" => "settings",
        _ => "library",
    }
}

pub fn page_to_code(page: &str) -> usize {
    match normalize_page(page) {
        "send" => 1,
        "settings" => 3,
        _ => 0,
    }
}

pub fn code_to_page(code: usize) -> &'static str {
    match code {
        1 => "send",
        2 | 3 => "settings",
        _ => "library",
    }
}

/// Derive a deterministic named-mutex identifier scoped to the target API endpoint
/// (so throwaway test agents on alternate ports do not collide with the main desktop app).
pub fn mutex_name_for_api(api_base: &str) -> String {
    let suffix: String = api_base
        .trim()
        .trim_end_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(64)
        .collect();
    if suffix.is_empty() {
        "Local\\CloudwindDesktopSingleInstance".to_string()
    } else {
        format!("Local\\CloudwindDesktopSingleInstance_{suffix}")
    }
}

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

/// Try to become the sole `cloudwind-desktop` instance for `api_base`.
/// If another instance is already running, bring its window to the front, ask it to
/// switch to `page`, and return `None`.
pub fn try_acquire_or_activate(api_base: &str, page: &str) -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        win::try_acquire_or_activate(api_base, page)
    }
    #[cfg(not(windows))]
    {
        let _ = (api_base, page);
        Some(SingleInstanceGuard {})
    }
}

#[cfg(windows)]
pub use win::install_activate_hook;

#[cfg(windows)]
mod win {
    use std::sync::{Arc, OnceLock};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM},
        System::Threading::CreateMutexW,
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                FindWindowW, IsIconic, PostMessageW, RegisterWindowMessageW, SetForegroundWindow,
                ShowWindow, WM_NCDESTROY, SW_RESTORE, SW_SHOW,
            },
        },
    };

    use super::{code_to_page, mutex_name_for_api, page_to_code, SingleInstanceGuard};

    const WINDOW_TITLE: &str = "Slipstream";
    const SUBCLASS_ID: usize = 0x4357_4432; // "CWD2"

    static ACTIVATE_MSG: OnceLock<u32> = OnceLock::new();
    static ON_ACTIVATE: OnceLock<Arc<dyn Fn(&'static str) + Send + Sync>> = OnceLock::new();

    fn activate_message_id() -> u32 {
        *ACTIVATE_MSG.get_or_init(|| {
            let name = wide("CloudwindDesktopActivateV1");
            unsafe { RegisterWindowMessageW(name.as_ptr()) }
        })
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn try_acquire_or_activate(api_base: &str, page: &str) -> Option<SingleInstanceGuard> {
        let name = wide(&mutex_name_for_api(api_base));
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if h.is_null() {
                return Some(SingleInstanceGuard {
                    handle: std::ptr::null_mut(),
                });
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                focus_existing_window(page);
                return None;
            }
            Some(SingleInstanceGuard { handle: h })
        }
    }

    fn focus_existing_window(page: &str) {
        let title = wide(WINDOW_TITLE);
        let msg = activate_message_id();
        let code = page_to_code(page);
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
                if msg != 0 {
                    let _ = PostMessageW(hwnd, msg, code, 0);
                }
            }
        }
    }

    /// Subclass `hwnd` so secondary launches can switch the active page and bring us forward.
    pub fn install_activate_hook(hwnd: isize, on_page: impl Fn(&'static str) + Send + Sync + 'static) {
        let _ = activate_message_id();
        let _ = ON_ACTIVATE.set(Arc::new(on_page));
        unsafe {
            let _ = SetWindowSubclass(hwnd as HWND, Some(activate_subclass_proc), SUBCLASS_ID, 0);
        }
    }

    unsafe extern "system" fn activate_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass_id: usize,
        _ref_data: usize,
    ) -> LRESULT {
        let activate_msg = activate_message_id();
        if activate_msg != 0 && msg == activate_msg {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
            if let Some(cb) = ON_ACTIVATE.get() {
                cb(code_to_page(wparam));
            }
            return 0;
        }
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(activate_subclass_proc), subclass_id);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_code_roundtrips_and_defaults_to_library() {
        for page in ["library", "send", "settings"] {
            assert_eq!(code_to_page(page_to_code(page)), page);
        }
        assert_eq!(normalize_page("devices"), "settings");
        assert_eq!(code_to_page(2), "settings");
        assert_eq!(normalize_page("unknown"), "library");
        assert_eq!(code_to_page(99), "library");
    }

    #[test]
    fn mutex_name_is_scoped_per_api_endpoint() {
        let a = mutex_name_for_api("http://127.0.0.1:47616");
        let b = mutex_name_for_api("http://127.0.0.1:47716/");
        let a2 = mutex_name_for_api("http://127.0.0.1:47616/");
        assert_eq!(a, a2);
        assert_ne!(a, b);
        assert!(a.starts_with("Local\\CloudwindDesktopSingleInstance_"));
    }
}
