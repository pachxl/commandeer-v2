//! Cross-thread plumbing: every request from a [`UiHandle`] call or a worker
//! thread becomes a [`Msg`] on an mpsc channel, followed by a `PostMessage`
//! that wakes the UI thread, which drains the channel.

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use commandeer_core::{Item, PanelData, SliderRow, StepResult, ToastKind, UiHandle};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::shellicon::Pixels;

/// Posted to the palette window whenever the channel has new messages.
pub const WM_APP_WAKE: u32 = WM_APP + 1;

pub enum Msg {
    // ── UiHandle requests ──
    Toast(String, ToastKind),
    Show,
    Hide,
    Toggle,
    Reload,
    ApplyAppearance,
    PreviewTheme(Option<String>),
    NavigateTo(String),
    /// Re-read `frecency.json` (after the v1 import replaced it).
    ReloadFrecency,
    // ── Worker results ──
    RootCommands {
        gen: u64,
        provider: usize,
        items: Vec<Item>,
    },
    SearchResults {
        gen: u64,
        provider: usize,
        items: Vec<Item>,
    },
    StepLoaded {
        level: u64,
        seq: u64,
        result: Result<Vec<Item>, String>,
    },
    SliderLoaded {
        level: u64,
        value: f64,
    },
    SliderSent {
        level: u64,
    },
    SliderRowsLoaded {
        level: u64,
        seq: u64,
        result: Result<Vec<SliderRow>, String>,
    },
    SliderRowSent {
        level: u64,
        row: String,
    },
    /// An item action / input commit / form submit / hotkey capture finished.
    ActionDone {
        level: u64,
        result: StepResult,
    },
    HighlightDone,
    LiveValue {
        key: String,
        result: Result<String, String>,
    },
    PanelData {
        index: usize,
        data: PanelData,
    },
    Icon {
        path: PathBuf,
        px: u32,
        pixels: Option<Pixels>,
    },
}

/// Shared between the UI thread, workers and every `UiHandle` clone.
pub struct Shared {
    tx: Sender<Msg>,
    hwnd: AtomicIsize,
}

impl Shared {
    pub fn new(tx: Sender<Msg>) -> Arc<Shared> {
        Arc::new(Shared {
            tx,
            hwnd: AtomicIsize::new(0),
        })
    }

    pub fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd.load(Ordering::SeqCst) as *mut _)
    }

    /// Queue a message and wake the UI thread. Never blocks.
    pub fn post(&self, msg: Msg) {
        if self.tx.send(msg).is_ok() {
            let hwnd = self.hwnd();
            if !hwnd.0.is_null() {
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_WAKE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

/// The `UiHandle` given to callbacks via `Ctx`.
pub struct PaletteHandle(pub Arc<Shared>);

impl UiHandle for PaletteHandle {
    fn toast(&self, message: &str, kind: ToastKind) {
        self.0.post(Msg::Toast(message.to_string(), kind));
    }
    fn show(&self) {
        self.0.post(Msg::Show);
    }
    fn hide(&self) {
        self.0.post(Msg::Hide);
    }
    fn toggle(&self) {
        self.0.post(Msg::Toggle);
    }
    fn reload(&self) {
        self.0.post(Msg::Reload);
    }
    fn apply_appearance(&self) {
        self.0.post(Msg::ApplyAppearance);
    }
    fn preview_theme(&self, theme: Option<&str>) {
        self.0.post(Msg::PreviewTheme(theme.map(str::to_string)));
    }
    fn navigate_to(&self, id: &str) {
        self.0.post(Msg::NavigateTo(id.to_string()));
    }
}

/// Run `f` on a fresh worker thread and post its result. If the callback
/// panics, `fallback` is posted instead (so the UI never waits forever).
pub fn spawn<F>(shared: &Arc<Shared>, fallback: Option<Msg>, f: F)
where
    F: FnOnce() -> Option<Msg> + Send + 'static,
{
    let shared = shared.clone();
    let _ = std::thread::Builder::new()
        .name("commandeer-worker".into())
        .spawn(move || {
            // A panicking callback must not take the palette down with it.
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
                Ok(Some(msg)) => shared.post(msg),
                Ok(None) => {}
                Err(_) => {
                    if let Some(msg) = fallback {
                        shared.post(msg);
                    }
                }
            }
        });
}
