//! Follows a job's downloads to their end (TS `jobs/follow-downloads.ts`).
//!
//! The TS follower listens to the manager's `update`, `completed` and `removed` events, called synchronously. Here it
//! reads the manager's broadcast ([`DownloadManager::subscribe`]): it subscribes before it looks at the list, so
//! nothing between the two is missed; an event it already knew from the list is seen again harmlessly. A follower
//! that fell behind the broadcast (`Lagged`) looks at the list again instead. Events are read after the fact, so a
//! pause it reads may belong to a removal that has since ended: a paused download no longer in the list was removed.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use indexmap::IndexMap;
use tokio::sync::broadcast::error::RecvError;

use super::job_record::JobRecord;
use super::model::JobProgress;
use crate::manager::{DownloadManager, DownloadView, ManagerEvent};
use crate::model::{DownloadRecord, DownloadStatus};

const PAUSED: &str = "A download was paused in TurboDL.";
const REMOVED: &str = "A download was removed in TurboDL.";
const FAILED: &str = "The download failed.";

/// How following a job's downloads ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowOutcome {
    Completed,
    /// The first download that failed, once all of them have ended.
    Error(String),
    /// A download was paused or removed in TurboDL.
    Stopped(String),
    /// The job was cancelled: its unfinished downloads were removed with their files.
    Cancelled,
}

struct Follow<'a> {
    manager: &'a DownloadManager,
    ids: &'a [String],
    job: &'a JobRecord,
    wanted: HashSet<&'a str>,
    latest: HashMap<String, DownloadView>,
    completed: HashSet<String>,
    /// In the order they first failed, as a JS `Map`: one seen failed again keeps its place (`set`); one that runs
    /// again or completes leaves (`delete`), and goes last if it fails once more.
    errors: IndexMap<String, String>,
}

impl Follow<'_> {
    fn report_progress(&self) {
        let mut bytes = 0;
        let mut total_bytes = 0;
        let mut sizes_known = true;
        let mut speed = 0.0;
        for id in self.ids {
            let Some(view) = self.latest.get(id) else {
                sizes_known = false;
                continue;
            };
            bytes += view.record.received;
            speed += view.speed;
            match view.record.size {
                Some(size) => total_bytes += size,
                None => sizes_known = false,
            }
        }
        self.job.progress(JobProgress {
            done: self.completed.len() as u64,
            total: Some(self.ids.len() as u64),
            bytes: Some(bytes),
            total_bytes: sizes_known.then_some(total_bytes),
            speed: Some(speed),
            note: None,
        });
    }

    /// The outcome once every download has ended.
    fn finish_if_ended(&self) -> Option<FollowOutcome> {
        self.report_progress();
        if self.completed.len() + self.errors.len() < self.wanted.len() {
            return None;
        }
        Some(match self.errors.values().next() {
            Some(message) => FollowOutcome::Error(message.clone()),
            None => FollowOutcome::Completed,
        })
    }

    fn see(&mut self, record: &DownloadRecord) -> Option<FollowOutcome> {
        let id = &record.id;
        if !self.wanted.contains(id.as_str()) || self.completed.contains(id) {
            return None;
        }
        // a removal pauses the task first; its `Removed` event follows
        if self.manager.is_removing(id) {
            return None;
        }
        match record.status {
            DownloadStatus::Paused => Some(FollowOutcome::Stopped(
                if self.manager.get(id).is_none() {
                    REMOVED
                } else {
                    PAUSED
                }
                .to_string(),
            )),
            DownloadStatus::Completed => {
                self.errors.shift_remove(id);
                self.completed.insert(id.clone());
                self.job
                    .file(&Path::new(&record.dir).join(&record.filename), None);
                None
            }
            DownloadStatus::Error => {
                // a download that failed already keeps its place, with its latest error
                self.errors.insert(
                    id.clone(),
                    record.error.clone().unwrap_or_else(|| FAILED.to_string()),
                );
                None
            }
            _ => {
                self.errors.shift_remove(id);
                None
            }
        }
    }

    /// Looks at the list: downloads that ended before the follower listened (or while it fell behind) still count;
    /// one no longer there was removed.
    fn scan(&mut self) -> Option<FollowOutcome> {
        let views: HashMap<String, DownloadView> = self
            .manager
            .list()
            .into_iter()
            .map(|v| (v.record.id.clone(), v))
            .collect();
        let mut gone = false;
        for id in self.ids {
            let Some(view) = views.get(id) else {
                gone = true;
                continue;
            };
            self.latest.insert(id.clone(), view.clone());
            if let Some(outcome) = self.see(&view.record) {
                return Some(outcome);
            }
        }
        if gone {
            return Some(FollowOutcome::Stopped(REMOVED.to_string()));
        }
        self.finish_if_ended()
    }

    fn on_update(&mut self, views: Vec<DownloadView>) -> Option<FollowOutcome> {
        for view in views {
            if !self.wanted.contains(view.record.id.as_str()) {
                continue;
            }
            self.latest.insert(view.record.id.clone(), view.clone());
            if let Some(outcome) = self.see(&view.record) {
                return Some(outcome);
            }
        }
        self.finish_if_ended()
    }

    fn on_completed(&mut self, record: &DownloadRecord) -> Option<FollowOutcome> {
        if let Some(view) = self
            .manager
            .list()
            .into_iter()
            .find(|v| v.record.id == record.id)
        {
            self.latest.insert(record.id.clone(), view);
        }
        if let Some(outcome) = self.see(record) {
            return Some(outcome);
        }
        self.finish_if_ended()
    }
}

/// Removes the downloads not completed, with their partial files; a cancelled job's end.
async fn remove_unfinished(manager: &DownloadManager, unfinished: Vec<String>) -> FollowOutcome {
    manager.remove(&unfinished, true).await;
    FollowOutcome::Cancelled
}

/// Follows the downloads `ids` until each one has ended; reports their files and progress on `job`.
pub async fn follow_downloads(
    manager: &DownloadManager,
    ids: &[String],
    job: &JobRecord,
) -> FollowOutcome {
    let cancel = job.cancel_token();
    if cancel.is_cancelled() {
        let unfinished = ids
            .iter()
            .filter(|id| manager.get(id).map(|r| r.status) != Some(DownloadStatus::Completed))
            .cloned()
            .collect();
        return remove_unfinished(manager, unfinished).await;
    }
    let mut events = manager.subscribe();
    let mut follow = Follow {
        manager,
        ids,
        job,
        wanted: ids.iter().map(String::as_str).collect(),
        latest: HashMap::new(),
        completed: HashSet::new(),
        errors: IndexMap::new(),
    };
    if let Some(outcome) = follow.scan() {
        return outcome;
    }
    loop {
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let unfinished = ids
                    .iter()
                    .filter(|id| !follow.completed.contains(*id))
                    .cloned()
                    .collect();
                return remove_unfinished(manager, unfinished).await;
            }
            event = events.recv() => match event {
                Ok(ManagerEvent::Update(views)) => follow.on_update(views),
                Ok(ManagerEvent::Completed(record)) => follow.on_completed(&record),
                Ok(ManagerEvent::Removed(removed)) => removed
                    .iter()
                    .any(|id| follow.wanted.contains(id.as_str()))
                    .then(|| FollowOutcome::Stopped(REMOVED.to_string())),
                Ok(ManagerEvent::Idle) => None,
                Err(RecvError::Lagged(_)) => follow.scan(),
                // the manager is gone (the app quits): nothing more will end
                Err(RecvError::Closed) => Some(FollowOutcome::Cancelled),
            },
        };
        if let Some(outcome) = outcome {
            return outcome;
        }
    }
}
