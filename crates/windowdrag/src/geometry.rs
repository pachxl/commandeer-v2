//! Pure drag / snap / tiling geometry. No Win32 calls live here — only plain
//! rect math on `RECT` / `POINT` — so all of it is unit-testable. The Win32
//! wrappers in `win`, `snap`, `hook`, `mover` and `hover` feed real window
//! rects into these functions.

use windows::Win32::Foundation::{POINT, RECT};

/// Smallest width/height a resize (or a tiled neighbour) may shrink to.
pub(crate) const MIN_SIZE: i32 = 120;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Move,
    Resize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// Which screen edge a window is snapped against (fills that half of the
/// monitor work area). The one edge NOT against a wall is the only edge a
/// resize may move — e.g. a `Right`-snapped window resizes from its left
/// edge only, keeping its snapped height. `None` = a normal, freely
/// resizable window (all four edges available, corner picked by quadrant).
///
/// Also used as a "virtual" snap to name a single edge of an unsnapped
/// window: `SnapKind::Right` ⇒ free edge = left, etc.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SnapKind {
    None,
    Left,
    Right,
    Top,
    Bottom,
}

impl SnapKind {
    /// The four real snap kinds (every edge of a window, by free edge).
    pub(crate) const EDGES: [SnapKind; 4] = [SnapKind::Left, SnapKind::Right, SnapKind::Top, SnapKind::Bottom];

    /// The single edge a resize may move for a snapped window.
    pub(crate) fn free_edge(self) -> Edges {
        match self {
            SnapKind::None => Edges::default(),
            SnapKind::Left => Edges {
                right: true,
                ..Edges::default()
            },
            SnapKind::Right => Edges {
                left: true,
                ..Edges::default()
            },
            SnapKind::Top => Edges {
                bottom: true,
                ..Edges::default()
            },
            SnapKind::Bottom => Edges {
                top: true,
                ..Edges::default()
            },
        }
    }
}

/// One window snapped flush against the resized target's free edge. Its
/// facing edge tracks the target's shared boundary (three edges stay fixed)
/// so shrinking the target grows the neighbour — tiling. `overlap` is how far
/// its facing edge is pushed past the boundary into the invisible-border
/// region, to shrink the visible gap; it's per-neighbour because border
/// insets can differ between windows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Neighbor {
    pub hwnd: isize,
    pub rect: RECT,
    pub overlap: i32,
}

/// Aero-Snap zone for a *moved* window: left/right halves, top = maximize,
/// and the four quarter corners.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SnapZone {
    Left,
    Right,
    Maximize,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Classify a window rect as snapped to a work-area edge: it fills the work
/// area in one dimension and sits against exactly one wall in the other.
pub(crate) fn classify_snap(rect: &RECT, work: &RECT) -> SnapKind {
    // Snapped windows align to the work area; allow a few px for the
    // invisible resize border GetWindowRect includes on Win10/11.
    const TOL: i32 = 10;
    let near = |a: i32, b: i32| (a - b).abs() <= TOL;
    let full_w = near(rect.left, work.left) && near(rect.right, work.right);
    let full_h = near(rect.top, work.top) && near(rect.bottom, work.bottom);
    if full_h && !full_w {
        if near(rect.left, work.left) {
            SnapKind::Left
        } else if near(rect.right, work.right) {
            SnapKind::Right
        } else {
            SnapKind::None
        }
    } else if full_w && !full_h {
        if near(rect.top, work.top) {
            SnapKind::Top
        } else if near(rect.bottom, work.bottom) {
            SnapKind::Bottom
        } else {
            SnapKind::None
        }
    } else {
        SnapKind::None
    }
}

/// True if `rect` covers the entire monitor rect (taskbar included) within a
/// 2 px tolerance — the size a fullscreen / borderless game takes.
pub(crate) fn covers_monitor(rect: &RECT, monitor: &RECT) -> bool {
    const TOL: i32 = 2;
    rect.left <= monitor.left + TOL
        && rect.top <= monitor.top + TOL
        && rect.right >= monitor.right - TOL
        && rect.bottom >= monitor.bottom - TOL
}

/// True if a window style has neither a full caption bar nor a resize frame.
pub(crate) fn is_borderless_style(style: u32, ws_caption: u32, ws_thickframe: u32) -> bool {
    let has_caption = style & ws_caption == ws_caption;
    let has_thickframe = style & ws_thickframe != 0;
    !(has_caption || has_thickframe)
}

/// Invisible-border insets: how far the window rect extends past the visible
/// (DWM extended-frame) bounds on each side.
pub(crate) fn insets(visible: &RECT, rect: &RECT) -> RECT {
    RECT {
        left: visible.left - rect.left,
        top: visible.top - rect.top,
        right: rect.right - visible.right,
        bottom: rect.bottom - visible.bottom,
    }
}

/// How far a tiled neighbour's facing edge is pushed past the shared
/// boundary: 3/4 of the combined invisible border on the shared side, which
/// leaves a visible gap of 1/4 of it. `ti` = target insets, `ni` = neighbour
/// insets.
pub(crate) fn neighbor_overlap(snap: SnapKind, ti: &RECT, ni: &RECT) -> i32 {
    match snap {
        SnapKind::Right => (ti.left + ni.right) * 3 / 4,
        SnapKind::Left => (ti.right + ni.left) * 3 / 4,
        SnapKind::Top => (ti.bottom + ni.top) * 3 / 4,
        SnapKind::Bottom => (ti.top + ni.bottom) * 3 / 4,
        SnapKind::None => 0,
    }
}

/// True if neighbour `nr` sits flush against `rect`'s free edge (named by
/// `snap`). GetWindowRect includes the ~7 px invisible border on both
/// windows, so two flush windows' facing edges can differ by ~2 borders.
pub(crate) fn is_flush(snap: SnapKind, rect: &RECT, nr: &RECT) -> bool {
    const TOL: i32 = 20;
    match snap {
        SnapKind::Right => (nr.right - rect.left).abs() <= TOL,
        SnapKind::Left => (nr.left - rect.right).abs() <= TOL,
        SnapKind::Top => (nr.top - rect.bottom).abs() <= TOL,
        SnapKind::Bottom => (nr.bottom - rect.top).abs() <= TOL,
        SnapKind::None => false,
    }
}

/// Probe points just outside `rect`'s free edge (named by `snap`), evenly
/// spaced along it. A full-height window beside a stack of two shorter ones
/// borders *both*, so the whole edge is sampled, not one midpoint. Inset a
/// little from the corners so a probe never straddles a perpendicular
/// neighbour.
pub(crate) fn neighbor_probes(snap: SnapKind, rect: &RECT) -> Vec<POINT> {
    const PROBE: i32 = 8;
    const SAMPLES: i32 = 48;
    const INSET: i32 = 6;
    if snap == SnapKind::None {
        return Vec::new();
    }
    let along_x = matches!(snap, SnapKind::Top | SnapKind::Bottom);
    let (start, end) = if along_x {
        (rect.left + INSET, rect.right - INSET)
    } else {
        (rect.top + INSET, rect.bottom - INSET)
    };
    if end <= start {
        return Vec::new();
    }
    (0..=SAMPLES)
        .map(|i| {
            let t = start + (end - start) * i / SAMPLES;
            match snap {
                SnapKind::Right => POINT {
                    x: rect.left - PROBE,
                    y: t,
                },
                SnapKind::Left => POINT {
                    x: rect.right + PROBE,
                    y: t,
                },
                SnapKind::Top => POINT {
                    x: t,
                    y: rect.bottom + PROBE,
                },
                // Bottom (None returned early above).
                _ => POINT {
                    x: t,
                    y: rect.top - PROBE,
                },
            }
        })
        .collect()
}

/// Whether neighbours `nbs` *cleanly* tile `rect`'s edge (named by `e`):
/// none overhangs past the edge and together they span all of it.
///
/// This is what keeps a quarter-tiled window's width fixed: window 2's bottom
/// edge is cleanly tiled by window 3 (same width, aligned), so it resizes;
/// but its left edge is shared with the full-height window 1, which overhangs
/// below window 2, so that edge stays locked (moving it would misalign
/// window 3).
pub(crate) fn is_clean_tile(e: SnapKind, rect: &RECT, nbs: &[RECT]) -> bool {
    const TOL: i32 = 24;
    if nbs.is_empty() {
        return false;
    }
    // The edge runs along the perpendicular axis: x for a Top/Bottom free
    // edge, y for Left/Right.
    let horizontal = matches!(e, SnapKind::Top | SnapKind::Bottom);
    let (w_start, w_end) = if horizontal {
        (rect.left, rect.right)
    } else {
        (rect.top, rect.bottom)
    };
    let mut cover_start = i32::MAX;
    let mut cover_end = i32::MIN;
    for nr in nbs {
        let (n_start, n_end) = if horizontal {
            (nr.left, nr.right)
        } else {
            (nr.top, nr.bottom)
        };
        // A neighbour that spills past our edge is shared with other windows
        // too (a full-height window beside a half-height one) — moving it
        // would misalign them, so this edge isn't cleanly tileable.
        if n_start < w_start - TOL || n_end > w_end + TOL {
            return false;
        }
        cover_start = cover_start.min(n_start);
        cover_end = cover_end.max(n_end);
    }
    // The neighbours must span our whole edge, or resizing would leave a gap.
    cover_start <= w_start + TOL && cover_end >= w_end - TOL
}

/// The (possibly clamped) target edges `(l, t, r, b)` plus each neighbour's
/// `(hwnd, rect)` to apply.
pub(crate) type NeighborPlan = ((i32, i32, i32, i32), Vec<(isize, RECT)>);

/// Given the target's resized edges `(tl, tt, tr, tb)`, move every
/// neighbour's facing edge to the shared boundary (keeping their other three
/// edges), and clamp the boundary so neither the target nor *any* neighbour
/// drops below `MIN_SIZE`.
pub(crate) fn coordinate_neighbors(
    snap: SnapKind,
    neighbors: &[Neighbor],
    tl: i32,
    tt: i32,
    tr: i32,
    tb: i32,
) -> NeighborPlan {
    // The target's free edge sits at the shared boundary `b`; each
    // neighbour's facing edge is pushed its own `overlap` past it (into the
    // invisible border) so the visible gap shrinks. Use `.max(lo).min(hi)`
    // rather than `.clamp(lo, hi)`: if the combined span is too small the
    // bounds cross and `clamp` would panic — this degrades gracefully
    // instead. The boundary is clamped against the *tightest* neighbour so
    // none collapses.
    match snap {
        // Target free edge = left; neighbours are the windows on the left
        // (facing edge = their right). Boundary = shared vertical line.
        SnapKind::Right => {
            let lo = neighbors
                .iter()
                .map(|n| n.rect.left + MIN_SIZE)
                .max()
                .unwrap_or(i32::MIN);
            let b = tl.max(lo).min(tr - MIN_SIZE);
            let nrects = neighbors
                .iter()
                .map(|n| {
                    (
                        n.hwnd,
                        RECT {
                            left: n.rect.left,
                            top: n.rect.top,
                            right: b + n.overlap,
                            bottom: n.rect.bottom,
                        },
                    )
                })
                .collect();
            ((b, tt, tr, tb), nrects)
        }
        // Free edge = right; neighbours on the right (facing = their left).
        SnapKind::Left => {
            let hi = neighbors
                .iter()
                .map(|n| n.rect.right - MIN_SIZE)
                .min()
                .unwrap_or(i32::MAX);
            let b = tr.max(tl + MIN_SIZE).min(hi);
            let nrects = neighbors
                .iter()
                .map(|n| {
                    (
                        n.hwnd,
                        RECT {
                            left: b - n.overlap,
                            top: n.rect.top,
                            right: n.rect.right,
                            bottom: n.rect.bottom,
                        },
                    )
                })
                .collect();
            ((tl, tt, b, tb), nrects)
        }
        // Free edge = bottom; neighbours below (facing = their top).
        SnapKind::Top => {
            let hi = neighbors
                .iter()
                .map(|n| n.rect.bottom - MIN_SIZE)
                .min()
                .unwrap_or(i32::MAX);
            let b = tb.max(tt + MIN_SIZE).min(hi);
            let nrects = neighbors
                .iter()
                .map(|n| {
                    (
                        n.hwnd,
                        RECT {
                            left: n.rect.left,
                            top: b - n.overlap,
                            right: n.rect.right,
                            bottom: n.rect.bottom,
                        },
                    )
                })
                .collect();
            ((tl, tt, tr, b), nrects)
        }
        // Free edge = top; neighbours above (facing = their bottom).
        SnapKind::Bottom => {
            let lo = neighbors
                .iter()
                .map(|n| n.rect.top + MIN_SIZE)
                .max()
                .unwrap_or(i32::MIN);
            let b = tt.max(lo).min(tb - MIN_SIZE);
            let nrects = neighbors
                .iter()
                .map(|n| {
                    (
                        n.hwnd,
                        RECT {
                            left: n.rect.left,
                            top: n.rect.top,
                            right: n.rect.right,
                            bottom: b + n.overlap,
                        },
                    )
                })
                .collect();
            ((tl, b, tr, tb), nrects)
        }
        SnapKind::None => ((tl, tt, tr, tb), Vec::new()),
    }
}

/// Which snap zone the cursor is in while moving a window, or None — same
/// regions as dragging a title bar in Windows: side edges give halves,
/// corners give quarters, the top edge maximizes.
pub(crate) fn snap_zone(p: POINT, work: RECT) -> Option<SnapZone> {
    // Trigger band along each screen edge. Generous so a fast drag lands in
    // it well before the cursor reaches the edge — on multi-monitor setups
    // that means you can snap without slowing down to avoid overshooting
    // onto the next display.
    const EDGE: i32 = 160;
    const CORNER: i32 = 100; // how far along an edge still counts as a corner
    let near_left = p.x <= work.left + EDGE;
    let near_right = p.x >= work.right - EDGE;
    let near_top = p.y <= work.top + EDGE;
    if near_left {
        if p.y <= work.top + CORNER {
            Some(SnapZone::TopLeft)
        } else if p.y >= work.bottom - CORNER {
            Some(SnapZone::BottomLeft)
        } else {
            Some(SnapZone::Left)
        }
    } else if near_right {
        if p.y <= work.top + CORNER {
            Some(SnapZone::TopRight)
        } else if p.y >= work.bottom - CORNER {
            Some(SnapZone::BottomRight)
        } else {
            Some(SnapZone::Right)
        }
    } else if near_top {
        Some(SnapZone::Maximize)
    } else {
        None
    }
}

/// The target window rect for a snap zone — a half / quarter / full split of
/// the work area, offset by the window's invisible border so the visible
/// edges line up. `fill_x` overrides the interior vertical boundary of a
/// half-snap so it fills the space beside an already-snapped window. The
/// bool marks a full-screen (maximize) target (drawn with square corners);
/// `Maximize` uses the OS maximize on commit, this rect is only for preview.
pub(crate) fn zone_rect(zone: SnapZone, work: RECT, border: RECT, fill_x: Option<i32>) -> (RECT, bool) {
    let midx = (work.left + work.right) / 2;
    let midy = (work.top + work.bottom) / 2;
    // For a left/right half, the interior edge fills up to an existing
    // neighbour when there is one; otherwise it's the midpoint.
    let bound = fill_x.unwrap_or(midx);
    let (bl, bt, br, bb) = (border.left, border.top, border.right, border.bottom);
    let mk = |l: i32, t: i32, r: i32, b: i32| RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    };
    match zone {
        SnapZone::Left => (mk(work.left - bl, work.top - bt, bound + br, work.bottom + bb), false),
        SnapZone::Right => (mk(bound - bl, work.top - bt, work.right + br, work.bottom + bb), false),
        SnapZone::Maximize => (mk(work.left, work.top, work.right, work.bottom), true),
        SnapZone::TopLeft => (mk(work.left - bl, work.top - bt, midx + br, midy + bb), false),
        SnapZone::TopRight => (mk(midx - bl, work.top - bt, work.right + br, midy + bb), false),
        SnapZone::BottomLeft => (mk(work.left - bl, midy - bt, midx + br, work.bottom + bb), false),
        SnapZone::BottomRight => (mk(midx - bl, midy - bt, work.right + br, work.bottom + bb), false),
    }
}

/// For a half-snap, where to probe for an already-snapped occupant of the
/// opposite half, and which snap kind that occupant must have. Probes 3/4 of
/// the way across, so a half-height quarter won't be mistaken for a full
/// column. `None` for zones that never fill.
pub(crate) fn fill_probe(zone: SnapZone, work: RECT) -> Option<(POINT, SnapKind)> {
    let w = work.right - work.left;
    let (probe_x, want) = match zone {
        SnapZone::Left => (work.left + w * 3 / 4, SnapKind::Right),
        SnapZone::Right => (work.left + w / 4, SnapKind::Left),
        _ => return None,
    };
    Some((
        POINT {
            x: probe_x,
            y: (work.top + work.bottom) / 2,
        },
        want,
    ))
}

/// 2x2 quadrants: the grabbed corner follows the cursor. Left half drives
/// the left edge, right half the right edge; top half the top edge, bottom
/// half the bottom edge. Every grab resolves to exactly one horizontal and
/// one vertical edge, so there's no dead center.
pub(crate) fn pick_edges(px: i32, py: i32, r: &RECT) -> Edges {
    let w = (r.right - r.left).max(1);
    let h = (r.bottom - r.top).max(1);
    let rx = px - r.left;
    let ry = py - r.top;
    let mut e = Edges::default();
    if rx < w / 2 {
        e.left = true;
    } else {
        e.right = true;
    }
    if ry < h / 2 {
        e.top = true;
    } else {
        e.bottom = true;
    }
    e
}

/// Distance from the cursor to the edge whose free edge is `e` — used to
/// pick which of a window's tileable edges a resize grabs.
pub(crate) fn edge_dist(e: SnapKind, px: i32, py: i32, r: &RECT) -> i32 {
    match e {
        SnapKind::Right => px - r.left, // free edge = left
        SnapKind::Left => r.right - px, // free edge = right
        SnapKind::Bottom => py - r.top, // free edge = top
        SnapKind::Top => r.bottom - py, // free edge = bottom
        SnapKind::None => i32::MAX,
    }
}

/// Resolve the target frame (x, y, w, h) for the current cursor position.
pub(crate) fn compute_target(
    mode: Mode,
    sx: i32,
    sy: i32,
    r: RECT,
    edges: Edges,
    cx: i32,
    cy: i32,
) -> (i32, i32, i32, i32) {
    let dx = cx - sx;
    let dy = cy - sy;
    match mode {
        Mode::Move => (r.left + dx, r.top + dy, r.right - r.left, r.bottom - r.top),
        Mode::Resize => {
            let mut left = r.left;
            let mut top = r.top;
            let mut right = r.right;
            let mut bottom = r.bottom;
            // Only the selected edges move. For a snapped window the grab
            // sets `edges` to just the single free edge, so the snapped
            // dimension is left untouched automatically.
            if edges.left {
                left = r.left + dx;
            }
            if edges.right {
                right = r.right + dx;
            }
            if edges.top {
                top = r.top + dy;
            }
            if edges.bottom {
                bottom = r.bottom + dy;
            }
            if right - left < MIN_SIZE {
                if edges.left {
                    left = right - MIN_SIZE;
                } else {
                    right = left + MIN_SIZE;
                }
            }
            if bottom - top < MIN_SIZE {
                if edges.top {
                    top = bottom - MIN_SIZE;
                } else {
                    bottom = top + MIN_SIZE;
                }
            }
            (left, top, right - left, bottom - top)
        }
    }
}

/// Mover dead-zone: true if the new frame differs from the last applied one
/// by at most 1 px in every component (absorbs high-polling-mouse tremor).
pub(crate) fn within_dead_zone(last: Option<(i32, i32, i32, i32)>, f: (i32, i32, i32, i32)) -> bool {
    let (x, y, w, h) = f;
    matches!(last, Some((ax, ay, aw, ah))
        if (x - ax).abs() <= 1 && (y - ay).abs() <= 1
            && (w - aw).abs() <= 1 && (h - ah).abs() <= 1)
}

/// Hover-indicator active region `(horizontal, vertical)`: 0 = min-edge
/// (left / top) half, 1 = max-edge (right / bottom) half, 2 = the whole
/// span. A normal window keys off the cursor's quadrant; a snapped window
/// highlights the half on its free-edge side.
pub(crate) fn indicator_region(sk: SnapKind, p: POINT, wr: &RECT) -> (i32, i32) {
    match sk {
        SnapKind::None => {
            let midx = wr.left + (wr.right - wr.left) / 2;
            let midy = wr.top + (wr.bottom - wr.top) / 2;
            (if p.x < midx { 0 } else { 1 }, if p.y < midy { 0 } else { 1 })
        }
        SnapKind::Left => (1, 2),   // free edge = right
        SnapKind::Right => (0, 2),  // free edge = left
        SnapKind::Top => (2, 1),    // free edge = bottom
        SnapKind::Bottom => (2, 0), // free edge = top
    }
}

/// True if pixel (x, y) falls outside the window's rounded corner of radius
/// `r` — so it's painted fully transparent and the overlay's corners match
/// the window's.
pub(crate) fn rounded_out(x: i32, y: i32, w: i32, h: i32, r: i32) -> bool {
    if r <= 0 {
        return false;
    }
    let cx = if x < r {
        r
    } else if x >= w - r {
        w - 1 - r
    } else {
        return false;
    };
    let cy = if y < r {
        r
    } else if y >= h - r {
        h - 1 - r
    } else {
        return false;
    };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy > r * r
}

/// Fill a top-down `w`×`h` premultiplied-BGRA buffer for the hover overlay.
/// The dim is pure black, so premultiplied colour channels are 0 and every
/// pixel is just `alpha << 24`; the active region (matching `ah`/`av`, where
/// 2 means "either side") gets `active_alpha`, the rest `inactive_alpha`,
/// and pixels outside the rounded corners are fully transparent.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_indicator(
    px: &mut [u32],
    w: i32,
    h: i32,
    ah: i32,
    av: i32,
    radius: i32,
    active_alpha: u8,
    inactive_alpha: u8,
) {
    let midx = w / 2;
    let midy = h / 2;
    for y in 0..h {
        let qv = if y < midy { 0 } else { 1 };
        let v_active = av == 2 || av == qv;
        for x in 0..w {
            let alpha = if rounded_out(x, y, w, h, radius) {
                0u32
            } else {
                let qh = if x < midx { 0 } else { 1 };
                if v_active && (ah == 2 || ah == qh) {
                    active_alpha as u32
                } else {
                    inactive_alpha as u32
                }
            };
            px[(y * w + x) as usize] = alpha << 24;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rr: i32, b: i32) -> RECT {
        RECT {
            left: l,
            top: t,
            right: rr,
            bottom: b,
        }
    }
    fn p(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }
    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    #[test]
    fn free_edge_is_opposite_the_wall() {
        assert_eq!(SnapKind::None.free_edge(), Edges::default());
        assert!(SnapKind::Left.free_edge().right);
        assert!(SnapKind::Right.free_edge().left);
        assert!(SnapKind::Top.free_edge().bottom);
        assert!(SnapKind::Bottom.free_edge().top);
        for k in SnapKind::EDGES {
            let e = k.free_edge();
            let n = [e.left, e.right, e.top, e.bottom].iter().filter(|b| **b).count();
            assert_eq!(n, 1);
        }
    }

    #[test]
    fn classify_snap_halves() {
        // Left half with ~7px invisible border overhang.
        assert_eq!(classify_snap(&r(-7, 0, 967, 1047), &WORK), SnapKind::Left);
        assert_eq!(classify_snap(&r(953, 0, 1927, 1047), &WORK), SnapKind::Right);
        assert_eq!(classify_snap(&r(-7, 0, 1927, 527), &WORK), SnapKind::Top);
        assert_eq!(classify_snap(&r(-7, 513, 1927, 1047), &WORK), SnapKind::Bottom);
        // Full screen (both dims) and floating windows aren't snapped.
        assert_eq!(classify_snap(&r(-7, 0, 1927, 1047), &WORK), SnapKind::None);
        assert_eq!(classify_snap(&r(100, 100, 900, 700), &WORK), SnapKind::None);
        // Full height but touching neither wall.
        assert_eq!(classify_snap(&r(300, 0, 900, 1040), &WORK), SnapKind::None);
        // Just outside tolerance.
        assert_eq!(classify_snap(&r(-11, 0, 960, 1040), &WORK), SnapKind::None);
    }

    #[test]
    fn fullscreen_geometry() {
        let mon = r(0, 0, 1920, 1080);
        assert!(covers_monitor(&r(0, 0, 1920, 1080), &mon));
        assert!(covers_monitor(&r(2, 2, 1918, 1078), &mon));
        assert!(!covers_monitor(&r(0, 0, 1920, 1040), &mon)); // work area only
        assert!(!covers_monitor(&r(3, 0, 1920, 1080), &mon));
        const CAP: u32 = 0x00C0_0000;
        const THICK: u32 = 0x0004_0000;
        assert!(is_borderless_style(0x8000_0000, CAP, THICK)); // WS_POPUP
        assert!(!is_borderless_style(CAP, CAP, THICK));
        assert!(!is_borderless_style(THICK, CAP, THICK));
        // WS_BORDER alone (half of WS_CAPTION) still counts as borderless.
        assert!(is_borderless_style(0x0080_0000, CAP, THICK));
    }

    #[test]
    fn insets_and_overlap() {
        let rect = r(93, 100, 907, 707);
        let vis = r(100, 100, 900, 700);
        let i = insets(&vis, &rect);
        assert_eq!((i.left, i.top, i.right, i.bottom), (7, 0, 7, 7));
        let ni = r(7, 0, 7, 7);
        assert_eq!(neighbor_overlap(SnapKind::Right, &i, &ni), 10); // (7+7)*3/4
        assert_eq!(neighbor_overlap(SnapKind::Top, &i, &ni), 5); // (7+0)*3/4
        assert_eq!(neighbor_overlap(SnapKind::Bottom, &i, &ni), 5);
        assert_eq!(neighbor_overlap(SnapKind::None, &i, &ni), 0);
    }

    #[test]
    fn flush_detection() {
        let t = r(953, 0, 1927, 1047);
        assert!(is_flush(SnapKind::Right, &t, &r(-7, 0, 967, 1047)));
        assert!(!is_flush(SnapKind::Right, &t, &r(-7, 0, 900, 1047)));
        assert!(is_flush(SnapKind::Left, &r(0, 0, 960, 1040), &r(953, 0, 1920, 1040)));
        assert!(is_flush(SnapKind::Top, &r(0, 0, 1920, 520), &r(0, 513, 1920, 1040)));
        assert!(is_flush(SnapKind::Bottom, &r(0, 520, 1920, 1040), &r(0, 0, 1920, 527)));
        assert!(!is_flush(SnapKind::None, &t, &t));
    }

    #[test]
    fn probes_sample_whole_edge_outside_it() {
        let t = r(100, 200, 500, 800);
        let ps = neighbor_probes(SnapKind::Right, &t);
        assert_eq!(ps.len(), 49);
        assert!(ps.iter().all(|q| q.x == 92));
        assert_eq!(ps.first().unwrap().y, 206);
        assert_eq!(ps.last().unwrap().y, 794);
        let ps = neighbor_probes(SnapKind::Top, &t);
        assert!(ps.iter().all(|q| q.y == 808));
        assert_eq!((ps[0].x, ps[48].x), (106, 494));
        assert!(neighbor_probes(SnapKind::Left, &t).iter().all(|q| q.x == 508));
        assert!(neighbor_probes(SnapKind::Bottom, &t).iter().all(|q| q.y == 192));
        assert!(neighbor_probes(SnapKind::None, &t).is_empty());
        // Degenerate edge (shorter than the corner insets).
        assert!(neighbor_probes(SnapKind::Right, &r(0, 0, 100, 10)).is_empty());
    }

    #[test]
    fn clean_tile() {
        // Window 2 = top-right quarter; window 3 = bottom-right quarter.
        let w2 = r(953, 0, 1927, 527);
        let w3 = r(953, 513, 1927, 1047);
        let w1 = r(-7, 0, 967, 1047); // full-height left half
                                      // w2's bottom edge is cleanly tiled by w3.
        assert!(is_clean_tile(SnapKind::Top, &w2, &[w3]));
        // w2's left edge borders w1, which overhangs below w2 → locked.
        assert!(!is_clean_tile(SnapKind::Right, &w2, &[w1]));
        // w1's right edge is covered by w2 + w3 together.
        assert!(is_clean_tile(SnapKind::Left, &w1, &[w2, w3]));
        // Only w2 covers half of w1's edge → gap → not clean.
        assert!(!is_clean_tile(SnapKind::Left, &w1, &[w2]));
        assert!(!is_clean_tile(SnapKind::Left, &w1, &[]));
    }

    fn nb(hwnd: isize, rect: RECT, overlap: i32) -> Neighbor {
        Neighbor { hwnd, rect, overlap }
    }

    #[test]
    fn coordinate_right_snapped_target() {
        // Target on the right, free edge = left; neighbours on the left.
        let n = [nb(1, r(0, 0, 960, 520), 10), nb(2, r(0, 520, 960, 1040), 4)];
        let ((l, t, rr, b), plan) = coordinate_neighbors(SnapKind::Right, &n, 800, 0, 1920, 1040);
        assert_eq!((l, t, rr, b), (800, 0, 1920, 1040));
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].0, 1);
        assert_eq!(plan[0].1.right, 810);
        assert_eq!(plan[1].1.right, 804);
        assert_eq!((plan[0].1.left, plan[0].1.top, plan[0].1.bottom), (0, 0, 520));
        // Clamped so the neighbour keeps MIN_SIZE.
        let ((l, ..), plan) = coordinate_neighbors(SnapKind::Right, &n, 50, 0, 1920, 1040);
        assert_eq!(l, MIN_SIZE);
        assert_eq!(plan[0].1.right, MIN_SIZE + 10);
        // Clamped so the target keeps MIN_SIZE.
        let ((l, ..), _) = coordinate_neighbors(SnapKind::Right, &n, 1900, 0, 1920, 1040);
        assert_eq!(l, 1920 - MIN_SIZE);
    }

    #[test]
    fn coordinate_left_top_bottom() {
        let n = [nb(7, r(960, 0, 1920, 1040), 3)];
        let ((_, _, rr, _), plan) = coordinate_neighbors(SnapKind::Left, &n, 0, 0, 1000, 1040);
        assert_eq!(rr, 1000);
        assert_eq!(plan[0].1.left, 997);
        let ((_, _, rr, _), _) = coordinate_neighbors(SnapKind::Left, &n, 0, 0, 1900, 1040);
        assert_eq!(rr, 1920 - MIN_SIZE);
        let ((_, _, rr, _), _) = coordinate_neighbors(SnapKind::Left, &n, 0, 0, 10, 1040);
        assert_eq!(rr, MIN_SIZE);

        let n = [nb(8, r(0, 520, 1920, 1040), 5)];
        let ((_, _, _, b), plan) = coordinate_neighbors(SnapKind::Top, &n, 0, 0, 1920, 600);
        assert_eq!(b, 600);
        assert_eq!(plan[0].1.top, 595);
        let ((_, _, _, b), _) = coordinate_neighbors(SnapKind::Top, &n, 0, 0, 1920, 1030);
        assert_eq!(b, 1040 - MIN_SIZE);

        let n = [nb(9, r(0, 0, 1920, 520), 5)];
        let ((_, t, _, _), plan) = coordinate_neighbors(SnapKind::Bottom, &n, 0, 400, 1920, 1040);
        assert_eq!(t, 400);
        assert_eq!(plan[0].1.bottom, 405);
        let ((_, t, _, _), _) = coordinate_neighbors(SnapKind::Bottom, &n, 0, 10, 1920, 1040);
        assert_eq!(t, MIN_SIZE);

        let (edges, plan) = coordinate_neighbors(SnapKind::None, &n, 1, 2, 3, 4);
        assert_eq!(edges, (1, 2, 3, 4));
        assert!(plan.is_empty());
    }

    #[test]
    fn coordinate_never_panics_on_crossed_bounds() {
        // Neighbour + target too small to both keep MIN_SIZE: no panic.
        let n = [nb(1, r(0, 0, 100, 500), 0)];
        let ((l, _, rr, _), _) = coordinate_neighbors(SnapKind::Right, &n, 50, 0, 150, 500);
        assert_eq!(l, 150 - MIN_SIZE);
        assert_eq!(rr, 150);
    }

    #[test]
    fn snap_zones() {
        assert_eq!(snap_zone(p(960, 500), WORK), None);
        assert_eq!(snap_zone(p(160, 500), WORK), Some(SnapZone::Left));
        assert_eq!(snap_zone(p(161, 500), WORK), None);
        assert_eq!(snap_zone(p(1760, 500), WORK), Some(SnapZone::Right));
        assert_eq!(snap_zone(p(1759, 500), WORK), None);
        assert_eq!(snap_zone(p(960, 160), WORK), Some(SnapZone::Maximize));
        assert_eq!(snap_zone(p(960, 161), WORK), None);
        assert_eq!(snap_zone(p(10, 100), WORK), Some(SnapZone::TopLeft));
        assert_eq!(snap_zone(p(10, 101), WORK), Some(SnapZone::Left));
        assert_eq!(snap_zone(p(10, 940), WORK), Some(SnapZone::BottomLeft));
        assert_eq!(snap_zone(p(1910, 5), WORK), Some(SnapZone::TopRight));
        assert_eq!(snap_zone(p(1910, 1039), WORK), Some(SnapZone::BottomRight));
        // Secondary monitor with negative origin.
        let w2 = r(-1920, 0, 0, 1040);
        assert_eq!(snap_zone(p(-1900, 500), w2), Some(SnapZone::Left));
        assert_eq!(snap_zone(p(-10, 500), w2), Some(SnapZone::Right));
    }

    #[test]
    fn zone_rects_offset_by_border() {
        let b = r(7, 0, 7, 7);
        let (rc, max) = zone_rect(SnapZone::Left, WORK, b, None);
        assert!(!max);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (-7, 0, 967, 1047));
        let (rc, _) = zone_rect(SnapZone::Right, WORK, b, None);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (953, 0, 1927, 1047));
        let (rc, _) = zone_rect(SnapZone::Left, WORK, b, Some(1200));
        assert_eq!(rc.right, 1207);
        let (rc, _) = zone_rect(SnapZone::Right, WORK, b, Some(700));
        assert_eq!(rc.left, 693);
        let (rc, max) = zone_rect(SnapZone::Maximize, WORK, b, Some(5));
        assert!(max);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (0, 0, 1920, 1040));
        let (rc, _) = zone_rect(SnapZone::TopLeft, WORK, b, Some(5));
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (-7, 0, 967, 527));
        let (rc, _) = zone_rect(SnapZone::TopRight, WORK, b, None);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (953, 0, 1927, 527));
        let (rc, _) = zone_rect(SnapZone::BottomLeft, WORK, b, None);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (-7, 520, 967, 1047));
        let (rc, _) = zone_rect(SnapZone::BottomRight, WORK, b, None);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (953, 520, 1927, 1047));
    }

    #[test]
    fn fill_probe_points() {
        let (pt, want) = fill_probe(SnapZone::Left, WORK).unwrap();
        assert_eq!((pt.x, pt.y, want), (1440, 520, SnapKind::Right));
        let (pt, want) = fill_probe(SnapZone::Right, WORK).unwrap();
        assert_eq!((pt.x, pt.y, want), (480, 520, SnapKind::Left));
        assert!(fill_probe(SnapZone::TopLeft, WORK).is_none());
        assert!(fill_probe(SnapZone::Maximize, WORK).is_none());
    }

    #[test]
    fn quadrant_edges() {
        let w = r(100, 100, 500, 400);
        let e = pick_edges(150, 150, &w);
        assert!(e.left && e.top && !e.right && !e.bottom);
        let e = pick_edges(450, 350, &w);
        assert!(e.right && e.bottom && !e.left && !e.top);
        let e = pick_edges(300, 250, &w); // exact centre → right/bottom
        assert!(e.right && e.bottom);
        let e = pick_edges(299, 249, &w);
        assert!(e.left && e.top);
        // Degenerate rect doesn't divide by zero.
        let e = pick_edges(0, 0, &r(0, 0, 0, 0));
        assert!(e.right && e.bottom);
    }

    #[test]
    fn edge_distances() {
        let w = r(100, 100, 500, 400);
        assert_eq!(edge_dist(SnapKind::Right, 130, 200, &w), 30);
        assert_eq!(edge_dist(SnapKind::Left, 130, 200, &w), 370);
        assert_eq!(edge_dist(SnapKind::Bottom, 130, 120, &w), 20);
        assert_eq!(edge_dist(SnapKind::Top, 130, 120, &w), 280);
        assert_eq!(edge_dist(SnapKind::None, 0, 0, &w), i32::MAX);
    }

    #[test]
    fn move_target_follows_cursor() {
        let w = r(100, 100, 500, 400);
        let f = compute_target(Mode::Move, 200, 150, w, Edges::default(), 260, 90);
        assert_eq!(f, (160, 40, 400, 300));
    }

    #[test]
    fn resize_target_moves_selected_edges_only() {
        let w = r(100, 100, 500, 400);
        let br = Edges {
            right: true,
            bottom: true,
            ..Edges::default()
        };
        assert_eq!(
            compute_target(Mode::Resize, 450, 350, w, br, 500, 300),
            (100, 100, 450, 250)
        );
        let tl = Edges {
            left: true,
            top: true,
            ..Edges::default()
        };
        assert_eq!(
            compute_target(Mode::Resize, 150, 150, w, tl, 100, 120),
            (50, 70, 450, 330)
        );
        // Snapped free edge: only the left edge moves.
        assert_eq!(
            compute_target(Mode::Resize, 150, 150, w, SnapKind::Right.free_edge(), 200, 999),
            (150, 100, 350, 300)
        );
    }

    #[test]
    fn resize_clamps_to_min_size() {
        let w = r(100, 100, 500, 400);
        let br = Edges {
            right: true,
            bottom: true,
            ..Edges::default()
        };
        // Drag far past the opposite edges: anchored at top-left.
        assert_eq!(
            compute_target(Mode::Resize, 450, 350, w, br, -1000, -1000),
            (100, 100, MIN_SIZE, MIN_SIZE)
        );
        let tl = Edges {
            left: true,
            top: true,
            ..Edges::default()
        };
        // Anchored at bottom-right.
        assert_eq!(
            compute_target(Mode::Resize, 150, 150, w, tl, 5000, 5000),
            (500 - MIN_SIZE, 400 - MIN_SIZE, MIN_SIZE, MIN_SIZE)
        );
    }

    #[test]
    fn dead_zone() {
        assert!(!within_dead_zone(None, (0, 0, 10, 10)));
        assert!(within_dead_zone(Some((0, 0, 10, 10)), (1, -1, 11, 9)));
        assert!(!within_dead_zone(Some((0, 0, 10, 10)), (2, 0, 10, 10)));
        assert!(!within_dead_zone(Some((0, 0, 10, 10)), (0, 0, 10, 12)));
    }

    #[test]
    fn indicator_regions() {
        let w = r(0, 0, 400, 300);
        assert_eq!(indicator_region(SnapKind::None, p(10, 10), &w), (0, 0));
        assert_eq!(indicator_region(SnapKind::None, p(390, 10), &w), (1, 0));
        assert_eq!(indicator_region(SnapKind::None, p(10, 290), &w), (0, 1));
        assert_eq!(indicator_region(SnapKind::None, p(200, 150), &w), (1, 1));
        assert_eq!(indicator_region(SnapKind::Left, p(0, 0), &w), (1, 2));
        assert_eq!(indicator_region(SnapKind::Right, p(0, 0), &w), (0, 2));
        assert_eq!(indicator_region(SnapKind::Top, p(0, 0), &w), (2, 1));
        assert_eq!(indicator_region(SnapKind::Bottom, p(0, 0), &w), (2, 0));
    }

    #[test]
    fn rounded_corners() {
        // No radius → never clipped.
        assert!(!rounded_out(0, 0, 100, 100, 0));
        // Corner pixels clipped, edge midpoints and interior kept.
        assert!(rounded_out(0, 0, 100, 100, 8));
        assert!(rounded_out(99, 0, 100, 100, 8));
        assert!(rounded_out(0, 99, 100, 100, 8));
        assert!(rounded_out(99, 99, 100, 100, 8));
        assert!(!rounded_out(50, 0, 100, 100, 8));
        assert!(!rounded_out(0, 50, 100, 100, 8));
        assert!(!rounded_out(8, 8, 100, 100, 8));
        assert!(!rounded_out(8, 0, 100, 100, 8)); // on the arc's tangent
    }

    #[test]
    fn indicator_bitmap() {
        let (w, h) = (20, 10);
        let mut px = vec![0xDEAD_BEEFu32; (w * h) as usize];
        // Active = top-right quadrant, no rounding.
        fill_indicator(&mut px, w, h, 1, 0, 0, 26, 84);
        let at = |x: i32, y: i32| px[(y * w + x) as usize];
        assert_eq!(at(15, 2), 26 << 24);
        assert_eq!(at(2, 2), 84 << 24);
        assert_eq!(at(15, 7), 84 << 24);
        assert_eq!(at(2, 7), 84 << 24);
        // Uniform preview (2,2) with rounding: corners transparent.
        fill_indicator(&mut px, w, h, 2, 2, 3, 110, 110);
        let at = |x: i32, y: i32| px[(y * w + x) as usize];
        assert_eq!(at(0, 0), 0);
        assert_eq!(at(19, 9), 0);
        assert_eq!(at(10, 5), 110 << 24);
        assert!(px.iter().all(|&v| v == 0 || v == 110 << 24));
    }
}
