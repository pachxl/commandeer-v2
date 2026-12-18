//! Calls each usage panel's `refresh` and prints the rendered rows/errors.
//! Prints only what the panel would display (never credentials).
//!
//! Note: a successful fetch is cached under `%LOCALAPPDATA%\CommandeerCache` and
//! starts the normal 5-minute cooldown, so re-running soon shows cached data.

use std::sync::Arc;
use std::time::Duration;

use commandeer_core::{Config, ConfigStore, Ctx, NullUi, PanelData};

fn print(data: &PanelData) {
    println!("== {} ==", data.title);
    for row in &data.rows {
        let bar = row
            .fraction
            .map(|f| format!(" [{:<20}]", "#".repeat((f * 20.0).round() as usize)))
            .unwrap_or_default();
        let hint = row.hint.as_deref().map(|h| format!("  ({h})")).unwrap_or_default();
        println!("  {:<34} {:>9}{bar}{hint}", row.label, row.value);
    }
    if let Some(err) = &data.error {
        println!("  error: {err}");
    }
}

fn main() {
    let ctx = Ctx::new(ConfigStore::in_memory(Config::default()), Arc::new(NullUi));
    for panel in commandeer_usage::panels() {
        let mut data = panel.refresh(&ctx);
        // A fetch may still be running in the background (cached data was
        // returned instantly); give it a moment and render once more.
        for _ in 0..40 {
            if !data.rows.iter().any(|r| r.label.starts_with("Loading")) {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
            data = panel.refresh(&ctx);
        }
        print(&data);
    }
}
