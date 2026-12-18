//! The command's exit codes (port of `apps/desktop/test/cli/exit.test.ts`).

use turbodl_cli::exit::{
    EXIT, JobEnd, combine_exit, exit_code_of, exit_code_of_end, list_exit_code,
};
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::model::{Job, JobKind, JobProgress, JobReason, JobState};

fn list(state: ListState, rows: &[ListRowState]) -> ProfileListView {
    ProfileListView {
        name: "list.txt".into(),
        rows: rows
            .iter()
            .enumerate()
            .map(|(i, s)| ProfileListRow {
                username: format!("u{i}"),
                state: *s,
                note: None,
                files: None,
                fetched: None,
            })
            .collect(),
        index: 0,
        state,
        next_at: None,
        message: None,
        options: ProfileSaveOptions {
            posts: true,
            highlights: false,
            tagged: false,
            photos: true,
            videos: true,
        },
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    }
}

use ListRowState::{Done, Failed, Skipped};

#[test]
fn is_0_for_a_finished_list_1_when_one_of_its_profiles_failed() {
    assert_eq!(
        list_exit_code(&list(ListState::Finished, &[Done, Skipped]), false),
        EXIT.ok
    );
    assert_eq!(
        list_exit_code(&list(ListState::Finished, &[Done, Failed, Skipped]), false),
        EXIT.failed
    );
}

#[test]
fn maps_a_list_that_stopped_by_itself_or_elsewhere() {
    assert_eq!(
        list_exit_code(&list(ListState::RateLimited, &[Done]), false),
        EXIT.rate_limited
    );
    assert_eq!(
        list_exit_code(&list(ListState::SignedOut, &[Done]), false),
        EXIT.sign_in
    );
    assert_eq!(
        list_exit_code(&list(ListState::Stopped, &[Done]), false),
        EXIT.stopped
    );
}

#[test]
fn is_130_for_a_list_this_command_stopped() {
    assert_eq!(
        list_exit_code(&list(ListState::Stopped, &[Done]), true),
        EXIT.interrupted
    );
    // it ended on its own before the stop reached it
    assert_eq!(
        list_exit_code(&list(ListState::Finished, &[Done]), true),
        EXIT.ok
    );
}

#[test]
fn is_5_for_a_list_that_still_goes_on() {
    for state in [
        ListState::Running,
        ListState::Waiting,
        ListState::SlowedDown,
    ] {
        assert_eq!(
            list_exit_code(&list(state, &[Done]), false),
            EXIT.unreachable
        );
    }
}

fn job(state: JobState, reason: Option<JobReason>, limited: bool) -> Job {
    Job {
        id: "j1".into(),
        url: "https://example.com/a".into(),
        kind: JobKind::File,
        state,
        reason,
        error: None,
        limited: limited.then_some(true),
        warnings: vec![],
        files: vec![],
        failed_items: 0,
        missed_items: None,
        progress: JobProgress::default(),
        created_at: 0,
        ended_at: None,
    }
}

#[test]
fn maps_done_jobs() {
    assert_eq!(exit_code_of(&job(JobState::Done, None, false), false), 0);
    assert_eq!(exit_code_of(&job(JobState::Done, None, true), false), 3);
}

#[test]
fn maps_failed_jobs_by_reason() {
    let failed = |reason| exit_code_of(&job(JobState::Failed, reason, false), false);
    assert_eq!(failed(Some(JobReason::SignInRequired)), 3);
    assert_eq!(failed(Some(JobReason::RateLimited)), 4);
    assert_eq!(failed(Some(JobReason::NotFound)), 1);
    assert_eq!(failed(None), 1);
}

#[test]
fn maps_cancelled_jobs_by_who_cancelled_them() {
    assert_eq!(
        exit_code_of(&job(JobState::Cancelled, None, false), true),
        130
    );
    assert_eq!(
        exit_code_of(&job(JobState::Cancelled, None, false), false),
        6
    );
}

#[test]
fn treats_a_job_that_has_not_ended_as_unreachable() {
    assert_eq!(exit_code_of(&job(JobState::Queued, None, false), false), 5);
    assert_eq!(exit_code_of(&job(JobState::Running, None, false), false), 5);
}

#[test]
fn picks_the_first_code_that_applies_of_5_130_6_1_4_3_0() {
    assert_eq!(combine_exit(&[0, 3, 1]), 1);
    assert_eq!(combine_exit(&[4, 3]), 4);
    assert_eq!(combine_exit(&[0, 6, 1]), 6);
    assert_eq!(combine_exit(&[130, 5]), 5);
    assert_eq!(combine_exit(&[130, 6]), 130);
    assert_eq!(combine_exit(&[3, 0]), 3);
    assert_eq!(combine_exit(&[0, 0]), 0);
    assert_eq!(combine_exit(&[]), 0);
}

#[test]
fn exposes_the_code_table() {
    assert_eq!(
        [
            EXIT.ok,
            EXIT.failed,
            EXIT.usage,
            EXIT.sign_in,
            EXIT.rate_limited,
            EXIT.unreachable,
            EXIT.stopped,
            EXIT.interrupted
        ],
        [0, 1, 2, 3, 4, 5, 6, 130]
    );
}

#[test]
fn gives_a_newer_apps_job_its_code_by_the_names_it_knows() {
    let end = |state: &str, reason: Option<&str>, limited| JobEnd {
        state: state.into(),
        reason: reason.map(String::from),
        limited,
    };
    assert_eq!(
        exit_code_of_end(&end("failed", Some("newReason"), false), false),
        1
    );
    assert_eq!(
        exit_code_of_end(&end("failed", Some("rateLimited"), false), false),
        4
    );
    assert_eq!(exit_code_of_end(&end("done", None, true), false), 3);
    assert_eq!(exit_code_of_end(&end("cancelled", None, false), true), 130);
    assert_eq!(exit_code_of_end(&end("paused", None, false), false), 5);
}
