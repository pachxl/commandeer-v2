//! Antigravity quota usage via the Antigravity CLI (`agy usage --json`).
//! The CLI owns the Google sign-in and token refresh; Commandeer never touches
//! credentials. Port of v1 `commands/antigravity.rs` + `AntigravityUsage.tsx`.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use commandeer_core::config::panel_ids;
use commandeer_core::{Ctx, Icon, Panel, PanelData};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::poll::{assemble, FetchError, Policy, Poller, UsageRow};
use crate::time::{now_ms, parse_rfc3339_ms};

pub const AGY_NOT_FOUND: &str =
    "Antigravity CLI (agy) not found. Install it, sign in by running agy once, then reopen Commandeer.";
pub const AGY_SIGNED_OUT: &str =
    "Antigravity is signed out. Run agy in a terminal and sign in, then reopen Commandeer.";

/// `agy usage` boots the CLI's language server and makes two network calls;
/// it normally finishes in ~3 s. Anything past this is treated as a hang.
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Each run spawns the CLI (~3 s), so poll at most every 5 minutes. There is
/// no HTTP rate limit to adapt to, so the spacing is fixed.
const POLICY: Policy = Policy {
    base_ms: 5 * 60_000,
    max_ms: 5 * 60_000,
    jitter_ms: 15_000,
    setup_retry_ms: 2 * 60_000,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AntigravityLimit {
    pub id: String,
    /// `"5h"` or `"weekly"` as reported by the CLI.
    pub window: String,
    pub percent_used: f64,
    /// RFC 3339, or empty for an untouched bucket (the CLI reports 1970).
    pub resets_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AntigravityGroup {
    pub name: String,
    pub models: String,
    pub limits: Vec<AntigravityLimit>,
}

fn looks_signed_out(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not logged in") || lower.contains("sign in") || lower.contains("login")
}

fn models_list(description: &str) -> String {
    description
        .strip_prefix("Models within this group:")
        .unwrap_or(description)
        .trim()
        .to_string()
}

/// Normalise `agy usage --json` output. The CLI reports *remaining*
/// fractions; the panel shows percent *used* like the other panels.
pub fn parse_usage_output(stdout: &str) -> Result<Vec<AntigravityGroup>, FetchError> {
    let payload: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| FetchError::Transient(format!("parse agy usage output: {e}")))?;

    let status = payload.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "SUCCESS" {
        let response = payload.get("response").and_then(Value::as_str).unwrap_or("").trim();
        if looks_signed_out(response) {
            return Err(FetchError::Setup(AGY_SIGNED_OUT.into()));
        }
        return Err(FetchError::Transient(if response.is_empty() {
            format!("agy usage failed ({status})")
        } else {
            format!("agy usage failed: {response}")
        }));
    }

    let groups = payload
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .ok_or_else(|| FetchError::Transient("agy usage response did not include quota groups".into()))?;

    let groups: Vec<AntigravityGroup> = groups
        .iter()
        .filter_map(|group| {
            let name = group.get("name")?.as_str()?.to_string();
            let models = models_list(group.get("description").and_then(Value::as_str).unwrap_or(""));
            let mut limits: Vec<AntigravityLimit> = group
                .get("buckets")
                .and_then(Value::as_array)
                .map(|buckets| {
                    buckets
                        .iter()
                        .filter_map(|b| {
                            let remaining = b.get("remaining_fraction")?.as_f64()?;
                            let reset = b.get("reset_time").and_then(Value::as_str).unwrap_or("");
                            let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                            Some(AntigravityLimit {
                                id: s("id"),
                                window: s("window"),
                                percent_used: ((1.0 - remaining) * 100.0).clamp(0.0, 100.0),
                                resets_at: if reset.starts_with("1970-") {
                                    String::new()
                                } else {
                                    reset.into()
                                },
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            // Shortest window first, matching the session → week order elsewhere.
            limits.sort_by_key(|l| if l.window == "5h" { 0 } else { 1 });
            (!limits.is_empty()).then_some(AntigravityGroup { name, models, limits })
        })
        .collect();

    if groups.is_empty() {
        return Err(FetchError::Transient(
            "agy usage response did not include any quota buckets".into(),
        ));
    }
    Ok(groups)
}

/// "Gemini Models" → "Gemini", "Claude and GPT models" → "Claude & GPT".
pub fn group_label(name: &str) -> String {
    let mut s = name.trim().to_string();
    let lower = s.to_ascii_lowercase();
    for suffix in [" models", " model"] {
        if lower.ends_with(suffix) {
            s.truncate(s.len() - suffix.len());
            break;
        }
    }
    let lower = s.to_ascii_lowercase();
    if let Some(i) = lower.find(" and ") {
        s.replace_range(i..i + 5, " & ");
    }
    s.trim().to_string()
}

fn window_label(window: &str) -> String {
    match window {
        "5h" => "5-hour limit".into(),
        "weekly" => "Weekly limit".into(),
        w => format!("{w} limit"),
    }
}

/// One bar per group and window, labelled "Gemini · 5-hour limit".
pub fn rows(groups: &[AntigravityGroup]) -> Vec<UsageRow> {
    groups
        .iter()
        .flat_map(|g| {
            let group = group_label(&g.name);
            g.limits.iter().map(move |l| UsageRow {
                label: format!("{group} · {}", window_label(&l.window)),
                percent: l.percent_used,
                reset_ms: parse_rfc3339_ms(&l.resets_at),
            })
        })
        .collect()
}

/// Locate `agy.exe`: PATH first, then the installer default
/// (`%LOCALAPPDATA%\agy\bin\agy.exe`) and the other user-local locations v1 probed.
pub fn find_agy() -> Option<PathBuf> {
    const NAME: &str = "agy.exe";
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut candidates = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("agy").join("bin").join(NAME));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        candidates.push(home.join(".local").join("bin").join(NAME));
        candidates.push(home.join(".agy").join("bin").join(NAME));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn kill_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn run_agy_usage(agy: &Path, log_file: &Path) -> Result<String, FetchError> {
    let mut cmd = Command::new(agy);
    // Otherwise each run writes a fresh timestamped log into agy's own log
    // directory and polling piles them up. A fixed path is overwritten.
    cmd.arg("--log-file")
        .arg(log_file)
        .args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let child = cmd
        .spawn()
        .map_err(|e| FetchError::Transient(format!("run agy: {e}")))?;
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let output = match rx.recv_timeout(USAGE_TIMEOUT) {
        Ok(r) => r.map_err(|e| FetchError::Transient(format!("run agy: {e}")))?,
        Err(_) => {
            kill_tree(pid);
            return Err(FetchError::Transient("agy usage timed out".into()));
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if looks_signed_out(&stderr) {
            return Err(FetchError::Setup(AGY_SIGNED_OUT.into()));
        }
        let detail = stderr.trim().lines().last().unwrap_or("").to_string();
        return Err(FetchError::Transient(format!(
            "agy usage exited with {}: {detail}",
            output.status
        )));
    }
    Ok(stdout)
}

fn fetch() -> Result<Vec<AntigravityGroup>, FetchError> {
    let agy = find_agy().ok_or_else(|| FetchError::Setup(AGY_NOT_FOUND.into()))?;
    let log = commandeer_core::paths::cache_dir().join("agy-usage.log");
    parse_usage_output(&run_agy_usage(&agy, &log)?)
}

/// Cache file under `paths::cache_dir()`.
pub const CACHE_FILE: &str = "antigravity-usage.json";

pub struct AntigravityPanel {
    poller: Poller<Vec<AntigravityGroup>>,
}

impl Default for AntigravityPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl AntigravityPanel {
    pub fn new() -> Self {
        AntigravityPanel {
            poller: Poller::new(
                "antigravity-usage",
                CACHE_FILE,
                POLICY,
                |g: &Vec<AntigravityGroup>| !g.is_empty(),
                fetch,
            ),
        }
    }
}

impl Panel for AntigravityPanel {
    fn id(&self) -> &str {
        panel_ids::ANTIGRAVITY
    }
    fn interval(&self) -> Duration {
        crate::PANEL_INTERVAL
    }
    fn refresh(&self, _ctx: &Ctx) -> PanelData {
        let snap = self.poller.poll(self.interval());
        let now = now_ms();
        let rendered = snap
            .state
            .data
            .as_deref()
            .map(rows)
            .unwrap_or_default()
            .iter()
            .map(|r| r.render(now))
            .collect();
        assemble("Antigravity Usage".into(), Icon::named("bolt"), rendered, &snap, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"conversation_id":"","status":"SUCCESS","response":"...","command":{"name":"usage","data":{"description":"Within each group...","groups":[
        {"name":"Gemini Models","description":"Models within this group: Gemini 4 Neon, Gemini 4 Carbon","buckets":[
            {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.9273344874382019,"reset_time":"2026-12-15T15:49:26Z"},
            {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.96,"reset_time":"2026-12-09T12:41:58Z"}]},
        {"name":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5","buckets":[
            {"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},
            {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#;

    #[test]
    fn parses_groups_and_converts_remaining_to_used() {
        let groups = parse_usage_output(SAMPLE).unwrap();
        assert_eq!(groups.len(), 2);
        let gemini = &groups[0];
        assert_eq!(gemini.name, "Gemini Models");
        assert_eq!(gemini.models, "Gemini 4 Neon, Gemini 4 Carbon");
        assert_eq!(gemini.limits[0].window, "5h");
        assert!((gemini.limits[0].percent_used - 4.0).abs() < 1e-9);
        assert_eq!(gemini.limits[0].resets_at, "2026-12-09T12:41:58Z");
        assert_eq!(gemini.limits[1].window, "weekly");
        assert!((gemini.limits[1].percent_used - 7.27).abs() < 0.01);
    }

    #[test]
    fn untouched_bucket_has_no_reset_time() {
        let groups = parse_usage_output(SAMPLE).unwrap();
        assert_eq!(groups[1].limits[0].percent_used, 0.0);
        assert_eq!(groups[1].limits[0].resets_at, "");
    }

    #[test]
    fn signed_out_status_maps_to_guidance() {
        let err = parse_usage_output(
            r#"{"status":"ERROR","response":"error getting token source: You are not logged into Antigravity."}"#,
        )
        .unwrap_err();
        assert_eq!(err, FetchError::Setup(AGY_SIGNED_OUT.into()));
    }

    #[test]
    fn other_failures_surface_the_response() {
        let err = parse_usage_output(r#"{"status":"ERROR","response":"backend unavailable"}"#).unwrap_err();
        assert_eq!(
            err,
            FetchError::Transient("agy usage failed: backend unavailable".into())
        );
    }

    #[test]
    fn renders_one_row_per_group_and_window_with_short_labels() {
        let groups = parse_usage_output(SAMPLE).unwrap();
        let now = parse_rfc3339_ms("2026-12-09T10:27:58Z").unwrap();
        let r: Vec<_> = rows(&groups).iter().map(|r| r.render(now)).collect();
        let labels: Vec<_> = r.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Gemini · 5-hour limit",
                "Gemini · Weekly limit",
                "Claude & GPT · 5-hour limit",
                "Claude & GPT · Weekly limit"
            ]
        );
        assert_eq!(r[0].value, "4% used");
        assert_eq!(r[0].hint.as_deref(), Some("resets in 2h 14m"));
        assert_eq!(r[1].hint.as_deref(), Some("resets in 6d 5h"));
        assert_eq!(r[2].value, "0% used");
        assert_eq!(r[2].hint, None, "1970 placeholder shows no countdown");
    }

    #[test]
    fn group_labels() {
        assert_eq!(group_label("Gemini Models"), "Gemini");
        assert_eq!(group_label("Claude and GPT models"), "Claude & GPT");
        assert_eq!(group_label("Other"), "Other");
    }
}
