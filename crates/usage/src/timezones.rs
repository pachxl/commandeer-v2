//! Time zone conversion — port of v1 `src/lib/timezones.ts` onto the Windows
//! time-zone database (`EnumDynamicTimeZoneInformation`,
//! `SystemTimeToTzSpecificLocalTimeEx`, `TzSpecificLocalTimeToSystemTimeEx`),
//! so DST follows the OS's rules.
//!
//! Grammar: `[now | time] [source-zone] (to | in | ->) <target-zone>`
//!   "4pm bst to est"       → 4:00 PM London time, shown in Eastern time
//!   "16:30 to tokyo"       → 16:30 in the LOCAL zone, shown in Tokyo time
//!   "14:30 PST in Sydney"  → `in` works like `to`
//!   "pst to gmt" / "now in new york" → the current moment
//!
//! Zones resolve from common abbreviations and city names (v1's table, mapped
//! to Windows zone ids), any IANA id (via the table or Windows' ICU), or a
//! Windows zone id ("Tokyo Standard Time").

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use windows::core::{s, w};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Time::{
    EnumDynamicTimeZoneInformation, GetDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx,
    TzSpecificLocalTimeToSystemTimeEx, DYNAMIC_TIME_ZONE_INFORMATION,
};

use crate::time::{civil_from_days, days_from_civil};

/// A place: IANA id → Windows zone id plus display abbreviations
/// (standard, daylight; "" = derive "UTC+h" from the offset).
struct Place {
    iana: &'static str,
    win: &'static str,
    std: &'static str,
    dst: &'static str,
}

const fn p(iana: &'static str, win: &'static str, std: &'static str, dst: &'static str) -> Place {
    Place { iana, win, std, dst }
}

/// Every IANA zone v1's alias table points at (CLDR windowsZones mapping).
static PLACES: &[Place] = &[
    p("UTC", "UTC", "UTC", "UTC"),
    p("Europe/London", "GMT Standard Time", "GMT", "BST"),
    p("Europe/Dublin", "GMT Standard Time", "GMT", "IST"),
    p("Europe/Lisbon", "GMT Standard Time", "WET", "WEST"),
    p("Europe/Paris", "Romance Standard Time", "CET", "CEST"),
    p("Europe/Berlin", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Madrid", "Romance Standard Time", "CET", "CEST"),
    p("Europe/Rome", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Amsterdam", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Brussels", "Romance Standard Time", "CET", "CEST"),
    p("Europe/Zurich", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Vienna", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Prague", "Central Europe Standard Time", "CET", "CEST"),
    p("Europe/Warsaw", "Central European Standard Time", "CET", "CEST"),
    p("Europe/Stockholm", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Oslo", "W. Europe Standard Time", "CET", "CEST"),
    p("Europe/Copenhagen", "Romance Standard Time", "CET", "CEST"),
    p("Europe/Helsinki", "FLE Standard Time", "EET", "EEST"),
    p("Europe/Athens", "GTB Standard Time", "EET", "EEST"),
    p("Europe/Budapest", "Central Europe Standard Time", "CET", "CEST"),
    p("Europe/Moscow", "Russian Standard Time", "MSK", "MSK"),
    p("Europe/Istanbul", "Turkey Standard Time", "TRT", "TRT"),
    p("Europe/Kyiv", "FLE Standard Time", "EET", "EEST"),
    p("America/New_York", "Eastern Standard Time", "EST", "EDT"),
    p("America/Toronto", "Eastern Standard Time", "EST", "EDT"),
    p("America/Chicago", "Central Standard Time", "CST", "CDT"),
    p("America/Denver", "Mountain Standard Time", "MST", "MDT"),
    p("America/Phoenix", "US Mountain Standard Time", "MST", "MST"),
    p("America/Los_Angeles", "Pacific Standard Time", "PST", "PDT"),
    p("America/Vancouver", "Pacific Standard Time", "PST", "PDT"),
    p("America/Anchorage", "Alaskan Standard Time", "AKST", "AKDT"),
    p("Pacific/Honolulu", "Hawaiian Standard Time", "HST", "HST"),
    p("America/Halifax", "Atlantic Standard Time", "AST", "ADT"),
    p("America/St_Johns", "Newfoundland Standard Time", "NST", "NDT"),
    p("America/Mexico_City", "Central Standard Time (Mexico)", "CST", "CDT"),
    p("America/Sao_Paulo", "E. South America Standard Time", "BRT", "BRST"),
    p(
        "America/Argentina/Buenos_Aires",
        "Argentina Standard Time",
        "ART",
        "ART",
    ),
    p("America/Santiago", "Pacific SA Standard Time", "CLT", "CLST"),
    p("America/Bogota", "SA Pacific Standard Time", "COT", "COT"),
    p("America/Lima", "SA Pacific Standard Time", "PET", "PET"),
    p("Africa/Cairo", "Egypt Standard Time", "EET", "EEST"),
    p("Africa/Lagos", "W. Central Africa Standard Time", "WAT", "WAT"),
    p("Africa/Harare", "South Africa Standard Time", "CAT", "CAT"),
    p("Africa/Johannesburg", "South Africa Standard Time", "SAST", "SAST"),
    p("Africa/Nairobi", "E. Africa Standard Time", "EAT", "EAT"),
    p("Asia/Dubai", "Arabian Standard Time", "GST", "GST"),
    p("Asia/Riyadh", "Arab Standard Time", "AST", "AST"),
    p("Asia/Jerusalem", "Israel Standard Time", "IST", "IDT"),
    p("Asia/Tehran", "Iran Standard Time", "IRST", "IRDT"),
    p("Asia/Karachi", "Pakistan Standard Time", "PKT", "PKT"),
    p("Asia/Kolkata", "India Standard Time", "IST", "IST"),
    p("Asia/Dhaka", "Bangladesh Standard Time", "BDT", "BDT"),
    p("Asia/Bangkok", "SE Asia Standard Time", "ICT", "ICT"),
    p("Asia/Jakarta", "SE Asia Standard Time", "WIB", "WIB"),
    p("Asia/Singapore", "Singapore Standard Time", "SGT", "SGT"),
    p("Asia/Kuala_Lumpur", "Singapore Standard Time", "MYT", "MYT"),
    p("Asia/Hong_Kong", "China Standard Time", "HKT", "HKT"),
    p("Asia/Manila", "Singapore Standard Time", "PHT", "PHT"),
    p("Asia/Shanghai", "China Standard Time", "CST", "CST"),
    p("Asia/Taipei", "Taipei Standard Time", "CST", "CST"),
    p("Asia/Tokyo", "Tokyo Standard Time", "JST", "JST"),
    p("Asia/Seoul", "Korea Standard Time", "KST", "KST"),
    p("Australia/Perth", "W. Australia Standard Time", "AWST", "AWST"),
    p("Australia/Adelaide", "Cen. Australia Standard Time", "ACST", "ACDT"),
    p("Australia/Brisbane", "E. Australia Standard Time", "AEST", "AEST"),
    p("Australia/Sydney", "AUS Eastern Standard Time", "AEST", "AEDT"),
    p("Australia/Melbourne", "AUS Eastern Standard Time", "AEST", "AEDT"),
    p("Pacific/Auckland", "New Zealand Standard Time", "NZST", "NZDT"),
];

/// v1's abbreviation/city table (spaces, `_` and `-` stripped before lookup).
/// Ambiguous abbreviations pick the most common reading (IST = India,
/// CST = US Central, AST = Atlantic).
static ALIASES: &[(&str, &str)] = &[
    // UTC & Europe
    ("utc", "UTC"),
    ("gmt", "UTC"),
    ("z", "UTC"),
    ("zulu", "UTC"),
    ("bst", "Europe/London"),
    ("wet", "Europe/Lisbon"),
    ("west", "Europe/Lisbon"),
    ("cet", "Europe/Paris"),
    ("cest", "Europe/Paris"),
    ("eet", "Europe/Athens"),
    ("eest", "Europe/Athens"),
    ("msk", "Europe/Moscow"),
    ("trt", "Europe/Istanbul"),
    // North America
    ("est", "America/New_York"),
    ("edt", "America/New_York"),
    ("et", "America/New_York"),
    ("cst", "America/Chicago"),
    ("cdt", "America/Chicago"),
    ("ct", "America/Chicago"),
    ("mst", "America/Denver"),
    ("mdt", "America/Denver"),
    ("mt", "America/Denver"),
    ("pst", "America/Los_Angeles"),
    ("pdt", "America/Los_Angeles"),
    ("pt", "America/Los_Angeles"),
    ("akst", "America/Anchorage"),
    ("akdt", "America/Anchorage"),
    ("hst", "Pacific/Honolulu"),
    ("ast", "America/Halifax"),
    ("nst", "America/St_Johns"),
    // South America
    ("brt", "America/Sao_Paulo"),
    ("art", "America/Argentina/Buenos_Aires"),
    ("clt", "America/Santiago"),
    ("cot", "America/Bogota"),
    ("pet", "America/Lima"),
    // Africa & Middle East
    ("sast", "Africa/Johannesburg"),
    ("wat", "Africa/Lagos"),
    ("cat", "Africa/Harare"),
    ("eat", "Africa/Nairobi"),
    ("gst", "Asia/Dubai"),
    ("idt", "Asia/Jerusalem"),
    // Asia
    ("ist", "Asia/Kolkata"),
    ("pkt", "Asia/Karachi"),
    ("bdt", "Asia/Dhaka"),
    ("ict", "Asia/Bangkok"),
    ("wib", "Asia/Jakarta"),
    ("sgt", "Asia/Singapore"),
    ("myt", "Asia/Kuala_Lumpur"),
    ("hkt", "Asia/Hong_Kong"),
    ("pht", "Asia/Manila"),
    ("jst", "Asia/Tokyo"),
    ("kst", "Asia/Seoul"),
    // Oceania
    ("awst", "Australia/Perth"),
    ("acst", "Australia/Adelaide"),
    ("acdt", "Australia/Adelaide"),
    ("aest", "Australia/Sydney"),
    ("aedt", "Australia/Sydney"),
    ("nzst", "Pacific/Auckland"),
    ("nzdt", "Pacific/Auckland"),
    // Cities
    ("london", "Europe/London"),
    ("dublin", "Europe/Dublin"),
    ("lisbon", "Europe/Lisbon"),
    ("paris", "Europe/Paris"),
    ("berlin", "Europe/Berlin"),
    ("madrid", "Europe/Madrid"),
    ("rome", "Europe/Rome"),
    ("amsterdam", "Europe/Amsterdam"),
    ("brussels", "Europe/Brussels"),
    ("zurich", "Europe/Zurich"),
    ("vienna", "Europe/Vienna"),
    ("prague", "Europe/Prague"),
    ("warsaw", "Europe/Warsaw"),
    ("stockholm", "Europe/Stockholm"),
    ("oslo", "Europe/Oslo"),
    ("copenhagen", "Europe/Copenhagen"),
    ("helsinki", "Europe/Helsinki"),
    ("athens", "Europe/Athens"),
    ("budapest", "Europe/Budapest"),
    ("moscow", "Europe/Moscow"),
    ("istanbul", "Europe/Istanbul"),
    ("kyiv", "Europe/Kyiv"),
    ("kiev", "Europe/Kyiv"),
    ("newyork", "America/New_York"),
    ("nyc", "America/New_York"),
    ("boston", "America/New_York"),
    ("miami", "America/New_York"),
    ("toronto", "America/Toronto"),
    ("montreal", "America/Toronto"),
    ("chicago", "America/Chicago"),
    ("dallas", "America/Chicago"),
    ("houston", "America/Chicago"),
    ("denver", "America/Denver"),
    ("phoenix", "America/Phoenix"),
    ("losangeles", "America/Los_Angeles"),
    ("la", "America/Los_Angeles"),
    ("seattle", "America/Los_Angeles"),
    ("sanfrancisco", "America/Los_Angeles"),
    ("sf", "America/Los_Angeles"),
    ("vancouver", "America/Vancouver"),
    ("anchorage", "America/Anchorage"),
    ("honolulu", "Pacific/Honolulu"),
    ("mexicocity", "America/Mexico_City"),
    ("saopaulo", "America/Sao_Paulo"),
    ("buenosaires", "America/Argentina/Buenos_Aires"),
    ("santiago", "America/Santiago"),
    ("bogota", "America/Bogota"),
    ("lima", "America/Lima"),
    ("cairo", "Africa/Cairo"),
    ("lagos", "Africa/Lagos"),
    ("nairobi", "Africa/Nairobi"),
    ("johannesburg", "Africa/Johannesburg"),
    ("capetown", "Africa/Johannesburg"),
    ("dubai", "Asia/Dubai"),
    ("riyadh", "Asia/Riyadh"),
    ("telaviv", "Asia/Jerusalem"),
    ("jerusalem", "Asia/Jerusalem"),
    ("tehran", "Asia/Tehran"),
    ("karachi", "Asia/Karachi"),
    ("delhi", "Asia/Kolkata"),
    ("mumbai", "Asia/Kolkata"),
    ("kolkata", "Asia/Kolkata"),
    ("bangalore", "Asia/Kolkata"),
    ("dhaka", "Asia/Dhaka"),
    ("bangkok", "Asia/Bangkok"),
    ("jakarta", "Asia/Jakarta"),
    ("singapore", "Asia/Singapore"),
    ("kualalumpur", "Asia/Kuala_Lumpur"),
    ("hongkong", "Asia/Hong_Kong"),
    ("manila", "Asia/Manila"),
    ("beijing", "Asia/Shanghai"),
    ("shanghai", "Asia/Shanghai"),
    ("taipei", "Asia/Taipei"),
    ("tokyo", "Asia/Tokyo"),
    ("osaka", "Asia/Tokyo"),
    ("seoul", "Asia/Seoul"),
    ("perth", "Australia/Perth"),
    ("adelaide", "Australia/Adelaide"),
    ("brisbane", "Australia/Brisbane"),
    ("sydney", "Australia/Sydney"),
    ("melbourne", "Australia/Melbourne"),
    ("auckland", "Pacific/Auckland"),
    ("wellington", "Pacific/Auckland"),
];

// ---------------------------------------------------------------------------
// Windows zone data (enumerated once, then cached)
// ---------------------------------------------------------------------------

/// Windows zones keyed by lowercase key name with spaces removed.
fn zone_table() -> &'static HashMap<String, DYNAMIC_TIME_ZONE_INFORMATION> {
    static TABLE: OnceLock<HashMap<String, DYNAMIC_TIME_ZONE_INFORMATION>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = HashMap::new();
        for index in 0.. {
            let mut dtzi = DYNAMIC_TIME_ZONE_INFORMATION::default();
            if unsafe { EnumDynamicTimeZoneInformation(index, &mut dtzi) } != 0 {
                break;
            }
            map.insert(squash(&wide_to_string(&dtzi.TimeZoneKeyName)), dtzi);
        }
        map
    })
}

/// Enumerate and cache the Windows zone table (call on a worker thread so the
/// first UI-thread preview is cheap).
pub fn warm() {
    let _ = zone_table();
}

fn wide_to_string(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// Lowercase, without spaces, `_` and `-` (v1's lookup normalisation).
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// A resolved zone: Windows rules plus display abbreviations.
#[derive(Clone)]
pub struct Zone {
    tz: DYNAMIC_TIME_ZONE_INFORMATION,
    std_abbr: &'static str,
    dst_abbr: &'static str,
}

fn zone_for_win(win: &str, std_abbr: &'static str, dst_abbr: &'static str) -> Option<Zone> {
    let tz = *zone_table().get(&squash(win))?;
    Some(Zone { tz, std_abbr, dst_abbr })
}

/// Abbreviations for a Windows zone id that has no specific place (first place using it).
fn zone_for_win_default(win: &str) -> Option<Zone> {
    let place = PLACES.iter().find(|p| p.win.eq_ignore_ascii_case(win));
    zone_for_win(win, place.map_or("", |p| p.std), place.map_or("", |p| p.dst))
}

fn place_zone(iana: &str) -> Option<Zone> {
    let place = PLACES.iter().find(|p| p.iana.eq_ignore_ascii_case(iana))?;
    zone_for_win(place.win, place.std, place.dst)
}

/// IANA id → Windows id through Windows' bundled ICU (`icu.dll`, Windows 10
/// 1903+). Loaded dynamically so a missing ICU only disables this fallback.
fn icu_windows_id(iana: &str) -> Option<String> {
    type UcalGetWindowsTimeZoneId = unsafe extern "C" fn(*const u16, i32, *mut u16, i32, *mut i32) -> i32;
    static FUNC: OnceLock<Option<UcalGetWindowsTimeZoneId>> = OnceLock::new();
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let func = (*FUNC.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("icu.dll")).ok()?;
        let proc = GetProcAddress(lib, s!("ucal_getWindowsTimeZoneID"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            UcalGetWindowsTimeZoneId,
        >(proc))
    }))?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok()?.get(iana) {
        return hit.clone();
    }
    let id: Vec<u16> = iana.encode_utf16().collect();
    let mut out = [0u16; 128];
    let mut status = 0i32;
    let len = unsafe {
        func(
            id.as_ptr(),
            id.len() as i32,
            out.as_mut_ptr(),
            out.len() as i32,
            &mut status,
        )
    };
    let result = (status <= 0 && len > 0).then(|| String::from_utf16_lossy(&out[..len as usize]));
    cache.lock().ok()?.insert(iana.to_string(), result.clone());
    result
}

/// The machine's current zone.
pub fn local_zone() -> Option<Zone> {
    let mut dtzi = DYNAMIC_TIME_ZONE_INFORMATION::default();
    if unsafe { GetDynamicTimeZoneInformation(&mut dtzi) } == u32::MAX {
        return None;
    }
    let key = wide_to_string(&dtzi.TimeZoneKeyName);
    let place = PLACES.iter().find(|p| p.win.eq_ignore_ascii_case(&key));
    Some(Zone {
        tz: dtzi,
        std_abbr: place.map_or("", |p| p.std),
        dst_abbr: place.map_or("", |p| p.dst),
    })
}

/// Resolve free text ("bst", "new york", "america/new_york", "Tokyo Standard Time", "local").
pub fn resolve_zone(text: &str) -> Option<Zone> {
    let key = squash(text);
    if key.is_empty() {
        return None;
    }
    if key == "local" || key == "here" {
        return local_zone();
    }
    if let Some((_, iana)) = ALIASES.iter().find(|(k, _)| *k == key) {
        return place_zone(iana);
    }
    // IANA ids pass through (spaces allowed for underscores: "america/new york").
    let iana = text.split_whitespace().collect::<Vec<_>>().join("_");
    if iana.contains('/') {
        if let Some(zone) = place_zone(&iana) {
            return Some(zone);
        }
        let canonical = canonical_iana(&iana);
        return icu_windows_id(&canonical).and_then(|win| zone_for_win(&win, "", ""));
    }
    if zone_table().contains_key(&key) {
        let tz = zone_table()[&key];
        return zone_for_win_default(&wide_to_string(&tz.TimeZoneKeyName));
    }
    None
}

/// "america/new_york" → "America/New_York" (ICU ids are case-sensitive).
fn canonical_iana(s: &str) -> String {
    s.split('/')
        .map(|part| {
            part.split('_')
                .map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        Some(f) => f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join("_")
        })
        .collect::<Vec<_>>()
        .join("/")
}

// ---------------------------------------------------------------------------
// Conversions
// ---------------------------------------------------------------------------

/// A wall-clock minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wall {
    pub y: i64,
    pub mo: u32,
    pub d: u32,
    pub h: u32,
    pub mi: u32,
}

impl Wall {
    /// Seconds since the epoch if this wall time were UTC.
    fn as_utc_secs(&self) -> i64 {
        days_from_civil(self.y, self.mo, self.d) * 86_400 + self.h as i64 * 3600 + self.mi as i64 * 60
    }
    fn day_number(&self) -> i64 {
        days_from_civil(self.y, self.mo, self.d)
    }
}

fn to_systemtime(secs: i64) -> SYSTEMTIME {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDayOfWeek: (days + 4).rem_euclid(7) as u16,
        wDay: d as u16,
        wHour: (rem / 3600) as u16,
        wMinute: ((rem % 3600) / 60) as u16,
        wSecond: (rem % 60) as u16,
        wMilliseconds: 0,
    }
}

fn from_systemtime(st: &SYSTEMTIME) -> Wall {
    Wall {
        y: st.wYear as i64,
        mo: st.wMonth as u32,
        d: st.wDay as u32,
        h: st.wHour as u32,
        mi: st.wMinute as u32,
    }
}

/// Wall clock in `zone` at the instant `secs` (Unix seconds).
pub fn utc_to_wall(zone: &Zone, secs: i64) -> Option<Wall> {
    let utc = to_systemtime(secs);
    let mut local = SYSTEMTIME::default();
    unsafe { SystemTimeToTzSpecificLocalTimeEx(Some(&zone.tz), &utc, &mut local) }.ok()?;
    Some(from_systemtime(&local))
}

/// Instant (Unix seconds) of a wall-clock time in `zone`.
pub fn wall_to_utc(zone: &Zone, wall: Wall) -> Option<i64> {
    let local = to_systemtime(wall.as_utc_secs());
    let mut utc = SYSTEMTIME::default();
    unsafe { TzSpecificLocalTimeToSystemTimeEx(Some(&zone.tz), &local, &mut utc) }.ok()?;
    Some(from_systemtime(&utc).as_utc_secs())
}

fn offset_label(minutes: i64) -> String {
    if minutes == 0 {
        return "UTC".into();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let (h, m) = (minutes.abs() / 60, minutes.abs() % 60);
    if m == 0 {
        format!("UTC{sign}{h}")
    } else {
        format!("UTC{sign}{h}:{m:02}")
    }
}

/// Abbreviation in force at `secs` ("BST" / "GMT"), or "UTC+5:45" when unknown.
fn abbreviation(zone: &Zone, secs: i64, wall: &Wall) -> String {
    let offset = (wall.as_utc_secs() - secs.div_euclid(60) * 60) / 60;
    let standard = -(zone.tz.Bias as i64 + zone.tz.StandardBias as i64);
    let abbr = if offset == standard {
        zone.std_abbr
    } else {
        zone.dst_abbr
    };
    if abbr.is_empty() || (offset != standard && zone.dst_abbr == zone.std_abbr) {
        offset_label(offset)
    } else {
        abbr.to_string()
    }
}

/// "4:00 PM BST".
fn format_in_zone(zone: &Zone, secs: i64) -> Option<(String, Wall)> {
    let wall = utc_to_wall(zone, secs)?;
    let (h12, ampm) = match wall.h {
        0 => (12, "AM"),
        1..=11 => (wall.h, "AM"),
        12 => (12, "PM"),
        h => (h - 12, "PM"),
    };
    Some((
        format!("{h12}:{:02} {ampm} {}", wall.mi, abbreviation(zone, secs, &wall)),
        wall,
    ))
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse a leading time out of `tokens`, consuming 1–2 tokens.
/// Accepts 4pm / 4:30pm / 16:00 / "4 pm" / noon / midnight.
fn parse_time(tokens: &[&str]) -> Option<(u32, u32, usize)> {
    let first = *tokens.first()?;
    match first {
        "noon" => return Some((12, 0, 1)),
        "midnight" => return Some((0, 0, 1)),
        _ => {}
    }
    let (body, mut meridiem) = if let Some(b) = first.strip_suffix("am") {
        (b, Some("am"))
    } else if let Some(b) = first.strip_suffix("pm") {
        (b, Some("pm"))
    } else {
        (first, None)
    };
    let (hs, ms) = match body.split_once(':') {
        Some((h, m)) => (h, Some(m)),
        None => (body, None),
    };
    let digits =
        |s: &str, min: usize, max: usize| (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(hs, 1, 2) || ms.is_some_and(|m| !digits(m, 2, 2)) {
        return None;
    }
    let mut h: u32 = hs.parse().ok()?;
    let mi: u32 = ms.map_or(Some(0), |m| m.parse().ok())?;
    let mut consumed = 1;
    if meridiem.is_none() {
        if let Some(&next @ ("am" | "pm")) = tokens.get(1) {
            meridiem = Some(next);
            consumed = 2;
        }
    }
    if mi > 59 {
        return None;
    }
    match meridiem {
        Some(m) => {
            if !(1..=12).contains(&h) {
                return None;
            }
            if m == "pm" && h != 12 {
                h += 12;
            }
            if m == "am" && h == 12 {
                h = 0;
            }
        }
        // Bare "4 bst to est" reads as 4:00; 24h forms like 16:00 land here too.
        None if h > 23 => return None,
        None => {}
    }
    Some((h, mi, consumed))
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimeResult {
    /// Converted time in the target zone, e.g. "11:00 AM EST".
    pub label: String,
    /// "4:00 PM BST → 11:00 AM EST (next day)".
    pub sublabel: String,
    /// Text copied on Enter.
    pub copy: String,
}

/// Convert at the current moment. `None` when the input doesn't parse.
pub fn try_time_conversion(input: &str) -> Option<TimeResult> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    convert_at(input, now)
}

/// [`try_time_conversion`] with an explicit "now" (Unix seconds).
pub fn convert_at(input: &str, now: i64) -> Option<TimeResult> {
    let normalized = input.trim().to_lowercase().replace('→', " to ").replace("->", " to ");
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    let sep = tokens
        .iter()
        .rposition(|t| *t == "to")
        .or_else(|| tokens.iter().rposition(|t| *t == "in"))?;
    if sep + 1 >= tokens.len() {
        return None;
    }
    let target = resolve_zone(&tokens[sep + 1..].join(" "))?;

    let mut left = &tokens[..sep];
    while let Some("at" | "now" | "time") = left.first().copied() {
        left = &left[1..];
    }
    let time = parse_time(left);
    let mut rest = time.map_or(left, |(_, _, n)| &left[n..]);
    while let Some("in" | "at") = rest.first().copied() {
        rest = &rest[1..];
    }
    let source = if rest.is_empty() {
        local_zone()?
    } else {
        resolve_zone(&rest.join(" "))?
    };

    let now = now.div_euclid(60) * 60;
    let instant = match time {
        Some((h, mi, _)) => {
            // "Today" in the source zone at the given wall time.
            let today = utc_to_wall(&source, now)?;
            wall_to_utc(&source, Wall { h, mi, ..today })?
        }
        None => now,
    };

    let (source_text, source_wall) = format_in_zone(&source, instant)?;
    let (target_text, target_wall) = format_in_zone(&target, instant)?;
    let suffix = match target_wall.day_number() - source_wall.day_number() {
        d if d > 0 => " (next day)",
        d if d < 0 => " (previous day)",
        _ => "",
    };
    Some(TimeResult {
        label: target_text.clone(),
        sublabel: format!("{source_text} → {target_text}{suffix}"),
        copy: target_text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_rfc3339_ms;

    fn at(iso: &str) -> i64 {
        parse_rfc3339_ms(iso).unwrap() / 1000
    }

    #[test]
    fn every_place_maps_to_a_windows_zone() {
        for place in PLACES {
            assert!(
                zone_for_win(place.win, "", "").is_some(),
                "{} → {}",
                place.iana,
                place.win
            );
        }
        for (alias, iana) in ALIASES {
            assert!(place_zone(iana).is_some(), "{alias} → {iana}");
        }
    }

    #[test]
    fn dst_gap_between_europe_and_us() {
        // 20 Mar 2026: the US is on daylight time (since 8 Mar), London is not (until 29 Mar).
        let r = convert_at("12:00 london to new york", at("2026-03-20T10:00:00Z")).unwrap();
        assert_eq!(r.label, "8:00 AM EDT");
        assert_eq!(r.sublabel, "12:00 PM GMT → 8:00 AM EDT");
        // 1 Apr 2026: both on daylight time.
        let r = convert_at("12:00 london to new york", at("2026-04-01T10:00:00Z")).unwrap();
        assert_eq!(r.sublabel, "12:00 PM BST → 7:00 AM EDT");
        // January: both standard.
        let r = convert_at("12:00 london to new york", at("2026-01-15T10:00:00Z")).unwrap();
        assert_eq!(r.sublabel, "12:00 PM GMT → 7:00 AM EST");
    }

    #[test]
    fn day_rollover_and_southern_hemisphere_dst() {
        let r = convert_at("3pm london to tokyo", at("2026-07-01T10:00:00Z")).unwrap();
        assert_eq!(r.sublabel, "3:00 PM BST → 11:00 PM JST");
        let r = convert_at("3pm london to tokyo", at("2026-01-15T10:00:00Z")).unwrap();
        assert_eq!(r.sublabel, "3:00 PM GMT → 12:00 AM JST (next day)");
        // Sydney is on daylight time in January.
        let r = convert_at("14:30 PST in Sydney", at("2026-01-15T10:00:00Z")).unwrap();
        assert_eq!(r.sublabel, "2:30 PM PST → 9:30 AM AEDT (next day)");
        let r = convert_at("9am sydney to la", at("2026-07-15T10:00:00Z")).unwrap();
        assert_eq!(r.sublabel, "9:00 AM AEST → 4:00 PM PDT (previous day)");
    }

    #[test]
    fn now_and_zone_only_forms() {
        let now = at("2026-07-01T16:05:30Z");
        assert_eq!(convert_at("now in new york", now).unwrap().label, "12:05 PM EDT");
        let r = convert_at("pst to gmt", now).unwrap();
        assert_eq!(r.sublabel, "9:05 AM PDT → 4:05 PM UTC");
        assert_eq!(convert_at("to tokyo", now).unwrap().label, "1:05 AM JST");
        assert!(convert_at("16:30 to tokyo", now).is_some(), "local source zone");
    }

    #[test]
    fn time_formats() {
        let now = at("2026-01-15T10:00:00Z");
        assert_eq!(
            convert_at("4 pm bst to est", now).unwrap().sublabel,
            "4:00 PM GMT → 11:00 AM EST"
        );
        assert_eq!(convert_at("noon utc to ist", now).unwrap().label, "5:30 PM IST");
        assert_eq!(convert_at("midnight utc to utc", now).unwrap().label, "12:00 AM UTC");
        assert_eq!(convert_at("12am utc -> jst", now).unwrap().label, "9:00 AM JST");
        assert_eq!(convert_at("4:30pm UTC → CET", now).unwrap().label, "5:30 PM CET");
        assert_eq!(
            convert_at("at 3pm in paris to london", now).unwrap().label,
            "2:00 PM GMT"
        );
        assert_eq!(
            convert_at("12:00 utc to america/new york", now).unwrap().label,
            "7:00 AM EST"
        );
        assert_eq!(
            convert_at("12:00 utc to tokyo standard time", now).unwrap().label,
            "9:00 PM JST"
        );
    }

    #[test]
    fn icu_iana_fallback() {
        // Not in the alias table; resolved via Windows' ICU when available.
        if icu_windows_id("Asia/Kathmandu").is_some() {
            let r = convert_at("12:00 utc to asia/kathmandu", at("2026-01-15T10:00:00Z")).unwrap();
            assert_eq!(r.label, "5:45 PM UTC+5:45");
        }
    }

    #[test]
    fn rejects_non_conversions() {
        let now = at("2026-01-15T10:00:00Z");
        for q in [
            "hello",
            "tokyo",
            "4pm to",
            "4pm to nowhere",
            "25:00 utc to est",
            "13pm utc to est",
            "4:7 utc to est",
        ] {
            assert!(convert_at(q, now).is_none(), "{q}");
        }
    }

    #[test]
    fn preview_is_cheap_once_warm() {
        warm();
        let start = std::time::Instant::now();
        for _ in 0..200 {
            let _ = try_time_conversion("3pm london to tokyo");
        }
        let per_call = start.elapsed() / 200;
        assert!(
            per_call < std::time::Duration::from_millis(2),
            "{per_call:?} per preview"
        );
    }
}
