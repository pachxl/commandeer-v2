//! Scripted end-to-end run of the real capture + overlay (no real input is
//! synthesised; steps are posted to the overlay window). Selects a region,
//! draws a stroke, optionally hovers with Alt and snapshots the overlay, then
//! presses Enter (or Alt-clicks) to save. Visible for well under 2 s.
//!
//! Env:
//! - `SHOT_REGION=x0,y0,x1,y1`  selection in physical screen px (default 200,150,700,450)
//! - `SHOT_SNAPSHOT=path.png`   screen-grab the overlay (with the Alt loupe) mid-run
//! - `SHOT_CLIPBOARD=1`         also copy to the clipboard (default: leave it alone)
//! - `SHOT_ALT_CLICK=1`         finish with an Alt-click (copies a hex colour)
//! - `SHOT_CANCEL=1`            press Escape instead of finishing
//!
//! Prints the outcome; the caller is responsible for deleting the saved PNG.

use std::sync::Arc;

use commandeer_core::{Config, ConfigStore, Ctx, ToastKind, UiHandle};
use commandeer_screenshot::{run_scripted, ScriptStep};

struct PrintUi;

impl UiHandle for PrintUi {
    fn toast(&self, message: &str, kind: ToastKind) {
        println!("toast[{kind:?}]: {message}");
    }
    fn show(&self) {}
    fn hide(&self) {}
    fn toggle(&self) {}
    fn reload(&self) {}
    fn apply_appearance(&self) {}
    fn preview_theme(&self, _: Option<&str>) {}
    fn navigate_to(&self, _: &str) {}
}

fn main() {
    let region: Vec<i32> = std::env::var("SHOT_REGION")
        .unwrap_or_else(|_| "200,150,700,450".into())
        .split(',')
        .map(|v| v.trim().parse().expect("SHOT_REGION: integers"))
        .collect();
    let (x0, y0, x1, y1) = (region[0], region[1], region[2], region[3]);
    let flag = |k: &str| std::env::var(k).map(|v| v == "1").unwrap_or(false);

    // The drag includes both end pixels: x0..x1-1 selects x1-x0 columns.
    let mut steps = vec![
        ScriptStep::MouseDown(x0, y0),
        ScriptStep::MouseMove((x0 + x1) / 2, (y0 + y1) / 2),
        ScriptStep::MouseMove(x1 - 1, y1 - 1),
        ScriptStep::MouseUp(x1 - 1, y1 - 1),
    ];
    // A "circle-ish" stroke inside the selection.
    let (cx, cy) = ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0);
    let (rx, ry) = ((x1 - x0) as f32 * 0.3, (y1 - y0) as f32 * 0.3);
    let pts: Vec<(i32, i32)> = (0..=24)
        .map(|i| {
            let a = i as f32 / 24.0 * std::f32::consts::TAU * 0.9;
            ((cx + rx * a.cos()) as i32, (cy + ry * a.sin()) as i32)
        })
        .collect();
    steps.push(ScriptStep::MouseDown(pts[0].0, pts[0].1));
    // Several moves per step keep the run short.
    for p in &pts[1..] {
        steps.push(ScriptStep::MouseMove(p.0, p.1));
    }
    let last = *pts.last().unwrap();
    steps.push(ScriptStep::MouseUp(last.0, last.1));
    // A stray tiny stroke that must be ignored, and an undone stroke.
    steps.push(ScriptStep::MouseDown(x0 + 10, y0 + 10));
    steps.push(ScriptStep::MouseUp(x0 + 11, y0 + 10));
    steps.push(ScriptStep::MouseDown(x0 + 20, y1 - 20));
    steps.push(ScriptStep::MouseMove(x1 - 20, y1 - 20));
    steps.push(ScriptStep::MouseUp(x1 - 20, y1 - 20));
    steps.push(ScriptStep::Key(0x08)); // Backspace: undo that last stroke

    let probe = (x0 + 30, y0 + 30);
    if let Ok(path) = std::env::var("SHOT_SNAPSHOT") {
        steps.push(ScriptStep::Alt(true));
        steps.push(ScriptStep::MouseMove(probe.0, probe.1));
        steps.push(ScriptStep::Snapshot(path.into()));
        steps.push(ScriptStep::Alt(false));
    }
    if flag("SHOT_CANCEL") {
        steps.push(ScriptStep::Key(0x1B));
    } else if flag("SHOT_ALT_CLICK") {
        steps.push(ScriptStep::Alt(true));
        steps.push(ScriptStep::MouseDown(probe.0, probe.1));
    } else {
        steps.push(ScriptStep::Key(0x0D));
    }

    print_monitors();
    let ctx = Ctx::new(ConfigStore::in_memory(Config::default()), Arc::new(PrintUi));
    let t = std::time::Instant::now();
    let out = run_scripted(&ctx, steps, flag("SHOT_CLIPBOARD"));
    println!("elapsed: {:?}", t.elapsed());
    println!("frame: origin {:?} size {:?}", out.frame_origin, out.frame_size);
    println!("saved: {:?}", out.saved);
    println!("copied_color: {:?}", out.copied_color);
    println!("clipboard_error: {:?}", out.clipboard_error);
    println!("cancelled: {}", out.cancelled);
    println!("error: {:?}", out.error);
}

/// Physical monitor rects and effective DPI (to know whether the run covered
/// mixed DPI).
fn print_monitors() {
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
    use windows::Win32::UI::HiDpi::{
        GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
    };
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, _: LPARAM) -> BOOL {
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(h, &mut mi);
        let (mut dx, mut dy) = (0, 0);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let r = mi.rcMonitor;
        println!(
            "monitor: ({}, {}) - ({}, {}) dpi {dx}",
            r.left, r.top, r.right, r.bottom
        );
        TRUE
    }
    unsafe {
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(cb), LPARAM(0));
        SetThreadDpiAwarenessContext(prev);
    }
}
