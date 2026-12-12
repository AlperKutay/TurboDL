//! What a job hears of its own backup (TS `instagram-job.ts` `BackupFollower`): from right before its start (a run
//! reports at once), then only that run.
//!
//! The run reports from its own task, maybe on another thread, while the job's start is still answering. Everything
//! heard before the job has claimed its run is kept, in order, under the follower's one lock, and told once the job is
//! running; what comes after is told under the same lock, so nothing kept can come after it. The run is bound (its
//! target and its settling) as soon as the start answers, before anything else can start in the slot; the TS binds it
//! a few microtasks later, where nothing else can run in between.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use super::job_record::JobRecord;
use super::model::JobProgress;
use crate::instagram::backup::BackupView;
use crate::instagram::backups::{BackupWatcher, Backups};

/// A signed-out backup's progress while it reads posts from their own pages.
pub const READING: &str = "Signed out: reading each post from its own page";

enum Heard {
    View(Box<BackupView>),
    File(PathBuf, bool),
}

#[derive(Default)]
struct State {
    /// The job's run, once its start answered.
    id: Option<String>,
    /// Told: the job runs, and what was kept has been told.
    claimed: bool,
    /// What came before the claim, with whose it was.
    early: Vec<(String, Heard)>,
    last: Option<BackupView>,
    /// Failed posts told so far.
    counted: u64,
}

struct Shared {
    job: JobRecord,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn hear(&self, target_id: &str, heard: Heard) {
        let mut state = self.state();
        if !state.claimed {
            state.early.push((target_id.to_string(), heard));
        } else if state.id.as_deref() == Some(target_id) {
            self.tell(&mut state, heard);
        }
    }

    fn tell(&self, state: &mut State, heard: Heard) {
        match heard {
            Heard::View(view) => {
                self.job.progress(JobProgress {
                    done: view.done,
                    total: view.left.map(|left| view.done + view.failed + left),
                    note: (view.reading == Some(true)).then(|| READING.to_string()),
                    ..JobProgress::default()
                });
                while state.counted < view.failed {
                    self.job.fail_item();
                    state.counted += 1;
                }
                state.last = Some(*view);
            }
            Heard::File(file, existing) => self.job.file(&file, Some(existing)),
        }
    }
}

struct Watcher(Arc<Shared>);

impl BackupWatcher for Watcher {
    fn view(&self, view: &BackupView) {
        self.0
            .hear(&view.target_id, Heard::View(Box::new(view.clone())));
    }

    fn file(&self, target_id: &str, file: &Path, existing: bool) {
        self.0
            .hear(target_id, Heard::File(file.to_path_buf(), existing));
    }
}

type Unwatch = Box<dyn FnOnce() + Send + Sync>;

/// What a job hears of its own backup. It stops hearing the backups when dropped.
pub(crate) struct BackupFollower {
    shared: Arc<Shared>,
    backups: Backups,
    unwatch: Mutex<Option<Unwatch>>,
    /// The job's run settling, as bound.
    run: Mutex<Option<BoxFuture<'static, ()>>>,
}

impl BackupFollower {
    pub(crate) fn new(job: JobRecord, backups: Backups) -> Self {
        Self {
            shared: Arc::new(Shared {
                job,
                state: Mutex::new(State::default()),
            }),
            backups,
            unwatch: Mutex::new(None),
            run: Mutex::new(None),
        }
    }

    /// Starts hearing the backups, right before the job's start is asked for; what came before is not its.
    pub(crate) fn listen(&self) {
        self.close();
        self.shared.state().early.clear();
        let unwatch = self.backups.watch(Arc::new(Watcher(self.shared.clone())));
        *self.unwatch.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(unwatch));
    }

    /// The backup that just started is the job's: called as its start answers, while it is the slot's.
    pub(crate) fn bind(&self) {
        let id = self.backups.target().map(|t| t.id);
        self.shared.state().id = id;
        *self.run.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.backups.settled().boxed());
    }

    /// The job runs: what its backup reported so far is told, and all it reports from now on.
    pub(crate) fn claim(&self) {
        let shared = &self.shared;
        let mut state = shared.state();
        state.claimed = true;
        let early = std::mem::take(&mut state.early);
        for (target_id, heard) in early {
            if state.id.as_deref() == Some(target_id.as_str()) {
                shared.tell(&mut state, heard);
            }
        }
    }

    /// Waits for the job's backup to end, stopping it when the job is cancelled; its last view.
    pub(crate) async fn settled(&self) -> Option<BackupView> {
        let run = self.run.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut run) = run {
            let cancel = self.shared.job.cancel_token().clone();
            tokio::select! {
                biased;
                () = &mut run => {}
                () = cancel.cancelled() => {
                    let id = self.shared.state().id.clone();
                    if id.is_some() && self.backups.target().map(|t| t.id) == id {
                        // the stop is under way once asked for; the run's settling is what is waited for
                        drop(self.backups.stop());
                    }
                    run.await;
                }
            }
        }
        self.shared.state().last.clone()
    }

    /// Stops hearing the backups.
    pub(crate) fn close(&self) {
        let unwatch = self
            .unwatch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(unwatch) = unwatch {
            unwatch();
        }
    }
}

impl Drop for BackupFollower {
    fn drop(&mut self) {
        self.close();
    }
}
