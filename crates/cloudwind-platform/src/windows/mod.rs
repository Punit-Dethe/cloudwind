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

mod thumbs;

use std::{path::Path, sync::Arc};

use crate::{
    ClipboardSnapshot, DragOutcome, DragPayload, DropSink, Edge, HotkeySpec, Image, MonitorChoice,
    PlatformError, Result, ShelfWindowHandle, Size, SourceApp, StyleOpts,
};

pub(crate) struct DropGuardInner;
pub(crate) struct HotZoneInner;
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

pub(crate) fn register_global_hotkey(
    _spec: &HotkeySpec,
    _cb: Box<dyn Fn() + Send>,
) -> Result<HotkeyGuardInner> {
    todo("register_global_hotkey (WP-S1a)")
}

pub(crate) fn shell_thumbnail(path: &Path, max: u32) -> Result<Image> {
    thumbs::shell_thumbnail(path, max)
}

pub(crate) fn watch_clipboard(
    _cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
) -> Result<ClipGuardInner> {
    todo("watch_clipboard (WP-I)")
}

pub(crate) fn foreground_app() -> Option<SourceApp> {
    None
}
