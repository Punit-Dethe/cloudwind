//! Drag mode (something dragged in from another app) against the real Slint layout on the
//! native Win32 platform: the cards give way to the dashed drop zone, the History and
//! collection pills become drop targets (never Favorites / All / the Quick Send lane), the
//! Quick Send box stays a target, and an overflowing tab row auto-scrolls near its edge.

#![cfg(windows)]

use std::{sync::Arc, time::Duration};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{fake::FakeShelfApi, Category, CategoryId, ShelfApi};
use cloudwind_shelf_ui::{
    slint::{self, ComponentHandle, LogicalSize, Model, Timer, TimerMode},
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfMode, ShelfWindow, UiShelfMode,
};

const NOW: u64 = 1_800_000_000;

#[test]
fn drag_mode_targets_pills_zone_and_quick_send() {
    select_notch_backend().expect("install Win32 platform");

    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ui = ShelfWindow::new().expect("create ShelfWindow");
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    ui.set_layered_preview(true);
    let native =
        ShelfWindowHandle::from_window(&ui.window().window_handle()).expect("Win32 window handle");
    let surface = NotchSurface::attach(&ui, &native, |err| panic!("render error: {err:#}"))
        .expect("attach NotchSurface");
    let ctrl = ShelfController::attach_deterministic(ui, api.clone() as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    surface.present(ctrl.window().window()).expect("present");
    ctrl.window().show().expect("show window");

    let w = ctrl.window();
    let y = w.get_tab_row_y() + w.get_tab_row_height() / 2.0;
    let left = w.get_tab_clip_x();
    let right = left + w.get_tab_clip_width();
    let shelf_left = (w.get_shelf_canvas_width() - w.get_shelf_width()) / 2.0;
    let shelf_right = shelf_left + w.get_shelf_width();
    // Middle of the content row under the tabs.
    let row_y = w.get_tab_row_y() + w.get_tab_row_height() + 70.0;

    // Normal mode: nothing is an import target.
    assert_eq!(ctrl.drop_target_at(left + 10.0, y), "");
    assert_eq!(ctrl.drop_target_at(shelf_left + 200.0, row_y), "");

    // Even if type-filter mode is open, entering drag mode shows the tab pills (drop targets),
    // never the filter pills.
    ctrl.set_filter_mode(true);
    assert!(w.get_show_filter_row(), "filter pills shown before drag");
    ctrl.set_mode(ShelfMode::Drag);
    assert_eq!(w.get_mode(), UiShelfMode::Drag);
    assert!(!w.get_show_filter_row(), "drag mode must show tab pills, not filter pills");
    surface.present(w.window()).expect("present drag mode");

    // Sweep the tab row: History first, then collections in on-screen order.
    let mut hits: Vec<String> = Vec::new();
    let mut x = left;
    while x < right {
        let target = ctrl.drop_target_at(x, y);
        if !target.is_empty() && hits.last() != Some(&target) {
            hits.push(target);
        }
        x += 1.0;
    }
    assert_eq!(hits.first().map(String::as_str), Some("history"), "{hits:?}");
    let categories: Vec<String> = api
        .store()
        .categories()
        .into_iter()
        .map(|c| c.id.as_str().to_owned())
        .collect();
    assert!(hits.len() > 1, "collection pills are targets: {hits:?}");
    for hit in &hits[1..] {
        assert!(categories.contains(hit), "{hit} is not a collection ({hits:?})");
    }
    for bad in ["favorites", "all", "quick-send"] {
        assert!(!hits.iter().any(|h| h == bad), "{bad} pill must not be a target");
    }

    // The dashed zone saves to History; the Quick Send box on the right sends.
    assert_eq!(ctrl.drop_target_at(shelf_left + 200.0, row_y), "history");
    assert_eq!(ctrl.drop_target_at(shelf_right - 12.0 - 58.0, row_y), "quick-send");
    // The search row accepts nothing.
    assert_eq!(ctrl.drop_target_at(shelf_left + 200.0, w.get_tab_row_y() - 20.0), "");

    // Many collections: the row overflows and auto-scrolls while a drag holds near its right
    // edge, so the last collection becomes reachable.
    let store = api.store();
    for i in 0..12u32 {
        store
            .upsert_category(Category {
                id: CategoryId(format!("extra-{i}")),
                name: format!("Collection number {i}"),
                position: 100 + i,
                color: None,
            })
            .expect("add category");
    }
    ctrl.refresh();
    surface.present(w.window()).expect("present overflowing row");
    let last = w.get_tabs().iter().last().expect("tabs").id.to_string();
    let reachable = |ctrl: &ShelfController| {
        let mut x = left;
        while x < right {
            if ctrl.drop_target_at(x, y) == last {
                return true;
            }
            x += 2.0;
        }
        false
    };
    assert!(!reachable(&ctrl), "last collection starts scrolled out of view");
    let start_x = w.get_tab_row_x();
    let hold = Timer::default();
    hold.start(TimerMode::Repeated, Duration::from_millis(16), {
        let weak = w.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let x = ui.get_tab_clip_x() + ui.get_tab_clip_width() - 8.0;
                ui.invoke_scroll_drop_targets(x, ui.get_tab_row_y() + 10.0);
            }
        }
    });
    let quit = Timer::default();
    quit.start(TimerMode::SingleShot, Duration::from_millis(6000), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit().expect("run Win32 event loop");
    hold.stop();
    assert!(w.get_tab_row_x() < start_x, "the tab row scrolled");
    assert!(reachable(&ctrl), "the last collection is reachable after auto-scroll");

    // Leaving drag mode brings the cards back and pills stop being import targets.
    ctrl.set_mode(ShelfMode::Normal);
    assert_eq!(ctrl.drop_target_at(shelf_left + 200.0, row_y), "");
    surface.release_buffer();
}
