//! Cloudwind shelf UI (Slint). Skeleton from WP-A; WP-E builds the real design on top of
//! `cloudwind_shelf_core::fake::FakeShelfApi`.
//!
//! This crate talks to the rest of the app only through [`ShelfApi`] and to the OS only through
//! `cloudwind-platform`.

use std::sync::Arc;

use cloudwind_shelf_core::ShelfApi;

slint::include_modules!();

/// Show the shelf window and run the Slint event loop until it closes. Must be called on the
/// thread that owns the UI event loop (see SHELF_PLAN 4.4).
///
/// Placeholder: shows a plain window with the item count.
pub fn run_shelf(api: Arc<dyn ShelfApi>) -> anyhow::Result<()> {
    let window = ShelfWindow::new()?;
    window.set_item_count(api.store().counts().all.min(i32::MAX as u32) as i32);
    window.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloudwind_shelf_core::fake::FakeShelfApi;

    #[test]
    fn fake_api_fits_run_shelf_signature() {
        // Does not open a window (no display needed); checks the contract types line up.
        let api: Arc<dyn ShelfApi> = Arc::new(FakeShelfApi::with_now(1_800_000_000));
        let _entry: fn(Arc<dyn ShelfApi>) -> anyhow::Result<()> = run_shelf;
        assert!(api.store().counts().all > 0);
    }
}
