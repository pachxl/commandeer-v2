//! Minimal raw-Snappy decompressor (the block format LevelDB uses; no framing).
//!
//! Format: a varint with the uncompressed length, then elements. The low two
//! bits of each tag byte select the element:
//!
//! | tag & 3 | element |
//! | --- | --- |
//! | 0 | literal: length-1 in the upper 6 bits, or 60..63 → 1–4 little-endian length bytes follow |
//! | 1 | copy, 1-byte offset: length 4 + bits 2..4, offset = bits 5..7 << 8 \| next byte |
//! | 2 | copy, 2-byte offset: length 1 + upper 6 bits, offset = next u16 LE |
//! | 3 | copy, 4-byte offset: length 1 + upper 6 bits, offset = next u32 LE |
//!
//! Copies may overlap their own output (run-length style), so they are done
//! byte by byte.

/// Upper bound on the declared output size (localStorage blocks are tiny; this
/// only guards against corrupt input asking for gigabytes).
const MAX_OUTPUT: usize = 64 * 1024 * 1024;

fn varint32(input: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut result: u32 = 0;
    for shift in (0..35).step_by(7) {
        let b = *input.get(*pos).ok_or("snappy: truncated length")?;
        *pos += 1;
        result |= u32::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(result);
        }
    }
    Err("snappy: bad length varint".into())
}

/// Decompress one raw Snappy block.
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0;
    let len = varint32(input, &mut pos)? as usize;
    if len > MAX_OUTPUT {
        return Err(format!("snappy: declared length {len} is too large"));
    }
    let mut out: Vec<u8> = Vec::with_capacity(len);
    while pos < input.len() {
        let tag = input[pos];
        pos += 1;
        match tag & 3 {
            0 => {
                let mut n = usize::from(tag >> 2);
                if n >= 60 {
                    let bytes = n - 59;
                    let raw = input.get(pos..pos + bytes).ok_or("snappy: truncated literal length")?;
                    n = raw.iter().rev().fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
                    pos += bytes;
                }
                let n = n + 1;
                let lit = input.get(pos..pos + n).ok_or("snappy: truncated literal")?;
                out.extend_from_slice(lit);
                pos += n;
            }
            kind => {
                let (n, offset) = match kind {
                    1 => {
                        let b = *input.get(pos).ok_or("snappy: truncated copy")?;
                        pos += 1;
                        (
                            4 + usize::from((tag >> 2) & 7),
                            (usize::from(tag >> 5) << 8) | usize::from(b),
                        )
                    }
                    2 => {
                        let raw = input.get(pos..pos + 2).ok_or("snappy: truncated copy")?;
                        pos += 2;
                        (
                            1 + usize::from(tag >> 2),
                            usize::from(u16::from_le_bytes([raw[0], raw[1]])),
                        )
                    }
                    _ => {
                        let raw = input.get(pos..pos + 4).ok_or("snappy: truncated copy")?;
                        pos += 4;
                        (
                            1 + usize::from(tag >> 2),
                            u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize,
                        )
                    }
                };
                if offset == 0 || offset > out.len() {
                    return Err(format!("snappy: bad copy offset {offset} at output {}", out.len()));
                }
                let start = out.len() - offset;
                for i in 0..n {
                    let b = out[start + i];
                    out.push(b);
                }
            }
        }
        if out.len() > len {
            return Err("snappy: output longer than declared".into());
        }
    }
    if out.len() != len {
        return Err(format!("snappy: got {} bytes, expected {len}", out.len()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_only() {
        // len 5, literal tag (5-1)<<2.
        assert_eq!(decompress(b"\x05\x10hello").unwrap(), b"hello");
        assert_eq!(decompress(b"\x00").unwrap(), b"");
    }

    #[test]
    fn copies_with_each_offset_width() {
        // "abcd" then copy-1 (len 4, offset 4) → "abcdabcd".
        let one = [8, 3 << 2, b'a', b'b', b'c', b'd', 0b0000_0001, 4];
        assert_eq!(decompress(&one).unwrap(), b"abcdabcd");
        // Same with a 2-byte-offset copy of length 4: tag (4-1)<<2 | 2.
        let two = [8, 3 << 2, b'a', b'b', b'c', b'd', (3 << 2) | 2, 4, 0];
        assert_eq!(decompress(&two).unwrap(), b"abcdabcd");
        // And a 4-byte offset.
        let four = [8, 3 << 2, b'a', b'b', b'c', b'd', (3 << 2) | 3, 4, 0, 0, 0];
        assert_eq!(decompress(&four).unwrap(), b"abcdabcd");
    }

    #[test]
    fn overlapping_copy_repeats() {
        // "a" then copy len 9 offset 1 → ten 'a's. copy-1: len 4+5=9 → bits (5)<<2.
        let v = [10, 0, b'a', (5 << 2) | 1, 1];
        assert_eq!(decompress(&v).unwrap(), b"aaaaaaaaaa");
    }

    #[test]
    fn long_literal_length_bytes() {
        // 100-byte literal: tag 60<<2, one length byte = 99.
        let mut v = vec![100, 60 << 2, 99];
        v.extend(std::iter::repeat_n(b'x', 100));
        assert_eq!(decompress(&v).unwrap(), vec![b'x'; 100]);
    }

    #[test]
    fn reference_encoder_output() {
        // What the C++ reference encoder emits for 24 × "abc"-repeat: literal
        // "abc", then a 2-byte-offset copy of 21 bytes at offset 3.
        let v = [24, 2 << 2, b'a', b'b', b'c', (20 << 2) | 2, 3, 0];
        assert_eq!(decompress(&v).unwrap(), b"abcabcabcabcabcabcabcabc");
        // A copy running past the declared length is rejected.
        let v = [24, 2 << 2, b'a', b'b', b'c', (20 << 2) | 2, 3, 0, 1, 3];
        assert!(decompress(&v).is_err());
        // The 1-byte-offset form carries offset bits 8..10 in the tag: a
        // 256-byte literal, then a copy of 4 from offset (1 << 8) | 0 = 256.
        let mut v = vec![0x84, 0x02, 60 << 2, 255];
        let lit: Vec<u8> = (0..=255u8).collect();
        v.extend_from_slice(&lit);
        v.extend_from_slice(&[(1 << 5) | 1, 0]);
        let out = decompress(&v).unwrap();
        assert_eq!(out.len(), 260);
        assert_eq!(&out[256..], &[0, 1, 2, 3]);
    }

    #[test]
    fn corrupt_input_errors() {
        assert!(decompress(b"").is_err());
        assert!(decompress(b"\x05\x10hel").is_err());
        assert!(decompress(&[4, 1, 9]).is_err(), "copy before any output");
        assert!(decompress(&[0xff, 0xff, 0xff, 0xff, 0x7f]).is_err());
    }
}
