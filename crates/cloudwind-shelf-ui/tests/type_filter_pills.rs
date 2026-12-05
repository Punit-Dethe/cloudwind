//! Verification for the pill row redesign:
//! - "History" pill is labeled "All" while remaining the Clipboard/History lane internally.
//! - Quick Send is never mixed into "All" (History) or other tabs (nor into search on other tabs).
//! - Grid icon pill toggles type-filter mode with staggered fade-out / fade-in (and reduced motion).
//! - Only `TypeFilter` kinds present in the current tab are shown, cached, and refreshed on store changes.
//! - Selecting a filter narrows the current tab and combines with search (AND semantics).
//! - Drag mode (external or card drag) always displays tab pills, never filter pills.
//! - Keyboard arrows and Enter still work on cards while filter mode is active; filter mode is
//!   sticky (Esc and a hide/show cycle keep it; only the grid pill leaves it).

use std::{rc::Rc, sync::Arc, time::Duration};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore, CAT_COLORS, CAT_PROMPTS},
    Category, CategoryId, ItemId, Lane, NewItem, Origin, ShelfApi, ShelfEdge,
    TypeFilter,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{software_renderer::MinimalSoftwareWindow, Key, Platform, WindowAdapter, WindowEvent},
        ComponentHandle, Model,
    },
    ShelfController, ShelfMode, ShelfWindow, PILL_SWAP_PHASE_MS,
};

const NOW: u64 = 1_800_000_000;

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        ))
    }
}

fn filter_labels(w: &ShelfWindow) -> Vec<String> {
    w.get_filter_pills()
        .iter()
        .map(|p| p.label.to_string())
        .collect()
}

fn visible_ids(w: &ShelfWindow) -> Vec<String> {
    w.get_visible_cards()
        .iter()
        .map(|c| c.id.to_string())
        .collect()
}

fn press(w: &ShelfWindow, key: Key) {
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    w.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

#[test]
fn pill_row_filters_quick_send_isolation_search_and_drag() {
    slint::platform::set_platform(Box::new(Headless)).expect("headless platform");

    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.set_reduced_motion(true);
    let w = ctrl.window();

    // 1. "History" pill is labeled "All" while its internal id stays "history".
    let first_tab = w.get_tabs().row_data(0).expect("first tab");
    assert_eq!(first_tab.id.as_str(), "history");
    assert_eq!(first_tab.label.as_str(), "All");

    // 2. Quick Send never appears in "All" (History), legacy "all", or non-Quick-Send searches.
    ctrl.select_tab("history");
    assert!(
        w.get_visible_cards().iter().all(|c| !c.is_quick_send),
        "All (History) tab must never show Quick Send items"
    );
    // Legacy `"all"` routes to History (Clipboard lane) and never mixes Quick Send.
    ctrl.select_tab("all");
    assert_eq!(w.get_active_tab_id().as_str(), "history");
    assert!(
        w.get_visible_cards().iter().all(|c| !c.is_quick_send),
        "legacy 'all' tab id must never show Quick Send items"
    );
    // Searching while on "All" (History) for a Quick Send item ("Boarding pass") returns 0 cards.
    ctrl.set_search("Boarding pass");
    assert_eq!(
        w.get_total_card_count(),
        0,
        "searching in All (History) must not leak Quick Send items"
    );
    // Switching to Quick Send shows ONLY Quick Send items, and searching finds "Boarding pass".
    ctrl.select_tab("quick-send");
    assert!(w.get_total_card_count() > 0);
    assert!(
        w.get_visible_cards().iter().all(|c| c.is_quick_send),
        "Quick Send tab must contain only Quick Send items"
    );
    ctrl.set_search("Boarding pass");
    assert_eq!(w.get_total_card_count(), 1);
    assert!(w.get_visible_cards().row_data(0).unwrap().is_quick_send);

    // 3. Only filters present in the current tab appear.
    // Prompts has only plain text items -> only ["Text"].
    ctrl.select_tab(CAT_PROMPTS);
    ctrl.set_filter_mode(true);
    assert!(w.get_filter_mode());
    assert!(w.get_show_filter_row());
    assert_eq!(filter_labels(w), vec!["Text"]);

    // Colors has only hex colors -> only ["Colors"].
    ctrl.select_tab(CAT_COLORS);
    assert_eq!(filter_labels(w), vec!["Colors"]);

    // Quick Send has Text, Links, Images, Videos, Files, Colors (no Code in seed data).
    ctrl.select_tab("quick-send");
    assert_eq!(
        filter_labels(w),
        vec!["Text", "Links", "Images", "Videos", "Files", "Colors"]
    );

    // All (History) has all 7 types in seed data (Text, Code, Links, Images, Videos, Files, Colors).
    ctrl.select_tab("history");
    assert_eq!(
        filter_labels(w),
        vec!["Text", "Code", "Links", "Images", "Videos", "Files", "Colors"]
    );
    // Videos and Images are separate filters.
    for (filter, kind) in [
        (TypeFilter::Video, cloudwind_shelf_ui::CardKind::Video),
        (TypeFilter::Image, cloudwind_shelf_ui::CardKind::Image),
    ] {
        ctrl.select_type_filter(Some(filter));
        let cards = w.get_visible_cards();
        assert!(cards.row_count() > 0, "{filter:?}");
        assert!(cards.iter().all(|c| c.kind == kind), "{filter:?}");
    }
    ctrl.select_type_filter(None);

    // 4. Presence cache refreshes on store mutations (adding a new type to a sparse category).
    let sparse_cat = CategoryId("cat-sparse".into());
    api.store()
        .upsert_category(Category {
            id: sparse_cat.clone(),
            name: "Sparse".into(),
            position: 99,
            color: None,
        })
        .unwrap();
    api.store()
        .insert(
            NewItem::from_text(Lane::Clipboard, "plain sentence", Origin::pc(None), NOW - 5)
                .in_category(Some(sparse_cat.clone())),
        )
        .unwrap();
    ctrl.select_tab(sparse_cat.as_str());
    assert_eq!(filter_labels(w), vec!["Text"]);
    // Insert a code snippet into Sparse and refresh -> Code pill appears immediately.
    api.store()
        .insert(
            NewItem::from_text(
                Lane::Clipboard,
                "fn hello() {\n    println!(\"hi\");\n}",
                Origin::pc(None),
                NOW - 4,
            )
            .in_category(Some(sparse_cat.clone())),
        )
        .unwrap();
    ctrl.refresh();
    assert_eq!(filter_labels(w), vec!["Text", "Code"]);

    // 5. Filter + Search combine with AND semantics; clicking a selected filter clears it.
    ctrl.select_tab("history");
    let all_history_count = w.get_total_card_count();
    w.invoke_type_filter_clicked("link".into());
    assert_eq!(ctrl.active_type_filter(), Some(TypeFilter::Link));
    assert_eq!(w.get_active_type_filter().as_str(), "link");
    let link_count = w.get_total_card_count();
    assert!(link_count > 0 && link_count < all_history_count);
    assert!(w
        .get_visible_cards()
        .iter()
        .all(|c| c.kind == cloudwind_shelf_ui::CardKind::Link));

    // Combine Link filter with Search ("Firefox") -> only Firefox links in History.
    ctrl.set_search("Firefox");
    let firefox_links = w.get_total_card_count();
    assert!(firefox_links > 0 && firefox_links < link_count);
    assert!(w
        .get_visible_cards()
        .iter()
        .all(|c| c.kind == cloudwind_shelf_ui::CardKind::Link && !c.is_quick_send));

    // Clicking the already-selected Link pill again clears the type filter while keeping Search!
    w.invoke_type_filter_clicked("link".into());
    assert_eq!(ctrl.active_type_filter(), None);
    assert!(
        w.get_total_card_count() > firefox_links,
        "clearing type filter keeps Firefox search across all History types (e.g. webp image)"
    );
    ctrl.set_search("");

    // 6. Drag mode ALWAYS shows tab pills, never filter pills (both external drag and card drag).
    assert!(w.get_show_filter_row(), "filter row is currently open");
    ctrl.set_mode(ShelfMode::Drag);
    assert!(
        !w.get_show_filter_row(),
        "external drag mode must show tab pills, never filter pills"
    );
    ctrl.set_mode(ShelfMode::Normal);
    assert!(w.get_show_filter_row(), "filter row returns after drag ends");

    let first_id = ItemId(visible_ids(w)[0].clone());
    ctrl.set_dragged_card_for_test(Some(&first_id));
    assert!(
        !w.get_show_filter_row(),
        "card drag must show tab pills (drop targets), never filter pills"
    );
    ctrl.set_dragged_card_for_test(None);
    assert!(w.get_show_filter_row());

    // 7. Keyboard navigation (arrows + Enter) still works on cards while filter mode is active;
    //    filter mode is sticky across Esc and a hide/show cycle.
    w.invoke_type_filter_clicked("color".into());
    assert_eq!(ctrl.active_type_filter(), Some(TypeFilter::Color));
    assert!(w.get_total_card_count() >= 2);
    w.invoke_focus_cards();
    let initial_focused = w.get_focused_card_index();
    press(w, Key::RightArrow);
    assert_eq!(w.get_focused_card_index(), initial_focused + 1);
    let copied_before = api.calls().len();
    press(w, Key::Return);
    assert_eq!(api.calls().len(), copied_before + 1, "Enter copies focused card");

    // Filter mode is sticky: Esc never leaves it (it closes the shelf as before).
    let color_count = w.get_total_card_count();
    press(w, Key::Escape);
    assert!(w.get_filter_mode(), "Esc must not exit filter mode");
    assert!(w.get_show_filter_row());
    assert_eq!(ctrl.active_type_filter(), Some(TypeFilter::Color));

    // A hide/show cycle keeps filter mode and the selected filter, and the presence cache is
    // rebuilt on reopen (the pills come back without touching the grid pill).
    ctrl.suspend();
    assert!(w.get_filter_mode(), "hiding keeps filter mode");
    assert_eq!(w.get_filter_pills().row_count(), 0, "hidden shelf drops the pill model");
    ctrl.resume();
    assert!(w.get_filter_mode(), "reopening keeps filter mode");
    assert!(w.get_show_filter_row(), "reopened shelf shows the filter pills at once");
    assert_eq!(ctrl.active_type_filter(), Some(TypeFilter::Color));
    assert_eq!(w.get_active_type_filter(), "color");
    assert!(filter_labels(w).iter().any(|l| l == "Colors"), "{:?}", filter_labels(w));
    assert_eq!(w.get_total_card_count(), color_count);

    // The grid pill is the only way out; it clears the type filter too.
    w.invoke_filter_toggle_clicked();
    assert!(!w.get_filter_mode());
    assert!(!w.get_show_filter_row());
    assert_eq!(ctrl.active_type_filter(), None);
    assert_eq!(w.get_total_card_count(), all_history_count);

    // Typing from card focus appends to search and transfers subsequent text input.
    let swatch = api.store().insert(NewItem::from_text(
        Lane::Clipboard, "#D3D3D3", Origin::pc(None), NOW,
    )).unwrap();
    ctrl.set_search("");
    w.window().set_size(slint::LogicalSize::new(
        w.get_shelf_canvas_width(), w.get_shelf_canvas_height(),
    ));
    w.show().unwrap();
    w.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    w.set_notch_reveal(0.4);
    w.invoke_focus_cards();
    for (index, ch) in "type:color light grey".chars().enumerate() {
        if index == 2 {
            w.set_notch_reveal(1.0);
            slint::platform::update_timers_and_animations();
        }
        let text = ch.to_string();
        w.window().dispatch_event(WindowEvent::KeyPressed { text: text.as_str().into() });
        w.window().dispatch_event(WindowEvent::KeyReleased { text: text.as_str().into() });
    }
    assert_eq!(w.get_search_query().as_str(), "type:color light grey");
    assert_eq!(visible_ids(w), vec![swatch.id.0]);
    ctrl.set_search("");
    w.invoke_focus_cards();

    // 8. Staggered fade-out -> swap -> fade-in animation (non-reduced motion) and mid-animation reversal.
    ctrl.set_reduced_motion(false);
    ctrl.toggle_filter_mode();
    assert!(w.get_filter_mode());
    assert!(
        !w.get_show_filter_row(),
        "during fade-out phase, tab pills are still mounted while fading out"
    );
    assert!(w.get_pill_fading_out());
    // Step halfway through fade-out (80 ms).
    assert!(ctrl.step_pill_transition(Duration::from_millis(80)));
    assert!(!w.get_show_filter_row());
    assert!(w.get_pill_fading_out());
    assert!(w.get_pill_phase_progress() > 0.4 && w.get_pill_phase_progress() < 0.6);

    // Finish fade-out -> swaps to filter pills and enters fade-in!
    let half_phase = Duration::from_millis(PILL_SWAP_PHASE_MS as u64 / 2 + 10);
    assert!(ctrl.step_pill_transition(half_phase));
    assert!(w.get_show_filter_row(), "filter pills are now mounted for fade-in");
    assert!(!w.get_pill_fading_out());

    // Finish fade-in -> idle at progress 1.0.
    assert!(!ctrl.step_pill_transition(Duration::from_millis(PILL_SWAP_PHASE_MS as u64)));
    assert!(w.get_show_filter_row());
    assert!(!w.get_pill_fading_out());
    assert!((w.get_pill_phase_progress() - 1.0).abs() < 1e-4);

    // The grid pill again triggers reverse staggered fade-out -> tabs fade-in.
    w.invoke_filter_toggle_clicked();
    assert!(!w.get_filter_mode());
    assert!(w.get_show_filter_row(), "filter pills fade out first");
    assert!(w.get_pill_fading_out());
    // Finish both phases.
    ctrl.step_pill_transition(Duration::from_millis(PILL_SWAP_PHASE_MS as u64));
    assert!(!w.get_show_filter_row(), "tab pills now fading in");
    assert!(!w.get_pill_fading_out());
    assert!(!ctrl.step_pill_transition(Duration::from_millis(PILL_SWAP_PHASE_MS as u64)));
    assert!(!w.get_show_filter_row());

    // 9. Side layout switches Quick Send pill to icon-only (vertical == true).
    ctrl.set_position(ShelfEdge::Right, 1032.0, 1920.0);
    assert!(w.get_vertical());
    ctrl.set_position(ShelfEdge::Top, 1920.0, 1032.0);
    assert!(!w.get_vertical());

    // 10. Empty store has empty filter list and handles opening filter mode cleanly.
    let empty_api = Arc::new(FakeShelfApi::with_store(Arc::new(FakeStore::new()), vec![]));
    let empty_ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("empty window"),
        empty_api as Arc<dyn ShelfApi>,
        NOW,
    );
    empty_ctrl.set_reduced_motion(true);
    empty_ctrl.set_filter_mode(true);
    assert!(empty_ctrl.present_type_filters().is_empty());
    assert_eq!(empty_ctrl.window().get_filter_pills().row_count(), 0);
}
