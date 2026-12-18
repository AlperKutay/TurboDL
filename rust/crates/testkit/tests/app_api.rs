//! The app's web jobs that ask yt-dlp (TS `runJob`'s `mediaInfo`: the tools made ready, then `yt-dlp -J`), through
//! the jobs API with the token from `api.json`, on the fake yt-dlp. They live here because `CARGO_BIN_EXE_fake-ytdlp`
//! only exists for this crate's tests; the other API cases are `crates/app/tests/api.rs`.
//!
//! The app's tools folder holds placeholder yt-dlp and Deno files, so nothing is downloaded from GitHub;
//! `StartOptions::ytdlp_command` runs the fake instead of the placeholder.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartOptions};
use turbodl_core::jobs::model::{JobKind, JobReason, JobState};
use turbodl_core::media::tools::ToolPaths;
use turbodl_core::media::ytdlp_process::{ToolCommand, YtdlpCommand};
use turbodl_core::model::DownloadKind;
use turbodl_testkit::{FileSpec, TestServer};

const YTDLP: &str = env!("CARGO_BIN_EXE_fake-ytdlp");

struct Fixture {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
}

impl Fixture {
    async fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let settings = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        // tools already there (unusable placeholders, fresh so no update runs): nothing is downloaded from GitHub
        let exe = if cfg!(windows) { ".exe" } else { "" };
        let tools = data.join("tools");
        std::fs::create_dir_all(tools.join("deno")).unwrap();
        std::fs::write(tools.join(format!("yt-dlp{exe}")), b"").unwrap();
        std::fs::write(tools.join("deno").join(format!("deno{exe}")), b"").unwrap();
        let log = root.path().join("ytdlp-runs.log");
        let command: YtdlpCommand = Arc::new(move |_paths: &ToolPaths| ToolCommand {
            file: PathBuf::from(YTDLP),
            args: vec![format!("--fake-log={}", log.display())],
        });
        let core = AppCore::start(
            AppPaths {
                data_dir: data,
                downloads_dir: root.path().join("Downloads"),
            },
            StartOptions {
                port: Some(0),
                opener: Arc::new(NoOpener),
                save_debounce: Duration::from_millis(50),
                ytdlp_command: Some(command),
                documents_dir: Some(root.path().join("Documents")),
                extension_dir: Some(root.path().join("extension-src")),
                ..StartOptions::default()
            },
        )
        .await
        .unwrap();
        Fixture { root, core }
    }

    fn ytdlp_runs(&self) -> usize {
        std::fs::read_to_string(self.root.path().join("ytdlp-runs.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// `POST /v1/jobs` with the token `api.json` holds: the job's id.
    async fn create(&self, body: Value) -> String {
        let api: Value = serde_json::from_str(
            &std::fs::read_to_string(self.root.path().join("user").join("api.json")).unwrap(),
        )
        .unwrap();
        let res = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{}/v1/jobs", api["port"]))
            .header(
                "Authorization",
                format!("Bearer {}", api["token"].as_str().unwrap()),
            )
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 201);
        let body: Value = serde_json::from_str(&res.text().await.unwrap()).unwrap();
        body["job"]["id"].as_str().unwrap().to_string()
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

fn page(server: &TestServer, path: &str) {
    server.set_file(
        path,
        FileSpec {
            content_type: Some("text/html; charset=utf-8".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn turns_a_page_into_a_stream_download_through_the_apps_yt_dlp() {
    let server = TestServer::start().await;
    page(&server, "/yt/page");
    let info = r#"{"title":"Local Video","formats":[{"height":1080,"vcodec":"avc1"},{"height":720,"vcodec":"avc1"}]}"#;
    server.set_file("/yt/page.info.json", FileSpec::new(info.as_bytes()));
    let f = Fixture::start().await;
    let out = f.root.path().join("v");
    let id = f
        .create(json!({ "url": server.url("/yt/page"), "dir": out.to_string_lossy() }))
        .await;
    until("its download", || f.core.snapshot().downloads.len() == 1).await;
    let download = f.core.snapshot().downloads.remove(0).record;
    assert_eq!(
        (download.kind, download.filename.as_str()),
        (DownloadKind::Stream, "Local Video.mp4")
    );
    assert_eq!(download.dir, out.to_string_lossy());
    assert_eq!(f.core.job(&id).unwrap().kind, JobKind::Media);
    // the app's yt-dlp read the page first (the download's own start asks it again for the addresses)
    let first: Vec<String> = serde_json::from_str(
        std::fs::read_to_string(f.root.path().join("ytdlp-runs.log"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert!(first.iter().any(|a| a == "-J"), "{first:?}");
    assert_eq!(first.last(), Some(&server.url("/yt/page")));
    f.core.cancel_job(&id);
    until("cancelled", || {
        f.core
            .job(&id)
            .is_some_and(|job| job.state == JobState::Cancelled)
    })
    .await;
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_unsupported_with_yt_dlps_message_for_a_page_it_cant_read() {
    let server = TestServer::start().await;
    page(&server, "/error");
    let f = Fixture::start().await;
    let id = f.create(json!({ "url": server.url("/error") })).await;
    until("its end", || {
        f.core
            .job(&id)
            .is_some_and(|job| job.state == JobState::Failed)
    })
    .await;
    let job = f.core.job(&id).unwrap();
    assert_eq!(job.reason, Some(JobReason::Unsupported));
    assert!(
        job.error.as_deref().unwrap().contains("Unsupported URL"),
        "{job:?}"
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

/// yt-dlp still reading a page when the app quits is called off with it (a deliberate deviation: the TS waited for
/// it): the job ends stopped by the app, saying so, long before yt-dlp would have.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_read_by_yt_dlp_is_called_off_by_the_quit() {
    let server = TestServer::start().await;
    page(&server, "/sleep");
    let f = Fixture::start().await;
    let id = f.create(json!({ "url": server.url("/sleep") })).await;
    until("yt-dlp runs", || f.ytdlp_runs() == 1).await;
    let started = std::time::Instant::now();
    f.core.shutdown().await.unwrap();
    until("its end", || {
        f.core
            .job(&id)
            .is_some_and(|job| job.state == JobState::Cancelled)
    })
    .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    let job = f.core.job(&id).unwrap();
    assert_eq!(
        (job.reason, job.error.as_deref()),
        (Some(JobReason::Stopped), Some("TurboDL is quitting."))
    );
    server.close().await;
}
