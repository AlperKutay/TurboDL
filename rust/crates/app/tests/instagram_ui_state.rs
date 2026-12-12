//! The Instagram screens' state, without egui: ports of `saved-state.test.ts`, `highlight-state.test.ts` and
//! `profile-list-state.test.ts` (apps/desktop/src/renderer/src), case for case.

use std::cell::{Cell, RefCell};

use turbodl_app::ui::instagram::state::highlight::{
    HighlightsRead, NextLoad, next_load, read_highlights, toggle_pick,
};
use turbodl_app::ui::instagram::state::profile_list::{
    ListActions, ListStartInput, countdown, file_summary, invalid_lines, list_actions, list_banner,
    list_owns_backup, list_position, list_start_problem, list_state_line, names_preview, row_text,
    wait_number, while_busy,
};
use turbodl_app::ui::instagram::state::saved::{
    BackupAction, FeedSource, FeedStatus, Listed, PanelState, SavedState, backup_action,
    panel_state, panel_warnings, same_feed,
};
use turbodl_core::instagram::backup::{BackupKind, BackupState, BackupView};
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::pacer::FailedPage;
use turbodl_core::instagram::profile_list::{
    InvalidLine, ListProgress, ListRowState, ListState, ListWait, ParsedProfileList,
    ProfileListRow, ProfileListView,
};
use turbodl_core::instagram::profile_service::HighlightResult;
use turbodl_core::instagram::saved::{SavedPage, SavedPost};
use turbodl_core::jobs::screen_job::{ScreenBackupState, ScreenBackupView};

// --- saved-state ---

fn post(id: &str) -> SavedPost {
    SavedPost {
        id: id.into(),
        code: None,
        cover: None,
        items: vec![InstagramItem {
            kind: InstagramMediaKind::Image,
            url: format!("https://cdn.example/{id}.jpg"),
            width: None,
            height: None,
            duration: None,
            thumbnail: None,
            media_id: Some(id.into()),
            shared: None,
            owner: None,
        }],
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

fn page(ids: &[&str], next: Option<&str>) -> SavedPage {
    SavedPage {
        posts: ids.iter().map(|id| post(id)).collect(),
        next: next.map(str::to_string),
    }
}

fn selected(source: FeedSource) -> SavedState {
    let mut s = SavedState::new();
    s.select(source);
    s
}

fn collection(id: &str) -> FeedSource {
    FeedSource::Collection { id: id.into() }
}

fn profile(username: &str) -> FeedSource {
    FeedSource::Profile {
        username: username.into(),
    }
}

fn ids(s: &SavedState) -> Vec<&str> {
    s.posts.iter().map(|p| p.id.as_str()).collect()
}

#[test]
fn drops_a_page_that_arrives_for_a_feed_no_longer_shown() {
    let all = selected(FeedSource::All);
    let mut trips = all.clone();
    trips.select(collection("102"));
    let mut late = trips.clone();
    late.page_arrived(all.generation, page(&["1", "2"], None));
    assert!(late.posts.is_empty());
    let mut failed = trips.clone();
    failed.page_failed(all.generation, FailedPage::RateLimited);
    assert_eq!(failed.status, trips.status);
    let mut fresh = trips.clone();
    fresh.page_arrived(trips.generation, page(&["3"], None));
    assert_eq!(ids(&fresh), ["3"]);
}

#[test]
fn shows_a_post_that_comes_on_two_pages_once() {
    let s = selected(FeedSource::All);
    let mut first = s.clone();
    first.page_arrived(s.generation, page(&["1", "2"], Some("c1")));
    let mut second = first.clone();
    second.page_arrived(s.generation, page(&["2", "3"], None));
    assert_eq!(ids(&second), ["1", "2", "3"]);
    assert_eq!(second.status, FeedStatus::End);
    assert!(first.can_load_more());
    assert!(!second.can_load_more());
}

#[test]
fn keeps_picks_in_the_order_they_were_made() {
    let mut s = SavedState::new();
    for id in ["a", "b", "a", "c"] {
        s.toggle(id);
    }
    assert_eq!(s.picked, ["b", "c"]);
}

#[test]
fn starts_a_feed_afresh_no_posts_no_picks_no_cursor() {
    let mut s = selected(FeedSource::All);
    s.page_arrived(s.generation, page(&["1"], Some("c1")));
    s.toggle("1");
    let mut trips = s.clone();
    trips.select(collection("102"));
    assert!(trips.posts.is_empty());
    assert!(trips.picked.is_empty());
    assert_eq!(trips.next, None);
    assert_eq!(trips.status, FeedStatus::Idle);
    assert_eq!(trips.source, collection("102"));
}

#[test]
fn keeps_a_profiles_feed_apart_from_saveds() {
    let mut all = selected(FeedSource::All);
    all.page_arrived(1, page(&["1"], None));
    let mut p = all.clone();
    p.select(profile("sample.user"));
    assert!(p.posts.is_empty());
    assert_eq!(p.source, profile("sample.user"));
    assert!(same_feed(&p.source, &profile("sample.user")));
    assert!(!same_feed(&p.source, &profile("other.user")));
    assert!(!same_feed(&FeedSource::All, &collection("102")));
}

#[test]
fn offers_what_a_backups_state_calls_for_sign_in_when_instagram_signed_turbodl_out() {
    use BackupState::*;
    assert_eq!(backup_action(Running, None), BackupAction::Stop);
    assert_eq!(backup_action(SignedOut, None), BackupAction::SignIn);
    for state in [Stopped, RateLimited, Failed] {
        assert_eq!(backup_action(state, None), BackupAction::Continue);
    }
    assert_eq!(backup_action(Finished, None), BackupAction::None);
    // a profile list's backup the list goes on with by itself: Stop at most
    assert_eq!(
        backup_action(Running, Some(Listed::Active)),
        BackupAction::Stop
    );
    for state in [Stopped, RateLimited, Failed, SignedOut, Finished] {
        assert_eq!(
            backup_action(state, Some(Listed::Active)),
            BackupAction::None
        );
    }
    // one the list's Continue goes on with offers the same as any
    assert_eq!(
        backup_action(Stopped, Some(Listed::Resumable)),
        BackupAction::Continue
    );
    assert_eq!(
        backup_action(SignedOut, Some(Listed::Resumable)),
        BackupAction::SignIn
    );
}

fn finished() -> BackupView {
    BackupView {
        target_id: "profile-51".into(),
        kind: BackupKind::Profile,
        name: "sample.user".into(),
        state: BackupState::Finished,
        error: None,
        done: 3,
        failed: 0,
        left: None,
        saved: 3,
        cover: None,
        progress: 0.0,
        sign_in_only: None,
        warning: None,
        reading: None,
    }
}

fn screen(
    username: &str,
    state: ScreenBackupState,
    ran: bool,
    error: Option<&str>,
) -> ScreenBackupView {
    ScreenBackupView {
        username: username.into(),
        state,
        warnings: Vec::new(),
        error: error.map(str::to_string),
        ran,
    }
}

fn shown(state: BackupState, error: Option<&str>) -> PanelState {
    PanelState {
        state,
        error: error.map(str::to_string),
    }
}

#[test]
fn shows_a_screens_profile_backup_going_on_between_its_parts_and_how_it_ended_after_its_last_part_finished()
 {
    use ScreenBackupState as S;
    let own = |state, error| screen("sample.user", state, true, error);
    let f = finished();
    assert_eq!(panel_state(&f, None), shown(BackupState::Finished, None));
    // between its parts no backup runs, but it goes on: Stop
    assert_eq!(
        panel_state(&f, Some(&own(S::Running, None))),
        shown(BackupState::Running, None)
    );
    // stopped between parts: Continue
    assert_eq!(
        panel_state(
            &f,
            Some(&own(
                S::Cancelled,
                Some("The backup was stopped in TurboDL.")
            ))
        ),
        shown(BackupState::Stopped, None)
    );
    // a later part refused
    assert_eq!(
        panel_state(
            &f,
            Some(&own(S::Failed, Some("Sign in to Instagram again.")))
        ),
        shown(BackupState::Failed, Some("Sign in to Instagram again."))
    );
    assert_eq!(
        panel_state(&f, Some(&own(S::Done, None))),
        shown(BackupState::Finished, None)
    );
    // a part that didn't finish says itself how it ended
    let slowed = BackupView {
        state: BackupState::RateLimited,
        ..finished()
    };
    assert_eq!(
        panel_state(
            &slowed,
            Some(&own(
                S::Failed,
                Some("Instagram asked TurboDL to slow down. Try again in a few minutes.")
            ))
        ),
        shown(BackupState::RateLimited, None)
    );
    let broken = BackupView {
        state: BackupState::Failed,
        error: Some("boom".into()),
        ..finished()
    };
    assert_eq!(
        panel_state(&broken, Some(&own(S::Failed, Some("boom")))),
        shown(BackupState::Failed, Some("boom"))
    );
}

#[test]
fn lets_a_screen_backup_that_never_ran_or_ran_for_another_profile_leave_a_backups_panel_alone() {
    use ScreenBackupState as S;
    let f = finished();
    let untouched = shown(BackupState::Finished, None);
    // refused before its first part: the other profile's panel stays as it was
    assert_eq!(
        panel_state(
            &f,
            Some(&screen(
                "other.user",
                S::Failed,
                false,
                Some("This account is private.")
            ))
        ),
        untouched
    );
    assert_eq!(
        panel_state(
            &f,
            Some(&screen("sample.user", S::Failed, false, Some("x")))
        ),
        untouched
    );
    assert_eq!(
        panel_state(&f, Some(&screen("sample.user", S::Running, false, None))),
        untouched
    );
    // it ran, but for someone else
    assert_eq!(
        panel_state(&f, Some(&screen("other.user", S::Cancelled, true, None))),
        untouched
    );
    // a collection's backup is nobody's profile
    let collection = BackupView {
        kind: BackupKind::Collection,
        ..finished()
    };
    assert_eq!(
        panel_state(
            &collection,
            Some(&screen("sample.user", S::Failed, true, Some("x")))
        ),
        untouched
    );
    // its own parts, whatever their kind, follow it (names differ in case: Instagram's own spelling)
    for (kind, name) in [
        (BackupKind::Profile, "Sample.User"),
        (BackupKind::Highlights, "sample.user · Highlights"),
        (BackupKind::Tagged, "sample.user · Tagged"),
    ] {
        let part = BackupView {
            kind,
            name: name.into(),
            ..finished()
        };
        assert_eq!(
            panel_state(
                &part,
                Some(&screen("sample.user", S::Cancelled, true, None))
            ),
            shown(BackupState::Stopped, None)
        );
    }
    let highlights = |name: &str| BackupView {
        kind: BackupKind::Highlights,
        name: name.into(),
        ..finished()
    };
    assert_eq!(
        panel_state(
            &highlights("other.user · Highlights"),
            Some(&screen("other.user", S::Failed, true, Some("x")))
        ),
        shown(BackupState::Failed, Some("x"))
    );
    assert_eq!(
        panel_state(
            &highlights("sample.user · Highlights"),
            Some(&screen("sample.user", S::Failed, true, Some("x")))
        ),
        shown(BackupState::Failed, Some("x"))
    );
    // a backup that isn't the screen job's (an API job's) is shown by its own state, whatever the screen did
    let slowed = BackupView {
        state: BackupState::RateLimited,
        ..finished()
    };
    assert_eq!(
        panel_state(&slowed, Some(&screen("other.user", S::Running, true, None))),
        shown(BackupState::RateLimited, None)
    );
}

#[test]
fn shows_a_screen_backups_warnings_once_under_its_own_profiles_backup_only() {
    let part = BackupView {
        warning: Some("Skipped 2 posts.".into()),
        ..finished()
    };
    let screen = |username: &str, ran: bool| ScreenBackupView {
        warnings: vec![
            "Skipped 2 posts.".into(),
            "This profile has no highlights.".into(),
        ],
        ..screen(username, ScreenBackupState::Done, ran, None)
    };
    // the part's own warning isn't repeated
    assert_eq!(
        panel_warnings(&part, Some(&screen("sample.user", true))),
        ["This profile has no highlights."]
    );
    // a job that never ran, or ran for someone else, says nothing under this backup
    assert!(panel_warnings(&part, Some(&screen("sample.user", false))).is_empty());
    assert!(panel_warnings(&part, Some(&screen("other.user", true))).is_empty());
    assert!(panel_warnings(&part, None).is_empty());
}

#[test]
fn stops_asking_after_instagram_pushes_back_until_asked_again() {
    let s = selected(FeedSource::All);
    let mut limited = s.clone();
    limited.page_failed(s.generation, FailedPage::RateLimited);
    assert_eq!(limited.status, FeedStatus::RateLimited);
    assert!(!limited.can_load_more());
    let mut failed = s.clone();
    failed.page_failed(
        s.generation,
        FailedPage::Failed {
            message: "Instagram answered HTTP 500.".into(),
        },
    );
    assert_eq!(failed.status, FeedStatus::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some("Instagram answered HTTP 500.")
    );
    // Rust: asked again (TS `retry`), it may load once more
    limited.retry();
    assert_eq!(limited.status, FeedStatus::Idle);
    assert!(limited.can_load_more());
}

// --- highlight-state ---

#[test]
fn keeps_highlight_picks_in_the_order_they_were_made() {
    let mut picked: Vec<String> = Vec::new();
    for id in ["b", "a", "b", "c"] {
        toggle_pick(&mut picked, id);
    }
    assert_eq!(picked, ["a", "c"]);
}

#[test]
fn keeps_the_posts_picks_and_the_highlights_picks_apart() {
    let mut posts = selected(profile("sample.user"));
    posts.toggle("p1");
    let mut highlights = Vec::new();
    toggle_pick(&mut highlights, "17900000000000002");
    assert_eq!(posts.picked, ["p1"]);
    assert_eq!(highlights, ["17900000000000002"]);
}

fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn reads_the_picked_highlights_in_pick_order_telling_how_far_it_is() {
    let read = RefCell::new(Vec::new());
    let mut progress = Vec::new();
    let outcome = read_highlights(
        &strings(&["c", "a", "b"]),
        |id| {
            read.borrow_mut().push(id);
            async { HighlightResult::Nothing }
        },
        || true,
        |index, total| progress.push(format!("{index}/{total}")),
    )
    .await;
    assert_eq!(outcome, HighlightsRead::Read);
    assert_eq!(*read.borrow(), ["c", "a", "b"]);
    assert_eq!(progress, ["1/3", "2/3", "3/3"]);
}

#[tokio::test]
async fn stops_at_instagrams_sign_in_page_or_its_slow_down_reading_nothing_after_it() {
    for (push, expected) in [
        (HighlightResult::SignedOut, HighlightsRead::SignedOut),
        (HighlightResult::RateLimited, HighlightsRead::RateLimited),
    ] {
        let read = RefCell::new(Vec::new());
        let answers = RefCell::new(vec![HighlightResult::Stories { count: 2 }, push]);
        let outcome = read_highlights(
            &strings(&["a", "b", "c", "d", "e"]),
            |id| {
                read.borrow_mut().push(id);
                let mut answers = answers.borrow_mut();
                let answer = if answers.is_empty() {
                    HighlightResult::Nothing
                } else {
                    answers.remove(0)
                };
                async move { answer }
            },
            || true,
            |_, _| {},
        )
        .await;
        assert_eq!(outcome, expected);
        assert_eq!(*read.borrow(), ["a", "b"]);
    }
}

#[tokio::test]
async fn reads_nothing_more_once_it_is_called_off_and_its_last_answer_counts_for_nothing() {
    let wanted = Cell::new(true);
    let read = RefCell::new(Vec::new());
    let outcome = read_highlights(
        &strings(&["a", "b", "c"]),
        |id| {
            read.borrow_mut().push(id);
            wanted.set(false);
            async { HighlightResult::SignedOut }
        },
        || wanted.get(),
        |_, _| {},
    )
    .await;
    assert_eq!(outcome, HighlightsRead::Cancelled);
    assert_eq!(*read.borrow(), ["a"]);
}

#[test]
fn no_picker_for_want_of_a_browser_says_so_any_other_failure_keeps_the_words() {
    use turbodl_app::ui::instagram::state::highlight::unopened_error;
    use turbodl_core::instagram::driver::NO_BROWSER;
    const UNREAD: &str = "Couldn't read these highlights.";
    assert_eq!(unopened_error(UNREAD.into(), &[]), UNREAD);
    assert_eq!(
        unopened_error(UNREAD.into(), &strings(&["The page didn't load."])),
        UNREAD
    );
    assert_eq!(
        unopened_error(
            UNREAD.into(),
            &strings(&["The page didn't load.", NO_BROWSER])
        ),
        NO_BROWSER
    );
    // only the exact words
    let longer = format!("{NO_BROWSER} Again.");
    assert_eq!(unopened_error(UNREAD.into(), &[longer]), UNREAD);
}

#[test]
fn loads_the_picked_highlights_one_at_a_time_in_pick_order_then_stops() {
    let picked = strings(&["c", "a"]);
    assert_eq!(
        next_load(&picked, 0),
        Some(NextLoad {
            id: "c".into(),
            index: 1,
            total: 2
        })
    );
    assert_eq!(
        next_load(&picked, 1),
        Some(NextLoad {
            id: "a".into(),
            index: 2,
            total: 2
        })
    );
    assert_eq!(next_load(&picked, 2), None);
}

// --- profile-list-state ---

const NOW: i64 = 1_700_000_000_000;

fn row(username: &str, state: ListRowState) -> ProfileListRow {
    ProfileListRow {
        username: username.into(),
        state,
        note: None,
        files: None,
        fetched: None,
    }
}

fn list() -> ProfileListView {
    ProfileListView {
        name: "list.txt".into(),
        rows: vec![
            ProfileListRow {
                files: Some(12),
                fetched: Some(3),
                ..row("a.one", ListRowState::Done)
            },
            row("b.two", ListRowState::Running),
            row("c.three", ListRowState::Waiting),
        ],
        index: 1,
        state: ListState::Running,
        next_at: None,
        message: None,
        options: DEFAULT_SAVE_OPTIONS,
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    }
}

fn in_state(state: ListState) -> ProfileListView {
    ProfileListView { state, ..list() }
}

fn backup(kind: BackupKind, name: &str, state: BackupState) -> BackupView {
    BackupView {
        target_id: "profile-51".into(),
        kind,
        name: name.into(),
        state,
        error: None,
        done: 1,
        failed: 0,
        left: None,
        saved: 1,
        cover: None,
        progress: 0.0,
        sign_in_only: None,
        warning: None,
        reading: None,
    }
}

fn parsed(usernames: &[&str], invalid: Vec<InvalidLine>, too_many: bool) -> ParsedProfileList {
    ParsedProfileList {
        usernames: strings(usernames),
        invalid,
        too_many,
    }
}

fn progress(done: u64, total: Option<u64>) -> Option<ListProgress> {
    Some(ListProgress {
        done,
        total,
        note: None,
    })
}

#[test]
fn counts_down_in_m_ss_h_mm_ss_from_an_hour_never_below_0_00() {
    assert_eq!(countdown(NOW + 192_000, NOW), "3:12");
    assert_eq!(countdown(NOW + 59_001, NOW), "1:00");
    assert_eq!(countdown(NOW + 5_000, NOW), "0:05");
    assert_eq!(countdown(NOW + 3_600_000, NOW), "1:00:00");
    assert_eq!(countdown(NOW + 1440 * 60_000, NOW), "24:00:00");
    assert_eq!(countdown(NOW - 3_000, NOW), "0:00");
}

#[test]
fn says_where_the_list_is_the_row_running_or_next_a_finished_lists_last() {
    assert_eq!(list_position(&list()), "2 of 3");
    assert_eq!(
        list_position(&ProfileListView {
            index: 0,
            ..in_state(ListState::Waiting)
        }),
        "1 of 3"
    );
    assert_eq!(
        list_position(&ProfileListView {
            index: 3,
            ..in_state(ListState::Finished)
        }),
        "3 of 3"
    );
}

#[test]
fn words_each_state_of_the_list() {
    use BackupKind::*;
    assert_eq!(list_state_line(&list(), NOW, None), "Backing up @b.two");
    // the progress, with the part when the running backup is that profile's
    let with = |p| ProfileListView {
        progress: p,
        ..list()
    };
    assert_eq!(
        list_state_line(
            &with(progress(48, Some(230))),
            NOW,
            Some(&backup(Profile, "B.Two", BackupState::Running))
        ),
        "Backing up @b.two · posts 48 / 230"
    );
    assert_eq!(
        list_state_line(
            &with(progress(1, Some(2))),
            NOW,
            Some(&backup(
                Highlights,
                "b.two · Highlights",
                BackupState::Running
            ))
        ),
        "Backing up @b.two · highlights 1 / 2"
    );
    assert_eq!(
        list_state_line(
            &with(progress(1, None)),
            NOW,
            Some(&backup(Tagged, "b.two · Tagged", BackupState::Running))
        ),
        "Backing up @b.two · tagged posts 1"
    );
    // another profile's backup names no part
    assert_eq!(
        list_state_line(
            &with(progress(1230, Some(4000))),
            NOW,
            Some(&backup(Profile, "a.one", BackupState::Running))
        ),
        "Backing up @b.two · 1,230 / 4,000"
    );
    assert_eq!(
        list_state_line(
            &ProfileListView {
                index: 2,
                next_at: Some(NOW + 192_000),
                ..in_state(ListState::Waiting)
            },
            NOW,
            None
        ),
        "Next profile in 3:12"
    );
    let slowed = "Instagram asked TurboDL to slow down — going on at 18:40.";
    assert_eq!(
        list_state_line(
            &ProfileListView {
                next_at: Some(NOW + 900_000),
                message: Some(slowed.into()),
                ..in_state(ListState::SlowedDown)
            },
            NOW,
            None
        ),
        slowed
    );
    let said = |state, message: &str| ProfileListView {
        message: Some(message.into()),
        ..in_state(state)
    };
    assert_eq!(
        list_state_line(
            &said(ListState::RateLimited, "Slow down 3 times."),
            NOW,
            None
        ),
        "Slow down 3 times."
    );
    assert_eq!(
        list_state_line(&said(ListState::SignedOut, "Signed out."), NOW, None),
        "Signed out."
    );
    assert_eq!(
        list_state_line(&in_state(ListState::Stopped), NOW, None),
        "Stopped"
    );
    // stopped by something that went wrong: its reason
    assert_eq!(
        list_state_line(&said(ListState::Stopped, "The clock broke."), NOW, None),
        "Stopped: The clock broke."
    );
    let done = |username: &str, fetched| ProfileListRow {
        fetched: Some(fetched),
        ..row(username, ListRowState::Done)
    };
    let mut finished = ProfileListView {
        index: 3,
        rows: vec![
            done("a", 0),
            done("b", 2),
            ProfileListRow {
                note: Some("This account is private.".into()),
                ..row("c", ListRowState::Skipped)
            },
        ],
        ..in_state(ListState::Finished)
    };
    assert_eq!(
        list_state_line(&finished, NOW, None),
        "Finished: 2 backed up, 1 skipped"
    );
    finished.rows.push(ProfileListRow {
        note: Some("x".into()),
        ..row("d", ListRowState::Failed)
    });
    assert_eq!(
        list_state_line(&finished, NOW, None),
        "Finished: 2 backed up, 1 skipped, 1 failed"
    );
}

#[test]
fn offers_stop_while_the_list_goes_on_continue_and_close_once_it_stopped_close_once_finished() {
    let actions = |stop, continue_, sign_in, close| ListActions {
        stop,
        continue_,
        sign_in,
        close,
    };
    for state in [
        ListState::Running,
        ListState::Waiting,
        ListState::SlowedDown,
    ] {
        assert_eq!(list_actions(state), actions(true, false, false, false));
    }
    for state in [ListState::Stopped, ListState::RateLimited] {
        assert_eq!(list_actions(state), actions(false, true, false, true));
    }
    assert_eq!(
        list_actions(ListState::SignedOut),
        actions(false, true, true, true)
    );
    assert_eq!(
        list_actions(ListState::Finished),
        actions(false, false, false, true)
    );
}

#[test]
fn says_how_each_row_went() {
    let done = |files, fetched, note: Option<&str>| ProfileListRow {
        files,
        fetched: Some(fetched),
        note: note.map(str::to_string),
        ..row("a", ListRowState::Done)
    };
    assert_eq!(
        row_text(&done(Some(1204), 3, None)),
        "✓ @a — 1,204 files · 3 new"
    );
    assert_eq!(row_text(&done(Some(1), 1, None)), "✓ @a — 1 file · 1 new");
    // no total from the Profiles index (a highlights-only list)
    assert_eq!(row_text(&done(None, 4, None)), "✓ @a — 4 new");
    assert_eq!(
        row_text(&done(Some(6), 0, Some("Skipped 2 posts."))),
        "✓ @a — 6 files · 0 new · Skipped 2 posts."
    );
    let noted = |username: &str, state, note: &str| ProfileListRow {
        note: Some(note.into()),
        ..row(username, state)
    };
    assert_eq!(
        row_text(&noted(
            "b",
            ListRowState::Skipped,
            "This account is private."
        )),
        "⚠ @b — This account is private."
    );
    assert_eq!(
        row_text(&noted("c", ListRowState::Failed, "boom")),
        "✗ @c — boom"
    );
    assert_eq!(
        row_text(&row("d", ListRowState::Running)),
        "⏳ @d — running"
    );
    assert_eq!(row_text(&row("e", ListRowState::Waiting)), "· @e — waiting");
}

#[test]
fn puts_a_line_above_an_open_profile_while_a_list_is_unfinished() {
    assert_eq!(
        list_banner(Some(&list())).as_deref(),
        Some("List: 2 of 3 — @b.two")
    );
    let waiting = ProfileListView {
        index: 2,
        next_at: Some(NOW),
        ..in_state(ListState::Waiting)
    };
    assert_eq!(
        list_banner(Some(&waiting)).as_deref(),
        Some("List: 3 of 3 — @c.three")
    );
    let finished = ProfileListView {
        index: 3,
        ..in_state(ListState::Finished)
    };
    assert_eq!(list_banner(Some(&finished)), None);
    assert_eq!(list_banner(None), None);
}

#[test]
fn knows_the_unfinished_lists_own_backup_the_profile_it_is_at_whatever_the_part() {
    use BackupKind::*;
    for b in [
        backup(Profile, "B.Two", BackupState::RateLimited),
        backup(Highlights, "b.two · Highlights", BackupState::Stopped),
        backup(Tagged, "b.two · Tagged", BackupState::SignedOut),
    ] {
        // its slow-down wait: the list goes on with it by itself
        assert_eq!(
            list_owns_backup(&b, Some(&in_state(ListState::SlowedDown))),
            Some(Listed::Active)
        );
        assert_eq!(
            list_owns_backup(&b, Some(&in_state(ListState::Running))),
            Some(Listed::Active)
        );
        // stopped: its Continue is the list's
        for state in [
            ListState::Stopped,
            ListState::RateLimited,
            ListState::SignedOut,
        ] {
            assert_eq!(
                list_owns_backup(&b, Some(&in_state(state))),
                Some(Listed::Resumable)
            );
        }
    }
    // the profile before the one waiting to run, another profile, a collection, a finished list, no list
    let waiting = ProfileListView {
        next_at: Some(NOW),
        ..in_state(ListState::Waiting)
    };
    assert_eq!(
        list_owns_backup(
            &backup(Profile, "a.one", BackupState::Failed),
            Some(&waiting)
        ),
        None
    );
    let stopped = in_state(ListState::Stopped);
    assert_eq!(
        list_owns_backup(
            &backup(Profile, "other", BackupState::Stopped),
            Some(&stopped)
        ),
        None
    );
    assert_eq!(
        list_owns_backup(
            &backup(Collection, "b.two", BackupState::Stopped),
            Some(&stopped)
        ),
        None
    );
    let finished = ProfileListView {
        index: 3,
        ..in_state(ListState::Finished)
    };
    assert_eq!(
        list_owns_backup(
            &backup(Profile, "c.three", BackupState::Stopped),
            Some(&finished)
        ),
        None
    );
    assert_eq!(
        list_owns_backup(&backup(Profile, "b.two", BackupState::Stopped), None),
        None
    );
}

#[test]
fn sums_up_the_chosen_file_how_many_profiles_the_first_names_the_lines_that_arent_profiles() {
    assert_eq!(
        file_summary("list.txt", &parsed(&["a", "b"], Vec::new(), false)),
        "list.txt · 2 profiles"
    );
    assert_eq!(
        file_summary("one.txt", &parsed(&["a"], Vec::new(), false)),
        "one.txt · 1 profile"
    );
    assert_eq!(names_preview(&strings(&["a", "b"])), "@a, @b");
    let ten: Vec<String> = (0..10).map(|i| format!("u{i}")).collect();
    assert_eq!(
        names_preview(&ten),
        "@u0, @u1, @u2, @u3, @u4, @u5, @u6, @u7 +2 more"
    );
    assert_eq!(
        names_preview(&ten[..8]),
        "@u0, @u1, @u2, @u3, @u4, @u5, @u6, @u7"
    );
    let line = |line, text: &str| InvalidLine {
        line,
        text: text.into(),
    };
    assert_eq!(
        invalid_lines(&parsed(&["a"], vec![line(7, "not a name!")], false)),
        ["Line 7 isn't a profile: not a name!"]
    );
    let five = [2, 4, 6, 8, 9]
        .into_iter()
        .map(|n| line(n, &format!("x {n}")))
        .collect();
    assert_eq!(
        invalid_lines(&parsed(&[], five, false)),
        [
            "Line 2 isn't a profile: x 2",
            "Line 4 isn't a profile: x 4",
            "Line 6 isn't a profile: x 6",
            "and 2 more"
        ]
    );
}

#[test]
fn starts_a_list_only_with_a_file_of_profiles_a_right_wait_and_something_to_save() {
    let two = parsed(&["a", "b"], Vec::new(), false);
    let ok = ListStartInput {
        file: Some(&two),
        wait: (0.0, 0.0),
        options: DEFAULT_SAVE_OPTIONS,
        signed_in: true,
    };
    assert_eq!(list_start_problem(&ok), None);
    let problem = |input: ListStartInput| list_start_problem(&input);
    assert_eq!(
        problem(ListStartInput { file: None, ..ok }),
        Some("Choose a .txt file first.".into())
    );
    let many = parsed(&["a"], Vec::new(), true);
    assert_eq!(
        problem(ListStartInput {
            file: Some(&many),
            ..ok
        }),
        Some("A list can hold at most 1,000 profiles.".into())
    );
    let none = parsed(
        &[],
        vec![InvalidLine {
            line: 1,
            text: "x y".into(),
        }],
        false,
    );
    assert_eq!(
        problem(ListStartInput {
            file: Some(&none),
            ..ok
        }),
        Some("The file holds no profiles.".into())
    );
    let wait_words =
        Some("Waits are whole minutes from 0 to 1440, the most at least the least.".into());
    assert_eq!(
        problem(ListStartInput {
            wait: (5.0, 2.0),
            ..ok
        }),
        wait_words
    );
    // an empty field is no wait at all, not 0
    assert_eq!(
        problem(ListStartInput {
            wait: (wait_number(""), wait_number("3")),
            ..ok
        }),
        wait_words
    );
    assert_eq!(
        problem(ListStartInput {
            options: ProfileSaveOptions {
                photos: false,
                videos: false,
                ..DEFAULT_SAVE_OPTIONS
            },
            ..ok
        }),
        Some("Pick photos, videos or both.".into())
    );
    // tagged alone needs a session
    let tagged_only = ProfileSaveOptions {
        posts: false,
        highlights: false,
        tagged: true,
        ..DEFAULT_SAVE_OPTIONS
    };
    assert_eq!(
        problem(ListStartInput {
            options: tagged_only,
            ..ok
        }),
        None
    );
    assert_eq!(
        problem(ListStartInput {
            options: tagged_only,
            signed_in: false,
            ..ok
        }),
        Some("Pick at least one of posts, highlights and tagged posts.".into())
    );
    assert_eq!(wait_number(" 4 "), 4.0);
}

#[tokio::test]
async fn is_busy_only_while_an_action_runs_however_it_ends() {
    let seen = RefCell::new(Vec::new());
    let set_busy = |busy| seen.borrow_mut().push(busy);
    assert_eq!(while_busy(set_busy, async { Ok(()) }).await, Ok(()));
    assert_eq!(
        while_busy(set_busy, async {
            Err::<(), _>("Stop the list first.".to_string())
        })
        .await,
        Err("Stop the list first.".into())
    );
    assert_eq!(while_busy(set_busy, async { Ok(()) }).await, Ok(()));
    // the app's answer never came: its error is the action's
    assert_eq!(
        while_busy(set_busy, async {
            panic!("EBUSY: resource busy or locked");
            #[allow(unreachable_code)]
            Ok(())
        })
        .await,
        Err("EBUSY: resource busy or locked".into())
    );
    assert_eq!(
        *seen.borrow(),
        [true, false, true, false, true, false, true, false]
    );
}
