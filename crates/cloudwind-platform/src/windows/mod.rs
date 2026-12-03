//! Windows implementation of the shelf platform contracts. Native registrations are
//! owned by their guards. Geometry and hotkey parsing are shared with the platform stubs.

// Some guard types are still stubs.
#![allow(dead_code)]

use std::path::Path;

use crate::{ClipboardSnapshot, Image, PlatformError, Result, ShelfWindowHandle};
use windows_sys::Win32::Foundation::{GetLastError, HWND};

mod clipboard_write;
mod hotkey;
mod monitor;
mod window;

pub(crate) use clipboard_write::{set_clipboard_files, set_clipboard_text};
pub(crate) use hotkey::{register_global_hotkey, HotkeyGuardInner};
pub(crate) use monitor::place_top_center;
pub(crate) use window::{apply_shelf_window_style, foreground_app};

mod drag_out;
mod drop_target;
mod hot_zone;
mod ole;

pub(crate) use drag_out::start_drag;
pub(crate) use drop_target::{register_drop_target, DropGuardInner};
pub(crate) use hot_zone::{create_hot_zone, HotZoneInner};

pub(crate) struct ClipGuardInner;

fn todo<T>(what: &'static str) -> Result<T> {
    Err(PlatformError::NotImplemented(what))
}

fn hwnd(h: &ShelfWindowHandle) -> Result<HWND> {
    h.hwnd()
        .map(|hwnd| hwnd as HWND)
        .ok_or_else(|| PlatformError::InvalidArgument("expected a Win32 window handle".into()))
}

fn last_error(op: &'static str) -> PlatformError {
    PlatformError::Os {
        op,
        code: unsafe { GetLastError() }.into(),
    }
}

// (drag, drop target and hot zone live in their own modules)

pub(crate) fn shell_thumbnail(_path: &Path, _max: u32) -> Result<Image> {
    todo("shell_thumbnail (WP-G)")
}

pub(crate) fn watch_clipboard(
    _cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
) -> Result<ClipGuardInner> {
    todo("watch_clipboard (WP-I)")
}
