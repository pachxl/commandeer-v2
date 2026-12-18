//! Native palette window (Win32 + Direct2D/DirectWrite). OWNER: ui agent.
//!
//! Public API (the `app` crate depends on exactly this — keep it stable):
//! [`PaletteOptions`], [`Palette::create`], [`Palette::ctx`], [`Palette::handle`]
//! and [`run_message_loop`].
#![allow(clippy::type_complexity)]

mod app;
mod clipboard;
mod frecency;
mod fuzzy;
mod gfx;
mod handle;
mod hotkey;
mod hud;
mod icons;
mod input;
mod markdown;
mod nav;
mod paint;
mod ranking;
mod shellicon;
mod style;
mod textedit;
mod window;

use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use commandeer_core::{ConfigStore, Ctx, Panel, Provider, UiHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use crate::handle::{Msg, PaletteHandle, Shared};

pub use crate::hotkey::Mods as HotkeyMods;

/// Format a key combination the way the hotkey capture step reports it
/// (`Ctrl+Shift+Space`, `Alt+Space`, `Insert`, `F13`). `None` for a bare modifier.
pub fn format_hotkey(vk: u16, mods: HotkeyMods) -> Option<String> {
    hotkey::format_hotkey(vk, mods)
}

pub struct PaletteOptions {
    pub config: ConfigStore,
    pub providers: Vec<Arc<dyn Provider>>,
    pub panels: Vec<Arc<dyn Panel>>,
}

/// Handle to the palette. Cheap to clone, `Send + Sync`.
#[derive(Clone)]
pub struct Palette {
    ctx: Ctx,
    shared: Arc<Shared>,
}

impl Palette {
    /// Create the (hidden) palette window. Must be called on the thread that
    /// later calls [`run_message_loop`] (the main thread).
    pub fn create(opts: PaletteOptions) -> windows::core::Result<Palette> {
        unsafe {
            // Fails harmlessly when the manifest / an earlier call already set it.
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let (tx, rx) = mpsc::channel();
        let shared = Shared::new(tx);
        let ui: Arc<dyn UiHandle> = Arc::new(PaletteHandle(shared.clone()));
        let ctx = Ctx::new(opts.config.clone(), ui);

        window::register_classes()?;
        let hwnd = window::create_palette_window()?;
        shared.set_hwnd(hwnd);
        let fx = match gfx::Factories::new() {
            Ok(fx) => fx,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let app = app::App::new(
            shared.clone(),
            rx,
            ctx.clone(),
            opts.config.clone(),
            hwnd,
            opts.providers,
            opts.panels,
            fx,
        );
        window::APP.with(|cell| *cell.borrow_mut() = Some(app));

        let watch = shared.clone();
        opts.config.subscribe(move |old, new| {
            if old.theme != new.theme || old.transparency != new.transparency || old.palette_scale != new.palette_scale
            {
                watch.post(Msg::ApplyAppearance);
            }
        });
        Ok(Palette { ctx, shared })
    }

    /// Context for callbacks outside the palette (hotkeys, deep links, tray).
    pub fn ctx(&self) -> Ctx {
        self.ctx.clone()
    }

    pub fn handle(&self) -> Arc<dyn UiHandle> {
        self.ctx.ui.clone()
    }

    /// Show / hide / toggle from any thread (non-blocking).
    pub fn show(&self) {
        self.shared.post(Msg::Show);
    }
    pub fn hide(&self) {
        self.shared.post(Msg::Hide);
    }
    pub fn toggle(&self) {
        self.shared.post(Msg::Toggle);
    }

    /// Re-read the frecency file from disk (any thread, non-blocking) — used
    /// after the v1 import replaced it.
    pub fn reload_frecency(&self) {
        self.shared.post(Msg::ReloadFrecency);
    }

    /// Raw palette window handle (as `isize`), e.g. for posting test input.
    pub fn hwnd(&self) -> isize {
        self.shared.hwnd().0 as isize
    }

    // ── UI-thread-only helpers (demos, screenshot tooling) ─────────────────

    /// Keep the palette open when it loses focus. UI thread only.
    pub fn set_auto_hide(&self, auto_hide: bool) {
        window::with_app(|app| app.auto_hide = auto_hide);
    }

    /// Headless mode: `show` updates state and renders but never puts the
    /// window on screen or takes focus (screenshot tooling). UI thread only.
    pub fn set_headless(&self, headless: bool) {
        window::with_app(|app| app.headless = headless);
    }

    /// Whether the palette is currently shown. UI thread only.
    pub fn is_visible(&self) -> bool {
        window::with_app(|app| app.visible).unwrap_or(false)
    }

    /// True when no background work (loads, actions, icons) is outstanding.
    /// UI thread only.
    pub fn is_settled(&self) -> bool {
        window::with_app(|app| app.is_settled()).unwrap_or(true)
    }

    /// Render the palette's current state into a PNG with a margin filled
    /// with `backdrop` (transparent when `None`). UI thread only.
    pub fn render_png(&self, path: &std::path::Path, backdrop: Option<commandeer_core::Color>) -> Result<(), String> {
        window::with_app(|app| app.render_png(path, backdrop)).unwrap_or_else(|| Err("palette busy".into()))
    }

    /// Destroy the windows owned by this thread's palette. UI thread only.
    pub fn destroy(&self) {
        let app = window::APP.with(|cell| cell.borrow_mut().take());
        if let Some(mut app) = app {
            app.shutdown();
            unsafe {
                if let Some(h) = &app.hud {
                    let _ = DestroyWindow(h.hwnd);
                }
                let _ = DestroyWindow(app.hwnd);
            }
        }
        self.shared.set_hwnd(HWND::default());
    }
}

/// Pump messages for every window on this thread for `dur`. Returns false if
/// `WM_QUIT` was seen (it is re-posted). Demo / tooling helper.
pub fn pump_for(dur: Duration) -> bool {
    window::pump_for(dur)
}

/// Pump messages for every window on this thread until `WM_QUIT`; returns its exit code.
pub fn run_message_loop() -> i32 {
    window::message_loop()
}

#[cfg(test)]
mod tests {
    #[test]
    fn palette_is_clone_send_sync() {
        fn assert<T: Clone + Send + Sync + 'static>() {}
        assert::<super::Palette>();
    }
}
