//! Command-line / `commandeer://` routing (port of v1
//! `src-tauri/src/commands/deeplink.rs` + `src/lib/commandDeepLink.ts`).
//!
//! | Argument | Route |
//! | --- | --- |
//! | none | toggle the palette (re-launching v1 toggled it too) |
//! | `commandeer://open`, a bare/unknown `commandeer://…` | show the palette |
//! | `commandeer://screenshot` | start a region capture |
//! | `commandeer://command/<id>`, legacy `commandeer://run/<id>` | navigate to root item `<id>` — never runs a leaf action |
//! | `--quit` | quit the running instance |
//! | `--autostart` | started at login: start hidden, no "running" HUD |
//! | `--import-v1` | re-import Commandeer v1's settings (no takeover); `--dry-run` is handled before routing |
//!
//! `<id>` may be percent-encoded (`settings%3Aopen` → `settings:open`).

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Toggle,
    Show,
    Screenshot,
    Navigate(String),
    Quit,
    Autostart,
    /// `--import-v1`: re-import v1 settings, notes, frecency and themes.
    ImportV1,
}

/// Route for a process's arguments (without the program name).
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> Route {
    let args: Vec<&str> = args
        .iter()
        .map(|a| a.as_ref().trim())
        .filter(|a| !a.is_empty())
        .collect();
    if args.iter().any(|a| a.eq_ignore_ascii_case("--quit")) {
        return Route::Quit;
    }
    if let Some(route) = args.iter().find_map(|a| parse_url(a)) {
        return route;
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case("--import-v1")) {
        return Route::ImportV1;
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case("--autostart")) {
        return Route::Autostart;
    }
    Route::Toggle
}

/// Route for one `commandeer:` URL, or `None` if it isn't one.
pub fn parse_url(url: &str) -> Option<Route> {
    let lower = url.get(..11).map(str::to_ascii_lowercase);
    if lower.as_deref() != Some("commandeer:") {
        return None;
    }
    let rest = &url[11..];
    let rest = rest.strip_prefix("//").unwrap_or(rest).trim_end_matches('/');
    let (action, arg) = rest.split_once('/').unwrap_or((rest, ""));
    Some(match action.to_ascii_lowercase().as_str() {
        "command" | "run" if !arg.is_empty() => Route::Navigate(percent_decode(arg)),
        "screenshot" => Route::Screenshot,
        // "open", a bare URI and unknown actions all surface the palette.
        _ => Route::Show,
    })
}

/// Minimal RFC 3986 percent-decoder; invalid escapes are kept verbatim.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_uri_is_a_navigation_request() {
        assert_eq!(
            parse_url("commandeer://command/settings%3Aopen"),
            Some(Route::Navigate("settings:open".into()))
        );
        assert_eq!(
            parse_url("commandeer://run/system%3Ashutdown/"),
            Some(Route::Navigate("system:shutdown".into()))
        );
        assert_eq!(
            parse_url("commandeer://command/builtin:settings"),
            Some(Route::Navigate("builtin:settings".into()))
        );
        // Ids may contain slashes (script paths).
        assert_eq!(
            parse_url("commandeer://command/script:tools/backup.ps1"),
            Some(Route::Navigate("script:tools/backup.ps1".into()))
        );
    }

    #[test]
    fn screenshot_and_palette_routes_remain_distinct() {
        assert_eq!(parse_url("commandeer://screenshot"), Some(Route::Screenshot));
        assert_eq!(parse_url("commandeer://screenshot/"), Some(Route::Screenshot));
        assert_eq!(parse_url("commandeer://open"), Some(Route::Show));
        assert_eq!(parse_url("commandeer://command"), Some(Route::Show));
        assert_eq!(parse_url("commandeer://"), Some(Route::Show));
        assert_eq!(parse_url("commandeer:open"), Some(Route::Show));
        assert_eq!(parse_url("COMMANDEER://Screenshot"), Some(Route::Screenshot));
        assert_eq!(parse_url("https://example.com"), None);
        assert_eq!(parse_url("cmd"), None);
    }

    #[test]
    fn args() {
        let none: [&str; 0] = [];
        assert_eq!(parse_args(&none), Route::Toggle);
        assert_eq!(parse_args(&["  "]), Route::Toggle);
        assert_eq!(parse_args(&["--quit"]), Route::Quit);
        assert_eq!(parse_args(&["commandeer://open", "--QUIT"]), Route::Quit);
        assert_eq!(parse_args(&["--autostart"]), Route::Autostart);
        assert_eq!(parse_args(&["commandeer://screenshot"]), Route::Screenshot);
        assert_eq!(
            parse_args(&["--foo", "commandeer://command/a%2Fb"]),
            Route::Navigate("a/b".into())
        );
        assert_eq!(parse_args(&["--unknown"]), Route::Toggle);
        assert_eq!(parse_args(&["--import-v1"]), Route::ImportV1);
        assert_eq!(parse_args(&["--IMPORT-V1", "--autostart"]), Route::ImportV1);
        assert_eq!(parse_args(&["--import-v1", "--quit"]), Route::Quit);
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%3Ab"), "a:b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%E2%9C%93"), "\u{2713}");
    }
}
