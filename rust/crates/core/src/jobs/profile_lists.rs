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
//! `save`, `on_change` and `notify` are called with the list's lock held, so they come in the order the changes were
//! made: they must not call back into the list. The progress a run reports takes the list's lock.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use chrono::{Local, TimeZone};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::model::{Job, JobProgress, JobReason, JobState};
use super::registry::panic_text;
use crate::instagram::json::{Json, js_trim};
use crate::instagram::options::{
    ProfileSaveOptions, effective_save_options, profile_name, save_options_problem,
};
use crate::instagram::profile_list::{
    ListProgress, ListRowState, ListState, ListWait, PROFILE_LIST_MAX, ProfileListRow,
    ProfileListView, SLOW_DOWN_WAIT_MINUTES, wait_problem,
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
const NO_PROFILES: &str = "The list has no profiles.";
const NOT_A_NAME: &str = "The list holds something that isn't a profile's name.";
/// `PROFILE_LIST_MAX.toLocaleString("en-US")` in the TS.
const TOO_MANY: &str = "A list can hold at most 1,000 profiles.";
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

/// A list's profiles as [`profile_name`] gives them (lowercased, repeats dropped), or why they can't make a list.
pub fn list_names<S: AsRef<str>>(usernames: &[S]) -> Result<Vec<String>, String> {
    if usernames.is_empty() {
        return Err(NO_PROFILES.into());
    }
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for typed in usernames {
        let typed = typed.as_ref();
        let Some(name) = profile_name(typed) else {
            return Err(format!("\"{typed}\" isn't a profile."));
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

/// As [`list_names`], for names that come from outside the app (an API client): anything at all.
pub fn list_names_json(usernames: &Value) -> Result<Vec<String>, String> {
    let Some(items) = usernames.as_array().filter(|a| !a.is_empty()) else {
        return Err(NO_PROFILES.into());
    };
    let mut typed = Vec::with_capacity(items.len());
    for item in items {
        match item.as_str() {
            Some(text) => typed.push(text),
            None => return Err(NOT_A_NAME.into()),
        }
    }
    list_names(&typed)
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
        inner.changed(&state);
        inner.go(&mut state);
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
        inner.changed(&state);
        inner.go(&mut state);
        Ok(())
    }

    /// Forgets a list that isn't going on by itself: its file first, so a file that stays keeps the list too.
    pub fn close(&self) -> Result<(), String> {
        let inner = &self.inner;
        let mut state = inner.state();
        let Some(list) = state.list.as_ref() else {
            return Err(NO_LIST.into());
        };
        if is_active(list.state) {
            return Err(STOP_FIRST.into());
        }
        if let Err(err) = inner.deps.save(None) {
            eprintln!("The profile list's file couldn't be deleted: {err}");
            return Err(UNDELETABLE.into());
        }
        state.list = None;
        state.recount();
        inner.deps.on_change(None);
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

    /// Saves and tells the list as it is now.
    fn changed(&self, state: &State) {
        let list = state.list.as_ref();
        // a list's file that can't be written now is written with the next change
        let _ = self.deps.save(list);
        self.deps.on_change(list);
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
        let now = self.deps.now();
        let Some(list) = state.list.as_mut() else {
            return Step::Ended;
        };
        // a last row that ended as Stop came finishes the list all the same
        if list.index >= list.rows.len() {
            self.finish(&mut state);
            return Step::Ended;
        }
        if halt.is_cancelled() {
            self.stopped(&mut state, None);
            return Step::Ended;
        }
        let ms = list.next_at.unwrap_or(0) - now;
        if ms > 0 {
            if !matches!(list.state, ListState::Waiting | ListState::SlowedDown) {
                list.state = ListState::Waiting;
                self.changed(&state);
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
        self.changed(&state);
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
        let Some(list) = state.list.as_mut() else {
            return false;
        };
        list.progress = None;
        let index = list.index;
        match outcome {
            Outcome::Stopped => {
                list.rows[index].state = ListRowState::Waiting;
                list.state = ListState::Stopped;
                self.changed(&state);
                false
            }
            Outcome::SignedOut => {
                list.rows[index].state = ListRowState::Waiting;
                list.state = ListState::SignedOut;
                list.message = Some(SIGNED_OUT.into());
                self.changed(&state);
                self.deps.notify(STOPPED_SIGNED_OUT);
                false
            }
            Outcome::SlowedDown => self.slow_down(&mut state),
            Outcome::Nothing(note) => {
                // run again after a wait, it showed nothing again: not Instagram pushing back
                if state.retried == Some(index) {
                    return self.next(&mut state, skipped(note), true);
                }
                state.nothings += 1;
                if state.nothings < IN_A_ROW {
                    return self.next(&mut state, skipped(note), false);
                }
                // three in a row: Instagram pushing back looks the same
                state.retried = Some(index);
                self.slow_down(&mut state)
            }
            Outcome::Done {
                files,
                fetched,
                note,
            } => self.next(
                &mut state,
                Ended {
                    state: ListRowState::Done,
                    note,
                    files,
                    fetched: Some(fetched),
                },
                true,
            ),
            Outcome::Skipped(note) => self.next(&mut state, skipped(note), true),
            Outcome::Failed(note) => self.next(
                &mut state,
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
            self.deps.notify(STOPPED_RATE_LIMITED);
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
        self.deps.notify(&format!(
            "Profile list finished: {done} backed up, {skipped} skipped{failed}."
        ));
    }

    /// Something the list's run didn't expect: the list stops rather than stalling as if it ran, and says why.
    fn broke(&self, state: &mut State, err: &str) {
        eprintln!("The profile list stopped: {err}");
        if !state.list.as_ref().is_some_and(|l| is_active(l.state)) {
            return;
        }
        self.stopped(state, Some(err));
        self.deps.notify(STOPPED_BROKE);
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
    inner.deps.on_change(state.list.as_ref());
}
