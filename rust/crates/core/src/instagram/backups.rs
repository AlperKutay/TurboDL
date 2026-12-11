//! The account's one backup slot, Saved's collections and profiles alike: one backup at a time (TS `backups.ts`).

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::backup::{
    BackupDeps, BackupRun, BackupTarget, BackupView, Ledgers, MediaFetch, OnChange, PageSource,
    PostReader,
};
use super::media::InstagramMediaKind;
use super::pacer::{PaceClock, SLOW_DOWN};
use super::saved::SavedPost;
use crate::disk::free_space;
use crate::engine::http::Headers;

const VIDEO_BYTES: f64 = 8_000_000.0;
const PHOTO_BYTES: f64 = 600_000.0;
/// Posts over which a backup is a large one.
const LARGE: u64 = 1000;

/// What a backup that can't start because another one runs answers.
pub const BACKUP_RUNNING: &str = "A backup is already running.";
pub const NOTHING_TO_CONTINUE: &str = "There is no backup to continue.";

/// Why a backup didn't start (`Unreadable`: a page TurboDL couldn't read, as a profile's tagged page may be).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartReason {
    SignInRequired,
    Private,
    RateLimited,
    Busy,
    Empty,
    Unreadable,
    Error,
}

/// `{"ok": true}`, or `{"ok": false, "error", "reason"?}`: the TS `StartResult`, and its plain `Result` (no
/// reason) where an answer says only what went wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawStart", into = "RawStart")]
pub enum StartResult {
    Ok,
    Refused {
        error: String,
        reason: Option<StartReason>,
    },
}

impl StartResult {
    pub fn refused(error: impl Into<String>, reason: StartReason) -> Self {
        Self::Refused {
            error: error.into(),
            reason: Some(reason),
        }
    }

    /// Refused with no reason given.
    pub fn failed(error: impl Into<String>) -> Self {
        Self::Refused {
            error: error.into(),
            reason: None,
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }
}

#[derive(Serialize, Deserialize)]
struct RawStart {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<StartReason>,
}

impl From<RawStart> for StartResult {
    fn from(raw: RawStart) -> Self {
        if raw.ok {
            Self::Ok
        } else {
            Self::Refused {
                error: raw.error.unwrap_or_default(),
                reason: raw.reason,
            }
        }
    }
}

impl From<StartResult> for RawStart {
    fn from(result: StartResult) -> Self {
        match result {
            StartResult::Ok => RawStart {
                ok: true,
                error: None,
                reason: None,
            },
            StartResult::Refused { error, reason } => RawStart {
                ok: false,
                error: Some(error),
                reason,
            },
        }
    }
}

/// What a backup's confirmation says (TS `BackupPlan`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// An estimate from the posts loaded so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<f64>,
    /// Free space where the backup goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// Over 1,000 posts.
    pub large: bool,
    /// An earlier backup stopped before the end.
    pub resumes: bool,
}

/// Someone following the backups besides the screens (a job): every view a run reports, every file it puts in the
/// folder.
pub trait BackupWatcher: Send + Sync {
    fn view(&self, _view: &BackupView) {}
    fn file(&self, _target_id: &str, _file: &Path, _existing: bool) {}
}

/// How the last backup is started again (Continue).
pub type Again = Arc<dyn Fn() -> BoxFuture<'static, StartResult> + Send + Sync>;

#[derive(Clone)]
pub struct BackupsDeps {
    pub ledgers: Arc<dyn Ledgers>,
    pub fetch: Arc<dyn MediaFetch>,
    /// The runs' waits.
    pub clock: Arc<dyn PaceClock>,
    /// What the CDN gets with every fetch, asked at each start.
    pub headers: Arc<dyn Fn() -> Headers + Send + Sync>,
    /// Instagram asked to slow down a moment ago.
    pub held: Arc<dyn Fn() -> bool + Send + Sync>,
    pub on_backup: OnChange,
}

#[derive(Default)]
struct Slot {
    /// The backup going on or last run, by its number.
    run: Option<(u64, Arc<BackupRun>)>,
    runs: u64,
    starting: bool,
    again: Option<Again>,
}

impl Slot {
    fn busy(&self) -> bool {
        self.starting || self.run.as_ref().is_some_and(|(_, run)| run.is_running())
    }
}

struct Shared {
    deps: BackupsDeps,
    slot: Mutex<Slot>,
    watchers: Mutex<Vec<(u64, Arc<dyn BackupWatcher>)>>,
    watched: AtomicU64,
}

impl Shared {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn watchers(&self) -> MutexGuard<'_, Vec<(u64, Arc<dyn BackupWatcher>)>> {
        self.watchers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_current(&self, number: u64) -> bool {
        self.slot().run.as_ref().is_some_and(|(n, _)| *n == number)
    }

    /// Tells every watcher; one that panics keeps neither the others nor the run from going on.
    fn tell(&self, each: impl Fn(&dyn BackupWatcher)) {
        let watchers: Vec<_> = self.watchers().iter().map(|(_, w)| w.clone()).collect();
        for watcher in watchers {
            let _ = catch_unwind(AssertUnwindSafe(|| each(watcher.as_ref())));
        }
    }
}

/// Clears `starting` however a start ends.
struct Starting<'a>(&'a Shared);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.slot().starting = false;
    }
}

/// The account's one backup slot: one backup at a time.
#[derive(Clone)]
pub struct Backups {
    shared: Arc<Shared>,
}

impl Backups {
    pub fn new(deps: BackupsDeps) -> Self {
        Self {
            shared: Arc::new(Shared {
                deps,
                slot: Mutex::new(Slot::default()),
                watchers: Mutex::new(Vec::new()),
                watched: AtomicU64::new(0),
            }),
        }
    }

    pub fn is_running(&self) -> bool {
        self.shared.slot().busy()
    }

    /// Starts `target`; refused while another runs, or while Instagram's slow-down holds. A stopped run records its
    /// last item before this one reads the ledger. `again` starts it once more, for Continue; `read` reads a post
    /// known only by its cover from its own page. Answers once the run is going.
    pub async fn start(
        &self,
        target: BackupTarget,
        pages: Arc<dyn PageSource>,
        again: Again,
        read: Option<Arc<dyn PostReader>>,
    ) -> StartResult {
        let shared = &self.shared;
        let (previous, number) = {
            let mut slot = shared.slot();
            if slot.busy() {
                return StartResult::refused(BACKUP_RUNNING, StartReason::Busy);
            }
            slot.starting = true;
            slot.runs += 1;
            (slot.run.as_ref().map(|(_, run)| run.clone()), slot.runs)
        };
        let _starting = Starting(shared);
        if let Some(previous) = previous {
            previous.settled().await;
        }
        if (shared.deps.held)() {
            return StartResult::refused(SLOW_DOWN, StartReason::RateLimited);
        }
        let weak: Weak<Shared> = Arc::downgrade(shared);
        let target_id = target.id.clone();
        let deps = BackupDeps {
            pages,
            fetch: shared.deps.fetch.clone(),
            ledgers: shared.deps.ledgers.clone(),
            clock: shared.deps.clock.clone(),
            random: None,
            headers: (shared.deps.headers)(),
            on_file: Some(Arc::new({
                let weak = weak.clone();
                move |file: &Path, existing: bool| {
                    if let Some(shared) = weak.upgrade()
                        && shared.is_current(number)
                    {
                        shared.tell(|watcher| watcher.file(&target_id, file, existing));
                    }
                }
            })),
            read,
        };
        // a run replaced by a newer one reports nothing more
        let on_change: OnChange = Arc::new(move |view: &BackupView| {
            if let Some(shared) = weak.upgrade()
                && shared.is_current(number)
            {
                // the screens' trouble keeps neither the watchers nor the run from going on
                let _ = catch_unwind(AssertUnwindSafe(|| (shared.deps.on_backup)(view)));
                shared.tell(|watcher| watcher.view(view));
            }
        });
        let run = BackupRun::new(target, deps, on_change);
        {
            let mut slot = shared.slot();
            slot.run = Some((number, run.clone()));
            slot.again = Some(again);
        }
        if let Some(token) = run.claim() {
            tokio::spawn(run.drive(token));
        }
        StartResult::Ok
    }

    /// Starts the last backup again, whatever it backs up.
    pub async fn continue_last(&self) -> StartResult {
        let again = self.shared.slot().again.clone();
        match again {
            Some(again) => again().await,
            None => StartResult::failed(NOTHING_TO_CONTINUE),
        }
    }

    /// Tells `watcher` every view and file of the backups from now on, until the returned function is called.
    pub fn watch(&self, watcher: Arc<dyn BackupWatcher>) -> impl FnOnce() + Send + Sync + use<> {
        let number = self.shared.watched.fetch_add(1, Ordering::Relaxed);
        self.shared.watchers().push((number, watcher));
        let weak = Arc::downgrade(&self.shared);
        move || {
            if let Some(shared) = weak.upgrade() {
                shared.watchers().retain(|(n, _)| *n != number);
            }
        }
    }

    /// Stops the backup going on at once; the future resolves once the item in flight is dropped.
    pub fn stop(&self) -> impl Future<Output = ()> + Send + use<> {
        let stopping = self.current().map(|run| run.stop());
        async move {
            if let Some(stopping) = stopping {
                stopping.await;
            }
        }
    }

    pub fn view(&self) -> Option<BackupView> {
        self.current().map(|run| run.view())
    }

    /// The backup going on or last run.
    pub fn target(&self) -> Option<BackupTarget> {
        self.current().map(|run| run.target().clone())
    }

    /// Resolves when no backup is going on any more.
    pub fn settled(&self) -> impl Future<Output = ()> + Send + use<> {
        let settling = self.current().map(|run| run.settled());
        async move {
            if let Some(settling) = settling {
                settling.await;
            }
        }
    }

    /// What a backup's confirmation says: the count, an estimate from the posts loaded so far, free space, and
    /// whether it continues an earlier one.
    pub fn plan(
        &self,
        id: &str,
        count: Option<u64>,
        sample: &[SavedPost],
        dir: &Path,
    ) -> BackupPlan {
        let sample_bytes: f64 = sample
            .iter()
            .flat_map(|post| &post.items)
            .map(|item| match item.kind {
                InstagramMediaKind::Video => VIDEO_BYTES,
                InstagramMediaKind::Image => PHOTO_BYTES,
            })
            .sum();
        let ledger = self.shared.deps.ledgers.load(id);
        BackupPlan {
            count,
            bytes: count
                .filter(|_| !sample.is_empty())
                .map(|count| count as f64 * sample_bytes / sample.len() as f64),
            free_bytes: free_space(dir),
            large: count.unwrap_or(0) > LARGE,
            // a run of fewer kinds that got to the end is finished, though other kinds never reached it
            resumes: !ledger.saved.is_empty() && ledger.unfinished,
        }
    }

    fn current(&self) -> Option<Arc<BackupRun>> {
        self.shared.slot().run.as_ref().map(|(_, run)| run.clone())
    }
}
