//! A client's requests read by hand, as the TS reads them (`api-routes.ts` `parseJobRequest`, `parseListRequest`;
//! `api.ts` `parseIsoTime`): the same checks in the same order, the same texts, and JavaScript's view of the values
//! (a field set to `null` is not one left out, numbers are doubles, lengths count UTF-16 units, Node's
//! `path.isAbsolute`). serde is never the judge: it would take requests the TS refuses (a `postsOnly` it doesn't
//! know would start a whole profile's backup) and refuse others with its own words.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

use crate::bridge::{is_http_url, js_len};
use crate::instagram::json::Json;
use crate::instagram::options::{JobOptions, ProfileSaveOptions, TAGGED_AVAILABLE};
use crate::instagram::post_list::{iso_text_ms, iso_time_ms};
use crate::instagram::profile_list::{DEFAULT_LIST_WAIT, ListWait, list_names_json, wait_problem};
use crate::jobs::model::JobRequest;
use crate::jobs::profile_lists::ListStart;

/// A list request as the app starts it: names as `listNames` gives them, every option and the wait filled in (TS
/// `ParsedListRequest`, which has the fields of the list's start).
pub type ParsedListRequest = ListStart;

/// A list's options when the request leaves them out: unlike a single profile job, highlights are on.
pub const LIST_OPTION_DEFAULTS: ProfileSaveOptions = ProfileSaveOptions {
    posts: true,
    highlights: true,
    tagged: false,
    photos: true,
    videos: true,
};

const LIST_NAME: &str = "API list";

// --- times ---

// `[0-9]`, not `\d`: Rust's `\d` takes every script's digits, JavaScript's only ASCII ones
static ISO_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})$").expect("iso date regex"));
static ISO_DATE_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]{1,9}))?)?(Z|([+-])([0-9]{2}):([0-9]{2}))$",
    )
    .expect("iso date time regex")
});

/// Reads an ISO 8601 time and returns it as `toISOString()` text, or None for anything else. Accepts `YYYY-MM-DD`
/// (UTC midnight) and `YYYY-MM-DDTHH:MM[:SS[.fraction]]` with a required `Z` or `±HH:MM`; the calendar date must
/// exist (no roll-over from 2026-02-30). A fraction past ms is cut, as V8 cuts it.
pub fn parse_iso_time(s: &str) -> Option<String> {
    iso_time_ms(parse_iso_time_ms(s)?)
}

/// As [`parse_iso_time`], the time in ms; None for what it refuses, and for a time no JS date holds.
pub fn parse_iso_time_ms(s: &str) -> Option<i64> {
    let ms = read_iso_time(s)?;
    iso_time_ms(ms).map(|_| ms)
}

/// A post list's `since` in Unix seconds, as the TS `Math.floor(Date.parse(since) / 1000)`. `since` is the text
/// [`parse_iso_time`] kept, which writes a year past 9999 or before 0 in six digits (`+010000`, `-000001`): those it
/// doesn't read itself, JS does. None for a text JS doesn't read as a time.
pub fn since_seconds(since: &str) -> Option<i64> {
    parse_iso_time_ms(since)
        .or_else(|| iso_text_ms(since))
        .map(|ms| ms.div_euclid(1000))
}

/// The time in ms of a text [`parse_iso_time`] takes, unchecked against the range of JS dates.
fn read_iso_time(s: &str) -> Option<i64> {
    if let Some(d) = ISO_DATE.captures(s) {
        return date_ms(&d);
    }
    let t = ISO_DATE_TIME.captures(s)?;
    let number = |i: usize| {
        t.get(i)
            .map(|m| m.as_str().parse::<i64>().unwrap_or(i64::MAX))
    };
    let (hours, minutes, seconds) = (number(4)?, number(5)?, number(6).unwrap_or(0));
    if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    let offset = match t.get(9) {
        Some(sign) => {
            let (oh, om) = (number(10)?, number(11)?);
            if oh > 23 || om > 59 {
                return None;
            }
            let minutes = oh * 60 + om;
            if sign.as_str() == "-" {
                -minutes
            } else {
                minutes
            }
        }
        None => 0,
    };
    // the first three digits of the fraction, as ms
    let ms = t.get(7).map_or(0, |f| {
        let digits: String = f.as_str().chars().chain("00".chars()).take(3).collect();
        digits.parse::<i64>().unwrap_or(0)
    });
    let day = date_ms(&t)?;
    Some(day + hours * 3_600_000 + minutes * 60_000 + seconds * 1000 + ms - offset * 60_000)
}

/// UTC midnight of the date in groups 1 to 3, in ms; None when the calendar has no such day.
fn date_ms(c: &Captures) -> Option<i64> {
    let part = |i: usize| c.get(i)?.as_str().parse::<u32>().ok();
    let year = i32::try_from(part(1)?).ok()?;
    let date = chrono::NaiveDate::from_ymd_opt(year, part(2)?, part(3)?)?;
    Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
}

// --- paths ---

/// Node's `path.isAbsolute` on this platform (win32 on Windows, posix elsewhere).
pub fn is_absolute_path(path: &str) -> bool {
    if cfg!(windows) {
        win32_is_absolute(path)
    } else {
        posix_is_absolute(path)
    }
}

/// Node's `path.win32.isAbsolute`: a leading `\` or `/`, or a drive letter, `:` and a separator. `\x` is absolute
/// here, unlike for [`std::path::Path::is_absolute`].
pub fn win32_is_absolute(path: &str) -> bool {
    let separator = |b: u8| b == b'/' || b == b'\\';
    match path.as_bytes() {
        [first, ..] if separator(*first) => true,
        [drive, b':', third, ..] => drive.is_ascii_alphabetic() && separator(*third),
        _ => false,
    }
}

/// Node's `path.posix.isAbsolute`: a leading `/`.
pub fn posix_is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

// --- values as JavaScript sees them ---

/// A string of `min..=max` UTF-16 units.
fn js_text(v: &Value, min: usize, max: usize) -> Option<&str> {
    let s = v.as_str()?;
    (min..=max).contains(&js_len(s)).then_some(s)
}

/// `typeof v === "number" && Number.isInteger(v) && v >= min && v <= max`: `1080.0` is a whole number.
fn js_whole(v: &Value, min: f64, max: f64) -> Option<f64> {
    let n = v.as_f64()?;
    (n.is_finite() && n.fract() == 0.0 && n >= min && n <= max).then_some(n)
}

/// A value as the instagram module's checks take it: numbers as doubles; anything else is no number.
fn as_json(v: Option<&Value>) -> Json {
    match v.and_then(Value::as_f64) {
        Some(n) => Json::Number(n),
        None => Json::Null,
    }
}

// --- job requests ---

const DIR_NOT_ABSOLUTE: &str = "dir must be an absolute path";

/// A job request from a client, or the name of the first field that is wrong (or what is wrong with its options).
pub fn parse_job_request(v: &Value) -> Result<JobRequest, String> {
    let o = v.as_object().ok_or("body")?;
    let url = o.get("url");
    if !is_http_url(url) {
        return Err("url".into());
    }
    let mut out = JobRequest::url(url.and_then(Value::as_str).unwrap_or_default());
    if let Some(dir) = o.get("dir") {
        let dir = dir
            .as_str()
            .filter(|d| is_absolute_path(d))
            .ok_or(DIR_NOT_ABSOLUTE)?;
        out.dir = Some(dir.to_string());
    }
    if let Some(name) = o.get("name") {
        out.name = Some(js_text(name, 1, 255).ok_or("name")?.to_string());
    }
    if let Some(options) = o.get("options") {
        out.options = Some(parse_options(options)?);
    }
    Ok(out)
}

/// The boolean options, in the order the TS checks them.
const BOOLEAN_OPTIONS: [(&str, BooleanOption); 9] = [
    ("highlights", |o| &mut o.highlights),
    ("highlightsOnly", |o| &mut o.highlights_only),
    ("allCollections", |o| &mut o.all_collections),
    ("audio", |o| &mut o.audio),
    ("postsOnly", |o| &mut o.posts_only),
    ("posts", |o| &mut o.posts),
    ("tagged", |o| &mut o.tagged),
    ("photos", |o| &mut o.photos),
    ("videos", |o| &mut o.videos),
];

/// Where a boolean option goes in the options.
type BooleanOption = fn(&mut JobOptions) -> &mut Option<bool>;

/// A list of `min..=max` strings of `text_min..=text_max` units each.
fn js_texts(
    v: &Value,
    min: usize,
    max: usize,
    text_min: usize,
    text_max: usize,
) -> Option<Vec<String>> {
    let items = v.as_array()?;
    if !(min..=max).contains(&items.len()) {
        return None;
    }
    items
        .iter()
        .map(|s| js_text(s, text_min, text_max).map(String::from))
        .collect()
}

fn parse_options(v: &Value) -> Result<JobOptions, &'static str> {
    let o = v.as_object().ok_or("options")?;
    let mut out = JobOptions::default();
    for (key, field) in BOOLEAN_OPTIONS {
        let Some(value) = o.get(key) else {
            continue;
        };
        *field(&mut out) = Some(value.as_bool().ok_or("options")?);
    }
    if let Some(v) = o.get("maxHeight") {
        out.max_height = Some(js_whole(v, 1.0, 100_000.0).ok_or("maxHeight")? as u32);
    }
    if let Some(v) = o.get("collections") {
        out.collections = Some(js_texts(v, 1, 50, 1, 200).ok_or("collections")?);
    }
    if let Some(v) = o.get("since") {
        let iso = v
            .as_str()
            .filter(|s| js_len(s) <= 100)
            .and_then(parse_iso_time);
        out.since = Some(iso.ok_or("since")?);
    }
    if let Some(v) = o.get("limit") {
        out.limit = Some(js_whole(v, 1.0, 100_000.0).ok_or("limit")? as u32);
    }
    if let Some(v) = o.get("known") {
        out.known = Some(js_texts(v, 0, 10_000, 1, 64).ok_or("known")?);
    }
    combination_problem(&out).map_or(Ok(out), Err)
}

/// Options that contradict each other or save nothing, in the TS order. As the TS writes them, some checks ask
/// whether an option was given and others whether it is on.
fn combination_problem(o: &JobOptions) -> Option<&'static str> {
    let on = |v: Option<bool>| v == Some(true);
    let posts_only = on(o.posts_only);
    if !posts_only && (o.since.is_some() || o.limit.is_some() || o.known.is_some()) {
        return Some("since, limit and known need postsOnly");
    }
    if posts_only
        && (on(o.highlights)
            || on(o.highlights_only)
            || o.collections.is_some()
            || on(o.all_collections))
    {
        return Some("postsOnly can't be combined with highlights or collections");
    }
    if posts_only
        && (o.posts.is_some() || o.tagged.is_some() || o.photos.is_some() || o.videos.is_some())
    {
        return Some("postsOnly can't be combined with posts, tagged, photos or videos");
    }
    if on(o.highlights_only) && o.posts.is_some() {
        return Some("highlightsOnly can't be combined with posts");
    }
    if on(o.tagged) && !TAGGED_AVAILABLE {
        return Some("tagged isn't available in this version");
    }
    if o.photos == Some(false) && o.videos == Some(false) {
        return Some("photos and videos can't both be off");
    }
    if o.posts == Some(false) && !on(o.highlights) && !on(o.tagged) && !on(o.highlights_only) {
        return Some("nothing to save: posts is off and neither highlights nor tagged is on");
    }
    if on(o.highlights) && on(o.highlights_only) {
        return Some("highlights and highlightsOnly can't both be set");
    }
    if o.collections.is_some() && on(o.all_collections) {
        return Some("collections and allCollections can't both be set");
    }
    None
}

// --- list requests ---

fn list_option<'a>(o: &'a mut ProfileSaveOptions, key: &str) -> Option<&'a mut bool> {
    match key {
        "posts" => Some(&mut o.posts),
        "highlights" => Some(&mut o.highlights),
        "tagged" => Some(&mut o.tagged),
        "photos" => Some(&mut o.photos),
        "videos" => Some(&mut o.videos),
        _ => None,
    }
}

/// A list request from a client, or why not: the name of the first field that is wrong, or the app's own message
/// for the profiles and the wait. Every option comes out a boolean, the ones not given at the list defaults.
pub fn parse_list_request(v: &Value) -> Result<ParsedListRequest, String> {
    let o = v.as_object().ok_or("body")?;
    let profiles = o
        .get("profiles")
        .filter(|p| p.is_array())
        .ok_or("profiles")?;
    let usernames = list_names_json(profiles)?;
    let mut options = LIST_OPTION_DEFAULTS;
    if let Some(given) = o.get("options") {
        for (key, value) in given.as_object().ok_or("options")? {
            let on = value.as_bool().ok_or("options")?;
            *list_option(&mut options, key).ok_or("options")? = on;
        }
    }
    let mut wait = DEFAULT_LIST_WAIT;
    if let Some(given) = o.get("wait") {
        // a wait that isn't an object is checked as `{}`
        let empty = Map::new();
        let given = given.as_object().unwrap_or(&empty);
        let (min, max) = (as_json(given.get("min")), as_json(given.get("max")));
        if let Some(problem) = wait_problem(&min, &max) {
            return Err(problem.into());
        }
        let minutes = |v: &Json| match v {
            // whole minutes from 0 to 1440 now
            Json::Number(n) => *n as u32,
            _ => 0,
        };
        wait = ListWait {
            min: minutes(&min),
            max: minutes(&max),
        };
    }
    let name = match o.get("name") {
        Some(name) => js_text(name, 1, 255).ok_or("name")?.to_string(),
        None => LIST_NAME.to_string(),
    };
    Ok(ListStart {
        name,
        usernames,
        options,
        wait,
    })
}
