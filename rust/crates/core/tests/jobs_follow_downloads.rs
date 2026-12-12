//! Following a job's downloads (TS `test/jobs/follow-downloads.test.ts`, every case), plus what reading the
//! manager's broadcast adds: a follower that fell behind it looks at the list again.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tempfile::TempDir;
use tokio::sync::watch;
use turbodl_core::consts::{MIB, TEMP_SUFFIX};
use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::jobs::follow_downloads::{FollowOutcome, follow_downloads};
use turbodl_core::jobs::job_record::JobRecord;
use turbodl_core::jobs::model::{JobEvent, JobEventBody, JobKind, JobRequest};
use turbodl_core::manager::{CreateTask, DownloadManager, ManagerOptions, Mode};
use turbodl_core::model::{
    Category, DownloadKind, DownloadRecord, DownloadStatus, NewDownload, StateFile,
};
use turbodl_core::settings::Settings;
use turbodl_core::store::JsonStore;
use turbodl_testkit::{FileSpec, TestServer};

const PAUSED: &str = "A download was paused in TurboDL.";
const REMOVED: &str = "A download was removed in TurboDL.";

struct Rig {
    manager: Arc<DownloadManager>,
    dir: PathBuf,
    _root: TempDir,
}

fn manager_with(
    dir: &Path,
    max_concurrent: u32,
    create_task: CreateTask,
    tick: Duration,
) -> DownloadManager {
    let store = Arc::new(JsonStore::<StateFile>::new(
        dir.join("state.json"),
        Duration::from_millis(20),
    ));
    let base = dir.to_path_buf();
    let mut opts = ManagerOptions::new(
        store,
        Arc::new(move || Settings {
            max_concurrent,
            ..Settings::defaults(&base)
        }),
        create_task,
    );
    opts.tick = tick;
    let manager = DownloadManager::new(opts);
    manager.init().unwrap();
    manager
}

/// A manager whose downloads are real HTTP ones.
fn rig() -> Rig {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("dl");
    fs::create_dir_all(&dir).unwrap();
    let manager = manager_with(
        &dir,
        4,
        Arc::new(|record| {
            let opts = HttpTaskOptions {
                retry_base: Duration::from_millis(10),
                idle_timeout: Duration::from_secs(5),
                ..HttpTaskOptions::new(Arc::new(|| 2))
            };
            Arc::new(HttpDownloadTask::new(record, opts, HttpClient::new())) as Arc<dyn TaskHandle>
        }),
        Duration::from_millis(20),
    );
    Rig {
        manager: Arc::new(manager),
        dir,
        _root: root,
    }
}

fn new_job() -> (JobRecord, Arc<Mutex<Vec<JobEvent>>>) {
    let job = JobRecord::new(
        "j1",
        JobRequest::url("https://example.com/x"),
        JobKind::File,
        Arc::new(|| 0),
    );
    let events: Arc<Mutex<Vec<JobEvent>>> = Arc::default();
    job.subscribe({
        let events = events.clone();
        move |e: &JobEvent| events.lock().unwrap().push(e.clone())
    });
    (job, events)
}

fn item(server: &TestServer, url_path: &str, filename: &str, dir: &Path) -> NewDownload {
    NewDownload {
        kind: DownloadKind::Http,
        url: server.url(url_path),
        page_url: None,
        filename: filename.into(),
        dir: dir.to_string_lossy().into_owned(),
        category: Category::Other,
        size: None,
        resumable: false,
        headers: BTreeMap::new(),
        ytdlp: None,
        stream: None,
    }
}

fn files_of(events: &Mutex<Vec<JobEvent>>) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match &e.body {
            JobEventBody::File { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect()
}

fn path_of(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().into_owned()
}

async fn until(check: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < end, "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn status(manager: &DownloadManager, id: &str) -> Option<DownloadStatus> {
    manager.get(id).map(|r| r.status)
}

fn slow(server: &TestServer) {
    server.set_file(
        "/slow.bin",
        FileSpec {
            throttle_bytes_per_sec: Some(256 * 1024),
            ..FileSpec::new(vec![1u8; 4 * MIB as usize])
        },
    );
}

/// Follows on a task of its own.
fn followed(
    manager: &Arc<DownloadManager>,
    ids: Vec<String>,
    job: &JobRecord,
) -> tokio::task::JoinHandle<FollowOutcome> {
    let (manager, job) = (manager.clone(), job.clone());
    tokio::spawn(async move { follow_downloads(&manager, &ids, &job).await })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_each_finished_file_at_its_final_name() {
    let server = TestServer::start().await;
    let r = rig();
    fs::write(r.dir.join("a.zip"), "old").unwrap();
    server.set_file("/a.zip", FileSpec::new(b"new".to_vec()));
    let (job, events) = new_job();
    let id = r
        .manager
        .add(item(&server, "/a.zip", "a.zip", &r.dir), Mode::Now)
        .id;
    let outcome = follow_downloads(&r.manager, std::slice::from_ref(&id), &job).await;
    assert_eq!(outcome, FollowOutcome::Completed);
    assert_eq!(files_of(&events), [path_of(&r.dir, "a (1).zip")]);
    let progress = job.view().progress;
    assert_eq!((progress.done, progress.total), (1, Some(1)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_with_the_downloads_error_once_the_others_have_ended() {
    let server = TestServer::start().await;
    let r = rig();
    server.set_file(
        "/missing.bin",
        FileSpec {
            status: Some(404),
            ..FileSpec::new(Vec::new())
        },
    );
    server.set_file(
        "/ok.bin",
        FileSpec {
            throttle_bytes_per_sec: Some(2 * MIB),
            ..FileSpec::new(vec![1u8; MIB as usize])
        },
    );
    let (job, events) = new_job();
    let bad = r
        .manager
        .add(
            item(&server, "/missing.bin", "missing.bin", &r.dir),
            Mode::Now,
        )
        .id;
    let good = r
        .manager
        .add(item(&server, "/ok.bin", "ok.bin", &r.dir), Mode::Now)
        .id;
    let outcome = follow_downloads(&r.manager, &[bad.clone(), good], &job).await;
    let error = r.manager.get(&bad).unwrap().error.unwrap();
    assert_eq!(outcome, FollowOutcome::Error(error));
    assert_eq!(files_of(&events), [path_of(&r.dir, "ok.bin")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_when_a_download_is_paused_in_turbodl_and_leaves_it_paused() {
    let server = TestServer::start().await;
    let r = rig();
    slow(&server);
    let (job, _) = new_job();
    let id = r
        .manager
        .add(item(&server, "/slow.bin", "slow.bin", &r.dir), Mode::Now)
        .id;
    let following = followed(&r.manager, vec![id.clone()], &job);
    until(|| status(&r.manager, &id) == Some(DownloadStatus::Downloading)).await;
    r.manager.pause(std::slice::from_ref(&id));
    r.manager.flush_updates();
    assert_eq!(
        following.await.unwrap(),
        FollowOutcome::Stopped(PAUSED.into())
    );
    until(|| status(&r.manager, &id) == Some(DownloadStatus::Paused)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_when_a_download_is_removed_in_turbodl() {
    let server = TestServer::start().await;
    let r = rig();
    slow(&server);
    let (job, _) = new_job();
    let id = r
        .manager
        .add(item(&server, "/slow.bin", "slow.bin", &r.dir), Mode::Now)
        .id;
    let following = followed(&r.manager, vec![id.clone()], &job);
    until(|| status(&r.manager, &id) == Some(DownloadStatus::Downloading)).await;
    let removal = {
        let (manager, id) = (r.manager.clone(), id.clone());
        tokio::spawn(async move { manager.remove(&[id], true).await })
    };
    // an update while the removal is stopping the task must not read as a pause
    r.manager.flush_updates();
    assert_eq!(
        following.await.unwrap(),
        FollowOutcome::Stopped(REMOVED.into())
    );
    removal.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_on_pause_all() {
    let server = TestServer::start().await;
    let r = rig();
    slow(&server);
    let (job, _) = new_job();
    let id = r
        .manager
        .add(item(&server, "/slow.bin", "slow.bin", &r.dir), Mode::Now)
        .id;
    let following = followed(&r.manager, vec![id.clone()], &job);
    until(|| status(&r.manager, &id) == Some(DownloadStatus::Downloading)).await;
    r.manager.stop_all();
    assert_eq!(
        following.await.unwrap(),
        FollowOutcome::Stopped(PAUSED.into())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_cancel_removes_the_unfinished_downloads_with_their_partial_files_and_keeps_the_finished_ones()
 {
    let server = TestServer::start().await;
    let r = rig();
    server.set_file("/fast.bin", FileSpec::new(vec![2u8; 1024]));
    slow(&server);
    let (job, events) = new_job();
    let fast = r
        .manager
        .add(item(&server, "/fast.bin", "fast.bin", &r.dir), Mode::Now)
        .id;
    let slow_id = r
        .manager
        .add(item(&server, "/slow.bin", "slow.bin", &r.dir), Mode::Now)
        .id;
    let following = followed(&r.manager, vec![fast.clone(), slow_id.clone()], &job);
    until(|| files_of(&events).len() == 1).await;
    let partial = r.dir.join(format!("slow.bin{TEMP_SUFFIX}"));
    until(|| partial.exists()).await;
    job.cancel();
    assert_eq!(following.await.unwrap(), FollowOutcome::Cancelled);
    assert!(r.manager.get(&slow_id).is_none());
    assert_eq!(status(&r.manager, &fast), Some(DownloadStatus::Completed));
    assert!(!partial.exists());
    assert!(r.dir.join("fast.bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancels_at_once_when_the_job_is_already_cancelled() {
    let server = TestServer::start().await;
    let r = rig();
    slow(&server);
    let (job, _) = new_job();
    let id = r
        .manager
        .add(item(&server, "/slow.bin", "slow.bin", &r.dir), Mode::Now)
        .id;
    job.cancel();
    assert_eq!(
        follow_downloads(&r.manager, std::slice::from_ref(&id), &job).await,
        FollowOutcome::Cancelled
    );
    assert!(r.manager.get(&id).is_none());
}

/// A task that runs until the gate opens; its pause only marks it paused.
struct GatedTask {
    record: Mutex<DownloadRecord>,
    gate: watch::Receiver<bool>,
}

impl TaskHandle for GatedTask {
    fn record(&self) -> DownloadRecord {
        self.record.lock().unwrap().clone()
    }
    fn speed(&self) -> f64 {
        0.0
    }
    fn eta(&self) -> Option<f64> {
        None
    }
    fn connections(&self) -> usize {
        0
    }
    fn note(&self) -> Option<String> {
        None
    }
    fn pause(&self) {
        self.record.lock().unwrap().status = DownloadStatus::Paused;
    }
    fn start(self: Arc<Self>) -> BoxFuture<'static, ()> {
        self.record.lock().unwrap().status = DownloadStatus::Downloading;
        Box::pin(async move {
            let mut gate = self.gate.clone();
            let _ = gate.wait_for(|open| *open).await;
        })
    }
}

/// A manager whose downloads run until `gate` opens; views only when flushed.
fn gated(dir: &Path) -> (Arc<DownloadManager>, watch::Sender<bool>) {
    let (manager, open, _) = gated_tasks(dir, 1);
    (manager, open)
}

type Tasks = Arc<Mutex<Vec<Arc<GatedTask>>>>;

/// As `gated`, `max` at once, its tasks in the order they started.
fn gated_tasks(dir: &Path, max: u32) -> (Arc<DownloadManager>, watch::Sender<bool>, Tasks) {
    let (open, gate) = watch::channel(false);
    let tasks: Tasks = Arc::default();
    let manager = manager_with(
        dir,
        max,
        Arc::new({
            let tasks = tasks.clone();
            move |record| {
                let task = Arc::new(GatedTask {
                    record: Mutex::new(record),
                    gate: gate.clone(),
                });
                tasks.lock().unwrap().push(task.clone());
                task as Arc<dyn TaskHandle>
            }
        }),
        Duration::from_secs(60),
    );
    (Arc::new(manager), open, tasks)
}

fn named_item(dir: &Path, name: &str) -> NewDownload {
    NewDownload {
        filename: name.into(),
        ..plain_item(dir)
    }
}

/// Sets a task's status (and error) as its download would.
fn set(tasks: &Tasks, i: usize, status: DownloadStatus, error: Option<&str>) {
    let task = tasks.lock().unwrap()[i].clone();
    let mut record = task.record.lock().unwrap();
    record.status = status;
    record.error = error.map(str::to_string);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_with_the_download_that_failed_first_though_another_failed_again_after_it() {
    let root = tempfile::tempdir().unwrap();
    let (manager, open, tasks) = gated_tasks(root.path(), 3);
    let (job, _) = new_job();
    let ids: Vec<String> = ["a.bin", "b.bin", "c.bin"]
        .iter()
        .map(|name| manager.add(named_item(root.path(), name), Mode::Now).id)
        .collect();
    let following = followed(&manager, ids, &job);
    // it listens, and has looked at the list
    until(|| tasks.lock().unwrap().len() == 3 && job.view().progress.total == Some(3)).await;
    // b fails first, then a; each view after lists both, a first (as a JS `Map.set` of a key it holds, b's place
    // stays first)
    set(&tasks, 1, DownloadStatus::Error, Some("b failed"));
    manager.flush_updates();
    set(&tasks, 0, DownloadStatus::Error, Some("a failed"));
    manager.flush_updates();
    manager.flush_updates();
    set(&tasks, 2, DownloadStatus::Completed, None);
    open.send_replace(true);
    assert_eq!(
        following.await.unwrap(),
        FollowOutcome::Error("b failed".into())
    );
}

fn plain_item(dir: &Path) -> NewDownload {
    NewDownload {
        kind: DownloadKind::Http,
        url: "https://example.com/x.bin".into(),
        page_url: None,
        filename: "x.bin".into(),
        dir: dir.to_string_lossy().into_owned(),
        category: Category::Other,
        size: None,
        resumable: false,
        headers: BTreeMap::new(),
        ytdlp: None,
        stream: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn does_not_read_a_removals_pause_as_a_pause() {
    let root = tempfile::tempdir().unwrap();
    let (manager, open) = gated(root.path());
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(0));
    // every progress is told (a second passes between two), and counted
    let job = JobRecord::new(
        "j1",
        JobRequest::url("https://example.com/x"),
        JobKind::File,
        Arc::new(move || clock.fetch_add(1000, std::sync::atomic::Ordering::SeqCst)),
    );
    let hold = Hold::default();
    let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    job.subscribe({
        let (hold, progress) = (hold.clone(), progress.clone());
        move |e: &JobEvent| {
            if matches!(e.body, JobEventBody::Progress { .. }) {
                progress.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                hold.pass();
            }
        }
    });
    let id = manager.add(plain_item(root.path()), Mode::Now).id;
    let following = followed(&manager, vec![id.clone()], &job);
    until(|| job.view().progress.total == Some(1)).await;
    // the follower is held inside its report of the next view
    hold.arm();
    manager.flush_updates();
    until(|| hold.entered()).await;
    let removal = {
        let (manager, id) = (manager.clone(), id.clone());
        tokio::spawn(async move { manager.remove(&[id], true).await })
    };
    until(|| manager.is_removing(&id)).await;
    // the record is paused while the removal waits for the task: the follower reads that view now
    manager.flush_updates();
    assert_eq!(status(&manager, &id), Some(DownloadStatus::Paused));
    let told = progress.load(std::sync::atomic::Ordering::SeqCst);
    hold.release();
    until(|| progress.load(std::sync::atomic::Ordering::SeqCst) > told).await;
    // it read the pause while the removal was still under way, and went on following
    assert!(manager.is_removing(&id));
    assert!(!following.is_finished());
    open.send_replace(true);
    removal.await.unwrap();
    assert_eq!(
        following.await.unwrap(),
        FollowOutcome::Stopped(REMOVED.into())
    );
}

/// Armed, entered, released.
type HoldState = Mutex<(bool, bool, bool)>;

/// Holds a job listener's thread inside its call while armed, until released.
#[derive(Clone, Default)]
struct Hold(Arc<(HoldState, std::sync::Condvar)>);

impl Hold {
    fn arm(&self) {
        self.0.0.lock().unwrap().0 = true;
    }
    fn entered(&self) -> bool {
        self.0.0.lock().unwrap().1
    }
    fn release(&self) {
        self.0.0.lock().unwrap().2 = true;
        self.0.1.notify_all();
    }
    fn pass(&self) {
        let mut state = self.0.0.lock().unwrap();
        if !state.0 {
            return;
        }
        state.1 = true;
        while !state.2 {
            state = self.0.1.wait(state).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_a_pause_it_hears_after_its_removal_ended_as_a_removal() {
    let root = tempfile::tempdir().unwrap();
    let (manager, open) = gated(root.path());
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(0));
    // every progress is told: a second passes between two
    let job = JobRecord::new(
        "j1",
        JobRequest::url("https://example.com/x"),
        JobKind::File,
        Arc::new(move || clock.fetch_add(1000, std::sync::atomic::Ordering::SeqCst)),
    );
    let hold = Hold::default();
    job.subscribe({
        let hold = hold.clone();
        move |e: &JobEvent| {
            if matches!(e.body, JobEventBody::Progress { .. }) {
                hold.pass();
            }
        }
    });
    let id = manager.add(plain_item(root.path()), Mode::Now).id;
    let following = followed(&manager, vec![id.clone()], &job);
    until(|| job.view().progress.total == Some(1)).await;
    // the follower is held inside its report of the next view: it reads nothing more until released
    hold.arm();
    manager.flush_updates();
    until(|| hold.entered()).await;
    let removal = {
        let (manager, id) = (manager.clone(), id.clone());
        tokio::spawn(async move { manager.remove(&[id], true).await })
    };
    until(|| manager.is_removing(&id)).await;
    // the paused view of a removal under way, read only once the removal is over
    manager.flush_updates();
    open.send_replace(true);
    removal.await.unwrap();
    assert!(manager.get(&id).is_none());
    hold.release();
    assert_eq!(
        following.await.unwrap(),
        FollowOutcome::Stopped(REMOVED.into())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn looks_at_the_list_again_once_it_fell_behind_the_managers_events() {
    let root = tempfile::tempdir().unwrap();
    let (manager, _open) = gated(root.path());
    let (job, _) = new_job();
    let id = manager.add(plain_item(root.path()), Mode::Now).id;
    let following = followed(&manager, vec![id.clone()], &job);
    // the follower listens and finds the download running
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(!following.is_finished());
    // more views than the broadcast keeps, before the follower reads any; then a pause only the list shows
    for _ in 0..300 {
        manager.flush_updates();
    }
    manager.pause(std::slice::from_ref(&id));
    let outcome = tokio::time::timeout(Duration::from_secs(5), following).await;
    assert_eq!(
        outcome.unwrap().unwrap(),
        FollowOutcome::Stopped(PAUSED.into())
    );
}
