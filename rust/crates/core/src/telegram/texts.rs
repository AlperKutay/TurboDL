//! Every message the bot sends and its keyboards (TS `telegram/texts.ts`). Plain text only: no `parse_mode`. Every
//! length counts UTF-16 units, as Telegram and the TS app do.

use url::Url;

use super::types::{InlineButton, Keyboard};
use crate::api::model::InstagramLoginResult;
use crate::format::{format_bytes, format_eta, format_speed};
use crate::instagram::options::profile_name;
use crate::instagram::profile_list::{ListRowState, ListState, ProfileListRow, ProfileListView};
use crate::instagram::texts::is_plan_warning;
use crate::jobs::model::{Job, JobKind, JobReason, JobState};

/// Telegram's limit for one message, in UTF-16 units.
pub const MAX_TEXT: usize = 4096;

pub const HELP: &str = "Send TurboDL one of these:\n\
- a username (nasa or @nasa) or an Instagram profile link: back the profile up\n\
- several usernames in one message, or a .txt with one profile per line: back up a list\n\
- any other link (Instagram post, reel or story, YouTube, a file): download it\n\
\n\
Commands:\n\
/status - what is running and the Instagram sign-in\n\
/stop - stop a download or the list\n\
/list - show the profile list\n\
/help - this text";

pub const PAIRED: &str = "This chat now controls TurboDL.";
pub const SAVED_REFUSED: &str =
    "Saved collections can't be backed up from Telegram yet; use the TurboDL app.";
pub const SEND_SOMETHING: &str = "Send a username, a link or a .txt.";
pub const EXPIRED: &str = "This expired; send it again.";
pub const NOTHING_RUNNING: &str = "Nothing is running.";
pub const NO_LIST: &str = "There is no list.";
pub const RESTARTED_PROFILE: &str =
    "TurboDL restarted before this finished. Send it again; it skips what it already saved.";
pub const RESTARTED_LINK: &str =
    "TurboDL restarted. This download goes on in TurboDL, but the bot can't follow it any more.";
pub const RESTARTED_UNSTARTED: &str = "TurboDL restarted before this started. Send it again.";
pub const LIST_CLOSED: &str = "The list was closed.";
pub const CANCELLED: &str = "Cancelled.";
pub const STOP_WHAT: &str = "What should TurboDL stop?";
pub const LIST_TOO_LARGE: &str = "This file is too large for a list of profiles (over 1 MB).";
pub const FILE_NOT_RECEIVED: &str = "TurboDL couldn't get the file from Telegram; send it again.";

const STATUS_JOBS_MAX: usize = 10;
const LIST_ROWS_SHOWN: usize = 5;

/// A job with the words the bot names it by.
#[derive(Debug, Clone, Copy)]
pub struct LabeledJob<'a> {
    pub label: &'a str,
    pub job: &'a Job,
}

/// What `/status` tells.
#[derive(Debug, Clone, Copy)]
pub struct StatusInfo<'a> {
    pub version: &'a str,
    pub instagram: &'a InstagramLoginResult,
    pub jobs: &'a [LabeledJob<'a>],
    pub list: Option<&'a ProfileListView>,
}

/// Cuts text to `max` UTF-16 units with a trailing `…`, never leaving half of a surrogate pair (TS `clip`).
pub fn clip(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_string();
    }
    // `max - 1` units before the ellipsis, one fewer when that would cut a pair in two
    let end = max.saturating_sub(1);
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > end {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

fn cut(text: &str) -> String {
    clip(text, MAX_TEXT)
}

/// Some only for a non-empty text (JS truthiness).
fn non_empty(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| !t.is_empty())
}

/// JS `decodeURIComponent`: None where it throws (a `%` without two hex digits, or bytes that aren't UTF-8).
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// What the bot calls a job: `@name profile backup`, `<host> <last path part>`, or the link itself.
pub fn job_label(url: &str, kind: JobKind) -> String {
    if kind == JobKind::InstagramProfile
        && let Some(name) = profile_name(url)
    {
        return format!("@{name} profile backup");
    }
    let labelled = Url::parse(url).ok().and_then(|u| {
        let host = u.host_str().unwrap_or("").to_string();
        match u.path().split('/').rfind(|p| !p.is_empty()) {
            Some(last) => decode_uri_component(last).map(|last| format!("{host} {last}")),
            None => Some(host),
        }
    });
    labelled.unwrap_or_else(|| clip(url, 60))
}

fn counts(job: &Job) -> Vec<String> {
    let p = &job.progress;
    let mut out = Vec::new();
    match p.total {
        Some(total) => out.push(format!("{}/{total}", p.done)),
        None if p.done > 0 => out.push(p.done.to_string()),
        None => {}
    }
    if let Some(bytes) = p.bytes {
        let size = match p.total_bytes {
            Some(total) => format!(
                "{} of {}",
                format_bytes(Some(bytes as f64)),
                format_bytes(Some(total as f64))
            ),
            None => format_bytes(Some(bytes as f64)),
        };
        out.push(match p.speed.filter(|s| *s != 0.0 && !s.is_nan()) {
            Some(speed) => format!("{size}, {}", format_speed(speed)),
            None => size,
        });
    }
    out
}

/// A running job's message.
pub fn job_text(job: &Job, label: &str) -> String {
    let state = if job.state == JobState::Queued {
        "Queued"
    } else {
        "Running"
    };
    let mut lines = vec![clip(label, 200), state.to_string()];
    lines.extend(counts(job));
    if let Some(note) = non_empty(&job.progress.note) {
        lines.push(clip(note, 300));
    }
    cut(&lines.join("\n"))
}

fn reason_words(reason: JobReason) -> &'static str {
    match reason {
        JobReason::SignInRequired => {
            "Instagram needs a sign-in for this; sign in to Instagram in TurboDL."
        }
        JobReason::RateLimited => "Instagram asked TurboDL to slow down; try again later.",
        JobReason::Private => "This account is private.",
        JobReason::NotFound => "This was not found.",
        JobReason::Unsupported => "TurboDL can't download this.",
        JobReason::Stopped => "Stopped.",
        JobReason::Error => "Something went wrong.",
    }
}

/// Why a job failed, in words.
pub fn reason_text(job: &Job) -> String {
    match job.reason {
        Some(reason) if reason != JobReason::Error => reason_words(reason).to_string(),
        _ => cut(non_empty(&job.error).unwrap_or(reason_words(JobReason::Error))),
    }
}

/// A job's message once it ended (its buttons go).
pub fn job_final_text(job: &Job, label: &str, existing: u64) -> String {
    let head = clip(label, 200);
    match job.state {
        JobState::Done => cut(&format!("{head}\n{}", saved(job, existing))),
        JobState::Cancelled => cut(&format!("{head}\nStopped.")),
        _ => cut(&format!("{head}\nFailed: {}", reason_text(job))),
    }
}

/// The last words of a job's message when a restart took the job away: true of a backup and of a download alike.
pub fn job_restarted_text(label: &str) -> String {
    format!("{}\nTurboDL restarted.", clip(label, 200))
}

fn saved(job: &Job, existing: u64) -> String {
    let n = job.files.len();
    let there = if existing > 0 {
        format!(" ({existing} already there)")
    } else {
        String::new()
    };
    format!("{n} {} saved{there}", if n == 1 { "file" } else { "files" })
}

fn folder_of(file: &str) -> &str {
    match file.rfind(['/', '\\']) {
        Some(i) if i > 0 => &file[..i],
        _ => file,
    }
}

/// The reply that tells a job ended (a new message, so the phone notifies).
pub fn job_summary(job: &Job, label: &str, existing: u64) -> String {
    let name = clip(label, 200);
    match job.state {
        JobState::Failed => return cut(&format!("Failed: {name} - {}", reason_text(job))),
        JobState::Cancelled => return cut(&format!("Stopped: {name}")),
        _ => {}
    }
    let failed = match job.failed_items {
        0 => String::new(),
        1 => " with 1 failed item".to_string(),
        n => format!(" with {n} failed items"),
    };
    let folder = job
        .files
        .first()
        .map(|f| format!("\nFolder: {}", folder_of(f)))
        .unwrap_or_default();
    cut(&format!(
        "Done{failed}: {name} — {}.{}{folder}",
        saved(job, existing),
        left_out(job)
    ))
}

/// A job done without some of its parts (signed out, or with warnings) says so: "Done" alone would hide it. The
/// backup's plan, told as a warning when it starts, isn't one; of the others, the last says it, as in a profile
/// list's row.
fn left_out(job: &Job) -> String {
    if let Some(warning) = job.warnings.iter().rfind(|w| !is_plan_warning(w)) {
        return format!("\nSome parts were left out: {}", clip(warning, 200));
    }
    if job.limited == Some(true) {
        "\nSome parts were left out.".to_string()
    } else {
        String::new()
    }
}

fn state_words(state: ListState) -> &'static str {
    match state {
        ListState::Running => "running",
        ListState::Waiting => "waiting for the next profile",
        ListState::SlowedDown => "slowed down by Instagram",
        ListState::Stopped => "stopped",
        ListState::SignedOut => "stopped: signed out",
        ListState::RateLimited => "stopped: Instagram asked to slow down",
        ListState::Finished => "finished",
    }
}

fn finished_rows(list: &ProfileListView) -> Vec<&ProfileListRow> {
    list.rows
        .iter()
        .filter(|r| {
            matches!(
                r.state,
                ListRowState::Done | ListRowState::Skipped | ListRowState::Failed
            )
        })
        .collect()
}

fn row_state_word(state: ListRowState) -> &'static str {
    match state {
        ListRowState::Waiting => "waiting",
        ListRowState::Running => "running",
        ListRowState::Done => "done",
        ListRowState::Skipped => "skipped",
        ListRowState::Failed => "failed",
    }
}

/// The list's message: its state, counts, the running profile, the next start and the last rows.
pub fn list_text(list: &ProfileListView, now: i64) -> String {
    let finished = finished_rows(list);
    let count = |state| list.rows.iter().filter(|r| r.state == state).count();
    let failed = count(ListRowState::Failed);
    let skipped = count(ListRowState::Skipped);
    let mut lines = vec![format!(
        "List: {} - {}",
        clip(&list.name, 100),
        state_words(list.state)
    )];
    let mut counted = format!("{}/{} profiles", finished.len(), list.rows.len());
    let mut extra = Vec::new();
    if failed > 0 {
        extra.push(format!("{failed} failed"));
    }
    if skipped > 0 {
        extra.push(format!("{skipped} skipped"));
    }
    if !extra.is_empty() {
        counted += &format!(" ({})", extra.join(", "));
    }
    lines.push(counted);
    if let Some(message) = non_empty(&list.message) {
        lines.push(clip(message, 300));
    }
    if let Some(current) = list.rows.iter().find(|r| r.state == ListRowState::Running) {
        let prog = match &list.progress {
            Some(p) => {
                let n = match p.total {
                    Some(total) => format!("{}/{total}", p.done),
                    None => p.done.to_string(),
                };
                let note = non_empty(&p.note)
                    .map(|note| format!(" - {}", clip(note, 100)))
                    .unwrap_or_default();
                format!(" {n}{note}")
            }
            None => String::new(),
        };
        lines.push(format!("Now: @{}{prog}", current.username));
    }
    if matches!(list.state, ListState::Waiting | ListState::SlowedDown)
        && let Some(next_at) = list.next_at
    {
        let seconds = ((next_at - now) as f64 / 1000.0).max(0.0);
        lines.push(format!("Next profile in {}", format_eta(Some(seconds))));
    }
    let last = &finished[finished.len().saturating_sub(LIST_ROWS_SHOWN)..];
    if !last.is_empty() {
        lines.push(String::new());
        lines.push("Last finished:".to_string());
        for r in last {
            let note = non_empty(&r.note)
                .map(|note| format!(": {}", clip(note, 100)))
                .unwrap_or_default();
            lines.push(format!(
                "@{} - {}{note}",
                r.username,
                row_state_word(r.state)
            ));
        }
    }
    cut(&lines.join("\n"))
}

/// The list message's buttons for the list's state.
pub fn list_keyboard(list: &ProfileListView) -> Keyboard {
    match list.state {
        ListState::Running | ListState::Waiting | ListState::SlowedDown => {
            vec![vec![InlineButton::new("Stop", "sl")]]
        }
        ListState::Stopped | ListState::RateLimited | ListState::SignedOut => vec![vec![
            InlineButton::new("Continue", "lc"),
            InlineButton::new("Close", "lx"),
        ]],
        ListState::Finished => vec![vec![InlineButton::new("Close", "lx")]],
    }
}

/// The reply when a list that ran before a restart came back stopped.
pub fn list_restarted_text(list: &ProfileListView) -> String {
    cut(&format!(
        "TurboDL restarted; the list stopped at {}/{}.",
        finished_rows(list).len(),
        list.rows.len()
    ))
}

/// The answer to `/status`.
pub fn status_text(s: &StatusInfo) -> String {
    let mut lines = vec![format!("TurboDL {}", s.version)];
    lines.push(if s.instagram.signed_in {
        match non_empty(&s.instagram.username) {
            Some(name) => format!("Instagram: signed in as @{name}"),
            None => "Instagram: signed in".to_string(),
        }
    } else {
        "Instagram: signed out".to_string()
    });
    if s.jobs.is_empty() {
        lines.push("No downloads running.".to_string());
    } else {
        lines.push(String::new());
        lines.push("Downloads:".to_string());
        for LabeledJob { label, job } in s.jobs.iter().take(STATUS_JOBS_MAX) {
            let state = if job.state == JobState::Queued {
                "queued"
            } else {
                "running"
            };
            let mut detail = vec![state.to_string()];
            detail.extend(counts(job));
            lines.push(format!("{} - {}", clip(label, 100), detail.join(", ")));
        }
        if s.jobs.len() > STATUS_JOBS_MAX {
            lines.push(format!("and {} more", s.jobs.len() - STATUS_JOBS_MAX));
        }
    }
    if let Some(list) = s.list {
        lines.push(String::new());
        lines.push(format!(
            "List {}: {}, {}/{} profiles",
            clip(&list.name, 100),
            state_words(list.state),
            finished_rows(list).len(),
            list.rows.len()
        ));
    }
    cut(&lines.join("\n"))
}

/// The answer to `/stop`: a button per live job (up to 10), the list's when it is active, and Stop all; None when
/// nothing runs.
pub fn stop_keyboard(jobs: &[LabeledJob], list_active: bool) -> Option<Keyboard> {
    let live: Vec<&LabeledJob> = jobs
        .iter()
        .filter(|j| matches!(j.job.state, JobState::Queued | JobState::Running))
        .collect();
    if live.is_empty() && !list_active {
        return None;
    }
    let mut rows: Keyboard = live
        .iter()
        .take(STATUS_JOBS_MAX)
        .map(|LabeledJob { label, job }| {
            vec![InlineButton::new(
                format!("Stop {}", clip(label, 40)),
                format!("s:{}", job.id),
            )]
        })
        .collect();
    if list_active {
        rows.push(vec![InlineButton::new("Stop list", "sl")]);
    }
    rows.push(vec![InlineButton::new("Stop all", "sa")]);
    Some(rows)
}

/// A running job's Stop button.
pub fn job_keyboard(job_id: &str) -> Keyboard {
    vec![vec![InlineButton::new("Stop", format!("s:{job_id}"))]]
}

/// Offered when a new list can't start because the old one is still there.
pub fn show_list_keyboard() -> Keyboard {
    vec![vec![InlineButton::new("Show list", "lv")]]
}

/// A link the app refused to take as a job.
pub fn not_started_text(url: &str, error: &str) -> String {
    cut(&format!(
        "TurboDL couldn't start {}: {error}",
        clip(url, 200)
    ))
}
