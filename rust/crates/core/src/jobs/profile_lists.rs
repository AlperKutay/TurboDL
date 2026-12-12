//! The app's one list of profiles to back up (TS `instagram/profile-lists.ts`, and the controller's
//! `beginProfileList` checks): each profile in turn as an ordinary profile backup, with a random wait between them
//! (drawn once, stored as `nextAt`), going on by itself through Instagram's slow-downs (15 minutes, then the same
//! profile again; the 3rd in a row stops it) and past profiles it can't back up. It never holds Instagram's backup
//! slot, read slot or pace in its own waits: only its profile runs do. Every change is told, and saved but for the
//! running profile's progress; a list loaded after a restart is stopped, and goes on only when continued.
//!
//! # Threads and locks
//!
//! The list's commands (`start`, `begin`, `continue_list`, `close`, `view`) are plain methods, callable from any
//! thread: they change the list under its lock and leave the running to a task on the runtime the list was made on.
//! Only that task asks for a profile's run ([`ProfileListsDeps::run_profile`], which creates a job: its runner's first
//! steps run in that call), and never with the list's lock held; it cancels a run with the lock released too, since a
//! cancel may tell the run's listeners at once.
//!
//! `save`, `on_change` and `notify` are called with the list's lock released, in the order the changes were made (a
//! second lock, taken before the list's is let go, keeps that order): they may read the list (`view`) or `stop` it,
//! but must not start, continue or close it. The progress a run reports takes the list's lock.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use chrono::{Local, TimeZone};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::model::{Job, JobProgress, JobReason, JobState};
use super::registry::panic_text;
use crate::instagram::json::js_trim;
use crate::instagram::options::{ProfileSaveOptions, effective_save_options, save_options_problem};
use crate::instagram::profile_list::{
    ListProgress, ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
    SLOW_DOWN_WAIT_MINUTES, list_names, profile_list_from_json,
};
use crate::instagram::texts::{is_plan_warning, profile_showed_nothing};

const MINUTE: i64 = 60_000;
/// Slow-downs in a row that stop the list; profiles in a row that showed nothing, taken as one.
const IN_A_ROW: u32 = 3;
const RATE_LIMITED: &str = "Instagram asked TurboDL to slow down 3 times in a row. Continue later.";
const SIGNED_OUT: &str = "Instagram signed TurboDL out. Sign in, then continue.";
const STOPPED_RATE_LIMITED: &str =
    "Profile list stopped: Instagram asked TurboDL to slow down 3 times in a row.";
const STOPPED_SIGNED_OUT: &str = "Profile list stopped: Instagram signed TurboDL out.";
const STOPPED_BROKE: &str = "Profile list stopped: something went wrong; continue it in TurboDL.";
const UNDELETABLE: &str = "TurboDL couldn't delete the list's file. Try again.";
pub const UNFINISHED: &str = "Close the list that is there first.";
pub const STOP_FIRST: &str = "Stop the list first.";
const NO_LIST: &str = "There is no list.";
const FINISHED: &str = "The list has finished.";
const RUNNING: &str = "The list is running.";
/// What a run's job that ended without an error of its own failed with.
const BACKUP_FAILED: &str = "The backup failed.";
/// The name of a list whose own name is blank.
const UNNAMED: &str = "Profile list";

/// How a profile's run ended: its job and how many files it fetched.
#[derive(Debug, Clone, PartialEq)]
pub struct RunEnded {
    pub job: Job,
    pub fetched: u64,
}

/// Where a run tells its progress, from before it starts.
pub type ProgressSink = Arc<dyn Fn(&JobProgress) + Send + Sync>;
/// Stops a run; an error when it can't (its job has ended already, say).
pub type CancelRun = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Why a list that stopped can't go on now (the app's own reason), None when it can.
pub type ContinueProblem<'a> = &'a dyn Fn(&ProfileListView) -> Option<String>;

/// One profile run as a job: ends with the ended job and how many files it fetched, or with an error when it broke.
pub struct ProfileRun {
    pub ended: BoxFuture<'static, Result<RunEnded, String>>,
    pub cancel: CancelRun,
}

/// What the list needs from the app.
pub trait ProfileListsDeps: Send + Sync + 'static {
    /// One profile's backup as a job; `progress` hears its progress from before it starts. Called only from the
    /// list's own task, never with the list's lock held.
    fn run_profile(
        &self,
        username: &str,
        options: &ProfileSaveOptions,
        progress: ProgressSink,
    ) -> ProfileRun;
    /// Ends after `ms`, or at once (with or without an error) when `cancel` fires. It holds nothing of the account's:
    /// no pace, no read slot, no backup slot.
    fn wait(&self, ms: u64, cancel: &CancellationToken) -> BoxFuture<'static, Result<(), String>>;
    /// Epoch ms.
    fn now(&self) -> i64;
    /// 0…1
    fn random(&self) -> f64;
    /// The stored list as its file holds it; None when there is none or it isn't JSON.
    fn load(&self) -> Option<Value>;
    /// Keeps the list; None deletes it (an error when it can't).
    fn save(&self, list: Option<&ProfileListView>) -> Result<(), String>;
    fn on_change(&self, list: Option<&ProfileListView>);
    /// The list finished, or stopped by itself (Instagram's slow-downs, its sign-out, something that broke).
    fn notify(&self, text: &str);
    /// Items the profile's backups have saved in all, from the Profiles index; None when it has no entry.
    fn saved_total(&self, username: &str) -> Option<u64>;
}

/// A list to start.
#[derive(Debug, Clone, PartialEq)]
pub struct ListStart {
    /// The .txt's file name (or the API's own).
    pub name: String,
    pub usernames: Vec<String>,
    pub options: ProfileSaveOptions,
    pub wait: ListWait,
}

// --- the list ---

/// How a row's run ended, for the list.
enum Outcome {
    Done {
        files: Option<u64>,
        fetched: u64,
        note: Option<String>,
    },
    Skipped(String),
    Failed(String),
    Nothing(String),
    SlowedDown,
    SignedOut,
    Stopped,
}

/// The running row's run.
struct RunSlot {
    number: u64,
    /// Once its run has started.
    cancel: Option<CancelRun>,
}

#[derive(Default)]
struct State {
    list: Option<ProfileListView>,
    /// slow-downs in a row (no row ended between them)
    slow_downs: u32,
    /// rows in a row that showed nothing
    nothings: u32,
    /// the row run again after the wait its showing nothing (the 3rd in a row) brought
    retried: Option<usize>,
    /// stops the list's run: its wait, or its profile
    halt: Option<CancellationToken>,
    /// the list's run going on: true once it has ended
    running: Option<watch::Receiver<bool>>,
    /// counts the list's runs: only the latest one clears `halt` and `running` as it ends
    generation: u64,
    run: Option<RunSlot>,
    /// counts the rows' runs: a run's progress is the list's only while it is the running one
    runs: u64,
    /// counts the changes saved: a close sees whether the list changed while it deleted the file
    changes: u64,
    /// what changed under the lock, to save and tell once it is let go
    told: Vec<Told>,
}

/// A change to save and tell, or a notice.
enum Told {
    Change {
        list: Option<ProfileListView>,
        save: bool,
    },
    Notice(String),
}

impl State {
    fn recount(&mut self) {
        self.slow_downs = 0;
        self.nothings = 0;
        self.retried = None;
    }
}

struct Inner {
    deps: Arc<dyn ProfileListsDeps>,
    state: Mutex<State>,
    /// Held while what changed is saved and told: taken before the list's lock is let go, it keeps their order.
    telling: Mutex<()>,
    runtime: Handle,
}

/// The app's one list of profiles to back up. Dropping it stops the list's run as Stop does, without waiting for it.
pub struct ProfileLists {
    inner: Arc<Inner>,
}

fn is_active(state: ListState) -> bool {
    matches!(
        state,
        ListState::Running | ListState::Waiting | ListState::SlowedDown
    )
}

fn is_resumable(state: ListState) -> bool {
    matches!(
        state,
        ListState::Stopped | ListState::RateLimited | ListState::SignedOut
    )
}

/// HH:MM, local time.
fn clock_time(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .earliest()
        .map(|at| at.format("%H:%M").to_string())
        .unwrap_or_default()
}

impl ProfileLists {
    /// The list kept from before (stopped, if it was going on), or none. Must be made on the tokio runtime its list
    /// runs on.
    pub fn new(deps: Arc<dyn ProfileListsDeps>) -> Self {
        let mut state = State::default();
        // the app's file may hold anything: one that isn't a list never runs all the same
        if let Some(mut loaded) = deps.load().as_ref().and_then(profile_list_from_json) {
            for row in &mut loaded.rows {
                if row.state == ListRowState::Running {
                    row.state = ListRowState::Waiting;
                }
            }
            loaded.progress = None;
            if is_active(loaded.state) {
                loaded.state = ListState::Stopped;
                loaded.message = None;
            }
            bring_near(&mut loaded, deps.now());
            state.list = Some(loaded);
        }
        Self {
            inner: Arc::new(Inner {
                deps,
                state: Mutex::new(state),
                telling: Mutex::new(()),
                runtime: Handle::current(),
            }),
        }
    }

    pub fn view(&self) -> Option<ProfileListView> {
        self.inner.state().list.clone()
    }

    /// Starts a list of profiles to back up as it is given; [`Self::begin`] checks it first.
    pub fn start(&self, o: ListStart) -> Result<(), String> {
        let inner = &self.inner;
        let _runtime = inner.runtime.enter();
        let mut state = inner.state();
        if state
            .list
            .as_ref()
            .is_some_and(|l| l.state != ListState::Finished)
        {
            return Err(UNFINISHED.into());
        }
        state.list = Some(ProfileListView {
            name: o.name,
            rows: o
                .usernames
                .into_iter()
                .map(|username| ProfileListRow {
                    username,
                    state: ListRowState::Waiting,
                    note: None,
                    files: None,
                    fetched: None,
                })
                .collect(),
            index: 0,
            state: ListState::Running,
            next_at: None,
            message: None,
            options: o.options,
            wait: o.wait,
            progress: None,
        });
        state.recount();
        inner.changed(&mut state);
        inner.go(&mut state);
        inner.release(state);
        Ok(())
    }

    /// Starts a list of profiles to back up, each as an ordinary profile job with the list's options as they are
    /// given (TS controller `beginProfileList`). Its names are checked again (they may come from outside the app) and
    /// kept as Instagram's addresses have them; its options must save something, with tagged posts only `signed_in`.
    pub fn begin(&self, o: ListStart, signed_in: bool) -> Result<(), String> {
        let names = list_names(&o.usernames)?;
        if let Some(problem) = o
            .wait
            .problem()
            .or_else(|| save_options_problem(&effective_save_options(&o.options, signed_in)))
        {
            return Err(problem.into());
        }
        let name = match js_trim(&o.name) {
            "" => UNNAMED.to_string(),
            name => name.to_string(),
        };
        self.start(ListStart {
            name,
            usernames: names,
            ..o
        })
    }

    /// Ends the wait or the running profile's backup; done once the list has stopped.
    pub fn stop(&self) -> impl Future<Output = ()> + Send + use<> {
        let (cancel, running) = {
            let state = self.inner.state();
            if !state.list.as_ref().is_some_and(|l| is_active(l.state)) {
                (None, None)
            } else {
                if let Some(halt) = &state.halt {
                    halt.cancel();
                }
                let cancel = state.run.as_ref().and_then(|r| r.cancel.clone());
                (cancel, state.running.clone())
            }
        };
        // its job may have ended already: the list stops before the next profile
        if let Some(cancel) = cancel {
            let _ = cancel();
        }
        async move {
            if let Some(mut running) = running {
                let _ = running.wait_for(|ended| *ended).await;
            }
        }
    }

    /// Runs a stopped list on from its row, after the rest of a wait drawn before it stopped; `problem` says why a
    /// list that stopped can't go on now (the app's own reason), None when it can. It is asked with the list's lock
    /// held.
    pub fn continue_list(&self, problem: Option<ContinueProblem<'_>>) -> Result<(), String> {
        let inner = &self.inner;
        let _runtime = inner.runtime.enter();
        let mut state = inner.state();
        let Some(list) = state.list.as_ref() else {
            return Err(NO_LIST.into());
        };
        if !is_resumable(list.state) {
            return Err(if list.state == ListState::Finished {
                FINISHED
            } else {
                RUNNING
            }
            .into());
        }
        if let Some(refused) = problem.and_then(|problem| problem(list)) {
            return Err(refused);
        }
        // the user's go-ahead starts the counts over (they are lost in a restart anyway)
        state.recount();
        let now = inner.deps.now();
        let list = state.list.as_mut().expect("checked above");
        bring_near(list, now);
        let ahead = list.next_at.is_some_and(|at| at > now);
        if !ahead {
            list.next_at = None;
        }
        list.state = if ahead {
            ListState::Waiting
        } else {
            ListState::Running
        };
        list.message = None;
        inner.changed(&mut state);
        inner.go(&mut state);
        inner.release(state);
        Ok(())
    }

    /// Forgets a list that isn't going on by itself: its file first, so a file that stays keeps the list too.
    pub fn close(&self) -> Result<(), String> {
        let inner = &self.inner;
        let state = inner.state();
        let Some(list) = state.list.as_ref() else {
            return Err(NO_LIST.into());
        };
        if is_active(list.state) {
            return Err(STOP_FIRST.into());
        }
        let seen = state.changes;
        // the file is deleted with the list's lock let go, before anything changed meanwhile is saved
        let telling = inner.telling();
        drop(state);
        if let Err(err) = inner.deps.save(None) {
            eprintln!("The profile list's file couldn't be deleted: {err}");
            return Err(UNDELETABLE.into());
        }
        drop(telling);
        let mut state = inner.state();
        // started or continued meanwhile: it goes on, and its own save comes after the deletion
        if state.changes != seen {
            return Err(STOP_FIRST.into());
        }
        state.list = None;
        state.recount();
        state.told.push(Told::Change {
            list: None,
            save: false,
        });
        inner.release(state);
        Ok(())
    }
}

impl Drop for ProfileLists {
    fn drop(&mut self) {
        let cancel = {
            let state = self.inner.state();
            if let Some(halt) = &state.halt {
                halt.cancel();
            }
            state.run.as_ref().and_then(|r| r.cancel.clone())
        };
        // as Stop does, with the lock released
        if let Some(cancel) = cancel {
            let _ = cancel();
        }
    }
}

/// A stored time to go on at, no later than the list's longest wait (15 minutes at least) from now: a clock that was
/// wrong doesn't stall it.
fn bring_near(list: &mut ProfileListView, now: i64) {
    let latest = now + i64::from(list.wait.max).max(SLOW_DOWN_WAIT_MINUTES as i64) * MINUTE;
    if list.next_at.is_some_and(|at| at > latest) {
        list.next_at = Some(latest);
    }
}

/// What the list's run does next.
enum Step {
    Ended,
    Wait(u64),
    Run {
        username: String,
        options: ProfileSaveOptions,
        number: u64,
    },
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn telling(&self) -> MutexGuard<'_, ()> {
        self.telling.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list as it is now, to save and tell once the lock is let go.
    fn changed(&self, state: &mut State) {
        state.changes += 1;
        let list = state.list.clone();
        state.told.push(Told::Change { list, save: true });
    }

    /// A notice to give once the lock is let go.
    fn notice(&self, state: &mut State, text: impl Into<String>) {
        state.told.push(Told::Notice(text.into()));
    }

    /// Lets go of the list's lock, then saves and tells what changed under it: in the order the changes were made, as
    /// the telling lock is taken before the list's is let go.
    fn release(&self, mut state: MutexGuard<'_, State>) {
        let told = std::mem::take(&mut state.told);
        if told.is_empty() {
            return;
        }
        let _telling = self.telling();
        drop(state);
        for told in told {
            match told {
                Told::Change { list, save } => {
                    if save {
                        // a list's file that can't be written now is written with the next change
                        let _ = self.deps.save(list.as_ref());
                    }
                    self.deps.on_change(list.as_ref());
                }
                Told::Notice(text) => self.deps.notify(&text),
            }
        }
    }

    /// Runs the list on a task of its own, from its row.
    fn go(self: &Arc<Self>, state: &mut State) {
        let halt = CancellationToken::new();
        state.generation += 1;
        let generation = state.generation;
        state.halt = Some(halt.clone());
        let (ended, running) = watch::channel(false);
        state.running = Some(running);
        let inner = self.clone();
        self.runtime.spawn(async move {
            let outcome = AssertUnwindSafe(inner.clone().steps(halt))
                .catch_unwind()
                .await;
            let broke = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(err),
                Err(panic) => Some(panic_text(&*panic)),
            };
            {
                let mut state = inner.state();
                if let Some(err) = broke {
                    inner.broke(&mut state, &err);
                }
                if state.generation == generation {
                    state.halt = None;
                    state.running = None;
                }
                inner.release(state);
            }
            ended.send_replace(true);
        });
    }

    /// The list's run: each row from `index`, after its wait, until the list ends or stops; an error when something
    /// it didn't expect broke it.
    async fn steps(self: Arc<Self>, halt: CancellationToken) -> Result<(), String> {
        loop {
            match self.next_step(&halt) {
                Step::Ended => return Ok(()),
                Step::Wait(ms) => {
                    if let Err(err) = self.deps.wait(ms, &halt).await
                        && !halt.is_cancelled()
                    {
                        return Err(err);
                    }
                }
                Step::Run {
                    username,
                    options,
                    number,
                } => {
                    let outcome = self.run_row(&username, &options, number, &halt).await;
                    if !self.settle(outcome) {
                        return Ok(());
                    }
                }
            }
        }
    }

    fn next_step(&self, halt: &CancellationToken) -> Step {
        let mut state = self.state();
        let step = self.plan_step(&mut state, halt);
        self.release(state);
        step
    }

    fn plan_step(&self, state: &mut State, halt: &CancellationToken) -> Step {
        let now = self.deps.now();
        let Some(list) = state.list.as_mut() else {
            return Step::Ended;
        };
        // a last row that ended as Stop came finishes the list all the same
        if list.index >= list.rows.len() {
            self.finish(state);
            return Step::Ended;
        }
        if halt.is_cancelled() {
            self.stopped(state, None);
            return Step::Ended;
        }
        let ms = list.next_at.unwrap_or(0) - now;
        if ms > 0 {
            if !matches!(list.state, ListState::Waiting | ListState::SlowedDown) {
                list.state = ListState::Waiting;
                self.changed(state);
            }
            return Step::Wait(ms as u64);
        }
        let row = &mut list.rows[list.index];
        row.state = ListRowState::Running;
        let username = row.username.clone();
        list.state = ListState::Running;
        list.next_at = None;
        list.message = None;
        list.progress = None;
        let options = list.options;
        state.runs += 1;
        let number = state.runs;
        state.run = Some(RunSlot {
            number,
            cancel: None,
        });
        self.changed(state);
        Step::Run {
            username,
            options,
            number,
        }
    }

    /// Runs the list's row as a profile backup, to its end.
    async fn run_row(
        self: &Arc<Self>,
        username: &str,
        options: &ProfileSaveOptions,
        number: u64,
        halt: &CancellationToken,
    ) -> Outcome {
        // a Stop that came as the row was shown running: no job for it
        if halt.is_cancelled() {
            self.state().run = None;
            return Outcome::Stopped;
        }
        let progress: ProgressSink = {
            let inner = Arc::downgrade(self);
            Arc::new(move |p: &JobProgress| tell_progress(&inner, number, p))
        };
        let started = catch_unwind(AssertUnwindSafe(|| {
            self.deps.run_profile(username, options, progress)
        }));
        let ended = match started {
            Err(panic) => Err(panic_text(&*panic)),
            Ok(run) => {
                if let Some(slot) = self.state().run.as_mut().filter(|r| r.number == number) {
                    slot.cancel = Some(run.cancel.clone());
                }
                // a Stop that came while the run started found nothing to cancel
                if halt.is_cancelled() {
                    let _ = (run.cancel)();
                }
                AssertUnwindSafe(run.ended)
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|panic| Err(panic_text(&*panic)))
            }
        };
        self.state().run = None;
        match ended {
            Err(err) => Outcome::Failed(err),
            Ok(ended) => self.outcome(username, ended),
        }
    }

    /// What a profile's ended job means for its row.
    fn outcome(&self, username: &str, RunEnded { job, fetched }: RunEnded) -> Outcome {
        let done = |note: Option<String>| Outcome::Done {
            files: self.deps.saved_total(username),
            fetched,
            note,
        };
        match job.state {
            JobState::Done => {
                return done(
                    job.warnings
                        .iter()
                        .rfind(|w| !is_plan_warning(w.as_str()))
                        .cloned(),
                );
            }
            JobState::Cancelled => return Outcome::Stopped,
            _ => {}
        }
        let error = job.error.unwrap_or_else(|| BACKUP_FAILED.into());
        // failed only by the posts its backups couldn't save (tried again on its next run): backed up, with that
        // warning
        if job.reason == Some(JobReason::Error) && job.missed_items.unwrap_or(0) > 0 {
            return done(Some(error));
        }
        match job.reason {
            Some(JobReason::Private) => Outcome::Skipped(error),
            Some(JobReason::RateLimited) => Outcome::SlowedDown,
            Some(JobReason::SignInRequired) => Outcome::SignedOut,
            // the page's text names the profile as its address does: lowercased
            Some(JobReason::Error) if error == profile_showed_nothing(&username.to_lowercase()) => {
                Outcome::Nothing(error)
            }
            _ => Outcome::Failed(error),
        }
    }

    /// Puts a row's outcome on the list; whether the list goes on by itself.
    fn settle(&self, outcome: Outcome) -> bool {
        let mut state = self.state();
        let goes_on = self.put(&mut state, outcome);
        self.release(state);
        goes_on
    }

    fn put(&self, state: &mut State, outcome: Outcome) -> bool {
        let Some(list) = state.list.as_mut() else {
            return false;
        };
        list.progress = None;
        let index = list.index;
        match outcome {
            Outcome::Stopped => {
                list.rows[index].state = ListRowState::Waiting;
                list.state = ListState::Stopped;
                self.changed(state);
                false
            }
            Outcome::SignedOut => {
                list.rows[index].state = ListRowState::Waiting;
                list.state = ListState::SignedOut;
                list.message = Some(SIGNED_OUT.into());
                self.changed(state);
                self.notice(state, STOPPED_SIGNED_OUT);
                false
            }
            Outcome::SlowedDown => self.slow_down(state),
            Outcome::Nothing(note) => {
                // run again after a wait, it showed nothing again: not Instagram pushing back
                if state.retried == Some(index) {
                    return self.next(state, skipped(note), true);
                }
                state.nothings += 1;
                if state.nothings < IN_A_ROW {
                    return self.next(state, skipped(note), false);
                }
                // three in a row: Instagram pushing back looks the same
                state.retried = Some(index);
                self.slow_down(state)
            }
            Outcome::Done {
                files,
                fetched,
                note,
            } => self.next(
                state,
                Ended {
                    state: ListRowState::Done,
                    note,
                    files,
                    fetched: Some(fetched),
                },
                true,
            ),
            Outcome::Skipped(note) => self.next(state, skipped(note), true),
            Outcome::Failed(note) => self.next(
                state,
                Ended {
                    state: ListRowState::Failed,
                    note: Some(note),
                    files: None,
                    fetched: None,
                },
                true,
            ),
        }
    }

    /// Instagram's slow-down: 15 minutes, then the same row; the 3rd in a row stops the list.
    fn slow_down(&self, state: &mut State) -> bool {
        let now = self.deps.now();
        state.slow_downs += 1;
        let stop = state.slow_downs >= IN_A_ROW;
        let list = state.list.as_mut().expect("the list runs");
        list.rows[list.index].state = ListRowState::Waiting;
        if stop {
            list.state = ListState::RateLimited;
            list.message = Some(RATE_LIMITED.into());
            list.next_at = None;
            self.changed(state);
            self.notice(state, STOPPED_RATE_LIMITED);
            return false;
        }
        let at = now + SLOW_DOWN_WAIT_MINUTES as i64 * MINUTE;
        list.state = ListState::SlowedDown;
        list.next_at = Some(at);
        list.message = Some(format!(
            "Instagram asked TurboDL to slow down \u{2014} going on at {}.",
            clock_time(at)
        ));
        self.changed(state);
        true
    }

    /// The row has ended: the next one, after the list's random wait (each row has one, a skipped one too, but the
    /// last). A row that ended counts slow-downs anew, and profiles that showed nothing too, unless it is one of them
    /// (`reset_nothings` false).
    fn next(&self, state: &mut State, ended: Ended, reset_nothings: bool) -> bool {
        state.slow_downs = 0;
        if reset_nothings {
            state.nothings = 0;
        }
        state.retried = None;
        let list = state.list.as_mut().expect("the list runs");
        let row = &mut list.rows[list.index];
        *row = ProfileListRow {
            username: std::mem::take(&mut row.username),
            state: ended.state,
            note: ended.note,
            files: ended.files,
            fetched: ended.fetched,
        };
        list.index += 1;
        if list.index < list.rows.len() {
            let ListWait { min, max } = list.wait;
            let (min, max) = (f64::from(min), f64::from(max));
            let ms = ((min + self.deps.random() * (max - min)) * MINUTE as f64).round() as i64;
            if ms > 0 {
                list.state = ListState::Waiting;
                list.next_at = Some(self.deps.now() + ms);
            }
        }
        self.changed(state);
        true
    }

    /// The list stopped: by Stop, or with `reason` when something went wrong.
    fn stopped(&self, state: &mut State, reason: Option<&str>) {
        let Some(list) = state.list.as_mut() else {
            return;
        };
        for row in &mut list.rows {
            if row.state == ListRowState::Running {
                row.state = ListRowState::Waiting;
            }
        }
        list.state = ListState::Stopped;
        list.message = reason.map(str::to_string);
        list.progress = None;
        self.changed(state);
    }

    fn finish(&self, state: &mut State) {
        let Some(list) = state.list.as_mut() else {
            return;
        };
        list.state = ListState::Finished;
        list.next_at = None;
        list.message = None;
        list.progress = None;
        let count = |s: ListRowState| list.rows.iter().filter(|r| r.state == s).count();
        let (done, skipped, failed) = (
            count(ListRowState::Done),
            count(ListRowState::Skipped),
            count(ListRowState::Failed),
        );
        self.changed(state);
        let failed = if failed > 0 {
            format!(", {failed} failed")
        } else {
            String::new()
        };
        self.notice(
            state,
            format!("Profile list finished: {done} backed up, {skipped} skipped{failed}."),
        );
    }

    /// Something the list's run didn't expect: the list stops rather than stalling as if it ran, and says why.
    fn broke(&self, state: &mut State, err: &str) {
        eprintln!("The profile list stopped: {err}");
        if !state.list.as_ref().is_some_and(|l| is_active(l.state)) {
            return;
        }
        self.stopped(state, Some(err));
        self.notice(state, STOPPED_BROKE);
    }
}

/// How a row ended, but for its name.
struct Ended {
    state: ListRowState,
    note: Option<String>,
    files: Option<u64>,
    fetched: Option<u64>,
}

fn skipped(note: String) -> Ended {
    Ended {
        state: ListRowState::Skipped,
        note: Some(note),
        files: None,
        fetched: None,
    }
}

/// The running row's progress: told, not saved (a list loaded later drops it anyway).
fn tell_progress(inner: &Weak<Inner>, number: u64, p: &JobProgress) {
    let Some(inner) = inner.upgrade() else {
        return;
    };
    let mut state = inner.state();
    if state.run.as_ref().map(|r| r.number) != Some(number) {
        return;
    }
    let Some(list) = state.list.as_mut() else {
        return;
    };
    list.progress = Some(ListProgress {
        done: p.done,
        total: p.total,
        note: p.note.clone(),
    });
    let list = state.list.clone();
    state.told.push(Told::Change { list, save: false });
    inner.release(state);
}
