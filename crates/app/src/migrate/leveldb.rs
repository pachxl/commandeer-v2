//! Minimal, read-only LevelDB reader — just enough to read the Chromium
//! localStorage database WebView2 keeps for v1 (no new crates).
//!
//! * **Log files** (`*.log`, and the `MANIFEST-*` which uses the same format):
//!   32 KiB blocks of records `crc32c (masked, u32 LE) | length (u16 LE) |
//!   type (FULL=1, FIRST=2, MIDDLE=3, LAST=4) | data`; a block tail shorter
//!   than a header is zero padding. Records with a bad checksum are dropped
//!   with the rest of their block (the tail of a log that is being written
//!   may be torn).
//! * **Write batches** (one per log record): `sequence (u64 LE) | count (u32
//!   LE)` then `tag (1 = put, 0 = delete) | varstring key [| varstring value]`.
//!   Entry `i` gets sequence `sequence + i`.
//! * **Tables** (`*.ldb`, legacy `*.sst`): a 48-byte footer (metaindex and
//!   index block handles, padding, magic `0xdb4775248b80fb57`), an index block
//!   whose values are data-block handles, and data blocks of prefix-compressed
//!   entries (`shared | non_shared | value_len` varints, key delta, value)
//!   followed by restart offsets. Each block has a 5-byte trailer
//!   (compression: 0 = none, 1 = Snappy; crc32c). Keys are internal keys:
//!   user key + 8 bytes `(sequence << 8) | type` (LE).
//! * **CURRENT / MANIFEST**: the version edits give the live table set and the
//!   oldest log still in use, so stale files left on disk can't resurrect
//!   deleted keys. Without a readable manifest every file is read.
//!
//! The newest sequence number wins per user key; a deletion hides older values.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use super::snappy;

const BLOCK_SIZE: usize = 32 * 1024;
const HEADER_SIZE: usize = 7;
const TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const FOOTER_SIZE: usize = 48;

// ── crc32c (Castagnoli) ────────────────────────────────────────────────────

fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0x82f6_3b78 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        t
    })
}

pub fn crc32c(parts: &[&[u8]]) -> u32 {
    let t = crc_table();
    let mut c = !0u32;
    for part in parts {
        for &b in *part {
            c = t[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
        }
    }
    !c
}

/// LevelDB stores checksums "masked" so a CRC of data containing CRCs stays well-behaved.
pub fn mask_crc(crc: u32) -> u32 {
    crc.rotate_right(15).wrapping_add(0xa282_ead8)
}

// ── varints ────────────────────────────────────────────────────────────────

fn varint64(input: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0;
    while shift <= 63 {
        let b = *input.get(*pos)?;
        *pos += 1;
        result |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn varint32(input: &[u8], pos: &mut usize) -> Option<u32> {
    varint64(input, pos).and_then(|v| u32::try_from(v).ok())
}

fn varstring<'a>(input: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = varint32(input, pos)? as usize;
    let s = input.get(*pos..pos.checked_add(len)?)?;
    *pos += len;
    Some(s)
}

// ── merged key space ───────────────────────────────────────────────────────

/// Newest-wins view over every source read so far.
#[derive(Default, Debug)]
pub struct Merged {
    /// user key → (sequence, value; `None` = deleted)
    map: HashMap<Vec<u8>, (u64, Option<Vec<u8>>)>,
}

impl Merged {
    pub fn apply(&mut self, key: &[u8], seq: u64, value: Option<&[u8]>) {
        match self.map.get(key) {
            Some((existing, _)) if *existing >= seq => {}
            _ => {
                self.map.insert(key.to_vec(), (seq, value.map(<[u8]>::to_vec)));
            }
        }
    }

    /// Live (non-deleted) entries, sorted by key.
    pub fn into_live(self) -> BTreeMap<Vec<u8>, Vec<u8>> {
        self.map
            .into_iter()
            .filter_map(|(k, (_, v))| v.map(|v| (k, v)))
            .collect()
    }
}

// ── log format ─────────────────────────────────────────────────────────────

/// Reassemble the logical records of a log-format file. Returns the records
/// and how many corrupt / torn fragments were skipped.
pub fn log_records(data: &[u8]) -> (Vec<Vec<u8>>, usize) {
    let mut records = Vec::new();
    let mut skipped = 0;
    let mut pending: Option<Vec<u8>> = None;
    let mut block_start = 0;
    while block_start < data.len() {
        let block = &data[block_start..data.len().min(block_start + BLOCK_SIZE)];
        let mut pos = 0;
        while pos + HEADER_SIZE <= block.len() {
            let h = &block[pos..pos + HEADER_SIZE];
            let crc = u32::from_le_bytes([h[0], h[1], h[2], h[3]]);
            let len = usize::from(u16::from_le_bytes([h[4], h[5]]));
            let kind = h[6];
            if kind == 0 && len == 0 && crc == 0 {
                // Zero padding (preallocated / trailing space): rest of block is empty.
                break;
            }
            let Some(payload) = block.get(pos + HEADER_SIZE..pos + HEADER_SIZE + len) else {
                // Torn record at the end of a file being written.
                skipped += 1;
                pending = None;
                break;
            };
            if mask_crc(crc32c(&[&[kind], payload])) != crc {
                skipped += 1;
                pending = None;
                break;
            }
            pos += HEADER_SIZE + len;
            match kind {
                1 => {
                    if pending.take().is_some() {
                        skipped += 1;
                    }
                    records.push(payload.to_vec());
                }
                2 => {
                    if pending.replace(payload.to_vec()).is_some() {
                        skipped += 1;
                    }
                }
                3 => match pending.as_mut() {
                    Some(p) => p.extend_from_slice(payload),
                    None => skipped += 1,
                },
                4 => match pending.take() {
                    Some(mut p) => {
                        p.extend_from_slice(payload);
                        records.push(p);
                    }
                    None => skipped += 1,
                },
                _ => {
                    skipped += 1;
                    pending = None;
                }
            }
        }
        block_start += BLOCK_SIZE;
    }
    if pending.is_some() {
        skipped += 1;
    }
    (records, skipped)
}

/// Apply one write batch. Returns the number of entries, or an error for a malformed batch.
pub fn apply_write_batch(batch: &[u8], into: &mut Merged) -> Result<usize, String> {
    if batch.len() < 12 {
        return Err("write batch shorter than its header".into());
    }
    let seq = u64::from_le_bytes(batch[0..8].try_into().unwrap());
    let count = u32::from_le_bytes(batch[8..12].try_into().unwrap()) as usize;
    let mut pos = 12;
    // Parse fully first so a malformed batch is applied all-or-nothing.
    let mut ops: Vec<(&[u8], Option<&[u8]>)> = Vec::with_capacity(count.min(4096));
    while pos < batch.len() {
        let tag = batch[pos];
        pos += 1;
        let key = varstring(batch, &mut pos).ok_or("write batch: bad key")?;
        match tag {
            1 => {
                let value = varstring(batch, &mut pos).ok_or("write batch: bad value")?;
                ops.push((key, Some(value)));
            }
            0 => ops.push((key, None)),
            t => return Err(format!("write batch: unknown tag {t}")),
        }
    }
    if ops.len() != count {
        return Err(format!("write batch: {} entries, header says {count}", ops.len()));
    }
    for (i, (key, value)) in ops.iter().enumerate() {
        into.apply(key, seq + i as u64, *value);
    }
    Ok(ops.len())
}

/// A (key, value) pair.
type Kv = (Vec<u8>, Vec<u8>);

// ── tables ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
struct Handle {
    offset: u64,
    size: u64,
}

fn handle(input: &[u8], pos: &mut usize) -> Option<Handle> {
    Some(Handle {
        offset: varint64(input, pos)?,
        size: varint64(input, pos)?,
    })
}

/// Read and (if needed) decompress the block at `h`, checking its trailer CRC.
fn read_block(file: &[u8], h: Handle) -> Result<Vec<u8>, String> {
    let start = usize::try_from(h.offset).map_err(|_| "block offset overflow")?;
    let size = usize::try_from(h.size).map_err(|_| "block size overflow")?;
    let end = start.checked_add(size).ok_or("block size overflow")?;
    let raw = file.get(start..end).ok_or("block outside the file")?;
    let trailer = file.get(end..end + 5).ok_or("block trailer outside the file")?;
    let kind = trailer[0];
    let crc = u32::from_le_bytes(trailer[1..5].try_into().unwrap());
    if mask_crc(crc32c(&[raw, &[kind]])) != crc {
        return Err(format!("block at {start}: checksum mismatch"));
    }
    match kind {
        0 => Ok(raw.to_vec()),
        1 => snappy::decompress(raw),
        k => Err(format!("block at {start}: unsupported compression {k}")),
    }
}

/// Entries of a block (full keys reassembled from the prefix compression).
fn block_entries(block: &[u8]) -> Result<Vec<Kv>, String> {
    if block.len() < 4 {
        return Err("block too short".into());
    }
    let n = u32::from_le_bytes(block[block.len() - 4..].try_into().unwrap()) as usize;
    let restarts_len = n
        .checked_mul(4)
        .and_then(|v| v.checked_add(4))
        .ok_or("bad restart count")?;
    let limit = block.len().checked_sub(restarts_len).ok_or("bad restart count")?;
    let mut out = Vec::new();
    let mut key: Vec<u8> = Vec::new();
    let mut pos = 0;
    while pos < limit {
        let at = pos;
        let bad = move || format!("bad block entry at {at}");
        let shared = varint32(block, &mut pos).ok_or_else(bad)? as usize;
        let non_shared = varint32(block, &mut pos).ok_or_else(bad)? as usize;
        let value_len = varint32(block, &mut pos).ok_or_else(bad)? as usize;
        if shared > key.len() {
            return Err(bad());
        }
        let delta = block.get(pos..pos + non_shared).ok_or_else(bad)?;
        pos += non_shared;
        let value = block.get(pos..pos + value_len).ok_or_else(bad)?;
        pos += value_len;
        key.truncate(shared);
        key.extend_from_slice(delta);
        out.push((key.clone(), value.to_vec()));
    }
    Ok(out)
}

/// Every internal entry of a table, applied to `into`. Returns the entry count.
pub fn read_table(file: &[u8], into: &mut Merged) -> Result<usize, String> {
    if file.len() < FOOTER_SIZE {
        return Err("table shorter than its footer".into());
    }
    let footer = &file[file.len() - FOOTER_SIZE..];
    let magic = u64::from_le_bytes(footer[40..48].try_into().unwrap());
    if magic != TABLE_MAGIC {
        return Err("not a LevelDB table (bad magic)".into());
    }
    let mut pos = 0;
    let _metaindex = handle(footer, &mut pos).ok_or("bad footer")?;
    let index = handle(footer, &mut pos).ok_or("bad footer")?;
    let index_block = read_block(file, index)?;
    let mut count = 0;
    for (_, value) in block_entries(&index_block)? {
        let mut p = 0;
        let h = handle(&value, &mut p).ok_or("bad index entry")?;
        let data = read_block(file, h)?;
        for (ikey, value) in block_entries(&data)? {
            if ikey.len() < 8 {
                return Err("internal key shorter than 8 bytes".into());
            }
            let (user, trailer) = ikey.split_at(ikey.len() - 8);
            let tag = u64::from_le_bytes(trailer.try_into().unwrap());
            let (seq, kind) = (tag >> 8, tag & 0xff);
            match kind {
                1 => into.apply(user, seq, Some(&value)),
                0 => into.apply(user, seq, None),
                k => return Err(format!("unknown value type {k}")),
            }
            count += 1;
        }
    }
    Ok(count)
}

// ── manifest ───────────────────────────────────────────────────────────────

/// What the manifest says is live.
#[derive(Debug, Default, PartialEq)]
pub struct Version {
    pub tables: BTreeSet<u64>,
    pub log_number: u64,
    pub prev_log_number: u64,
}

pub fn read_manifest(data: &[u8]) -> Result<Version, String> {
    let (records, _) = log_records(data);
    if records.is_empty() {
        return Err("manifest has no records".into());
    }
    let mut v = Version::default();
    for rec in records {
        let mut pos = 0;
        while pos < rec.len() {
            let bad = || "malformed manifest edit".to_string();
            let tag = varint32(&rec, &mut pos).ok_or_else(bad)?;
            match tag {
                1 => {
                    varstring(&rec, &mut pos).ok_or_else(bad)?;
                }
                2 => v.log_number = varint64(&rec, &mut pos).ok_or_else(bad)?,
                3 | 4 => {
                    varint64(&rec, &mut pos).ok_or_else(bad)?;
                }
                5 => {
                    varint32(&rec, &mut pos).ok_or_else(bad)?;
                    varstring(&rec, &mut pos).ok_or_else(bad)?;
                }
                6 => {
                    varint32(&rec, &mut pos).ok_or_else(bad)?;
                    let n = varint64(&rec, &mut pos).ok_or_else(bad)?;
                    v.tables.remove(&n);
                }
                7 => {
                    varint32(&rec, &mut pos).ok_or_else(bad)?;
                    let n = varint64(&rec, &mut pos).ok_or_else(bad)?;
                    varint64(&rec, &mut pos).ok_or_else(bad)?;
                    varstring(&rec, &mut pos).ok_or_else(bad)?;
                    varstring(&rec, &mut pos).ok_or_else(bad)?;
                    v.tables.insert(n);
                }
                9 => v.prev_log_number = varint64(&rec, &mut pos).ok_or_else(bad)?,
                t => return Err(format!("unknown manifest tag {t}")),
            }
        }
    }
    Ok(v)
}

// ── database ───────────────────────────────────────────────────────────────

/// Contents of a database directory plus diagnostics.
#[derive(Debug, Default)]
pub struct Contents {
    pub entries: BTreeMap<Vec<u8>, Vec<u8>>,
    pub files_read: Vec<String>,
    pub warnings: Vec<String>,
}

fn file_number(name: &str, ext: &str) -> Option<u64> {
    name.strip_suffix(ext)?.parse().ok()
}

/// Read a (copied) LevelDB directory. Never writes, never takes the LOCK.
pub fn read_dir(dir: &Path) -> Result<Contents, String> {
    let mut out = Contents::default();
    let names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();

    let version = std::fs::read_to_string(dir.join("CURRENT"))
        .map_err(|e| format!("CURRENT: {e}"))
        .and_then(|current| {
            let name = current.trim();
            let data = std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
            read_manifest(&data).map_err(|e| format!("{name}: {e}"))
        });
    let version = match version {
        Ok(v) => Some(v),
        Err(e) => {
            out.warnings
                .push(format!("manifest unreadable ({e}); reading every file"));
            None
        }
    };

    let mut tables: Vec<(u64, &String)> = Vec::new();
    let mut logs: Vec<(u64, &String)> = Vec::new();
    for name in &names {
        if let Some(n) = file_number(name, ".ldb").or_else(|| file_number(name, ".sst")) {
            tables.push((n, name));
        } else if let Some(n) = file_number(name, ".log") {
            logs.push((n, name));
        }
    }
    tables.sort();
    logs.sort();

    let mut merged = Merged::default();
    for (n, name) in tables {
        if let Some(v) = &version {
            if !v.tables.contains(&n) {
                continue;
            }
        }
        match std::fs::read(dir.join(name)) {
            Ok(data) => match read_table(&data, &mut merged) {
                Ok(_) => out.files_read.push(name.clone()),
                Err(e) => out.warnings.push(format!("{name}: {e}")),
            },
            Err(e) => out.warnings.push(format!("{name}: {e}")),
        }
    }
    if let Some(v) = &version {
        for n in &v.tables {
            if !out
                .files_read
                .iter()
                .any(|f| file_number(f, ".ldb").or_else(|| file_number(f, ".sst")) == Some(*n))
            {
                out.warnings.push(format!("live table {n:06} is missing or unreadable"));
            }
        }
    }
    for (n, name) in logs {
        if let Some(v) = &version {
            let oldest = if v.prev_log_number != 0 {
                v.prev_log_number.min(v.log_number)
            } else {
                v.log_number
            };
            if n < oldest {
                continue;
            }
        }
        match std::fs::read(dir.join(name)) {
            Ok(data) => {
                let (records, skipped) = log_records(&data);
                let mut bad = 0;
                for rec in records {
                    if apply_write_batch(&rec, &mut merged).is_err() {
                        bad += 1;
                    }
                }
                if skipped + bad > 0 {
                    out.warnings
                        .push(format!("{name}: skipped {} torn or corrupt record(s)", skipped + bad));
                }
                out.files_read.push(name.clone());
            }
            Err(e) => out.warnings.push(format!("{name}: {e}")),
        }
    }
    out.entries = merged.into_live();
    Ok(out)
}

// ── writers (tests only: build fixtures in the real on-disk format) ─────────

#[cfg(test)]
pub mod testutil {
    use super::*;

    pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    pub fn put_varstring(out: &mut Vec<u8>, s: &[u8]) {
        put_varint(out, s.len() as u64);
        out.extend_from_slice(s);
    }

    /// A write batch: `ops` are (key, Some(value) = put / None = delete).
    pub fn batch(seq: u64, ops: &[(&[u8], Option<&[u8]>)]) -> Vec<u8> {
        let mut b = seq.to_le_bytes().to_vec();
        b.extend_from_slice(&(ops.len() as u32).to_le_bytes());
        for (k, v) in ops {
            match v {
                Some(v) => {
                    b.push(1);
                    put_varstring(&mut b, k);
                    put_varstring(&mut b, v);
                }
                None => {
                    b.push(0);
                    put_varstring(&mut b, k);
                }
            }
        }
        b
    }

    /// Log-format file holding `records`, fragmented across 32 KiB blocks.
    pub fn log_file(records: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for rec in records {
            let mut left: &[u8] = rec;
            let mut first = true;
            loop {
                let room = BLOCK_SIZE - out.len() % BLOCK_SIZE;
                if room < HEADER_SIZE {
                    out.extend(std::iter::repeat_n(0u8, room));
                    continue;
                }
                let n = left.len().min(room - HEADER_SIZE);
                let last = n == left.len();
                let kind: u8 = match (first, last) {
                    (true, true) => 1,
                    (true, false) => 2,
                    (false, false) => 3,
                    (false, true) => 4,
                };
                let crc = mask_crc(crc32c(&[&[kind], &left[..n]]));
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&(n as u16).to_le_bytes());
                out.push(kind);
                out.extend_from_slice(&left[..n]);
                left = &left[n..];
                first = false;
                if last {
                    break;
                }
            }
        }
        out
    }

    /// A block with prefix compression and a restart every `restart_every` entries.
    pub fn block(entries: &[(Vec<u8>, Vec<u8>)], restart_every: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut restarts = Vec::new();
        let mut prev: Vec<u8> = Vec::new();
        for (i, (k, v)) in entries.iter().enumerate() {
            let shared = if i % restart_every == 0 {
                restarts.push(out.len() as u32);
                0
            } else {
                prev.iter().zip(k).take_while(|(a, b)| a == b).count()
            };
            put_varint(&mut out, shared as u64);
            put_varint(&mut out, (k.len() - shared) as u64);
            put_varint(&mut out, v.len() as u64);
            out.extend_from_slice(&k[shared..]);
            out.extend_from_slice(v);
            prev = k.clone();
        }
        for r in &restarts {
            out.extend_from_slice(&r.to_le_bytes());
        }
        out.extend_from_slice(&(restarts.len() as u32).to_le_bytes());
        out
    }

    /// Snappy-"compress" as literal-only (valid Snappy, exercises the decoder path).
    pub fn snappy_literal(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, data.len() as u64);
        for chunk in data.chunks(60) {
            out.push(((chunk.len() - 1) as u8) << 2);
            out.extend_from_slice(chunk);
        }
        out
    }

    fn put_block(file: &mut Vec<u8>, raw: &[u8], compress: bool) -> (u64, u64) {
        let (kind, body) = if compress {
            (1u8, snappy_literal(raw))
        } else {
            (0u8, raw.to_vec())
        };
        let offset = file.len() as u64;
        file.extend_from_slice(&body);
        let crc = mask_crc(crc32c(&[&body, &[kind]]));
        file.push(kind);
        file.extend_from_slice(&crc.to_le_bytes());
        (offset, body.len() as u64)
    }

    pub fn internal_key(user: &[u8], seq: u64, put: bool) -> Vec<u8> {
        let mut k = user.to_vec();
        k.extend_from_slice(&((seq << 8) | u64::from(put)).to_le_bytes());
        k
    }

    /// A table: `entries` are (internal key, value), split into data blocks of `per_block`.
    pub fn table(entries: &[(Vec<u8>, Vec<u8>)], per_block: usize) -> Vec<u8> {
        let mut file = Vec::new();
        let mut index = Vec::new();
        for (i, chunk) in entries.chunks(per_block).enumerate() {
            let (off, size) = put_block(&mut file, &block(chunk, 2), i % 2 == 0);
            let mut h = Vec::new();
            put_varint(&mut h, off);
            put_varint(&mut h, size);
            index.push((chunk.last().unwrap().0.clone(), h));
        }
        let (meta_off, meta_size) = put_block(&mut file, &block(&[], 1), false);
        let (idx_off, idx_size) = put_block(&mut file, &block(&index, 1), false);
        let mut footer = Vec::new();
        for v in [meta_off, meta_size, idx_off, idx_size] {
            put_varint(&mut footer, v);
        }
        footer.resize(40, 0);
        footer.extend_from_slice(&TABLE_MAGIC.to_le_bytes());
        file.extend_from_slice(&footer);
        file
    }

    /// A manifest edit adding/deleting tables and setting the log number.
    pub fn manifest_edit(log_number: u64, added: &[u64], deleted: &[u64]) -> Vec<u8> {
        let mut e = Vec::new();
        put_varint(&mut e, 1);
        put_varstring(&mut e, b"leveldb.BytewiseComparator");
        put_varint(&mut e, 2);
        put_varint(&mut e, log_number);
        for n in deleted {
            put_varint(&mut e, 6);
            put_varint(&mut e, 0);
            put_varint(&mut e, *n);
        }
        for n in added {
            put_varint(&mut e, 7);
            put_varint(&mut e, 1);
            put_varint(&mut e, *n);
            put_varint(&mut e, 100);
            put_varstring(&mut e, b"a");
            put_varstring(&mut e, b"z");
        }
        e
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    #[test]
    fn crc32c_known_values() {
        // RFC 3720 test vectors.
        assert_eq!(crc32c(&[&[0u8; 32]]), 0x8a91_36aa);
        assert_eq!(crc32c(&[&[0xffu8; 32]]), 0x62a8_ab43);
        assert_eq!(crc32c(&[b"123456789"]), 0xe306_9283);
        assert_eq!(crc32c(&[b"1234", b"56789"]), 0xe306_9283);
        // Masking is LevelDB's: rotate right 15, add constant.
        assert_eq!(mask_crc(0), 0xa282_ead8);
    }

    #[test]
    fn log_reassembles_fragments_across_blocks() {
        let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let records = vec![b"small".to_vec(), big.clone(), b"after".to_vec()];
        let file = log_file(&records);
        assert!(file.len() > 3 * BLOCK_SIZE);
        let (got, skipped) = log_records(&file);
        assert_eq!(skipped, 0);
        assert_eq!(got, records);
    }

    #[test]
    fn torn_tail_and_bad_crc_are_skipped() {
        let file = log_file(&[b"one".to_vec(), b"two".to_vec()]);
        // Cut the last record in half.
        let (got, skipped) = log_records(&file[..file.len() - 2]);
        assert_eq!(got, vec![b"one".to_vec()]);
        assert_eq!(skipped, 1);
        // Flip a payload byte of the first record.
        let mut bad = file.clone();
        bad[HEADER_SIZE] ^= 1;
        let (got, skipped) = log_records(&bad);
        assert!(got.is_empty(), "the rest of the block is dropped");
        assert_eq!(skipped, 1);
    }

    #[test]
    fn write_batches_newest_wins_and_deletes_hide() {
        let mut m = Merged::default();
        let b1 = batch(10, &[(b"a", Some(b"1")), (b"b", Some(b"1")), (b"c", Some(b"1"))]);
        let b2 = batch(13, &[(b"a", Some(b"2")), (b"b", None)]);
        // Applied out of order on purpose: sequence numbers decide.
        assert_eq!(apply_write_batch(&b2, &mut m).unwrap(), 2);
        assert_eq!(apply_write_batch(&b1, &mut m).unwrap(), 3);
        let live = m.into_live();
        assert_eq!(live.get(&b"a"[..]).map(Vec::as_slice), Some(&b"2"[..]));
        assert!(!live.contains_key(&b"b"[..]));
        assert_eq!(live.get(&b"c"[..]).map(Vec::as_slice), Some(&b"1"[..]));
        // Count mismatch / garbage is rejected.
        let mut broken = batch(1, &[(b"x", Some(b"y"))]);
        broken[8] = 5;
        assert!(apply_write_batch(&broken, &mut Merged::default()).is_err());
        assert!(apply_write_batch(b"short", &mut Merged::default()).is_err());
    }

    #[test]
    fn table_with_prefix_compression_and_snappy_blocks() {
        let mut entries = Vec::new();
        for i in 0..25u64 {
            let key = format!("_http://tauri.localhost\0\x01commandeer:key{i:02}");
            entries.push((
                internal_key(key.as_bytes(), 100 + i, true),
                format!("\x01value{i}").into_bytes(),
            ));
        }
        entries.push((internal_key(b"zz-deleted", 500, false), Vec::new()));
        let file = table(&entries, 4);
        let mut m = Merged::default();
        assert_eq!(read_table(&file, &mut m).unwrap(), 26);
        // A newer log put of key07 overrides the table; an older one does not.
        m.apply(b"_http://tauri.localhost\0\x01commandeer:key07", 1000, Some(b"\x01new"));
        m.apply(b"_http://tauri.localhost\0\x01commandeer:key08", 1, Some(b"\x01old"));
        m.apply(b"zz-deleted", 400, Some(b"\x01resurrected?"));
        let live = m.into_live();
        assert_eq!(live.len(), 25);
        assert_eq!(live[&b"_http://tauri.localhost\0\x01commandeer:key07"[..]], b"\x01new");
        assert_eq!(
            live[&b"_http://tauri.localhost\0\x01commandeer:key08"[..]],
            b"\x01value8"
        );
        assert!(!live.contains_key(&b"zz-deleted"[..]));

        let mut corrupt = file.clone();
        corrupt[3] ^= 0xff;
        assert!(read_table(&corrupt, &mut Merged::default()).is_err());
        assert!(read_table(b"tiny", &mut Merged::default()).is_err());
    }

    #[test]
    fn manifest_tracks_live_tables() {
        let file = log_file(&[manifest_edit(3, &[5, 6], &[]), manifest_edit(9, &[8], &[5])]);
        let v = read_manifest(&file).unwrap();
        assert_eq!(v.tables.into_iter().collect::<Vec<_>>(), vec![6, 8]);
        assert_eq!(v.log_number, 9);
    }

    #[test]
    fn directory_reader_skips_stale_files() {
        let dir = std::env::temp_dir().join(format!("commandeer-leveldb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Stale table 000004 (not in the manifest) holds a value the live table
        // no longer has (its tombstone was compacted away).
        std::fs::write(
            dir.join("000004.ldb"),
            table(&[(internal_key(b"ghost", 1, true), b"boo".to_vec())], 4),
        )
        .unwrap();
        std::fs::write(
            dir.join("000006.ldb"),
            table(
                &[
                    (internal_key(b"k1", 10, true), b"table".to_vec()),
                    (internal_key(b"k2", 11, true), b"table".to_vec()),
                ],
                4,
            ),
        )
        .unwrap();
        // Old log (below the manifest's log number) and the live log.
        std::fs::write(
            dir.join("000003.log"),
            log_file(&[batch(1, &[(b"k3", Some(b"old-log"))])]),
        )
        .unwrap();
        std::fs::write(
            dir.join("000007.log"),
            log_file(&[batch(20, &[(b"k1", Some(b"log")), (b"k2", None)])]),
        )
        .unwrap();
        std::fs::write(dir.join("MANIFEST-000002"), log_file(&[manifest_edit(7, &[6], &[])])).unwrap();
        std::fs::write(dir.join("CURRENT"), "MANIFEST-000002\n").unwrap();
        std::fs::write(dir.join("LOCK"), "").unwrap();

        let c = read_dir(&dir).unwrap();
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        assert_eq!(c.files_read, vec!["000006.ldb", "000007.log"]);
        let keys: Vec<&[u8]> = c.entries.keys().map(Vec::as_slice).collect();
        assert_eq!(keys, vec![&b"k1"[..]]);
        assert_eq!(c.entries[&b"k1"[..]], b"log");

        // Without a manifest every file counts (and the ghost reappears).
        std::fs::remove_file(dir.join("CURRENT")).unwrap();
        let c = read_dir(&dir).unwrap();
        assert_eq!(c.warnings.len(), 1);
        assert!(c.entries.contains_key(&b"ghost"[..]));
        assert!(c.entries.contains_key(&b"k3"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
