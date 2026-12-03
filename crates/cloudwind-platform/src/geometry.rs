//! Pure geometry for placing the shelf and the hot zone. All rects are in physical screen pixels
//! (what Win32 `MONITORINFO.rcWork` reports for a per-monitor-DPI-aware process); sizes passed in
//! by the UI are logical pixels and are scaled by the monitor's scale factor (1.0 = 96 DPI).

/// A point in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// A size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// A rectangle in physical screen pixels. Monitors left of / above the primary have negative origins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Exclusive right edge.
    pub fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    /// Exclusive bottom edge.
    pub fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// Half-open containment: the right and bottom edges are outside.
    pub fn contains(&self, p: Point) -> bool {
        (p.x as i64) >= self.x as i64
            && (p.x as i64) < self.right()
            && (p.y as i64) >= self.y as i64
            && (p.y as i64) < self.bottom()
    }
}

/// A screen edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Edge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn scale_len(len: u32, scale: f32) -> u32 {
    (len as f64 * sanitize_scale(scale) as f64)
        .round()
        .min(u32::MAX as f64) as u32
}

/// Where the shelf goes: horizontally centered in `work_area`, flush with its top edge.
/// `size` (logical) is scaled by `scale` and clamped to the work area. A non-finite or
/// non-positive scale is treated as 1.0.
pub fn top_center_rect(work_area: Rect, size: Size, scale: f32) -> Rect {
    let w = scale_len(size.width, scale).min(work_area.width);
    let h = scale_len(size.height, scale).min(work_area.height);
    let x = work_area.x as i64 + (work_area.width - w) as i64 / 2;
    Rect {
        x: x as i32,
        y: work_area.y,
        width: w,
        height: h,
    }
}

/// Index of the monitor containing `p`; if none does (point in a gap between monitors), the
/// monitor whose rect is nearest. `None` only when `monitors` is empty.
pub fn monitor_for_point(monitors: &[Rect], p: Point) -> Option<usize> {
    if let Some(i) = monitors.iter().position(|m| m.contains(p)) {
        return Some(i);
    }
    let dist = |m: &Rect| {
        let dx = if (p.x as i64) < m.x as i64 {
            m.x as i64 - p.x as i64
        } else {
            (p.x as i64 - (m.right() - 1)).max(0)
        };
        let dy = if (p.y as i64) < m.y as i64 {
            m.y as i64 - p.y as i64
        } else {
            (p.y as i64 - (m.bottom() - 1)).max(0)
        };
        dx * dx + dy * dy
    };
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| dist(m))
        .map(|(i, _)| i)
}

/// The hot-zone strip on `edge` of `monitor` (full monitor bounds, not the work area, so it sits on
/// the very edge): `thickness_px` deep, `length_px` long, centered along the edge. Both are
/// physical pixels and are clamped to the monitor.
pub fn hot_zone_rect(monitor: Rect, edge: Edge, thickness_px: u32, length_px: u32) -> Rect {
    let thick_h = thickness_px.clamp(1, monitor.height.max(1));
    let thick_w = thickness_px.clamp(1, monitor.width.max(1));
    match edge {
        Edge::Top | Edge::Bottom => {
            let len = length_px.min(monitor.width);
            let x = monitor.x as i64 + (monitor.width - len) as i64 / 2;
            let y = if edge == Edge::Top {
                monitor.y as i64
            } else {
                monitor.bottom() - thick_h as i64
            };
            Rect::new(x as i32, y as i32, len, thick_h)
        }
        Edge::Left | Edge::Right => {
            let len = length_px.min(monitor.height);
            let y = monitor.y as i64 + (monitor.height - len) as i64 / 2;
            let x = if edge == Edge::Left {
                monitor.x as i64
            } else {
                monitor.right() - thick_w as i64
            };
            Rect::new(x as i32, y as i32, thick_w, len)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
    };

    #[test]
    fn top_center_at_100_percent() {
        let r = top_center_rect(
            FHD,
            Size {
                width: 800,
                height: 240,
            },
            1.0,
        );
        assert_eq!(r, Rect::new(560, 0, 800, 240));
    }

    #[test]
    fn top_center_scaled() {
        let wa = Rect::new(0, 0, 2560, 1400);
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 800,
                    height: 240
                },
                1.25
            ),
            Rect::new(780, 0, 1000, 300)
        );
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 800,
                    height: 240
                },
                1.5
            ),
            Rect::new(680, 0, 1200, 360)
        );
        assert_eq!(
            top_center_rect(
                Rect::new(0, 0, 3840, 2100),
                Size {
                    width: 801,
                    height: 1
                },
                2.0
            ),
            Rect::new(1119, 0, 1602, 2)
        );
        // 1.75 * 333 = 582.75 -> 583
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 333,
                    height: 10
                },
                1.75
            )
            .width,
            583
        );
    }

    #[test]
    fn top_center_clamped_and_offset_monitor() {
        assert_eq!(
            top_center_rect(
                FHD,
                Size {
                    width: 5000,
                    height: 5000
                },
                1.0
            ),
            FHD
        );
        // Secondary monitor to the left of the primary, with a top taskbar (work area starts at y=40).
        let wa = Rect::new(-1920, 40, 1920, 1040);
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 800,
                    height: 200
                },
                1.0
            ),
            Rect::new(-1360, 40, 800, 200)
        );
    }

    #[test]
    fn bad_scale_is_one() {
        let s = Size {
            width: 100,
            height: 10,
        };
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(top_center_rect(FHD, s, bad).width, 100);
        }
    }

    #[test]
    fn contains_and_monitor_choice() {
        let mons = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, -200, 2560, 1440),
            Rect::new(-1280, 0, 1280, 1024),
        ];
        assert!(mons[0].contains(Point { x: 0, y: 0 }));
        assert!(!mons[0].contains(Point { x: 1920, y: 0 }));
        assert_eq!(monitor_for_point(&mons, Point { x: 1920, y: 0 }), Some(1));
        assert_eq!(monitor_for_point(&mons, Point { x: -5, y: 500 }), Some(2));
        assert_eq!(monitor_for_point(&mons, Point { x: 100, y: 100 }), Some(0));
        // In the gap below monitor 2 (which is only 1024 tall): nearest is monitor 2 or 0; 0 is closer.
        assert_eq!(monitor_for_point(&mons, Point { x: -1, y: 1050 }), Some(0));
        assert_eq!(monitor_for_point(&mons, Point { x: 99_999, y: 0 }), Some(1));
        assert_eq!(monitor_for_point(&[], Point::default()), None);
    }

    #[test]
    fn hot_zone() {
        let m = Rect::new(0, 0, 1920, 1080);
        assert_eq!(
            hot_zone_rect(m, Edge::Top, 2, 600),
            Rect::new(660, 0, 600, 2)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Bottom, 2, 600),
            Rect::new(660, 1078, 600, 2)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Left, 3, 400),
            Rect::new(0, 340, 3, 400)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Right, 3, 400),
            Rect::new(1917, 340, 3, 400)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Top, 0, 99_999),
            Rect::new(0, 0, 1920, 1)
        );
        let left = Rect::new(-1280, -100, 1280, 1024);
        assert_eq!(
            hot_zone_rect(left, Edge::Top, 2, 400),
            Rect::new(-840, -100, 400, 2)
        );
    }
}
