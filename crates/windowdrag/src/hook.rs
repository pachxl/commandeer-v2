//! The `WH_MOUSE_LL` hook and per-grab drag state.
//!
//! The hook runs on a dedicated message-pump thread (LL hooks are delivered
//! to the installing thread, which must pump messages). It only *records*
//! grabs and swallows the grab's button events. The mover thread does every
//! window operation.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, GetWindowRect, IsZoomed, WindowFromPoint, GA_ROOT, HHOOK, MSLLHOOKSTRUCT,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use crate::geometry::{self, Edges, Mode, Neighbor, SnapKind};
use crate::hover;
use crate::snap;
use crate::win::{alt_down, border_insets, is_draggable_root, snap_kind, suppress_alt_menu};

/// Drag parameters, set once per grab by the hook and read by the mover
/// thread. The hook never tracks the moving cursor at all — the mover polls
/// `GetCursorPos` itself — so the hook's hot path does zero work.
pub(crate) struct DragState {
    pub active: bool,
    pub mode: Mode,
    pub hwnd: isize,
    pub start_x: i32,
    pub start_y: i32,
    pub rect: RECT,
    pub edges: Edges,
    /// The grabbed window was maximized; the mover restores it on its first
    /// frame (ShowWindow can block on the target app, so never in the hook).
    pub restore_max: bool,
    /// Snap orientation of a resized window (None for a normal window).
    pub snap: SnapKind,
    /// Every window snapped flush along the target's free edge. Resizing the
    /// target moves all of their facing edges together, so an arbitrary grid
    /// (e.g. one tall window beside a stack of two) stays tiled. Empty = none.
    pub neighbors: Vec<Neighbor>,
    /// The moved window's invisible-border insets, captured at grab so an
    /// edge-snap on release lines the visible frame up with the work area.
    pub border: RECT,
}

impl DragState {
    const fn new() -> Self {
        Self {
            active: false,
            mode: Mode::Move,
            hwnd: 0,
            start_x: 0,
            start_y: 0,
            rect: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            edges: Edges {
                left: false,
                right: false,
                top: false,
                bottom: false,
            },
            restore_max: false,
            snap: SnapKind::None,
            neighbors: Vec::new(),
            border: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
        }
    }
}

static STATE: Mutex<DragState> = Mutex::new(DragState::new());

/// Lock the drag state. A poisoned lock (a panic elsewhere while holding it)
/// is recovered rather than propagated: the state is plain data.
pub(crate) fn state() -> MutexGuard<'static, DragState> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lock-free mirror of `DragState.active`, the mover's and hover's gate.
pub(crate) static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Bumped on each grab so the mover resets its per-drag state.
pub(crate) static GEN: AtomicU64 = AtomicU64::new(0);

/// End any drag in progress (used on disable).
pub(crate) fn cancel_drag() {
    state().active = false;
    ACTIVE.store(false, Ordering::Relaxed);
}

pub(crate) unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && handle(wparam.0 as u32, lparam) {
        // Swallow the event so the underlying app never sees the Alt+click.
        return LRESULT(1);
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

/// Returns true if the event should be swallowed. CRITICAL: this runs inside
/// the OS input pipeline, so it must be fast and must never perform window
/// operations (`SetWindowPos`/`ShowWindow` block on the target app's thread
/// and would stall system-wide input until the LL-hook timeout). It only
/// records the drag; the mover thread does the actual moving.
///
/// Equally CRITICAL: mouse-MOVES are never swallowed, only the grab's
/// button events. Swallowing a WM_MOUSEMOVE at the LL-hook layer prevents
/// the system from moving the physical cursor at all; with a real
/// (relative-input) mouse the next packet's `pt` is then computed against
/// the still-frozen cursor, so the reported position stays pinned within a
/// few px of the grab point and snaps back to it when the hand stops — and
/// the dragged window followed it back to its origin.
unsafe fn handle(msg: u32, lparam: LPARAM) -> bool {
    if msg == WM_MOUSEMOVE {
        // Fast path out: no lock, no work, and crucially NO swallowing.
        // The mover thread polls GetCursorPos itself.
        return false;
    }

    let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
    let (px, py) = (info.pt.x, info.pt.y);
    let mut st = match STATE.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };

    match msg {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            if st.active {
                return true;
            }
            if !alt_down() {
                return false;
            }
            let mode = if msg == WM_LBUTTONDOWN {
                Mode::Move
            } else {
                Mode::Resize
            };
            // Hide the hover overlay before hit-testing so WindowFromPoint
            // resolves the app under the cursor, not our click-through
            // window. It stays hidden for the duration of the drag.
            hover::hide_indicator();
            let Some((hwnd, rect, restore_max)) = begin_target(px, py) else {
                return false;
            };
            st.active = true;
            st.mode = mode;
            st.hwnd = hwnd.0 as isize;
            st.start_x = px;
            st.start_y = py;
            st.rect = rect;
            st.restore_max = restore_max;
            st.snap = SnapKind::None;
            st.neighbors.clear();
            if mode == Mode::Resize {
                // Decide how the resize behaves:
                //  1. A half-screen snapped window resizes from its one
                //     free edge and tiles along it.
                //  2. Otherwise, if the edge nearest the cursor is shared
                //     with flush neighbors, resize just that edge and tile
                //     along it — so a stacked/side-by-side grid (e.g.
                //     windows 2 and 3) redistributes space like Windows.
                //  3. Failing both, a normal quadrant-corner resize.
                // Maximized targets are restored first, so never tile.
                let real_snap = if restore_max {
                    SnapKind::None
                } else {
                    snap_kind(hwnd, &rect)
                };
                let (snap, raw) = if real_snap != SnapKind::None {
                    (real_snap, snap::find_neighbors(real_snap, &rect, hwnd))
                } else if !restore_max {
                    // Among the edges cleanly tiled with neighbors, resize
                    // the one nearest the cursor; the rest (screen borders,
                    // partially-shared edges) stay locked so the window's
                    // other dimensions and position are preserved.
                    let mut best: Option<(SnapKind, Vec<(HWND, RECT)>)> = None;
                    let mut best_dist = i32::MAX;
                    for e in SnapKind::EDGES {
                        if let Some(nb) = snap::clean_tile_edge(e, &rect, hwnd) {
                            let d = geometry::edge_dist(e, px, py, &rect);
                            if d < best_dist {
                                best_dist = d;
                                best = Some((e, nb));
                            }
                        }
                    }
                    best.unwrap_or((SnapKind::None, Vec::new()))
                } else {
                    (SnapKind::None, Vec::new())
                };
                st.snap = snap;
                st.edges = if snap == SnapKind::None {
                    geometry::pick_edges(px, py, &rect)
                } else {
                    snap.free_edge()
                };
                // Every window flush along the resized edge tiles with the
                // target: shrinking it grows all of them. Push each
                // neighbor's facing edge 3/4 of the way across the combined
                // invisible border to shrink the visible gap.
                if snap != SnapKind::None {
                    let ti = border_insets(hwnd, &rect);
                    for (nh, nrect) in raw {
                        let ni = border_insets(nh, &nrect);
                        st.neighbors.push(Neighbor {
                            hwnd: nh.0 as isize,
                            rect: nrect,
                            overlap: geometry::neighbor_overlap(snap, &ti, &ni),
                        });
                    }
                }
            } else {
                // Move: capture the border insets so an edge-snap on
                // release lines the visible frame up with the work area.
                st.border = border_insets(hwnd, &rect);
            }
            GEN.fetch_add(1, Ordering::Relaxed);
            ACTIVE.store(true, Ordering::Relaxed);
            true
        }
        WM_LBUTTONUP => {
            if st.active && st.mode == Mode::Move {
                st.active = false;
                ACTIVE.store(false, Ordering::Relaxed);
                suppress_alt_menu();
                return true;
            }
            false
        }
        WM_RBUTTONUP => {
            if st.active && st.mode == Mode::Resize {
                st.active = false;
                ACTIVE.store(false, Ordering::Relaxed);
                suppress_alt_menu();
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Resolve the top-level window under the cursor, rejecting our own windows
/// and the shell/desktop. Returns the rect the drag deltas are measured
/// against plus whether the window is currently maximized — the mover
/// thread restores + recenters it on its first frame, because
/// ShowWindow/SetWindowPos block on the target app's thread and must never
/// run inside the hook callback (LL-hook timeout would silently disable the
/// whole hook). Only cheap, non-blocking reads happen here.
unsafe fn begin_target(px: i32, py: i32) -> Option<(HWND, RECT, bool)> {
    let root = GetAncestor(WindowFromPoint(POINT { x: px, y: py }), GA_ROOT);
    if !is_draggable_root(root) {
        return None;
    }
    let mut rect = RECT::default();
    if GetWindowRect(root, &mut rect).is_err() {
        return None;
    }
    Some((root, rect, IsZoomed(root).as_bool()))
}

/// Module handle used for the hook and the indicator window class. The
/// crate is statically linked into the executable, so it's the main module.
pub(crate) fn module_instance() -> HINSTANCE {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let hmod = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    HINSTANCE(hmod.0)
}
