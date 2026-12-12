//! The backups the Instagram screens start (TS `controller.ts`: `startProfileBackup`, `startScreenJob`,
//! `followScreenJob`, `tellScreen`, `screenJobGoesOn`, `stopBackup`, `continueBackup`, and the screen side of
//! `startBackup`, `startHighlightsBackup` and the backups' `onBackup`). "Back up this profile" runs its parts (posts,
//! highlights, tagged posts) as one profile job, the sequence API jobs run too; the screen hears of it until it ends
//! ([`ScreenBackupView`]), and Continue starts that job again while the last backup is one of its parts.
//!
//! The app's core owns one of these and routes the screens' backup commands to it; it tells the screens through
//! `tell` and hands it every backup view from the backups' `on_backup` ([`ScreenBackups::backup_changed`]).
//!
//! Locks: a start checks and creates its job under `starting` (two Continues at once start one job, as the TS ones
//! do in one thread); the job's runner then runs its first steps in that call, so its listener never takes
//! `starting`. The listener takes the job's own follow lock, then the screen state's; `tell` is called under the
//! latter and must not call back into this.

use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::model::{Job, JobEvent, JobEventBody, JobRequest, JobState};
use super::registry::Jobs;
use crate::instagram::backup::{BackupState, BackupView};
use crate::instagram::backups::{BACKUP_RUNNING, Backups, StartReason, StartResult};
use crate::instagram::lane::InstagramLane;
use crate::instagram::options::{
    DEFAULT_SAVE_OPTIONS, ProfileSaveOptions, effective_save_options, media_kinds, profile_url,
    save_job_options, save_options_problem,
};
use crate::instagram::profile_service::ProfileService;
use crate::instagram::saved_service::{SavedService, SharedSession};
use crate::instagram::texts::is_plan_warning;

const NOTHING_TO_BACK_UP: &str = "Nothing to back up.";
const CANCELLED: &str = "The backup was cancelled.";

/// How a screen's backup stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenBackupState {
    Running,
    Done,
    Failed,
    Cancelled,
}

/// "Back up this profile" from the screen: its parts run in turn as one job, which goes on between them while no
/// backup runs. What it warned of so far, and how it ended (TS `ScreenBackupView`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenBackupView {
    pub username: String,
    pub state: ScreenBackupState,
    /// What needs saying beyond each part's own progress ("This profile has no highlights.").
    pub warnings: Vec<String>,
    /// Why it failed, or was stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether one of its backups started: one that was refused before that has nothing to say of any backup's
    /// panel.
    pub ran: bool,
}

/// What a start refused because the screen's profile job goes on answers.
fn screen_job_goes_on() -> StartResult {
    StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
}

/// The account a profile, highlights or tagged backup's target belongs to.
pub fn profile_account(target_id: Option<&str>) -> Option<String> {
    static ACCOUNT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:profile|highlights|tagged)-(.+)$").expect("valid regex"));
    ACCOUNT.captures(target_id?).map(|c| c[1].to_string())
}

/// Tells the screens of their backup (the `screenBackup` event).
pub type TellScreen = Arc<dyn Fn(Option<&ScreenBackupView>) + Send + Sync>;

/// What the screens' backups need from the app.
pub struct ScreenBackupsDeps {
    pub jobs: Jobs,
    pub backups: Backups,
    pub lane: InstagramLane,
    pub session: SharedSession,
    pub profiles: ProfileService,
    pub saved: SavedService,
    /// Tells the screens (the `screenBackup` event); called with the screen state locked: it must not call back.
    pub tell: TellScreen,
}

/// The last profile job a screen started that got as far as a backup, and the account its backups are kept under.
#[derive(Clone)]
struct LastScreen {
    request: JobRequest,
    username: String,
    account: String,
    job_id: String,
}

#[derive(Default)]
struct State {
    /// The profile job a screen started last; until it ends, no other backup starts from the screens.
    job_id: Option<String>,
    /// That job as the screen sees it, followed to its end; forgotten once another backup starts after it ended.
    view: Option<ScreenBackupView>,
    /// Continue starts that job again while the last backup is one of its parts; Saved's and the Highlights tab's
    /// own backups forget it.
    last: Option<LastScreen>,
}

struct Inner {
    deps: ScreenBackupsDeps,
    state: Mutex<State>,
    /// Held while a start checks whether it may start and creates its job.
    starting: Mutex<()>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tell(&self, state: &mut State, view: Option<ScreenBackupView>) {
        state.view = view;
        (self.deps.tell)(state.view.as_ref());
    }

    /// The screen's job hasn't ended: it may be between its parts, when no backup runs.
    fn goes_on(&self, state: &State) -> bool {
        state
            .job_id
            .as_deref()
            .and_then(|id| self.deps.jobs.get(id))
            .is_some_and(|job| !job.state.is_ended())
    }

    fn signed_in(&self) -> bool {
        self.deps
            .session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .signed_in()
    }
}

/// The backups the Instagram screens start, and what the screens hear of the profile job "Back up this profile"
/// runs. Clones are the same.
#[derive(Clone)]
pub struct ScreenBackups {
    inner: Arc<Inner>,
}

/// A screen job as its listener follows it.
struct Follow {
    view: ScreenBackupView,
    request: JobRequest,
    /// The start's answer, until it is given.
    answer: Option<oneshot::Sender<StartResult>>,
}

impl ScreenBackups {
    pub fn new(deps: ScreenBackupsDeps) -> Self {
        Self {
            inner: Arc::new(Inner {
                deps,
                state: Mutex::new(State::default()),
                starting: Mutex::new(()),
            }),
        }
    }

    /// The screen's backup as the screens show it.
    pub fn view(&self) -> Option<ScreenBackupView> {
        self.inner.state().view.clone()
    }

    /// The profile job a screen started last hasn't ended.
    pub fn goes_on(&self) -> bool {
        let inner = &self.inner;
        inner.goes_on(&inner.state())
    }

    /// Every backup view the backups report (their `on_backup`): a backup that isn't the screen job's (Saved's, a
    /// tab's, an API job's) makes the screen's ended one old news.
    pub fn backup_changed(&self, backup: Option<&BackupView>) {
        let inner = &self.inner;
        if backup.is_none_or(|b| b.state != BackupState::Running) {
            return;
        }
        let mut state = inner.state();
        let ended = state
            .view
            .as_ref()
            .is_some_and(|v| v.state != ScreenBackupState::Running);
        if ended && !inner.goes_on(&state) {
            inner.tell(&mut state, None);
        }
    }

    /// "Back up this profile": the ticked parts in turn (posts, highlights, tagged posts) as one profile job, the
    /// sequence API jobs run too. Answered once its first backup runs, or with the error the job ended with first.
    pub async fn start_profile_backup(
        &self,
        username: &str,
        options: &ProfileSaveOptions,
    ) -> StartResult {
        let inner = &self.inner;
        let effective = effective_save_options(options, inner.signed_in());
        if let Some(problem) = save_options_problem(&effective) {
            return StartResult::failed(problem);
        }
        let request = JobRequest {
            options: Some(save_job_options(&effective)),
            ..JobRequest::url(profile_url(username))
        };
        // a job holding the lane's turn would have this backup come between its parts
        let busy = || inner.deps.backups.is_running() || inner.deps.lane.busy();
        self.start_screen_job(request, username, busy).await
    }

    /// Stops the backup running (a screen job's part ends its job with it); between a screen job's parts, when no
    /// backup runs, cancels the job and resolves once it has ended.
    pub async fn stop_backup(&self) {
        let inner = &self.inner;
        let between_parts = {
            let state = inner.state();
            match &state.job_id {
                Some(id) if !inner.deps.backups.is_running() && inner.goes_on(&state) => {
                    Some(id.clone())
                }
                _ => None,
            }
        };
        let Some(id) = between_parts else {
            return inner.deps.backups.stop().await;
        };
        inner.deps.jobs.cancel(&id);
        if let Some(ended) = inner.deps.jobs.ended(&id) {
            ended.await;
        }
    }

    /// Starts the last backup again (Continue), whatever it backs up; when it was a part of a profile job a screen
    /// started, that job again, so every part runs in turn (those done go fast: their ledgers know what is saved).
    pub async fn continue_backup(&self) -> StartResult {
        let inner = &self.inner;
        let backups = &inner.deps.backups;
        let last = inner.state().last.clone();
        let target = backups.target().map(|t| t.id);
        let Some(last) =
            last.filter(|l| profile_account(target.as_deref()).as_deref() == Some(&l.account))
        else {
            if self.goes_on() {
                return StartResult::failed(BACKUP_RUNNING);
            }
            return backups.continue_last().await;
        };
        if backups.is_running() {
            return StartResult::failed(BACKUP_RUNNING);
        }
        // a job whose backup was stopped (or pushed back) ends as that backup settles; one between its parts goes on
        if backups.view().map(|v| v.state) != Some(BackupState::Finished)
            && let Some(ended) = inner.deps.jobs.ended(&last.job_id)
        {
            ended.await;
        }
        // something may have started meanwhile
        let busy = || backups.is_running() || self.goes_on() || inner.deps.lane.busy();
        self.start_screen_job(last.request, &last.username, busy)
            .await
    }

    /// Saved's own backup of a collection; refused while the screen's profile job goes on.
    pub async fn start_saved_backup(&self, collection_id: &str) -> StartResult {
        if self.goes_on() {
            return screen_job_goes_on();
        }
        let result = self.inner.deps.saved.start_backup(collection_id).await;
        self.forget_last_when(&result);
        result
    }

    /// The Highlights tab's own backup: every highlight's stories of the kinds picked.
    pub async fn start_highlights_backup(
        &self,
        username: &str,
        photos: bool,
        videos: bool,
    ) -> StartResult {
        let kinds = ProfileSaveOptions {
            photos,
            videos,
            ..DEFAULT_SAVE_OPTIONS
        };
        if let Some(problem) = save_options_problem(&kinds) {
            return StartResult::refused(problem, StartReason::Error);
        }
        if self.goes_on() {
            return screen_job_goes_on();
        }
        let result = self
            .inner
            .deps
            .profiles
            .start_highlights_backup(username, &media_kinds(photos, videos))
            .await;
        self.forget_last_when(&result);
        result
    }

    /// A backup started outside the screen's job: Continue no longer goes to that job.
    fn forget_last_when(&self, result: &StartResult) {
        if result.is_ok() {
            self.inner.state().last = None;
        }
    }

    /// A profile job for a screen, unless `busy` says no: answered once it runs (Continue starts it again from then
    /// on), or as it ended first; done without a backup is answered with why (its warnings: "This profile has no
    /// highlights."). The screen hears of it until it ends.
    async fn start_screen_job(
        &self,
        request: JobRequest,
        username: &str,
        busy: impl FnOnce() -> bool,
    ) -> StartResult {
        let inner = &self.inner;
        let (answer, answered) = oneshot::channel();
        let follow = Arc::new(Mutex::new(Follow {
            view: ScreenBackupView {
                username: username.to_string(),
                state: ScreenBackupState::Running,
                warnings: Vec::new(),
                error: None,
                ran: false,
            },
            request: request.clone(),
            answer: Some(answer),
        }));
        {
            let _starting = inner.starting.lock().unwrap_or_else(|e| e.into_inner());
            if busy() {
                return StartResult::failed(BACKUP_RUNNING);
            }
            let listener = {
                let follow = follow.clone();
                let weak = Arc::downgrade(inner);
                move |event: &JobEvent| hear(&weak, &follow, event)
            };
            // followed from before its runner starts: it may run (or end) in this call
            let (job, _unsubscribe) = inner.deps.jobs.create_followed(request, listener);
            let follow = lock(&follow);
            let mut state = inner.state();
            state.job_id = Some(job.id);
            inner.tell(&mut state, Some(follow.view.clone()));
        }
        answered
            .await
            .unwrap_or_else(|_| StartResult::failed(CANCELLED))
    }
}

fn lock(follow: &Mutex<Follow>) -> MutexGuard<'_, Follow> {
    follow.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the screen's job tells: running once its first backup started, each warning as it comes (not its posts'
/// plan, which the screen showed before the start), and how it ended.
fn hear(inner: &Weak<Inner>, follow: &Mutex<Follow>, event: &JobEvent) {
    let Some(inner) = inner.upgrade() else {
        return;
    };
    let mut follow = lock(follow);
    let answer = match &event.body {
        JobEventBody::State {
            state: JobState::Running,
        } => {
            follow.view.ran = true;
            // running once its first backup started: the backup going on is the job's
            let account = profile_account(inner.deps.backups.target().map(|t| t.id).as_deref());
            let mut state = inner.state();
            if let Some(account) = account {
                state.last = Some(LastScreen {
                    request: follow.request.clone(),
                    username: follow.view.username.clone(),
                    account,
                    job_id: event.job_id.clone(),
                });
            }
            tell_if_current(&inner, &mut state, &event.job_id, &follow.view);
            Some(StartResult::Ok)
        }
        JobEventBody::Warning { message } if !is_plan_warning(message) => {
            follow.view.warnings.push(message.clone());
            tell_if_current(&inner, &mut inner.state(), &event.job_id, &follow.view);
            None
        }
        JobEventBody::End { job } => {
            follow.view = ended_view(&follow.view, job);
            tell_if_current(&inner, &mut inner.state(), &event.job_id, &follow.view);
            Some(ended_answer(job))
        }
        _ => None,
    };
    if let Some(result) = answer
        && let Some(answer) = follow.answer.take()
    {
        let _ = answer.send(result);
    }
}

fn tell_if_current(inner: &Inner, state: &mut State, job_id: &str, view: &ScreenBackupView) {
    if state.job_id.as_deref() == Some(job_id) {
        inner.tell(state, Some(view.clone()));
    }
}

/// The screen's view of its job once it ended.
fn ended_view(view: &ScreenBackupView, job: &Job) -> ScreenBackupView {
    let state = match job.state {
        JobState::Queued | JobState::Running => ScreenBackupState::Running,
        JobState::Done => ScreenBackupState::Done,
        JobState::Failed => ScreenBackupState::Failed,
        JobState::Cancelled => ScreenBackupState::Cancelled,
    };
    ScreenBackupView {
        username: view.username.clone(),
        state,
        warnings: job
            .warnings
            .iter()
            .filter(|w| !is_plan_warning(w))
            .cloned()
            .collect(),
        error: if job.state == JobState::Done {
            None
        } else {
            job.error.clone().filter(|e| !e.is_empty())
        },
        ran: view.ran,
    }
}

/// A start answered by its job's end: done without a backup says why, the rest their error.
fn ended_answer(job: &Job) -> StartResult {
    let error = if job.state == JobState::Done {
        let why = job.warnings.join(" ");
        if why.is_empty() {
            NOTHING_TO_BACK_UP.to_string()
        } else {
            why
        }
    } else {
        job.error.clone().unwrap_or_else(|| CANCELLED.to_string())
    };
    StartResult::failed(error)
}
