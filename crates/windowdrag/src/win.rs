//! Win32 window queries shared by the hook, mover and hover overlay: target
//! filtering (own windows, shell, fullscreen games), work areas, snap
//! classification, invisible-border insets, raise-on-grab and Alt state.

use windows::Win32::Foundation::{BOOL, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, IsZoomed, SetForegroundWindow, SetWindowPos, GWL_STYLE,
    HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WS_CAPTION, WS_THICKFRAME,
};

use crate::geometry::{self, SnapKind};

pub(crate) fn hwnd(v: isize) -> HWND {
    HWND(v as *mut _)
}

pub(crate) unsafe fn alt_down() -> bool {
    (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0
}

/// True if `hwnd` belongs to this process (palette, screenshot overlay, the
/// hover indicator, …).
pub(crate) unsafe fn is_own_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    pid == GetCurrentProcessId()
}

/// A top-level window we're allowed to move/resize: visible, not one of our
/// own windows (palette / screenshot / the hover indicator), and not the
/// desktop, shell, a task switcher (see `is_shell_class`) or a fullscreen
/// game.
pub(crate) unsafe fn is_draggable_root(root: HWND) -> bool {
    if root.0.is_null() || !IsWindowVisible(root).as_bool() {
        return false;
    }
    if is_own_window(root) {
        return false;
    }
    !(root == GetDesktopWindow() || root == GetShellWindow() || is_shell_class(root) || is_fullscreen_window(root))
}

/// A borderless / exclusive window that covers its whole monitor — the shape
/// a game takes in fullscreen or borderless mode. We keep hands off these so
/// an Alt-drag never accidentally moves or resizes a running game (League,
/// etc.). A normal maximized window is explicitly excluded: it's `IsZoomed`,
/// keeps its caption + resize frame, and only fills the work area (not the
/// taskbar), so it stays draggable.
pub(crate) unsafe fn is_fullscreen_window(hwnd: HWND) -> bool {
    if IsZoomed(hwnd).as_bool() {
        return false;
    }
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return false;
    }
    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
        return false;
    }
    // Covers the entire monitor, taskbar included (a maximized window only
    // reaches the work area, and its invisible borders make it IsZoomed)...
    if !geometry::covers_monitor(&rect, &mi.rcMonitor) {
        return false;
    }
    // ...and is borderless — no caption bar and no resize frame. A normal
    // window this large still carries both, so this only catches games.
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    geometry::is_borderless_style(style, WS_CAPTION.0, WS_THICKFRAME.0)
}

/// Shell surfaces that must never be dragged.
unsafe fn is_shell_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut buf);
    if n <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..n as usize]);
    matches!(
        name.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            // Task switchers / shell overlays: these are hosted by
            // explorer.exe but are NOT File Explorer windows (those are
            // "CabinetWClass"), so blacklisting by class leaves Explorer
            // draggable while excluding the Alt+Tab / Task View UI. Without
            // this, Alt held for Alt+Tab makes every click an Alt-drag (so
            // clicks never reach the switcher) and Alt+right-drag resizes
            // the switcher window itself.
            | "XamlExplorerHostIslandWindow" // Win11 Alt+Tab / Task View / Snap
            | "MultitaskingViewFrame" // Task View frame
            | "TaskSwitcherWnd" // legacy Alt+Tab
    )
}

/// The work area (screen minus taskbar) of the monitor the window is on.
pub(crate) unsafe fn work_area(hwnd: HWND) -> Option<RECT> {
    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        Some(mi.rcWork)
    } else {
        None
    }
}

/// The work area of the monitor under a screen point (the cursor's monitor,
/// so snapping follows the pointer across displays).
pub(crate) unsafe fn work_area_at(p: POINT) -> Option<RECT> {
    let hmon = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        Some(mi.rcWork)
    } else {
        None
    }
}

/// Classify a window as snapped to a screen edge (see
/// [`geometry::classify_snap`]). Used both to constrain resizing (only the
/// free edge moves) and to draw the hover indicator as halves rather than
/// quarters.
pub(crate) unsafe fn snap_kind(hwnd: HWND, rect: &RECT) -> SnapKind {
    match work_area(hwnd) {
        Some(work) => geometry::classify_snap(rect, &work),
        None => SnapKind::None,
    }
}

/// The window's visible frame in screen coordinates. GetWindowRect includes
/// the invisible resize border on Win10/11 (so an overlay sized to it spills
/// past the window); the DWM extended-frame-bounds is the true visible rect.
pub(crate) unsafe fn visible_bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    let dwm_ok = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut r as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();
    // Fall back to GetWindowRect (which refills `r`) when the DWM bounds
    // are unavailable or degenerate.
    if (dwm_ok && r.right > r.left && r.bottom > r.top) || GetWindowRect(hwnd, &mut r).is_ok() {
        Some(r)
    } else {
        None
    }
}

/// The window's invisible-border insets (visible frame minus window rect):
/// ~7px on the left/right/bottom, ~0 on top for a normal Win10/11 window.
/// A window snapped flush to the screen extends its rect into these, so
/// snapping must offset by them to line the *visible* edge up with the work
/// area.
pub(crate) unsafe fn border_insets(hwnd: HWND, rect: &RECT) -> RECT {
    let vb = visible_bounds(hwnd).unwrap_or(*rect);
    geometry::insets(&vb, rect)
}

/// Force `hw` to the front of the Z-order (and give it focus). Called once
/// per grab from the mover thread. A cross-process SetWindowPos(HWND_TOP) is
/// ignored by the foreground/Z-order lock, so temporarily attach our input
/// thread to whoever currently owns the foreground — that lets
/// SetForegroundWindow/BringWindowToTop actually take effect — then detach.
pub(crate) unsafe fn raise_window(hw: HWND) {
    let fg = GetForegroundWindow();
    if !fg.0.is_null() && fg.0 == hw.0 {
        return;
    }
    let our = GetCurrentThreadId();
    let fg_thread = if fg.0.is_null() {
        0
    } else {
        GetWindowThreadProcessId(fg, None)
    };
    let attached = fg_thread != 0 && fg_thread != our && AttachThreadInput(fg_thread, our, BOOL(1)).as_bool();
    let _ = BringWindowToTop(hw);
    let _ = SetForegroundWindow(hw);
    let _ = SetWindowPos(hw, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    if attached {
        let _ = AttachThreadInput(fg_thread, our, BOOL(0));
    }
}

/// After an Alt+drag, releasing Alt would otherwise activate the window's
/// menu bar (Alt-up with no intervening keystroke). Inject a keystroke for
/// an unassigned virtual key so Windows treats the Alt chord as "used".
/// Only ever called when a real Alt-drag gesture ends.
pub(crate) unsafe fn suppress_alt_menu() {
    fn ev(up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0x07), // 0x07 is unassigned
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    let inputs = [ev(false), ev(true)];
    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}
