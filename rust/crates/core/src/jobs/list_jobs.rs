//! A profile list in the app (TS `controller.ts`: the list's store and deps, `runListProfile`, and the check
//! `continueProfileList` makes): its file `instagram-profile-list.json`, each of its profiles run as an ordinary
//! profile job, and its waits, which hold nothing of the account's (no pace, no read slot, no backup slot).
//!
//! The app's core makes one [`ListDeps`] for its [`ProfileLists`](super::profile_lists::ProfileLists), flushes
//! [`ProfileListFile`] as it quits (after stopping the list), and tells the screens and the notifications through
//! `on_change` and `notify`: both are called with the list's lock released, in the order of the changes; they may
//! read the list or stop it, but must not start, continue or close it.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::job_record::{JobClock, NO_RESULT};
use super::model::{JobEvent, JobEventBody, JobRequest};
use super::profile_lists::{ProfileListsDeps, ProfileRun, ProgressSink, RunEnded};
use super::registry::Jobs;
use crate::instagram::options::{
    ProfileSaveOptions, effective_save_options, profile_url, save_job_options, save_options_problem,
};
use crate::instagram::profile_list::ProfileListView;
use crate::instagram::profile_service::ProfileService;
use crate::store::JsonStore;

/// The list's file in the user data folder (as the Electron app names it).
pub const LIST_FILE: &str = "instagram-profile-list.json";
/// As every store of the app's: a burst of changes is written once.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// What the list's file holds: the list as the app writes it, or whatever JSON it was found to hold.
enum ListDocument {
    List(ProfileListView),
    Read(Value),
}

impl Serialize for ListDocument {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::List(list) => list.serialize(serializer),
            Self::Read(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ListDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(Self::Read)
    }
}

/// The list's file, written as every store of the app's (pretty JSON through a temp file and a rename, the last of a
/// burst of changes after 300 ms); a file that isn't JSON is copied to `.bak` and read as none.
pub struct ProfileListFile {
    store: JsonStore<ListDocument>,
}

impl ProfileListFile {
    pub fn new(user_data_dir: &Path) -> Self {
        Self {
            store: JsonStore::new(user_data_dir.join(LIST_FILE), DEBOUNCE),
        }
    }

    /// The file's JSON as it is, for the list to check; None when there is none (or `null`).
    pub fn load(&self) -> Option<Value> {
        match self.store.load(|| ListDocument::Read(Value::Null)) {
            ListDocument::Read(Value::Null) => None,
            ListDocument::Read(value) => Some(value),
            ListDocument::List(list) => serde_json::to_value(list).ok(),
        }
    }

    /// Keeps the list (written after the debounce; must run on a tokio runtime); None deletes the file, a write still
    /// pending with it.
    pub fn save(&self, list: Option<&ProfileListView>) -> io::Result<()> {
        match list {
            Some(list) => {
                self.store.save(ListDocument::List(list.clone()));
                Ok(())
            }
            None => self.store.remove(),
        }
    }

    /// Writes a change still pending now (as the app quits).
    pub fn flush(&self) -> io::Result<()> {
        self.store.flush()
    }
}

/// Why a list that stopped can't go on now (TS controller `continueProfileList`): it could save nothing (tagged
/// posts alone, signed out).
pub fn continue_problem(list: &ProfileListView, signed_in: bool) -> Option<String> {
    save_options_problem(&effective_save_options(&list.options, signed_in)).map(str::to_string)
}

/// One of the list's profiles as an ordinary profile job (not a screen's): the files it fetched, its progress, its
/// cancel. Its options are the list's as they are: tagged posts asked for without a session are skipped by the job
/// with a warning, which the profile's row shows.
///
/// The job's runner runs its first steps in this call ([`Jobs::create`]): call it from a runtime task, holding no lock
/// its listeners (`progress`) take.
pub fn run_list_profile(
    jobs: &Jobs,
    username: &str,
    options: &ProfileSaveOptions,
    progress: ProgressSink,
) -> ProfileRun {
    let request = JobRequest {
        options: Some(save_job_options(options)),
        ..JobRequest::url(profile_url(username))
    };
    let fetched = Arc::new(AtomicU64::new(0));
    // followed from before its runner starts: nothing it reports is missed
    let listener = {
        let fetched = fetched.clone();
        move |event: &JobEvent| match &event.body {
            // files already in place count as saved, not as fetched
            JobEventBody::File {
                existing: Some(false),
                ..
            } => {
                fetched.fetch_add(1, Ordering::SeqCst);
            }
            JobEventBody::Progress { progress: p } => progress(p),
            _ => {}
        }
    };
    let (job, unsubscribe) = jobs.create_followed(request, listener);
    // a job just created is kept
    let ended = jobs.ended(&job.id);
    let ended = async move {
        let Some(ended) = ended else {
            unsubscribe.unsubscribe();
            return Err(NO_RESULT.to_string());
        };
        let job = ended.await;
        unsubscribe.unsubscribe();
        Ok(RunEnded {
            job,
            fetched: fetched.load(Ordering::SeqCst),
        })
    };
    let cancel = {
        let (jobs, id) = (jobs.clone(), job.id);
        Arc::new(move || {
            jobs.cancel(&id);
            Ok(())
        })
    };
    ProfileRun {
        ended: ended.boxed(),
        cancel,
    }
}

/// Tells the screens (and the bot, later) of the list.
pub type ListChanged = Arc<dyn Fn(Option<&ProfileListView>) + Send + Sync>;
/// Tells the user the list finished, or stopped by itself.
pub type ListNotice = Arc<dyn Fn(&str) + Send + Sync>;

/// What the app's list runs on: the jobs, its file, the Profiles index, the app's clock and Tokio's timers.
pub struct ListDeps {
    pub jobs: Jobs,
    pub file: Arc<ProfileListFile>,
    pub profiles: ProfileService,
    /// Epoch ms; the system clock unless given (as the TS controller's injected `now`).
    pub now: Option<JobClock>,
    /// May read the list (`view`) or stop it; must not start, continue or close it.
    pub on_change: ListChanged,
    /// May read the list (`view`) or stop it; must not start, continue or close it.
    pub notify: ListNotice,
}

impl ProfileListsDeps for ListDeps {
    fn run_profile(
        &self,
        username: &str,
        options: &ProfileSaveOptions,
        progress: ProgressSink,
    ) -> ProfileRun {
        run_list_profile(&self.jobs, username, options, progress)
    }

    fn wait(&self, ms: u64, cancel: &CancellationToken) -> BoxFuture<'static, Result<(), String>> {
        let cancel = cancel.clone();
        async move {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                () = cancel.cancelled() => {}
            }
            Ok(())
        }
        .boxed()
    }

    fn now(&self) -> i64 {
        match &self.now {
            Some(now) => now(),
            None => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64),
        }
    }

    fn random(&self) -> f64 {
        fastrand::f64()
    }

    fn load(&self) -> Option<Value> {
        self.file.load()
    }

    fn save(&self, list: Option<&ProfileListView>) -> Result<(), String> {
        self.file.save(list).map_err(|e| e.to_string())
    }

    fn on_change(&self, list: Option<&ProfileListView>) {
        (self.on_change)(list);
    }

    fn notify(&self, text: &str) {
        (self.notify)(text);
    }

    /// The index keeps Instagram's own casing of the name.
    fn saved_total(&self, username: &str) -> Option<u64> {
        let username = username.to_lowercase();
        self.profiles
            .profiles_list()
            .into_iter()
            .find(|entry| entry.username.to_lowercase() == username)
            .map(|entry| entry.saved as u64)
    }
}
