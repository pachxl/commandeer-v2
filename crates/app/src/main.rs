//! Commandeer v2 — native Windows command palette.
//!
//! Startup: log + panic hook → single-instance check (a second launch forwards
//! its arguments and exits) → COM → config → providers/panels from every
//! crate + settings → palette → host window (tray, hotkeys, services, IPC) →
//! message loop. See `README.md` for the threading model.
#![windows_subsystem = "windows"]

mod deeplink;
mod host;
mod hotkey;
mod instance;
mod log;
mod registry;
mod settings;
mod tray;

use std::sync::Arc;

use commandeer_core::{ConfigStore, Panel, Provider};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

use crate::deeplink::Route;
use crate::log::log;

/// Every root provider, in root-list order.
pub fn providers() -> Vec<Arc<dyn Provider>> {
    let mut providers: Vec<Arc<dyn Provider>> = Vec::new();
    providers.extend(commandeer_system::providers());
    providers.push(commandeer_scripts::provider());
    providers.push(commandeer_screenshot::provider());
    providers.extend(commandeer_usage::providers());
    providers.push(settings::provider());
    providers
}

/// Every status panel.
pub fn panels() -> Vec<Arc<dyn Panel>> {
    let mut panels = commandeer_system::panels();
    panels.extend(commandeer_usage::panels());
    panels
}

fn main() {
    log::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let route = deeplink::parse_args(&args);

    let Some(_instance) = instance::acquire() else {
        // Another instance owns the palette: hand it our arguments and leave.
        if let Err(e) = instance::forward(&args) {
            log!("could not reach the running instance ({args:?}): {e}");
            std::process::exit(1);
        }
        return;
    };
    if route == Route::Quit {
        log!("--quit: no running instance");
        return;
    }
    log!(
        "Commandeer {} starting (pid {}, args {args:?})",
        settings::VERSION,
        std::process::id()
    );

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let config = ConfigStore::load();
    let palette = match commandeer_ui::Palette::create(commandeer_ui::PaletteOptions {
        config,
        providers: providers(),
        panels: panels(),
    }) {
        Ok(p) => p,
        Err(e) => {
            log!("could not create the palette: {e}");
            std::process::exit(1);
        }
    };
    let code = host::run(palette, route);
    log!("exited ({code})");
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use commandeer_core::{Config, Ctx, Icon, NullUi, ICON_NAMES};
    use std::collections::HashSet;

    /// Root ids are unique across crates and every named icon is a known one.
    /// (Notes and scripts are left out: they read/write the real data folders.)
    #[test]
    fn root_items_are_consistent_across_crates() {
        let ctx = Ctx::new(ConfigStore::in_memory(Config::default()), Arc::new(NullUi));
        let mut list: Vec<Arc<dyn Provider>> = commandeer_system::providers();
        list.push(commandeer_screenshot::provider());
        list.push(Arc::new(commandeer_usage::tools::ToolsProvider));
        list.push(settings::provider());
        let mut ids = HashSet::new();
        let mut provider_ids = HashSet::new();
        for p in &list {
            assert!(
                provider_ids.insert(p.id().to_string()),
                "duplicate provider id {}",
                p.id()
            );
            for item in p.commands(&ctx) {
                assert!(ids.insert(item.id.clone()), "duplicate root id {}", item.id);
                if let Icon::Named(n) = &item.icon {
                    assert!(ICON_NAMES.contains(&n.as_str()), "{} uses unknown icon {n}", item.id);
                }
            }
        }
        assert!(ids.contains(settings::SETTINGS_ID));
        assert!(ids.contains("screenshot:take"));
        // The full lists the app wires up.
        let all: Vec<String> = providers().iter().map(|p| p.id().to_string()).collect();
        assert_eq!(all.len(), all.iter().collect::<HashSet<_>>().len(), "{all:?}");
        let panel_ids: Vec<String> = panels().iter().map(|p| p.id().to_string()).collect();
        for id in [
            commandeer_core::config::panel_ids::SYSTEM_STATS,
            commandeer_core::config::panel_ids::CLAUDE,
            commandeer_core::config::panel_ids::CODEX,
            commandeer_core::config::panel_ids::ANTIGRAVITY,
        ] {
            assert!(panel_ids.iter().any(|p| p == id), "panel {id} missing");
        }
    }
}
