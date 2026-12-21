//! Everything the command prints (TS `cli/output.ts`), as text for people or as JSON lines for scripts.
//!
//! - Text: stdout gets only saved paths (each once per job), `add`'s ids, job details, the job table, post lines and
//!   list rows; the rest goes to stderr. On a terminal, stderr also shows one progress line rewritten in place.
//! - JSON: one object per line on stdout, the app's own objects as it wrote them; warnings and errors also go to
//!   stderr as text.
//!
//! A write that fails is left at that, quietly: a reader that closes early (`turbodl get … | head -1`) is its own
//! choice, and the command keeps the exit code it would have had.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::value::RawValue;
use turbodl_core::api::InstagramLoginResult;
use turbodl_core::format::{format_bytes, format_speed};
use turbodl_core::instagram::pacer::SLOW_DOWN;
use turbodl_core::instagram::post_list::{InstagramPostInfo, iso_time_ms};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::model::{Job, JobEventBody, JobProgress};
use turbodl_core::telegram::types::{TelegramState, TelegramStatus};

use crate::client::TelegramPairingAnswer;
use crate::wire::{EventLine, ListedJob, Received};

/// How the command prints.
#[derive(Debug, Clone, Copy)]
pub struct OutputOptions {
    pub json: bool,
    /// stderr is a terminal: progress is shown there on one line rewritten in place.
    pub tty: bool,
    /// The terminal's width; 80 when it doesn't say.
    pub columns: Option<usize>,
}

/// The command's output; shared by everything a command follows at once.
pub struct Output {
    o: OutputOptions,
    inner: Mutex<Inner>,
}

struct Inner {
    stdout: Box<dyn Write + Send>,
    stderr: Box<dyn Write + Send>,
    /// UTF-16 units of the progress line now on screen.
    shown: usize,
    /// `key: value` blocks printed, parted by a blank line.
    blocks: usize,
    /// The paths printed, per job.
    printed: HashMap<String, HashSet<String>>,
}

/// Writes `text` and flushes; a failed write is dropped (see the module doc).
fn put(w: &mut dyn Write, text: &str) {
    let _ = w.write_all(text.as_bytes());
    let _ = w.flush();
}

/// A Telegram state in words.
fn telegram_state_words(state: TelegramState) -> &'static str {
    match state {
        TelegramState::Off => "off",
        TelegramState::NoToken => "no token",
        TelegramState::Connecting => "connecting",
        TelegramState::Ok => "connected",
        TelegramState::TokenRejected => "token rejected",
        TelegramState::TokenUnreadable => "token unreadable",
        TelegramState::Conflict => "another program is reading this bot's messages",
        TelegramState::Offline => "can't reach Telegram",
    }
}

/// JS `string.length`.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// JS `s.slice(0, max)`, never splitting a character.
pub(crate) fn js_prefix(s: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, c) in s.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &s[..at];
        }
    }
    s
}

/// JS `s.padEnd(width)`.
fn pad_end(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(js_len(s))))
}

/// A value's name on the wire (`instagramPost`, `signInRequired`).
fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

fn plural(n: u64, word: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {word}{s}")
}

/// `new Date(ms).toISOString()`.
fn iso(ms: i64) -> String {
    iso_time_ms(ms).unwrap_or_else(|| ms.to_string())
}

/// "3/12  1.5 MB / 10 MB  2.0 MB/s", then the job's note if any; empty when nothing is known yet.
fn progress_text(p: &JobProgress) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(total) = p.total {
        parts.push(format!("{}/{total}", p.done));
    } else if p.done > 0 {
        parts.push(p.done.to_string());
    }
    if let Some(bytes) = p.bytes {
        let bytes = format_bytes(Some(bytes as f64));
        parts.push(match p.total_bytes {
            Some(total) if total != 0 => format!("{bytes} / {}", format_bytes(Some(total as f64))),
            _ => bytes,
        });
    }
    if let Some(speed) = p.speed.filter(|s| *s != 0.0 && !s.is_nan()) {
        parts.push(format_speed(speed));
    }
    if let Some(note) = p.note.as_ref().filter(|n| !n.is_empty()) {
        parts.push(note.clone());
    }
    parts.join("  ")
}

/// What a profile read answers when Instagram no longer takes the session.
const SIGNED_OUT: &str = "Instagram signed TurboDL out. Sign in to Instagram again.";

/// `@nasa: public · 4321 posts`, or `@x: private` when the page gave no count.
fn profile_line(profile: &InstagramProfile) -> String {
    let kind = if profile.is_private {
        "private"
    } else {
        "public"
    };
    let count = match profile.post_count {
        Some(1) => " · 1 post".to_string(),
        Some(n) => format!(" · {n} posts"),
        None => String::new(),
    };
    format!("@{}: {kind}{count}", profile.username)
}

/// "CODE, 2026-03-01T10:00:00.000Z, 2 items, pinned", the columns parted by tabs
fn post_line(post: &InstagramPostInfo) -> String {
    let mut cols = vec![
        post.code.clone(),
        post.taken_at.clone().unwrap_or_else(|| "-".into()),
        plural(post.items.len() as u64, "item"),
    ];
    if post.pinned {
        cols.push("pinned".into());
    }
    if post.sign_in_only == Some(true) {
        cols.push("sign-in only".into());
    }
    if post.known == Some(true) {
        cols.push("known".into());
    }
    cols.join("\t")
}

/// "job1: failed (notFound), 0 files: That post doesn't exist."
fn end_line(job: &Job) -> String {
    let reason = job
        .reason
        .map(|r| format!(" ({})", wire_name(&r)))
        .unwrap_or_default();
    let error = job
        .error
        .as_ref()
        .filter(|e| !e.is_empty())
        .map(|e| format!(": {e}"))
        .unwrap_or_default();
    format!(
        "{}: {}{reason}, {}{error}",
        job.id,
        wire_name(&job.state),
        plural(job.files.len() as u64, "file")
    )
}

/// "nasa: done, 12 files, 3 new", "someone: skipped: This account is private."
fn row_line(row: &ProfileListRow) -> String {
    let note = row
        .note
        .as_ref()
        .filter(|n| !n.is_empty())
        .map(|n| format!(": {n}"))
        .unwrap_or_default();
    if row.state != ListRowState::Done {
        return format!("{}: {}{note}", row.username, wire_name(&row.state));
    }
    let files = row
        .files
        .map(|f| format!("{}, ", plural(f, "file")))
        .unwrap_or_default();
    format!(
        "{}: done, {files}{} new{note}",
        row.username,
        row.fetched.unwrap_or(0)
    )
}

/// How the list stopped going on, in the app's words.
fn list_end_line(list: &ProfileListView) -> String {
    let rows = |state: ListRowState| list.rows.iter().filter(|r| r.state == state).count();
    let message = |fallback: &str| list.message.clone().unwrap_or_else(|| fallback.into());
    match list.state {
        ListState::Finished => {
            let failed = rows(ListRowState::Failed);
            let failed = if failed > 0 {
                format!(", {failed} failed")
            } else {
                String::new()
            };
            format!(
                "Finished: {} backed up, {} skipped{failed}",
                rows(ListRowState::Done),
                rows(ListRowState::Skipped)
            )
        }
        ListState::RateLimited => {
            message("Instagram asked TurboDL to slow down 3 times in a row. Continue later.")
        }
        ListState::SignedOut => message("Instagram signed TurboDL out. Sign in, then continue."),
        ListState::Stopped => "Stopped. Continue the list in TurboDL.".into(),
        other => message(&wire_name(&other)),
    }
}

/// `key: value` lines describing a job.
fn describe(job: &Job) -> Vec<String> {
    let mut lines = vec![
        format!("id: {}", job.id),
        format!("url: {}", job.url),
        format!("kind: {}", wire_name(&job.kind)),
        format!("state: {}", wire_name(&job.state)),
    ];
    if let Some(reason) = job.reason {
        lines.push(format!("reason: {}", wire_name(&reason)));
    }
    if let Some(error) = job.error.as_ref().filter(|e| !e.is_empty()) {
        lines.push(format!("error: {error}"));
    }
    if job.limited == Some(true) {
        lines.push("limited: true".into());
    }
    let progress = progress_text(&job.progress);
    if !progress.is_empty() {
        lines.push(format!("progress: {progress}"));
    }
    if job.failed_items > 0 {
        lines.push(format!("failedItems: {}", job.failed_items));
    }
    lines.extend(job.warnings.iter().map(|w| format!("warning: {w}")));
    lines.extend(job.files.iter().map(|f| format!("file: {f}")));
    lines.push(format!("created: {}", iso(job.created_at)));
    if let Some(ended) = job.ended_at {
        lines.push(format!("ended: {}", iso(ended)));
    }
    lines
}

#[derive(Serialize)]
struct JobLine<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "jobId")]
    job_id: &'a str,
    job: &'a RawValue,
}

#[derive(Serialize)]
struct ListLine<'a> {
    list: &'a RawValue,
}

#[derive(Serialize)]
struct MessageLine<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    message: &'a str,
}

#[derive(Serialize)]
struct PairingLine<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    pairing: &'a TelegramPairingAnswer,
}

#[derive(Serialize)]
struct InstagramLine<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "signedIn")]
    signed_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<&'a str>,
}

impl Output {
    pub fn new(
        o: OutputOptions,
        stdout: Box<dyn Write + Send>,
        stderr: Box<dyn Write + Send>,
    ) -> Self {
        Self {
            o,
            inner: Mutex::new(Inner {
                stdout,
                stderr,
                shown: 0,
                blocks: 0,
                printed: HashMap::new(),
            }),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A JSON line on stdout.
    fn line(&self, value: &impl Serialize) {
        let text = serde_json::to_string(value).expect("the command's lines can be written");
        self.raw_line(&text);
    }

    fn raw_line(&self, text: &str) {
        put(&mut *self.inner().stdout, &format!("{text}\n"));
    }

    fn job_line(&self, job: &Received<Job>) {
        self.line(&JobLine {
            kind: "job",
            job_id: &job.value.id,
            job: &job.raw,
        });
    }

    /// A text line on stdout, after wiping the progress line.
    fn out(&self, text: &str) {
        let mut inner = self.inner();
        inner.clear();
        put(&mut *inner.stdout, &format!("{text}\n"));
    }

    /// A text line on stderr, after wiping the progress line.
    fn err(&self, text: &str) {
        let mut inner = self.inner();
        inner.clear();
        put(&mut *inner.stderr, &format!("{text}\n"));
    }

    /// Each path once per job, whether it came in a `file` event or in a job's list after a re-subscription.
    fn file(&self, job_id: &str, path: &str) {
        let first = self
            .inner()
            .printed
            .entry(job_id.to_string())
            .or_default()
            .insert(path.to_string());
        if first {
            self.out(path);
        }
    }

    fn progress(&self, job_id: &str, p: &JobProgress) {
        if !self.o.tty {
            return;
        }
        let width = self.o.columns.unwrap_or(80).saturating_sub(1).max(20);
        let line = format!("{job_id}  {}", progress_text(p));
        let text = js_prefix(line.trim_end(), width);
        let len = js_len(text);
        let mut inner = self.inner();
        let pad = " ".repeat(inner.shown.saturating_sub(len));
        put(&mut *inner.stderr, &format!("\r{text}{pad}"));
        inner.shown = inner.shown.max(len);
    }

    /// A followed job's event.
    pub fn event(&self, e: &EventLine) {
        if self.o.json {
            self.raw_line(&e.text);
            return;
        }
        let Some(event) = &e.event else {
            return;
        };
        let id = &event.job_id;
        match &event.body {
            JobEventBody::Job { job } => {
                for f in &job.files {
                    self.file(id, f);
                }
            }
            JobEventBody::File { path, .. } => self.file(id, path),
            JobEventBody::Progress { progress } => self.progress(id, progress),
            JobEventBody::Post { post } => self.out(&post_line(post)),
            JobEventBody::Warning { message } => self.err(&format!("{id}: warning: {message}")),
            JobEventBody::End { job } => {
                for f in &job.files {
                    self.file(id, f);
                }
                self.err(&end_line(job));
            }
            JobEventBody::State { .. } => {}
        }
    }

    /// A job `add` started.
    pub fn added(&self, job: &Received<Job>) {
        if self.o.json {
            self.job_line(job);
        } else {
            self.out(&job.value.id);
        }
    }

    /// One job, for `status` and `cancel`.
    pub fn job(&self, job: &Received<Job>) {
        if self.o.json {
            self.job_line(job);
            return;
        }
        let first = {
            let mut inner = self.inner();
            inner.blocks += 1;
            inner.blocks == 1
        };
        if !first {
            self.out("");
        }
        for line in describe(&job.value) {
            self.out(&line);
        }
    }

    /// The jobs, for `list`.
    pub fn list(&self, jobs: &[ListedJob]) {
        if self.o.json {
            for job in jobs {
                self.line(&JobLine {
                    kind: "job",
                    job_id: &job.id,
                    job: &job.raw,
                });
            }
            return;
        }
        let rows: Vec<[String; 4]> = jobs
            .iter()
            .map(|j| [j.id.clone(), j.state.clone(), j.kind.clone(), j.url.clone()])
            .collect();
        let width = |i: usize| rows.iter().map(|r| js_len(&r[i])).max().unwrap_or(0);
        let (id, state, kind) = (width(0), width(1), width(2));
        for [j, s, k, url] in &rows {
            self.out(&format!(
                "{}  {}  {}  {url}",
                pad_end(j, id),
                pad_end(s, state),
                pad_end(k, kind)
            ));
        }
    }

    /// A followed profile list's row, once it ended (done, skipped or failed).
    pub fn list_row(&self, row: &Received<ProfileListRow>) {
        if self.o.json {
            self.raw_line(row.raw.get());
        } else {
            self.out(&row_line(&row.value));
        }
    }

    /// The followed profile list as it stopped going on.
    pub fn list_end(&self, list: &Received<ProfileListView>) {
        if self.o.json {
            self.line(&ListLine { list: &list.raw });
        } else {
            self.err(&list_end_line(&list.value));
        }
    }

    pub fn instagram(&self, i: &InstagramLoginResult) {
        let username = i.username.as_deref().filter(|u| !u.is_empty());
        if self.o.json {
            self.line(&InstagramLine {
                kind: "instagram",
                signed_in: i.signed_in,
                username,
            });
            return;
        }
        self.out(&format!("signedIn: {}", i.signed_in));
        if let Some(username) = username {
            self.out(&format!("username: {username}"));
        }
    }

    /// A profile read: the app's answer as it wrote it, or `@name: public · 12 posts` (an answer that is no profile
    /// is told as an error, in the app's words).
    pub fn profile(&self, answer: &Received<ProfileInfo>) {
        if self.o.json {
            self.raw_line(answer.raw.get());
            return;
        }
        match &answer.value {
            ProfileInfo::Profile { profile, .. } => self.out(&profile_line(profile)),
            ProfileInfo::SignedOut => self.error(SIGNED_OUT),
            ProfileInfo::RateLimited => self.error(SLOW_DOWN),
            ProfileInfo::Failed { message } => self.error(message),
        }
    }

    /// The Telegram bot's status: its object as the app wrote it, or a few lines of text.
    pub fn telegram(&self, status: &Received<TelegramStatus>) {
        if self.o.json {
            self.raw_line(status.raw.get());
            return;
        }
        let s = &status.value;
        if let Some(bot) = s.bot.as_deref().filter(|bot| !bot.is_empty()) {
            self.out(&format!("Bot: @{bot}"));
        }
        self.out(&format!("State: {}", telegram_state_words(s.state)));
        if let Some(error) = s.error.as_deref().filter(|error| !error.is_empty()) {
            self.out(&format!("Error: {error}"));
        }
        self.out(&format!(
            "Chat: {}",
            s.chat_id
                .map_or("not bound".to_string(), |id| id.to_string())
        ));
        self.out(&format!("On: {}", if s.enabled { "yes" } else { "no" }));
    }

    /// The code a pairing waits for, and the bot to send it to.
    pub fn pairing(&self, p: &TelegramPairingAnswer) {
        if self.o.json {
            self.line(&PairingLine {
                kind: "pairing",
                pairing: p,
            });
            return;
        }
        match p.bot.as_deref().filter(|bot| !bot.is_empty()) {
            Some(bot) => {
                self.out(&format!(
                    "Send this to @{bot} in Telegram: /start {}",
                    p.code
                ));
                self.out(&format!("https://t.me/{bot}?start={}", p.code));
            }
            None => self.out(&format!(
                "Send this to your bot in Telegram: /start {}",
                p.code
            )),
        }
    }

    /// A result worth saying that is not the command's output.
    pub fn notice(&self, message: &str) {
        if self.o.json {
            self.line(&MessageLine {
                kind: "notice",
                message,
            });
        } else {
            self.err(message);
        }
    }

    /// Something the command goes on despite.
    pub fn warning(&self, message: &str) {
        if self.o.json {
            self.line(&MessageLine {
                kind: "warning",
                message,
            });
        }
        self.err(&format!("turbodl: warning: {message}"));
    }

    pub fn error(&self, message: &str) {
        if self.o.json {
            self.line(&MessageLine {
                kind: "error",
                message,
            });
        }
        self.err(&format!("turbodl: {message}"));
    }

    /// `text` on stdout as it is (the help, the version).
    pub fn write_stdout(&self, text: &str) {
        put(&mut *self.inner().stdout, text);
    }

    /// `text` on stderr as it is.
    pub fn write_stderr(&self, text: &str) {
        put(&mut *self.inner().stderr, text);
    }

    /// Ends an in-place progress line.
    pub fn close(&self) {
        self.inner().clear();
    }
}

impl Inner {
    /// Wipes the progress line, if one is shown.
    fn clear(&mut self) {
        if self.shown == 0 {
            return;
        }
        let blank = " ".repeat(self.shown);
        put(&mut *self.stderr, &format!("\r{blank}\r"));
        self.shown = 0;
    }
}
