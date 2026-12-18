//! Screen capture: GDI BitBlt of the whole virtual screen (all monitors, like
//! v1 on Windows), the monitor layout in frame coordinates, and the wait for
//! our own windows (the palette) to disappear before freezing the frame.
//!
//! Everything here must run on a thread that is per-monitor-v2 DPI aware so
//! that metrics and the blit are in physical pixels (see `lib.rs`).

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits,
    GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC,
    HMONITOR, MONITORINFO, ROP_CODE, SRCCOPY,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    GWL_EXSTYLE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_TRANSPARENT,
};

use crate::geom::{Monitor, RectI};

/// A frozen frame: BGRA, top-down, stride = `w * 4`, alpha forced to 255.
pub struct Frame {
    /// Screen position of the frame's top-left pixel (virtual-screen origin).
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    /// Monitors in frame coordinates.
    pub monitors: Vec<Monitor>,
}

impl Frame {
    pub fn bounds(&self) -> RectI {
        RectI::new(0, 0, self.w as i32, self.h as i32)
    }
}

/// The virtual screen rect in physical screen coordinates.
pub fn virtual_screen() -> RectI {
    unsafe {
        RectI::from_size(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Grab a screen rect (physical screen coordinates) into a BGRA buffer.
pub fn grab(r: RectI) -> Result<Vec<u8>, String> {
    let (w, h) = (r.width(), r.height());
    if w <= 0 || h <= 0 {
        return Err("empty capture rect".into());
    }
    unsafe {
        let screen = GetDC(HWND::default());
        if screen.is_invalid() {
            return Err("GetDC failed".into());
        }
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp);
        let mut ok = BitBlt(
            mem,
            0,
            0,
            w,
            h,
            screen,
            r.left,
            r.top,
            ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
        )
        .is_ok();
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        if ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            ok = GetDIBits(
                mem,
                bmp,
                0,
                h as u32,
                Some(buf.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            ) != 0;
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(HWND::default(), screen);
        if !ok {
            return Err("screen capture (BitBlt) failed".into());
        }
        for a in buf.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
        Ok(buf)
    }
}

/// Freeze the whole virtual screen.
pub fn capture_frame() -> Result<Frame, String> {
    let vs = virtual_screen();
    let bgra = grab(vs)?;
    let monitors = monitors()
        .into_iter()
        .map(|m| Monitor {
            rect: m.rect.offset(-vs.left, -vs.top),
            scale: m.scale,
        })
        .collect();
    Ok(Frame {
        x: vs.left,
        y: vs.top,
        w: vs.width() as u32,
        h: vs.height() as u32,
        bgra,
        monitors,
    })
}

/// All monitors in physical screen coordinates with their effective DPI scale.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(hmon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<Monitor>);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let r = mi.rcMonitor;
            out.push(Monitor {
                rect: RectI::new(r.left, r.top, r.right, r.bottom),
                scale: dx.max(48) as f32 / 96.0,
            });
        }
        TRUE
    }
    let mut out: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// Whether any top-level window of this process is currently on screen
/// (visible, not cloaked, non-empty, not click-through). Click-through windows
/// (HUD/indicator overlays) are ignored so they can't stall every capture.
fn own_window_on_screen() -> bool {
    struct Search {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        let s = &mut *(data.0 as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != s.pid || !IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0 {
            return TRUE;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return TRUE;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() || r.right <= r.left || r.bottom <= r.top {
            return TRUE;
        }
        s.found = true;
        BOOL(0)
    }
    let mut s = Search {
        pid: unsafe { GetCurrentProcessId() },
        found: false,
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut s as *mut _ as isize));
    }
    s.found
}

/// Wait (bounded) until none of our own windows is on screen — the palette was
/// asked to hide just before the capture — then let DWM compose a couple of
/// frames so the frozen frame can't contain it (or its fade-out).
pub fn wait_for_own_windows_hidden(max: Duration) {
    let start = Instant::now();
    let mut saw_window = false;
    while own_window_on_screen() {
        saw_window = true;
        if start.elapsed() >= max {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if saw_window {
        // Let any hide transition finish (v1 waited ~220 ms in total).
        std::thread::sleep(Duration::from_millis(120));
    }
    unsafe {
        let _ = DwmFlush();
        let _ = DwmFlush();
    }
}
