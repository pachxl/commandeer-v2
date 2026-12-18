//! Win32 windows: the palette popup and the HUD toast window, the window
//! procedure trampoline into the thread-local [`App`], and deferred window
//! effects.
//!
//! Re-entrancy: Win32 calls such as `ShowWindow` send messages synchronously.
//! Handlers therefore never call them while the `App` is borrowed; they queue
//! an [`Effect`] which runs after the borrow is released.

use std::cell::{Cell, RefCell};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ValidateRect, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::App;

thread_local! {
    pub(crate) static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static EFFECTS: RefCell<Vec<Effect>> = const { RefCell::new(Vec::new()) };
    /// True while the show sequence runs: transient deactivations are ignored.
    pub(crate) static SHOWING: Cell<bool> = const { Cell::new(false) };
}

/// Window operations deferred until the `App` borrow is released.
pub enum Effect {
    /// Position, size and show + focus the palette.
    Show {
        hwnd: HWND,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    Hide(HWND),
    /// Resize keeping the top-left corner.
    Resize {
        hwnd: HWND,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    /// Show the HUD window without activating it.
    ShowHud {
        hwnd: HWND,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    HideHud(HWND),
    Capture(HWND),
    ReleaseCapture,
    Focus(HWND),
}

pub fn queue(e: Effect) {
    EFFECTS.with(|q| q.borrow_mut().push(e));
}

fn run_effects() {
    loop {
        let batch: Vec<Effect> = EFFECTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
        if batch.is_empty() {
            return;
        }
        for e in batch {
            unsafe { apply(e) };
        }
    }
}

/// Show/hide go through `SetWindowPos(SWP_SHOWWINDOW / SWP_HIDEWINDOW)`, never
/// `ShowWindow`: a process's first `ShowWindow` call may be replaced by the
/// launcher's `STARTUPINFO.wShowWindow` (hidden, minimized, …), which would
/// swallow the palette's first show.
unsafe fn apply(e: Effect) {
    match e {
        Effect::Show { hwnd, x, y, w, h } => {
            SHOWING.with(|s| s.set(true));
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            force_foreground(hwnd);
            SHOWING.with(|s| s.set(false));
        }
        Effect::Hide(hwnd) => hide_window(hwnd),
        Effect::Resize { hwnd, x, y, w, h } => {
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            );
        }
        Effect::ShowHud { hwnd, x, y, w, h } => {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        Effect::HideHud(hwnd) => hide_window(hwnd),
        Effect::Capture(hwnd) => {
            windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
        }
        Effect::ReleaseCapture => {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
        Effect::Focus(hwnd) => {
            force_foreground(hwnd);
        }
    }
}

unsafe fn hide_window(hwnd: HWND) {
    commandeer_core::shell::hide_window(hwnd);
}

/// Show `hwnd` and take keyboard focus even when another process owns the
/// foreground: attach our input queue to the foreground thread so
/// `SetForegroundWindow` is honoured (same recipe as v1's window-drag raise).
pub unsafe fn force_foreground(hwnd: HWND) {
    let fg = GetForegroundWindow();
    let our = GetCurrentThreadId();
    let fg_thread = if fg.0.is_null() {
        0
    } else {
        GetWindowThreadProcessId(fg, None)
    };
    let attached = fg_thread != 0 && fg_thread != our && AttachThreadInput(fg_thread, our, BOOL(1)).as_bool();
    if !IsWindowVisible(hwnd).as_bool() {
        commandeer_core::shell::show_window(hwnd, false);
    }
    let _ = BringWindowToTop(hwnd);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(hwnd);
    if attached {
        let _ = AttachThreadInput(fg_thread, our, BOOL(0));
    }
}

const PALETTE_CLASS: PCWSTR = w!("CommandeerPalette");
const HUD_CLASS: PCWSTR = w!("CommandeerHud");

pub fn register_classes() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let cursor = LoadCursorW(None, IDC_ARROW)?;
        for (name, proc_) in [
            (
                PALETTE_CLASS,
                Some(palette_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
            (
                HUD_CLASS,
                Some(hud_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
        ] {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: proc_,
                hInstance: hinst.into(),
                hCursor: cursor,
                lpszClassName: name,
                ..Default::default()
            };
            // Re-registering (second palette in tests) fails harmlessly.
            RegisterClassExW(&wc);
        }
    }
    Ok(())
}

pub fn create_palette_window() -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            PALETTE_CLASS,
            w!("Commandeer"),
            WS_POPUP,
            0,
            0,
            669,
            100,
            None,
            None,
            hinst,
            None,
        )?;
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );
        Ok(hwnd)
    }
}

pub fn create_hud_window() -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            HUD_CLASS,
            w!("Commandeer HUD"),
            WS_POPUP,
            0,
            0,
            200,
            40,
            None,
            None,
            hinst,
            None,
        )?;
        // The pill is drawn with per-pixel alpha: no DWM rounding or border.
        let pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );
        let none = COLORREF(0xFFFF_FFFE); // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &none as *const _ as *const _,
            std::mem::size_of_val(&none) as u32,
        );
        Ok(hwnd)
    }
}

/// Ask DWM for an acrylic system backdrop behind the (per-pixel alpha)
/// content, like v1's Tauri "acrylic" window effect. Returns false where
/// unsupported (Windows 10 / early 11), in which case the UI paints an opaque
/// background instead.
pub fn enable_backdrop(hwnd: HWND) -> bool {
    unsafe {
        let margins = windows::Win32::UI::Controls::MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        if windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(hwnd, &margins).is_err() {
            return false;
        }
        let kind = windows::Win32::Graphics::Dwm::DWMSBT_TRANSIENTWINDOW;
        DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_SYSTEMBACKDROP_TYPE,
            &kind as *const _ as *const _,
            std::mem::size_of_val(&kind) as u32,
        )
        .is_ok()
    }
}

/// DWM dark-mode hint + border colour matching the theme.
pub fn apply_dwm_theme(hwnd: HWND, dark: bool, border: commandeer_core::Color) {
    let dark = BOOL(dark as i32);
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let colorref = COLORREF(c(border.r) | (c(border.g) << 8) | (c(border.b) << 16));
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of_val(&dark) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &colorref as *const _ as *const _,
            std::mem::size_of_val(&colorref) as u32,
        );
    }
}

/// Work area + effective DPI of the monitor under the mouse cursor.
pub fn cursor_monitor() -> (RECT, u32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        monitor_info(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST))
    }
}

/// Work area + DPI of the monitor a window is on.
pub fn window_monitor(hwnd: HWND) -> (RECT, u32) {
    unsafe { monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }
}

fn monitor_info(mon: HMONITOR) -> (RECT, u32) {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
            dx = 96;
        }
        (work, dx.max(48))
    }
}

/// Run `f` with the thread's `App`, unless it is already borrowed (re-entrant
/// message) or not created yet.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        let app = guard.as_mut()?;
        Some(f(app))
    })
}

/// After every handled message: render if needed, then run queued effects.
fn finish() {
    with_app(|app| app.render_if_dirty());
    run_effects();
}

unsafe extern "system" fn palette_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let _ = ValidateRect(hwnd, None);
        with_app(|app| app.invalidate());
        finish();
        return LRESULT(0);
    }
    if msg == WM_CLOSE {
        // Alt+F4 or a stray close: hide instead of destroying the palette.
        with_app(|app| app.hide());
        finish();
        return LRESULT(0);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    let handled = with_app(|app| app.on_message(hwnd, msg, wp, lp)).flatten();
    finish();
    match handled {
        Some(r) => r,
        None => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn hud_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Standard thread message pump (dispatches to every window on the thread).
pub fn message_loop() -> i32 {
    unsafe {
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 == 0 || r.0 == -1 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        msg.wParam.0 as i32
    }
}

/// Pump messages for `dur` (demos / screenshot tooling). Returns false on WM_QUIT.
pub fn pump_for(dur: std::time::Duration) -> bool {
    let end = std::time::Instant::now() + dur;
    unsafe {
        let mut msg = MSG::default();
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return false;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let now = std::time::Instant::now();
            if now >= end {
                return true;
            }
            let wait = (end - now).as_millis().min(50) as u32;
            MsgWaitForMultipleObjects(None, false, wait, QS_ALLINPUT);
        }
    }
}
