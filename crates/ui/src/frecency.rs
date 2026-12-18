//! Frecency (frequency + recency) — port of v1 `src/lib/frecency.ts`.
//!
//! Frequency and recency are stored separately and combined when scored, so a
//! frequently-used item never fully decays and recent use still gets a strong
//! boost (Vicinae's two-term model):
//!
//! ```text
//! freq    = 5 * ln(1 + visits * 0.1)
//! recency = 10 * exp(-daysSinceLastUse / 30)
//! boost   = min(25, freq + recency)
//! ```
//!
//! Persisted at `<data>\frecency.json` as `{ id: { visitCount, lastVisitedAt } }`
//! (milliseconds since the Unix epoch, same shape as v1's localStorage value).

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const FILE: &str = "frecency.json";
const MAX_ENTRIES: usize = 200;
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub visit_count: u32,
    /// Milliseconds since the Unix epoch.
    pub last_visited_at: f64,
}

/// Combined boost for one entry at time `now_ms`.
pub fn score(entry: &Entry, now_ms: f64) -> f64 {
    let days = (now_ms - entry.last_visited_at) / DAY_MS;
    let freq = 5.0 * (1.0 + entry.visit_count as f64 * 0.1).ln();
    let recency = 10.0 * (-days / 30.0).exp();
    (freq + recency).min(25.0)
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

#[derive(Clone, Debug, Default)]
pub struct Frecency {
    entries: HashMap<String, Entry>,
}

impl Frecency {
    /// Load `<data>\frecency.json` (empty if missing/invalid).
    pub fn load() -> Self {
        Frecency {
            entries: commandeer_core::paths::read_json(FILE),
        }
    }

    pub fn bonus(&self, id: &str, now_ms: f64) -> f64 {
        self.entries.get(id).map_or(0.0, |e| score(e, now_ms))
    }

    /// Record a visit, evicting the weakest entries beyond the cap.
    pub fn record(&mut self, id: &str, now_ms: f64) {
        let e = self.entries.entry(id.to_string()).or_insert(Entry {
            visit_count: 0,
            last_visited_at: now_ms,
        });
        e.visit_count += 1;
        e.last_visited_at = now_ms;
        if self.entries.len() > MAX_ENTRIES {
            let mut keys: Vec<(String, f64)> = self
                .entries
                .iter()
                .map(|(k, e)| (k.clone(), score(e, now_ms)))
                .collect();
            keys.sort_by(|a, b| a.1.total_cmp(&b.1));
            let excess = self.entries.len() - MAX_ENTRIES;
            for (k, _) in keys.into_iter().take(excess) {
                self.entries.remove(&k);
            }
        }
    }

    #[cfg(test)]
    pub fn entries(&self) -> &HashMap<String, Entry> {
        &self.entries
    }

    /// Write to disk on a background thread (never blocks the UI).
    pub fn save_async(&self) {
        let snapshot = self.entries.clone();
        std::thread::spawn(move || {
            if let Err(e) = commandeer_core::paths::write_json(FILE, &snapshot) {
                eprintln!("frecency: save failed: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_formula() {
        let now = 1_000_000_000_000.0;
        let fresh = Entry {
            visit_count: 1,
            last_visited_at: now,
        };
        let expected = 5.0 * (1.1f64).ln() + 10.0;
        assert!((score(&fresh, now) - expected).abs() < 1e-9);
        // 30 days later the recency term has decayed by 1/e.
        let later = now + 30.0 * DAY_MS;
        let expected = 5.0 * (1.1f64).ln() + 10.0 / std::f64::consts::E;
        assert!((score(&fresh, later) - expected).abs() < 1e-9);
        // Capped at 25.
        let heavy = Entry {
            visit_count: 100_000,
            last_visited_at: now,
        };
        assert_eq!(score(&heavy, now), 25.0);
    }

    #[test]
    fn record_and_bonus() {
        let mut f = Frecency::default();
        assert_eq!(f.bonus("a", 0.0), 0.0);
        f.record("a", 0.0);
        f.record("a", 10.0);
        assert_eq!(f.entries()["a"].visit_count, 2);
        assert_eq!(f.entries()["a"].last_visited_at, 10.0);
        assert!(f.bonus("a", 10.0) > f.bonus("b", 10.0));
    }

    #[test]
    fn frequent_beats_rare_when_equally_recent() {
        let mut f = Frecency::default();
        for _ in 0..10 {
            f.record("often", 0.0);
        }
        f.record("once", 0.0);
        assert!(f.bonus("often", 0.0) > f.bonus("once", 0.0));
    }

    #[test]
    fn evicts_weakest_beyond_cap() {
        let mut f = Frecency::default();
        let day = DAY_MS;
        // "old" is the weakest: visited once, long ago.
        f.record("old", 0.0);
        for i in 0..MAX_ENTRIES {
            f.record(&format!("id{i}"), 365.0 * day);
        }
        assert_eq!(f.entries().len(), MAX_ENTRIES);
        assert!(!f.entries().contains_key("old"));
    }

    #[test]
    fn json_shape_matches_v1() {
        let mut map = HashMap::new();
        map.insert(
            "x".to_string(),
            Entry {
                visit_count: 3,
                last_visited_at: 5.0,
            },
        );
        let s = serde_json::to_string(&map).unwrap();
        assert_eq!(s, r#"{"x":{"visitCount":3,"lastVisitedAt":5.0}}"#);
    }
}
