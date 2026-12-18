//! Chromium's localStorage on-disk encoding (LevelDB, as written by WebView2).
//!
//! Data rows are keyed `_` + origin (`http://tauri.localhost` for v1 — verified
//! from the live files) + `\0` + the script key; other rows (`VERSION`,
//! `META:<origin>`, `METAACCESS:<origin>`) are bookkeeping and ignored. Both
//! the script key and the value carry a one-byte encoding prefix: `\x01` =
//! Latin-1 (one byte per char — used when every char fits), `\x00` = UTF-16LE.

use std::collections::{BTreeMap, BTreeSet};

/// Origins v1's WebView may have used (Tauri serves `http://tauri.localhost`
/// on Windows unless `useHttpsScheme` is set), most likely first.
pub const V1_ORIGINS: [&str; 2] = ["http://tauri.localhost", "https://tauri.localhost"];

/// Decode a prefixed localStorage string. `None` for an unknown prefix or odd UTF-16 length.
pub fn decode_string(bytes: &[u8]) -> Option<String> {
    let (&prefix, rest) = bytes.split_first()?;
    match prefix {
        1 => Some(rest.iter().map(|&b| char::from(b)).collect()),
        0 => {
            if rest.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some(String::from_utf16_lossy(&units))
        }
        _ => None,
    }
}

/// Encode like Chromium does (Latin-1 when possible). Test fixtures only.
#[cfg(test)]
pub fn encode_string(s: &str) -> Vec<u8> {
    if s.chars().all(|c| (c as u32) < 256) {
        let mut out = vec![1u8];
        out.extend(s.chars().map(|c| c as u8));
        out
    } else {
        let mut out = vec![0u8];
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }
}

/// The LevelDB key of `key` under `origin`. Test fixtures only.
#[cfg(test)]
pub fn row_key(origin: &str, key: &str) -> Vec<u8> {
    let mut out = vec![b'_'];
    out.extend_from_slice(origin.as_bytes());
    out.push(0);
    out.extend(encode_string(key));
    out
}

fn split_row(raw: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = raw.strip_prefix(b"_")?;
    let nul = rest.iter().position(|&b| b == 0)?;
    Some((&rest[..nul], &rest[nul + 1..]))
}

/// Every origin with data rows.
pub fn origins(entries: &BTreeMap<Vec<u8>, Vec<u8>>) -> BTreeSet<String> {
    entries
        .keys()
        .filter_map(|k| split_row(k))
        .map(|(o, _)| String::from_utf8_lossy(o).into_owned())
        .collect()
}

/// The decoded `key → value` map of one origin. Undecodable rows are counted, not returned.
pub fn origin_items(entries: &BTreeMap<Vec<u8>, Vec<u8>>, origin: &str) -> (BTreeMap<String, String>, usize) {
    let mut out = BTreeMap::new();
    let mut bad = 0;
    for (k, v) in entries {
        let Some((o, key)) = split_row(k) else { continue };
        if o != origin.as_bytes() {
            continue;
        }
        match (decode_string(key), decode_string(v)) {
            (Some(key), Some(value)) => {
                out.insert(key, value);
            }
            _ => bad += 1,
        }
    }
    (out, bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_both_encodings() {
        assert_eq!(decode_string(b"\x01true").as_deref(), Some("true"));
        assert_eq!(decode_string(b"\x01caf\xe9").as_deref(), Some("café"));
        // "→1" in UTF-16LE.
        assert_eq!(decode_string(&[0, 0x92, 0x21, b'1', 0]).as_deref(), Some("\u{2192}1"));
        // Surrogate pair (U+1F600).
        assert_eq!(
            decode_string(&[0, 0x3d, 0xd8, 0x00, 0xde]).as_deref(),
            Some("\u{1F600}")
        );
        assert_eq!(decode_string(b"\x01").as_deref(), Some(""));
        assert!(decode_string(b"").is_none());
        assert!(decode_string(b"\x02abc").is_none());
        assert!(decode_string(&[0, 0x41, 0]).is_some());
        assert!(decode_string(&[0, 1, 2, 3]).is_none(), "odd UTF-16 length");
    }

    #[test]
    fn encoding_round_trips() {
        for s in ["", "plain", "café", "{\"a\":\"→\"}", "\u{1F600}"] {
            assert_eq!(decode_string(&encode_string(s)).as_deref(), Some(s));
        }
        assert_eq!(encode_string("ab")[0], 1);
        assert_eq!(encode_string("→")[0], 0);
    }

    #[test]
    fn splits_rows_by_origin() {
        let mut db = BTreeMap::new();
        db.insert(b"VERSION".to_vec(), b"1".to_vec());
        db.insert(b"META:http://tauri.localhost".to_vec(), b"\x08\x01".to_vec());
        db.insert(
            row_key("http://tauri.localhost", "commandeer:gamemode"),
            encode_string("true"),
        );
        db.insert(
            row_key("http://tauri.localhost", "commandeer:frecency"),
            encode_string("{\"x\":\"→\"}"),
        );
        db.insert(
            row_key("https://other.example", "commandeer:gamemode"),
            encode_string("false"),
        );
        // Exact byte layout from the live v1 files.
        assert_eq!(
            row_key("http://tauri.localhost", "commandeer:gamemode"),
            b"_http://tauri.localhost\x00\x01commandeer:gamemode".to_vec()
        );
        let mut broken = row_key("http://tauri.localhost", "x");
        broken.push(0); // still Latin-1, fine
        db.insert(broken, vec![7, 7]);
        assert_eq!(
            origins(&db).into_iter().collect::<Vec<_>>(),
            ["http://tauri.localhost", "https://other.example"]
        );
        let (items, bad) = origin_items(&db, "http://tauri.localhost");
        assert_eq!(bad, 1);
        assert_eq!(items["commandeer:gamemode"], "true");
        assert_eq!(items["commandeer:frecency"], "{\"x\":\"→\"}");
        assert_eq!(items.len(), 2);
    }
}
