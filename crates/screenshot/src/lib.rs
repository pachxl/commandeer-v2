//! Region screenshot + annotation overlay (native rewrite of v1's screenshot
//! tool). OWNER: screenshot agent.
//!
//! Flow: [`start`] spawns a capture thread → wait until our own windows (the
//! palette) are off screen → freeze the whole virtual screen (GDI, physical
//! pixels, all monitors) → a topmost overlay on the same thread shows the
//! frozen frame (cloaked until its first frame is presented) → select a
//! region, annotate, Enter → crop + burn-in strokes → PNG (WIC) saved to
//! `Pictures\Screenshots` and copied to the clipboard → toast via `Ctx`.
//! The frame lives in memory only; nothing is written to disk but the result.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use commandeer_core::{Ctx, Item, Provider, StepResult};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

mod capture;
mod encode;
mod geom;
mod naming;
mod overlay;
mod raster;

/// True from `start` until the overlay is gone (one capture at a time).
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Resets [`RUNNING`] even if the capture thread panics.
struct RunningGuard;

impl RunningGuard {
    fn acquire() -> Option<Self> {
        (!RUNNING.swap(true, Ordering::SeqCst)).then_some(RunningGuard)
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Start a capture. Non-blocking, callable from any thread; ignored if a
/// capture is already in progress. Our own visible windows (the palette) are
/// waited out before the screen is frozen, so callers should ask the palette
/// to hide first (`ctx.ui.hide()`).
pub fn start(ctx: &Ctx) {
    let Some(guard) = RunningGuard::acquire() else {
        return;
    };
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new().name("screenshot".into()).spawn(move || {
        let _guard = guard;
        let out = run_capture(&ctx, None, true);
        if let Some(e) = out.error.filter(|_| out.saved.is_none() && !out.cancelled) {
            ctx.error(format!("Screenshot failed: {e}"));
        }
    });
    if let Err(e) = spawned {
        // The guard moved into the closure and was dropped with it.
        eprintln!("screenshot: could not spawn the capture thread: {e}");
    }
}

/// Whether a capture (overlay) is currently running.
pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Root command(s): "Take Screenshot".
pub fn provider() -> Arc<dyn Provider> {
    struct P;
    impl Provider for P {
        fn id(&self) -> &str {
            "screenshot"
        }
        fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
            vec![Item::new("screenshot:take", "Take Screenshot")
                .sublabel("Select a region \u{2014} copied to the clipboard and saved to Pictures\\Screenshots")
                .named_icon("screenshot")
                .section("Tools")
                .keywords([
                    "screenshot",
                    "screen",
                    "capture",
                    "snip",
                    "snipping",
                    "region",
                    "grab",
                    "print screen",
                ])
                .action_label("Take Screenshot")
                .action(|ctx| {
                    // Hide first; the capture thread waits until the palette is
                    // really off screen before freezing the frame.
                    ctx.ui.hide();
                    start(ctx);
                    StepResult::Close
                })]
        }
    }
    Arc::new(P)
}

/// Result of one capture.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// The saved PNG.
    pub saved: Option<PathBuf>,
    /// Alt-click: the hex colour copied instead of the image.
    pub copied_color: Option<String>,
    /// Saved, but the clipboard copy failed.
    pub clipboard_error: Option<String>,
    pub cancelled: bool,
    pub error: Option<String>,
    /// Physical screen position and size of the frozen frame.
    pub frame_origin: (i32, i32),
    pub frame_size: (u32, u32),
}

/// One scripted input for [`run_scripted`]. Coordinates are physical screen
/// (virtual-screen) pixels. Steps are delivered as window messages to the
/// overlay (no real input is synthesised), one every ~30 ms.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum ScriptStep {
    MouseDown(i32, i32),
    MouseMove(i32, i32),
    MouseUp(i32, i32),
    /// Pretend Alt is held (`true`) or released.
    Alt(bool),
    /// A key press (virtual-key code), e.g. `0x0D` Enter, `0x1B` Escape.
    Key(u16),
    /// Screen-grab the overlay as it is drawn right now into a PNG (debugging).
    Snapshot(PathBuf),
}

/// Test hook: run the real capture + overlay driven by `steps`, blocking until
/// it ends. The overlay never takes focus; it is cancelled if the script has
/// not finished after ~4 s. `use_clipboard = false` leaves the clipboard alone.
#[doc(hidden)]
pub fn run_scripted(ctx: &Ctx, steps: Vec<ScriptStep>, use_clipboard: bool) -> Outcome {
    let Some(guard) = RunningGuard::acquire() else {
        return Outcome {
            error: Some("a capture is already running".into()),
            ..Default::default()
        };
    };
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _guard = guard;
        run_capture(&ctx, Some(steps), use_clipboard)
    })
    .join()
    .unwrap_or_else(|_| Outcome {
        error: Some("capture thread panicked".into()),
        ..Default::default()
    })
}

/// The capture thread body.
fn run_capture(ctx: &Ctx, script: Option<Vec<ScriptStep>>, use_clipboard: bool) -> Outcome {
    unsafe {
        // Physical pixels for metrics, the blit and our window, whatever the
        // process default is.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    capture::wait_for_own_windows_hidden(Duration::from_millis(600));
    let out = match capture::capture_frame() {
        Ok(frame) => overlay::run(ctx, frame, script, use_clipboard),
        Err(e) => Outcome {
            error: Some(e),
            ..Default::default()
        },
    };
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use commandeer_core::{Config, ConfigStore, NullUi};

    #[test]
    fn provider_exposes_take_screenshot() {
        let ctx = Ctx::new(ConfigStore::in_memory(Config::default()), Arc::new(NullUi));
        let p = provider();
        assert_eq!(p.id(), "screenshot");
        let items = p.commands(&ctx);
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!(it.id, "screenshot:take");
        assert_eq!(it.label, "Take Screenshot");
        assert_eq!(it.icon, commandeer_core::Icon::named("screenshot"));
        assert!(commandeer_core::ICON_NAMES.contains(&"screenshot"));
        for k in ["capture", "snip", "region"] {
            assert!(it.keywords.iter().any(|x| x == k), "missing keyword {k}");
        }
        assert!(it.action.is_some());
    }

    #[test]
    fn running_guard_is_exclusive_and_released() {
        // Other tests don't take the guard, so this is deterministic.
        let g = RunningGuard::acquire().expect("free");
        assert!(is_running());
        assert!(RunningGuard::acquire().is_none());
        drop(g);
        assert!(!is_running());
    }
}
