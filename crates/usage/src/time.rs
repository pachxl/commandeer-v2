//! Small, dependency-free time helpers: Unix time, RFC 3339 parsing, civil
//! date arithmetic and the "resets in 2h 14m" countdown used by the panels.

use std::time::{SystemTime, UNIX_EPOCH};

/// Current Unix time in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`]: (year, month 1-12, day 1-31).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Parse an RFC 3339 / ISO 8601 timestamp (`2026-08-08T17:00:00Z`,
/// `2026-08-08T17:00:00.123456+00:00`, no offset = UTC) to Unix milliseconds.
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut frac_ms = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits = &s[start..i.min(start + 3)];
        frac_ms = digits.parse::<i64>().ok()? * 10i64.pow(3 - digits.len() as u32);
    }
    let offset_min = match b.get(i) {
        None => 0,
        Some(b'Z') | Some(b'z') if i + 1 == b.len() => 0,
        Some(&sign @ (b'+' | b'-')) => {
            let rest = &s[i + 1..];
            let (oh, om) = match rest.len() {
                5 if rest.as_bytes()[2] == b':' => (rest[..2].parse::<i64>().ok()?, rest[3..].parse::<i64>().ok()?),
                4 => (rest[..2].parse::<i64>().ok()?, rest[2..].parse::<i64>().ok()?),
                2 => (rest.parse::<i64>().ok()?, 0),
                _ => return None,
            };
            let total = oh * 60 + om;
            if sign == b'+' {
                total
            } else {
                -total
            }
        }
        _ => return None,
    };
    let days = days_from_civil(y, mo as u32, d as u32);
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset_min * 60;
    Some(secs * 1000 + frac_ms)
}

/// Reset times at or before this (2000-01-01) are placeholders (the
/// Antigravity CLI reports the Unix epoch for an untouched bucket).
const PLACEHOLDER_BEFORE_MS: i64 = 946_684_800_000;

/// "resets in 2h 14m" style countdown, or `None` for a missing/placeholder time.
pub fn format_reset(reset_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let reset = reset_ms.filter(|&r| r > PLACEHOLDER_BEFORE_MS)?;
    let diff = reset - now_ms;
    if diff <= 0 {
        return Some("resets now".into());
    }
    // Round up so the countdown never reads "0m" while still in the future.
    let minutes = (diff + 59_999) / 60_000;
    let (d, h, m) = (minutes / 1440, (minutes % 1440) / 60, minutes % 60);
    Some(if d > 0 {
        format!("resets in {d}d {h}h")
    } else if h > 0 {
        format!("resets in {h}h {m}m")
    } else {
        format!("resets in {m}m")
    })
}

/// "4m 10s" / "45s" (rate-limit retry countdown, like v1).
pub fn format_duration(ms: i64) -> String {
    let total = ((ms.max(0) + 999) / 1000) as u64;
    let (m, s) = (total / 60, total % 60);
    if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for z in [-1000, 0, 59, 60, 11_016, 20_000, 30_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
    }

    #[test]
    fn parses_rfc3339_variants() {
        // 2026-08-08T17:00:00Z
        let base = parse_rfc3339_ms("2026-08-08T17:00:00Z").unwrap();
        assert_eq!(base, 1_786_208_400_000);
        assert_eq!(parse_rfc3339_ms("2026-08-08T17:00:00.250Z"), Some(base + 250));
        assert_eq!(parse_rfc3339_ms("2026-08-08T17:00:00.123456+00:00"), Some(base + 123));
        assert_eq!(parse_rfc3339_ms("2026-08-08T19:00:00+02:00"), Some(base));
        assert_eq!(parse_rfc3339_ms("2026-08-08T12:00:00-0500"), Some(base));
        assert_eq!(parse_rfc3339_ms("2026-08-08T17:00:00"), Some(base));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms(""), None);
        assert_eq!(parse_rfc3339_ms("not a date at all!!"), None);
        assert_eq!(parse_rfc3339_ms("2026-13-08T17:00:00Z"), None);
    }

    #[test]
    fn countdown_formatting() {
        let now = 1_000_000_000_000;
        let min = 60_000;
        assert_eq!(format_reset(None, now), None);
        assert_eq!(format_reset(Some(0), now), None, "1970 placeholder has no countdown");
        assert_eq!(format_reset(Some(now - 1), now).as_deref(), Some("resets now"));
        assert_eq!(format_reset(Some(now + 1), now).as_deref(), Some("resets in 1m"));
        assert_eq!(
            format_reset(Some(now + 45 * min), now).as_deref(),
            Some("resets in 45m")
        );
        assert_eq!(
            format_reset(Some(now + 134 * min), now).as_deref(),
            Some("resets in 2h 14m")
        );
        assert_eq!(
            format_reset(Some(now + 134 * min - 30_000), now).as_deref(),
            Some("resets in 2h 14m")
        );
        assert_eq!(
            format_reset(Some(now + 60 * min), now).as_deref(),
            Some("resets in 1h 0m")
        );
        assert_eq!(
            format_reset(Some(now + (3 * 1440 + 4 * 60 + 5) * min), now).as_deref(),
            Some("resets in 3d 4h")
        );
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(250_000), "4m 10s");
        assert_eq!(format_duration(45_000), "45s");
        assert_eq!(format_duration(-5), "0s");
    }
}
