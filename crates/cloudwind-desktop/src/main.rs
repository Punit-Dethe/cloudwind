//! Cloudwind desktop app. Usage: `cloudwind-desktop [--api http://127.0.0.1:PORT] [--page library|send|devices|settings]`
//! The agent launches it (tray "Open Cloudwind") with `--api` pointing at its local API.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod library;

slint::include_modules!();

const DEFAULT_API: &str = "http://127.0.0.1:47616";

fn main() -> anyhow::Result<()> {
    let mut api_base = DEFAULT_API.to_string();
    let mut page = String::from("library");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--api" => api_base = args.next().unwrap_or(api_base),
            "--page" => page = args.next().unwrap_or(page),
            _ => {}
        }
    }
    let library_backend = std::sync::Arc::new(library::HttpBackend::new(&api_base));
    let _api = api::Api::new(api_base);

    let window = MainWindow::new()?;
    window.set_page(page.into());
    let _library = library::install(&window, library_backend, library::event_loop_poster());
    window.run()?;
    Ok(())
}
