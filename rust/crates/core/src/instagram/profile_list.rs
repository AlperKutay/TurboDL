//! Profile lists: the .txt of profiles a list backs up, its waits, and what its panel shows
//! (TS `profile-list.ts`); a list's names and the stored list's check (TS `profile-lists.ts` `listNames`,
//! `isProfileListView`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json::{Json, js_trim};
use super::options::{ProfileSaveOptions, profile_name};
use super::texts::not_a_profile;

/// Most profiles one list may hold.
pub const PROFILE_LIST_MAX: usize = 1000;
/// How long a list waits after Instagram asks to slow down.
pub const SLOW_DOWN_WAIT_MINUTES: u64 = 15;
/// The longest wait between a list's profiles, in minutes.
const WAIT_MAX_MINUTES: f64 = 1440.0;

/// The random wait between a list's profiles, in minutes. Whole minutes by its type: input from outside the app (the
/// API's JSON) must be checked with [`wait_problem`] on its JSON values before serde reads it into this: otherwise a
/// `1.5` or a `-1` is refused by serde as unreadable JSON instead of with the TS message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWait {
    pub min: u32,
    pub max: u32,
}

impl ListWait {
    /// None when the wait is fine, else why not (as [`wait_problem`]).
    pub fn problem(&self) -> Option<&'static str> {
        wait_problem(
            &Json::Number(self.min.into()),
            &Json::Number(self.max.into()),
        )
    }
}

pub const DEFAULT_LIST_WAIT: ListWait = ListWait { min: 2, max: 5 };

/// A line of a list that is neither a profile nor blank/comment, with its 1-based line number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidLine {
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedProfileList {
    pub usernames: Vec<String>,
    pub invalid: Vec<InvalidLine>,
    /// More than [`PROFILE_LIST_MAX`] distinct names (the names are still all returned).
    pub too_many: bool,
}

/// Reads a .txt of profile links, `@names` and names: one per line, `#` comments and blank lines skipped, repeats
/// dropped.
pub fn parse_profile_list(text: &str) -> ParsedProfileList {
    let mut usernames: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut invalid = Vec::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // split on /\r\n|\n|\r/
    for (i, raw) in text
        .split("\r\n")
        .flat_map(|part| part.split(['\n', '\r']))
        .enumerate()
    {
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(name) = profile_name(line) else {
            invalid.push(InvalidLine {
                line: i + 1,
                text: line.to_string(),
            });
            continue;
        };
        if seen.insert(name.clone()) {
            usernames.push(name);
        }
    }
    let too_many = usernames.len() > PROFILE_LIST_MAX;
    ParsedProfileList {
        usernames,
        invalid,
        too_many,
    }
}

/// None when the wait is fine, else why not. Takes any values: it checks untrusted input too.
pub fn wait_problem(min: &Json, max: &Json) -> Option<&'static str> {
    let whole = |v: &Json| match v {
        Json::Number(n) if n.is_finite() && n.trunc() == *n => Some(*n),
        _ => None,
    };
    if let (Some(min), Some(max)) = (whole(min), whole(max))
        && min >= 0.0
        && max <= WAIT_MAX_MINUTES
        && max >= min
    {
        return None;
    }
    Some("Waits are whole minutes from 0 to 1440, the most at least the least.")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ListRowState {
    Waiting,
    Running,
    Done,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileListRow {
    pub username: String,
    pub state: ListRowState,
    /// Skipped/failed: why; done: a warning when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Done: items the profile's backups have saved in all (`ProfileEntry.saved` from the Profiles index, read
    /// after the job; absent when the index has no entry, e.g. a highlights-only or tagged-only row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    /// Done: how many files this run fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ListState {
    Running,
    Waiting,
    SlowedDown,
    Stopped,
    SignedOut,
    RateLimited,
    Finished,
}

/// The running row's job progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListProgress {
    pub done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileListView {
    /// The .txt's file name (or "API list").
    pub name: String,
    pub rows: Vec<ProfileListRow>,
    /// Index of the row running, waiting to run, or to run next.
    pub index: usize,
    pub state: ListState,
    /// Epoch ms the next profile starts (waiting / slowedDown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<i64>,
    /// The state's message (slowedDown, rateLimited, signedOut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub options: ProfileSaveOptions,
    pub wait: ListWait,
    /// The running row's job progress, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<ListProgress>,
}

const NO_PROFILES: &str = "The list has no profiles.";
const NOT_A_NAME: &str = "The list holds something that isn't a profile's name.";
/// `PROFILE_LIST_MAX.toLocaleString("en-US")` in the TS.
const TOO_MANY: &str = "A list can hold at most 1,000 profiles.";

/// A list's profiles as [`profile_name`] gives them (lowercased, repeats dropped), or why they can't make a list.
pub fn list_names<S: AsRef<str>>(usernames: &[S]) -> Result<Vec<String>, String> {
    names_of(usernames.iter().map(|typed| Some(typed.as_ref())))
}

/// As [`list_names`], for names that come from outside the app (an API client): anything at all.
pub fn list_names_json(usernames: &Value) -> Result<Vec<String>, String> {
    let items = usernames.as_array().map(Vec::as_slice).unwrap_or_default();
    names_of(items.iter().map(Value::as_str))
}

/// The names, each checked in turn as they come (None: not a text at all), or why they can't make a list.
fn names_of<'a>(
    typed: impl ExactSizeIterator<Item = Option<&'a str>>,
) -> Result<Vec<String>, String> {
    if typed.len() == 0 {
        return Err(NO_PROFILES.into());
    }
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for typed in typed {
        let Some(typed) = typed else {
            return Err(NOT_A_NAME.into());
        };
        let Some(name) = profile_name(typed) else {
            return Err(not_a_profile(typed));
        };
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    if names.len() > PROFILE_LIST_MAX {
        return Err(TOO_MANY.into());
    }
    Ok(names)
}

// --- the stored list, read as JavaScript reads it ---

/// A number, as JavaScript holds it.
fn number(v: Option<&Value>) -> Option<f64> {
    v?.as_f64()
}

/// `Number.isInteger(v) && v >= 0`.
fn count(v: Option<&Value>) -> Option<u64> {
    number(v)
        .filter(|n| n.is_finite() && n.trunc() == *n && *n >= 0.0)
        .map(|n| n as u64)
}

/// A field that is absent (`undefined`), or is there and reads as `read` says; None when it is there and doesn't.
fn optional<T>(
    o: &Map<String, Value>,
    key: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match o.get(key) {
        None => Some(None),
        Some(v) => read(v).map(Some),
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn row_state(v: Option<&Value>) -> Option<ListRowState> {
    serde_json::from_value(v?.clone()).ok()
}

fn list_state(v: Option<&Value>) -> Option<ListState> {
    serde_json::from_value(v?.clone()).ok()
}

fn row_of(v: &Value) -> Option<ProfileListRow> {
    let o = v.as_object()?;
    let username = o.get("username")?.as_str()?;
    // as the app stores them: profile_name()'s own
    if profile_name(username).as_deref() != Some(username) {
        return None;
    }
    Some(ProfileListRow {
        username: username.to_string(),
        state: row_state(o.get("state"))?,
        note: optional(o, "note", text)?,
        files: optional(o, "files", |v| count(Some(v)))?,
        fetched: optional(o, "fetched", |v| count(Some(v)))?,
    })
}

fn options_of(v: Option<&Value>) -> Option<ProfileSaveOptions> {
    let o = v?.as_object()?;
    let flag = |key: &str| o.get(key)?.as_bool();
    Some(ProfileSaveOptions {
        posts: flag("posts")?,
        highlights: flag("highlights")?,
        tagged: flag("tagged")?,
        photos: flag("photos")?,
        videos: flag("videos")?,
    })
}

fn wait_of(v: Option<&Value>) -> Option<ListWait> {
    let o = v?.as_object()?;
    let js = |key: &str| number(o.get(key)).map_or(Json::Null, Json::Number);
    let (min, max) = (js("min"), js("max"));
    if wait_problem(&min, &max).is_some() {
        return None;
    }
    let (Json::Number(min), Json::Number(max)) = (min, max) else {
        return None;
    };
    Some(ListWait {
        min: min as u32,
        max: max as u32,
    })
}

/// Read as whole counts, rounded: a list loaded drops its progress anyway.
fn progress_of(v: &Value) -> Option<ListProgress> {
    let o = v.as_object()?;
    let done = number(o.get("done"))?;
    let total = optional(o, "total", |v| v.as_f64())?;
    let whole = |n: f64| n.max(0.0).round() as u64;
    Some(ListProgress {
        done: whole(done),
        total: total.map(whole),
        note: optional(o, "note", text)?,
    })
}

/// A stored list, when it has a list's shape (the file may be old, edited by hand or broken), read leniently as the
/// TS reads it: whole numbers written with a fraction (`1.0`), fields it doesn't know. A `nextAt` with a fraction is
/// rounded up, so the wait never ends before it.
pub fn profile_list_from_json(v: &Value) -> Option<ProfileListView> {
    let o = v.as_object()?;
    let name = o.get("name")?.as_str()?.to_string();
    let rows = o.get("rows")?.as_array()?;
    if rows.is_empty() || rows.len() > PROFILE_LIST_MAX {
        return None;
    }
    let rows = rows.iter().map(row_of).collect::<Option<Vec<_>>>()?;
    let index = usize::try_from(count(o.get("index"))?).ok()?;
    if index > rows.len() {
        return None;
    }
    Some(ProfileListView {
        name,
        rows,
        index,
        state: list_state(o.get("state"))?,
        next_at: optional(o, "nextAt", |v| v.as_f64().map(|n| n.ceil() as i64))?,
        message: optional(o, "message", text)?,
        options: options_of(o.get("options"))?,
        wait: wait_of(o.get("wait"))?,
        progress: optional(o, "progress", progress_of)?,
    })
}

/// Whether a stored list has a list's shape (TS `isProfileListView`).
pub fn is_profile_list_view(v: &Value) -> bool {
    profile_list_from_json(v).is_some()
}
