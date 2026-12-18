//! Shared polling engine for the usage panels.
//!
//! The UI calls `Panel::refresh` every `interval()` while the palette is
//! visible; the network/CLI cadence is decided here instead. Ported from the
//! v1 React panels:
//!
//! * success: the spacing halves back toward the base interval, next fetch
//!   after `interval + jitter` (jitter avoids phase-locking with the CLI's own
//!   polling on the same token);
//! * rate limit (HTTP 429): spacing = max(retry-after, 2 × spacing), clamped;
//! * setup errors (credentials, sign-in, CLI missing): always visible, retried
//!   soon, and immediately after the palette is reopened;
//! * transient errors: retry after the base interval.
//!
//! The last successful result, the poll state and the last error are persisted
//! under `paths::cache_dir()` so a new process shows data instantly.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commandeer_core::{Icon, PanelData, PanelRow, Tone};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::time::{format_duration, now_ms};

/// Why a fetch failed. Messages must never contain credentials.
#[derive(Clone, Debug, PartialEq)]
pub enum FetchError {
    /// HTTP 429. `retry_after_secs` from the `Retry-After` header (default 300).
    RateLimited { retry_after_secs: u64 },
    /// Fixable outside Commandeer (sign in, install the CLI). Stays visible.
    Setup(String),
    /// Network / server hiccup. Hidden while cached data exists.
    Transient(String),
}

#[derive(Clone, Copy, Debug)]
pub struct Policy {
    pub base_ms: i64,
    pub max_ms: i64,
    pub jitter_ms: i64,
    /// Retry spacing after a setup error while the palette stays open.
    pub setup_retry_ms: i64,
}

impl Policy {
    fn clamp(&self, ms: i64) -> i64 {
        ms.clamp(self.base_ms, self.max_ms)
    }
}

/// What is persisted per panel (display-safe data only, never tokens).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PollState<T> {
    pub data: Option<T>,
    pub fetched_at: i64,
    pub interval_ms: i64,
    pub next_allowed_at: i64,
    pub rate_limited_until: i64,
    pub error: Option<String>,
    pub setup_error: bool,
}

impl<T> Default for PollState<T> {
    fn default() -> Self {
        PollState {
            data: None,
            fetched_at: 0,
            interval_ms: 0,
            next_allowed_at: 0,
            rate_limited_until: 0,
            error: None,
            setup_error: false,
        }
    }
}

impl<T> PollState<T> {
    pub fn due(&self, now: i64) -> bool {
        now >= self.next_allowed_at
    }

    pub fn on_success(&mut self, data: T, now: i64, policy: &Policy, jitter: i64) {
        let interval = policy.clamp(self.interval_ms / 2);
        self.data = Some(data);
        self.fetched_at = now;
        self.interval_ms = interval;
        self.next_allowed_at = now + interval + jitter;
        self.rate_limited_until = 0;
        self.error = None;
        self.setup_error = false;
    }

    pub fn on_error(&mut self, err: FetchError, now: i64, policy: &Policy) {
        let current = policy.clamp(self.interval_ms);
        match err {
            FetchError::RateLimited { retry_after_secs } => {
                // Escalate hard: at least the server's retry-after and at least
                // double the current spacing, so repeated 429s ramp up.
                let interval = policy.clamp((retry_after_secs as i64 * 1000).max(current * 2));
                self.interval_ms = interval;
                self.next_allowed_at = now + interval;
                self.rate_limited_until = now + interval;
                self.error = Some("rate limited".into());
                self.setup_error = false;
            }
            FetchError::Setup(msg) => {
                self.interval_ms = current;
                self.next_allowed_at = now + policy.setup_retry_ms;
                self.rate_limited_until = 0;
                self.error = Some(msg);
                self.setup_error = true;
            }
            FetchError::Transient(msg) => {
                self.interval_ms = current;
                self.next_allowed_at = now + policy.base_ms;
                self.rate_limited_until = 0;
                self.error = Some(msg);
                self.setup_error = false;
            }
        }
    }

    /// The palette was (re)opened: setup problems may have been fixed outside
    /// Commandeer, so never let a cooldown delay the retry.
    pub fn on_reopen(&mut self) {
        if self.setup_error {
            self.next_allowed_at = 0;
        }
    }
}

/// Seed a panel's cache file with data fetched elsewhere (the v1 → v2
/// migration): shown instantly on the next start, refetched on first poll.
pub fn seed_cache<T: Serialize>(path: &Path, data: &T, fetched_at_ms: i64) -> std::io::Result<()> {
    let state = PollState {
        data: Some(data),
        fetched_at: fetched_at_ms,
        ..Default::default()
    };
    write_atomic(path, &state)
}

/// Result of one `Poller::poll` call.
pub struct Snapshot<T> {
    pub state: PollState<T>,
    pub loading: bool,
}

type FetchFn<T> = Arc<dyn Fn() -> Result<T, FetchError> + Send + Sync>;

struct Inner<T> {
    state: PollState<T>,
    loaded: bool,
    inflight: Option<Receiver<Result<T, FetchError>>>,
    last_poll: i64,
}

pub struct Poller<T> {
    name: &'static str,
    cache_file: &'static str,
    cache_dir: Option<PathBuf>,
    policy: Policy,
    fetch: FetchFn<T>,
    /// Discard cached data that fails this check (e.g. empty legacy entries).
    valid: fn(&T) -> bool,
    inner: Mutex<Inner<T>>,
}

/// How long `poll` waits for a fetch when it has something cached to show
/// instead, and when it has nothing at all.
const WAIT_WITH_CACHE: Duration = Duration::from_millis(1500);
const WAIT_WITHOUT_CACHE: Duration = Duration::from_secs(40);

impl<T> Poller<T>
where
    T: Clone + Serialize + DeserializeOwned + Send + 'static,
{
    pub fn new(
        name: &'static str,
        cache_file: &'static str,
        policy: Policy,
        valid: fn(&T) -> bool,
        fetch: impl Fn() -> Result<T, FetchError> + Send + Sync + 'static,
    ) -> Self {
        Poller {
            name,
            cache_file,
            cache_dir: None,
            policy,
            fetch: Arc::new(fetch),
            valid,
            inner: Mutex::new(Inner {
                state: PollState::default(),
                loaded: false,
                inflight: None,
                last_poll: 0,
            }),
        }
    }

    #[cfg(test)]
    pub fn with_cache_dir(mut self, dir: PathBuf) -> Self {
        self.cache_dir = Some(dir);
        self
    }

    fn cache_path(&self) -> PathBuf {
        let dir = self.cache_dir.clone().unwrap_or_else(commandeer_core::paths::cache_dir);
        dir.join(self.cache_file)
    }

    fn load(&self) -> PollState<T> {
        let mut state: PollState<T> = std::fs::read(self.cache_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if state.data.as_ref().is_some_and(|d| !(self.valid)(d)) {
            // Schema migration / empty legacy entry: drop it and its cooldown.
            state = PollState::default();
        }
        // A new process counts as a reopen.
        state.on_reopen();
        state
    }

    fn save(&self, state: &PollState<T>) {
        if let Err(e) = write_atomic(&self.cache_path(), state) {
            eprintln!("{}: failed to save usage cache: {e}", self.name);
        }
    }

    fn apply(&self, state: &mut PollState<T>, result: Result<T, FetchError>, now: i64) {
        match result {
            Ok(data) => state.on_success(data, now, &self.policy, jitter(self.policy.jitter_ms)),
            Err(err) => {
                if let FetchError::Setup(m) | FetchError::Transient(m) = &err {
                    eprintln!("{}: {m}", self.name);
                }
                state.on_error(err, now, &self.policy)
            }
        }
        self.save(state);
    }

    /// Advance the poll state machine; returns quickly when cached data exists.
    /// `ui_interval` is the panel's refresh interval (used to detect reopens).
    pub fn poll(&self, ui_interval: Duration) -> Snapshot<T> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        if !inner.loaded {
            inner.state = self.load();
            inner.loaded = true;
        } else if now - inner.last_poll > 3 * ui_interval.as_millis() as i64 {
            inner.state.on_reopen();
        }
        inner.last_poll = now;

        let wait = if inner.state.data.is_some() {
            WAIT_WITH_CACHE
        } else {
            WAIT_WITHOUT_CACHE
        };

        if inner.inflight.is_none() && inner.state.due(now) {
            let (tx, rx) = mpsc::channel();
            let fetch = self.fetch.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("{}-fetch", self.name))
                .spawn(move || {
                    let _ = tx.send(fetch());
                });
            match spawned {
                Ok(_) => inner.inflight = Some(rx),
                Err(e) => {
                    let mut state = std::mem::take(&mut inner.state);
                    self.apply(&mut state, Err(FetchError::Transient(format!("spawn: {e}"))), now);
                    inner.state = state;
                }
            }
        }

        if let Some(rx) = inner.inflight.take() {
            match rx.recv_timeout(wait) {
                Ok(result) => {
                    let mut state = std::mem::take(&mut inner.state);
                    self.apply(&mut state, result, now_ms());
                    inner.state = state;
                }
                Err(RecvTimeoutError::Timeout) => inner.inflight = Some(rx),
                Err(RecvTimeoutError::Disconnected) => {
                    let mut state = std::mem::take(&mut inner.state);
                    self.apply(
                        &mut state,
                        Err(FetchError::Transient("fetch thread panicked".into())),
                        now_ms(),
                    );
                    inner.state = state;
                }
            }
        }

        Snapshot {
            state: inner.state.clone(),
            loading: inner.inflight.is_some(),
        }
    }
}

fn jitter(max_ms: i64) -> i64 {
    use std::hash::{BuildHasher, Hasher};
    if max_ms <= 0 {
        return 0;
    }
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_i64(now_ms());
    (h.finish() % max_ms as u64) as i64
}

pub fn write_atomic<S: Serialize>(path: &Path, value: &S) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// One quota bar before formatting.
pub struct UsageRow {
    pub label: String,
    pub percent: f64,
    pub reset_ms: Option<i64>,
}

impl UsageRow {
    pub fn render(&self, now: i64) -> PanelRow {
        let pct = self.percent.round().clamp(0.0, 100.0);
        PanelRow {
            label: self.label.clone(),
            value: format!("{pct:.0}% used"),
            fraction: Some((pct / 100.0) as f32),
            hint: crate::time::format_reset(self.reset_ms, now),
            tone: Tone::for_usage((pct / 100.0) as f32),
        }
    }
}

fn text_row(label: impl Into<String>) -> PanelRow {
    PanelRow {
        label: label.into(),
        ..Default::default()
    }
}

/// Assemble the panel from rendered rows plus the poll status. Rules (v1):
/// cached bars stay visible through errors; a rate limit shows a retry
/// countdown; setup errors are always shown; other errors only when there is
/// nothing to show; never an empty-data message while an error is pending.
pub fn assemble<T>(title: String, icon: Icon, mut rows: Vec<PanelRow>, snap: &Snapshot<T>, now: i64) -> PanelData {
    let st = &snap.state;
    let mut error = None;
    if st.rate_limited_until > now {
        rows.push(text_row(format!(
            "Rate limited — retrying in {}",
            format_duration(st.rate_limited_until - now)
        )));
    } else if let Some(err) = st.error.as_ref().filter(|_| st.setup_error || rows.is_empty()) {
        error = Some(err.clone());
    } else if rows.is_empty() {
        rows.push(text_row(if snap.loading {
            "Loading usage…"
        } else {
            "No usage data available."
        }));
    }
    PanelData {
        title,
        icon,
        rows,
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const P: Policy = Policy {
        base_ms: 300_000,
        max_ms: 1_800_000,
        jitter_ms: 15_000,
        setup_retry_ms: 60_000,
    };

    #[test]
    fn success_halves_interval_toward_base() {
        let mut s = PollState::<u32> {
            interval_ms: 1_200_000,
            ..Default::default()
        };
        s.on_success(1, 1000, &P, 7);
        assert_eq!(s.interval_ms, 600_000);
        assert_eq!(s.next_allowed_at, 1000 + 600_000 + 7);
        s.on_success(2, 2000, &P, 0);
        assert_eq!(s.interval_ms, 300_000);
        s.on_success(3, 3000, &P, 0);
        assert_eq!(s.interval_ms, 300_000, "never below base");
        assert_eq!(s.data, Some(3));
        assert!(s.error.is_none());
    }

    #[test]
    fn rate_limit_escalates_and_clamps() {
        let mut s = PollState::<u32>::default();
        s.on_error(FetchError::RateLimited { retry_after_secs: 30 }, 0, &P);
        assert_eq!(s.interval_ms, 600_000, "double the base beats a short retry-after");
        assert_eq!(s.rate_limited_until, 600_000);
        assert!(!s.due(599_999));
        assert!(s.due(600_000));
        s.on_error(FetchError::RateLimited { retry_after_secs: 30 }, 0, &P);
        assert_eq!(s.interval_ms, 1_200_000);
        s.on_error(FetchError::RateLimited { retry_after_secs: 30 }, 0, &P);
        assert_eq!(s.interval_ms, 1_800_000, "clamped to max");
        let mut s = PollState::<u32>::default();
        s.on_error(FetchError::RateLimited { retry_after_secs: 900 }, 0, &P);
        assert_eq!(s.interval_ms, 900_000, "long retry-after wins");
        // Success afterwards decays again.
        s.on_success(1, 0, &P, 0);
        assert_eq!(s.interval_ms, 450_000);
        assert_eq!(s.rate_limited_until, 0);
    }

    #[test]
    fn setup_and_transient_errors_keep_data() {
        let mut s = PollState::<u32>::default();
        s.on_success(5, 0, &P, 0);
        s.on_error(FetchError::Transient("offline".into()), 10, &P);
        assert_eq!(s.data, Some(5));
        assert_eq!(s.next_allowed_at, 10 + 300_000);
        assert!(!s.setup_error);
        s.on_error(FetchError::Setup("signed out".into()), 20, &P);
        assert_eq!(s.next_allowed_at, 20 + 60_000);
        assert!(s.setup_error);
        s.on_reopen();
        assert!(s.due(21), "setup errors retry immediately on reopen");
    }

    #[test]
    fn assemble_follows_v1_visibility_rules() {
        let now = 1_786_208_400_000;
        let row = UsageRow {
            label: "Current session".into(),
            percent: 24.5,
            reset_ms: Some(now + 134 * 60_000),
        }
        .render(now);
        assert_eq!(row.value, "25% used");
        assert_eq!(row.fraction, Some(0.25));
        assert_eq!(row.hint.as_deref(), Some("resets in 2h 14m"));

        let snap = |state: PollState<u32>, loading| Snapshot { state, loading };
        // Setup error with cached rows: rows plus error.
        let st = PollState::<u32> {
            data: Some(1),
            error: Some("Claude Code is signed out".into()),
            setup_error: true,
            ..Default::default()
        };
        let p = assemble("t".into(), Icon::None, vec![row.clone()], &snap(st, false), 0);
        assert_eq!(p.rows.len(), 1);
        assert_eq!(p.error.as_deref(), Some("Claude Code is signed out"));
        // Transient error with cached rows: hidden.
        let st = PollState::<u32> {
            error: Some("offline".into()),
            ..Default::default()
        };
        let p = assemble("t".into(), Icon::None, vec![row.clone()], &snap(st.clone(), false), 0);
        assert!(p.error.is_none());
        // Transient error without rows: shown, no empty-data message.
        let p = assemble("t".into(), Icon::None, vec![], &snap(st, false), 0);
        assert_eq!(p.error.as_deref(), Some("offline"));
        assert!(p.rows.is_empty());
        // Rate limited: countdown row, no error.
        let st = PollState::<u32> {
            rate_limited_until: 250_000,
            error: Some("rate limited".into()),
            ..Default::default()
        };
        let p = assemble("t".into(), Icon::None, vec![row], &snap(st, false), 0);
        assert_eq!(p.rows.last().unwrap().label, "Rate limited — retrying in 4m 10s");
        assert!(p.error.is_none());
        // Nothing yet.
        let p = assemble(
            "t".into(),
            Icon::None,
            vec![],
            &snap(PollState::<u32>::default(), true),
            0,
        );
        assert_eq!(p.rows[0].label, "Loading usage…");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("commandeer-usage-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn poller_caches_and_respects_cooldown() {
        let dir = temp_dir("poller");
        let calls = Arc::new(AtomicUsize::new(0));
        let make = |calls: Arc<AtomicUsize>| {
            Poller::new(
                "test",
                "test-usage.json",
                P,
                |v: &Vec<u32>| !v.is_empty(),
                move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![42u32])
                },
            )
            .with_cache_dir(dir.clone())
        };
        let p = make(calls.clone());
        let snap = p.poll(Duration::from_secs(15));
        assert_eq!(snap.state.data, Some(vec![42]));
        assert!(!snap.loading);
        // Within the cooldown: no new fetch.
        let _ = p.poll(Duration::from_secs(15));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // A new process loads the cache from disk without fetching.
        let p2 = make(calls.clone());
        let snap = p2.poll(Duration::from_secs(15));
        assert_eq!(snap.state.data, Some(vec![42]));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seeded_cache_is_shown_and_refetched() {
        let dir = temp_dir("seed");
        seed_cache(&dir.join("test-usage.json"), &vec![5u32], 1234).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let p = Poller::new(
            "test",
            "test-usage.json",
            P,
            |v: &Vec<u32>| !v.is_empty(),
            move || {
                c.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_secs(3));
                Ok(vec![9u32])
            },
        )
        .with_cache_dir(dir.clone());
        let snap = p.poll(Duration::from_secs(15));
        // The seeded data shows while the immediate refetch is in flight.
        assert_eq!(snap.state.data, Some(vec![5]));
        assert_eq!(snap.state.fetched_at, 1234);
        assert!(snap.loading);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poller_discards_invalid_cache() {
        let dir = temp_dir("invalid");
        let stale = PollState::<Vec<u32>> {
            data: Some(vec![]),
            next_allowed_at: i64::MAX,
            ..Default::default()
        };
        write_atomic(&dir.join("test-usage.json"), &stale).unwrap();
        let p = Poller::new(
            "test",
            "test-usage.json",
            P,
            |v: &Vec<u32>| !v.is_empty(),
            || Ok(vec![7u32]),
        )
        .with_cache_dir(dir.clone());
        assert_eq!(p.poll(Duration::from_secs(15)).state.data, Some(vec![7]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
