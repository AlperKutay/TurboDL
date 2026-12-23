//! Port of `apps/desktop/src/main/manager.test.ts`, plus the app-killed-mid-download check.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio::sync::broadcast::Receiver;
use turbodl_core::consts::{MIB, TEMP_SUFFIX};
use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::manager::{
    DownloadManager, ManagerEvent, ManagerOptions, Mode, default_files_of,
};
use turbodl_core::model::{
    Category, DownloadKind, DownloadRecord, DownloadStatus, NewDownload, Segment, StateFile,
};
use turbodl_core::settings::Settings;
use turbodl_core::store::JsonStore;
use turbodl_testkit::{FileSpec, TestServer};

/// How the next fake tasks behave.
#[derive(Clone, Copy, Default)]
struct Behaviour {
    /// `pause` only takes note; the run goes on until `finish`.
    slow_pause: bool,
    /// The run panics when it is finished.
    panics: bool,
}

struct FakeTask {
    record: Mutex<DownloadRecord>,
    behaviour: Behaviour,
    pause_requested: AtomicBool,
    finished: Notify,
}

impl FakeTask {
    fn new(record: DownloadRecord, behaviour: Behaviour) -> Self {
        Self {
            record: Mutex::new(record),
            behaviour,
            pause_requested: AtomicBool::new(false),
            finished: Notify::new(),
        }
    }

    fn pause_requested(&self) -> bool {
        self.pause_requested.load(Ordering::SeqCst)
    }

    fn finish(&self, status: DownloadStatus) {
        self.record.lock().unwrap().status = status;
        self.finished.notify_one();
    }

    fn filename(&self) -> String {
        self.record.lock().unwrap().filename.clone()
    }

    fn id(&self) -> String {
        self.record.lock().unwrap().id.clone()
    }
}

impl TaskHandle for FakeTask {
    fn record(&self) -> DownloadRecord {
        self.record.lock().unwrap().clone()
    }

    fn speed(&self) -> f64 {
        1234.0
    }

    fn eta(&self) -> Option<f64> {
        Some(5.0)
    }

    fn connections(&self) -> usize {
        2
    }

    fn note(&self) -> Option<String> {
        None
    }

    fn pause(&self) {
        self.pause_requested.store(true, Ordering::SeqCst);
        if !self.behaviour.slow_pause {
            self.finish(DownloadStatus::Paused);
        }
    }

    fn start(self: Arc<Self>) -> BoxFuture<'static, ()> {
        self.record.lock().unwrap().status = DownloadStatus::Downloading;
        Box::pin(async move {
            self.finished.notified().await;
            if self.behaviour.panics {
                panic!("fake task panicked");
            }
        })
    }
}

type Tasks = Arc<Mutex<Vec<Arc<FakeTask>>>>;

struct Setup {
    manager: DownloadManager,
    tasks: Tasks,
    behaviour: Arc<Mutex<Behaviour>>,
    store: Arc<JsonStore<StateFile>>,
    file: PathBuf,
    dir: TempDir,
    /// What `init` returned.
    loaded: io::Result<()>,
}

impl Setup {
    fn behave(&self, behaviour: Behaviour) {
        *self.behaviour.lock().unwrap() = behaviour;
    }

    fn task(&self, i: usize) -> Arc<FakeTask> {
        self.tasks.lock().unwrap()[i].clone()
    }

    fn task_count(&self) -> usize {
        self.tasks.lock().unwrap().len()
    }

    fn filenames(&self) -> Vec<String> {
        self.tasks
            .lock()
            .unwrap()
            .iter()
            .map(|t| t.filename())
            .collect()
    }

    /// Writes the pending save and reads `state.json` back.
    fn saved(&self) -> StateFile {
        self.store.flush().unwrap();
        serde_json::from_str(&fs::read_to_string(&self.file).unwrap()).unwrap()
    }

    fn status(&self, id: &str) -> Option<DownloadStatus> {
        self.manager.get(id).map(|r| r.status)
    }

    /// The run of `id` has ended with `status` (a fake task reports 2 connections while it runs).
    fn ended(&self, id: &str, status: DownloadStatus) -> bool {
        self.manager
            .list()
            .iter()
            .any(|v| v.record.id == id && v.record.status == status && v.connections == 0)
    }
}

fn settings(max_concurrent: u32) -> Settings {
    Settings {
        max_concurrent,
        ..Settings::defaults(Path::new("/dl"))
    }
}

fn setup(max_concurrent: u32) -> Setup {
    setup_with(max_concurrent, None)
}

fn setup_with(max_concurrent: u32, initial: Option<&[u8]>) -> Setup {
    let dir = tempfile::Builder::new()
        .prefix("turbodl-mgr-")
        .tempdir()
        .unwrap();
    let file = dir.path().join("state.json");
    if let Some(text) = initial {
        fs::write(&file, text).unwrap();
    }
    let store = Arc::new(JsonStore::new(file.clone(), Duration::from_millis(10)));
    let tasks: Tasks = Arc::default();
    let behaviour: Arc<Mutex<Behaviour>> = Arc::default();
    let counter = Arc::new(AtomicU32::new(0));
    let mut opts = ManagerOptions::new(
        store.clone(),
        Arc::new(move || settings(max_concurrent)),
        Arc::new({
            let tasks = tasks.clone();
            let behaviour = behaviour.clone();
            move |record| {
                let task = Arc::new(FakeTask::new(record, *behaviour.lock().unwrap()));
                tasks.lock().unwrap().push(task.clone());
                task as Arc<dyn TaskHandle>
            }
        }),
    );
    opts.new_id = Some(Arc::new(move || {
        format!("id{}", counter.fetch_add(1, Ordering::SeqCst) + 1)
    }));
    opts.tick = Duration::from_secs(60);
    let manager = DownloadManager::new(opts);
    let loaded = manager.init();
    Setup {
        manager,
        tasks,
        behaviour,
        store,
        file,
        dir,
        loaded,
    }
}

fn input(name: &str) -> NewDownload {
    input_in(name, "/dl")
}

fn input_in(name: &str, dir: &str) -> NewDownload {
    NewDownload {
        kind: DownloadKind::Http,
        url: format!("https://x.com/{name}"),
        page_url: None,
        filename: name.into(),
        dir: dir.into(),
        category: Category::Other,
        size: Some(10),
        resumable: true,
        headers: BTreeMap::from([("Cookie".to_string(), "s=1".to_string())]),
        ytdlp: None,
        stream: None,
    }
}

fn record(id: &str, status: DownloadStatus) -> DownloadRecord {
    let input = input("a");
    DownloadRecord {
        id: id.into(),
        kind: input.kind,
        url: input.url,
        page_url: None,
        filename: input.filename,
        dir: input.dir,
        category: input.category,
        size: input.size,
        received: 5,
        status,
        error: None,
        headers: input.headers,
        resumable: true,
        etag: None,
        last_modified: None,
        segments: Vec::new(),
        ytdlp: None,
        stream: None,
        via_scheduler: false,
        created_at: 1,
        completed_at: None,
        extra: Default::default(),
    }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Lets spawned work run until `cond` holds (the TS tests' `await tick()`).
async fn until(mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !cond() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition not reached in time");
}

fn drain(rx: &mut Receiver<ManagerEvent>) -> Vec<ManagerEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

#[tokio::test]
async fn runs_at_most_max_concurrent_and_starts_the_next_when_a_slot_frees() {
    let s = setup(2);
    s.manager.add(input("a"), Mode::Now);
    s.manager.add(input("b"), Mode::Now);
    s.manager.add(input("c"), Mode::Now);
    assert_eq!(s.filenames(), ["a", "b"]);
    s.task(0).finish(DownloadStatus::Completed);
    until(|| s.task_count() == 3).await;
    assert_eq!(s.filenames(), ["a", "b", "c"]);
    until(|| s.ended("id1", DownloadStatus::Completed)).await;
}

#[tokio::test]
async fn keeps_names_unique_among_unfinished_downloads_in_the_same_folder() {
    let s = setup(1);
    let a = s.manager.add(input("a.zip"), Mode::Now);
    let b = s.manager.add(input("a.zip"), Mode::Now);
    let c = s.manager.add(input_in("a.zip", "/other"), Mode::Now);
    assert_eq!(
        [a.filename, b.filename, c.filename],
        ["a.zip", "a (1).zip", "a.zip"]
    );
}

/// Windows and macOS keep `Report.zip` and `report.zip` in one file: the two would share their temp file.
#[tokio::test]
async fn names_that_differ_only_in_case_are_the_same_where_the_file_system_says_so() {
    let s = setup(1);
    s.manager.add(input_in("Report.zip", "/Down"), Mode::Now);
    let b = s.manager.add(input_in("report.zip", "/down"), Mode::Now);
    let expected = if cfg!(any(windows, target_os = "macos")) {
        "report (1).zip"
    } else {
        "report.zip"
    };
    assert_eq!(b.filename, expected);
}

#[tokio::test]
async fn later_downloads_stay_scheduled() {
    let s = setup(2);
    let rec = s.manager.add(input("a"), Mode::Later);
    assert_eq!(rec.status, DownloadStatus::Scheduled);
    assert_eq!(s.task_count(), 0);
    assert_eq!(s.manager.activate_scheduled(), 1);
    assert_eq!(s.task_count(), 1);
    assert!(s.manager.get(&rec.id).unwrap().via_scheduler);
    assert!(s.manager.scheduler_work_remaining());
    s.task(0).finish(DownloadStatus::Completed);
    until(|| !s.manager.scheduler_work_remaining()).await;
}

#[tokio::test]
async fn scheduler_work_goes_back_to_scheduled_at_the_stop_time() {
    let s = setup(1);
    s.manager.add(input("a"), Mode::Later);
    s.manager.add(input("b"), Mode::Later);
    s.manager.activate_scheduled();
    s.manager.suspend_scheduled().await;
    assert_eq!(s.status("id1"), Some(DownloadStatus::Scheduled));
    assert_eq!(s.status("id2"), Some(DownloadStatus::Scheduled));
    assert!(!s.manager.scheduler_work_remaining());
}

#[tokio::test]
async fn clearing_the_scheduler_flags_keeps_them_on_scheduled_downloads() {
    let s = setup(1);
    s.manager.add(input("a"), Mode::Later);
    s.manager.add(input("b"), Mode::Later);
    s.manager.activate_scheduled();
    s.manager.pause(&ids(&["id2"]));
    s.task(0).finish(DownloadStatus::Completed);
    until(|| s.ended("id1", DownloadStatus::Completed)).await;
    s.manager.clear_scheduler_flags();
    // id1 is completed and id2 paused: both lose the flag
    assert!(!s.manager.get("id1").unwrap().via_scheduler);
    assert!(!s.manager.get("id2").unwrap().via_scheduler);
    s.manager.add(input("c"), Mode::Later);
    s.manager.add(input("d"), Mode::Later);
    s.manager.activate_scheduled();
    s.manager.suspend_scheduled().await;
    s.manager.clear_scheduler_flags();
    // suspended work waits for the next cycle and stays flagged
    assert_eq!(s.status("id3"), Some(DownloadStatus::Scheduled));
    assert!(s.manager.get("id3").unwrap().via_scheduler);
    assert!(s.manager.get("id4").unwrap().via_scheduler);
}

#[tokio::test]
async fn pauses_and_resumes() {
    let s = setup(1);
    s.manager.add(input("a"), Mode::Now);
    let queued = s.manager.add(input("b"), Mode::Now);
    s.manager.pause(std::slice::from_ref(&queued.id));
    assert_eq!(s.status(&queued.id), Some(DownloadStatus::Paused));
    s.manager.pause(&ids(&["id1"]));
    until(|| s.ended("id1", DownloadStatus::Paused)).await;
    s.manager.resume(std::slice::from_ref(&queued.id));
    assert_eq!(s.tasks.lock().unwrap().last().unwrap().id(), queued.id);
}

#[tokio::test]
async fn resumes_interrupted_downloads_on_start_up() {
    let state = StateFile {
        version: 1,
        downloads: vec![record("old", DownloadStatus::Downloading)],
    };
    let s = setup_with(2, Some(serde_json::to_string(&state).unwrap().as_bytes()));
    assert_eq!(s.task_count(), 1);
    assert_eq!(s.status("old"), Some(DownloadStatus::Downloading));
}

#[tokio::test]
async fn emits_views_without_cookies_with_live_speed() {
    let s = setup(2);
    s.manager.add(input("a"), Mode::Now);
    let mut rx = s.manager.subscribe();
    s.manager.flush_updates();
    let events = drain(&mut rx);
    let Some(ManagerEvent::Update(items)) = events.first() else {
        panic!("expected an update, got {events:?}");
    };
    let view = &items[0];
    assert_eq!(view.record.filename, "a");
    assert_eq!(view.speed, 1234.0);
    assert_eq!(view.eta, Some(5.0));
    assert_eq!(view.connections, 2);
    assert!(view.record.headers.is_empty());
    let value = serde_json::to_value(view).unwrap();
    assert_eq!(value["filename"], "a");
    assert_eq!(value["speed"], 1234.0);
    assert_eq!(value["eta"], 5.0);
    assert_eq!(value["connections"], 2);
    assert_eq!(value["headers"], json!({}));
    assert_eq!(value["viaScheduler"], false);
    assert!(value.get("note").is_none());
}

#[tokio::test]
async fn views_drop_stream_details_and_ytdlp_cookies() {
    let s = setup(0);
    let mut new = input("v.mp4");
    new.ytdlp = Some(
        serde_json::from_value(json!({
            "formatSelector": "b", "audioOnly": false, "future": 1,
            "cookies": [{
                "domain": ".x.com", "hostOnly": false, "path": "/", "secure": true,
                "expires": 0.5, "name": "x", "value": "y"
            }]
        }))
        .unwrap(),
    );
    new.stream = Some(
        serde_json::from_value(json!({
            "origin": {"type": "hls", "url": "u", "variant": null},
            "output": "mp4", "tracks": []
        }))
        .unwrap(),
    );
    let rec = s.manager.add(new, Mode::Now);
    let view = s.manager.list().remove(0);
    assert_eq!(
        serde_json::to_value(&view.record.ytdlp).unwrap(),
        json!({"formatSelector": "b", "audioOnly": false})
    );
    assert_eq!(view.record.stream, None);
    assert_eq!(view.speed, 0.0);
    assert_eq!(view.eta, None);
    assert_eq!(view.connections, 0);
    let value = serde_json::to_value(&view).unwrap();
    assert!(value.get("stream").is_none());
    assert_eq!(value["eta"], serde_json::Value::Null);
    // the stored record keeps them
    let stored = s.manager.get(&rec.id).unwrap();
    assert!(stored.ytdlp.unwrap().cookies.is_some());
    assert!(stored.stream.is_some());
}

/// `state.json` as the app wrote it, with the browser's cookies in each place a record keeps them.
fn with_cookies(id: &str, status: DownloadStatus) -> serde_json::Value {
    let cookies = json!([{
        "domain": ".x.com", "hostOnly": false, "path": "/", "secure": true,
        "expires": 0.5, "name": "sid", "value": "SECRET"
    }]);
    let mut value = serde_json::to_value(record(id, status)).unwrap();
    value["headers"] = json!({
        "Cookie": "sid=SECRET", "authorization": "Bearer SECRET", "Referer": "https://x.com/"
    });
    value["ytdlp"] = json!({ "formatSelector": "b", "audioOnly": false, "cookies": cookies });
    value["stream"] = json!({
        "origin": { "type": "ytdlp", "pageUrl": "https://x.com/w", "formatSelector": "b", "cookies": cookies },
        "output": "mp4", "tracks": []
    });
    value
}

#[tokio::test]
async fn a_completed_download_keeps_no_cookies_on_disk() {
    let state = json!({ "version": 1, "downloads": [with_cookies("a", DownloadStatus::Queued)] });
    let s = setup_with(1, Some(state.to_string().as_bytes()));
    // it needs them until it is done
    s.task(0).finish(DownloadStatus::Paused);
    until(|| s.ended("a", DownloadStatus::Paused)).await;
    let _ = s.saved();
    assert!(fs::read_to_string(&s.file).unwrap().contains("SECRET"));
    s.manager.resume(&ids(&["a"]));
    s.task(1).finish(DownloadStatus::Completed);
    until(|| s.ended("a", DownloadStatus::Completed)).await;
    let saved = s.saved().downloads.remove(0);
    let text = fs::read_to_string(&s.file).unwrap();
    assert!(!text.contains("SECRET"), "{text}");
    // the rest of the record stays
    assert_eq!(saved.headers.into_keys().collect::<Vec<_>>(), ["Referer"]);
    assert_eq!(saved.ytdlp.unwrap().format_selector, "b");
    assert!(saved.stream.is_some());
}

#[tokio::test]
async fn cookies_of_downloads_completed_earlier_leave_the_file_at_start() {
    let state =
        json!({ "version": 1, "downloads": [with_cookies("a", DownloadStatus::Completed)] });
    let s = setup_with(1, Some(state.to_string().as_bytes()));
    s.store.flush().unwrap();
    let text = fs::read_to_string(&s.file).unwrap();
    assert!(!text.contains("SECRET"), "{text}");
}

#[tokio::test]
async fn emits_completed_and_idle() {
    let s = setup(2);
    let mut rx = s.manager.subscribe();
    s.manager.add(input("a"), Mode::Now);
    s.task(0).finish(DownloadStatus::Completed);
    let mut events = Vec::new();
    until(|| {
        events.extend(
            drain(&mut rx)
                .into_iter()
                .filter(|e| !matches!(e, ManagerEvent::Update(_))),
        );
        events.len() >= 2
    })
    .await;
    match events.as_slice() {
        [ManagerEvent::Completed(r), ManagerEvent::Idle] => assert_eq!(r.filename, "a"),
        other => panic!("unexpected events {other:?}"),
    }
}

#[tokio::test]
async fn removes_a_running_download_and_deletes_its_temp_file() {
    let s = setup(2);
    let tmp = s.dir.path().to_string_lossy().into_owned();
    let rec = s.manager.add(input_in("a.bin", &tmp), Mode::Now);
    let temp = s.dir.path().join(format!("a.bin{TEMP_SUFFIX}"));
    fs::write(&temp, "partial").unwrap();
    let mut rx = s.manager.subscribe();
    s.manager.remove(std::slice::from_ref(&rec.id), true).await;
    assert!(s.manager.get(&rec.id).is_none());
    assert!(!temp.exists());
    let removed: Vec<Vec<String>> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            ManagerEvent::Removed(ids) => Some(ids),
            _ => None,
        })
        .collect();
    assert_eq!(removed, [vec![rec.id.clone()]]);
    assert!(s.saved().downloads.is_empty());
}

#[tokio::test]
async fn refreshes_the_url_of_a_failed_download_and_retries_it() {
    let s = setup(2);
    let rec = s.manager.add(input("a"), Mode::Now);
    s.task(0).finish(DownloadStatus::Error);
    until(|| s.ended(&rec.id, DownloadStatus::Error)).await;
    assert!(s.manager.refresh_url(&rec.id, "https://mirror.example/a"));
    assert_eq!(
        s.manager.get(&rec.id).unwrap().url,
        "https://mirror.example/a"
    );
    assert_eq!(s.task_count(), 2);
}

#[tokio::test]
async fn saves_running_downloads_as_queued_on_shutdown() {
    let s = setup(2);
    s.manager.add(input("a"), Mode::Now);
    s.manager.shutdown().await.unwrap();
    // shutdown flushed by itself: read the file without flushing again
    let saved: StateFile = serde_json::from_str(&fs::read_to_string(&s.file).unwrap()).unwrap();
    assert_eq!(saved.downloads[0].status, DownloadStatus::Queued);
}

#[tokio::test]
async fn start_all_and_stop_all() {
    let s = setup(5);
    s.manager.add(input("a"), Mode::Now);
    s.manager.add(input("b"), Mode::Later);
    s.manager.stop_all();
    until(|| s.ended("id1", DownloadStatus::Paused)).await;
    let mut statuses: Vec<String> = s
        .manager
        .list()
        .iter()
        .map(|d| {
            serde_json::to_value(d.record.status)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    statuses.sort();
    assert_eq!(statuses, ["paused", "scheduled"]);
    s.manager.start_all();
    assert_eq!(s.task_count(), 3);
}

#[test]
fn default_files_of_is_the_temp_file_until_completed() {
    let mut rec = record("r", DownloadStatus::Paused);
    rec.filename = "K.mp4".into();
    rec.dir = "/d".into();
    let temp = PathBuf::from("/d").join(format!("K.mp4{TEMP_SUFFIX}"));
    assert_eq!(default_files_of(&rec), std::slice::from_ref(&temp));
    // yt-dlp keeps its own part files, as in the TS
    rec.kind = DownloadKind::Ytdlp;
    assert!(default_files_of(&rec).is_empty());
    rec.status = DownloadStatus::Completed;
    assert_eq!(default_files_of(&rec), [PathBuf::from("/d").join("K.mp4")]);
}

#[test]
fn deletes_a_stream_downloads_track_files() {
    let rec: DownloadRecord = serde_json::from_value(json!({
        "id": "s", "kind": "stream", "url": "https://v.example/w", "filename": "K.mp4", "dir": "/d",
        "category": "video", "size": null, "received": 0, "status": "paused", "headers": { "Cookie": "x" },
        "resumable": true, "segments": [], "viaScheduler": false, "createdAt": 0,
        "stream": { "origin": { "type": "ytdlp", "pageUrl": "https://v.example/w", "formatSelector": "b", "cookies": [] },
                    "output": "mp4", "tracks": [{ "id": "v", "role": "video", "ext": "mp4", "done": false }] }
    }))
    .unwrap();
    let files = default_files_of(&rec);
    assert!(files.contains(&PathBuf::from("/d").join("K.mp4.turbodl-t0.turbodl")));
    assert!(files.contains(&PathBuf::from("/d").join("K.mp4.turbodl-mux")));
}

#[tokio::test]
async fn persists_the_live_task_record_every_fourth_tick() {
    let s = setup(2);
    let rec = s.manager.add(input("a"), Mode::Now);
    {
        let task = s.task(0);
        let mut live = task.record.lock().unwrap();
        live.received = 7;
        live.segments = vec![Segment {
            start: 0,
            end: 9,
            received: 7,
        }];
    }
    for _ in 0..3 {
        s.manager.flush_updates();
    }
    assert_eq!(s.saved().downloads[0].received, 0);
    s.manager.flush_updates();
    let saved = s.saved().downloads.remove(0);
    assert_eq!(saved.id, rec.id);
    assert_eq!(saved.received, 7);
    assert_eq!(saved.segments.len(), 1);
    assert_eq!(saved.status, DownloadStatus::Downloading);
    assert_eq!(s.manager.list()[0].record.received, 7);
}

#[tokio::test]
async fn loads_state_record_by_record_and_backs_up_a_file_with_bad_records() {
    let good = serde_json::to_value(record("good", DownloadStatus::Paused)).unwrap();
    let mut bad = serde_json::to_value(record("bad", DownloadStatus::Paused)).unwrap();
    bad["status"] = json!("exploded");
    let text = serde_json::to_string(&json!({"version": 1, "downloads": [bad, good]})).unwrap();
    let s = setup_with(2, Some(text.as_bytes()));
    let list = s.manager.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].record.id, "good");
    let bak = s.dir.path().join("state.json.bak");
    assert_eq!(fs::read_to_string(bak).unwrap(), text);
}

#[tokio::test]
async fn loads_an_electron_ytdlp_record_with_fractional_sizes_and_keeps_unknown_fields() {
    let mut rec = serde_json::to_value(record("yt", DownloadStatus::Paused)).unwrap();
    rec["kind"] = json!("ytdlp");
    rec["size"] = json!(123456789.5);
    rec["received"] = json!(1000.25);
    rec["ytdlp"] = json!({"formatSelector": "b", "audioOnly": false});
    rec["futureField"] = json!("kept");
    let text = serde_json::to_string(&json!({"version": 1, "downloads": [rec]})).unwrap();
    let s = setup_with(2, Some(text.as_bytes()));
    let list = s.manager.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].record.size, Some(123456789));
    assert_eq!(list[0].record.received, 1000);
    assert!(!s.dir.path().join("state.json.bak").exists());
    // the next save writes integers and keeps the unknown field
    s.manager.add(input("b"), Mode::Later);
    let saved: serde_json::Value = serde_json::to_value(s.saved().downloads.remove(0)).unwrap();
    assert_eq!(saved["size"], json!(123456789));
    assert_eq!(saved["received"], json!(1000));
    assert_eq!(saved["futureField"], json!("kept"));
}

#[tokio::test]
async fn a_good_state_file_is_not_backed_up() {
    let state = StateFile {
        version: 1,
        downloads: vec![record("p", DownloadStatus::Paused)],
    };
    let s = setup_with(2, Some(serde_json::to_string(&state).unwrap().as_bytes()));
    assert_eq!(s.manager.list().len(), 1);
    assert!(!s.dir.path().join("state.json.bak").exists());
}

#[tokio::test]
async fn a_corrupt_state_file_is_backed_up_and_starts_empty() {
    let s = setup_with(2, Some(b"{not json"));
    assert!(s.manager.list().is_empty());
    let bak = s.dir.path().join("state.json.bak");
    assert_eq!(fs::read_to_string(bak).unwrap(), "{not json");
}

#[tokio::test]
async fn an_unreadable_state_file_is_backed_up_and_starts_empty() {
    let bytes = b"{\"version\":1,\"downloads\":[{\"id\":\"\xff\xfe\"}]}";
    let s = setup_with(2, Some(bytes));
    assert!(s.loaded.is_ok());
    assert!(s.manager.list().is_empty());
    assert_eq!(
        fs::read(s.dir.path().join("state.json.bak")).unwrap(),
        bytes
    );
}

#[tokio::test]
async fn init_reports_a_state_file_it_could_neither_read_nor_back_up() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.json");
    // a directory can be neither read as text nor copied
    fs::create_dir(&file).unwrap();
    let store = Arc::new(JsonStore::new(file, Duration::from_millis(10)));
    let manager = DownloadManager::new(ManagerOptions::new(
        store,
        Arc::new(|| settings(2)),
        Arc::new(|record| {
            Arc::new(FakeTask::new(record, Behaviour::default())) as Arc<dyn TaskHandle>
        }),
    ));
    assert!(manager.init().is_err());
    assert!(manager.list().is_empty());
}

#[tokio::test]
async fn remove_waits_for_the_run_and_keeps_the_id_out_of_the_queue() {
    let s = setup(2);
    s.behave(Behaviour {
        slow_pause: true,
        ..Behaviour::default()
    });
    let tmp = s.dir.path().to_string_lossy().into_owned();
    let id = s.manager.add(input_in("a.bin", &tmp), Mode::Now).id;
    let temp = s.dir.path().join(format!("a.bin{TEMP_SUFFIX}"));
    fs::write(&temp, "partial").unwrap();
    let ids = vec![id.clone()];
    let mut removal = Box::pin(s.manager.remove(&ids, true));
    assert!(futures_util::poll!(&mut removal).is_pending());
    until(|| s.task(0).pause_requested()).await;
    // the run has not ended: nothing is deleted yet
    assert!(s.manager.is_removing(&id));
    assert!(temp.exists());
    assert!(s.manager.get(&id).is_some());
    s.manager.resume(&ids);
    assert_eq!(s.task_count(), 1);

    // The run ends queued (as if resumed meanwhile): the queue pumps as the run ends, and must
    // not start the download that is being removed.
    s.task(0).finish(DownloadStatus::Queued);
    removal.await;
    assert!(s.manager.get(&id).is_none());
    assert!(!s.manager.is_removing(&id));
    assert!(!temp.exists());
    assert_eq!(s.task_count(), 1);
}

#[tokio::test]
async fn a_dropped_remove_still_finishes_the_removal() {
    let s = setup(2);
    s.behave(Behaviour {
        slow_pause: true,
        ..Behaviour::default()
    });
    let id = s.manager.add(input("a"), Mode::Now).id;
    let mut rx = s.manager.subscribe();
    let ids = vec![id.clone()];
    {
        let mut removal = Box::pin(s.manager.remove(&ids, false));
        assert!(futures_util::poll!(&mut removal).is_pending());
        until(|| s.task(0).pause_requested()).await;
        // dropped mid-await, like a request handler whose client disconnected
    }
    s.task(0).finish(DownloadStatus::Paused);
    until(|| s.manager.get(&id).is_none() && !s.manager.is_removing(&id)).await;
    let removed: Vec<Vec<String>> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            ManagerEvent::Removed(ids) => Some(ids),
            _ => None,
        })
        .collect();
    assert_eq!(removed, [ids]);
    assert!(s.saved().downloads.is_empty());
    assert_eq!(s.task_count(), 1);
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_3_s_for_a_run_that_ignores_pause_and_saves_it_queued() {
    let s = setup(2);
    s.behave(Behaviour {
        slow_pause: true,
        ..Behaviour::default()
    });
    let id = s.manager.add(input("a"), Mode::Now).id;
    let started = tokio::time::Instant::now();
    s.manager.shutdown().await.unwrap();
    assert!(started.elapsed() >= Duration::from_secs(3));
    assert!(s.task(0).pause_requested());
    let saved: StateFile = serde_json::from_str(&fs::read_to_string(&s.file).unwrap()).unwrap();
    assert_eq!(saved.downloads[0].id, id);
    assert_eq!(saved.downloads[0].status, DownloadStatus::Queued);
}

#[tokio::test(start_paused = true)]
async fn a_run_paused_by_shutdown_that_ends_late_is_saved_queued() {
    let s = setup(2);
    s.behave(Behaviour {
        slow_pause: true,
        ..Behaviour::default()
    });
    let id = s.manager.add(input("a"), Mode::Now).id;
    s.manager.shutdown().await.unwrap();
    s.task(0).finish(DownloadStatus::Paused);
    until(|| s.ended(&id, DownloadStatus::Queued)).await;
    assert_eq!(s.saved().downloads[0].status, DownloadStatus::Queued);
}

#[tokio::test]
async fn a_panicking_task_ends_in_error() {
    let s = setup(2);
    s.behave(Behaviour {
        panics: true,
        ..Behaviour::default()
    });
    let id = s.manager.add(input("a"), Mode::Now).id;
    s.task(0).finish(DownloadStatus::Completed);
    until(|| s.ended(&id, DownloadStatus::Error)).await;
    let record = s.manager.get(&id).unwrap();
    assert_eq!(record.error.as_deref(), Some("Unknown error."));
    assert_eq!(s.saved().downloads[0].status, DownloadStatus::Error);
}

// ---- Review Focus 2: the app is killed mid-download ----

/// Deterministic pseudo-random bytes (xorshift64*).
fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        out.extend_from_slice(&state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out.truncate(len);
    out
}

fn sha(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn http_manager(
    file: &Path,
    max_concurrent: Arc<AtomicU32>,
) -> (DownloadManager, Arc<JsonStore<StateFile>>) {
    let store = Arc::new(JsonStore::new(
        file.to_path_buf(),
        Duration::from_millis(20),
    ));
    let mut opts = ManagerOptions::new(
        store.clone(),
        Arc::new(move || settings(max_concurrent.load(Ordering::SeqCst))),
        Arc::new(|record| {
            let opts = HttpTaskOptions {
                retry_base: Duration::from_millis(10),
                idle_timeout: Duration::from_secs(5),
                ..HttpTaskOptions::new(Arc::new(|| 4))
            };
            Arc::new(HttpDownloadTask::new(record, opts, HttpClient::new())) as Arc<dyn TaskHandle>
        }),
    );
    opts.tick = Duration::from_millis(50);
    (DownloadManager::new(opts), store)
}

/// Bytes the on-disk state says were written, when it holds one record with segments.
fn persisted_progress(file: &Path) -> Option<u64> {
    let state: StateFile = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
    let record = state.downloads.first()?;
    Some(record.segments.iter().map(|s| s.received).sum())
}

#[test]
fn restart_requeues_and_resumes_from_temp() {
    const SIZE: usize = 8 * MIB as usize;
    let data = random_bytes(SIZE, 7);
    let server_rt = runtime();
    let server = server_rt.block_on(TestServer::start());
    server.set_file(
        "/big.bin",
        FileSpec {
            throttle_bytes_per_sec: Some(MIB),
            ..FileSpec::new(data.clone())
        },
    );
    let dir = tempfile::Builder::new()
        .prefix("turbodl-restart-")
        .tempdir()
        .unwrap();
    let state_file = dir.path().join("state.json");
    let download_dir = dir.path().join("dl");
    let mut new = input_in("big.bin", &download_dir.to_string_lossy());
    new.url = server.url("/big.bin");
    new.headers.clear();
    new.size = None;

    // First run: download until the saved state shows real progress, then "kill" the app:
    // drop the manager without shutdown and tear its runtime down.
    let rt1 = runtime();
    let id = rt1.block_on(async {
        let (manager, store) = http_manager(&state_file, Arc::new(AtomicU32::new(3)));
        manager.init().unwrap();
        let id = manager.add(new, Mode::Now).id;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let progress = persisted_progress(&state_file).unwrap_or(0);
            if progress >= 5 * MIB {
                assert!(progress < SIZE as u64, "finished before the kill");
                break;
            }
            assert!(Instant::now() < deadline, "no progress saved");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(manager);
        drop(store);
        id
    });
    drop(rt1);
    let temp = download_dir.join(format!("big.bin{TEMP_SUFFIX}"));
    assert_eq!(fs::metadata(&temp).unwrap().len(), SIZE as u64);

    // Second run: the record comes back queued with its segments and finishes from the temp file.
    let rt2 = runtime();
    rt2.block_on(async {
        let max = Arc::new(AtomicU32::new(0));
        let (manager, _store) = http_manager(&state_file, max.clone());
        manager.init().unwrap();
        let rec = manager.get(&id).unwrap();
        assert_eq!(rec.status, DownloadStatus::Queued);
        assert!(!rec.segments.is_empty());
        let mut rx = manager.subscribe();
        max.store(3, Ordering::SeqCst);
        manager.poke();
        let completed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match rx.recv().await {
                    Ok(ManagerEvent::Completed(r)) => break r,
                    Ok(_) => {}
                    Err(e) => panic!("events closed: {e}"),
                }
            }
        })
        .await
        .expect("the resumed download did not complete");
        assert_eq!(completed.id, id);
        assert_eq!(manager.get(&id).unwrap().status, DownloadStatus::Completed);
        manager.shutdown().await.unwrap();
    });
    drop(rt2);

    let written = fs::read(download_dir.join("big.bin")).unwrap();
    assert_eq!(sha(&written), sha(&data));
    assert!(!temp.exists());
    let sent = server.bytes_sent();
    assert!(
        (sent as f64) < 1.5 * SIZE as f64,
        "served {sent} bytes for a {SIZE}-byte file"
    );
    drop(server);
    drop(server_rt);
}
