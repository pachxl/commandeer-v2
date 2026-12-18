//! AI usage panels (Claude, Codex, Antigravity) and small tools (Notes, Time Zone Converter). OWNER: usage agent.

use std::sync::Arc;

use commandeer_core::{Panel, Provider};

/// Panels with ids from `commandeer_core::config::panel_ids` (CLAUDE, CODEX, ANTIGRAVITY).
pub fn panels() -> Vec<Arc<dyn Panel>> {
    Vec::new()
}

/// Root providers: Notes, Time Zone Converter.
pub fn providers() -> Vec<Arc<dyn Provider>> {
    Vec::new()
}
