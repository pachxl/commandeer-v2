//! The capture overlay: a topmost borderless window covering the captured
//! virtual screen, drawing the frozen frame with Direct2D. Runs entirely on
//! the capture thread with its own message loop.
//!
//! Stage 1 (select): drag a region over a dim veil; the selection shows
//! undimmed with a `W × H` badge. Stage 2 (annotate): drags paint freehand
//! marker strokes clipped to the selection; Ctrl+Z / Backspace undo; Enter or
//! the Copy button finish. Holding Alt shows a loupe + hex of the raw frozen
//! pixel under the pointer (stage 2: Alt-click copies the hex and finishes).
//! Escape cancels at any time.
//!
//! Flicker-free reveal: the window is shown DWM-cloaked, the first frame is
//! rendered and presented, `DwmFlush` waits until DWM has it, and only then is
//! the cloak dropped (atomic in DWM), so no black or stale frame ever shows.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;

use windows::core::{w, Interface, HRESULT};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_RECT_U, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmSetWindowAttribute, DWMWA_CLOAK};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_F4, VK_MENU, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, GetWindowLongPtrW,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HCURSOR, HTCLIENT, IDC_ARROW,
    IDC_CROSS, MSG, SC_KEYMENU, SW_HIDE, SW_SHOW, SW_SHOWNA, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SYSCHAR, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use commandeer_core::Ctx;

use crate::capture::Frame;
use crate::geom::{
    clamp_box, client_to_frame, frame_pixel, monitor_at, path_extent, place_near_cursor, selection_from_drag,
    should_append, Monitor, RectI,
};
use crate::raster::{burn_stroke, crop, pixel_hex, MARKER_RGB};
use crate::{Outcome, ScriptStep};

/// Veil over everything outside the selection (v1: `rgba(0,0,0,0.45)`).
const VEIL: D2D1_COLOR_F = rgba(0.0, 0.0, 0.0, 0.45);
/// Marker width in DIPs (v1: 3 CSS px), scaled by the selection's monitor DPI.
const STROKE_DIP: f32 = 3.0;
/// Drags/strokes smaller than this (DIPs) are stray clicks (v1: 4 CSS px).
const MIN_DRAG_DIP: f32 = 4.0;
/// Pointer samples closer than this (DIPs) to the last one are dropped.
const MIN_STEP_DIP: f32 = 2.0;
/// Loupe: odd number of frame pixels per side.
const LOUPE_PIXELS: u32 = 11;
const LOUPE_CELL_DIP: f32 = 10.0;

const TIMER_SCRIPT: usize = 1;
const TIMER_SCRIPT_DEADLINE: usize = 2;
const SCRIPT_STEP_MS: u32 = 15;
/// Tags mouse messages posted by a script; in scripted runs untagged (real)
/// pointer input is ignored so the user's mouse can't interfere.
const SCRIPT_TAG: usize = 0x4000_0000;
const SCRIPT_DEADLINE_MS: u32 = 4000;

const D2DERR_RECREATE_TARGET: HRESULT = HRESULT(0x8899_000C_u32 as i32);

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn rect_f(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn rect_of(r: RectI) -> D2D_RECT_F {
    rect_f(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn hit(r: &D2D_RECT_F, p: (f32, f32)) -> bool {
    p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom
}

fn lparam_point(lp: LPARAM) -> (i32, i32) {
    let v = lp.0 as u32;
    ((v & 0xFFFF) as u16 as i16 as i32, (v >> 16) as u16 as i16 as i32)
}

fn make_lparam(x: i32, y: i32) -> LPARAM {
    LPARAM((((y as u16 as u32) << 16) | (x as u16 as u32)) as isize)
}

fn key_down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

fn set_cloak(hwnd: HWND, cloak: bool) {
    let v = BOOL::from(cloak);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            &v as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

struct Stroke {
    pts: Vec<(f32, f32)>,
    width: f32,
    geom: Option<ID2D1PathGeometry>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Before a region is committed; `drag` = (anchor pixel, current pixel).
    Select {
        drag: Option<((i32, i32), (i32, i32))>,
    },
    Annotate {
        sel: RectI,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Undo,
    Copy,
}

enum Action {
    None,
    Finish(Option<String>),
    Cancel,
}

struct Gfx {
    rt: ID2D1HwndRenderTarget,
    tiles: Vec<(ID2D1Bitmap, RectI)>,
    loupe: ID2D1Bitmap,
    brush: ID2D1SolidColorBrush,
    round: ID2D1StrokeStyle,
}

struct Overlay {
    hwnd: HWND,
    ctx: Ctx,
    frame: Rc<Frame>,
    client: (u32, u32),
    stage: Stage,
    strokes: Vec<Stroke>,
    live: Option<Vec<(f32, f32)>>,
    live_width: f32,
    /// Last pointer position in frame coordinates (pixel centre).
    cursor: Option<(f32, f32)>,
    alt: bool,
    alt_override: Option<bool>,
    buttons: Vec<(D2D_RECT_F, Button)>,
    pressed: Option<Button>,
    hover: Option<Button>,
    error: Option<String>,
    retry_color: Option<String>,
    finishing: bool,
    was_active: bool,
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    formats: HashMap<(u32, bool), IDWriteTextFormat>,
    gfx: Option<Gfx>,
    script: Option<VecDeque<ScriptStep>>,
    use_clipboard: bool,
    outcome: Outcome,
    cursor_cross: HCURSOR,
    cursor_arrow: HCURSOR,
}

/// Show the overlay for `frame` and run its message loop until the capture is
/// finished or cancelled. Must be called on a PMv2-DPI-aware, COM-initialised
/// thread that owns no other windows.
pub(crate) fn run(ctx: &Ctx, frame: Frame, script: Option<Vec<ScriptStep>>, use_clipboard: bool) -> Outcome {
    let mut outcome = Outcome {
        frame_origin: (frame.x, frame.y),
        frame_size: (frame.w, frame.h),
        ..Default::default()
    };
    let factories = unsafe {
        D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .and_then(|d| DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).map(|w| (d, w)))
    };
    let (d2d, dwrite) = match factories {
        Ok(f) => f,
        Err(e) => {
            outcome.error = Some(format!("Direct2D unavailable: {e}"));
            return outcome;
        }
    };
    let scripted = script.is_some();
    let (cursor_cross, cursor_arrow) = unsafe {
        (
            LoadCursorW(HINSTANCE::default(), IDC_CROSS).unwrap_or_default(),
            LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
        )
    };
    let (fx, fy, fw, fh) = (frame.x, frame.y, frame.w, frame.h);
    let cell = Box::new(RefCell::new(Overlay {
        hwnd: HWND::default(),
        ctx: ctx.clone(),
        frame: Rc::new(frame),
        client: (fw, fh),
        stage: Stage::Select { drag: None },
        strokes: Vec::new(),
        live: None,
        live_width: STROKE_DIP,
        cursor: None,
        alt: false,
        alt_override: None,
        buttons: Vec::new(),
        pressed: None,
        hover: None,
        error: None,
        retry_color: None,
        finishing: false,
        was_active: false,
        d2d,
        dwrite,
        formats: HashMap::new(),
        gfx: None,
        script: script.map(VecDeque::from),
        use_clipboard,
        outcome,
        cursor_cross,
        cursor_arrow,
    }));

    let hwnd = unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let class = w!("CommandeerScreenshotOverlay");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: cursor_cross,
            lpszClassName: class,
            ..Default::default()
        };
        // Fails harmlessly with "class already exists" on later captures.
        RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            w!("Commandeer Screenshot"),
            WS_POPUP,
            fx,
            fy,
            fw as i32,
            fh as i32,
            HWND::default(),
            None,
            hinstance,
            Some(&*cell as *const RefCell<Overlay> as *const _),
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            let mut out = cell.into_inner().outcome;
            out.error = Some(format!("could not create the overlay window: {e}"));
            return out;
        }
    };
    {
        let mut o = cell.borrow_mut();
        o.hwnd = hwnd;
        let mut rc = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() && rc.right > 0 && rc.bottom > 0 {
            o.client = (rc.right as u32, rc.bottom as u32);
        }
    }

    reveal(&cell);
    if scripted {
        unsafe {
            SetTimer(hwnd, TIMER_SCRIPT, SCRIPT_STEP_MS, None);
            SetTimer(hwnd, TIMER_SCRIPT_DEADLINE, SCRIPT_DEADLINE_MS, None);
        }
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let o = cell.into_inner();
    o.outcome
}

/// Show (cloaked), render + present the first frame, wait for DWM to have it,
/// then uncloak and take the foreground.
fn reveal(cell: &RefCell<Overlay>) {
    let (hwnd, scripted) = {
        let o = cell.borrow();
        (o.hwnd, o.script.is_some())
    };
    set_cloak(hwnd, true);
    unsafe {
        // Scripted runs must not steal the user's focus.
        let _ = ShowWindow(hwnd, if scripted { SW_SHOWNA } else { SW_SHOW });
    }
    cell.borrow_mut().render();
    unsafe {
        let _ = DwmFlush();
    }
    set_cloak(hwnd, false);
    if !scripted {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Overlay>;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let cell = &*ptr;
    let handled = match cell.try_borrow_mut() {
        Ok(mut o) => o.handle(msg, wp, lp),
        // Re-entered while the state is borrowed (e.g. a message sent from
        // inside ShowWindow): fall through to the defaults below.
        Err(_) => (None, Action::None),
    };
    let (result, action) = handled;
    match action {
        Action::None => {}
        Action::Finish(color) => finish(cell, color),
        Action::Cancel => cancel(cell),
    }
    match result {
        Some(r) => r,
        None => match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let _ = ValidateRect(hwnd, None);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        },
    }
}

fn cancel(cell: &RefCell<Overlay>) {
    let hwnd = {
        let mut o = cell.borrow_mut();
        o.finishing = true;
        o.outcome.cancelled = true;
        o.hwnd
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = DestroyWindow(hwnd);
    }
}

/// Crop, burn in strokes, save, copy, toast. Runs with the window hidden; on
/// a save failure the overlay comes back with an error banner so the user can
/// retry (Enter) or cancel (Esc), like v1.
fn finish(cell: &RefCell<Overlay>, copy_color: Option<String>) {
    let (hwnd, frame, sel, strokes, use_clipboard) = {
        let mut o = cell.borrow_mut();
        let Stage::Annotate { sel } = o.stage else {
            return;
        };
        if o.finishing {
            return;
        }
        o.finishing = true;
        o.live = None;
        let strokes: Vec<(Vec<(f32, f32)>, f32)> = o.strokes.iter().map(|s| (s.pts.clone(), s.width)).collect();
        (o.hwnd, o.frame.clone(), sel, strokes, o.use_clipboard)
    };
    // Hide first: the snip should feel instant even while we encode and copy.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    let result = save(&frame, sel, &strokes, copy_color.as_deref(), hwnd, use_clipboard);
    let mut o = cell.borrow_mut();
    match result {
        Ok((path, clip_err)) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match (&clip_err, &copy_color) {
                (Some(e), _) => o
                    .ctx
                    .error(format!("Screenshot saved as {name}, but copying failed: {e}")),
                (None, Some(c)) if use_clipboard => o.ctx.success(format!("Copied {c} \u{2014} screenshot saved")),
                (None, None) if use_clipboard => o.ctx.success("Screenshot copied and saved"),
                _ => o.ctx.success(format!("Screenshot saved as {name}")),
            }
            o.outcome.saved = Some(path);
            o.outcome.copied_color = copy_color;
            o.outcome.clipboard_error = clip_err;
            drop(o);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        Err(e) => {
            o.error = Some(format!("Screenshot failed: {e}"));
            o.retry_color = copy_color;
            o.finishing = false;
            o.outcome.error = Some(e);
            drop(o);
            reveal(cell);
        }
    }
}

/// Returns the saved path and, if copying failed, the clipboard error (the
/// file is kept either way, so a retry would only duplicate it).
fn save(
    frame: &Frame,
    sel: RectI,
    strokes: &[(Vec<(f32, f32)>, f32)],
    copy_color: Option<&str>,
    owner: HWND,
    use_clipboard: bool,
) -> Result<(PathBuf, Option<String>), String> {
    let (mut img, r) = crop(&frame.bgra, frame.w, frame.h, sel);
    let (w, h) = (r.width() as u32, r.height() as u32);
    if w == 0 || h == 0 {
        return Err("empty selection".into());
    }
    for (pts, width) in strokes {
        burn_stroke(&mut img, w, h, pts, *width, (r.left, r.top), MARKER_RGB);
    }
    let png = crate::encode::encode_png(&img, w, h)?;
    let dir = commandeer_core::paths::screenshots_dir();
    let (path, mut file) = crate::naming::reserve_file(&dir, &crate::naming::local_timestamp())
        .map_err(|e| format!("could not create a file in {}: {e}", dir.display()))?;
    if let Err(e) = file.write_all(&png).and_then(|_| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!("could not write {}: {e}", path.display()));
    }
    drop(file);
    let clip = if !use_clipboard {
        Ok(())
    } else {
        match copy_color {
            Some(c) => commandeer_core::shell::set_clipboard_text(c),
            None => crate::encode::copy_image(owner, &img, w, h, &png),
        }
    };
    Ok((path, clip.err()))
}

impl Overlay {
    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn to_frame(&self, p: (i32, i32)) -> (f32, f32) {
        client_to_frame(p, self.client, (self.frame.w, self.frame.h))
    }

    fn pixel(&self, p: (f32, f32)) -> (u32, u32) {
        frame_pixel(p, self.frame.w, self.frame.h)
    }

    fn monitor(&self, x: f32, y: f32) -> Monitor {
        monitor_at(&self.frame.monitors, x as i32, y as i32, self.frame.bounds())
    }

    fn alt_held(&self) -> bool {
        self.alt_override.unwrap_or_else(|| key_down(VK_MENU.0))
    }

    fn undo(&mut self) {
        self.live = None;
        self.strokes.pop();
        self.invalidate();
    }

    fn button_at(&self, p: (f32, f32)) -> Option<Button> {
        self.buttons.iter().find(|(r, _)| hit(r, p)).map(|(_, b)| *b)
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, Action) {
        let done = |a: Action| (Some(LRESULT(0)), a);
        match msg {
            WM_PAINT => {
                self.render();
                unsafe {
                    let _ = ValidateRect(self.hwnd, None);
                }
                done(Action::None)
            }
            WM_ERASEBKGND => (Some(LRESULT(1)), Action::None),
            WM_SETCURSOR => {
                if (lp.0 as u32 & 0xFFFF) == HTCLIENT {
                    let c = if self.hover.is_some() {
                        self.cursor_arrow
                    } else {
                        self.cursor_cross
                    };
                    unsafe {
                        SetCursor(c);
                    }
                    return (Some(LRESULT(1)), Action::None);
                }
                (None, Action::None)
            }
            WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP if self.script.is_some() && wp.0 & SCRIPT_TAG == 0 => {
                done(Action::None)
            }
            WM_LBUTTONDOWN => done(self.on_down(lparam_point(lp))),
            WM_MOUSEMOVE => {
                self.on_move(lparam_point(lp));
                done(Action::None)
            }
            WM_LBUTTONUP => done(self.on_up(lparam_point(lp))),
            WM_KEYDOWN | WM_SYSKEYDOWN => done(self.on_key(wp.0 as u16, msg == WM_SYSKEYDOWN)),
            WM_KEYUP | WM_SYSKEYUP => {
                if wp.0 as u16 == VK_MENU.0 && self.alt_override.is_none() {
                    self.alt = false;
                    self.invalidate();
                }
                done(Action::None)
            }
            // Swallow Alt/F10 menu activation and the Alt+key beep.
            WM_SYSCHAR => done(Action::None),
            WM_SYSCOMMAND if (wp.0 & 0xFFF0) as u32 == SC_KEYMENU => done(Action::None),
            WM_ACTIVATE => {
                let inactive = (wp.0 & 0xFFFF) as u32 == WA_INACTIVE;
                if !inactive {
                    self.was_active = true;
                    (None, Action::None)
                } else if self.was_active && !self.finishing && self.script.is_none() {
                    // Focus moved elsewhere (Alt+Tab, Win key, …): cancel
                    // rather than leave a topmost overlay that no longer
                    // receives Escape. (v1: Esc / focus loss cancels.)
                    (None, Action::Cancel)
                } else {
                    (None, Action::None)
                }
            }
            // Keep exact physical-pixel geometry; never let Windows rescale us.
            WM_DPICHANGED => done(Action::None),
            // The frozen frame no longer matches the monitor layout.
            WM_DISPLAYCHANGE => done(Action::Cancel),
            WM_CLOSE => done(Action::Cancel),
            WM_TIMER => done(self.on_timer(wp.0)),
            _ => (None, Action::None),
        }
    }

    fn on_key(&mut self, vk: u16, sys: bool) -> Action {
        if self.finishing {
            return Action::None;
        }
        match vk {
            v if v == VK_ESCAPE.0 => Action::Cancel,
            v if v == VK_F4.0 && sys => Action::Cancel,
            v if v == VK_MENU.0 => {
                if !self.alt {
                    self.alt = true;
                    self.invalidate();
                }
                Action::None
            }
            v if v == VK_RETURN.0 => match self.stage {
                Stage::Annotate { .. } => Action::Finish(self.retry_color.clone()),
                Stage::Select { .. } => Action::None,
            },
            v if v == VK_BACK.0 || (v == b'Z' as u16 && key_down(VK_CONTROL.0)) => {
                if matches!(self.stage, Stage::Annotate { .. }) {
                    self.undo();
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    fn on_down(&mut self, p: (i32, i32)) -> Action {
        if self.finishing {
            return Action::None;
        }
        let fp = self.to_frame(p);
        self.cursor = Some(fp);
        let px = self.pixel(fp);
        match self.stage {
            Stage::Select { .. } => {
                let a = (px.0 as i32, px.1 as i32);
                self.stage = Stage::Select { drag: Some((a, a)) };
            }
            Stage::Annotate { sel } => {
                if let Some(b) = self.button_at(fp) {
                    self.pressed = Some(b);
                } else if self.alt_held() {
                    // Alt-click: copy the exact clicked pixel of the raw frame.
                    let hex = pixel_hex(&self.frame.bgra, self.frame.w, self.frame.h, px.0, px.1);
                    return Action::Finish(Some(hex));
                } else {
                    let (cx, cy) = sel.center();
                    self.live_width = STROKE_DIP * self.monitor(cx as f32, cy as f32).scale;
                    self.live = Some(vec![fp]);
                }
            }
        }
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate();
        Action::None
    }

    fn on_move(&mut self, p: (i32, i32)) {
        let fp = self.to_frame(p);
        self.cursor = Some(fp);
        let mut repaint = false;
        let alt = self.alt_held();
        if alt != self.alt {
            self.alt = alt;
            repaint = true;
        }
        repaint |= alt;
        let scale = self.monitor(fp.0, fp.1).scale;
        match &mut self.stage {
            Stage::Select { drag: Some((_, cur)) } => {
                let px = frame_pixel(fp, self.frame.w, self.frame.h);
                *cur = (px.0 as i32, px.1 as i32);
                repaint = true;
            }
            Stage::Select { drag: None } => {}
            Stage::Annotate { .. } => {
                if let Some(live) = &mut self.live {
                    if live.last().is_none_or(|&l| should_append(l, fp, MIN_STEP_DIP * scale)) {
                        live.push(fp);
                        repaint = true;
                    }
                }
                let hover = if self.live.is_none() { self.button_at(fp) } else { None };
                if hover != self.hover {
                    self.hover = hover;
                    repaint = true;
                }
            }
        }
        if repaint {
            self.invalidate();
        }
    }

    fn on_up(&mut self, p: (i32, i32)) -> Action {
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.finishing {
            return Action::None;
        }
        let fp = self.to_frame(p);
        self.cursor = Some(fp);
        if let Some(b) = self.pressed.take() {
            self.invalidate();
            if self.button_at(fp) == Some(b) {
                return match b {
                    Button::Undo => {
                        self.undo();
                        Action::None
                    }
                    Button::Copy => Action::Finish(self.retry_color.clone()),
                };
            }
            return Action::None;
        }
        match self.stage {
            Stage::Select { drag: Some((a, cur)) } => {
                let px = self.pixel(fp);
                let b = if (px.0 as i32, px.1 as i32) != cur {
                    (px.0 as i32, px.1 as i32)
                } else {
                    cur
                };
                let sel = selection_from_drag(a, b, self.frame.w, self.frame.h);
                let min = MIN_DRAG_DIP * self.monitor(a.0 as f32, a.1 as f32).scale;
                self.stage = if (sel.width() as f32) < min || (sel.height() as f32) < min {
                    Stage::Select { drag: None }
                } else {
                    Stage::Annotate { sel }
                };
            }
            Stage::Select { drag: None } => {}
            Stage::Annotate { sel } => {
                if let Some(pts) = self.live.take() {
                    let (cx, cy) = sel.center();
                    let min = MIN_DRAG_DIP * self.monitor(cx as f32, cy as f32).scale;
                    if pts.len() >= 2 && path_extent(&pts) >= min {
                        let geom = self.polyline(&pts);
                        self.strokes.push(Stroke {
                            pts,
                            width: self.live_width,
                            geom,
                        });
                    }
                }
            }
        }
        self.invalidate();
        Action::None
    }

    fn on_timer(&mut self, id: usize) -> Action {
        if id == TIMER_SCRIPT_DEADLINE {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_SCRIPT_DEADLINE);
            }
            if !self.finishing {
                self.outcome.error = Some("scripted capture timed out".into());
                return Action::Cancel;
            }
            return Action::None;
        }
        if id != TIMER_SCRIPT {
            return Action::None;
        }
        let Some(step) = self.script.as_mut().and_then(|s| s.pop_front()) else {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_SCRIPT);
            }
            return Action::None;
        };
        let to_client = |x: i32, y: i32| make_lparam(x - self.frame.x, y - self.frame.y);
        unsafe {
            match step {
                ScriptStep::MouseDown(x, y) => {
                    let _ = PostMessageW(
                        self.hwnd,
                        WM_LBUTTONDOWN,
                        WPARAM(MK_LBUTTON.0 as usize | SCRIPT_TAG),
                        to_client(x, y),
                    );
                }
                ScriptStep::MouseMove(x, y) => {
                    let _ = PostMessageW(
                        self.hwnd,
                        WM_MOUSEMOVE,
                        WPARAM(MK_LBUTTON.0 as usize | SCRIPT_TAG),
                        to_client(x, y),
                    );
                }
                ScriptStep::MouseUp(x, y) => {
                    let _ = PostMessageW(self.hwnd, WM_LBUTTONUP, WPARAM(SCRIPT_TAG), to_client(x, y));
                }
                ScriptStep::Alt(down) => {
                    self.alt_override = Some(down);
                    self.alt = down;
                    self.invalidate();
                }
                ScriptStep::Key(vk) => {
                    let _ = PostMessageW(self.hwnd, WM_KEYDOWN, WPARAM(vk as usize), LPARAM(0));
                }
                ScriptStep::Snapshot(path) => {
                    self.render();
                    let _ = DwmFlush();
                    let r = RectI::from_size(self.frame.x, self.frame.y, self.frame.w as i32, self.frame.h as i32);
                    let res = crate::capture::grab(r)
                        .and_then(|px| crate::encode::encode_png(&px, self.frame.w, self.frame.h))
                        .and_then(|png| std::fs::write(&path, png).map_err(|e| e.to_string()));
                    if let Err(e) = res {
                        self.outcome.error = Some(format!("snapshot failed: {e}"));
                    }
                }
            }
        }
        Action::None
    }

    // ---- rendering -------------------------------------------------------

    fn polyline(&self, pts: &[(f32, f32)]) -> Option<ID2D1PathGeometry> {
        if pts.len() < 2 {
            return None;
        }
        unsafe {
            let geom = self.d2d.CreatePathGeometry().ok()?;
            let sink = geom.Open().ok()?;
            sink.BeginFigure(pt(pts[0].0, pts[0].1), D2D1_FIGURE_BEGIN_HOLLOW);
            let rest: Vec<D2D_POINT_2F> = pts[1..].iter().map(|&(x, y)| pt(x, y)).collect();
            sink.AddLines(&rest);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(geom)
        }
    }

    fn format(&mut self, size: f32, bold: bool) -> Option<IDWriteTextFormat> {
        let key = ((size * 10.0).round() as u32, bold);
        if let Some(f) = self.formats.get(&key) {
            return Some(f.clone());
        }
        let f = unsafe {
            self.dwrite
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    if bold {
                        DWRITE_FONT_WEIGHT_SEMI_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
                .ok()?
        };
        unsafe {
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        self.formats.insert(key, f.clone());
        Some(f)
    }

    /// A measured single-line text layout: (layout, width, height).
    fn text(&mut self, s: &str, size: f32, bold: bool) -> Option<(IDWriteTextLayout, f32, f32)> {
        let format = self.format(size, bold)?;
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, &format, 10_000.0, 1_000.0).ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m).ok()?;
            Some((layout, m.widthIncludingTrailingWhitespace, m.height))
        }
    }

    fn create_gfx(&self) -> windows::core::Result<Gfx> {
        unsafe {
            let pf = D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: self.client.0,
                    height: self.client.1,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let props = |t: D2D1_RENDER_TARGET_TYPE| D2D1_RENDER_TARGET_PROPERTIES {
                r#type: t,
                pixelFormat: pf,
                // 96 dpi: one DIP = one physical pixel; chrome is scaled by hand
                // per monitor (mixed DPI).
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = self
                .d2d
                .CreateHwndRenderTarget(&props(D2D1_RENDER_TARGET_TYPE_DEFAULT), &hwnd_props)
                .or_else(|_| {
                    self.d2d
                        .CreateHwndRenderTarget(&props(D2D1_RENDER_TARGET_TYPE_SOFTWARE), &hwnd_props)
                })?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let bp = D2D1_BITMAP_PROPERTIES {
                pixelFormat: pf,
                dpiX: 96.0,
                dpiY: 96.0,
            };
            // Upload the frame in tiles no larger than the device allows.
            let max = rt.GetMaximumBitmapSize().clamp(256, 16384) as i32;
            let (fw, fh) = (self.frame.w as i32, self.frame.h as i32);
            let stride = self.frame.w * 4;
            let mut tiles = Vec::new();
            let mut ty = 0;
            while ty < fh {
                let th = (fh - ty).min(max);
                let mut tx = 0;
                while tx < fw {
                    let tw = (fw - tx).min(max);
                    let offset = (ty as usize * fw as usize + tx as usize) * 4;
                    let bmp = rt.CreateBitmap(
                        D2D_SIZE_U {
                            width: tw as u32,
                            height: th as u32,
                        },
                        Some(self.frame.bgra[offset..].as_ptr().cast()),
                        stride,
                        &bp,
                    )?;
                    tiles.push((bmp, RectI::from_size(tx, ty, tw, th)));
                    tx += tw;
                }
                ty += th;
            }
            let loupe = rt.CreateBitmap(
                D2D_SIZE_U {
                    width: LOUPE_PIXELS,
                    height: LOUPE_PIXELS,
                },
                None,
                0,
                &bp,
            )?;
            let brush = rt.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;
            let round = self.d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            Ok(Gfx {
                rt: rt.cast()?,
                tiles,
                loupe,
                brush,
                round,
            })
        }
    }

    fn render(&mut self) {
        if self.gfx.is_none() {
            match self.create_gfx() {
                Ok(g) => self.gfx = Some(g),
                Err(e) => {
                    if self.outcome.error.is_none() {
                        self.outcome.error = Some(format!("Direct2D: {e}"));
                    }
                    return;
                }
            }
        }
        let Some(g) = self.gfx.as_ref() else { return };
        let (rt, brush) = (g.rt.clone(), g.brush.clone());
        unsafe {
            rt.BeginDraw();
            let (sx, sy) = (
                self.client.0 as f32 / self.frame.w as f32,
                self.client.1 as f32 / self.frame.h as f32,
            );
            rt.SetTransform(&Matrix3x2 {
                M11: sx,
                M12: 0.0,
                M21: 0.0,
                M22: sy,
                M31: 0.0,
                M32: 0.0,
            });
            rt.Clear(Some(&rgba(0.0, 0.0, 0.0, 1.0)));
            for (bmp, r) in &g.tiles {
                rt.DrawBitmap(
                    bmp,
                    Some(&rect_of(*r)),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
        }
        self.draw_chrome(&rt, &brush);
        let res = unsafe { rt.EndDraw(None, None) };
        if let Err(e) = res {
            if e.code() == D2DERR_RECREATE_TARGET {
                self.gfx = None;
                self.invalidate();
            }
        }
    }

    fn fill(&self, rt: &ID2D1HwndRenderTarget, brush: &ID2D1SolidColorBrush, r: D2D_RECT_F, c: D2D1_COLOR_F) {
        unsafe {
            brush.SetColor(&c);
            rt.FillRectangle(&r, brush);
        }
    }

    fn fill_round(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        radius: f32,
        c: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&c);
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                brush,
            );
        }
    }

    fn draw_text(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        layout: &IDWriteTextLayout,
        x: f32,
        y: f32,
        c: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&c);
            rt.DrawTextLayout(pt(x, y), layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
    }

    fn draw_chrome(&mut self, rt: &ID2D1HwndRenderTarget, brush: &ID2D1SolidColorBrush) {
        let (fw, fh) = (self.frame.w as i32, self.frame.h as i32);
        let sel = match self.stage {
            Stage::Annotate { sel } => Some(sel),
            Stage::Select { drag: Some((a, b)) } => Some(selection_from_drag(a, b, self.frame.w, self.frame.h)),
            Stage::Select { drag: None } => None,
        };

        // Veil: everything but the selection.
        unsafe {
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }
        match sel {
            None => self.fill(rt, brush, rect_of(RectI::new(0, 0, fw, fh)), VEIL),
            Some(s) => {
                for r in [
                    RectI::new(0, 0, fw, s.top),
                    RectI::new(0, s.bottom, fw, fh),
                    RectI::new(0, s.top, s.left, s.bottom),
                    RectI::new(s.right, s.top, fw, s.bottom),
                ] {
                    if !r.is_empty() {
                        self.fill(rt, brush, rect_of(r), VEIL);
                    }
                }
            }
        }
        unsafe {
            rt.SetAntialiasMode(windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        self.buttons.clear();
        if let Some(s) = sel.filter(|s| !s.is_empty()) {
            let (cx, cy) = s.center();
            let mon = self.monitor(cx as f32, cy as f32);
            let k = mon.scale;

            // Marker strokes, clipped to the selection like the burned-in result.
            if matches!(self.stage, Stage::Annotate { .. }) {
                let live_geom = self.live.as_ref().and_then(|l| self.polyline(l));
                let round = self.gfx.as_ref().map(|g| g.round.clone());
                unsafe {
                    rt.PushAxisAlignedClip(&rect_of(s), D2D1_ANTIALIAS_MODE_ALIASED);
                    brush.SetColor(&rgba(
                        MARKER_RGB[0] as f32 / 255.0,
                        MARKER_RGB[1] as f32 / 255.0,
                        MARKER_RGB[2] as f32 / 255.0,
                        1.0,
                    ));
                    let strokes = self
                        .strokes
                        .iter()
                        .filter_map(|st| st.geom.as_ref().map(|g| (g, st.width)))
                        .chain(live_geom.as_ref().map(|g| (g, self.live_width)));
                    for (geom, width) in strokes {
                        rt.DrawGeometry(geom, brush, width, round.as_ref());
                    }
                    rt.PopAxisAlignedClip();
                }
            }

            // Outline just outside the selection.
            let lw = k.round().max(1.0);
            unsafe {
                brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.85));
                rt.DrawRectangle(
                    &rect_f(
                        s.left as f32 - lw / 2.0,
                        s.top as f32 - lw / 2.0,
                        s.right as f32 + lw / 2.0,
                        s.bottom as f32 + lw / 2.0,
                    ),
                    brush,
                    lw,
                    None,
                );
            }

            // Size badge, above the selection unless that leaves the monitor.
            let label = format!("{} \u{00D7} {}", s.width(), s.height());
            if let Some((layout, tw, th)) = self.text(&label, 12.0 * k, false) {
                let (bw, bh) = (tw + 16.0 * k, th + 4.0 * k);
                let above = s.top as f32 - mon.rect.top as f32 > 28.0 * k;
                let want = (
                    s.left as f32,
                    if above {
                        s.top as f32 - 26.0 * k
                    } else {
                        s.top as f32 + 6.0 * k
                    },
                );
                let (x, y) = clamp_box(want, bw, bh, mon.rect, 0.0);
                self.fill_round(
                    rt,
                    brush,
                    rect_f(x, y, x + bw, y + bh),
                    4.0 * k,
                    rgba(0.0, 0.0, 0.0, 0.75),
                );
                self.draw_text(rt, brush, &layout, x + 8.0 * k, y + 2.0 * k, rgba(1.0, 1.0, 1.0, 1.0));
            }

            if let Stage::Annotate { .. } = self.stage {
                self.draw_toolbar(rt, brush, s, mon);
            }
        }

        if let Some(err) = self.error.clone() {
            let mon = match sel {
                Some(s) => {
                    let (cx, cy) = s.center();
                    self.monitor(cx as f32, cy as f32)
                }
                None => self.monitor(0.0, 0.0),
            };
            let k = mon.scale;
            let msg = format!("{err} \u{2014} press Enter to retry or Esc to cancel.");
            if let Some((layout, tw, th)) = self.text(&msg, 13.0 * k, false) {
                let (bw, bh) = (tw + 28.0 * k, th + 16.0 * k);
                let want = (
                    (mon.rect.left + mon.rect.right) as f32 / 2.0 - bw / 2.0,
                    mon.rect.top as f32 + 24.0 * k,
                );
                let (x, y) = clamp_box(want, bw, bh, mon.rect, 8.0 * k);
                self.fill_round(
                    rt,
                    brush,
                    rect_f(x, y, x + bw, y + bh),
                    6.0 * k,
                    rgba(0.63, 0.094, 0.094, 0.94),
                );
                self.draw_text(rt, brush, &layout, x + 14.0 * k, y + 8.0 * k, rgba(1.0, 1.0, 1.0, 1.0));
            }
        }

        if self.alt {
            if let Some(c) = self.cursor {
                self.draw_loupe(rt, brush, c);
            }
        }
    }

    fn draw_toolbar(&mut self, rt: &ID2D1HwndRenderTarget, brush: &ID2D1SolidColorBrush, s: RectI, mon: Monitor) {
        let k = mon.scale;
        let size = 12.0 * k;
        let (Some(undo), Some(copy), Some(hint)) = (
            self.text("\u{21A9} Undo", size, false),
            self.text("\u{2713} Copy", size, false),
            self.text(
                "draw with the mouse \u{00B7} Enter to copy \u{00B7} hold Alt to pick a colour",
                size,
                false,
            ),
        ) else {
            return;
        };
        let (pad_x, pad_y, gap) = (6.0 * k, 4.0 * k, 6.0 * k);
        let (bpx, bpy) = (10.0 * k, 3.0 * k);
        let bh = undo.2.max(copy.2) + 2.0 * bpy;
        let undo_w = undo.1 + 2.0 * bpx;
        let copy_w = copy.1 + 2.0 * bpx;
        let hint_w = hint.1 + 8.0 * k;
        let bar_w = pad_x + undo_w + gap + copy_w + gap + hint_w + pad_x;
        let bar_h = bh + 2.0 * pad_y;
        let (x, y) = clamp_box(
            (s.left as f32, s.bottom as f32 + 8.0 * k),
            bar_w,
            bar_h,
            mon.rect,
            8.0 * k,
        );
        self.fill_round(
            rt,
            brush,
            rect_f(x, y, x + bar_w, y + bar_h),
            6.0 * k,
            rgba(0.0, 0.0, 0.0, 0.75),
        );

        let by = y + pad_y;
        let undo_r = rect_f(x + pad_x, by, x + pad_x + undo_w, by + bh);
        let copy_r = rect_f(undo_r.right + gap, by, undo_r.right + gap + copy_w, by + bh);
        let can_undo = !self.strokes.is_empty();
        let hover = |b: Button| self.hover == Some(b) || self.pressed == Some(b);
        let undo_bg = if hover(Button::Undo) && can_undo { 0.28 } else { 0.15 };
        self.fill_round(rt, brush, undo_r, 4.0 * k, rgba(1.0, 1.0, 1.0, undo_bg));
        let red = rgba(1.0, 59.0 / 255.0, 48.0 / 255.0, 1.0);
        let copy_bg = if hover(Button::Copy) {
            rgba(1.0, 0.36, 0.3, 1.0)
        } else {
            red
        };
        self.fill_round(rt, brush, copy_r, 4.0 * k, copy_bg);
        let white = |a: f32| rgba(1.0, 1.0, 1.0, a);
        self.draw_text(
            rt,
            brush,
            &undo.0,
            undo_r.left + bpx,
            by + bpy,
            white(if can_undo { 1.0 } else { 0.4 }),
        );
        self.draw_text(rt, brush, &copy.0, copy_r.left + bpx, by + bpy, white(1.0));
        self.draw_text(
            rt,
            brush,
            &hint.0,
            copy_r.right + gap + 4.0 * k,
            by + (bh - hint.2) / 2.0,
            white(0.55),
        );
        self.buttons.push((copy_r, Button::Copy));
        if can_undo {
            self.buttons.push((undo_r, Button::Undo));
        }
    }

    /// Magnified raw frame pixels around the pointer + swatch + hex. Sampled
    /// from the frozen frame only (never the veil or the marker layer).
    fn draw_loupe(&mut self, rt: &ID2D1HwndRenderTarget, brush: &ID2D1SolidColorBrush, c: (f32, f32)) {
        let Some(loupe) = self.gfx.as_ref().map(|g| g.loupe.clone()) else {
            return;
        };
        let mon = self.monitor(c.0, c.1);
        let k = mon.scale;
        let (px, py) = self.pixel(c);
        let (fw, fh) = (self.frame.w as i64, self.frame.h as i64);
        let n = LOUPE_PIXELS as i64;
        let half = n / 2;
        let mut buf = vec![0u8; (n * n * 4) as usize];
        for dy in 0..n {
            for dx in 0..n {
                let (sx, sy) = (px as i64 + dx - half, py as i64 + dy - half);
                let o = ((dy * n + dx) * 4) as usize;
                if sx >= 0 && sy >= 0 && sx < fw && sy < fh {
                    let i = ((sy * fw + sx) * 4) as usize;
                    buf[o..o + 4].copy_from_slice(&self.frame.bgra[i..i + 4]);
                } else {
                    buf[o + 3] = 255;
                }
            }
        }
        let hex = pixel_hex(&self.frame.bgra, self.frame.w, self.frame.h, px, py);
        let cell = (LOUPE_CELL_DIP * k).round().max(6.0);
        let grid = cell * n as f32;
        let pad = (6.0 * k).round();
        let Some((layout, _tw, th)) = self.text(&hex, 12.0 * k, true) else {
            return;
        };
        let row_h = th.max(14.0 * k);
        let (bw, bh) = (grid + 2.0 * pad, grid + 3.0 * pad + row_h);
        let (x, y) = place_near_cursor(c, bw, bh, (16.0 * k, 18.0 * k), mon.rect);
        let (x, y) = (x.round(), y.round());
        self.fill_round(
            rt,
            brush,
            rect_f(x, y, x + bw, y + bh),
            6.0 * k,
            rgba(0.0, 0.0, 0.0, 0.85),
        );
        let (gx, gy) = (x + pad, y + pad);
        unsafe {
            let _ = loupe.CopyFromMemory(
                Some(&D2D_RECT_U {
                    left: 0,
                    top: 0,
                    right: LOUPE_PIXELS,
                    bottom: LOUPE_PIXELS,
                }),
                buf.as_ptr().cast(),
                LOUPE_PIXELS * 4,
            );
            rt.DrawBitmap(
                &loupe,
                Some(&rect_f(gx, gy, gx + grid, gy + grid)),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
            // Centre pixel: dark + light outline so it reads on any colour.
            let (cx0, cy0) = (gx + cell * half as f32, gy + cell * half as f32);
            brush.SetColor(&rgba(0.0, 0.0, 0.0, 0.9));
            rt.DrawRectangle(
                &rect_f(cx0 - 0.5, cy0 - 0.5, cx0 + cell + 0.5, cy0 + cell + 0.5),
                brush,
                2.0,
                None,
            );
            brush.SetColor(&rgba(1.0, 1.0, 1.0, 1.0));
            rt.DrawRectangle(
                &rect_f(cx0 + 0.5, cy0 + 0.5, cx0 + cell - 0.5, cy0 + cell - 0.5),
                brush,
                1.0,
                None,
            );
        }
        let ry = gy + grid + pad;
        let sw = 12.0 * k;
        let sy = ry + (row_h - sw) / 2.0;
        let i = ((py as usize * self.frame.w as usize) + px as usize) * 4;
        let p = &self.frame.bgra[i..i + 3];
        let swatch = rgba(p[2] as f32 / 255.0, p[1] as f32 / 255.0, p[0] as f32 / 255.0, 1.0);
        self.fill(rt, brush, rect_f(gx, sy, gx + sw, sy + sw), swatch);
        unsafe {
            brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.45));
            rt.DrawRectangle(
                &rect_f(gx + 0.5, sy + 0.5, gx + sw - 0.5, sy + sw - 0.5),
                brush,
                1.0,
                None,
            );
        }
        self.draw_text(
            rt,
            brush,
            &layout,
            gx + sw + 6.0 * k,
            ry + (row_h - th) / 2.0,
            rgba(1.0, 1.0, 1.0, 1.0),
        );
    }
}
