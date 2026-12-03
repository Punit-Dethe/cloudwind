//! Interactive Cloudwind Shelf gallery powered by `FakeShelfApi`.
//!
//! Usage:
//!   cargo run -p cloudwind-shelf-ui --example gallery -- [options]
//!
//! Options:
//!   --theme dark|oled|light   Initial theme (default: dark)
//!   --drag                    Start in Drag Mode
//!   --about                   Open About screen on launch
//!   --500                     Seed 500 extra clipboard items to test smooth virtualization

use std::sync::Arc;

use cloudwind_shelf_core::{
    fake::FakeShelfApi, Lane, NewItem, Origin, ShelfApi, SourceApp,
};
use cloudwind_shelf_ui::{ShelfController, ShelfMode, ShelfWindow, ThemeMode};
use slint::ComponentHandle;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut theme = ThemeMode::Dark;
    let mut mode = ShelfMode::Normal;
    let mut show_about = false;
    let mut seed_500 = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--drag" => mode = ShelfMode::Drag,
            "--about" => show_about = true,
            "--500" => seed_500 = true,
            "--theme" => {
                if let Some(val) = args.get(i + 1) {
                    theme = match val.as_str() {
                        "light" => ThemeMode::Light,
                        "oled" | "oled-dark" => ThemeMode::OledDark,
                        _ => ThemeMode::Dark,
                    };
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let api = Arc::new(FakeShelfApi::new());
    if seed_500 {
        let store = api.store();
        let now = cloudwind_shelf_core::now_secs();
        for idx in 0..500u64 {
            let text = format!(
                "Virtualized clipboard entry #{:03} — smooth horizontal scrolling test",
                idx + 1
            );
            let _ = store.insert(NewItem::from_text(
                Lane::Clipboard,
                text,
                Origin::pc(Some(SourceApp {
                    name: "Windows Terminal".into(),
                    icon_png: None,
                })),
                now.saturating_sub(3600 + idx * 17),
            ));
        }
    }

    let window = ShelfWindow::new()?;
    let controller = ShelfController::attach(window, api as Arc<dyn ShelfApi>);
    controller.set_theme(theme);
    controller.set_mode(mode);
    if show_about {
        controller.window().set_show_about(true);
    }

    eprintln!("Cloudwind Shelf gallery running. Press Ctrl+F to search, arrows to navigate, Esc to close.");
    controller.window().run()?;
    Ok(())
}
