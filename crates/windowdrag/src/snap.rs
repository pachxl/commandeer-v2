//! Win32 side of snapping and tiling: discovering flush neighbours along an
//! edge, the clean-tiled-edge test, and the Aero-Snap "fill the remaining
//! space" probe. The math lives in `geometry`.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetWindowRect, WindowFromPoint, GA_ROOT};

use crate::geometry::{self, SnapKind, SnapZone};
use crate::win::{is_draggable_root, snap_kind, visible_bounds};

/// Every distinct window snapped flush along the target's free edge. The
/// free edge is sampled at many points just outside it (not one midpoint):
/// a full-height window beside a stack of two shorter ones borders *both*,
/// and both must tile. `WindowFromPoint` respects Z-order, so only the
/// windows actually visible against the edge are picked up. Deduped by HWND.
pub(crate) unsafe fn find_neighbors(snap: SnapKind, rect: &RECT, self_hwnd: HWND) -> Vec<(HWND, RECT)> {
    let mut out: Vec<(HWND, RECT)> = Vec::new();
    for probe in geometry::neighbor_probes(snap, rect) {
        let root = GetAncestor(WindowFromPoint(probe), GA_ROOT);
        if root == self_hwnd || !is_draggable_root(root) {
            continue;
        }
        if out.iter().any(|(h, _)| *h == root) {
            continue;
        }
        let mut nr = RECT::default();
        if GetWindowRect(root, &mut nr).is_err() {
            continue;
        }
        if geometry::is_flush(snap, rect, &nr) {
            out.push((root, nr));
        }
    }
    out
}

/// If the window's edge (named by the virtual `SnapKind` whose free edge is
/// that edge) is shared with flush neighbours that *cleanly* tile it — they
/// span the whole edge and none overhangs past it — return those neighbours.
/// Screen-border edges have no neighbour and are never resizable this way.
pub(crate) unsafe fn clean_tile_edge(e: SnapKind, rect: &RECT, self_hwnd: HWND) -> Option<Vec<(HWND, RECT)>> {
    let nb = find_neighbors(e, rect, self_hwnd);
    let rects: Vec<RECT> = nb.iter().map(|(_, r)| *r).collect();
    if geometry::is_clean_tile(e, rect, &rects) {
        Some(nb)
    } else {
        None
    }
}

/// The interior vertical boundary a half-snap should fill up to, if a window
/// is already snapped against the opposite wall — Windows-style: snapping
/// left when the right half is occupied fills the *remaining* space (up to
/// that window's visible edge) instead of a fixed 50%. `None` (no opposite
/// snapped window) falls back to the work-area midpoint.
pub(crate) unsafe fn snap_fill_x(zone: SnapZone, work: RECT, dragged: HWND) -> Option<i32> {
    let (probe, want) = geometry::fill_probe(zone, work)?;
    let root = GetAncestor(WindowFromPoint(probe), GA_ROOT);
    if root == dragged || !is_draggable_root(root) {
        return None;
    }
    let mut wr = RECT::default();
    if GetWindowRect(root, &mut wr).is_err() || snap_kind(root, &wr) != want {
        return None;
    }
    // Fill up to the occupant's *visible* facing edge so the two touch flush.
    let vb = visible_bounds(root).unwrap_or(wr);
    Some(match want {
        SnapKind::Right => vb.left, // occupant on the right; fill our right edge to its left
        _ => vb.right,              // occupant on the left; fill our left edge to its right
    })
}
