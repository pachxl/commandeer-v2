//! Volume, volume mixer, processes, dark/light mode, system stats. OWNER: system agent.
//!
//! Windows-only. Every callback handed to the UI may block (COM, process
//! enumeration, `nvidia-smi`) and runs on a worker thread.

use std::sync::Arc;

use commandeer_core::{Panel, Provider};

pub mod appearance;
pub mod audio;
pub mod mixer;
pub mod process;
pub mod providers;
pub mod stats;

pub use appearance::{is_dark_mode, set_dark_mode};

/// Root providers: volume (Set Volume, Toggle Mute, Volume Mixer), processes (Kill Process + `kill <name>`), appearance (dark/light mode).
pub fn providers() -> Vec<Arc<dyn Provider>> {
    vec![
        Arc::new(providers::VolumeProvider),
        Arc::new(providers::ProcessesProvider::new()),
        Arc::new(providers::AppearanceProvider),
    ]
}

/// Panels: system stats (id `commandeer_core::config::panel_ids::SYSTEM_STATS`).
pub fn panels() -> Vec<Arc<dyn Panel>> {
    vec![Arc::new(stats::SystemStatsPanel::new())]
}
