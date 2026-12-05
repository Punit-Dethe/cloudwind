//! OS-independent decisions used by the Windows drag targets.

use cloudwind_shelf_core::{detect_kind, Kind};

use crate::{
    geometry::{along, edge_strip},
    Edge, Rect,
};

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

/// Logical pixels left free at each end of the drag strip, so the screen corners (Start,
/// Show desktop, other apps' corner targets) still take drags.
pub(crate) const DRAG_CORNER_INSET_LOGICAL: u32 = 24;

/// The OLE drag strip for a shelf mounted on `edge`. It lies inside the (effective) work area
/// against that edge, so it never covers a taskbar docked there, and spans the work area's
/// length minus a small DPI-scaled inset at both corners. The native strip is only visible
/// while a mouse button is held, and only OLE drags (never window moves or plain clicks) can
/// enter it, so the long edge adds no false opens.
pub(super) fn drag_strip(
    monitor: Rect,
    work: Rect,
    edge: Edge,
    thickness_px: u32,
    scale: f32,
) -> Option<Rect> {
    if monitor.width == 0 || monitor.height == 0 || work.width == 0 || work.height == 0 {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (start, len) = along(work, edge);
    let inset = ((DRAG_CORNER_INSET_LOGICAL as f32 * scale).round() as u32).min(len / 4);
    let depth = thickness_px.clamp(1, crate::geometry::depth(work, edge).max(1));
    Some(edge_strip(
        work,
        edge,
        start + i64::from(inset),
        len - 2 * inset,
        depth,
    ))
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
    fn strip_hugs_the_work_area_edge_and_spares_corners() {
        // Secondary monitor left of and above the primary; no taskbar (work == monitor).
        let monitor = Rect::new(-1920, -200, 1920, 1080);
        let top = drag_strip(monitor, monitor, Edge::Top, 3, 1.0).unwrap();
        assert_eq!(top, Rect::new(-1896, -200, 1872, 3));
        // The outermost pixel row is inside; the corners are not.
        assert!(top.contains(Point { x: -960, y: -200 }));
        assert!(!top.contains(Point { x: -960, y: -197 }));
        assert!(!top.contains(Point { x: -1920, y: -200 }));
        assert!(!top.contains(Point { x: -1, y: -200 }));
        assert_eq!(
            drag_strip(monitor, monitor, Edge::Bottom, 3, 1.0),
            Some(Rect::new(-1896, 877, 1872, 3))
        );
        assert_eq!(
            drag_strip(monitor, monitor, Edge::Left, 3, 1.0),
            Some(Rect::new(-1920, -176, 3, 1032))
        );
        assert_eq!(
            drag_strip(monitor, monitor, Edge::Right, 3, 1.0),
            Some(Rect::new(-3, -176, 3, 1032))
        );
        assert_eq!(
            drag_strip(Rect::new(0, 0, 5, 0), Rect::new(0, 0, 5, 0), Edge::Top, 3, 1.0),
            None
        );
    }

    #[test]
    fn strip_never_covers_a_taskbar_on_any_edge() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let bars = [
            (Edge::Bottom, Rect::new(0, 0, 1920, 1032)),
            (Edge::Top, Rect::new(0, 48, 1920, 1032)),
            (Edge::Left, Rect::new(62, 0, 1858, 1080)),
            (Edge::Right, Rect::new(0, 0, 1858, 1080)),
        ];
        for (bar_edge, work) in bars {
            for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
                let strip = drag_strip(monitor, work, edge, 16, 1.0).unwrap();
                assert!(
                    strip.x >= work.x
                        && strip.y >= work.y
                        && strip.right() <= work.right()
                        && strip.bottom() <= work.bottom(),
                    "taskbar {bar_edge:?}, shelf {edge:?}: {strip:?} outside {work:?}"
                );
            }
        }
        // Bottom taskbar, bottom shelf: the strip sits right above the taskbar.
        let strip = drag_strip(monitor, bars[0].1, Edge::Bottom, 16, 1.0).unwrap();
        assert_eq!(strip, Rect::new(24, 1016, 1872, 16));
        // 150% scaling widens the corner inset to 36 px.
        let strip = drag_strip(monitor, monitor, Edge::Right, 16, 1.5).unwrap();
        assert_eq!(strip, Rect::new(1904, 36, 16, 1008));
    }
}
