//! File, page and stream links as jobs (TS `test/jobs/web-job.test.ts`, every case): the testkit server, the fake
//! yt-dlp for pages (so they live here, where `CARGO_BIN_EXE_fake-ytdlp` exists), the real probe and stream
//! options, and a download manager whose HTTP downloads are real and whose stream downloads hold until paused.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tempfile::TempDir;
use tokio::sync::watch;
use turbodl_core::engine::http::{Headers, HttpClient};
use turbodl_core::engine::probe::probe_cancellable;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::filename::sanitize_filename;
use turbodl_core::instagram::options::JobOptions;
use turbodl_core::jobs::gate::Gate;
use turbodl_core::jobs::job_record::JobRecord;
use turbodl_core::jobs::model::{Job, JobKind, JobReason, JobRequest, JobState};
use turbodl_core::jobs::web_job::{WebJobDeps, run_web_job};
use turbodl_core::manager::{DownloadManager, ManagerOptions};
use turbodl_core::media::resolve::stream_options;
use turbodl_core::media::tools::ToolPaths;
use turbodl_core::media::ytdlp_process::{MediaInfoOptions, ToolCommand, fetch_media_info};
use turbodl_core::model::{
    Category, DownloadKind, DownloadRecord, DownloadStatus, StateFile, StreamOrigin, StreamOutput,
};
use turbodl_core::settings::Settings;
use turbodl_core::store::JsonStore;
use turbodl_testkit::{FileSpec, TestServer};

const FAKE_YTDLP: &str = env!("CARGO_BIN_EXE_fake-ytdlp");

/// A stream or yt-dlp download that never finishes by itself; pausing ends it.
struct HeldTask {
    record: Mutex<DownloadRecord>,
    paused: watch::Sender<bool>,
}

impl TaskHandle for HeldTask {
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
        self.paused.send_replace(true);
    }
    fn start(self: Arc<Self>) -> BoxFuture<'static, ()> {
        self.record.lock().unwrap().status = DownloadStatus::Downloading;
        Box::pin(async move {
            let _ = self.paused.subscribe().wait_for(|paused| *paused).await;
        })
    }
}

struct Rig {
    server: TestServer,
    manager: Arc<DownloadManager>,
    /// the web jobs' shared places for probing and asking yt-dlp, as the app has them
    slots: Gate,
    root: PathBuf,
    _dir: TempDir,
}

async fn rig() -> Rig {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = Arc::new(JsonStore::<StateFile>::new(
        root.join("state.json"),
        Duration::from_millis(20),
    ));
    let base = root.clone();
    let mut opts = ManagerOptions::new(
        store,
        Arc::new(move || Settings {
            max_concurrent: 4,
            ..Settings::defaults(&base)
        }),
        Arc::new(|record: DownloadRecord| {
            if record.kind == DownloadKind::Http {
                let opts = HttpTaskOptions {
                    retry_base: Duration::from_millis(10),
                    idle_timeout: Duration::from_secs(5),
                    ..HttpTaskOptions::new(Arc::new(|| 2))
                };
                Arc::new(HttpDownloadTask::new(record, opts, HttpClient::new()))
                    as Arc<dyn TaskHandle>
            } else {
                Arc::new(HeldTask {
                    record: Mutex::new(record),
                    paused: watch::Sender::new(false),
                })
            }
        }),
    );
    opts.tick = Duration::from_millis(20);
    let manager = DownloadManager::new(opts);
    manager.init().unwrap();
    Rig {
        server,
        manager: Arc::new(manager),
        slots: Gate::new(3),
        root,
        _dir: dir,
    }
}

impl Rig {
    fn deps(&self) -> WebJobDeps {
        let client = HttpClient::new();
        let cat = self.root.join("cat");
        WebJobDeps {
            manager: self.manager.clone(),
            probe: Arc::new({
                let client = client.clone();
                move |url, cancel| {
                    let client = client.clone();
                    async move {
                        probe_cancellable(
                            &client,
                            &url,
                            &Headers::new(),
                            Duration::from_secs(15),
                            &cancel,
                        )
                        .await
                    }
                    .boxed()
                }
            }),
            media_info: Arc::new(|page_url, cancel| {
                async move {
                    let tools = ToolPaths {
                        ytdlp: PathBuf::from("unused"),
                        deno: None,
                        ffmpeg: None,
                    };
                    let opts = MediaInfoOptions {
                        command: Some(Arc::new(|_: &ToolPaths| ToolCommand {
                            file: PathBuf::from(FAKE_YTDLP),
                            args: Vec::new(),
                        })),
                        ..MediaInfoOptions::default()
                    };
                    fetch_media_info(&tools, &page_url, &BTreeMap::new(), &opts, &cancel).await
                }
                .boxed()
            }),
            stream_options: Arc::new(move |kind, url| {
                let client = client.clone();
                async move { stream_options(&client, kind, &url, &Headers::new()).await }.boxed()
            }),
            category_dir: Arc::new(move |category| {
                cat.join(category_name(category))
                    .to_string_lossy()
                    .into_owned()
            }),
            slots: self.slots.clone(),
        }
    }

    fn zip(&self, path: &str, byte: u8) {
        self.server.set_file(
            path,
            FileSpec {
                content_type: Some("application/zip".into()),
                ..FileSpec::new(vec![byte; 2000])
            },
        );
    }

    /// A page yt-dlp describes as "Local Video" in 1080p and 720p.
    fn page_info(&self) {
        let info = r#"{"title":"Local Video","formats":[{"height":1080,"vcodec":"avc1"},{"height":720,"vcodec":"avc1"}]}"#;
        self.server
            .set_file("/yt/page.info.json", FileSpec::new(info.as_bytes()));
        self.server.set_file(
            "/yt/page",
            FileSpec {
                content_type: Some("text/html; charset=utf-8".into()),
                ..FileSpec::new(b"<html></html>".to_vec())
            },
        );
    }

    fn path(&self, parts: &[&str]) -> String {
        let mut path = self.root.clone();
        for part in parts {
            path = path.join(part);
        }
        path.to_string_lossy().into_owned()
    }

    /// The one download in the manager.
    fn only_download(&self) -> DownloadRecord {
        let list = self.manager.list();
        assert_eq!(list.len(), 1);
        self.manager.get(&list[0].record.id).unwrap()
    }

    async fn close(self) {
        self.manager.shutdown().await.unwrap();
    }
}

fn category_name(category: Category) -> String {
    serde_json::to_value(category)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

fn new_job(request: JobRequest, id: &str) -> JobRecord {
    JobRecord::new(id, request, JobKind::File, Arc::new(now_ms))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn request(url: String, dir: Option<&str>, name: Option<&str>) -> JobRequest {
    JobRequest {
        url,
        dir: dir.map(str::to_string),
        name: name.map(str::to_string),
        options: None,
    }
}

fn with_options(mut request: JobRequest, options: JobOptions) -> JobRequest {
    request.options = Some(options);
    request
}

async fn ended(job: &JobRecord) -> Job {
    tokio::time::timeout(Duration::from_secs(20), job.ended())
        .await
        .expect("the job didn't end")
}

/// Awaits `work` a bounded while: what never ends fails the test rather than hanging it.
async fn finish<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), work)
        .await
        .expect("it didn't end")
}

/// A spawned run's end, a bounded while.
async fn joined(run: tokio::task::JoinHandle<()>) {
    finish(run).await.unwrap();
}

async fn until(check: impl Fn() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(check(), "timed out");
}

/// A step every job waits in until it opens, counting how many are in it at once.
#[derive(Clone)]
struct HeldStep {
    now: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    entered: Arc<AtomicUsize>,
    open: Arc<watch::Sender<bool>>,
}

impl HeldStep {
    fn new() -> Self {
        Self {
            now: Arc::default(),
            most: Arc::default(),
            entered: Arc::default(),
            open: Arc::new(watch::Sender::new(false)),
        }
    }

    async fn hold(&self) {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        let _ = self.open.subscribe().wait_for(|open| *open).await;
        self.now.fetch_sub(1, Ordering::SeqCst);
    }

    fn open(&self) {
        self.open.send_replace(true);
    }
}

fn spawn_run(job: &JobRecord, deps: WebJobDeps) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_web_job(job.clone(), deps))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_a_file_into_its_categorys_folder_and_reports_its_path() {
    let r = rig().await;
    r.zip("/files/a.zip", 7);
    let job = new_job(request(r.server.url("/files/a.zip"), None, None), "j1");
    finish(run_web_job(job.clone(), r.deps())).await;
    let last = ended(&job).await;
    assert_eq!((last.state, last.kind), (JobState::Done, JobKind::File));
    assert_eq!(last.files, [r.path(&["cat", "archives", "a.zip"])]);
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uses_dir_and_a_name_made_safe_for_a_file_name() {
    let r = rig().await;
    r.zip("/files/a.zip", 7);
    let out = r.path(&["out"]);
    let job = new_job(
        request(r.server.url("/files/a.zip"), Some(&out), Some("a/b:c.zip")),
        "j1",
    );
    finish(run_web_job(job.clone(), r.deps())).await;
    let files = ended(&job).await.files;
    let expected = Path::new(&out)
        .join(sanitize_filename("a/b:c.zip"))
        .to_string_lossy()
        .into_owned();
    assert_eq!(files, [expected]);
    let file = Path::new(&files[0]);
    assert_eq!(file.parent().unwrap(), Path::new(&out));
    let base = file.file_name().unwrap().to_string_lossy();
    assert!(!base.contains(['\\', '/', ':']), "{base}");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn falls_back_to_a_usable_name_when_the_given_one_is_empty_dots_or_a_device_name() {
    let r = rig().await;
    r.zip("/files/a.zip", 7);
    let out = r.path(&["out"]);
    for name in ["..", "  ", "CON"] {
        let job = new_job(
            request(r.server.url("/files/a.zip"), Some(&out), Some(name)),
            "j1",
        );
        finish(run_web_job(job.clone(), r.deps())).await;
        let last = ended(&job).await;
        assert_eq!(last.state, JobState::Done, "{name}: {last:?}");
        let file = Path::new(&last.files[0]);
        assert_eq!(file.parent().unwrap(), Path::new(&out));
        let base = file.file_name().unwrap().to_string_lossy();
        assert!(
            base.starts_with("download") || base.starts_with("_CON"),
            "{name}: {base}"
        );
    }
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn makes_a_media_name_safe_and_keeps_it_inside_dir() {
    let r = rig().await;
    r.page_info();
    let out = r.path(&["v"]);
    let names = [
        ("..\\evil/x:y.mkv", ".._evil_x_y.mp4"),
        ("..", "download.mp4"),
        ("CON", "_CON.mp4"),
        ("Episode 1.5 Final", "Episode 1.5 Final.mp4"),
        ("Show S01.E02", "Show S01.E02.mp4"),
        ("Clip.MP4", "Clip.MP4"),
        ("song.mp3", "song.mp4"),
    ];
    for (name, expected) in names {
        let job = new_job(
            request(r.server.url("/yt/page"), Some(&out), Some(name)),
            "j1",
        );
        let run = spawn_run(&job, r.deps());
        until(|| r.manager.list().len() == 1).await;
        let record = r.only_download();
        assert_eq!(record.dir, out);
        assert!(!record.filename.contains(['\\', '/', ':']));
        assert_eq!(record.filename, expected);
        job.cancel();
        joined(run).await;
        assert_eq!(ended(&job).await.state, JobState::Cancelled);
        assert!(r.manager.list().is_empty());
    }
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_not_found_for_a_404() {
    let r = rig().await;
    let job = new_job(request(r.server.url("/missing.zip"), None, None), "j1");
    finish(run_web_job(job.clone(), r.deps())).await;
    let last = ended(&job).await;
    assert_eq!(
        (last.state, last.reason),
        (JobState::Failed, Some(JobReason::NotFound))
    );
    assert_eq!(
        last.error.as_deref(),
        Some("The server could not find the file (404). The link may have expired.")
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_with_a_message_when_dir_cant_be_created() {
    let r = rig().await;
    r.zip("/files/a.zip", 7);
    let blocker = r.root.join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let dir = blocker.join("sub").to_string_lossy().into_owned();
    let job = new_job(
        request(r.server.url("/files/a.zip"), Some(&dir), None),
        "j1",
    );
    finish(run_web_job(job.clone(), r.deps())).await;
    let last = ended(&job).await;
    assert_eq!(
        (last.state, last.reason),
        (JobState::Failed, Some(JobReason::Error))
    );
    assert!(last.error.is_some_and(|e| !e.is_empty()));
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turns_a_page_into_one_stream_download_of_its_best_quality() {
    let r = rig().await;
    r.page_info();
    let out = r.path(&["v"]);
    let job = new_job(request(r.server.url("/yt/page"), Some(&out), None), "j1");
    let run = spawn_run(&job, r.deps());
    until(|| r.manager.list().len() == 1).await;
    let record = r.only_download();
    assert_eq!(
        (record.kind, record.filename.as_str(), record.dir.as_str()),
        (DownloadKind::Stream, "Local Video.mp4", out.as_str())
    );
    match &record.stream.as_ref().unwrap().origin {
        StreamOrigin::Ytdlp {
            page_url,
            format_selector,
            ..
        } => {
            assert_eq!(*page_url, r.server.url("/yt/page"));
            assert!(
                format_selector.contains("height<=1080"),
                "{format_selector}"
            );
        }
        other => panic!("not a yt-dlp stream: {other:?}"),
    }
    assert_eq!(job.view().kind, JobKind::Media);
    job.cancel();
    joined(run).await;
    assert_eq!(ended(&job).await.state, JobState::Cancelled);
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn takes_the_highest_quality_not_above_max_height_and_mp3_with_audio() {
    let r = rig().await;
    r.page_info();
    let small = new_job(
        with_options(
            request(r.server.url("/yt/page"), None, Some("clip")),
            JobOptions {
                max_height: Some(720),
                ..JobOptions::default()
            },
        ),
        "j1",
    );
    let small_run = spawn_run(&small, r.deps());
    until(|| r.manager.list().len() == 1).await;
    let first = r.only_download();
    assert_eq!(first.filename, "clip.mp4");
    match &first.stream.as_ref().unwrap().origin {
        StreamOrigin::Ytdlp {
            format_selector, ..
        } => assert!(format_selector.contains("height<=720"), "{format_selector}"),
        other => panic!("not a yt-dlp stream: {other:?}"),
    }
    small.cancel();
    joined(small_run).await;

    let audio = new_job(
        with_options(
            request(r.server.url("/yt/page"), None, Some("song.mp4")),
            JobOptions {
                audio: Some(true),
                ..JobOptions::default()
            },
        ),
        "j2",
    );
    let audio_run = spawn_run(&audio, r.deps());
    until(|| r.manager.list().len() == 1).await;
    let second = r.only_download();
    assert_eq!(
        (second.filename.as_str(), second.category),
        ("song.mp3", Category::Music)
    );
    assert_eq!(second.stream.as_ref().unwrap().output, StreamOutput::Mp3);
    audio.cancel();
    joined(audio_run).await;
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_unsupported_with_yt_dlps_message_for_a_page_it_cant_read() {
    let r = rig().await;
    r.server.set_file(
        "/error",
        FileSpec {
            content_type: Some("text/html".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    let job = new_job(request(r.server.url("/error"), None, None), "j1");
    finish(run_web_job(job.clone(), r.deps())).await;
    let last = ended(&job).await;
    assert_eq!(
        (last.state, last.reason),
        (JobState::Failed, Some(JobReason::Unsupported))
    );
    let error = last.error.unwrap();
    assert!(error.contains("Unsupported URL"), "{error}");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_an_m3u8_address_as_an_hls_stream_not_as_a_file() {
    let r = rig().await;
    r.server.set_file(
        "/live/master.m3u8",
        FileSpec {
            content_type: Some("application/vnd.apple.mpegurl".into()),
            ..FileSpec::new(
                b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=320x240\nav/index.m3u8\n"
                    .to_vec(),
            )
        },
    );
    let out = r.path(&["v"]);
    let job = new_job(
        request(r.server.url("/live/master.m3u8"), Some(&out), None),
        "j1",
    );
    let run = spawn_run(&job, r.deps());
    until(|| r.manager.list().len() == 1).await;
    let record = r.only_download();
    assert_eq!(
        (record.kind, record.filename.as_str()),
        (DownloadKind::Stream, "master.mp4")
    );
    assert!(matches!(
        record.stream.as_ref().unwrap().origin,
        StreamOrigin::Hls { .. }
    ));
    assert_eq!(job.view().kind, JobKind::Media);
    job.cancel();
    joined(run).await;
    r.close().await;
}

/// One thread: the runs reach the gate in the order they were spawned, as the TS calls reach it.
#[tokio::test]
async fn lets_at_most_3_jobs_probe_at_once_one_cancelled_while_it_waits_for_a_place_ends_cancelled()
{
    let r = rig().await;
    for i in 0..5u8 {
        r.zip(&format!("/files/{i}.zip"), i);
    }
    let step = HeldStep::new();
    let probed: Arc<Mutex<Vec<String>>> = Arc::default();
    let base = r.deps();
    let deps = WebJobDeps {
        probe: Arc::new({
            let (step, probed, probe) = (step.clone(), probed.clone(), base.probe.clone());
            move |url, cancel| {
                let (step, probed, probe) = (step.clone(), probed.clone(), probe.clone());
                async move {
                    probed.lock().unwrap().push(url.clone());
                    step.hold().await;
                    probe(url, cancel).await
                }
                .boxed()
            }
        }),
        ..base
    };
    let jobs: Vec<JobRecord> = (0..5)
        .map(|i| {
            new_job(
                request(r.server.url(&format!("/files/{i}.zip")), None, None),
                &format!("j{i}"),
            )
        })
        .collect();
    let runs: Vec<_> = jobs
        .iter()
        .map(|job| spawn_run(job, deps.clone()))
        .collect();
    until(|| step.entered.load(Ordering::SeqCst) == 3).await;
    // a while for a 4th to come in, were the gate letting one through: nothing to await for what must not happen
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(step.now.load(Ordering::SeqCst), 3);
    jobs[4].cancel();
    assert_eq!(ended(&jobs[4]).await.state, JobState::Cancelled);
    step.open();
    for run in runs {
        joined(run).await;
    }
    assert_eq!(step.most.load(Ordering::SeqCst), 3);
    let expected: Vec<String> = (0..4)
        .map(|i| r.server.url(&format!("/files/{i}.zip")))
        .collect();
    assert_eq!(*probed.lock().unwrap(), expected);
    for job in &jobs[..4] {
        assert_eq!(ended(job).await.state, JobState::Done);
    }
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_a_job_asking_yt_dlp_for_a_page_the_same_as_one_probing() {
    let r = rig().await;
    r.page_info();
    r.zip("/files/a.zip", 7);
    let step = HeldStep::new();
    let base = r.deps();
    let probed: Arc<Mutex<Vec<String>>> = Arc::default();
    let deps = WebJobDeps {
        probe: Arc::new({
            let (probed, probe) = (probed.clone(), base.probe.clone());
            move |url, cancel| {
                probed.lock().unwrap().push(url.clone());
                probe(url, cancel)
            }
        }),
        media_info: Arc::new({
            let (step, media_info) = (step.clone(), base.media_info.clone());
            move |page_url, cancel| {
                let (step, media_info) = (step.clone(), media_info.clone());
                async move {
                    step.hold().await;
                    media_info(page_url, cancel).await
                }
                .boxed()
            }
        }),
        ..base
    };
    let out = r.path(&["v"]);
    let pages: Vec<JobRecord> = (0..3)
        .map(|i| {
            new_job(
                request(r.server.url("/yt/page"), Some(&out), Some(&format!("v{i}"))),
                &format!("p{i}"),
            )
        })
        .collect();
    let page_runs: Vec<_> = pages
        .iter()
        .map(|job| spawn_run(job, deps.clone()))
        .collect();
    until(|| step.now.load(Ordering::SeqCst) == 3).await;
    let file = new_job(request(r.server.url("/files/a.zip"), None, None), "f");
    let file_run = spawn_run(&file, deps.clone());
    // the file job is at the gate once it runs; then a while for its probe, were it let through: nothing to await
    // for what must not happen
    until(|| file.view().state == JobState::Running).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !probed
            .lock()
            .unwrap()
            .contains(&r.server.url("/files/a.zip"))
    );
    step.open();
    joined(file_run).await;
    assert_eq!(ended(&file).await.state, JobState::Done);
    assert_eq!(step.most.load(Ordering::SeqCst), 3);
    // the pages' downloads hold until they are cancelled
    until(|| r.manager.list().len() == 4).await;
    for job in &pages {
        job.cancel();
    }
    for run in page_runs {
        joined(run).await;
    }
    r.close().await;
}

/// Beyond the TS cases: a page yt-dlp reads only signed in fails `signInRequired` with the hint the media window
/// shows, and a job's download paused in the app ends it cancelled, `stopped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_sign_in_required_with_the_hint_for_a_page_that_needs_a_sign_in() {
    let r = rig().await;
    r.server.set_file(
        "/login",
        FileSpec {
            content_type: Some("text/html".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    let job = new_job(request(r.server.url("/login"), None, None), "j1");
    finish(run_web_job(job.clone(), r.deps())).await;
    let last = ended(&job).await;
    assert_eq!(
        (last.state, last.reason, last.kind),
        (
            JobState::Failed,
            Some(JobReason::SignInRequired),
            JobKind::Media
        )
    );
    assert_eq!(
        last.error.as_deref(),
        Some(
            "This video requires signing in (age limit, membership or bot check). Open the video in your browser while signed in and send it with the TurboDL button; your browser session will be used."
        )
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_cancelled_stopped_when_its_download_is_paused_in_the_app() {
    let r = rig().await;
    r.page_info();
    let job = new_job(request(r.server.url("/yt/page"), None, None), "j1");
    let run = spawn_run(&job, r.deps());
    until(|| r.manager.list().len() == 1).await;
    let id = r.manager.list()[0].record.id.clone();
    until(|| r.manager.get(&id).unwrap().status == DownloadStatus::Downloading).await;
    r.manager.pause(&[id]);
    joined(run).await;
    let last = ended(&job).await;
    assert_eq!(
        (last.state, last.reason, last.error.as_deref()),
        (
            JobState::Cancelled,
            Some(JobReason::Stopped),
            Some("A download was paused in TurboDL.")
        )
    );
    r.close().await;
}

/// The job's cancel reaches its probe and yt-dlp (unlike the TS, which lets them finish): a job cancelled while it
/// probes, or while yt-dlp reads its page, ends cancelled at once, with no reason and no error, and the place it held
/// goes to the job waiting for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_cancelled_while_it_probes_ends_cancelled_and_its_place_goes_to_the_next() {
    let r = rig().await;
    r.zip("/files/held.zip", 1);
    r.zip("/files/next.zip", 2);
    let saw_cancel = Arc::new(AtomicUsize::new(0));
    let probing = Arc::new(AtomicUsize::new(0));
    let base = r.deps();
    let held_url = r.server.url("/files/held.zip");
    let deps = WebJobDeps {
        slots: Gate::new(1),
        probe: Arc::new({
            let (saw_cancel, probing, probe) =
                (saw_cancel.clone(), probing.clone(), base.probe.clone());
            move |url, cancel| {
                let (saw_cancel, probing, probe) =
                    (saw_cancel.clone(), probing.clone(), probe.clone());
                let held = url == held_url;
                async move {
                    if held {
                        probing.fetch_add(1, Ordering::SeqCst);
                        // held until the job's cancel reaches the probe
                        cancel.cancelled().await;
                        saw_cancel.fetch_add(1, Ordering::SeqCst);
                    }
                    probe(url, cancel).await
                }
                .boxed()
            }
        }),
        ..base
    };
    let held = new_job(request(r.server.url("/files/held.zip"), None, None), "held");
    let next = new_job(request(r.server.url("/files/next.zip"), None, None), "next");
    let held_run = spawn_run(&held, deps.clone());
    until(|| probing.load(Ordering::SeqCst) == 1).await;
    let next_run = spawn_run(&next, deps.clone());
    until(|| next.view().state == JobState::Running).await;
    held.cancel();
    joined(held_run).await;
    let last = finish(held.ended()).await;
    assert_eq!(
        (last.state, last.reason, last.error),
        (JobState::Cancelled, None, None)
    );
    assert_eq!(saw_cancel.load(Ordering::SeqCst), 1);
    joined(next_run).await;
    assert_eq!(finish(next.ended()).await.state, JobState::Done);
    assert_eq!(r.manager.list().len(), 1);
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_cancelled_while_yt_dlp_reads_its_page_ends_cancelled_and_its_place_goes_to_the_next()
{
    let r = rig().await;
    // the fake yt-dlp sleeps a minute on `/sleep`, unless it is killed
    r.server.set_file(
        "/sleep",
        FileSpec {
            content_type: Some("text/html".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    r.zip("/files/next.zip", 2);
    let asked = Arc::new(AtomicUsize::new(0));
    let saw_cancel = Arc::new(AtomicUsize::new(0));
    let base = r.deps();
    let deps = WebJobDeps {
        slots: Gate::new(1),
        media_info: Arc::new({
            let (asked, saw_cancel, media_info) =
                (asked.clone(), saw_cancel.clone(), base.media_info.clone());
            move |page_url, cancel| {
                let (asked, saw_cancel, media_info) =
                    (asked.clone(), saw_cancel.clone(), media_info.clone());
                async move {
                    asked.fetch_add(1, Ordering::SeqCst);
                    let read = media_info(page_url, cancel.clone()).await;
                    if cancel.is_cancelled() {
                        saw_cancel.fetch_add(1, Ordering::SeqCst);
                    }
                    read
                }
                .boxed()
            }
        }),
        ..base
    };
    let page = new_job(request(r.server.url("/sleep"), None, None), "page");
    let next = new_job(request(r.server.url("/files/next.zip"), None, None), "next");
    let page_run = spawn_run(&page, deps.clone());
    until(|| asked.load(Ordering::SeqCst) == 1).await;
    let next_run = spawn_run(&next, deps.clone());
    until(|| next.view().state == JobState::Running).await;
    let started = std::time::Instant::now();
    page.cancel();
    joined(page_run).await;
    // yt-dlp was killed, not waited for (it sleeps a minute)
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    let last = finish(page.ended()).await;
    assert_eq!(
        (last.state, last.reason, last.error, last.kind),
        (JobState::Cancelled, None, None, JobKind::Media)
    );
    assert_eq!(saw_cancel.load(Ordering::SeqCst), 1);
    joined(next_run).await;
    assert_eq!(finish(next.ended()).await.state, JobState::Done);
    r.close().await;
}

/// yt-dlp's read called off by the app (its quit), not by the job's client: the job ends stopped by the app, with
/// the app's text, not as a page TurboDL can't read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_stopped_by_the_app_when_the_app_calls_yt_dlp_off() {
    let r = rig().await;
    r.page_info();
    let deps = WebJobDeps {
        media_info: Arc::new(|_url, _cancel| {
            async { Err(turbodl_core::engine::http::EngineError::Aborted) }.boxed()
        }),
        ..r.deps()
    };
    let job = new_job(request(r.server.url("/yt/page"), None, None), "j1");
    finish(run_web_job(job.clone(), deps)).await;
    let last = ended(&job).await;
    assert_eq!(
        (last.state, last.reason, last.error.as_deref(), last.kind),
        (
            JobState::Cancelled,
            Some(JobReason::Stopped),
            Some("TurboDL is quitting."),
            JobKind::Media
        )
    );
    assert!(r.manager.list().is_empty());
    r.close().await;
}
