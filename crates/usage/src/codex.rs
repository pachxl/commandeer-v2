//! Codex plan usage from the Codex CLI/Desktop OAuth login.
//! Port of v1 `commands/codex.rs` + `CodexUsage.tsx` (Windows paths only).

use std::path::PathBuf;
use std::time::Duration;

use commandeer_core::config::panel_ids;
use commandeer_core::{Ctx, Icon, Panel, PanelData, PanelRow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claude::{agent, retry_after};
use crate::poll::{assemble, FetchError, Policy, Poller, UsageRow};
use crate::time::now_ms;

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const NOT_FOUND: &str = "Codex credentials not found. Run codex login, then reopen Commandeer.";
const LOGIN_EXPIRED: &str = "Codex login expired — run `codex login` and try again";

const POLICY: Policy = Policy {
    base_ms: 5 * 60_000,
    max_ms: 30 * 60_000,
    jitter_ms: 15_000,
    setup_retry_ms: 60_000,
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CodexRateLimitWindow {
    pub used_percent: f64,
    pub limit_window_seconds: Option<u64>,
    /// Unix seconds.
    pub reset_at: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CodexRateLimit {
    #[serde(default = "yes")]
    pub allowed: bool,
    #[serde(default)]
    pub limit_reached: bool,
    pub primary_window: Option<CodexRateLimitWindow>,
    pub secondary_window: Option<CodexRateLimitWindow>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CodexCredits {
    #[serde(default)]
    pub has_credits: bool,
    #[serde(default)]
    pub unlimited: bool,
    pub balance: Option<String>,
}

/// Deliberately only display-safe fields: the upstream response also carries
/// account identifiers and email, which serde drops so they are never cached.
/// (`additional_rate_limits` — the metered "spark" feature — is not shown in
/// v1 either, so it is not kept.)
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CodexUsage {
    pub plan_type: Option<String>,
    pub rate_limit: Option<CodexRateLimit>,
    #[serde(default)]
    pub credits: Option<CodexCredits>,
}

/// Look up a credential field in the current nested (`tokens.*`) or legacy top-level shape.
fn credential_field<'a>(credentials: &'a Value, name: &str) -> Option<&'a str> {
    credentials
        .get("tokens")
        .and_then(|t| t.get(name))
        .and_then(Value::as_str)
        .or_else(|| credentials.get(name).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

fn read_credentials() -> Result<Value, FetchError> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| FetchError::Setup("could not resolve home directory".into()))?;
    // `auth.json` is current; the credentials path is a fallback for older builds.
    let raw = [
        home.join(".codex").join("auth.json"),
        home.join(".Codex").join(".credentials.json"),
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(p).ok())
    .ok_or_else(|| FetchError::Setup(NOT_FOUND.into()))?;
    serde_json::from_str(&raw).map_err(|_| FetchError::Setup("Codex credentials file is not valid JSON.".into()))
}

fn fetch() -> Result<CodexUsage, FetchError> {
    let creds = read_credentials()?;
    let token = credential_field(&creds, "access_token").ok_or_else(|| {
        FetchError::Setup("No Codex OAuth login found. Run codex login, then reopen Commandeer.".into())
    })?;
    let mut req = agent().get(USAGE_URL).set("Authorization", &format!("Bearer {token}"));
    if let Some(account) = credential_field(&creds, "account_id") {
        if !account.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(FetchError::Setup("invalid Codex account id".into()));
        }
        req = req.set("ChatGPT-Account-Id", account);
    }
    let result = req.call();
    drop(creds);
    let resp = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(401 | 403, _)) => return Err(FetchError::Setup(LOGIN_EXPIRED.into())),
        Err(ureq::Error::Status(429, r)) => {
            return Err(FetchError::RateLimited {
                retry_after_secs: retry_after(&r),
            })
        }
        Err(ureq::Error::Status(code, _)) => {
            return Err(FetchError::Transient(format!("Codex usage endpoint returned {code}")))
        }
        Err(ureq::Error::Transport(t)) => {
            return Err(FetchError::Transient(format!(
                "Codex usage request failed: {}",
                t.kind()
            )))
        }
    };
    let body = resp
        .into_string()
        .map_err(|e| FetchError::Transient(format!("read Codex usage response: {e}")))?;
    parse_usage(&body)
}

pub fn parse_usage(body: &str) -> Result<CodexUsage, FetchError> {
    serde_json::from_str(body).map_err(|e| FetchError::Transient(format!("parse Codex usage response: {e}")))
}

fn period_label(window: &CodexRateLimitWindow) -> String {
    let Some(s) = window.limit_window_seconds.filter(|s| *s > 0) else {
        return "usage".into();
    };
    const H: u64 = 3600;
    const D: u64 = 24 * H;
    if s <= 6 * H {
        "session".into()
    } else if (6 * D..=8 * D).contains(&s) {
        "week".into()
    } else if s % D == 0 {
        format!("{} days", s / D)
    } else if s % H == 0 {
        format!("{} hours", s / H)
    } else {
        "usage".into()
    }
}

/// Session + week windows of the primary rate limit.
pub fn rows(data: &CodexUsage) -> Vec<UsageRow> {
    let Some(rl) = &data.rate_limit else {
        return Vec::new();
    };
    [&rl.primary_window, &rl.secondary_window]
        .into_iter()
        .flatten()
        .map(|w| UsageRow {
            label: match period_label(w).as_str() {
                "session" => "Current session".into(),
                "week" => "Current week".into(),
                _ => "Current usage".into(),
            },
            percent: w.used_percent,
            reset_ms: w.reset_at.filter(|s| *s > 0).map(|s| s * 1000),
        })
        .collect()
}

pub fn credits_text(data: &CodexUsage) -> Option<String> {
    let c = data.credits.as_ref()?;
    if c.unlimited {
        Some("unlimited".into())
    } else if c.has_credits {
        c.balance.clone().filter(|b| !b.is_empty())
    } else {
        None
    }
}

/// "plus" → "Plus", "pro_lite" → "Pro Lite".
pub fn plan_label(plan: &str) -> String {
    plan.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Cache file under `paths::cache_dir()`.
pub const CACHE_FILE: &str = "codex-usage.json";

pub struct CodexPanel {
    poller: Poller<CodexUsage>,
}

impl Default for CodexPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexPanel {
    pub fn new() -> Self {
        CodexPanel {
            poller: Poller::new("codex-usage", CACHE_FILE, POLICY, |_| true, fetch),
        }
    }
}

impl Panel for CodexPanel {
    fn id(&self) -> &str {
        panel_ids::CODEX
    }
    fn interval(&self) -> Duration {
        crate::PANEL_INTERVAL
    }
    fn refresh(&self, _ctx: &Ctx) -> PanelData {
        let snap = self.poller.poll(self.interval());
        let now = now_ms();
        let mut title = "Codex Usage".to_string();
        let mut rendered: Vec<PanelRow> = Vec::new();
        if let Some(data) = &snap.state.data {
            if let Some(plan) = data.plan_type.as_deref().map(plan_label).filter(|p| !p.is_empty()) {
                title = format!("Codex Usage · {plan}");
            }
            rendered.extend(rows(data).iter().map(|r| r.render(now)));
            if let Some(credits) = credits_text(data).filter(|_| !rendered.is_empty()) {
                rendered.push(PanelRow {
                    label: "Credits".into(),
                    value: credits,
                    ..Default::default()
                });
            }
        }
        assemble(title, Icon::named("code"), rendered, &snap, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_nested_credentials() {
        let c: Value = serde_json::from_str(r#"{"tokens":{"access_token":"token","account_id":"account"}}"#).unwrap();
        assert_eq!(credential_field(&c, "access_token"), Some("token"));
        assert_eq!(credential_field(&c, "account_id"), Some("account"));
    }

    #[test]
    fn reads_legacy_top_level_credentials() {
        let c: Value = serde_json::from_str(r#"{"access_token":"token","account_id":"account"}"#).unwrap();
        assert_eq!(credential_field(&c, "access_token"), Some("token"));
        assert_eq!(credential_field(&c, "account_id"), Some("account"));
    }

    #[test]
    fn usage_response_drops_identity_fields() {
        let usage = parse_usage(
            r#"{"email":"private@example.com","user_id":"private-user","plan_type":"plus",
                "rate_limit":null,"additional_rate_limits":[],"credits":null}"#,
        )
        .unwrap();
        let serialized = serde_json::to_string(&usage).unwrap();
        assert!(!serialized.contains("private@example.com"));
        assert!(!serialized.contains("private-user"));
    }

    const LIVE_SHAPE: &str = r#"{
        "plan_type":"plus",
        "rate_limit":{
            "allowed":true,"limit_reached":false,
            "primary_window":{"used_percent":7,"limit_window_seconds":18000,"reset_after_seconds":900,"reset_at":1783944000},
            "secondary_window":{"used_percent":63.4,"limit_window_seconds":604800,"reset_at":1784300000}
        },
        "additional_rate_limits":null,
        "credits":{"has_credits":false,"unlimited":false,"overage_limit_reached":false,"balance":"0",
                   "approx_local_messages":[],"approx_cloud_messages":[]}
    }"#;

    #[test]
    fn usage_response_accepts_live_shape_and_null_extras() {
        let usage = parse_usage(LIVE_SHAPE).expect("live endpoint shape should decode");
        assert_eq!(
            usage
                .rate_limit
                .as_ref()
                .unwrap()
                .primary_window
                .as_ref()
                .unwrap()
                .used_percent,
            7.0
        );
        assert_eq!(credits_text(&usage), None);
    }

    #[test]
    fn renders_session_and_week_rows() {
        let usage = parse_usage(LIVE_SHAPE).unwrap();
        let now = (1_783_944_000 - 134 * 60) * 1000;
        let r: Vec<_> = rows(&usage).iter().map(|r| r.render(now)).collect();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].label, "Current session");
        assert_eq!(r[0].value, "7% used");
        assert_eq!(r[0].hint.as_deref(), Some("resets in 2h 14m"));
        assert_eq!(r[1].label, "Current week");
        assert_eq!(r[1].value, "63% used");
        assert_eq!(plan_label("pro_lite"), "Pro Lite");
    }

    #[test]
    fn period_labels() {
        let w = |s| CodexRateLimitWindow {
            used_percent: 0.0,
            limit_window_seconds: Some(s),
            reset_at: None,
        };
        assert_eq!(period_label(&w(18_000)), "session");
        assert_eq!(period_label(&w(604_800)), "week");
        assert_eq!(period_label(&w(3 * 86_400)), "3 days");
        assert_eq!(period_label(&w(12 * 3600)), "12 hours");
    }
}
