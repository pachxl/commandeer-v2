//! Commandeer v2 — native Windows command palette.
//!
//! Startup: log + panic hook → `--import-v1 --dry-run` (prints and exits) →
//! single-instance check (a second launch forwards its arguments and exits) →
//! v1 → v2 migration (first launch / `--import-v1`, see `migrate`) → COM → config → providers/panels from every
//! crate + settings → palette → host window (tray, hotkeys, services, IPC) →
//! message loop. See `README.md` for the threading model.
#![windows_subsystem = "windows"]

mod deeplink;
mod host;
mod hotkey;
mod instance;
mod log;
mod migrate;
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

/// `--import-v1 --dry-run [file]`: print the migration plan (JSON) to `file`
/// or stdout and exit without changing anything. `None` if not requested.
fn dry_run(args: &[String]) -> Option<i32> {
    let has = |flag: &str| args.iter().any(|a| a.eq_ignore_ascii_case(flag));
    if !has("--import-v1") || !has("--dry-run") {
        return None;
    }
    let pos = args.iter().position(|a| a.eq_ignore_ascii_case("--dry-run"))?;
    let out = args.get(pos + 1).filter(|a| !a.starts_with("--"));
    let json = migrate::dry_run_json(&migrate::MigrationEnv::real());
    match out {
        Some(path) => match std::fs::write(path, json.as_bytes()) {
            Ok(()) => {
                log!("--import-v1 --dry-run: plan written to {path}");
                Some(0)
            }
            Err(e) => {
                log!("--import-v1 --dry-run: could not write {path}: {e}");
                Some(1)
            }
        },
        None => {
            use std::io::Write;
            // A GUI-subsystem exe has no console: borrow the parent's, unless
            // stdout was redirected (then the handle is already valid).
            unsafe {
                use windows::Win32::System::Console::{
                    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
                };
                if GetStdHandle(STD_OUTPUT_HANDLE).map_or(true, |h| h.is_invalid() || h.0.is_null()) {
                    let _ = AttachConsole(ATTACH_PARENT_PROCESS);
                }
            }
            let mut stdout = std::io::stdout();
            let ok = stdout
                .write_all(json.as_bytes())
                .and_then(|_| stdout.write_all(b"\n"))
                .and_then(|_| stdout.flush());
            Some(if ok.is_ok() { 0 } else { 1 })
        }
    }
}

/// The v1 → v2 migration, before the config is loaded and anything is
/// registered: `--import-v1` re-imports (no takeover); otherwise the
/// automatic first-run migration if it hasn't happened yet. Returns the toast.
fn migrate_v1(route: &Route) -> Option<(String, bool)> {
    let env = migrate::MigrationEnv::real();
    let manual = *route == Route::ImportV1;
    if !manual && !migrate::needs_automatic(&env) {
        return None;
    }
    // Never let the migration keep Commandeer from starting.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if manual {
            migrate::run_manual_offline(&env)
        } else {
            migrate::run_automatic(&env)
        }
    }));
    match result {
        Ok(outcome) => match outcome.toast() {
            None if manual => Some(("No Commandeer v1 data found to import".into(), true)),
            toast => toast,
        },
        Err(_) => {
            log!("migration: panicked; continuing without it");
            Some((
                "Importing your Commandeer v1 settings failed \u{2014} see the log".into(),
                true,
            ))
        }
    }
}

fn main() {
    log::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = dry_run(&args) {
        std::process::exit(code);
    }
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

    let notice = migrate_v1(&route);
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
    let code = host::run(palette, route, notice);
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
