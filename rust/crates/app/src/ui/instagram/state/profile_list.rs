//! The profile list's dialog and panel (`profile-list-state.ts`): its state in words, the countdown, each row, what
//! the panel offers, whether a backup is the list's own, the chosen file summed up, and why the dialog can't start it
//! yet.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use turbodl_core::instagram::backup::{BackupKind, BackupView};
use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::options::{
    ProfileSaveOptions, effective_save_options, save_options_problem,
};
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, PROFILE_LIST_MAX, ParsedProfileList, ProfileListRow, ProfileListView,
    wait_problem,
};

use super::grouped;
use super::saved::{Listed, belongs_to};

/// How many names the dialog shows before "+N more".
const NAMES_SHOWN: usize = 8;
/// How many lines that aren't profiles the dialog names before "and N more".
const INVALID_SHOWN: usize = 3;

/// The runner's own words for a second list while one is unfinished.
pub const LIST_UNFINISHED: &str = "Close the list that is there first.";

/// TS `LIST_TOO_MANY`.
pub fn list_too_many() -> String {
    format!(
        "A list can hold at most {} profiles.",
        grouped(PROFILE_LIST_MAX as u64)
    )
}

/// The list goes on by itself in these.
fn active(state: ListState) -> bool {
    matches!(
        state,
        ListState::Running | ListState::Waiting | ListState::SlowedDown
    )
}

/// Continue runs these on.
fn resumable(state: ListState) -> bool {
    matches!(
        state,
        ListState::Stopped | ListState::RateLimited | ListState::SignedOut
    )
}

/// `n` and the thing it counts, "1 file" or "1,204 files".
fn counted(n: u64, one: &str) -> String {
    if n == 1 {
        format!("{} {one}", grouped(n))
    } else {
        format!("{} {one}s", grouped(n))
    }
}

/// The time left to `at` (epoch ms): "m:ss", "h:mm:ss" from an hour; never below "0:00".
pub fn countdown(at: i64, now: i64) -> String {
    let left = (at - now).max(0);
    // ceil to whole seconds
    let total = (left + 999) / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// "5 of 14": the row running, waiting to run or to run next; a finished list's last.
pub fn list_position(list: &ProfileListView) -> String {
    let total = list.rows.len();
    format!(
        "{} of {}",
        grouped((list.index + 1).min(total) as u64),
        grouped(total as u64)
    )
}

/// What the backup running for a profile saves, in words, when it is that profile's.
fn part_of(backup: Option<&BackupView>, username: &str) -> Option<&'static str> {
    let backup = backup.filter(|b| belongs_to(b, username))?;
    Some(match backup.kind {
        BackupKind::Highlights => "highlights",
        BackupKind::Tagged => "tagged posts",
        _ => "posts",
    })
}

/// The list's state in a line; `backup` (the one running) names the part a running profile is at.
pub fn list_state_line(list: &ProfileListView, now: i64, backup: Option<&BackupView>) -> String {
    match list.state {
        ListState::Running => {
            let Some(row) = list.rows.get(list.index) else {
                return "Backing up".into();
            };
            let doing = format!("Backing up @{}", row.username);
            let Some(p) = &list.progress else {
                return doing;
            };
            let part = part_of(backup, &row.username)
                .map(|part| format!("{part} "))
                .unwrap_or_default();
            let total = p
                .total
                .map(|t| format!(" / {}", grouped(t)))
                .unwrap_or_default();
            format!("{doing} · {part}{}{total}", grouped(p.done))
        }
        // a slow-down's wait that was stopped and continued comes back as waiting too: worded for either
        ListState::Waiting => match list.next_at {
            Some(at) => format!("Next profile in {}", countdown(at, now)),
            None => "Waiting for the next profile".into(),
        },
        ListState::SlowedDown => list
            .message
            .clone()
            .unwrap_or_else(|| "Instagram asked TurboDL to slow down.".into()),
        ListState::RateLimited => list.message.clone().unwrap_or_else(|| {
            "Instagram asked TurboDL to slow down 3 times in a row. Continue later.".into()
        }),
        ListState::SignedOut => list
            .message
            .clone()
            .unwrap_or_else(|| "Instagram signed TurboDL out. Sign in, then continue.".into()),
        // a reason only when something went wrong
        ListState::Stopped => match &list.message {
            Some(message) => format!("Stopped: {message}"),
            None => "Stopped".into(),
        },
        ListState::Finished => {
            let rows = |state| list.rows.iter().filter(|r| r.state == state).count() as u64;
            let failed = rows(ListRowState::Failed);
            let failed = if failed > 0 {
                format!(", {} failed", grouped(failed))
            } else {
                String::new()
            };
            format!(
                "Finished: {} backed up, {} skipped{failed}",
                grouped(rows(ListRowState::Done)),
                grouped(rows(ListRowState::Skipped))
            )
        }
    }
}

/// What the list's panel offers in a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListActions {
    pub stop: bool,
    pub continue_: bool,
    pub sign_in: bool,
    pub close: bool,
}

pub fn list_actions(state: ListState) -> ListActions {
    ListActions {
        stop: active(state),
        continue_: resumable(state),
        sign_in: state == ListState::SignedOut,
        close: resumable(state) || state == ListState::Finished,
    }
}

/// A row of the list: how its profile's backup went, or that it runs or waits.
pub fn row_text(row: &ProfileListRow) -> String {
    let name = format!("@{}", row.username);
    match row.state {
        ListRowState::Done => {
            let files = row
                .files
                .map(|f| format!("{} · ", counted(f, "file")))
                .unwrap_or_default();
            let note = row
                .note
                .as_ref()
                .map(|n| format!(" · {n}"))
                .unwrap_or_default();
            format!(
                "✓ {name} — {files}{} new{note}",
                grouped(row.fetched.unwrap_or(0))
            )
        }
        ListRowState::Skipped => {
            format!("⚠ {name} — {}", row.note.as_deref().unwrap_or("skipped"))
        }
        ListRowState::Failed => {
            format!("✗ {name} — {}", row.note.as_deref().unwrap_or("failed"))
        }
        ListRowState::Running => format!("⏳ {name} — running"),
        ListRowState::Waiting => format!("· {name} — waiting"),
    }
}

/// The line above an open profile that leads back to an unfinished list: "List: 5 of 14 — @name".
pub fn list_banner(list: Option<&ProfileListView>) -> Option<String> {
    let list = list.filter(|l| l.state != ListState::Finished && !l.rows.is_empty())?;
    let row = &list.rows[list.index.min(list.rows.len() - 1)];
    Some(format!("List: {} — @{}", list_position(list), row.username))
}

/// Whether the backup is the unfinished list's own (a part of the profile it is at): active while the list goes on
/// by itself (its slow-down wait runs that profile again), resumable when the list's Continue is the one to use;
/// `None` when the backup isn't the list's.
pub fn list_owns_backup(backup: &BackupView, list: Option<&ProfileListView>) -> Option<Listed> {
    let list = list.filter(|l| l.state != ListState::Finished)?;
    let row = list.rows.get(list.index)?;
    if !belongs_to(backup, &row.username) {
        return None;
    }
    Some(if active(list.state) {
        Listed::Active
    } else {
        Listed::Resumable
    })
}

/// "list.txt · 14 profiles"
pub fn file_summary(name: &str, list: &ParsedProfileList) -> String {
    format!(
        "{name} · {}",
        counted(list.usernames.len() as u64, "profile")
    )
}

/// The list's first names, then "+N more".
pub fn names_preview(usernames: &[String]) -> String {
    let shown = usernames
        .iter()
        .take(NAMES_SHOWN)
        .map(|u| format!("@{u}"))
        .collect::<Vec<_>>()
        .join(", ");
    match usernames.len().checked_sub(NAMES_SHOWN) {
        Some(more) if more > 0 => format!("{shown} +{} more", grouped(more as u64)),
        _ => shown,
    }
}

/// The file's lines that aren't profiles, a few by number, then how many more.
pub fn invalid_lines(list: &ParsedProfileList) -> Vec<String> {
    let mut lines: Vec<String> = list
        .invalid
        .iter()
        .take(INVALID_SHOWN)
        .map(|l| format!("Line {} isn't a profile: {}", l.line, l.text))
        .collect();
    if let Some(more) = list.invalid.len().checked_sub(INVALID_SHOWN)
        && more > 0
    {
        lines.push(format!("and {} more", grouped(more as u64)));
    }
    lines
}

/// The message of a panic's payload.
fn panic_message(payload: Box<dyn Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => payload
            .downcast_ref::<&str>()
            .map_or_else(|| "The action failed.".to_string(), |s| s.to_string()),
    }
}

/// Runs a list action of the panel or the dialog with `set_busy(true)` meanwhile and `set_busy(false)` however it
/// ends; an answer that never came (the action panicked) is the action's error.
pub async fn while_busy<T>(
    mut set_busy: impl FnMut(bool),
    action: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    set_busy(true);
    let answer = AssertUnwindSafe(action).catch_unwind().await;
    set_busy(false);
    answer.unwrap_or_else(|payload| Err(panic_message(payload)))
}

/// A wait's field as a number: empty is no number (not 0).
pub fn wait_number(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

/// What the list's dialog holds when Start is asked of it.
#[derive(Debug, Clone, Copy)]
pub struct ListStartInput<'a> {
    /// The chosen .txt, read.
    pub file: Option<&'a ParsedProfileList>,
    /// The least and the most wait, as typed ([`wait_number`]).
    pub wait: (f64, f64),
    pub options: ProfileSaveOptions,
    pub signed_in: bool,
}

/// Why the list's dialog can't start it yet: no file, a file that can't be a list, the wait, or what it saves.
pub fn list_start_problem(o: &ListStartInput<'_>) -> Option<String> {
    let Some(file) = o.file else {
        return Some("Choose a .txt file first.".into());
    };
    if file.too_many {
        return Some(list_too_many());
    }
    if file.usernames.is_empty() {
        return Some("The file holds no profiles.".into());
    }
    wait_problem(&Json::Number(o.wait.0), &Json::Number(o.wait.1))
        .or_else(|| save_options_problem(&effective_save_options(&o.options, o.signed_in)))
        .map(str::to_string)
}
