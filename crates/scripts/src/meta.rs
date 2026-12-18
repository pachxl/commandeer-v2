//! `@raycast.*` / `@vicinae.*` header directives (see v1 `docs/scripts.md`).
//!
//! Only the first [`HEADER_BYTES`] of a file are read. A directive is a comment
//! line — `#`, `//`, `--`, `;` (as v1) or the batch-file markers `REM`, `@REM`,
//! `::` — followed by `@raycast.<key> <value>` or `@vicinae.<key> <value>`.

use std::io::Read;
use std::path::Path;

use serde::Deserialize;

/// How much of a script is read when looking for directives (same as v1).
pub const HEADER_BYTES: usize = 8192;

/// `@raycast.mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Run hidden, fire and forget (the default when no mode is declared).
    #[default]
    Silent,
    /// Capture output and toast its last line.
    Compact,
    /// Capture output and show all of it.
    FullOutput,
    /// Live row whose sublabel is the first output line, refreshed every `refreshTime`.
    Inline,
    /// Run in a visible console window.
    Terminal,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "silent" => Mode::Silent,
            "compact" => Mode::Compact,
            "fulloutput" => Mode::FullOutput,
            "inline" => Mode::Inline,
            "terminal" => Mode::Terminal,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ArgKind {
    #[default]
    Text,
    Password,
    /// `(title, value)` options.
    Dropdown(Vec<(String, String)>),
}

/// One `@raycast.argumentN` declaration.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Argument {
    /// 1-based position (1..=3).
    pub index: u8,
    pub kind: ArgKind,
    pub placeholder: Option<String>,
    pub optional: bool,
}

/// Parsed header directives. `None` from the parsers means "no directives at all".
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Metadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub icon_dark: Option<String>,
    /// Raw `mode` value as written (shown as the accessory badge, like v1).
    pub mode_raw: Option<String>,
    /// Parsed mode; `None` if absent or unknown.
    pub mode: Option<Mode>,
    pub keywords: Vec<String>,
    pub needs_confirmation: bool,
    pub author: Option<String>,
    pub package_name: Option<String>,
    pub current_directory_path: Option<String>,
    /// `refreshTime` in seconds.
    pub refresh_seconds: Option<u64>,
    /// Sorted by index, one per index (a later declaration replaces an earlier one).
    pub arguments: Vec<Argument>,
}

/// Strip one pair of matching surrounding quotes.
pub fn unquote(v: &str) -> &str {
    let v = v.trim();
    let b = v.as_bytes();
    if b.len() >= 2 && ((b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\'')) {
        return &v[1..v.len() - 1];
    }
    v
}

/// `"5s"`/`"2m"`/`"1h"`/`"1d"` → seconds. A unit is required; zero and overflow are rejected.
pub fn parse_refresh_time(v: &str) -> Option<u64> {
    let v = v.trim();
    let mut chars = v.chars();
    let unit = chars.next_back()?;
    let multiplier = match unit.to_ascii_lowercase() {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        _ => return None,
    };
    let n: u64 = chars.as_str().trim().parse().ok()?;
    if n == 0 {
        return None;
    }
    n.checked_mul(multiplier)
}

/// Parse one `argumentN` JSON value (`index` is 1-based).
pub fn parse_argument(json: &str, index: u8) -> Option<Argument> {
    #[derive(Deserialize)]
    struct Opt {
        title: String,
        value: String,
    }
    #[derive(Deserialize)]
    struct Json {
        #[serde(rename = "type")]
        kind: Option<String>,
        placeholder: Option<String>,
        optional: Option<bool>,
        required: Option<bool>,
        #[serde(default)]
        data: Vec<Opt>,
        /// Legacy Raycast: `secure: true` → password.
        secure: Option<bool>,
    }
    let a: Json = serde_json::from_str(json).ok()?;
    let kind = match a.kind.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("password") => ArgKind::Password,
        Some("dropdown") => ArgKind::Dropdown(a.data.into_iter().map(|o| (o.title, o.value)).collect()),
        Some(_) => ArgKind::Text,
        None if a.secure.unwrap_or(false) => ArgKind::Password,
        None => ArgKind::Text,
    };
    // `optional` wins; else `!required`; default: required.
    let optional = a.optional.unwrap_or_else(|| !a.required.unwrap_or(true));
    Some(Argument {
        index,
        kind,
        placeholder: a.placeholder.filter(|p| !p.trim().is_empty()),
        optional,
    })
}

fn apply(meta: &mut Metadata, key: &str, value: &str) {
    let v = unquote(value);
    let text = || Some(v.to_string()).filter(|s| !s.is_empty());
    match key.to_ascii_lowercase().as_str() {
        "title" => meta.title = text(),
        "description" => meta.description = text(),
        "icon" => meta.icon = text(),
        "icondark" => meta.icon_dark = text(),
        "mode" => {
            meta.mode_raw = text();
            meta.mode = Mode::parse(v);
        }
        "packagename" => meta.package_name = text(),
        "author" => meta.author = text(),
        "currentdirectorypath" => meta.current_directory_path = text(),
        "needsconfirmation" => meta.needs_confirmation = v.eq_ignore_ascii_case("true"),
        "keywords" => {
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(v) {
                meta.keywords = arr.into_iter().filter(|k| !k.trim().is_empty()).collect();
            }
        }
        "refreshtime" => meta.refresh_seconds = parse_refresh_time(v),
        "argument1" | "argument2" | "argument3" => {
            let idx = key.as_bytes()[8] - b'0';
            if let Some(arg) = parse_argument(v, idx) {
                meta.arguments.retain(|a| a.index != idx);
                meta.arguments.push(arg);
                meta.arguments.sort_by_key(|a| a.index);
            }
        }
        // schemaVersion, authorURL, …: ignored.
        _ => {}
    }
}

/// Text after a comment marker, or `None` if the line is not a comment.
fn after_comment_marker(line: &str) -> Option<&str> {
    for marker in ["//", "--", "::", "#", ";"] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some(rest);
        }
    }
    // Batch `REM` / `@REM` (any case), which must be followed by whitespace.
    let rest = line.strip_prefix('@').unwrap_or(line);
    if rest.len() > 3 && rest.is_char_boundary(3) && rest[..3].eq_ignore_ascii_case("rem") {
        let tail = &rest[3..];
        if tail.starts_with(char::is_whitespace) {
            return Some(tail);
        }
    }
    None
}

fn strip_directive_prefix(s: &str) -> Option<&str> {
    for prefix in ["@raycast.", "@vicinae."] {
        if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return Some(&s[prefix.len()..]);
        }
    }
    None
}

/// Parse directives from a script's text head. `None` when there are none.
pub fn parse_metadata(head: &str) -> Option<Metadata> {
    let mut meta = Metadata::default();
    let mut found = false;
    for raw in head.lines() {
        let Some(after) = after_comment_marker(raw.trim_start()) else {
            continue;
        };
        let Some(rest) = strip_directive_prefix(after.trim_start()) else {
            continue;
        };
        found = true;
        let rest = rest.trim_end();
        let (key, value) = match rest.find(char::is_whitespace) {
            Some(i) => (&rest[..i], rest[i..].trim()),
            None => (rest, ""),
        };
        apply(&mut meta, key, value);
    }
    found.then_some(meta)
}

/// Read at most [`HEADER_BYTES`] and parse directives. Lossy decoding keeps a
/// header usable when the limit splits a UTF-8 sequence; a UTF-8 BOM is ignored.
pub fn parse_metadata_reader(reader: impl Read) -> Option<Metadata> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES);
    reader.take(HEADER_BYTES as u64).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    parse_metadata(text.strip_prefix('\u{feff}').unwrap_or(&text))
}

/// Open a file and parse only its bounded header.
pub fn read_metadata(path: &Path) -> Option<Metadata> {
    parse_metadata_reader(std::fs::File::open(path).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_time_parses_units() {
        assert_eq!(parse_refresh_time("5s"), Some(5));
        assert_eq!(parse_refresh_time("2m"), Some(120));
        assert_eq!(parse_refresh_time("1h"), Some(3600));
        assert_eq!(parse_refresh_time("1d"), Some(86400));
        assert_eq!(parse_refresh_time(" 10s "), Some(10));
        // No unit → rejected.
        assert_eq!(parse_refresh_time("30"), None);
        // Zero would poll in a tight loop; overflow must not wrap.
        assert_eq!(parse_refresh_time("0s"), None);
        assert_eq!(parse_refresh_time(&format!("{}m", u64::MAX)), None);
        assert_eq!(parse_refresh_time(""), None);
        assert_eq!(parse_refresh_time("abc"), None);
        assert_eq!(parse_refresh_time("s"), None);
        assert_eq!(parse_refresh_time("5w"), None);
        assert_eq!(parse_refresh_time("-5s"), None);
    }

    #[test]
    fn unquote_strips_matching_quotes() {
        assert_eq!(unquote("\"hello\""), "hello");
        assert_eq!(unquote("'hello'"), "hello");
        assert_eq!(unquote("hello"), "hello");
        assert_eq!(unquote("\"hello'"), "\"hello'");
        assert_eq!(unquote("\""), "\"");
    }

    #[test]
    fn parses_raycast_style() {
        let src = "#!/bin/bash\n# @raycast.schemaVersion 1\n# @raycast.title Git Status\n# @raycast.description Show the working tree status\n# @raycast.icon git\n# @raycast.mode inline\n# @raycast.needsConfirmation true\n# @raycast.packageName dev\n";
        let m = parse_metadata(src).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("Git Status"));
        assert_eq!(m.description.as_deref(), Some("Show the working tree status"));
        assert_eq!(m.icon.as_deref(), Some("git"));
        assert_eq!(m.mode, Some(Mode::Inline));
        assert_eq!(m.mode_raw.as_deref(), Some("inline"));
        assert!(m.needs_confirmation);
        assert_eq!(m.package_name.as_deref(), Some("dev"));
    }

    #[test]
    fn parses_vicinae_keywords_and_refresh() {
        let src = "-- @vicinae.schemaVersion 1\n-- @vicinae.title CPU Load\n-- @vicinae.keywords [\"cpu\", \"load\", \"monitor\"]\n-- @vicinae.refreshTime 5s\n-- @vicinae.mode inline\n";
        let m = parse_metadata(src).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("CPU Load"));
        assert_eq!(m.keywords, vec!["cpu", "load", "monitor"]);
        assert_eq!(m.refresh_seconds, Some(5));
    }

    #[test]
    fn parses_arguments() {
        let src = "# @vicinae.title Echo\n# @vicinae.argument1 {\"type\": \"text\", \"placeholder\": \"Message\", \"required\": true}\n# @vicinae.argument2 {\"type\": \"dropdown\", \"placeholder\": \"Level\", \"data\": [{\"title\": \"Info\", \"value\": \"info\"}, {\"title\": \"Error\", \"value\": \"err\"}]}\n";
        let m = parse_metadata(src).expect("metadata");
        assert_eq!(m.arguments.len(), 2);
        assert_eq!(m.arguments[0].index, 1);
        assert_eq!(m.arguments[0].kind, ArgKind::Text);
        assert_eq!(m.arguments[0].placeholder.as_deref(), Some("Message"));
        assert!(!m.arguments[0].optional);
        assert_eq!(
            m.arguments[1].kind,
            ArgKind::Dropdown(vec![("Info".into(), "info".into()), ("Error".into(), "err".into())])
        );
    }

    #[test]
    fn argument_optional_and_required_flags() {
        assert!(
            parse_argument(r#"{"type":"text","optional":true}"#, 1)
                .unwrap()
                .optional
        );
        assert!(
            parse_argument(r#"{"type":"text","required":false}"#, 1)
                .unwrap()
                .optional
        );
        assert!(!parse_argument(r#"{"type":"text"}"#, 1).unwrap().optional);
        // `optional` wins over `required`.
        assert!(
            !parse_argument(r#"{"optional":false,"required":false}"#, 1)
                .unwrap()
                .optional
        );
        // Unknown type → text; invalid JSON → none.
        assert_eq!(parse_argument(r#"{"type":"weird"}"#, 2).unwrap().kind, ArgKind::Text);
        assert!(parse_argument("{not json", 1).is_none());
    }

    #[test]
    fn secure_argument_becomes_password() {
        let m = parse_metadata("# @raycast.argument1 {\"secure\": true, \"placeholder\": \"Token\"}\n").unwrap();
        assert_eq!(m.arguments[0].kind, ArgKind::Password);
        assert_eq!(m.arguments[0].placeholder.as_deref(), Some("Token"));
        let m = parse_metadata("# @raycast.argument1 {\"type\": \"password\"}\n").unwrap();
        assert_eq!(m.arguments[0].kind, ArgKind::Password);
    }

    #[test]
    fn arguments_sorted_and_deduplicated() {
        let src = "# @raycast.argument3 {\"placeholder\":\"c\"}\n# @raycast.argument1 {\"placeholder\":\"a\"}\n# @raycast.argument1 {\"placeholder\":\"a2\"}\n";
        let m = parse_metadata(src).unwrap();
        let got: Vec<_> = m
            .arguments
            .iter()
            .map(|a| (a.index, a.placeholder.clone().unwrap()))
            .collect();
        assert_eq!(got, vec![(1, "a2".to_string()), (3, "c".to_string())]);
    }

    #[test]
    fn none_for_plain_script() {
        assert!(parse_metadata("#!/bin/bash\necho hello\n").is_none());
        assert!(parse_metadata("# just a comment\n").is_none());
        // Not a comment line.
        assert!(parse_metadata("echo @raycast.title Nope\n").is_none());
        assert!(parse_metadata("").is_none());
    }

    #[test]
    fn accepts_mixed_comment_markers() {
        let src = "// @vicinae.title JS Task\n-- @vicinae.author me\n; @vicinae.packageName misc\n";
        let m = parse_metadata(src).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("JS Task"));
        assert_eq!(m.author.as_deref(), Some("me"));
        assert_eq!(m.package_name.as_deref(), Some("misc"));
    }

    #[test]
    fn accepts_batch_comment_markers() {
        let src = "@echo off\r\nREM @raycast.title Rem Title\r\n:: @raycast.description Colons\r\n@rem @raycast.mode compact\r\nrem\t@vicinae.author tab\r\nREMARK @raycast.icon nope\r\n";
        let m = parse_metadata(src).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("Rem Title"));
        assert_eq!(m.description.as_deref(), Some("Colons"));
        assert_eq!(m.mode, Some(Mode::Compact));
        assert_eq!(m.author.as_deref(), Some("tab"));
        assert_eq!(m.icon, None);
    }

    #[test]
    fn values_are_unquoted_and_modes_case_insensitive() {
        let src =
            "# @raycast.title \"Quoted Title\"\n# @raycast.mode fullOutput\n# @Raycast.currentDirectoryPath '~/src'\n";
        let m = parse_metadata(src).unwrap();
        assert_eq!(m.title.as_deref(), Some("Quoted Title"));
        assert_eq!(m.mode, Some(Mode::FullOutput));
        assert_eq!(m.current_directory_path.as_deref(), Some("~/src"));
        assert_eq!(Mode::parse("FULLOUTPUT"), Some(Mode::FullOutput));
        assert_eq!(Mode::parse("terminal"), Some(Mode::Terminal));
        assert_eq!(Mode::parse("silent"), Some(Mode::Silent));
        assert_eq!(Mode::parse("nope"), None);
        // Unknown mode keeps the raw text but no parsed mode.
        let m = parse_metadata("# @raycast.mode bogus\n").unwrap();
        assert_eq!((m.mode, m.mode_raw.as_deref()), (None, Some("bogus")));
    }

    #[test]
    fn keywords_require_a_json_array() {
        let m = parse_metadata("# @raycast.keywords not-json\n").unwrap();
        assert!(m.keywords.is_empty());
        let m = parse_metadata("# @raycast.keywords [\"a\", \"\", \"b\"]\n").unwrap();
        assert_eq!(m.keywords, vec!["a", "b"]);
    }

    #[test]
    fn icon_dark_and_needs_confirmation_false() {
        let m = parse_metadata("# @raycast.icon sun\n# @raycast.iconDark moon\n# @raycast.needsConfirmation false\n")
            .unwrap();
        assert_eq!(m.icon.as_deref(), Some("sun"));
        assert_eq!(m.icon_dark.as_deref(), Some("moon"));
        assert!(!m.needs_confirmation);
    }

    #[test]
    fn reader_does_not_read_large_body() {
        let mut script = b"#!/bin/sh\n# @vicinae.title Bounded read\n".to_vec();
        script.resize(HEADER_BYTES * 128, b'x');
        let mut reader = std::io::Cursor::new(script);
        let m = parse_metadata_reader(&mut reader).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("Bounded read"));
        assert_eq!(reader.position(), HEADER_BYTES as u64);
    }

    #[test]
    fn directives_beyond_limit_are_ignored() {
        let mut script = vec![b'x'; HEADER_BYTES];
        script.extend_from_slice(b"\n# @vicinae.title Too late\n");
        let mut reader = std::io::Cursor::new(script);
        assert!(parse_metadata_reader(&mut reader).is_none());
        assert_eq!(reader.position(), HEADER_BYTES as u64);
    }

    #[test]
    fn survives_utf8_split_at_limit_and_bom() {
        let mut script = b"# @vicinae.title Unicode boundary\n".to_vec();
        script.resize(HEADER_BYTES - 1, b' ');
        script.extend_from_slice("é".as_bytes());
        let m = parse_metadata_reader(std::io::Cursor::new(script)).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("Unicode boundary"));

        let bom = b"\xEF\xBB\xBF# @raycast.title With BOM\n".to_vec();
        let m = parse_metadata_reader(std::io::Cursor::new(bom)).expect("metadata");
        assert_eq!(m.title.as_deref(), Some("With BOM"));
    }
}
