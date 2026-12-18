//! Claude plan usage (5-hour session + weekly) from Claude Code's OAuth login.
//! Port of v1 `commands/claude.rs` + `ClaudeUsage.tsx` (Windows paths only).

use std::path::PathBuf;
use std::time::Duration;

use commandeer_core::config::panel_ids;
use commandeer_core::{Ctx, Icon, Panel, PanelData};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::poll::{assemble, FetchError, Policy, Poller, UsageRow};
use crate::time::{now_ms, parse_rfc3339_ms};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const SIGNED_OUT: &str = "Claude Code is signed out. Run claude in a terminal and sign in, then reopen Commandeer.";
const LOGIN_EXPIRED: &str = "Claude Code login expired. Run claude in a terminal to sign in again.";

/// The usage numbers move on the scale of hours; only the countdown is
/// time-sensitive and it is computed locally. A multi-minute network floor
/// keeps us under the shared, undocumented per-token rate limit.
const POLICY: Policy = Policy {
    base_ms: 5 * 60_000,
    max_ms: 30 * 60_000,
    jitter_ms: 15_000,
    setup_retry_ms: 60_000,
};

/// Only the overall session + weekly limits are shown (per-model
/// `weekly_scoped` limits are intentionally omitted, as in v1).
const KIND_ORDER: [&str; 2] = ["session", "weekly_all"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ClaudeLimit {
    pub kind: String,
    pub percent: f64,
    pub severity: String,
    /// RFC 3339, or empty when unknown.
    pub resets_at: String,
}

fn severity(percent: f64) -> &'static str {
    if percent >= 90.0 {
        "error"
    } else if percent >= 75.0 {
        "warning"
    } else {
        "normal"
    }
}

fn normalized_window(payload: &Value, key: &str, kind: &str) -> Option<ClaudeLimit> {
    let window = payload.get(key)?.as_object()?;
    let percent = window.get("utilization")?.as_f64()?;
    Some(ClaudeLimit {
        kind: kind.into(),
        percent,
        severity: severity(percent).into(),
        resets_at: window
            .get("resets_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
    })
}

fn legacy_limit(v: &Value) -> Option<ClaudeLimit> {
    let percent = v.get("percent")?.as_f64()?;
    Some(ClaudeLimit {
        kind: v.get("kind")?.as_str()?.into(),
        percent,
        severity: v
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or(severity(percent))
            .into(),
        resets_at: v.get("resets_at").and_then(Value::as_str).unwrap_or_default().into(),
    })
}

/// The endpoint historically returned a `limits` array but now exposes the
/// same counters as top-level `five_hour` / `seven_day` windows. Accept both.
pub fn normalize_usage_payload(payload: &Value) -> Vec<ClaudeLimit> {
    if let Some(limits) = payload.get("limits").and_then(Value::as_array) {
        return limits.iter().filter_map(legacy_limit).collect();
    }
    [
        normalized_window(payload, "five_hour", "session"),
        normalized_window(payload, "seven_day", "weekly_all"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Keep session + weekly (all models), in that order.
pub fn display_limits(mut limits: Vec<ClaudeLimit>) -> Vec<ClaudeLimit> {
    limits.retain(|l| KIND_ORDER.contains(&l.kind.as_str()));
    limits.sort_by_key(|l| KIND_ORDER.iter().position(|k| *k == l.kind));
    limits
}

fn limit_label(kind: &str) -> &'static str {
    match kind {
        "session" => "Current session",
        "weekly_all" => "Current week (all models)",
        _ => "Current week",
    }
}

pub fn rows(limits: &[ClaudeLimit]) -> Vec<UsageRow> {
    limits
        .iter()
        .map(|l| UsageRow {
            label: limit_label(&l.kind).into(),
            percent: l.percent,
            reset_ms: parse_rfc3339_ms(&l.resets_at),
        })
        .collect()
}

fn credentials_path() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".claude").join(".credentials.json"))
}

/// Extract the OAuth access token from `~/.claude/.credentials.json`
/// (`{"claudeAiOauth":{"accessToken":...}}`). Error messages never include
/// file contents.
fn access_token_from(raw: &str) -> Result<String, FetchError> {
    let creds: Value = serde_json::from_str(raw)
        .map_err(|_| FetchError::Setup("Claude Code credentials file is not valid JSON.".into()))?;
    creds
        .pointer("/claudeAiOauth/accessToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| FetchError::Setup(SIGNED_OUT.into()))
}

fn read_token() -> Result<String, FetchError> {
    let path = credentials_path().ok_or_else(|| FetchError::Setup("could not resolve home directory".into()))?;
    let raw = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FetchError::Setup(SIGNED_OUT.into()),
        _ => FetchError::Setup(format!("Claude Code credentials could not be read: {e}")),
    })?;
    access_token_from(&raw)
}

pub(crate) fn retry_after(resp: &ureq::Response) -> u64 {
    resp.header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(300)
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
}

fn fetch() -> Result<Vec<ClaudeLimit>, FetchError> {
    let token = read_token()?;
    let result = agent()
        .get(USAGE_URL)
        .set("Authorization", &format!("Bearer {token}"))
        .set("anthropic-beta", "oauth-2025-04-20")
        .set("Content-Type", "application/json")
        .call();
    drop(token);
    let resp = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(429, r)) => {
            return Err(FetchError::RateLimited {
                retry_after_secs: retry_after(&r),
            })
        }
        Err(ureq::Error::Status(401 | 403, _)) => return Err(FetchError::Setup(LOGIN_EXPIRED.into())),
        Err(ureq::Error::Status(code, _)) => {
            return Err(FetchError::Transient(format!("usage endpoint returned {code}")))
        }
        Err(ureq::Error::Transport(t)) => {
            return Err(FetchError::Transient(format!("usage request failed: {}", t.kind())))
        }
    };
    let payload: Value = resp
        .into_json()
        .map_err(|e| FetchError::Transient(format!("parse usage response: {e}")))?;
    let limits = display_limits(normalize_usage_payload(&payload));
    if limits.is_empty() {
        return Err(FetchError::Transient(
            "Claude usage response did not include session or weekly limits".into(),
        ));
    }
    Ok(limits)
}

/// Cache file under `paths::cache_dir()`.
pub const CACHE_FILE: &str = "claude-usage.json";

pub struct ClaudePanel {
    poller: Poller<Vec<ClaudeLimit>>,
}

impl Default for ClaudePanel {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudePanel {
    pub fn new() -> Self {
        ClaudePanel {
            poller: Poller::new(
                "claude-usage",
                CACHE_FILE,
                POLICY,
                |l: &Vec<ClaudeLimit>| !l.is_empty(),
                fetch,
            ),
        }
    }
}

impl Panel for ClaudePanel {
    fn id(&self) -> &str {
        panel_ids::CLAUDE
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
        assemble("Claude Usage".into(), Icon::named("sparkle"), rendered, &snap, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_current_usage_windows() {
        let limits = normalize_usage_payload(&json!({
            "five_hour": { "utilization": 24.5, "resets_at": "2026-08-08T17:00:00Z" },
            "seven_day": { "utilization": 81.0, "resets_at": "2026-08-12T09:00:00Z" },
            "seven_day_sonnet": null,
            "extra_usage": { "is_enabled": false }
        }));
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].kind, "session");
        assert_eq!(limits[0].percent, 24.5);
        assert_eq!(limits[0].severity, "normal");
        assert_eq!(limits[1].kind, "weekly_all");
        assert_eq!(limits[1].percent, 81.0);
        assert_eq!(limits[1].severity, "warning");
    }

    #[test]
    fn preserves_legacy_limits_payload() {
        let limits = normalize_usage_payload(&json!({
            "limits": [
                { "kind": "weekly_scoped", "percent": 10, "severity": "normal", "resets_at": "2026-08-12T09:00:00Z",
                  "scope": { "model": { "display_name": "Fable" } } },
                { "kind": "weekly_all", "percent": 95, "severity": "error", "resets_at": null, "scope": null },
                { "kind": "session", "percent": 42, "severity": "normal", "resets_at": "2026-08-08T17:00:00Z", "scope": null }
            ]
        }));
        assert_eq!(limits.len(), 3);
        let shown = display_limits(limits);
        assert_eq!(shown.len(), 2, "per-model limit omitted");
        assert_eq!(shown[0].kind, "session");
        assert_eq!(shown[0].percent, 42.0);
        assert_eq!(shown[1].kind, "weekly_all");
        assert_eq!(shown[1].resets_at, "");
    }

    #[test]
    fn skips_absent_or_null_windows() {
        let limits = normalize_usage_payload(&json!({
            "five_hour": null,
            "seven_day": { "utilization": 12.0, "resets_at": null }
        }));
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].kind, "weekly_all");
        assert_eq!(limits[0].resets_at, "");
    }

    #[test]
    fn renders_rows_with_countdown() {
        let now = parse_rfc3339_ms("2026-08-08T14:46:00Z").unwrap();
        let limits = display_limits(normalize_usage_payload(&json!({
            "five_hour": { "utilization": 24.5, "resets_at": "2026-08-08T17:00:00.000000+00:00" },
            "seven_day": { "utilization": 81.0, "resets_at": null }
        })));
        let r: Vec<_> = rows(&limits).iter().map(|r| r.render(now)).collect();
        assert_eq!(r[0].label, "Current session");
        assert_eq!(r[0].value, "25% used");
        assert_eq!(r[0].hint.as_deref(), Some("resets in 2h 14m"));
        assert_eq!(r[1].label, "Current week (all models)");
        assert_eq!(r[1].hint, None);
    }

    #[test]
    fn credential_parsing_never_leaks_contents() {
        let err = access_token_from("{not json SECRET").unwrap_err();
        assert!(!format!("{err:?}").contains("SECRET"));
        assert_eq!(
            access_token_from(r#"{"claudeAiOauth":{}}"#).unwrap_err(),
            FetchError::Setup(SIGNED_OUT.into())
        );
        assert_eq!(
            access_token_from(r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap(),
            "t"
        );
    }
}
