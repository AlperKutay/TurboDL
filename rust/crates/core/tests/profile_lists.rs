//! The app's one list of profiles to back up (TS `test/instagram/profile-lists.test.ts`), over fake deps: profile runs
//! that end as each case's script says, a clock that moves only when the test moves it, and what the list saved,
//! told and notified.
//!
//! The TS runner runs `start`'s first row inline, so its view shows that row running as `start` returns; the Rust one
//! starts its rows on a task of its own (a profile's job is only ever created there), so the first case looks for that
//! row running among the changes told.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Local, TimeZone, Utc};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::pacer::SLOW_DOWN;
use turbodl_core::instagram::profile_list::{
    ListProgress, ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
    is_profile_list_view, list_names, list_names_json, profile_list_from_json,
};
use turbodl_core::instagram::texts::profile_showed_nothing;
use turbodl_core::jobs::model::{Job, JobKind, JobProgress, JobReason, JobState};
use turbodl_core::jobs::profile_lists::{
    ListStart, ProfileLists, ProfileListsDeps, ProfileRun, ProgressSink, RunEnded,
};

const MIN: i64 = 60_000;
const OPTIONS: ProfileSaveOptions = ProfileSaveOptions {
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};
const RATE_LIMITED: &str = "Instagram asked TurboDL to slow down 3 times in a row. Continue later.";
const SIGNED_OUT: &str = "Instagram signed TurboDL out. Sign in, then continue.";
const PLAN: &str = "Backing up 3 posts, about 2 MB, 40 GB free on the drive.";

/// 4 Nov 2026, 18:25 UTC: where the fake clock starts.
fn t0() -> i64 {
    Utc.with_ymd_and_hms(2026, 11, 4, 18, 25, 0)
        .unwrap()
        .timestamp_millis()
}

/// HH:MM of an epoch time, local, as the slowed-down message shows it.
fn hhmm(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .unwrap()
        .format("%H:%M")
        .to_string()
}

fn slowed_message(at: i64) -> String {
    format!(
        "Instagram asked TurboDL to slow down \u{2014} going on at {}.",
        hhmm(at)
    )
}

// --- how a fake profile run ends ---

/// The job's fields a run ends with, and how many files it fetched.
#[derive(Clone, Default)]
struct Ends {
    state: Option<JobState>,
    reason: Option<JobReason>,
    error: Option<String>,
    limited: bool,
    warnings: Vec<String>,
    failed_items: u64,
    missed_items: Option<u64>,
    fetched: u64,
}

#[derive(Clone)]
enum Outcome {
    Ends(Ends),
    /// left going until the test ends or cancels it
    Hold,
    /// the run's end is an error, as a rejected promise
    Throw,
}

fn done() -> Outcome {
    Outcome::Ends(Ends {
        state: Some(JobState::Done),
        ..Ends::default()
    })
}

fn failed(reason: JobReason, error: &str) -> Ends {
    Ends {
        state: Some(JobState::Failed),
        reason: Some(reason),
        error: Some(error.into()),
        ..Ends::default()
    }
}

fn private() -> Outcome {
    Outcome::Ends(failed(JobReason::Private, "This account is private."))
}

fn slowed() -> Outcome {
    Outcome::Ends(failed(JobReason::RateLimited, SLOW_DOWN))
}

fn expired() -> Outcome {
    Outcome::Ends(failed(
        JobReason::SignInRequired,
        "Instagram signed TurboDL out. Sign in to Instagram again.",
    ))
}

fn nothing(username: &str) -> Outcome {
    Outcome::Ends(failed(JobReason::Error, &profile_showed_nothing(username)))
}

fn job_of(username: &str, ends: &Ends) -> Job {
    Job {
        id: format!("job-{username}"),
        url: format!("https://www.instagram.com/{username}/"),
        kind: JobKind::InstagramProfile,
        state: ends.state.unwrap_or(JobState::Done),
        reason: ends.reason,
        error: ends.error.clone(),
        limited: ends.limited.then_some(true),
        warnings: ends.warnings.clone(),
        files: Vec::new(),
        failed_items: ends.failed_items,
        missed_items: ends.missed_items,
        progress: JobProgress::default(),
        created_at: 0,
        ended_at: None,
    }
}

// --- the clock ---

struct Timer {
    id: usize,
    due: i64,
    end: oneshot::Sender<()>,
}

/// A clock that moves only when the test moves it: each wait ends at its own time, the earliest first; a cancel ends
/// it at once.
#[derive(Default)]
struct SteppedClock {
    now: Mutex<i64>,
    timers: Arc<Mutex<Vec<Timer>>>,
    waits: Mutex<Vec<i64>>,
    ids: AtomicUsize,
}

impl SteppedClock {
    fn now(&self) -> i64 {
        *self.now.lock().unwrap()
    }

    fn wait(&self, ms: u64, cancel: &CancellationToken) -> BoxFuture<'static, Result<(), String>> {
        let ms = ms as i64;
        self.waits.lock().unwrap().push(ms);
        let id = self.ids.fetch_add(1, Ordering::SeqCst);
        let (end, ended) = oneshot::channel();
        self.timers.lock().unwrap().push(Timer {
            id,
            due: self.now() + ms,
            end,
        });
        let (timers, cancel) = (self.timers.clone(), cancel.clone());
        async move {
            tokio::select! {
                _ = ended => Ok(()),
                () = cancel.cancelled() => {
                    timers.lock().unwrap().retain(|t| t.id != id);
                    Err("Cancelled.".to_string())
                }
            }
        }
        .boxed()
    }

    /// Ends the earliest wait, the clock moved to its time; false when nothing waits.
    fn step(&self) -> bool {
        let next = {
            let mut timers = self.timers.lock().unwrap();
            if timers.is_empty() {
                return false;
            }
            let at = (0..timers.len()).min_by_key(|&i| timers[i].due).unwrap();
            timers.remove(at)
        };
        {
            let mut now = self.now.lock().unwrap();
            *now = (*now).max(next.due);
        }
        let _ = next.end.send(());
        true
    }

    /// Moves the clock without ending any wait.
    fn advance(&self, ms: i64) {
        *self.now.lock().unwrap() += ms;
    }

    fn pending(&self) -> usize {
        self.timers.lock().unwrap().len()
    }

    fn waits(&self) -> Vec<i64> {
        self.waits.lock().unwrap().clone()
    }
}

// --- the fake deps ---

type EndRun = oneshot::Sender<Result<RunEnded, String>>;

struct FakeRun {
    username: String,
    options: ProfileSaveOptions,
    /// the clock's time when it started
    at: i64,
    cancelled: Arc<AtomicBool>,
    end: Arc<Mutex<Option<EndRun>>>,
    progress: ProgressSink,
}

impl FakeRun {
    fn end(&self, outcome: Outcome) {
        let Some(end) = self.end.lock().unwrap().take() else {
            return;
        };
        let _ = end.send(match outcome {
            Outcome::Throw => Err("The job couldn't start.".into()),
            Outcome::Ends(ends) => Ok(RunEnded {
                job: job_of(&self.username, &ends),
                fetched: ends.fetched,
            }),
            Outcome::Hold => unreachable!(),
        });
    }

    fn tell(&self, progress: JobProgress) {
        (self.progress)(&progress);
    }
}

#[derive(Default)]
struct Fake {
    clock: SteppedClock,
    runs: Mutex<Vec<Arc<FakeRun>>>,
    saved: Mutex<Vec<Option<ProfileListView>>>,
    changes: Mutex<Vec<Option<ProfileListView>>>,
    notes: Mutex<Vec<String>>,
    script: Mutex<HashMap<String, VecDeque<Outcome>>>,
    random: f64,
    randoms: AtomicUsize,
    totals: HashMap<String, u64>,
    load: Option<Value>,
    cancel_throws: bool,
    /// every wait fails at once, as a clock that broke
    clock_broke: AtomicBool,
    /// deleting the list's file fails
    undeletable: AtomicBool,
    /// runs inside `run_profile` with the run's progress sink, as a job's runner's first steps do
    starting: Mutex<Option<StartingHook>>,
    /// hears every change told, after it is kept
    changing: Mutex<Option<ChangeHook>>,
}

type StartingHook = Arc<dyn Fn(&ProgressSink) + Send + Sync>;
type ChangeHook = Arc<dyn Fn(Option<&ProfileListView>) + Send + Sync>;

impl ProfileListsDeps for Fake {
    fn run_profile(
        &self,
        username: &str,
        options: &ProfileSaveOptions,
        progress: ProgressSink,
    ) -> ProfileRun {
        let (end, ended) = oneshot::channel();
        let run = Arc::new(FakeRun {
            username: username.into(),
            options: *options,
            at: self.clock.now(),
            cancelled: Arc::default(),
            end: Arc::new(Mutex::new(Some(end))),
            progress,
        });
        self.runs.lock().unwrap().push(run.clone());
        let starting = self.starting.lock().unwrap().clone();
        if let Some(starting) = starting {
            starting(&run.progress);
        }
        let next = self
            .script
            .lock()
            .unwrap()
            .get_mut(username)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(done);
        if !matches!(next, Outcome::Hold) {
            run.end(next);
        }
        let cancel_throws = self.cancel_throws;
        ProfileRun {
            ended: async move { ended.await.unwrap_or_else(|_| Err("dropped".into())) }.boxed(),
            cancel: Arc::new(move || {
                // as cancelling a job that has ended may
                if cancel_throws {
                    return Err("This job has ended.".into());
                }
                run.cancelled.store(true, Ordering::SeqCst);
                run.end(Outcome::Ends(Ends {
                    state: Some(JobState::Cancelled),
                    ..Ends::default()
                }));
                Ok(())
            }),
        }
    }

    fn wait(&self, ms: u64, cancel: &CancellationToken) -> BoxFuture<'static, Result<(), String>> {
        if self.clock_broke.load(Ordering::SeqCst) {
            return async { Err("The clock broke.".to_string()) }.boxed();
        }
        self.clock.wait(ms, cancel)
    }

    fn now(&self) -> i64 {
        self.clock.now()
    }

    fn random(&self) -> f64 {
        self.randoms.fetch_add(1, Ordering::SeqCst);
        self.random
    }

    fn load(&self) -> Option<Value> {
        self.load.clone()
    }

    fn save(&self, list: Option<&ProfileListView>) -> Result<(), String> {
        if list.is_none() && self.undeletable.load(Ordering::SeqCst) {
            return Err("EBUSY: resource busy or locked".into());
        }
        self.saved.lock().unwrap().push(list.cloned());
        Ok(())
    }

    fn on_change(&self, list: Option<&ProfileListView>) {
        self.changes.lock().unwrap().push(list.cloned());
        let changing = self.changing.lock().unwrap().clone();
        if let Some(changing) = changing {
            changing(list);
        }
    }

    fn notify(&self, text: &str) {
        self.notes.lock().unwrap().push(text.into());
    }

    fn saved_total(&self, username: &str) -> Option<u64> {
        self.totals.get(username).copied()
    }
}

#[derive(Default)]
struct Setup {
    script: Vec<(&'static str, Vec<Outcome>)>,
    random: Option<f64>,
    totals: Vec<(&'static str, u64)>,
    load: Option<Value>,
    cancel_throws: bool,
}

struct Harness {
    fake: Arc<Fake>,
    lists: ProfileLists,
}

fn harness(o: Setup) -> Harness {
    let fake = Arc::new(Fake {
        script: Mutex::new(
            o.script
                .into_iter()
                .map(|(name, outcomes)| (name.to_string(), outcomes.into()))
                .collect(),
        ),
        random: o.random.unwrap_or(0.5),
        totals: o
            .totals
            .into_iter()
            .map(|(name, n)| (name.to_string(), n))
            .collect(),
        load: o.load,
        cancel_throws: o.cancel_throws,
        clock: SteppedClock {
            now: Mutex::new(t0()),
            ..SteppedClock::default()
        },
        ..Fake::default()
    });
    let lists = ProfileLists::new(fake.clone());
    Harness { fake, lists }
}

impl Harness {
    fn start(&self, usernames: &[&str], wait: (u32, u32)) -> Result<(), String> {
        self.lists.start(ListStart {
            name: "friends.txt".into(),
            usernames: usernames.iter().map(|s| s.to_string()).collect(),
            options: OPTIONS,
            wait: ListWait {
                min: wait.0,
                max: wait.1,
            },
        })
    }

    fn view(&self) -> ProfileListView {
        self.lists.view().expect("a list")
    }

    fn run(&self, at: usize) -> Arc<FakeRun> {
        self.fake.runs.lock().unwrap()[at].clone()
    }

    /// Who ran, and when (minutes after T0).
    fn ran_at(&self) -> Vec<(String, i64)> {
        self.fake
            .runs
            .lock()
            .unwrap()
            .iter()
            .map(|r| (r.username.clone(), (r.at - t0()) / MIN))
            .collect()
    }

    fn ran(&self) -> Vec<String> {
        self.ran_at().into_iter().map(|(name, _)| name).collect()
    }

    fn saved(&self) -> Vec<Option<ProfileListView>> {
        self.fake.saved.lock().unwrap().clone()
    }

    fn changes(&self) -> Vec<Option<ProfileListView>> {
        self.fake.changes.lock().unwrap().clone()
    }

    fn notes(&self) -> Vec<String> {
        self.fake.notes.lock().unwrap().clone()
    }

    fn row_states(&self) -> Vec<ListRowState> {
        self.view().rows.iter().map(|r| r.state).collect()
    }

    /// Runs the list on, moving the clock through each wait, until nothing is left to run but a held profile.
    async fn settle(&self) {
        for _ in 0..200 {
            flush().await;
            if !self.fake.clock.step() {
                return;
            }
        }
        panic!("the list never settled");
    }
}

/// Lets everything that is ready run (the clock doesn't move).
async fn flush() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

fn ran(list: &[(&str, i64)]) -> Vec<(String, i64)> {
    list.iter().map(|(n, m)| (n.to_string(), *m)).collect()
}

fn row(username: &str, state: ListRowState) -> ProfileListRow {
    ProfileListRow {
        username: username.into(),
        state,
        note: None,
        files: None,
        fetched: None,
    }
}

fn done_row(
    username: &str,
    files: Option<u64>,
    fetched: u64,
    note: Option<&str>,
) -> ProfileListRow {
    ProfileListRow {
        files,
        fetched: Some(fetched),
        note: note.map(str::to_string),
        ..row(username, ListRowState::Done)
    }
}

fn noted(username: &str, state: ListRowState, note: &str) -> ProfileListRow {
    ProfileListRow {
        note: Some(note.into()),
        ..row(username, state)
    }
}

fn states(list: &ProfileListView) -> Vec<ListRowState> {
    list.rows.iter().map(|r| r.state).collect()
}

use ListRowState::{Done as RDone, Failed as RFailed, Skipped as RSkipped, Waiting as RWaiting};

// --- ProfileLists ---

#[tokio::test]
async fn backs_up_every_profile_in_order_with_a_random_wait_between_them() {
    let h = harness(Setup {
        script: vec![
            (
                "first.one",
                vec![Outcome::Ends(Ends {
                    state: Some(JobState::Done),
                    limited: true,
                    fetched: 2,
                    warnings: vec![
                        PLAN.into(),
                        "This profile has no highlights.".into(),
                        "1 post is shown only to signed-in visitors; sign in to save them.".into(),
                    ],
                    ..Ends::default()
                })],
            ),
            (
                "second.one",
                vec![Outcome::Ends(Ends {
                    state: Some(JobState::Done),
                    warnings: vec![PLAN.into()],
                    ..Ends::default()
                })],
            ),
        ],
        totals: vec![("first.one", 12), ("second.one", 5)],
        ..Setup::default()
    });
    assert_eq!(
        h.start(&["first.one", "second.one", "third.one"], (2, 4)),
        Ok(())
    );
    let first = h.view();
    assert_eq!(
        (
            first.name.as_str(),
            first.index,
            first.state,
            first.options,
            first.wait
        ),
        (
            "friends.txt",
            0,
            ListState::Running,
            OPTIONS,
            ListWait { min: 2, max: 4 }
        )
    );
    h.settle().await;
    // its first row ran at once (the change after the start's)
    assert_eq!(
        states(h.changes()[1].as_ref().unwrap()),
        [ListRowState::Running, RWaiting, RWaiting]
    );
    // no wait before the first or after the last; random 0.5 of 2–4 minutes: 3 minutes each
    assert_eq!(
        h.ran_at(),
        ran(&[("first.one", 0), ("second.one", 3), ("third.one", 6)])
    );
    assert_eq!(h.fake.clock.waits(), [3 * MIN, 3 * MIN]);
    let options: Vec<ProfileSaveOptions> = h
        .fake
        .runs
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.options)
        .collect();
    assert_eq!(options, [OPTIONS, OPTIONS, OPTIONS]);
    let view = h.view();
    assert_eq!(view.state, ListState::Finished);
    assert_eq!(view.index, 3);
    assert_eq!(view.next_at, None);
    assert_eq!(view.progress, None);
    assert_eq!(
        view.rows,
        [
            // the plan's warning is news only before the start: the last other warning is the row's note
            done_row(
                "first.one",
                Some(12),
                2,
                Some("1 post is shown only to signed-in visitors; sign in to save them.")
            ),
            done_row("second.one", Some(5), 0, None),
            // no Profiles entry for it: no total
            done_row("third.one", None, 0, None),
        ]
    );
    assert_eq!(
        h.notes(),
        ["Profile list finished: 3 backed up, 0 skipped."]
    );
    // every change is saved and told, as plain JSON
    assert_eq!(h.changes(), h.saved());
    assert_eq!(h.saved().last().unwrap().as_ref(), Some(&view));
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(profile_list_from_json(&json).as_ref(), Some(&view));
    // the wait is shown as such, until a time drawn once
    let waiting: Vec<ProfileListView> = h
        .changes()
        .into_iter()
        .flatten()
        .filter(|v| v.state == ListState::Waiting)
        .collect();
    assert!(!waiting.is_empty());
    assert_eq!(
        (waiting[0].index, waiting[0].next_at, states(&waiting[0])),
        (1, Some(t0() + 3 * MIN), vec![RDone, RWaiting, RWaiting])
    );
    assert_eq!(h.fake.randoms.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn skips_private_profiles_and_profiles_that_showed_nothing_and_goes_on() {
    let h = harness(Setup {
        script: vec![
            ("shut.door", vec![private()]),
            // the error names the profile as Instagram's address does, lowercased
            ("No.Such.One", vec![nothing("no.such.one")]),
            (
                "broken.one",
                vec![Outcome::Ends(Ends {
                    failed_items: 2,
                    ..failed(JobReason::Error, "The backup failed.")
                })],
            ),
        ],
        ..Setup::default()
    });
    h.start(
        &[
            "first.one",
            "shut.door",
            "No.Such.One",
            "broken.one",
            "last.one",
        ],
        (0, 0),
    )
    .unwrap();
    h.settle().await;
    assert_eq!(
        h.ran(),
        [
            "first.one",
            "shut.door",
            "No.Such.One",
            "broken.one",
            "last.one"
        ]
    );
    assert_eq!(
        h.view().rows,
        [
            done_row("first.one", None, 0, None),
            noted("shut.door", RSkipped, "This account is private."),
            noted(
                "No.Such.One",
                RSkipped,
                &profile_showed_nothing("no.such.one")
            ),
            // posts it couldn't save before it broke don't make it a partial backup
            noted("broken.one", RFailed, "The backup failed."),
            done_row("last.one", None, 0, None),
        ]
    );
    assert_eq!(h.view().state, ListState::Finished);
    assert_eq!(
        h.notes(),
        ["Profile list finished: 2 backed up, 2 skipped, 1 failed."]
    );
}

#[tokio::test]
async fn counts_a_profile_whose_backups_couldnt_save_some_posts_as_backed_up_with_the_jobs_words() {
    let missed = "2 posts couldn't be saved; they're tried again on the next run.";
    let h = harness(Setup {
        script: vec![(
            "some.missed",
            vec![Outcome::Ends(Ends {
                failed_items: 2,
                missed_items: Some(2),
                fetched: 5,
                ..failed(JobReason::Error, missed)
            })],
        )],
        totals: vec![("some.missed", 40)],
        ..Setup::default()
    });
    h.start(&["some.missed", "next.one"], (0, 0)).unwrap();
    h.settle().await;
    assert_eq!(
        h.view().rows,
        [
            done_row("some.missed", Some(40), 5, Some(missed)),
            done_row("next.one", None, 0, None),
        ]
    );
    assert_eq!(
        h.notes(),
        ["Profile list finished: 2 backed up, 0 skipped."]
    );
}

#[tokio::test]
async fn fails_a_profile_whose_run_broke_and_goes_on() {
    let h = harness(Setup {
        script: vec![("first.one", vec![Outcome::Throw])],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (0, 0)).unwrap();
    h.settle().await;
    assert_eq!(
        h.view().rows,
        [
            noted("first.one", RFailed, "The job couldn't start."),
            done_row("second.one", None, 0, None),
        ]
    );
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn stops_with_the_reason_and_says_so_when_its_run_breaks() {
    let h = harness(Setup::default());
    h.fake.clock_broke.store(true, Ordering::SeqCst);
    h.start(&["first.one", "second.one"], (1, 1)).unwrap();
    flush().await;
    let view = h.view();
    assert_eq!(
        (
            view.state,
            view.index,
            view.message.as_deref(),
            states(&view)
        ),
        (
            ListState::Stopped,
            1,
            Some("The clock broke."),
            vec![RDone, RWaiting]
        )
    );
    assert_eq!(h.saved().last().unwrap().as_ref(), Some(&view));
    assert_eq!(h.changes().last().unwrap().as_ref(), Some(&view));
    assert_eq!(
        h.notes(),
        ["Profile list stopped: something went wrong; continue it in TurboDL."]
    );
    // Continue goes on, the reason gone
    h.fake.clock_broke.store(false, Ordering::SeqCst);
    assert_eq!(h.lists.continue_list(None), Ok(()));
    assert_eq!(h.view().message, None);
    h.settle().await;
    assert_eq!(
        (h.view().state, h.row_states()),
        (ListState::Finished, vec![RDone, RDone])
    );
}

#[tokio::test]
async fn waits_15_minutes_on_a_slow_down_and_runs_the_same_profile_again() {
    let h = harness(Setup {
        script: vec![("first.one", vec![slowed(), done()])],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (0, 0)).unwrap();
    flush().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.index, view.next_at, view.message.clone()),
        (
            ListState::SlowedDown,
            0,
            Some(t0() + 15 * MIN),
            Some(slowed_message(t0() + 15 * MIN))
        )
    );
    assert_eq!(
        view.rows,
        [row("first.one", RWaiting), row("second.one", RWaiting)]
    );
    h.settle().await;
    assert_eq!(
        h.ran_at(),
        ran(&[("first.one", 0), ("first.one", 15), ("second.one", 15)])
    );
    assert_eq!(h.fake.clock.waits(), [15 * MIN]);
    assert_eq!(
        (h.view().state, h.row_states()),
        (ListState::Finished, vec![RDone, RDone])
    );
    assert_eq!(h.view().message, None);
}

#[tokio::test]
async fn stops_after_3_slow_downs_in_a_row_and_continue_counts_them_anew() {
    let h = harness(Setup {
        script: vec![(
            "first.one",
            vec![slowed(), slowed(), slowed(), slowed(), done()],
        )],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (0, 0)).unwrap();
    h.settle().await;
    assert_eq!(
        h.ran_at(),
        ran(&[("first.one", 0), ("first.one", 15), ("first.one", 30)])
    );
    let view = h.view();
    assert_eq!(
        (
            view.state,
            view.index,
            view.message.as_deref(),
            states(&view)
        ),
        (
            ListState::RateLimited,
            0,
            Some(RATE_LIMITED),
            vec![RWaiting, RWaiting]
        )
    );
    assert_eq!(view.next_at, None);
    assert_eq!(h.fake.clock.pending(), 0);
    // a list that stops by itself says so
    assert_eq!(
        h.notes(),
        ["Profile list stopped: Instagram asked TurboDL to slow down 3 times in a row."]
    );
    // Continue runs the same profile at once; the next slow-down is the first of a new count
    assert_eq!(h.lists.continue_list(None), Ok(()));
    flush().await;
    assert_eq!((h.view().state, h.view().index), (ListState::SlowedDown, 0));
    h.settle().await;
    assert_eq!(
        h.ran_at(),
        ran(&[
            ("first.one", 0),
            ("first.one", 15),
            ("first.one", 30),
            ("first.one", 30),
            ("first.one", 45),
            ("second.one", 45)
        ])
    );
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn counts_slow_downs_in_a_row_anew_after_a_done_row() {
    let h = harness(Setup {
        script: vec![
            ("first.one", vec![slowed(), slowed(), done()]),
            ("second.one", vec![slowed(), done()]),
        ],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (0, 0)).unwrap();
    h.settle().await;
    assert_eq!(
        h.ran_at(),
        ran(&[
            ("first.one", 0),
            ("first.one", 15),
            ("first.one", 30),
            ("second.one", 30),
            ("second.one", 45)
        ])
    );
    assert_eq!(
        (h.view().state, h.row_states()),
        (ListState::Finished, vec![RDone, RDone])
    );
    assert!(
        !h.changes()
            .iter()
            .flatten()
            .any(|v| v.state == ListState::RateLimited)
    );
}

#[tokio::test]
async fn treats_three_profiles_in_a_row_that_showed_nothing_as_a_slow_down() {
    let h = harness(Setup {
        script: vec![
            ("gone.one", vec![nothing("gone.one")]),
            ("gone.two", vec![nothing("gone.two")]),
            ("slow.three", vec![nothing("slow.three"), done()]),
        ],
        ..Setup::default()
    });
    h.start(&["gone.one", "gone.two", "slow.three", "last.one"], (0, 0))
        .unwrap();
    flush().await;
    // the first two stay skipped; the third is taken as Instagram pushing back
    let view = h.view();
    assert_eq!(
        (view.state, view.index, view.next_at, view.message.clone()),
        (
            ListState::SlowedDown,
            2,
            Some(t0() + 15 * MIN),
            Some(slowed_message(t0() + 15 * MIN))
        )
    );
    assert_eq!(states(&view), [RSkipped, RSkipped, RWaiting, RWaiting]);
    assert_eq!(view.rows[2].username, "slow.three");
    h.settle().await;
    assert_eq!(
        h.ran_at(),
        ran(&[
            ("gone.one", 0),
            ("gone.two", 0),
            ("slow.three", 0),
            ("slow.three", 15),
            ("last.one", 15)
        ])
    );
    assert_eq!(h.row_states(), [RSkipped, RSkipped, RDone, RDone]);
    assert_eq!(
        h.notes(),
        ["Profile list finished: 2 backed up, 2 skipped."]
    );
}

#[tokio::test]
async fn skips_a_profile_that_shows_nothing_again_after_that_wait_without_stopping_the_list() {
    let names = [
        "typo.one",
        "typo.two",
        "typo.three",
        "typo.four",
        "typo.five",
        "real.one",
    ];
    let h = harness(Setup {
        script: names[..5]
            .iter()
            .map(|n| (*n, vec![nothing(n), nothing(n)]))
            .collect(),
        ..Setup::default()
    });
    h.start(&names, (0, 0)).unwrap();
    h.settle().await;
    // three misspelled names: one 15-minute wait, all three skipped; both counts start over, so two more are just skipped
    assert_eq!(h.fake.clock.waits(), [15 * MIN]);
    assert_eq!(
        h.ran_at(),
        ran(&[
            ("typo.one", 0),
            ("typo.two", 0),
            ("typo.three", 0),
            ("typo.three", 15),
            ("typo.four", 15),
            ("typo.five", 15),
            ("real.one", 15)
        ])
    );
    let mut expected: Vec<ProfileListRow> = names[..5]
        .iter()
        .map(|n| noted(n, RSkipped, &profile_showed_nothing(n)))
        .collect();
    expected.push(done_row("real.one", None, 0, None));
    assert_eq!(h.view().rows, expected);
    assert_eq!(h.view().state, ListState::Finished);
    assert_eq!(
        h.notes(),
        ["Profile list finished: 1 backed up, 5 skipped."]
    );
}

#[tokio::test]
async fn stops_the_list_when_the_session_expired_and_continue_runs_that_row() {
    let h = harness(Setup {
        script: vec![("second.one", vec![expired(), done()])],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one", "third.one"], (2, 4))
        .unwrap();
    h.settle().await;
    let view = h.view();
    assert_eq!(
        (
            view.state,
            view.index,
            view.message.as_deref(),
            states(&view)
        ),
        (
            ListState::SignedOut,
            1,
            Some(SIGNED_OUT),
            vec![RDone, RWaiting, RWaiting]
        )
    );
    assert_eq!(view.next_at, None);
    assert_eq!(h.fake.clock.pending(), 0);
    assert_eq!(
        h.notes(),
        ["Profile list stopped: Instagram signed TurboDL out."]
    );
    h.fake.clock.advance(60 * MIN);
    assert_eq!(h.lists.continue_list(None), Ok(()));
    h.settle().await;
    // that row at once (it waited before its first run), then the next one after its wait
    assert_eq!(
        h.ran_at(),
        ran(&[
            ("first.one", 0),
            ("second.one", 3),
            ("second.one", 63),
            ("third.one", 66)
        ])
    );
    assert_eq!(
        (h.view().state, h.row_states()),
        (ListState::Finished, vec![RDone, RDone, RDone])
    );
    assert_eq!(h.view().message, None);
    assert_eq!(
        h.notes(),
        [
            "Profile list stopped: Instagram signed TurboDL out.",
            "Profile list finished: 3 backed up, 0 skipped."
        ]
    );
}

#[tokio::test]
async fn shows_the_running_profiles_progress_and_stops_it_continue_runs_it_again() {
    let h = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold, done()])],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (0, 0)).unwrap();
    flush().await;
    let saved_before = h.saved().len();
    h.run(0).tell(JobProgress {
        done: 4,
        total: Some(10),
        bytes: Some(1000),
        note: Some("Signed out: reading each post from its own page".into()),
        ..JobProgress::default()
    });
    h.run(0).tell(JobProgress {
        done: 5,
        total: Some(10),
        ..JobProgress::default()
    });
    let five = ListProgress {
        done: 5,
        total: Some(10),
        note: None,
    };
    assert_eq!(h.view().progress, Some(five.clone()));
    // progress is told, not saved: a list loaded later drops it anyway
    let changes = h.changes();
    assert_eq!(
        changes[changes.len() - 2].as_ref().unwrap().progress,
        Some(ListProgress {
            done: 4,
            total: Some(10),
            note: Some("Signed out: reading each post from its own page".into()),
        })
    );
    assert_eq!(
        changes.last().unwrap().as_ref().unwrap().progress,
        Some(five)
    );
    assert_eq!(h.saved().len(), saved_before);
    assert!(!h.saved().iter().flatten().any(|v| v.progress.is_some()));
    h.lists.stop().await;
    assert!(h.run(0).cancelled.load(Ordering::SeqCst));
    let view = h.view();
    assert_eq!(
        (view.state, view.index, states(&view)),
        (ListState::Stopped, 0, vec![RWaiting, RWaiting])
    );
    assert_eq!(view.progress, None);
    assert_eq!(h.saved().last().unwrap().as_ref(), Some(&view));
    assert_eq!(h.lists.continue_list(None), Ok(()));
    h.settle().await;
    assert_eq!(
        h.ran_at(),
        ran(&[("first.one", 0), ("first.one", 0), ("second.one", 0)])
    );
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn stops_the_list_when_its_running_profile_is_stopped_elsewhere() {
    let h = harness(Setup {
        script: vec![(
            "first.one",
            vec![Outcome::Ends(Ends {
                state: Some(JobState::Cancelled),
                reason: Some(JobReason::Stopped),
                error: Some("The backup was stopped in TurboDL.".into()),
                ..Ends::default()
            })],
        )],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (0, 0)).unwrap();
    h.settle().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.index, states(&view)),
        (ListState::Stopped, 0, vec![RWaiting, RWaiting])
    );
    assert_eq!(h.ran().len(), 1);
}

#[tokio::test]
async fn continues_after_a_stop_in_a_wait_without_running_a_profile_twice_or_waiting_twice() {
    let h = harness(Setup::default());
    h.start(&["first.one", "second.one"], (2, 4)).unwrap();
    flush().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.index, view.next_at),
        (ListState::Waiting, 1, Some(t0() + 3 * MIN))
    );
    h.lists.stop().await;
    assert_eq!(h.fake.clock.pending(), 0);
    let view = h.view();
    assert_eq!(
        (view.state, view.index, view.next_at, states(&view)),
        (
            ListState::Stopped,
            1,
            Some(t0() + 3 * MIN),
            vec![RDone, RWaiting]
        )
    );
    h.fake.clock.advance(MIN);
    assert_eq!(h.lists.continue_list(None), Ok(()));
    let view = h.view();
    assert_eq!(
        (view.state, view.next_at),
        (ListState::Waiting, Some(t0() + 3 * MIN))
    );
    h.settle().await;
    // the rest of the wait drawn before the stop, then the second profile; the first isn't run again
    assert_eq!(h.fake.clock.waits(), [3 * MIN, 2 * MIN]);
    assert_eq!(h.ran_at(), ran(&[("first.one", 0), ("second.one", 3)]));
    assert_eq!(h.fake.randoms.load(Ordering::SeqCst), 1);
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn runs_on_at_once_when_a_stored_wait_has_passed_by_continue() {
    let h = harness(Setup::default());
    h.start(&["first.one", "second.one"], (2, 4)).unwrap();
    flush().await;
    h.lists.stop().await;
    h.fake.clock.advance(10 * MIN);
    h.lists.continue_list(None).unwrap();
    h.settle().await;
    assert_eq!(h.fake.clock.waits(), [3 * MIN]);
    assert_eq!(h.ran_at(), ran(&[("first.one", 0), ("second.one", 10)]));
}

#[tokio::test]
async fn stops_in_a_slow_downs_wait_and_keeps_its_time() {
    let h = harness(Setup {
        script: vec![("first.one", vec![slowed(), done()])],
        ..Setup::default()
    });
    h.start(&["first.one"], (0, 0)).unwrap();
    flush().await;
    h.lists.stop().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.index, view.next_at),
        (ListState::Stopped, 0, Some(t0() + 15 * MIN))
    );
    assert_eq!(view.message, None);
    h.lists.continue_list(None).unwrap();
    h.settle().await;
    assert_eq!(h.ran_at(), ran(&[("first.one", 0), ("first.one", 15)]));
}

#[tokio::test]
async fn keeps_a_profile_that_ended_as_stop_came_the_list_stops_before_the_next_one_or_finishes_after_the_last()
 {
    let h = harness(Setup {
        script: vec![
            ("first.one", vec![Outcome::Hold]),
            ("second.one", vec![Outcome::Hold]),
        ],
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (2, 4)).unwrap();
    flush().await;
    h.run(0).end(done());
    h.lists.stop().await;
    // its run had ended: the cancel came too late to change anything
    assert!(h.run(0).cancelled.load(Ordering::SeqCst));
    let view = h.view();
    assert_eq!(
        (view.state, view.index, view.next_at, states(&view)),
        (
            ListState::Stopped,
            1,
            Some(t0() + 3 * MIN),
            vec![RDone, RWaiting]
        )
    );
    assert_eq!(h.fake.clock.pending(), 0);
    h.lists.continue_list(None).unwrap();
    h.settle().await;
    h.run(1).end(done());
    h.lists.stop().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.index, states(&view)),
        (ListState::Finished, 2, vec![RDone, RDone])
    );
    assert_eq!(
        h.notes(),
        ["Profile list finished: 2 backed up, 0 skipped."]
    );
}

#[tokio::test]
async fn still_stops_when_cancelling_a_profiles_run_that_has_just_ended_throws() {
    let h = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold])],
        cancel_throws: true,
        ..Setup::default()
    });
    h.start(&["first.one", "second.one"], (2, 4)).unwrap();
    flush().await;
    h.run(0).end(done());
    h.lists.stop().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.index, states(&view)),
        (ListState::Stopped, 1, vec![RDone, RWaiting])
    );
    assert_eq!(h.fake.clock.pending(), 0);
}

#[tokio::test]
async fn brings_a_stored_time_to_go_on_back_to_the_lists_longest_wait_on_load_and_on_continue() {
    // saved while the clock was days ahead
    let load = ProfileListView {
        name: "friends.txt".into(),
        rows: vec![
            done_row("first.one", None, 0, None),
            row("second.one", RWaiting),
        ],
        index: 1,
        state: ListState::Waiting,
        next_at: Some(t0() + 3 * 24 * 60 * MIN),
        message: None,
        options: OPTIONS,
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    };
    let loaded = harness(Setup {
        load: Some(serde_json::to_value(&load).unwrap()),
        ..Setup::default()
    });
    let view = loaded.view();
    assert_eq!(
        (view.state, view.next_at),
        (ListState::Stopped, Some(t0() + 15 * MIN))
    );
    loaded.lists.continue_list(None).unwrap();
    loaded.settle().await;
    assert_eq!(loaded.fake.clock.waits(), [15 * MIN]);
    assert_eq!(loaded.ran_at(), ran(&[("second.one", 15)]));

    // a clock set back a day after a stop: Continue waits the list's longest wait, not a day and more
    let h = harness(Setup::default());
    h.start(&["first.one", "second.one"], (30, 60)).unwrap();
    flush().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.next_at),
        (ListState::Waiting, Some(t0() + 45 * MIN))
    );
    h.lists.stop().await;
    h.fake.clock.advance(-24 * 60 * MIN);
    assert_eq!(h.lists.continue_list(None), Ok(()));
    let view = h.view();
    assert_eq!(
        (view.state, view.next_at),
        (ListState::Waiting, Some(t0() - 24 * 60 * MIN + 60 * MIN))
    );
    h.settle().await;
    assert_eq!(h.fake.clock.waits(), [45 * MIN, 60 * MIN]);
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn never_takes_up_a_loaded_list_that_hasnt_a_lists_shape() {
    let h = harness(Setup {
        load: Some(
            json!({ "name": "friends.txt", "rows": "first.one", "index": 0, "state": "stopped" }),
        ),
        ..Setup::default()
    });
    assert_eq!(h.lists.view(), None);
    assert_eq!(
        h.lists.continue_list(None),
        Err("There is no list.".to_string())
    );
    assert_eq!(h.start(&["first.one"], (0, 0)), Ok(()));
}

#[tokio::test]
async fn does_nothing_on_stop_without_a_running_list() {
    let h = harness(Setup::default());
    h.lists.stop().await;
    assert_eq!(h.lists.view(), None);
    assert!(h.saved().is_empty());
}

#[tokio::test]
async fn loads_an_unfinished_list_as_stopped() {
    for state in [
        ListState::Running,
        ListState::Waiting,
        ListState::SlowedDown,
    ] {
        let mut load = json!({
            "name": "friends.txt",
            "rows": [
                { "username": "first.one", "state": "done", "files": 3, "fetched": 3 },
                { "username": "second.one", "state": if state == ListState::Running { "running" } else { "waiting" } },
                { "username": "third.one", "state": "waiting" },
            ],
            "index": 1,
            "state": state,
            "options": OPTIONS,
            "wait": { "min": 0, "max": 0 },
        });
        if state == ListState::Running {
            load["progress"] = json!({ "done": 2, "total": 9 });
        } else {
            load["nextAt"] = json!(t0() + 5 * MIN);
        }
        if state == ListState::SlowedDown {
            load["message"] = json!(slowed_message(t0() + 5 * MIN));
        }
        let h = harness(Setup {
            load: Some(load),
            ..Setup::default()
        });
        let view = h.view();
        assert_eq!(
            (view.state, view.index, states(&view), view.rows[0].files),
            (
                ListState::Stopped,
                1,
                vec![RDone, RWaiting, RWaiting],
                Some(3)
            )
        );
        assert_eq!(view.progress, None);
        assert_eq!(view.message, None);
        // nothing runs on its own
        flush().await;
        assert!(h.ran().is_empty());
        assert_eq!(h.fake.clock.pending(), 0);
        // Continue goes on from the row it was at, after a wait it had
        h.lists.continue_list(None).unwrap();
        h.settle().await;
        let after = if state == ListState::Running { 0 } else { 5 };
        assert_eq!(
            h.ran_at(),
            ran(&[("second.one", after), ("third.one", after)])
        );
        assert_eq!(h.view().state, ListState::Finished);
    }
}

#[tokio::test]
async fn ignores_a_corrupt_list_file() {
    let h = harness(Setup {
        load: None,
        ..Setup::default()
    });
    assert_eq!(h.lists.view(), None);
    assert_eq!(h.start(&["first.one"], (0, 0)), Ok(()));
    h.settle().await;
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn keeps_a_loaded_list_that_stopped_on_its_own_as_it_was() {
    let load = ProfileListView {
        name: "friends.txt".into(),
        rows: vec![row("first.one", RWaiting)],
        index: 0,
        state: ListState::RateLimited,
        next_at: None,
        message: Some(RATE_LIMITED.into()),
        options: OPTIONS,
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    };
    let h = harness(Setup {
        load: Some(serde_json::to_value(&load).unwrap()),
        ..Setup::default()
    });
    assert_eq!(h.lists.view(), Some(load));
}

#[tokio::test]
async fn refuses_a_second_list_while_one_is_unfinished() {
    let h = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold])],
        ..Setup::default()
    });
    h.start(&["first.one"], (0, 0)).unwrap();
    flush().await;
    let refused = Err("Close the list that is there first.".to_string());
    assert_eq!(h.start(&["second.one"], (0, 0)), refused);
    h.lists.stop().await;
    assert_eq!(h.start(&["second.one"], (0, 0)), refused);
    assert_eq!(h.lists.close(), Ok(()));
    assert_eq!(h.start(&["second.one"], (0, 0)), Ok(()));
    h.settle().await;
    assert_eq!(h.view().state, ListState::Finished);
    // a finished list makes way for the next one
    assert_eq!(h.start(&["third.one"], (0, 0)), Ok(()));
    h.settle().await;
    let view = h.view();
    assert_eq!(
        (view.state, view.rows.clone()),
        (
            ListState::Finished,
            vec![done_row("third.one", None, 0, None)]
        )
    );
    assert_eq!(h.ran(), ["first.one", "second.one", "third.one"]);
}

#[tokio::test]
async fn refuses_close_while_running_and_closes_a_finished_or_stopped_list() {
    let h = harness(Setup {
        script: vec![
            ("first.one", vec![Outcome::Hold]),
            ("third.one", vec![slowed()]),
        ],
        ..Setup::default()
    });
    let busy = Err("Stop the list first.".to_string());
    h.start(&["first.one", "second.one"], (2, 4)).unwrap();
    flush().await;
    assert_eq!(h.lists.close(), busy);
    h.run(0).end(done());
    flush().await;
    assert_eq!(h.view().state, ListState::Waiting);
    assert_eq!(h.lists.close(), busy);
    h.lists.stop().await;
    assert_eq!(h.lists.close(), Ok(()));
    assert_eq!(h.lists.view(), None);
    assert_eq!(h.saved().last().unwrap(), &None);
    assert_eq!(h.changes().last().unwrap(), &None);

    h.start(&["third.one"], (0, 0)).unwrap();
    flush().await;
    assert_eq!(h.view().state, ListState::SlowedDown);
    assert_eq!(h.lists.close(), busy);
    h.settle().await;
    assert_eq!(h.view().state, ListState::Finished);
    assert_eq!(h.lists.close(), Ok(()));
    assert_eq!(h.lists.view(), None);
}

#[tokio::test]
async fn keeps_the_list_when_its_file_cant_be_deleted_on_close() {
    let h = harness(Setup::default());
    h.start(&["first.one"], (0, 0)).unwrap();
    h.settle().await;
    let view = h.view();
    let told = h.changes().len();
    h.fake.undeletable.store(true, Ordering::SeqCst);
    assert_eq!(
        h.lists.close(),
        Err("TurboDL couldn't delete the list's file. Try again.".to_string())
    );
    assert_eq!(h.lists.view(), Some(view));
    assert_eq!(h.changes().len(), told);
    // once it can, it goes
    h.fake.undeletable.store(false, Ordering::SeqCst);
    assert_eq!(h.lists.close(), Ok(()));
    assert_eq!(h.lists.view(), None);
    assert_eq!(h.saved().last().unwrap(), &None);
    assert_eq!(h.changes().last().unwrap(), &None);
}

#[tokio::test]
async fn continues_only_a_list_that_stopped() {
    let h = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold])],
        ..Setup::default()
    });
    assert_eq!(
        h.lists.continue_list(None),
        Err("There is no list.".to_string())
    );
    assert_eq!(h.lists.close(), Err("There is no list.".to_string()));
    h.start(&["first.one"], (0, 0)).unwrap();
    flush().await;
    assert_eq!(
        h.lists.continue_list(None),
        Err("The list is running.".to_string())
    );
    h.run(0).end(done());
    h.settle().await;
    assert_eq!(
        h.lists.continue_list(None),
        Err("The list has finished.".to_string())
    );
}

#[tokio::test]
async fn continues_only_when_the_apps_own_reason_allows_it() {
    let h = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold])],
        ..Setup::default()
    });
    h.start(&["first.one"], (0, 0)).unwrap();
    flush().await;
    h.lists.stop().await;
    let refuse = |_: &ProfileListView| {
        Some("Pick at least one of posts, highlights and tagged posts.".to_string())
    };
    assert_eq!(
        h.lists.continue_list(Some(&refuse)),
        Err("Pick at least one of posts, highlights and tagged posts.".to_string())
    );
    assert_eq!(h.view().state, ListState::Stopped);
    let allow = |_: &ProfileListView| None;
    assert_eq!(h.lists.continue_list(Some(&allow)), Ok(()));
    h.settle().await;
    assert_eq!(h.view().state, ListState::Finished);
}

#[tokio::test]
async fn begins_a_list_only_with_names_a_wait_and_something_to_save() {
    let h = harness(Setup::default());
    let list = |usernames: Vec<String>, options: ProfileSaveOptions, wait: (u32, u32)| ListStart {
        name: "friends.txt".into(),
        usernames,
        options,
        wait: ListWait {
            min: wait.0,
            max: wait.1,
        },
    };
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let posts_only = ProfileSaveOptions {
        highlights: false,
        tagged: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    let nothing_ticked = ProfileSaveOptions {
        posts: false,
        highlights: false,
        tagged: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    let wait_problem =
        Err("Waits are whole minutes from 0 to 1440, the most at least the least.".to_string());
    let no_part = Err("Pick at least one of posts, highlights and tagged posts.".to_string());
    assert_eq!(
        h.lists
            .begin(list(names(&["sample.user"]), posts_only, (5, 2)), false),
        wait_problem
    );
    assert_eq!(
        h.lists
            .begin(list(names(&["sample.user"]), posts_only, (0, 1441)), false),
        wait_problem
    );
    assert_eq!(
        h.lists
            .begin(list(names(&["sample.user"]), nothing_ticked, (0, 0)), false),
        no_part
    );
    // signed out, tagged posts can't be saved: ticked alone, there is nothing to save
    let tagged_only = ProfileSaveOptions {
        tagged: true,
        ..nothing_ticked
    };
    assert_eq!(
        h.lists
            .begin(list(names(&["sample.user"]), tagged_only, (0, 0)), false),
        no_part
    );
    assert_eq!(
        h.lists.begin(
            list(
                names(&["sample.user"]),
                ProfileSaveOptions {
                    photos: false,
                    videos: false,
                    ..posts_only
                },
                (0, 0)
            ),
            false
        ),
        Err("Pick photos, videos or both.".to_string())
    );
    assert_eq!(
        h.lists.begin(list(vec![], posts_only, (0, 0)), false),
        Err("The list has no profiles.".to_string())
    );
    assert_eq!(
        h.lists.begin(
            list(names(&["sample.user", "not a name"]), posts_only, (0, 0)),
            false
        ),
        Err("\"not a name\" isn't a profile.".to_string())
    );
    assert_eq!(
        h.lists.begin(
            list(
                (0..1001).map(|k| format!("p{k}")).collect(),
                posts_only,
                (0, 0)
            ),
            false
        ),
        Err("A list can hold at most 1,000 profiles.".to_string())
    );
    assert_eq!(h.lists.view(), None);
    assert!(h.changes().is_empty());
    assert!(h.ran().is_empty());
    // the names as Instagram's addresses have them; a blank name is the list's own; options as they were sent
    assert_eq!(
        h.lists.begin(
            ListStart {
                name: "  ".into(),
                ..list(names(&["Sample.User", "@other.user"]), tagged_only, (0, 0))
            },
            true
        ),
        Ok(())
    );
    let view = h.view();
    assert_eq!(view.name, "Profile list");
    assert_eq!(view.options, tagged_only);
    assert_eq!(
        view.rows
            .iter()
            .map(|r| r.username.as_str())
            .collect::<Vec<_>>(),
        ["sample.user", "other.user"]
    );
    h.settle().await;
    assert_eq!(h.ran(), ["sample.user", "other.user"]);
}

#[tokio::test]
async fn starts_a_profile_with_the_list_unlocked_and_stops_it_when_stop_came_as_it_started() {
    let Harness { fake, lists } = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold])],
        ..Setup::default()
    });
    let lists = Arc::new(lists);
    let seen: Arc<Mutex<Vec<Option<ListState>>>> = Arc::default();
    *fake.starting.lock().unwrap() = Some(Arc::new({
        let (lists, seen) = (Arc::downgrade(&lists), seen.clone());
        move |progress: &ProgressSink| {
            let lists = lists.upgrade().unwrap();
            // the job's first steps may read the list and report progress at once: the list isn't locked
            seen.lock().unwrap().push(lists.view().map(|l| l.state));
            progress(&JobProgress {
                done: 1,
                ..JobProgress::default()
            });
            // a Stop as it starts: there is no run to cancel yet
            drop(lists.stop());
        }
    }));
    lists
        .start(ListStart {
            name: "friends.txt".into(),
            usernames: vec!["first.one".into(), "second.one".into()],
            options: OPTIONS,
            wait: ListWait { min: 0, max: 0 },
        })
        .unwrap();
    flush().await;
    assert_eq!(*seen.lock().unwrap(), [Some(ListState::Running)]);
    let told_progress = fake
        .changes
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .any(|v| v.progress.as_ref().is_some_and(|p| p.done == 1));
    assert!(told_progress);
    // the run was cancelled once it had started: the list stopped at its row
    let runs = fake.runs.lock().unwrap().clone();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].cancelled.load(Ordering::SeqCst));
    let view = lists.view().unwrap();
    assert_eq!(
        (view.state, view.index, states(&view), view.progress),
        (ListState::Stopped, 0, vec![RWaiting, RWaiting], None)
    );
}

/// Runs `f` on a thread of its own; false when it hasn't ended within a second (it waits for a lock that is held).
fn ends_soon(f: impl FnOnce() + Send + 'static) -> bool {
    let (ended, ends) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = ended.send(());
    });
    ends.recv_timeout(Duration::from_secs(1)).is_ok()
}

fn list_of(usernames: &[&str]) -> ListStart {
    ListStart {
        name: "friends.txt".into(),
        usernames: usernames.iter().map(|s| s.to_string()).collect(),
        options: OPTIONS,
        wait: ListWait { min: 0, max: 0 },
    }
}

#[tokio::test]
async fn tells_its_changes_with_the_list_unlocked() {
    let Harness { fake, lists } = harness(Setup::default());
    let lists = Arc::new(lists);
    let stuck = Arc::new(AtomicBool::new(false));
    *fake.changing.lock().unwrap() = Some(Arc::new({
        let (lists, stuck) = (Arc::downgrade(&lists), stuck.clone());
        move |_: Option<&ProfileListView>| {
            let Some(lists) = lists.upgrade() else {
                return;
            };
            // the app's screens read the list as they hear of it
            if !ends_soon(move || drop(lists.view())) {
                stuck.store(true, Ordering::SeqCst);
            }
        }
    }));
    lists.start(list_of(&["first.one", "second.one"])).unwrap();
    flush().await;
    assert_eq!(lists.view().unwrap().state, ListState::Finished);
    assert_eq!(lists.close(), Ok(()));
    assert!(!stuck.load(Ordering::SeqCst));
    // told in the order the changes were made, each kept as it was told
    let changes = fake.changes.lock().unwrap().clone();
    assert_eq!(changes, *fake.saved.lock().unwrap());
    assert_eq!(changes.len(), 7);
    assert_eq!(changes.last().unwrap(), &None);
}

#[tokio::test]
async fn starts_no_profile_when_stop_came_just_before_its_run() {
    let Harness { fake, lists } = harness(Setup::default());
    let lists = Arc::new(lists);
    let stuck = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));
    *fake.changing.lock().unwrap() = Some(Arc::new({
        let (lists, stuck, stopped) = (Arc::downgrade(&lists), stuck.clone(), stopped.clone());
        move |list: Option<&ProfileListView>| {
            let running = list.is_some_and(|l| l.rows[0].state == ListRowState::Running);
            let Some(lists) = lists.upgrade().filter(|_| running) else {
                return;
            };
            // Stop as the row is shown running, before its run is asked for
            if !stopped.swap(true, Ordering::SeqCst) && !ends_soon(move || drop(lists.stop())) {
                stuck.store(true, Ordering::SeqCst);
            }
        }
    }));
    lists.start(list_of(&["first.one", "second.one"])).unwrap();
    flush().await;
    assert!(!stuck.load(Ordering::SeqCst));
    assert!(fake.runs.lock().unwrap().is_empty());
    let view = lists.view().unwrap();
    assert_eq!(
        (view.state, view.index, states(&view)),
        (ListState::Stopped, 0, vec![RWaiting, RWaiting])
    );
}

#[tokio::test]
async fn stops_its_run_when_it_is_dropped() {
    let Harness { fake, lists } = harness(Setup {
        script: vec![("first.one", vec![Outcome::Hold])],
        ..Setup::default()
    });
    lists
        .start(ListStart {
            name: "friends.txt".into(),
            usernames: vec!["first.one".into(), "second.one".into()],
            options: OPTIONS,
            wait: ListWait { min: 0, max: 0 },
        })
        .unwrap();
    flush().await;
    drop(lists);
    flush().await;
    let runs = fake.runs.lock().unwrap().clone();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].cancelled.load(Ordering::SeqCst));
    let last = fake
        .saved
        .lock()
        .unwrap()
        .last()
        .cloned()
        .flatten()
        .unwrap();
    assert_eq!((last.state, last.index), (ListState::Stopped, 0));
}

#[allow(dead_code)]
fn the_lists_futures_run_on_any_thread(lists: &ProfileLists) {
    fn send<F: std::future::Future + Send>(_: F) {}
    send(lists.stop());
}

// --- is_profile_list_view ---

fn valid() -> Value {
    json!({
        "name": "friends.txt",
        "rows": [
            { "username": "first.one", "state": "done", "files": 12, "fetched": 2, "note": "1 post couldn't be saved." },
            { "username": "second.one", "state": "running" },
        ],
        "index": 1,
        "state": "running",
        "nextAt": t0(),
        "message": "Instagram asked TurboDL to slow down \u{2014} going on at 18:40.",
        "options": OPTIONS,
        "wait": { "min": 2, "max": 5 },
        "progress": { "done": 4, "total": 10, "note": "Signed out: reading each post from its own page" },
    })
}

fn with(mut v: Value, key: &str, value: Value) -> Value {
    v[key] = value;
    v
}

fn without(mut v: Value, keys: &[&str]) -> Value {
    for key in keys {
        v.as_object_mut().unwrap().remove(*key);
    }
    v
}

#[test]
fn takes_a_list_as_the_app_saves_it() {
    assert!(is_profile_list_view(&valid()));
    let bare = without(valid(), &["nextAt", "message", "progress"]);
    assert!(is_profile_list_view(&bare));
    // a finished list's index is past its last row
    assert!(is_profile_list_view(&with(
        with(bare, "index", json!(2)),
        "state",
        json!("finished")
    )));
}

#[test]
fn refuses_anything_else() {
    let rows = |rows: Value| with(valid(), "rows", rows);
    let many: Vec<Value> = (0..1001)
        .map(|k| json!({ "username": format!("p{k}"), "state": "waiting" }))
        .collect();
    let bad = [
        Value::Null,
        json!("friends.txt"),
        json!([]),
        with(valid(), "name", json!(3)),
        rows(json!("first.one")),
        rows(json!([])),
        rows(json!([{ "username": "first.one" }])),
        rows(json!([{ "username": "first.one", "state": "lost" }])),
        rows(json!([{ "username": "First.One", "state": "waiting" }])),
        rows(json!([{ "username": "not a name", "state": "waiting" }])),
        rows(json!([{ "username": "first.one", "state": "done", "files": "12" }])),
        rows(json!([null])),
        rows(Value::Array(many)),
        with(valid(), "index", json!(-1)),
        with(valid(), "index", json!(3)),
        with(valid(), "index", json!(0.5)),
        with(valid(), "index", json!("1")),
        with(valid(), "state", json!("paused")),
        with(valid(), "nextAt", json!("soon")),
        with(valid(), "message", json!(5)),
        with(
            valid(),
            "options",
            json!({ "posts": "yes", "highlights": true, "tagged": false, "photos": true, "videos": true }),
        ),
        without(valid(), &["options"]),
        with(valid(), "wait", json!({ "min": 5, "max": 2 })),
        with(valid(), "wait", Value::Null),
        with(valid(), "wait", json!({ "min": 1.5, "max": 2 })),
        with(valid(), "progress", json!({ "total": 10 })),
        // what JavaScript's `undefined` isn't: a field that is there as null
        with(valid(), "message", Value::Null),
    ];
    for v in bad {
        assert!(!is_profile_list_view(&v), "{v}");
        assert_eq!(profile_list_from_json(&v), None, "{v}");
    }
}

#[test]
fn reads_a_list_leniently_as_javascript_does() {
    // whole numbers written with a fraction, times and progress with one, and fields it doesn't know
    let v = json!({
        "name": "friends.txt",
        "rows": [
            { "username": "first.one", "state": "done", "files": 12.0, "fetched": 2, "extra": true },
            { "username": "second.one", "state": "running" },
        ],
        "index": 1.0,
        "state": "running",
        "nextAt": 1_700_000_000_000.5,
        "options": { "posts": true, "highlights": true, "tagged": false, "photos": true, "videos": true, "more": 1 },
        "wait": { "min": 2.0, "max": 5 },
        "progress": { "done": 4.5, "total": 10.25 },
        "later": "a field of a later version",
    });
    assert!(is_profile_list_view(&v));
    let list = profile_list_from_json(&v).unwrap();
    assert_eq!(list.index, 1);
    assert_eq!(list.rows[0].files, Some(12));
    assert_eq!(list.wait, ListWait { min: 2, max: 5 });
    // a time to go on at is never brought forward
    assert_eq!(list.next_at, Some(1_700_000_000_001));
    assert!(list.progress.is_some());
}

// --- list_names ---

#[test]
fn takes_profiles_however_they_are_written_lowercased_repeats_dropped() {
    assert_eq!(
        list_names(&[
            "First.One",
            "@second.one",
            "https://www.instagram.com/third.one/",
            "first.one"
        ]),
        Ok(vec![
            "first.one".to_string(),
            "second.one".into(),
            "third.one".into()
        ])
    );
}

#[test]
fn says_why_the_names_cant_make_a_list() {
    let none = Err("The list has no profiles.".to_string());
    assert_eq!(list_names::<&str>(&[]), none);
    assert_eq!(list_names_json(&json!([])), none);
    assert_eq!(list_names_json(&json!("first.one")), none);
    assert_eq!(list_names_json(&Value::Null), none);
    assert_eq!(
        list_names(&["first.one", "not a name"]),
        Err("\"not a name\" isn't a profile.".to_string())
    );
    assert_eq!(
        list_names_json(&json!(["first.one", 7])),
        Err("The list holds something that isn't a profile's name.".to_string())
    );
    // each in turn, as they come
    assert_eq!(
        list_names_json(&json!(["not a name", 7])),
        Err("\"not a name\" isn't a profile.".to_string())
    );
    let many: Vec<String> = (0..1001).map(|k| format!("p{k}")).collect();
    assert_eq!(
        list_names(&many),
        Err("A list can hold at most 1,000 profiles.".to_string())
    );
    assert_eq!(list_names(&many[..1000]).unwrap().len(), 1000);
    // repeats count once
    let mut again = many[..1000].to_vec();
    again.push("P0".into());
    assert_eq!(list_names(&again).unwrap().len(), 1000);
    assert_eq!(list_names_json(&json!(again)).unwrap().len(), 1000);
}
