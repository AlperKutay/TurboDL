//! The command's exit codes (TS `cli/exit.ts`).

use turbodl_core::instagram::profile_list::{ListRowState, ListState, ProfileListView};
use turbodl_core::jobs::model::Job;

/// The table of exit codes.
pub struct ExitCodes {
    pub ok: i32,
    pub failed: i32,
    pub usage: i32,
    pub sign_in: i32,
    pub rate_limited: i32,
    pub unreachable: i32,
    pub stopped: i32,
    pub interrupted: i32,
}

/// The turbodl command's exit codes.
pub const EXIT: ExitCodes = ExitCodes {
    ok: 0,
    failed: 1,
    usage: 2,
    sign_in: 3,
    rate_limited: 4,
    unreachable: 5,
    stopped: 6,
    interrupted: 130,
};

/// A followed job's code; `cancelled_here`: this command cancelled it. A job not ended (the stream closed first) is 5.
pub fn exit_code_of(job: &Job, cancelled_here: bool) -> i32 {
    exit_code_of_end(&JobEnd::of(job), cancelled_here)
}

/// What a job's code is read from, by the names the API writes: a newer app's job this version can't read whole
/// still gives its code, as the TS reads the fields it knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEnd {
    pub state: String,
    pub reason: Option<String>,
    pub limited: bool,
}

impl JobEnd {
    pub fn of(job: &Job) -> Self {
        Self {
            state: wire_name(&job.state),
            reason: job.reason.as_ref().map(wire_name),
            limited: job.limited == Some(true),
        }
    }
}

/// A value's name on the wire (`signInRequired`).
fn wire_name(value: &impl serde::Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

/// [`exit_code_of`] on the job's wire names (TS `exitCodeOf`, which switches on the texts).
pub fn exit_code_of_end(job: &JobEnd, cancelled_here: bool) -> i32 {
    match job.state.as_str() {
        "done" if job.limited => EXIT.sign_in,
        "done" => EXIT.ok,
        "failed" => match job.reason.as_deref() {
            Some("signInRequired") => EXIT.sign_in,
            Some("rateLimited") => EXIT.rate_limited,
            _ => EXIT.failed,
        },
        "cancelled" if cancelled_here => EXIT.interrupted,
        "cancelled" => EXIT.stopped,
        _ => EXIT.unreachable,
    }
}

/// A followed profile list's code once it no longer goes on by itself; `stopped_here`: this command stopped it
/// (Ctrl+C). A finished list is 1 when one of its profiles failed (skipped ones are fine).
pub fn list_exit_code(list: &ProfileListView, stopped_here: bool) -> i32 {
    match list.state {
        ListState::Finished if list.rows.iter().any(|r| r.state == ListRowState::Failed) => {
            EXIT.failed
        }
        ListState::Finished => EXIT.ok,
        ListState::RateLimited => EXIT.rate_limited,
        ListState::SignedOut => EXIT.sign_in,
        ListState::Stopped if stopped_here => EXIT.interrupted,
        ListState::Stopped => EXIT.stopped,
        ListState::Running | ListState::Waiting | ListState::SlowedDown => EXIT.unreachable,
    }
}

/// The first that applies of 5, 130, 6, 1, 4, 3, 0.
pub fn combine_exit(codes: &[i32]) -> i32 {
    [
        EXIT.unreachable,
        EXIT.interrupted,
        EXIT.stopped,
        EXIT.failed,
        EXIT.rate_limited,
        EXIT.sign_in,
    ]
    .into_iter()
    .find(|code| codes.contains(code))
    .unwrap_or(EXIT.ok)
}
