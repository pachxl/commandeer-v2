//! Volume Mixer step: one slider row per application audio session.

use std::sync::Arc;
use std::time::Duration;

use commandeer_core::{Icon, SliderRow, Step, StepKind};

use crate::audio::{self, AudioSession};

pub const STEP_ID: &str = "volume:mixer";
/// Sessions come and go; v1 refreshed every 2 s.
pub const REFRESH: Duration = Duration::from_secs(2);

/// Row for one session: app icon from its executable, "Playing"/"Ready" like v1.
pub fn session_row(s: &AudioSession) -> SliderRow {
    let icon = match (&s.exe_path, s.system_sounds) {
        (_, true) => Icon::named("speaker"),
        (Some(p), false) => Icon::File(p.into()),
        (None, false) => Icon::named("volume"),
    };
    SliderRow {
        id: s.id.clone(),
        label: s.name.clone(),
        sublabel: Some(if s.active { "Playing" } else { "Ready" }.to_string()),
        icon,
        value: s.volume.clamp(0.0, 1.0) as f64,
        muted: s.muted,
    }
}

/// The Volume Mixer step (`StepKind::SliderList`).
pub fn step() -> Step {
    Step::new(
        STEP_ID,
        "Volume Mixer",
        StepKind::SliderList {
            load: Arc::new(|_ctx| audio::list_sessions().map(|v| v.iter().map(session_row).collect())),
            refresh: Some(REFRESH),
            on_value: Arc::new(|ctx, id, value| {
                if let Err(e) = audio::set_session_volume(id, value as f32) {
                    ctx.error(e);
                    ctx.ui.reload();
                }
            }),
            on_toggle_mute: Arc::new(|ctx, id| {
                if let Err(e) = audio::toggle_session_mute(id) {
                    ctx.error(e);
                }
                ctx.ui.reload();
            }),
        },
    )
    .placeholder("Volume Mixer")
    .icon(Icon::named("volume"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_mapping() {
        let mut s = AudioSession {
            id: "{x}|y".into(),
            name: "Spotify".into(),
            volume: 0.42,
            muted: true,
            active: true,
            system_sounds: false,
            pid: 10,
            exe_path: Some("C:\\Spotify.exe".into()),
        };
        let r = session_row(&s);
        assert_eq!(r.id, "{x}|y");
        assert_eq!(r.sublabel.as_deref(), Some("Playing"));
        assert!(r.muted);
        assert!((r.value - 0.42).abs() < 1e-6);
        assert_eq!(r.icon, Icon::File("C:\\Spotify.exe".into()));

        s.active = false;
        s.system_sounds = true;
        let r = session_row(&s);
        assert_eq!(r.sublabel.as_deref(), Some("Ready"));
        assert_eq!(r.icon, Icon::named("speaker"));
    }
}
