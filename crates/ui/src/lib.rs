//! Native palette window (Win32 + Direct2D/DirectWrite). OWNER: ui agent.
//!
//! Public API (the `app` crate depends on exactly this — keep it stable):

use std::sync::Arc;

use commandeer_core::{ConfigStore, Ctx, Panel, Provider, UiHandle};

pub struct PaletteOptions {
    pub config: ConfigStore,
    pub providers: Vec<Arc<dyn Provider>>,
    pub panels: Vec<Arc<dyn Panel>>,
}

/// Handle to the palette. Cheap to clone, `Send + Sync`.
#[derive(Clone)]
pub struct Palette {
    ctx: Ctx,
}

impl Palette {
    /// Create the (hidden) palette window. Must be called on the thread that
    /// later calls [`run_message_loop`] (the main thread).
    pub fn create(opts: PaletteOptions) -> windows::core::Result<Palette> {
        let _ = (opts.providers, opts.panels);
        Ok(Palette { ctx: Ctx::new(opts.config, Arc::new(commandeer_core::NullUi)) })
    }
    /// Context for callbacks outside the palette (hotkeys, deep links, tray).
    pub fn ctx(&self) -> Ctx {
        self.ctx.clone()
    }
    pub fn handle(&self) -> Arc<dyn UiHandle> {
        self.ctx.ui.clone()
    }
}

/// Pump messages for every window on this thread until `WM_QUIT`; returns its exit code.
pub fn run_message_loop() -> i32 {
    0
}
