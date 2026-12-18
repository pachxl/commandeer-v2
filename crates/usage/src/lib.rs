//! AI usage panels (Claude, Codex, Antigravity) and small tools (Notes, Time Zone Converter). OWNER: usage agent.

use std::sync::Arc;
use std::time::Duration;

use commandeer_core::{Panel, Provider};

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod notes;
mod poll;

pub use poll::seed_cache;
mod time;
pub mod timezones;
pub mod tools;

/// How often the UI re-renders the usage panels. Rendering is local (cached
/// data + countdowns); network/CLI cadence is governed by each panel's
/// backoff policy, not by this interval.
pub(crate) const PANEL_INTERVAL: Duration = Duration::from_secs(15);

/// Panels with ids from `commandeer_core::config::panel_ids` (CLAUDE, CODEX, ANTIGRAVITY).
pub fn panels() -> Vec<Arc<dyn Panel>> {
    vec![
        Arc::new(claude::ClaudePanel::new()),
        Arc::new(codex::CodexPanel::new()),
        Arc::new(antigravity::AntigravityPanel::new()),
    ]
}

/// Root providers: Notes, Time Zone Converter.
pub fn providers() -> Vec<Arc<dyn Provider>> {
    vec![Arc::new(notes::NotesProvider::new()), Arc::new(tools::ToolsProvider)]
}
