//! One job's state, its event stream and its cancel (TS `jobs/job-record.ts`).
//!
//! The TS record calls its listeners synchronously, in one thread. Here a job is told things from several tasks (its
//! runner, its backup's run, a client's cancel), so its events are queued under the state's lock, in the order the
//! changes were made, and handed over outside it, one thread at a time, as `BackupRun` hands over its views: a
//! listener may unsubscribe, or change the job, from inside its own call. Each event goes to the listeners there were
//! when it was made. The job counts as ended for [`JobRecord::ended`] (and the lane's end token) once its `end`
//! event has been handed over, so whoever waits for the end has heard everything before it.

use std::collections::VecDeque;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::model::{
    Job, JobEvent, JobEventBody, JobKind, JobProgress, JobReason, JobRequest, JobState,
};
use crate::instagram::lane::LaneJob;
use crate::instagram::post_list::InstagramPostInfo;

/// ms between two progress events; the job's view always has the latest progress.
const PROGRESS_INTERVAL: i64 = 250;
/// How a job whose runner came back (or went) without ending it ends.
pub const NO_RESULT: &str = "The job ended without a result.";

/// The jobs' time in ms.
pub type JobClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Someone following a job's events.
pub type JobListener = Arc<dyn Fn(&JobEvent) + Send + Sync>;

/// How a job finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobOutcome {
    /// `limited`: done, but something was left out for want of a sign-in (reason `signInRequired`).
    Done { limited: bool },
    Failed {
        reason: JobReason,
        error: String,
        missed_items: Option<u64>,
    },
    Cancelled {
        reason: Option<JobReason>,
        error: Option<String>,
    },
}

impl JobOutcome {
    pub fn done() -> Self {
        Self::Done { limited: false }
    }

    pub fn failed(reason: JobReason, error: impl Into<String>) -> Self {
        Self::Failed {
            reason,
            error: error.into(),
            missed_items: None,
        }
    }

    pub fn cancelled() -> Self {
        Self::Cancelled {
            reason: None,
            error: None,
        }
    }

    /// Cancelled from the app rather than by the job's client (reason `stopped`).
    pub fn stopped(error: impl Into<String>) -> Self {
        Self::Cancelled {
            reason: Some(JobReason::Stopped),
            error: Some(error.into()),
        }
    }
}

/// Stops a listener's following; dropping it keeps the listener (as dropping the TS function would).
pub struct Unsubscribe(Option<Box<dyn FnOnce() + Send + Sync>>);

impl Unsubscribe {
    /// Stops a following by calling `f` (what a stand-in app hands the bridge; the app's own come from
    /// [`JobRecord::follow`]).
    #[doc(hidden)]
    pub fn new(f: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self(Some(Box::new(f)))
    }

    pub fn unsubscribe(mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

enum Pending {
    Event(JobEvent, Vec<JobListener>),
    /// The job's end, told: whoever waits for it may go on.
    Ended(Job),
}

struct State {
    job: Job,
    last_progress_at: Option<i64>,
    cancelled: bool,
    listeners: Vec<(u64, JobListener)>,
    next_listener: u64,
}

struct Inner {
    id: String,
    request: JobRequest,
    now: JobClock,
    cancel: CancellationToken,
    lane: LaneJob,
    state: Mutex<State>,
    ended: watch::Sender<Option<Job>>,
    /// How many follows there have been: bumped under the state's lock, so [`JobRecord::followed`] hears a follower
    /// that comes after it looked, even one that left again at once.
    follows: watch::Sender<u64>,
    /// Events waiting to be handed over, in the order they were made; one thread at a time hands them over.
    pending: Mutex<VecDeque<Pending>>,
    delivering: AtomicBool,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pending(&self) -> MutexGuard<'_, VecDeque<Pending>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues `body` for the listeners there are now; call with the state locked, then [`Self::deliver`] once it
    /// is unlocked.
    fn queue(&self, state: &State, body: JobEventBody) {
        let event = JobEvent {
            body,
            job_id: self.id.clone(),
        };
        let listeners = state.listeners.iter().map(|(_, l)| l.clone()).collect();
        self.pending().push_back(Pending::Event(event, listeners));
    }

    /// Hands the queued events over; a call while another thread (or a listener) hands them over leaves them to it.
    fn deliver(&self) {
        loop {
            if self.delivering.swap(true, Ordering::SeqCst) {
                return;
            }
            loop {
                let Some(next) = self.pending().pop_front() else {
                    break;
                };
                match next {
                    Pending::Event(event, listeners) => {
                        for listener in listeners {
                            // a broken follower must not stop the job
                            let _ = catch_unwind(AssertUnwindSafe(|| listener(&event)));
                        }
                    }
                    Pending::Ended(job) => {
                        // the listeners heard `end` (it was queued before this); now the lane gives up the job's turn,
                        // and only then does `ended()` resolve: whoever awaits it finds the lane free
                        self.lane.end();
                        self.ended.send_replace(Some(job));
                    }
                }
            }
            self.delivering.store(false, Ordering::SeqCst);
            // an event queued between the last look and letting go would otherwise wait for the next one
            if self.pending().is_empty() {
                return;
            }
        }
    }
}

impl Drop for Inner {
    /// A job dropped before it ended (its runner gone) ends failed as one whose runner came back without a result,
    /// and lets go of everything waiting for it: the lane's turn above all.
    fn drop(&mut self) {
        let now = self.now.clone();
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        let job = &mut state.job;
        if !job.state.is_ended() {
            job.state = JobState::Failed;
            job.reason = Some(JobReason::Error);
            job.error = Some(NO_RESULT.to_string());
            job.ended_at = Some(now());
            self.cancel.cancel();
        }
        let last = job.clone();
        self.lane.end();
        if self.ended.borrow().is_none() {
            self.ended.send_replace(Some(last));
        }
    }
}

/// One job's state, its event stream and its cancel. Clones are the same job.
#[derive(Clone)]
pub struct JobRecord {
    inner: Arc<Inner>,
}

impl JobRecord {
    pub fn new(id: impl Into<String>, request: JobRequest, kind: JobKind, now: JobClock) -> Self {
        let id = id.into();
        let cancel = CancellationToken::new();
        let job = Job {
            id: id.clone(),
            url: request.url.clone(),
            kind,
            state: JobState::Queued,
            reason: None,
            error: None,
            limited: None,
            warnings: Vec::new(),
            files: Vec::new(),
            failed_items: 0,
            missed_items: None,
            progress: JobProgress::default(),
            created_at: now(),
            ended_at: None,
        };
        Self {
            inner: Arc::new(Inner {
                id,
                request,
                now,
                lane: LaneJob::new(cancel.clone(), CancellationToken::new()),
                cancel,
                state: Mutex::new(State {
                    job,
                    last_progress_at: None,
                    cancelled: false,
                    listeners: Vec::new(),
                    next_listener: 0,
                }),
                ended: watch::Sender::new(None),
                follows: watch::Sender::new(0),
                pending: Mutex::new(VecDeque::new()),
                delivering: AtomicBool::new(false),
            }),
        }
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    pub fn request(&self) -> &JobRequest {
        &self.inner.request
    }

    /// Fires when a client cancels (TS `signal`), or when the job is dropped before it ended.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.inner.cancel
    }

    /// The job as the lane knows it: always the same one for this job.
    pub fn lane_job(&self) -> &LaneJob {
        &self.inner.lane
    }

    pub fn cancelled_by_client(&self) -> bool {
        self.inner.state().cancelled
    }

    pub fn view(&self) -> Job {
        self.inner.state().job.clone()
    }

    pub fn is_ended(&self) -> bool {
        self.inner.state().job.state.is_ended()
    }

    /// A new kind (a web job's page or stream turns out to be `media`), told as the job; the same kind, or a job that
    /// ended, tells nothing.
    pub fn set_kind(&self, kind: JobKind) {
        self.change(|state| {
            if state.job.state.is_ended() || state.job.kind == kind {
                return None;
            }
            state.job.kind = kind;
            Some(JobEventBody::Job {
                job: Box::new(state.job.clone()),
            })
        });
    }

    pub fn start(&self) {
        self.change(|state| {
            if state.job.state != JobState::Queued {
                return None;
            }
            state.job.state = JobState::Running;
            Some(JobEventBody::State {
                state: JobState::Running,
            })
        });
    }

    pub fn progress(&self, progress: JobProgress) {
        let now = &self.inner.now;
        self.change(|state| {
            if state.job.state.is_ended() {
                return None;
            }
            state.job.progress = progress.clone();
            let at = now();
            if state
                .last_progress_at
                .is_some_and(|last| at - last < PROGRESS_INTERVAL)
            {
                return None;
            }
            state.last_progress_at = Some(at);
            Some(JobEventBody::Progress { progress })
        });
    }

    /// A file the job put in place; `existing`: a backup's file that was there already (`Some(true)`) or fetched now
    /// (`Some(false)`), none for a followed download.
    pub fn file(&self, path: &Path, existing: Option<bool>) {
        let path = path.to_string_lossy().into_owned();
        self.change(|state| {
            if state.job.state.is_ended() {
                return None;
            }
            state.job.files.push(path.clone());
            Some(JobEventBody::File { path, existing })
        });
    }

    pub fn warn(&self, message: &str) {
        self.change(|state| {
            if state.job.state.is_ended() {
                return None;
            }
            state.job.warnings.push(message.to_string());
            Some(JobEventBody::Warning {
                message: message.to_string(),
            })
        });
    }

    /// One post of a posts-only list, told to the followers as it is read; it counts in `progress.done`.
    pub fn post(&self, post: InstagramPostInfo) {
        self.change(|state| {
            if state.job.state.is_ended() {
                return None;
            }
            state.job.progress.done += 1;
            Some(JobEventBody::Post {
                post: Box::new(post),
            })
        });
    }

    /// How many clients follow the job's events right now.
    pub fn followers(&self) -> usize {
        self.inner.state().listeners.len()
    }

    /// Resolves once a client follows the job's events (at once when one does now), or when it is cancelled first
    /// (or dropped). A follower that comes after the call counts even if it leaves again before the wait is polled,
    /// as in TS, where the follow itself resolves the wait.
    pub fn followed(&self) -> impl Future<Output = ()> + Send + use<> {
        let (ready, mut follows) = {
            let state = self.inner.state();
            // looked at under the lock `follow` bumps the count under: no follow falls between the two
            let ready = !state.listeners.is_empty() || self.inner.cancel.is_cancelled();
            (ready, self.inner.follows.subscribe())
        };
        let cancel = self.inner.cancel.clone();
        async move {
            if ready {
                return;
            }
            tokio::select! {
                // a dropped job's count goes too: the wait ends (its cancel fires as it goes)
                _ = follows.changed() => {}
                _ = cancel.cancelled() => {}
            }
        }
    }

    pub fn fail_item(&self) {
        let mut state = self.inner.state();
        if !state.job.state.is_ended() {
            state.job.failed_items += 1;
        }
    }

    /// Once; later calls do nothing. Limited → reason `signInRequired`.
    pub fn end(&self, outcome: JobOutcome) {
        let inner = &self.inner;
        {
            let mut state = inner.state();
            if state.job.state.is_ended() {
                return;
            }
            let job = &mut state.job;
            match outcome {
                JobOutcome::Done { limited } => {
                    job.state = JobState::Done;
                    if limited {
                        job.limited = Some(true);
                        job.reason = Some(JobReason::SignInRequired);
                    }
                }
                JobOutcome::Failed {
                    reason,
                    error,
                    missed_items,
                } => {
                    job.state = JobState::Failed;
                    job.reason = Some(reason);
                    job.error = Some(error);
                    if missed_items.is_some() {
                        job.missed_items = missed_items;
                    }
                }
                JobOutcome::Cancelled { reason, error } => {
                    job.state = JobState::Cancelled;
                    if reason.is_some() {
                        job.reason = reason;
                    }
                    if error.as_deref().is_some_and(|e| !e.is_empty()) {
                        job.error = error;
                    }
                }
            }
            job.ended_at = Some((inner.now)());
            // read as ended from here on: the lane keeps nobody out for it while its end is told
            inner.lane.ending();
            let ended = job.state;
            let last = job.clone();
            inner.queue(&state, JobEventBody::State { state: ended });
            inner.queue(
                &state,
                JobEventBody::End {
                    job: Box::new(last.clone()),
                },
            );
            inner.pending().push_back(Pending::Ended(last));
        }
        inner.deliver();
    }

    /// A client's cancel: fires the cancel token; a job still queued ends cancelled at once.
    pub fn cancel(&self) {
        let queued = {
            let mut state = self.inner.state();
            if state.job.state.is_ended() || state.cancelled {
                return;
            }
            state.cancelled = true;
            state.job.state == JobState::Queued
        };
        self.inner.cancel.cancel();
        if queued {
            self.end(JobOutcome::cancelled());
        }
    }

    pub fn subscribe(&self, listener: impl Fn(&JobEvent) + Send + Sync + 'static) -> Unsubscribe {
        self.follow(listener).1
    }

    /// The job as it is now and every event after it, from one moment: nothing it reports is missed or told twice.
    pub fn follow(
        &self,
        listener: impl Fn(&JobEvent) + Send + Sync + 'static,
    ) -> (Job, Unsubscribe) {
        let (job, number) = {
            let mut state = self.inner.state();
            let number = state.next_listener;
            state.next_listener += 1;
            state.listeners.push((number, Arc::new(listener)));
            self.inner.follows.send_modify(|follows| *follows += 1);
            (state.job.clone(), number)
        };
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let unsubscribe = Unsubscribe::new(move || {
            if let Some(inner) = weak.upgrade() {
                inner.state().listeners.retain(|(n, _)| *n != number);
            }
        });
        (job, unsubscribe)
    }

    /// Resolves with the job once it has ended and its end has been told.
    pub fn ended(&self) -> impl Future<Output = Job> + Send + use<> {
        let mut ended = self.inner.ended.subscribe();
        async move {
            // a job dropped before its end sends one as it goes: the wait always ends with a job
            let job = match ended.wait_for(Option::is_some).await {
                Ok(job) => job.clone(),
                Err(_) => None,
            };
            match job {
                Some(job) => job,
                None => std::future::pending().await,
            }
        }
    }

    /// Applies `f` under the state's lock and tells the event it makes.
    fn change(&self, f: impl FnOnce(&mut State) -> Option<JobEventBody>) {
        let inner = &self.inner;
        {
            let mut state = inner.state();
            let Some(body) = f(&mut state) else {
                return;
            };
            inner.queue(&state, body);
        }
        inner.deliver();
    }
}
