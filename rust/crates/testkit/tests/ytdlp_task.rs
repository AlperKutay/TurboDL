//! Port of the `YtdlpTask` cases of `apps/desktop/test/media/ytdlp-task.test.ts` against the fake
//! yt-dlp, plus the tools note, a missing program and yt-dlp's whole process tree dying on pause,
//! on a dropped run and through the download manager (remove, quit, drop).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::sync::Notify;
use turbodl_core::engine::task::TaskHandle;
use turbodl_core::manager::{DownloadManager, ManagerOptions, Mode};
use turbodl_core::media::tools::{StatusFn, ToolPaths};
use turbodl_core::media::ytdlp_process::{ToolCommand, YtdlpCommand};
use turbodl_core::media::ytdlp_task::{YtdlpTask, YtdlpTaskOptions};
use turbodl_core::model::{
    BrowserCookie, Category, DownloadKind, DownloadRecord, DownloadStatus, NewDownload, StateFile,
    YtdlpOptions,
};
use turbodl_core::settings::Settings;
use turbodl_core::store::JsonStore;
use turbodl_testkit::process::{process_alive, wait_until_gone};

const FAKE: &str = env!("CARGO_BIN_EXE_fake-ytdlp");

fn tools() -> ToolPaths {
    ToolPaths {
        ytdlp: PathBuf::from("unused"),
        deno: None,
        ffmpeg: None,
    }
}

fn command(extra: &[String]) -> YtdlpCommand {
    let extra = extra.to_vec();
    Arc::new(move |_paths: &ToolPaths| ToolCommand {
        file: PathBuf::from(FAKE),
        args: extra.clone(),
    })
}

fn temp() -> TempDir {
    tempfile::Builder::new()
        .prefix("turbodl-ytdlp-")
        .tempdir()
        .unwrap()
}

fn record(mode: &str, dir: &Path) -> DownloadRecord {
    DownloadRecord {
        id: "y1".into(),
        kind: DownloadKind::Ytdlp,
        url: format!("https://video.example/{mode}"),
        page_url: Some(format!("https://video.example/{mode}")),
        filename: "Clip.mp4".into(),
        dir: dir.to_string_lossy().into_owned(),
        category: Category::Video,
        size: None,
        received: 0,
        status: DownloadStatus::Queued,
        error: None,
        headers: Default::default(),
        resumable: false,
        etag: None,
        last_modified: None,
        segments: Vec::new(),
        ytdlp: Some(YtdlpOptions {
            format_selector: "bv*+ba/b".into(),
            audio_only: false,
            cookies: None,
            extra: Default::default(),
        }),
        stream: None,
        via_scheduler: false,
        created_at: 1,
        completed_at: None,
        extra: Default::default(),
    }
}

fn options_with(command: YtdlpCommand) -> YtdlpTaskOptions {
    YtdlpTaskOptions {
        tools: Arc::new(|on_status: StatusFn| {
            Box::pin(async move {
                on_status("downloading yt-dlp…");
                Ok(tools())
            })
        }),
        connections: Arc::new(|| 4),
        command: Some(command),
    }
}

fn task(rec: DownloadRecord) -> Arc<YtdlpTask> {
    Arc::new(YtdlpTask::new(rec, options_with(command(&[]))))
}

async fn run(rec: DownloadRecord) -> DownloadRecord {
    let t = task(rec);
    t.clone().start().await;
    t.record()
}

fn login_cookie(value: &str) -> BrowserCookie {
    BrowserCookie {
        domain: "video.example".into(),
        host_only: true,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: "session".into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }
}

fn with_cookies(mut rec: DownloadRecord, cookies: Vec<BrowserCookie>) -> DownloadRecord {
    rec.ytdlp.as_mut().unwrap().cookies = Some(cookies);
    rec
}

#[tokio::test]
async fn completes_reads_the_utf8_file_name_and_the_final_size() {
    let dir = temp();
    let rec = run(record("ok", dir.path())).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(rec.filename, "Vidéo Zoë.mp4");
    assert_eq!(rec.size, Some(1500));
    assert_eq!(rec.received, 1500);
    assert!(rec.completed_at.is_some());
    assert!(dir.path().join("Vidéo Zoë.mp4").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn adds_up_progress_across_separately_downloaded_parts() {
    let dir = temp();
    let t = task(record("two-parts", dir.path()));
    let running = tokio::spawn(t.clone().start());
    let mut most = 0;
    let mut speed_seen = false;
    while !running.is_finished() {
        most = most.max(t.record().received);
        speed_seen |= t.speed() > 0.0 && t.connections() == 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    running.await.unwrap();
    assert_eq!(t.record().status, DownloadStatus::Completed);
    assert!(most > 1000, "progress of both parts adds up ({most})");
    assert!(
        speed_seen,
        "the speed and one connection show while it runs"
    );
    assert_eq!((t.speed(), t.eta(), t.connections()), (0.0, None, 0));
}

#[tokio::test]
async fn fails_when_ytdlp_ends_without_downloading_a_file() {
    let dir = temp();
    let rec = run(record("empty", dir.path())).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(
        rec.error.as_deref(),
        Some("No downloadable video or audio was found on this page.")
    );
    assert_eq!(rec.completed_at, None);
}

#[tokio::test]
async fn reports_ytdlp_errors() {
    let dir = temp();
    let rec = run(record("error", dir.path())).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(
        rec.error.as_deref(),
        Some("[generic] Unsupported URL: https://video.example/error")
    );
}

#[tokio::test]
async fn reports_a_program_that_cannot_start() {
    let dir = temp();
    let missing: YtdlpCommand = Arc::new(|_: &ToolPaths| ToolCommand {
        file: PathBuf::from("no-such-yt-dlp-program"),
        args: Vec::new(),
    });
    let t = Arc::new(YtdlpTask::new(
        record("ok", dir.path()),
        options_with(missing),
    ));
    t.clone().start().await;
    let rec = t.record();
    assert_eq!(rec.status, DownloadStatus::Error);
    assert!(!rec.error.unwrap_or_default().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn pauses_by_killing_the_process() {
    let dir = temp();
    let t = task(record("slow", dir.path()));
    let running = tokio::spawn(t.clone().start());
    // wait for the first progress line; slow machines need longer to start the process
    for _ in 0..200 {
        if t.record().received > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(t.record().received > 0);
    t.pause();
    tokio::time::timeout(Duration::from_secs(15), running)
        .await
        .expect("the run stops after a pause")
        .unwrap();
    assert_eq!(t.record().status, DownloadStatus::Paused);
}

#[tokio::test]
async fn passes_the_stored_browser_cookies_as_a_cookie_file_and_deletes_it_afterwards() {
    let dir = temp();
    let rec = run(with_cookies(
        record("login", dir.path()),
        vec![login_cookie("ok")],
    ))
    .await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let used = std::fs::read_to_string(dir.path().join("cookie-file.txt")).unwrap();
    assert!(used.contains("turbodl-ck-"));
    assert!(!Path::new(&used).exists());
}

#[tokio::test]
async fn explains_how_to_download_a_video_that_needs_a_login() {
    let dir = temp();
    let rec = run(record("login", dir.path())).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert!(
        rec.error
            .unwrap()
            .contains("in your browser while signed in")
    );
    let expired = run(with_cookies(
        record("login", dir.path()),
        vec![login_cookie("expired")],
    ))
    .await;
    assert!(
        expired
            .error
            .unwrap()
            .contains("with your browser session either")
    );
}

#[tokio::test]
async fn never_sends_cookies_as_a_request_header() {
    let dir = temp();
    let mut rec = record("ok", dir.path());
    rec.headers.insert("Cookie".into(), "a=1".into());
    rec.headers
        .insert("Referer".into(), "https://video.example/".into());
    let rec = run(rec).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_tools_note_and_a_pause_meanwhile_stops_before_ytdlp_starts() {
    let dir = temp();
    let gate = Arc::new(Notify::new());
    let opts = YtdlpTaskOptions {
        tools: Arc::new({
            let gate = gate.clone();
            move |on_status: StatusFn| {
                let gate = gate.clone();
                Box::pin(async move {
                    on_status("Preparing video tools: downloading yt-dlp…");
                    gate.notified().await;
                    Ok(tools())
                })
            }
        }),
        ..options_with(command(&[]))
    };
    let t = Arc::new(YtdlpTask::new(record("ok", dir.path()), opts));
    let running = tokio::spawn(t.clone().start());
    let deadline = Instant::now() + Duration::from_secs(10);
    while t.note().is_none() {
        assert!(Instant::now() < deadline, "no note");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        t.note().as_deref(),
        Some("Preparing video tools: downloading yt-dlp…")
    );
    t.pause();
    // the shared tools download is waited for (as in the TS), then nothing more runs
    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("the run ends once the tools are there")
        .unwrap();
    let rec = t.record();
    assert_eq!(rec.status, DownloadStatus::Paused);
    assert_eq!(t.note(), None);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// A task running the fake in `tree` mode, and the file where it writes its pids.
fn tree_task(dir: &TempDir) -> (Arc<YtdlpTask>, PathBuf) {
    let pids_file = dir.path().join("pids.txt");
    let opts = options_with(command(&[format!("--fake-pids={}", pids_file.display())]));
    let t = Arc::new(YtdlpTask::new(record("tree", dir.path()), opts));
    (t, pids_file)
}

async fn wait_for_pids(pids_file: &Path) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let pids: Vec<u32> = loop {
        if let Ok(text) = std::fs::read_to_string(pids_file) {
            break text
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect();
        }
        assert!(Instant::now() < deadline, "the fake never started its tree");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|p| process_alive(*p)));
    pids
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_kills_ytdlps_whole_process_tree() {
    let dir = temp();
    let (t, pids_file) = tree_task(&dir);
    let running = tokio::spawn(t.clone().start());
    let pids = wait_for_pids(&pids_file).await;
    t.pause();
    tokio::time::timeout(Duration::from_secs(15), running)
        .await
        .expect("the run stops after a pause")
        .unwrap();
    assert_eq!(t.record().status, DownloadStatus::Paused);
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_run_kills_ytdlps_whole_process_tree() {
    let dir = temp();
    let (t, pids_file) = tree_task(&dir);
    let running = tokio::spawn(t.clone().start());
    let pids = wait_for_pids(&pids_file).await;
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}

/// A download manager whose tasks run the fake yt-dlp in `tree` mode.
fn tree_manager(dir: &TempDir) -> (DownloadManager, PathBuf) {
    let pids_file = dir.path().join("pids.txt");
    let store = Arc::new(JsonStore::<StateFile>::new(
        dir.path().join("state.json"),
        Duration::from_millis(10),
    ));
    let opts = options_with(command(&[format!("--fake-pids={}", pids_file.display())]));
    let mut manager_opts = ManagerOptions::new(
        store,
        Arc::new(|| Settings::defaults(Path::new("/dl"))),
        Arc::new(move |record| {
            Arc::new(YtdlpTask::new(record, opts.clone())) as Arc<dyn TaskHandle>
        }),
    );
    manager_opts.tick = Duration::from_secs(60);
    let manager = DownloadManager::new(manager_opts);
    manager.init().unwrap();
    (manager, pids_file)
}

fn add_tree_download(manager: &DownloadManager, dir: &TempDir) -> DownloadRecord {
    let rec = record("tree", dir.path());
    manager.add(
        NewDownload {
            kind: DownloadKind::Ytdlp,
            url: rec.url,
            page_url: rec.page_url,
            filename: rec.filename,
            dir: rec.dir,
            category: rec.category,
            size: None,
            resumable: false,
            headers: Default::default(),
            ytdlp: rec.ytdlp,
            stream: None,
        },
        Mode::Now,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_running_download_kills_ytdlps_whole_process_tree() {
    let dir = temp();
    let (manager, pids_file) = tree_manager(&dir);
    let rec = add_tree_download(&manager, &dir);
    let pids = wait_for_pids(&pids_file).await;
    tokio::time::timeout(
        Duration::from_secs(15),
        manager.remove(std::slice::from_ref(&rec.id), true),
    )
    .await
    .expect("the removal finishes");
    assert!(manager.get(&rec.id).is_none());
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_kills_ytdlps_whole_process_tree() {
    let dir = temp();
    let (manager, pids_file) = tree_manager(&dir);
    let rec = add_tree_download(&manager, &dir);
    let pids = wait_for_pids(&pids_file).await;
    manager.shutdown().await.unwrap();
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
    assert_eq!(
        manager.get(&rec.id).map(|r| r.status),
        Some(DownloadStatus::Queued),
        "it starts again with the app"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_manager_kills_ytdlps_whole_process_tree() {
    let dir = temp();
    let (manager, pids_file) = tree_manager(&dir);
    add_tree_download(&manager, &dir);
    let pids = wait_for_pids(&pids_file).await;
    drop(manager);
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}
