//! Alt-drag window management (Windows): hold **Alt** and drag anywhere in a
//! window to move it, hold **Alt** and **right-drag** to resize it —
//! Hyprland's `movewindow` / `resizewindow` mouse binds, applied to any
//! window system-wide.
//!
//! Architecture (same as AltSnap/AltDrag; tuned on-device in v1 — keep it):
//!
//! - **Hook thread** (`hook`): a `WH_MOUSE_LL` hook on a dedicated
//!   message-pump thread. It only *records* a grab and swallows the grab's
//!   button events. It NEVER swallows `WM_MOUSEMOVE` (an LL hook runs before
//!   the system applies input, so swallowing a move freezes the cursor; with
//!   relative mouse input the window then springs back to the grab point) and
//!   NEVER calls `SetWindowPos`/`ShowWindow` (they block on the target app's
//!   thread and would stall system-wide input past the LL-hook timeout). The
//!   hover indicator overlay (`hover`) lives on this thread too.
//! - **Mover thread** (`mover`): polls `GetCursorPos` at ~200 Hz
//!   (`timeBeginPeriod(1)` only while dragging) and repositions the window,
//!   raising it on grab via `AttachThreadInput` + `SetForegroundWindow` +
//!   `BringWindowToTop`.
//! - Fullscreen / borderless games are left alone; resize picks the snapped
//!   half's free edge, else a cleanly tiled edge, else the 2×2 quadrant;
//!   tiled neighbours resize together in one `DeferWindowPos` batch; moves
//!   Aero-Snap to halves / quarters / maximize on release.
//!
//! Geometry is pure and unit-tested in `geometry`; Win32 queries are in
//! `win` and `snap`.

mod geometry;
mod hook;
mod hover;
mod mover;
mod snap;
mod win;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, MSG, PM_NOREMOVE, WH_MOUSE_LL, WM_QUIT, WM_USER,
};

/// How long `set_enabled(false)` waits for each internal thread to exit
/// before detaching it (it should take a few ms; this only guards against a
/// target app hung inside a synchronous `SetWindowPos`).
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

struct Running {
    hook_tid: u32,
    hook_thread: JoinHandle<()>,
    mover_run: Arc<AtomicBool>,
    mover_thread: JoinHandle<()>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// Install (true) or remove (false) the global Alt-drag hooks. Idempotent,
/// callable from any thread. Hooks run on their own internal threads; on
/// disable both threads are stopped and joined and the hook is removed.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if enabled {
        if running.is_none() {
            *running = Some(start()?);
        }
    } else if let Some(r) = running.take() {
        stop(r);
    }
    Ok(())
}

/// Per-monitor-v2 DPI awareness for our threads, so `GetWindowRect`,
/// `GetCursorPos`, `SetWindowPos` and the LL hook's `pt` (always physical
/// pixels) agree regardless of the host process's manifest.
fn set_thread_dpi_aware() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn start() -> Result<Running, String> {
    hook::cancel_drag();

    // Hook thread: install the hook, report back (thread id or error), then
    // pump messages until WM_QUIT.
    let (tx, rx) = mpsc::channel::<Result<u32, String>>();
    let hook_thread = std::thread::Builder::new()
        .name("window-drag-hook".into())
        .spawn(move || unsafe {
            set_thread_dpi_aware();
            // Force-create this thread's message queue before reporting the
            // thread id, so a PostThreadMessageW(WM_QUIT) can't be lost.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);

            // hMod must reference the module containing the hook proc; this
            // crate is linked into the process's main module.
            let hinst = hook::module_instance();
            let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(hook::mouse_proc), hinst, 0) {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(format!("SetWindowsHookExW failed: {e}")));
                    return;
                }
            };
            let _ = tx.send(Ok(GetCurrentThreadId()));

            // The hover indicator lives on this thread so its timer + paint
            // messages ride the same pump the hook needs.
            hover::create_indicator(hinst);

            // LL hooks are delivered to the thread that installed them, so
            // this thread must pump; the indicator's WM_TIMER needs it too.
            // `stop` breaks the loop by posting WM_QUIT.
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            hover::destroy_indicator();
            let _ = UnhookWindowsHookEx(hook);
        })
        .map_err(|e| format!("window drag: spawning hook thread failed: {e}"))?;

    let hook_tid = match rx.recv() {
        Ok(Ok(tid)) => tid,
        Ok(Err(e)) => {
            let _ = hook_thread.join();
            return Err(format!("window drag: {e}"));
        }
        Err(_) => {
            let _ = hook_thread.join();
            return Err("window drag: hook thread exited during startup".into());
        }
    };

    // Mover thread: does all SetWindowPos work, decoupled from the hook.
    let mover_run = Arc::new(AtomicBool::new(true));
    let run = Arc::clone(&mover_run);
    let mover_thread = match std::thread::Builder::new()
        .name("window-drag-mover".into())
        .spawn(move || {
            set_thread_dpi_aware();
            mover::mover_loop(&run);
        }) {
        Ok(h) => h,
        Err(e) => {
            quit_hook_thread(hook_tid);
            join_with_timeout(hook_thread, "hook");
            return Err(format!("window drag: spawning mover thread failed: {e}"));
        }
    };

    Ok(Running {
        hook_tid,
        hook_thread,
        mover_run,
        mover_thread,
    })
}

fn stop(r: Running) {
    r.mover_run.store(false, Ordering::Relaxed);
    hook::cancel_drag();
    quit_hook_thread(r.hook_tid);
    join_with_timeout(r.hook_thread, "hook");
    join_with_timeout(r.mover_thread, "mover");
}

fn quit_hook_thread(tid: u32) {
    unsafe {
        if let Err(e) = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) {
            eprintln!("window drag: posting WM_QUIT to hook thread failed: {e}");
        }
    }
}

/// Join `h`, but give up (detach) after `STOP_TIMEOUT` rather than hang the
/// caller. The mover can only overrun if a target app is hung inside a
/// synchronous SetWindowPos; it exits on its own once that returns.
fn join_with_timeout(h: JoinHandle<()>, what: &str) {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while !h.is_finished() {
        if Instant::now() >= deadline {
            eprintln!("window drag: {what} thread did not stop in time; detaching");
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let _ = h.join();
}
