//! Delete waits out an Undo window: the card hides at once, Undo (or Ctrl+Z) brings it back,
//! and the store only loses the item when the window ends or the shelf hides. Also checks the
//! card size setting re-lays out the shelf. Runs on Slint's headless software renderer.

use std::{rc::Rc, sync::Arc};

use cloudwind_shelf_core::{fake::FakeShelfApi, CardSize, ItemId, ShelfApi};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter},
        Model,
    },
    ShelfController, ShelfWindow,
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

fn first_card_id(ctrl: &ShelfController) -> String {
    ctrl.window()
        .get_visible_cards()
        .row_data(0)
        .expect("a card")
        .id
        .to_string()
}

#[test]
fn delete_undo_and_card_size() {
    slint::platform::set_platform(Box::new(Headless)).expect("headless platform");
    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.select_tab("history");
    let w = ctrl.window();
    let total = w.get_total_card_count();
    let history = w.get_history_count();

    // Delete: hidden and discounted at once, still in the store, Undo offered.
    let id = first_card_id(&ctrl);
    w.invoke_card_delete(id.clone().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_total_card_count(), total - 1);
    assert_eq!(w.get_history_count(), history - 1, "tab count follows the hidden card");
    assert!(api.store().get(&ItemId(id.clone())).is_some());
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_kind().as_str(), "deleted");
    assert_eq!(w.get_toast_action().as_str(), "Undo");

    // Undo: back in place, toast gone.
    w.invoke_toast_action_clicked();
    assert!(!ctrl.undo_pending());
    assert!(!w.get_toast_shown());
    assert_eq!(w.get_total_card_count(), total);
    assert_eq!(first_card_id(&ctrl), id);

    // Delete again and let the window end: now it's gone from the store.
    w.invoke_card_delete(id.clone().into());
    ctrl.commit_pending_delete();
    assert!(!ctrl.undo_pending());
    assert!(api.store().get(&ItemId(id.clone())).is_none());
    assert_eq!(w.get_total_card_count(), total - 1);

    // A second delete makes the first final; hiding the shelf makes a pending one final.
    let a = first_card_id(&ctrl);
    w.invoke_card_delete(a.clone().into());
    let b = first_card_id(&ctrl);
    w.invoke_card_delete(b.clone().into());
    assert!(api.store().get(&ItemId(a)).is_none(), "previous delete committed");
    assert!(api.store().get(&ItemId(b.clone())).is_some(), "latest still undoable");
    ctrl.suspend();
    assert!(api.store().get(&ItemId(b)).is_none(), "hiding ends the Undo window");
    ctrl.resume();

    // Favoriting shows no toast: the star fills in place.
    let fav = first_card_id(&ctrl);
    w.invoke_card_favorite(fav.into());
    assert!(!w.get_toast_shown());

    // Card size: the card row and the shelf grow and shrink across all four sizes.
    assert_eq!(ctrl.card_size(), CardSize::Default);
    let default = (w.get_card_width(), w.get_shelf_height());
    ctrl.set_card_size(CardSize::Large);
    assert_eq!(ctrl.card_size(), CardSize::Large);
    let large = (w.get_card_width(), w.get_shelf_height());
    assert!(large.0 > default.0 && large.1 > default.1);
    ctrl.set_card_size(CardSize::Medium);
    assert_eq!(ctrl.card_size(), CardSize::Medium);
    let medium = (w.get_card_width(), w.get_shelf_height());
    assert!(medium.0 < default.0 && medium.1 < default.1);
    ctrl.set_card_size(CardSize::Small);
    assert_eq!(ctrl.card_size(), CardSize::Small);
    let small = (w.get_card_width(), w.get_shelf_height());
    assert!(small.0 < medium.0 && small.1 < medium.1);
    ctrl.set_card_size(CardSize::Default);
    assert_eq!((w.get_card_width(), w.get_shelf_height()), default);
}
