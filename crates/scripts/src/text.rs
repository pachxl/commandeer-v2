//! Turning raw process output into display text.

use windows::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};

/// Decode console output: UTF-8 if it is valid UTF-8 (BOM dropped), otherwise
/// the OEM code page that `cmd.exe` and Windows PowerShell use for redirected
/// output. Then strip ANSI escapes and normalise line endings.
pub fn decode_output(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => decode_oem(bytes),
    };
    normalize_newlines(&strip_ansi(&text))
}

fn decode_oem(bytes: &[u8]) -> String {
    if bytes.is_empty() || bytes.len() > i32::MAX as usize {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let n = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; n as usize];
        let n = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut wide));
        wide.truncate(n.max(0) as usize);
        String::from_utf16_lossy(&wide)
    }
}

/// Remove ANSI/VT escape sequences (CSI `ESC [ … final`, OSC `ESC ] … BEL|ST`,
/// other two-byte `ESC x` sequences) and stray C1 CSI (`\u{9b}`).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']') | Some('P') | Some('_') | Some('^') => {
                    // OSC / DCS / APC / PM: up to BEL or ST (ESC \).
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // Charset designation: ESC ( B etc. take one more char.
                Some('(') | Some(')') | Some('*') | Some('+') => {
                    chars.next();
                }
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            _ => out.push(c),
        }
    }
    out
}

fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars>) {
    // Parameter and intermediate bytes (0x20–0x3F), then one final byte (0x40–0x7E).
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            break;
        }
    }
}

/// CRLF → LF; a bare CR (progress-bar redraw) keeps only the text after it.
pub fn normalize_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let visible = line.rsplit('\r').find(|seg| !seg.is_empty()).unwrap_or("");
        out.push_str(visible);
    }
    out
}

/// Windows PowerShell sometimes serialises its error stream as CLIXML when
/// stderr is redirected. Extract the human-readable error text from it.
pub fn clean_stderr(s: &str) -> String {
    let trimmed = s.trim_start();
    let Some(xml) = trimmed.strip_prefix("#< CLIXML") else {
        return s.to_string();
    };
    let mut out = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<S S=\"Error\">") {
        rest = &rest[start + "<S S=\"Error\">".len()..];
        let end = rest.find("</S>").unwrap_or(rest.len());
        out.push_str(&unescape_clixml(&rest[..end]));
        rest = &rest[end..];
    }
    out
}

fn unescape_clixml(s: &str) -> String {
    let s = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    // `_xHHHH_` escapes (e.g. `_x000D__x000A_` for CRLF).
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'_' && i + 7 <= b.len() && b[i + 1] == b'x' && b[i + 6] == b'_' {
            if let Ok(code) = u32::from_str_radix(&s[i + 2..i + 6], 16) {
                if let Some(c) = char::from_u32(code) {
                    if c != '\r' {
                        out.push(c);
                    }
                    i += 7;
                    continue;
                }
            }
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// First non-empty line (trimmed, at most `max_chars` characters).
pub fn first_line(s: &str, max_chars: usize) -> Option<String> {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(max_chars).collect())
}

/// Last non-empty line (trimmed, at most `max_chars` characters).
pub fn last_line(s: &str, max_chars: usize) -> Option<String> {
    s.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(max_chars).collect())
}

/// The last `n` non-empty lines joined with newlines.
pub fn tail_lines(s: &str, n: usize) -> String {
    let mut lines: Vec<&str> = s
        .lines()
        .rev()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .take(n)
        .collect();
    lines.reverse();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_sequences() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m plain"), "red plain");
        assert_eq!(strip_ansi("\u{1b}[1;38;5;208mbold\u{1b}[m"), "bold");
        assert_eq!(strip_ansi("\u{1b}[?25lhidden cursor\u{1b}[?25h"), "hidden cursor");
        assert_eq!(strip_ansi("\u{1b}]0;window title\u{7}text"), "text");
        assert_eq!(strip_ansi("\u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{1b}\\"), "link");
        assert_eq!(strip_ansi("\u{1b}(Bascii"), "ascii");
        assert_eq!(strip_ansi("\u{9b}2Jclear"), "clear");
        assert_eq!(strip_ansi("no escapes · ünïcode"), "no escapes · ünïcode");
        // Truncated sequence at the end does not panic.
        assert_eq!(strip_ansi("abc\u{1b}["), "abc");
        assert_eq!(strip_ansi("abc\u{1b}"), "abc");
    }

    #[test]
    fn normalizes_newlines_and_carriage_returns() {
        assert_eq!(normalize_newlines("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(normalize_newlines("10%\r50%\r100%\ndone"), "100%\ndone");
        assert_eq!(normalize_newlines("x\r"), "x");
    }

    #[test]
    fn decodes_utf8_and_oem() {
        assert_eq!(decode_output("héllo\r\n".as_bytes()), "héllo\n");
        assert_eq!(decode_output(b"\xEF\xBB\xBFbom"), "bom");
        // Invalid UTF-8 falls back to the OEM code page; every byte maps to something.
        let s = decode_output(b"caf\x82");
        assert!(s.starts_with("caf") && s.chars().count() == 4, "{s:?}");
    }

    #[test]
    fn line_helpers() {
        let s = "\n  first  \nmiddle\nlast \n\n";
        assert_eq!(first_line(s, 200).as_deref(), Some("first"));
        assert_eq!(last_line(s, 200).as_deref(), Some("last"));
        assert_eq!(first_line("   \n", 200), None);
        assert_eq!(first_line(&"🙂".repeat(300), 200).unwrap().chars().count(), 200);
        assert_eq!(tail_lines("a\n\nb\nc\n", 2), "b\nc");
    }

    #[test]
    fn clixml_stderr_is_cleaned() {
        let xml = "#< CLIXML\r\n<Objs Version=\"1.1.0.1\" xmlns=\"http://schemas.microsoft.com/powershell/2004/04\"><S S=\"Error\">boom &amp; bust_x000D__x000A_</S><S S=\"Error\">second_x000D__x000A_</S></Objs>";
        assert_eq!(clean_stderr(xml), "boom & bust\nsecond\n");
        assert_eq!(clean_stderr("plain error"), "plain error");
    }
}
