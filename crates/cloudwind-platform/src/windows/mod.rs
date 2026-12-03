//! Windows implementation. **WP-S1 owns this directory** and replaces these stubs with real Win32
//! calls (no-activate tool window, DWM backdrop, OLE drag and drop, hot zone, `RegisterHotKey`,
//! `IShellItemImageFactory`, `AddClipboardFormatListener`, foreground process lookup).
//!
//! Contract with `lib.rs`: provide the functions below with these exact signatures, and the four
//! guard types `DropGuardInner`, `HotZoneInner`, `HotkeyGuardInner`, `ClipGuardInner` whose `Drop`
//! impls unregister / destroy what they own. Keep decision logic in `crate::geometry` /
//! `crate::hotkey` (or new pure modules) so it stays testable off Windows.

// The guard types are not constructed until the real implementation lands.
#![allow(dead_code)]

use std::path::Path;

use crate::{
    ClipboardSnapshot, HotkeySpec, Image, MonitorChoice, PlatformError, Result, ShelfWindowHandle,
    Size, SourceApp, StyleOpts,
};

mod drag_out;
mod drop_target;
mod hot_zone;
mod ole;

pub(crate) use drag_out::start_drag;
pub(crate) use drop_target::{register_drop_target, DropGuardInner};
pub(crate) use hot_zone::{create_hot_zone, HotZoneInner};

pub(crate) struct HotkeyGuardInner;
pub(crate) struct ClipGuardInner;

fn todo<T>(what: &'static str) -> Result<T> {
    Err(PlatformError::NotImplemented(what))
}

pub(crate) fn apply_shelf_window_style(_h: &ShelfWindowHandle, _opts: StyleOpts) -> Result<()> {
    todo("apply_shelf_window_style (WP-S1a)")
}

pub(crate) fn place_top_center(
    _h: &ShelfWindowHandle,
    _size: Size,
    _monitor: MonitorChoice,
) -> Result<()> {
    todo("place_top_center (WP-S1a)")
}

pub(crate) fn register_global_hotkey(
    _spec: &HotkeySpec,
    _cb: Box<dyn Fn() + Send>,
) -> Result<HotkeyGuardInner> {
    todo("register_global_hotkey (WP-S1a)")
}

pub(crate) fn shell_thumbnail(_path: &Path, _max: u32) -> Result<Image> {
    todo("shell_thumbnail (WP-G)")
}

pub(crate) fn watch_clipboard(
    _cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
) -> Result<ClipGuardInner> {
    todo("watch_clipboard (WP-I)")
}

pub(crate) fn foreground_app() -> Option<SourceApp> {
    None
}
