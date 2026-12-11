//! Profile lists: the .txt of profiles a list backs up, its waits, and what its panel shows
//! (TS `profile-list.ts`).

use serde::{Deserialize, Serialize};

use super::json::{Json, js_trim};
use super::options::{ProfileSaveOptions, profile_name};

/// Most profiles one list may hold.
pub const PROFILE_LIST_MAX: usize = 1000;
/// How long a list waits after Instagram asks to slow down.
pub const SLOW_DOWN_WAIT_MINUTES: u64 = 15;
/// The longest wait between a list's profiles, in minutes.
const WAIT_MAX_MINUTES: f64 = 1440.0;

/// The random wait between a list's profiles, in minutes.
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
