//! Launching the on-demand native desktop UI (`cloudwind-desktop.exe`) from the agent,
//! with clean fallback to the built-in browser dashboard when the desktop binary is absent.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(windows)]
pub const DESKTOP_EXE_NAME: &str = "cloudwind-desktop.exe";
#[cfg(not(windows))]
pub const DESKTOP_EXE_NAME: &str = "cloudwind-desktop";

pub const DEFAULT_PAGE: &str = "library";

/// Normalize an optional page selector to one of the known desktop pages.
pub fn normalize_page(page: Option<&str>) -> &'static str {
    match page.map(str::trim) {
        Some("send") => "send",
        Some("devices") => "devices",
        Some("settings") => "settings",
        _ => DEFAULT_PAGE,
    }
}

/// Build the CLI argument list passed to `cloudwind-desktop`:
/// `--api <api_url> --page <page>`.
pub fn build_launch_args(api_url: &str, page: Option<&str>) -> Vec<String> {
    vec![
        "--api".to_string(),
        api_url.trim_end_matches('/').to_string(),
        "--page".to_string(),
        normalize_page(page).to_string(),
    ]
}

/// Look for `cloudwind-desktop(.exe)` inside `dir`.
pub fn desktop_exe_in_dir(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(DESKTOP_EXE_NAME);
    candidate.is_file().then_some(candidate)
}

/// Look for `cloudwind-desktop(.exe)` next to the currently running agent executable.
pub fn desktop_exe_near_current() -> Option<PathBuf> {
    let cur = std::env::current_exe().ok()?;
    desktop_exe_in_dir(cur.parent()?)
}

/// Open the native desktop app pointing at `api_url` on `page`, or fall back to opening
/// `api_url` in the default browser if `cloudwind-desktop(.exe)` is missing or fails to start.
pub fn open_desktop_or_browser(api_url: &str, page: Option<&str>) {
    if api_url.trim().is_empty() {
        return;
    }
    if let Some(exe) = desktop_exe_near_current() {
        let args = build_launch_args(api_url, page);
        if Command::new(&exe).args(&args).spawn().is_ok() {
            return;
        }
    }
    crate::runtime::open_target(api_url);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_launch_args_and_normalizes_page() {
        assert_eq!(
            build_launch_args("http://127.0.0.1:47616/", None),
            vec!["--api", "http://127.0.0.1:47616", "--page", "library"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("send")),
            vec!["--api", "http://127.0.0.1:47716", "--page", "send"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("devices")),
            vec!["--api", "http://127.0.0.1:47716", "--page", "devices"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("settings")),
            vec!["--api", "http://127.0.0.1:47716", "--page", "settings"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("unknown")),
            vec!["--api", "http://127.0.0.1:47716", "--page", "library"]
        );
    }

    #[test]
    fn finds_desktop_exe_only_when_present_as_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(desktop_exe_in_dir(dir.path()).is_none());
        let exe = dir.path().join(DESKTOP_EXE_NAME);
        std::fs::write(&exe, b"stub").unwrap();
        assert_eq!(desktop_exe_in_dir(dir.path()).as_deref(), Some(exe.as_path()));
    }
}
