use std::{cell::RefCell, rc::Rc, sync::Arc};

use cloudwind_shelf_core::{fake::FakeShelfApi, ShelfEdge};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalPosition, LogicalSize, ModelRc, VecModel,
    },
    CategoryOption, ShelfController, ShelfWindow,
};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn long_category_menu_extends_scrolls_and_releases_canvas() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let now = 1_800_000_000;
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().unwrap(),
        Arc::new(FakeShelfApi::with_now(now)),
        now,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_position(ShelfEdge::Top, 1000.0, 480.0);
    ctrl.select_tab("history");
    let ui = ctrl.window();
    let fit_canvas = || {
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
    };
    fit_canvas();
    ui.window().show().unwrap();
    let base_height = ui.get_shelf_canvas_height();

    let categories = (0..32)
        .map(|i| CategoryOption {
            id: i.to_string().into(),
            name: format!("Category {}", i + 1).into(),
            count: 0,
        })
        .collect::<Vec<_>>();
    ui.set_categories(ModelRc::new(VecModel::from(categories)));

    let open_categories = || {
        ui.invoke_open_menu_for_slot(0, 240.0, 150.0);
        assert!(ui.get_category_menu_open());
        ui.set_category_menu_page("categories".into());
        slint::platform::update_timers_and_animations();
        fit_canvas();
    };
    open_categories();
    let expanded_height = ui.get_shelf_canvas_height();
    assert!(expanded_height > base_height);
    assert!(expanded_height <= 480.0);

    let chosen = Rc::new(RefCell::new(None));
    let result = Rc::clone(&chosen);
    ui.on_card_move_to_category(move |_, category| *result.borrow_mut() = Some(category));
    let bottom_row = LogicalPosition::new(260.0, 460.0);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: bottom_row,
        delta_x: 0.0,
        delta_y: -2000.0,
    });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: bottom_row,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: bottom_row,
        button: PointerEventButton::Left,
    });
    assert_eq!(chosen.borrow().as_deref(), Some("31"));
    assert!(!ui.get_category_menu_open());
    assert_eq!(ui.get_shelf_canvas_height(), base_height);

    fit_canvas();
    open_categories();
    ui.invoke_focus_cards();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!ui.get_category_menu_open());
    assert_eq!(ui.get_shelf_canvas_height(), base_height);
}
