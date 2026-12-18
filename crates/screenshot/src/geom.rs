//! Pure geometry: selection rects, client→frame mapping, monitor lookup and
//! on-screen placement of the overlay's chrome. No Win32 here, so it is unit
//! tested directly.

/// Integer rect, half-open (`right`/`bottom` exclusive), in frame pixels unless
/// stated otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        RectI {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn from_size(x: i32, y: i32, w: i32, h: i32) -> Self {
        RectI::new(x, y, x + w, y + h)
    }

    /// The rect spanned by two drag corners, whatever direction the drag went.
    pub fn from_corners(a: (i32, i32), b: (i32, i32)) -> Self {
        RectI::new(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
    }

    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn is_empty(&self) -> bool {
        self.width() == 0 || self.height() == 0
    }

    #[cfg(test)]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn intersect(&self, o: &RectI) -> RectI {
        let r = RectI::new(
            self.left.max(o.left),
            self.top.max(o.top),
            self.right.min(o.right),
            self.bottom.min(o.bottom),
        );
        if r.right <= r.left || r.bottom <= r.top {
            RectI::default()
        } else {
            r
        }
    }

    pub fn offset(&self, dx: i32, dy: i32) -> RectI {
        RectI::new(self.left + dx, self.top + dy, self.right + dx, self.bottom + dy)
    }

    pub fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }

    /// Squared distance from a point to the rect (0 inside).
    pub fn dist2(&self, x: i32, y: i32) -> i64 {
        let dx = if x < self.left {
            self.left - x
        } else if x >= self.right {
            x - self.right + 1
        } else {
            0
        } as i64;
        let dy = if y < self.top {
            self.top - y
        } else if y >= self.bottom {
            y - self.bottom + 1
        } else {
            0
        } as i64;
        dx * dx + dy * dy
    }
}

/// Normalise a drag between two pixels into a selection that includes both
/// end pixels (so a drag to the last column/row can select it), clamped to the
/// frame (`fw`×`fh`).
pub fn selection_from_drag(a: (i32, i32), b: (i32, i32), fw: u32, fh: u32) -> RectI {
    let r = RectI::from_corners(a, b);
    RectI::new(r.left, r.top, r.right + 1, r.bottom + 1).intersect(&RectI::new(0, 0, fw as i32, fh as i32))
}

/// Map a client-area pixel to frame coordinates at the pixel's centre. The
/// overlay covers exactly the captured area, so this is normally the identity
/// (+0.5); the scale only matters if the window ended up a different size.
pub fn client_to_frame(pt: (i32, i32), client: (u32, u32), frame: (u32, u32)) -> (f32, f32) {
    let sx = if client.0 > 0 {
        frame.0 as f32 / client.0 as f32
    } else {
        1.0
    };
    let sy = if client.1 > 0 {
        frame.1 as f32 / client.1 as f32
    } else {
        1.0
    };
    ((pt.0 as f32 + 0.5) * sx, (pt.1 as f32 + 0.5) * sy)
}

/// The frame pixel containing a frame-space point, clamped to the frame.
pub fn frame_pixel(p: (f32, f32), fw: u32, fh: u32) -> (u32, u32) {
    let x = (p.0.floor().max(0.0) as u32).min(fw.saturating_sub(1));
    let y = (p.1.floor().max(0.0) as u32).min(fh.saturating_sub(1));
    (x, y)
}

/// A monitor in frame coordinates with its DPI scale (1.0 = 96 dpi).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub rect: RectI,
    pub scale: f32,
}

/// The monitor containing (or nearest to) a frame point. Falls back to a
/// 100 %-scale monitor covering `fallback` when the list is empty.
pub fn monitor_at(monitors: &[Monitor], x: i32, y: i32, fallback: RectI) -> Monitor {
    monitors
        .iter()
        .min_by_key(|m| m.rect.dist2(x, y))
        .copied()
        .unwrap_or(Monitor {
            rect: fallback,
            scale: 1.0,
        })
}

/// Largest side of a polyline's bounding box (strokes smaller than a few
/// pixels are stray clicks).
pub fn path_extent(points: &[(f32, f32)]) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in points {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    (x1 - x0).max(y1 - y0)
}

/// Whether a new pointer sample is far enough from the last one to be kept
/// (thins mouse jitter so strokes stay small).
pub fn should_append(last: (f32, f32), p: (f32, f32), min_step: f32) -> bool {
    let (dx, dy) = (p.0 - last.0, p.1 - last.1);
    (dx * dx + dy * dy).sqrt() >= min_step
}

/// Top-left of a `w`×`h` box placed at `want`, pushed inside `bounds` (with
/// `margin`). If the box doesn't fit it sticks to the left/top edge.
pub fn clamp_box(want: (f32, f32), w: f32, h: f32, bounds: RectI, margin: f32) -> (f32, f32) {
    let min_x = bounds.left as f32 + margin;
    let min_y = bounds.top as f32 + margin;
    let max_x = bounds.right as f32 - margin - w;
    let max_y = bounds.bottom as f32 - margin - h;
    (want.0.min(max_x).max(min_x), want.1.min(max_y).max(min_y))
}

/// Position of a tooltip-like box next to the cursor: below-right by default,
/// flipped to the other side of the cursor when it would leave `bounds`.
pub fn place_near_cursor(cursor: (f32, f32), w: f32, h: f32, offset: (f32, f32), bounds: RectI) -> (f32, f32) {
    let mut x = cursor.0 + offset.0;
    let mut y = cursor.1 + offset.1;
    if x + w > bounds.right as f32 {
        x = cursor.0 - offset.0 - w;
    }
    if y + h > bounds.bottom as f32 {
        y = cursor.1 - offset.1 - h;
    }
    clamp_box((x, y), w, h, bounds, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_normalise_in_any_direction() {
        let want = RectI::new(10, 20, 110, 70);
        assert_eq!(RectI::from_corners((10, 20), (110, 70)), want);
        assert_eq!(RectI::from_corners((110, 70), (10, 20)), want);
        assert_eq!(RectI::from_corners((110, 20), (10, 70)), want);
        assert_eq!(RectI::from_corners((10, 70), (110, 20)), want);
        assert_eq!(want.width(), 100);
        assert_eq!(want.height(), 50);
    }

    #[test]
    fn drag_is_clamped_to_frame() {
        let r = selection_from_drag((-50, -10), (300, 5000), 200, 100);
        assert_eq!(r, RectI::new(0, 0, 200, 100));
        let none = selection_from_drag((300, 300), (400, 400), 200, 100);
        assert!(none.is_empty());
        // Both end pixels are included, whichever way the drag went.
        let r = selection_from_drag((109, 69), (10, 20), 200, 100);
        assert_eq!(r, RectI::new(10, 20, 110, 70));
        assert_eq!((r.width(), r.height()), (100, 50));
        // A click without movement is a 1x1 selection (rejected as a stray click).
        assert_eq!(selection_from_drag((5, 5), (5, 5), 200, 100).width(), 1);
    }

    #[test]
    fn intersect_and_contains() {
        let a = RectI::new(0, 0, 10, 10);
        let b = RectI::new(5, 5, 20, 20);
        assert_eq!(a.intersect(&b), RectI::new(5, 5, 10, 10));
        assert!(a.intersect(&RectI::new(10, 0, 20, 10)).is_empty());
        assert!(a.contains(0, 0) && a.contains(9, 9));
        assert!(!a.contains(10, 5) && !a.contains(-1, 5));
    }

    #[test]
    fn client_maps_to_pixel_centres() {
        assert_eq!(client_to_frame((0, 0), (100, 50), (100, 50)), (0.5, 0.5));
        assert_eq!(client_to_frame((99, 49), (100, 50), (100, 50)), (99.5, 49.5));
        // A window half the frame size maps through the scale.
        assert_eq!(client_to_frame((10, 10), (50, 25), (100, 50)), (21.0, 21.0));
        assert_eq!(frame_pixel((99.5, 49.5), 100, 50), (99, 49));
        assert_eq!(frame_pixel((-3.0, 400.0), 100, 50), (0, 49));
    }

    #[test]
    fn monitor_lookup_picks_containing_then_nearest() {
        // Primary 2560x1440 at the virtual origin, a 150 % monitor to the right
        // whose top is lower (dead band above it).
        let mons = [
            Monitor {
                rect: RectI::new(0, 0, 2560, 1440),
                scale: 1.0,
            },
            Monitor {
                rect: RectI::new(2560, 172, 4480, 1252),
                scale: 1.5,
            },
        ];
        let fb = RectI::new(0, 0, 4480, 1440);
        assert_eq!(monitor_at(&mons, 100, 100, fb).scale, 1.0);
        assert_eq!(monitor_at(&mons, 3000, 600, fb).scale, 1.5);
        // In the dead band above the second monitor: nearest is the second one.
        assert_eq!(monitor_at(&mons, 3500, 10, fb).scale, 1.5);
        assert_eq!(monitor_at(&[], 5, 5, fb).rect, fb);
    }

    #[test]
    fn stroke_helpers() {
        assert_eq!(path_extent(&[]), 0.0);
        assert_eq!(path_extent(&[(1.0, 1.0), (4.0, 2.0), (2.0, 9.0)]), 8.0);
        assert!(!should_append((0.0, 0.0), (1.0, 1.0), 2.0));
        assert!(should_append((0.0, 0.0), (2.0, 0.0), 2.0));
    }

    #[test]
    fn boxes_stay_on_their_monitor() {
        let mon = RectI::new(2560, 172, 4480, 1252);
        // Fits: unchanged.
        assert_eq!(clamp_box((3000.0, 500.0), 100.0, 40.0, mon, 8.0), (3000.0, 500.0));
        // Would overflow right/bottom: pushed back in.
        assert_eq!(clamp_box((4450.0, 1240.0), 100.0, 40.0, mon, 8.0), (4372.0, 1204.0));
        // Near the bottom-right corner the tooltip flips to the other side.
        let (x, y) = place_near_cursor((4470.0, 1245.0), 100.0, 50.0, (16.0, 18.0), mon);
        assert_eq!((x, y), (4354.0, 1177.0));
        // Normal case: below-right.
        let (x, y) = place_near_cursor((3000.0, 400.0), 100.0, 50.0, (16.0, 18.0), mon);
        assert_eq!((x, y), (3016.0, 418.0));
    }
}
