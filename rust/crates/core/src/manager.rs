//! The download list and queue: starts downloads up to `max_concurrent`, persists `state.json`
//! and emits views of running and changed downloads. Port of `apps/desktop/src/main/manager.ts`.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared, join_all};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;
use tokio::task::{AbortHandle, JoinHandle};

use crate::consts::TEMP_SUFFIX;
use crate::engine::task::TaskHandle;
use crate::filename::unique_name;
use crate::media::stream_task::stream_temp_files;
use crate::model::{
    DownloadKind, DownloadRecord, DownloadStatus, NewDownload, StateFile, StreamOrigin,
    YtdlpOptions,
};
use crate::settings::Settings;
use crate::store::JsonStore;

/// How long `shutdown` waits for running downloads to stop.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
const EVENT_CAPACITY: usize = 256;

pub type SettingsFn = Arc<dyn Fn() -> Settings + Send + Sync>;
pub type CreateTask = Arc<dyn Fn(DownloadRecord) -> Arc<dyn TaskHandle> + Send + Sync>;
pub type NewId = Arc<dyn Fn() -> String + Send + Sync>;
pub type FilesOf = Arc<dyn Fn(&DownloadRecord) -> Vec<PathBuf> + Send + Sync>;

/// What the manager is built from.
///
/// `settings`, `create_task` and `new_id` are called with the manager's lock held: they must not
/// call back into the manager, nor take a lock that a caller of the manager may hold while calling
/// it. `files_of` is called without the lock.
pub struct ManagerOptions {
    pub store: Arc<JsonStore<StateFile>>,
    pub settings: SettingsFn,
    pub create_task: CreateTask,
    /// How often views are emitted (and every 4th time, while running, state is saved).
    pub tick: Duration,
    /// Id generator; a time-based random id when `None`.
    pub new_id: Option<NewId>,
    /// The files `remove(_, true)` deletes; `default_files_of` when `None`.
    pub files_of: Option<FilesOf>,
}

impl ManagerOptions {
    pub fn new(
        store: Arc<JsonStore<StateFile>>,
        settings: SettingsFn,
        create_task: CreateTask,
    ) -> Self {
        Self {
            store,
            settings,
            create_task,
            tick: Duration::from_millis(500),
            new_id: None,
            files_of: None,
        }
    }
}

/// When a new download starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Now,
    /// Waits for the scheduler.
    Later,
}

/// A record as the UI and the API see it: no request headers, stored cookies or stream details,
/// plus the live numbers of its task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadView {
    #[serde(flatten)]
    pub record: DownloadRecord,
    pub speed: f64,
    pub eta: Option<f64>,
    pub connections: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ManagerEvent {
    /// Views of running and changed downloads.
    Update(Vec<DownloadView>),
    Removed(Vec<String>),
    Completed(Box<DownloadRecord>),
    /// Nothing runs and nothing waits in the queue.
    Idle,
}

/// The completed file, or the temp files of an unfinished download (none for yt-dlp's, which
/// keeps its own part files).
pub fn default_files_of(record: &DownloadRecord) -> Vec<PathBuf> {
    let dir = Path::new(&record.dir);
    if record.status == DownloadStatus::Completed {
        return vec![dir.join(&record.filename)];
    }
    match record.kind {
        DownloadKind::Http => vec![dir.join(format!("{}{TEMP_SUFFIX}", record.filename))],
        DownloadKind::Stream => stream_temp_files(record),
        DownloadKind::Ytdlp => Vec::new(),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `<ms in base 36>-<8 random base-36 chars>`, like the TS `randomId`.
fn random_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = now_ms().max(0) as u64;
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_u64(ms);
    let mut random = base36(hasher.finish());
    random.truncate(8);
    format!("{}-{random}", base36(ms))
}

/// The error a panicking task leaves on its record (the TS `describeError` fallback); the panic
/// text itself stays out of the UI.
const PANIC_ERROR: &str = "Unknown error.";

/// Whether two names (or folders) are the same one on this system's usual file system: Windows and macOS don't tell
/// upper and lower case apart.
fn same_path(a: &str, b: &str) -> bool {
    a == b || (cfg!(any(windows, target_os = "macos")) && a.to_lowercase() == b.to_lowercase())
}

/// Copies `file` to `<file>.bak`.
fn backup(file: &Path) -> io::Result<()> {
    let mut bak = file.as_os_str().to_owned();
    bak.push(".bak");
    fs::copy(file, PathBuf::from(bak)).map(|_| ())
}

/// The downloads in `state.json`, read record by record: a record this build can't parse is
/// skipped (and the file backed up to `.bak` once) instead of losing the whole list. A file that
/// can't be read or parsed is backed up and the list starts empty; the error is the failed backup,
/// for a file the next save will replace without a copy.
fn load_records(file: &Path) -> (Vec<DownloadRecord>, io::Result<()>) {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Vec::new(), Ok(())),
        // unreadable (locked, not UTF-8, ...): keep a copy before it gets overwritten
        Err(_) => return (Vec::new(), backup(file)),
    };
    let Ok(Value::Object(state)) = serde_json::from_str::<Value>(&text) else {
        return (Vec::new(), backup(file));
    };
    let downloads = match state.get("downloads") {
        None | Some(Value::Null) => return (Vec::new(), Ok(())),
        Some(Value::Array(list)) => list,
        Some(_) => return (Vec::new(), backup(file)),
    };
    let mut skipped = false;
    let mut records: Vec<DownloadRecord> = Vec::with_capacity(downloads.len());
    for value in downloads {
        match DownloadRecord::deserialize(value) {
            Ok(record) => match records.iter_mut().find(|r| r.id == record.id) {
                // like the TS Map: a repeated id replaces the earlier record in its place
                Some(slot) => *slot = record,
                None => records.push(record),
            },
            Err(_) => skipped = true,
        }
    }
    let saved = if skipped { backup(file) } else { Ok(()) };
    (records, saved)
}
/// `ytdlp` without the stored browser cookies (and without fields only a newer build knows).
fn public_ytdlp(ytdlp: &YtdlpOptions) -> YtdlpOptions {
    YtdlpOptions {
        format_selector: ytdlp.format_selector.clone(),
        audio_only: ytdlp.audio_only,
        cookies: None,
        extra: serde_json::Map::new(),
    }
}

/// Drops the browser's cookies and credentials of a completed download: only fetching it needed them, and `state.json`
/// is plain text. True when there were any.
fn forget_cookies(record: &mut DownloadRecord) -> bool {
    let before = record.headers.len();
    record.headers.retain(|name, _| {
        !["cookie", "authorization"].contains(&name.to_ascii_lowercase().as_str())
    });
    let mut had = record.headers.len() != before;
    if let Some(ytdlp) = &mut record.ytdlp {
        had |= ytdlp.cookies.take().is_some();
    }
    if let Some(StreamOrigin::Ytdlp { cookies, .. }) =
        record.stream.as_mut().map(|stream| &mut stream.origin)
    {
        had |= cookies.take().is_some();
    }
    had
}

/// Resolves once a run ended and `on_task_done` handled it.
type Done = Shared<BoxFuture<'static, ()>>;

struct Running {
    task: Arc<dyn TaskHandle>,
    done: Done,
    abort: AbortHandle,
}

#[derive(Default)]
struct State {
    /// In insertion order: the queue starts them in this order.
    records: Vec<DownloadRecord>,
    running: HashMap<String, Running>,
    dirty: HashSet<String>,
    removing: HashSet<String>,
    timer: Option<JoinHandle<()>>,
    ticks: u64,
    stopping: bool,
}

impl State {
    fn index(&self, id: &str) -> Option<usize> {
        self.records.iter().position(|r| r.id == id)
    }

    /// The live record: the task's while it runs, else the stored one.
    fn current(&self, record: &DownloadRecord) -> DownloadRecord {
        match self.running.get(&record.id) {
            Some(run) => run.task.record(),
            None => record.clone(),
        }
    }

    fn is_busy(&self) -> bool {
        !self.running.is_empty()
            || self
                .records
                .iter()
                .any(|r| r.status == DownloadStatus::Queued)
    }

    fn state_file(&self) -> StateFile {
        StateFile {
            version: 1,
            downloads: self.records.iter().map(|r| self.current(r)).collect(),
        }
    }

    fn view(&self, record: &DownloadRecord) -> DownloadView {
        let run = self.running.get(&record.id);
        let mut record = self.current(record);
        record.headers = BTreeMap::new();
        record.ytdlp = record.ytdlp.as_ref().map(public_ytdlp);
        record.stream = None;
        record.extra = serde_json::Map::new();
        DownloadView {
            record,
            speed: run.map_or(0.0, |r| r.task.speed()),
            eta: run.and_then(|r| r.task.eta()),
            connections: run.map_or(0, |r| r.task.connections()),
            note: run.and_then(|r| r.task.note()),
        }
    }
}

struct Inner {
    opts: ManagerOptions,
    state: Mutex<State>,
    events: broadcast::Sender<ManagerEvent>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, event: ManagerEvent) {
        // no receiver is fine
        let _ = self.events.send(event);
    }

    fn persist(&self, st: &State) {
        self.opts.store.save(st.state_file());
    }

    fn pump(self: &Arc<Self>, st: &mut State) {
        if st.stopping {
            return;
        }
        let max = (self.opts.settings)().max_concurrent as usize;
        for i in 0..st.records.len() {
            if st.running.len() >= max {
                break;
            }
            let record = &st.records[i];
            if record.status == DownloadStatus::Queued
                && !st.running.contains_key(&record.id)
                && !st.removing.contains(&record.id)
            {
                self.start_task(st, i);
            }
        }
    }

    fn start_task(self: &Arc<Self>, st: &mut State, index: usize) {
        let task = (self.opts.create_task)(st.records[index].clone());
        let record = &mut st.records[index];
        record.status = DownloadStatus::Downloading;
        let id = record.id.clone();
        st.dirty.insert(id.clone());
        // `start` runs here, not in the spawned task, so a pause right after it takes effect.
        let run = task.clone().start();
        let manager = Arc::downgrade(self);
        let run_id = id.clone();
        let handle = tokio::spawn(async move {
            let panicked = AssertUnwindSafe(run).catch_unwind().await.is_err();
            if let Some(inner) = Weak::upgrade(&manager) {
                inner.on_task_done(&run_id, panicked);
            }
        });
        let abort = handle.abort_handle();
        let done = handle.map(|_| ()).boxed().shared();
        st.running.insert(id, Running { task, done, abort });
    }

    fn on_task_done(self: &Arc<Self>, id: &str, panicked: bool) {
        let mut st = self.lock();
        let Some(run) = st.running.remove(id) else {
            return;
        };
        let mut record = run.task.record();
        if panicked {
            record.status = DownloadStatus::Error;
            record.error = Some(PANIC_ERROR.to_string());
        }
        if st.stopping && record.status == DownloadStatus::Paused {
            // paused by shutdown: start again with the app
            record.status = DownloadStatus::Queued;
        }
        if record.status == DownloadStatus::Completed {
            forget_cookies(&mut record);
        }
        let known = match st.index(id) {
            Some(i) => {
                st.records[i] = record.clone();
                true
            }
            None => false,
        };
        st.dirty.insert(id.to_string());
        self.persist(&st);
        if record.status == DownloadStatus::Completed && known {
            self.emit(ManagerEvent::Completed(Box::new(record)));
        }
        self.pump(&mut st);
        if !st.is_busy() && !st.stopping {
            self.emit(ManagerEvent::Idle);
        }
    }

    async fn remove(self: Arc<Self>, ids: Vec<String>, delete_files: bool) {
        let mut removed = Vec::new();
        for id in &ids {
            let done = {
                let mut st = self.lock();
                if st.index(id).is_none() {
                    continue;
                }
                st.removing.insert(id.clone());
                st.running.get(id).map(|run| {
                    run.task.pause();
                    run.done.clone()
                })
            };
            if let Some(done) = done {
                done.await;
            }
            let record = {
                let mut st = self.lock();
                st.removing.remove(id);
                st.dirty.remove(id);
                st.running.remove(id);
                let Some(i) = st.index(id) else {
                    continue;
                };
                st.records.remove(i)
            };
            removed.push(id.clone());
            if delete_files {
                let files = match &self.opts.files_of {
                    Some(files_of) => files_of(&record),
                    None => default_files_of(&record),
                };
                for file in files {
                    // a file already gone is fine
                    let _ = tokio::fs::remove_file(file).await;
                }
            }
        }
        let mut st = self.lock();
        if !removed.is_empty() {
            self.emit(ManagerEvent::Removed(removed));
            self.persist(&st);
        }
        self.pump(&mut st);
    }

    fn flush_updates(&self) {
        let mut st = self.lock();
        let dirty = std::mem::take(&mut st.dirty);
        let items: Vec<DownloadView> = st
            .records
            .iter()
            .filter(|r| dirty.contains(&r.id) || st.running.contains_key(&r.id))
            .map(|r| st.view(r))
            .collect();
        if !items.is_empty() {
            self.emit(ManagerEvent::Update(items));
        }
        if !st.running.is_empty() {
            st.ticks += 1;
            if st.ticks.is_multiple_of(4) {
                self.persist(&st);
            }
        }
    }
}

/// Owns the download list. Dropping it aborts the downloads still running, like the app
/// exiting; `shutdown` first is the orderly way out.
///
/// Every method that changes the list (`init`, `add`, `pause`, `resume`, `remove`, `refresh_url`,
/// `start_all`, `stop_all`, `poke`, `flush_updates`, `shutdown`) must run inside a tokio runtime:
/// they save `state.json` (debounced) and spawn downloads. See `ManagerOptions` for what its
/// closures may not do.
pub struct DownloadManager {
    inner: Arc<Inner>,
}

impl DownloadManager {
    pub fn new(opts: ManagerOptions) -> Self {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                opts,
                state: Mutex::new(State::default()),
                events,
            }),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ManagerEvent> {
        self.inner.events.subscribe()
    }

    /// Loads `state.json` (interrupted downloads go back to the queue), starts the timer and the
    /// queue. A state file that can't be read or parsed is copied to `state.json.bak` and the list
    /// starts empty; the error says that copy failed too (the manager runs anyway, and its next
    /// save replaces the file).
    pub fn init(&self) -> io::Result<()> {
        let (mut records, loaded) = load_records(self.inner.opts.store.path());
        let mut forgot = false;
        for record in &mut records {
            match record.status {
                DownloadStatus::Downloading => record.status = DownloadStatus::Queued,
                // completed under a version that kept them
                DownloadStatus::Completed => forgot |= forget_cookies(record),
                _ => {}
            }
        }
        let tick = self.inner.opts.tick;
        let manager = Arc::downgrade(&self.inner);
        let timer = tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + tick, tick);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let Some(inner) = manager.upgrade() else {
                    break;
                };
                inner.flush_updates();
            }
        });
        let mut st = self.inner.lock();
        st.records = records;
        if let Some(old) = st.timer.replace(timer) {
            old.abort();
        }
        if forgot {
            self.inner.persist(&st);
        }
        self.inner.pump(&mut st);
        loaded
    }

    pub fn get(&self, id: &str) -> Option<DownloadRecord> {
        let st = self.inner.lock();
        st.index(id).map(|i| st.current(&st.records[i]))
    }

    /// True while `remove` is stopping and deleting this download.
    pub fn is_removing(&self, id: &str) -> bool {
        self.inner.lock().removing.contains(id)
    }

    pub fn list(&self) -> Vec<DownloadView> {
        let st = self.inner.lock();
        st.records.iter().map(|r| st.view(r)).collect()
    }

    pub fn add(&self, input: NewDownload, mode: Mode) -> DownloadRecord {
        let mut st = self.inner.lock();
        // unfinished downloads in one folder must not share a name: they would share the temp file
        let filename = {
            let live: Vec<DownloadRecord> = st
                .records
                .iter()
                .filter(|r| same_path(&r.dir, &input.dir))
                .map(|r| st.current(r))
                .collect();
            unique_name(&input.filename, |name| {
                live.iter()
                    .any(|r| same_path(&r.filename, name) && r.status != DownloadStatus::Completed)
            })
        };
        let id = match &self.inner.opts.new_id {
            Some(new_id) => new_id(),
            None => random_id(),
        };
        let record = DownloadRecord {
            id: id.clone(),
            kind: input.kind,
            url: input.url,
            page_url: input.page_url,
            filename,
            dir: input.dir,
            category: input.category,
            size: input.size,
            received: 0,
            status: match mode {
                Mode::Now => DownloadStatus::Queued,
                Mode::Later => DownloadStatus::Scheduled,
            },
            error: None,
            headers: input.headers,
            resumable: input.resumable,
            etag: None,
            last_modified: None,
            segments: Vec::new(),
            ytdlp: input.ytdlp,
            stream: input.stream,
            via_scheduler: false,
            created_at: now_ms(),
            completed_at: None,
            extra: serde_json::Map::new(),
        };
        st.records.push(record);
        st.dirty.insert(id.clone());
        self.inner.persist(&st);
        self.inner.pump(&mut st);
        let index = st.records.len() - 1;
        st.current(&st.records[index])
    }

    pub fn pause(&self, ids: &[String]) {
        let mut st = self.inner.lock();
        for id in ids {
            let Some(i) = st.index(id) else {
                continue;
            };
            if let Some(run) = st.running.get(id) {
                run.task.pause();
            } else if matches!(
                st.records[i].status,
                DownloadStatus::Queued | DownloadStatus::Scheduled
            ) {
                st.records[i].status = DownloadStatus::Paused;
                st.dirty.insert(id.clone());
            }
        }
        self.inner.persist(&st);
    }

    pub fn resume(&self, ids: &[String]) {
        let mut st = self.inner.lock();
        for id in ids {
            let Some(i) = st.index(id) else {
                continue;
            };
            if st.running.contains_key(id) {
                continue;
            }
            let record = &mut st.records[i];
            if matches!(
                record.status,
                DownloadStatus::Paused | DownloadStatus::Error | DownloadStatus::Scheduled
            ) {
                record.status = DownloadStatus::Queued;
                record.error = None;
                st.dirty.insert(id.clone());
            }
        }
        self.inner.persist(&st);
        self.inner.pump(&mut st);
    }

    /// Stops (and waits for) running downloads, drops the records and, with `delete_files`,
    /// their files. Cancel-safe: the work runs in its own task, so dropping this future (e.g. a
    /// client that disconnects) still finishes the removal.
    pub async fn remove(&self, ids: &[String], delete_files: bool) {
        let work = tokio::spawn(self.inner.clone().remove(ids.to_vec(), delete_files));
        if let Err(err) = work.await
            && err.is_panic()
        {
            std::panic::resume_unwind(err.into_panic());
        }
    }

    /// Points a stopped download at a new address and queues it again.
    pub fn refresh_url(&self, id: &str, url: &str) -> bool {
        let mut st = self.inner.lock();
        let Some(i) = st.index(id) else {
            return false;
        };
        if st.running.contains_key(id) || st.records[i].status == DownloadStatus::Completed {
            return false;
        }
        let record = &mut st.records[i];
        record.url = url.to_string();
        record.status = DownloadStatus::Queued;
        record.error = None;
        st.dirty.insert(id.to_string());
        self.inner.persist(&st);
        self.inner.pump(&mut st);
        true
    }

    pub fn start_all(&self) {
        let ids = self.ids_with(&[
            DownloadStatus::Paused,
            DownloadStatus::Error,
            DownloadStatus::Scheduled,
        ]);
        self.resume(&ids);
    }

    pub fn stop_all(&self) {
        let ids = self.ids_with(&[DownloadStatus::Queued, DownloadStatus::Downloading]);
        self.pause(&ids);
    }

    fn ids_with(&self, statuses: &[DownloadStatus]) -> Vec<String> {
        let st = self.inner.lock();
        st.records
            .iter()
            .filter(|r| statuses.contains(&r.status))
            .map(|r| r.id.clone())
            .collect()
    }

    /// Queues every scheduled download for this cycle and flags it as the scheduler's. Returns
    /// how many.
    pub fn activate_scheduled(&self) -> usize {
        let mut st = self.inner.lock();
        let mut count = 0;
        let State { records, dirty, .. } = &mut *st;
        for record in records
            .iter_mut()
            .filter(|r| r.status == DownloadStatus::Scheduled)
        {
            record.status = DownloadStatus::Queued;
            record.via_scheduler = true;
            dirty.insert(record.id.clone());
            count += 1;
        }
        if count > 0 {
            self.inner.persist(&st);
            self.inner.pump(&mut st);
        }
        count
    }

    /// The stop time: the scheduler's queued downloads go back to `scheduled`, its running ones
    /// are paused (and, once stopped, become `scheduled` too). Waits for them to stop.
    pub async fn suspend_scheduled(&self) {
        let waits: Vec<(String, Done)> = {
            let mut st = self.inner.lock();
            let mut waits = Vec::new();
            let State {
                records,
                running,
                dirty,
                ..
            } = &mut *st;
            for record in records.iter_mut().filter(|r| r.via_scheduler) {
                if record.status == DownloadStatus::Queued {
                    record.status = DownloadStatus::Scheduled;
                    dirty.insert(record.id.clone());
                }
                if let Some(run) = running.get(&record.id) {
                    run.task.pause();
                    waits.push((record.id.clone(), run.done.clone()));
                }
            }
            waits
        };
        join_all(waits.iter().map(|(_, done)| done.clone())).await;
        let mut st = self.inner.lock();
        for (id, _) in &waits {
            let Some(i) = st.index(id) else {
                continue;
            };
            if st.records[i].status == DownloadStatus::Paused {
                st.records[i].status = DownloadStatus::Scheduled;
                st.dirty.insert(id.clone());
            }
        }
        self.inner.persist(&st);
    }

    /// True while a download the scheduler started is queued or running.
    pub fn scheduler_work_remaining(&self) -> bool {
        self.inner.lock().records.iter().any(|r| {
            r.via_scheduler
                && matches!(
                    r.status,
                    DownloadStatus::Queued | DownloadStatus::Downloading
                )
        })
    }

    /// Any download runs or waits in the queue.
    pub fn is_busy(&self) -> bool {
        self.inner.lock().is_busy()
    }

    /// Ends a scheduler cycle: downloads that are not waiting for the next one stop being the
    /// scheduler's.
    pub fn clear_scheduler_flags(&self) {
        let mut st = self.inner.lock();
        for record in &mut st.records {
            if record.via_scheduler && record.status != DownloadStatus::Scheduled {
                record.via_scheduler = false;
            }
        }
        self.inner.persist(&st);
    }

    /// Re-evaluates the queue (e.g. after `max_concurrent` changed).
    pub fn poke(&self) {
        let mut st = self.inner.lock();
        self.inner.pump(&mut st);
    }

    /// Emits views of running and changed downloads; every 4th call while running, saves the
    /// state. Called on the timer.
    pub fn flush_updates(&self) {
        self.inner.flush_updates();
    }

    /// Pauses every running download, waits for them (at most 3 s), saves them as queued so they
    /// start again with the app, and writes `state.json` now. A run still going after the wait
    /// keeps running until it ends (its end is saved as `queued` too) or the manager is dropped,
    /// which aborts it; bytes it wrote after the last save are downloaded again on the next start.
    pub async fn shutdown(&self) -> io::Result<()> {
        let runs: Vec<(String, Arc<dyn TaskHandle>, Done)> = {
            let mut st = self.inner.lock();
            st.stopping = true;
            if let Some(timer) = st.timer.take() {
                timer.abort();
            }
            st.running
                .iter()
                .map(|(id, run)| (id.clone(), run.task.clone(), run.done.clone()))
                .collect()
        };
        for (_, task, _) in &runs {
            task.pause();
        }
        let _ = tokio::time::timeout(
            SHUTDOWN_WAIT,
            join_all(runs.iter().map(|(_, _, done)| done.clone())),
        )
        .await;
        let st = self.inner.lock();
        let stopped: HashSet<&str> = runs.iter().map(|(id, _, _)| id.as_str()).collect();
        let mut state = st.state_file();
        for record in &mut state.downloads {
            if stopped.contains(record.id.as_str())
                && matches!(
                    record.status,
                    DownloadStatus::Paused | DownloadStatus::Downloading
                )
            {
                record.status = DownloadStatus::Queued;
            }
        }
        // saved before the lock is released, so a run that ends later saves after this snapshot
        self.inner.opts.store.save(state);
        drop(st);
        self.inner.opts.store.flush()
    }
}

impl Drop for DownloadManager {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        if let Some(timer) = st.timer.take() {
            timer.abort();
        }
        for run in st.running.values() {
            run.abort.abort();
        }
    }
}
