//! OS-independent decisions used by the Windows drag targets.

use cloudwind_shelf_core::{detect_kind, Kind};

use crate::{hot_zone_rect, Edge, Rect};

#[derive(Default, PartialEq, Eq, Debug)]
pub(super) struct DragFormats {
    pub files: bool,
    pub text: bool,
    pub url: bool,
    pub image: bool,
}

impl DragFormats {
    pub fn from_names(names: &[&str]) -> Self {
        let has = |name: &str| {
            names
                .iter()
                .any(|offered| offered.eq_ignore_ascii_case(name))
        };
        Self {
            files: has("CF_HDROP"),
            text: has("CF_UNICODETEXT") || has("CF_TEXT"),
            url: has("UniformResourceLocatorW"),
            image: has("CF_DIB") || has("CF_DIBV5") || has("PNG"),
        }
    }

    pub fn supports_drop(&self) -> bool {
        self.files || self.text || self.url || self.image
    }
}

pub(super) fn dropped_url(explicit: Option<String>, text: Option<&str>) -> Option<String> {
    explicit
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty())
        .or_else(|| {
            text.filter(|text| detect_kind(text) == Kind::Link)
                .map(|text| text.trim().to_owned())
        })
}

/// A maximized window can fill a monitor with an auto-hidden taskbar. Exclude it unless the
/// shell explicitly reports exclusive fullscreen on its monitor.
pub(super) fn foreground_is_fullscreen(
    monitor: Rect,
    foreground: Rect,
    maximized: bool,
    exclusive_fullscreen: bool,
) -> bool {
    exclusive_fullscreen
        || (!maximized
            && foreground.x <= monitor.x
            && foreground.y <= monitor.y
            && foreground.right() >= monitor.right()
            && foreground.bottom() >= monitor.bottom())
}

/// The OLE strip spans the whole requested edge, including its outermost pixel.
/// The native strip is only visible while a mouse button is held.
pub(super) fn drag_strip(monitor: Rect, edge: Edge, thickness_px: u32) -> Option<Rect> {
    let length = match edge {
        Edge::Top | Edge::Bottom => monitor.width,
        Edge::Left | Edge::Right => monitor.height,
    };
    if monitor.width == 0 || monitor.height == 0 {
        return None;
    }
    // Only OLE drags (never window moves or plain clicks) can enter it, so the full edge is safe.
    Some(hot_zone_rect(monitor, edge, thickness_px, length))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Point;

    #[test]
    fn classifies_payload_formats_without_reading_data() {
        let classify = DragFormats::from_names;
        let files = classify(&["CF_HDROP", "DragImageBits"]);
        assert!(files.files && files.supports_drop() && !files.image && !files.text);
        for image in ["CF_DIB", "CF_DIBV5", "png"] {
            assert!(classify(&[image]).image);
        }
        let internet_link = classify(&["UniformResourceLocatorW", "CF_UNICODETEXT"]);
        assert!(internet_link.url && internet_link.text);
        assert!(classify(&["CF_TEXT"]).supports_drop());
        assert!(!classify(&["DragImageBits", "FileGroupDescriptorW"]).supports_drop());
    }

    #[test]
    fn prefers_explicit_urls_and_detects_single_web_tokens() {
        let text = Some(" HTTPS://example.org/a ");
        assert_eq!(
            dropped_url(None, text).as_deref(),
            Some("HTTPS://example.org/a")
        );
        assert_eq!(
            dropped_url(Some(" mailto:hello@example.org ".into()), text).as_deref(),
            Some("mailto:hello@example.org")
        );
        assert_eq!(dropped_url(None, Some("see https://example.org")), None);
    }

    #[test]
    fn distinguishes_fullscreen_from_maximized_and_windowed() {
        let screen = Rect::new(-1920, -200, 1920, 1080);
        let work = Rect::new(-1920, -200, 1920, 1040);
        assert!(foreground_is_fullscreen(screen, screen, false, false));
        assert!(foreground_is_fullscreen(screen, work, false, true));
        assert!(foreground_is_fullscreen(screen, screen, true, true));
        assert!(!foreground_is_fullscreen(screen, screen, true, false));
        assert!(!foreground_is_fullscreen(screen, work, false, false));
        assert!(!foreground_is_fullscreen(
            screen,
            Rect::new(0, 0, 1920, 1080),
            false,
            false
        ));
    }

    #[test]
    fn covers_outer_pixel_and_whole_edge_on_physical_monitor() {
        let monitor = Rect::new(-1920, -200, 1920, 1080);
        let top = drag_strip(monitor, Edge::Top, 3).unwrap();
        assert_eq!(top, Rect::new(-1920, -200, 1920, 3));
        assert!(top.contains(Point { x: -960, y: -200 }));
        assert!(top.contains(Point { x: -960, y: -199 }));
        assert!(!top.contains(Point { x: -960, y: -196 }));
        assert_eq!(
            drag_strip(monitor, Edge::Bottom, 3),
            Some(Rect::new(-1920, 877, 1920, 3))
        );
        assert_eq!(
            drag_strip(monitor, Edge::Left, 3),
            Some(Rect::new(-1920, -200, 3, 1080))
        );
        assert_eq!(
            drag_strip(monitor, Edge::Right, 3),
            Some(Rect::new(-3, -200, 3, 1080))
        );
        assert_eq!(drag_strip(Rect::new(0, 0, 5, 0), Edge::Top, 3), None);
    }
}
