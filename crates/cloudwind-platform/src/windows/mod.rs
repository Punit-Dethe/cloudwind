//! Windows implementation of the shelf platform contracts. Native registrations are
//! owned by their guards. Geometry and hotkey parsing are shared with the platform stubs.

// Some guard types are still stubs.
#![allow(dead_code)]

use std::{path::Path, sync::Arc};

use crate::{
    ClipboardSnapshot, DragOutcome, DragPayload, DropSink, Edge, Image, PlatformError, Result,
    ShelfWindowHandle,
};
use windows_sys::Win32::Foundation::{GetLastError, HWND};

mod hotkey;
mod monitor;
mod window;

pub(crate) use hotkey::{register_global_hotkey, HotkeyGuardInner};
pub(crate) use monitor::place_top_center;
pub(crate) use window::{apply_shelf_window_style, foreground_app};

pub(crate) struct DropGuardInner;
pub(crate) struct HotZoneInner;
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

pub(crate) fn start_drag(
    _h: &ShelfWindowHandle,
    _p: DragPayload,
    _preview: Option<Image>,
) -> Result<DragOutcome> {
    todo("start_drag (WP-S1b)")
}

pub(crate) fn register_drop_target(
    _h: &ShelfWindowHandle,
    _sink: Arc<dyn DropSink>,
) -> Result<DropGuardInner> {
    todo("register_drop_target (WP-S1c)")
}

pub(crate) fn create_hot_zone(
    _edge: Edge,
    _thickness_px: u32,
    _cb: Box<dyn Fn() + Send>,
) -> Result<HotZoneInner> {
    todo("create_hot_zone (WP-S1c)")
}

pub(crate) fn shell_thumbnail(_path: &Path, _max: u32) -> Result<Image> {
    todo("shell_thumbnail (WP-G)")
}

pub(crate) fn watch_clipboard(
    _cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
) -> Result<ClipGuardInner> {
    todo("watch_clipboard (WP-I)")
}
