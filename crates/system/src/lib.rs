//! Volume, volume mixer, processes, dark/light mode, system stats. OWNER: system agent.

use std::sync::Arc;

use commandeer_core::{Panel, Provider};

/// Root providers: volume (Set Volume, Toggle Mute, Volume Mixer), processes (Kill Process + `kill <name>`), appearance (dark/light mode).
pub fn providers() -> Vec<Arc<dyn Provider>> {
    Vec::new()
}

/// Panels: system stats (id `commandeer_core::config::panel_ids::SYSTEM_STATS`).
pub fn panels() -> Vec<Arc<dyn Panel>> {
    Vec::new()
}
