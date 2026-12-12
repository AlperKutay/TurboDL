//! `AppCore`'s video pages with the fake yt-dlp and the fake ffmpeg: port of the media cases of
//! `apps/desktop/test/controller.test.ts` that run them ("lists qualities without the browser
//! session when the video does not need it", "uses the browser session only when the video asks
//! for a login, and keeps it for the download", "explains what to do when a video needs a login
//! and no browser session came with it", "says so when even the browser session cannot open the
//! video", "does not use the browser session for other failures", and from `describe("own video
//! engine")` "downloads a page's chosen quality with TurboDL's engine and yt-dlp only for the
//! addresses" and the download half of "lists the qualities of a captured HLS item and downloads
//! the chosen one itself"), plus: the cookie file of the login retry is gone afterwards, and a
//! probe running yt-dlp is called off by the quit with yt-dlp's tree, a window closed during the
//! probe gets no login retry, and a stream download stopped by the quit goes on with the next
//! start without fetching its finished fragments again. They live here because
//! `CARGO_BIN_EXE_*` only exists for this crate's integration tests; the other media cases are
//! in `crates/app/tests/media.rs`.
//!
//! The app's tools folder holds placeholder yt-dlp and Deno files, so nothing is downloaded from
//! GitHub; `StartOptions::ytdlp_command` runs the fake instead of the placeholder.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_core::media::tools::ToolPaths;
use turbodl_core::media::ytdlp_process::{ToolCommand, YtdlpCommand};
use turbodl_core::model::{
    BrowserCookie, DecisionMode, DownloadKind, DownloadStatus, FormatsResult, MediaChoice,
    MediaDecision, MediaFormatOption, MediaItem, MediaKind, MediaRequest,
};
use turbodl_testkit::process::wait_until_gone;
use turbodl_testkit::{FileSpec, TestServer};

const YTDLP: &str = env!("CARGO_BIN_EXE_fake-ytdlp");
const FFMPEG: &str = env!("CARGO_BIN_EXE_fake-ffmpeg");

struct Fixture {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
}

impl Fixture {
    async fn start() -> Self {
        Self::start_in(tempfile::tempdir().unwrap(), json!({})).await
    }

    /// A core on `root`'s data folder (a second one finds the first one's state.json), with
    /// `settings` over the test's `baseDir`.
    async fn start_in(root: tempfile::TempDir, settings: Value) -> Self {
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let mut all = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        all.as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        std::fs::write(data.join("settings.json"), all.to_string()).unwrap();
        // tools already there (unusable placeholders, fresh so no update runs): nothing is
        // downloaded from GitHub
        let exe = if cfg!(windows) { ".exe" } else { "" };
        let tools = data.join("tools");
        std::fs::create_dir_all(tools.join("deno")).unwrap();
        std::fs::write(tools.join(format!("yt-dlp{exe}")), b"").unwrap();
        std::fs::write(tools.join("deno").join(format!("deno{exe}")), b"").unwrap();
        let log = root.path().join("ytdlp-runs.log");
        let pids = root.path().join("ytdlp-pids.txt");
        let gate = root.path().join("ytdlp-gate");
        let command: YtdlpCommand = Arc::new(move |_paths: &ToolPaths| ToolCommand {
            file: PathBuf::from(YTDLP),
            args: vec![
                format!("--fake-log={}", log.display()),
                format!("--fake-pids={}", pids.display()),
                format!("--fake-gate={}", gate.display()),
            ],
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
                quit_wait: Duration::from_secs(5),
                ytdlp_command: Some(command),
                ffmpeg_path: Some(PathBuf::from(FFMPEG)),
                ..StartOptions::default()
            },
        )
        .await
        .unwrap();
        let events = core.subscribe();
        Fixture { root, core, events }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// yt-dlp's arguments, one list per run so far.
    fn runs(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.root.path().join("ytdlp-runs.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    async fn media(&mut self, req: MediaRequest) -> String {
        self.core.handle_media_request(req).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(CoreEvent::PendingOpened(id))) => return id,
                Ok(Some(_)) => {}
                _ => panic!("no confirmation"),
            }
        }
    }

    /// Quits the core and gives its folder back for the next one.
    async fn quit(self) -> tempfile::TempDir {
        self.core.shutdown().await.unwrap();
        self.root
    }

    /// The download's record as state.json has it once the core has quit.
    async fn quit_and_read_state(self) -> Vec<Value> {
        self.core.shutdown().await.unwrap();
        let state: Value = serde_json::from_slice(
            &std::fs::read(self.root.path().join("user").join("state.json")).unwrap(),
        )
        .unwrap();
        state["downloads"].as_array().unwrap().clone()
    }

    async fn wait_completed(&self) -> turbodl_core::model::DownloadRecord {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let record = self.core.snapshot().downloads[0].record.clone();
            if record.status == DownloadStatus::Completed {
                return record;
            }
            assert!(
                record.status != DownloadStatus::Error && Instant::now() < deadline,
                "{:?}: {:?}",
                record.status,
                record.error
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn page(page_url: &str, jar: Option<Vec<BrowserCookie>>) -> MediaRequest {
    MediaRequest {
        page_url: page_url.into(),
        title: String::new(),
        items: Vec::new(),
        cookies: None,
        cookie_jar: jar,
        referrer: None,
        user_agent: None,
    }
}

fn login_jar(value: &str) -> Vec<BrowserCookie> {
    vec![BrowserCookie {
        domain: "video.example".into(),
        host_only: true,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: "session".into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }]
}

fn decision(dir: &Path, mode: DecisionMode) -> MediaDecision {
    MediaDecision {
        dir: dir.to_string_lossy().into_owned(),
        mode,
    }
}

fn h720() -> MediaFormatOption {
    MediaFormatOption {
        id: "h720".into(),
        label: "720p".into(),
        format_selector: "x".into(),
        audio_only: false,
        height: None,
    }
}

/// The value after `--cookies` in a run's arguments.
fn cookie_file(run: &[String]) -> Option<&str> {
    run.iter()
        .position(|a| a == "--cookies")
        .and_then(|i| run.get(i + 1))
        .map(String::as_str)
}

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

#[tokio::test(flavor = "multi_thread")]
async fn lists_qualities_without_the_browser_session_when_the_video_does_not_need_it() {
    let mut f = Fixture::start().await;
    let id = f
        .media(page("https://video.example/w", Some(login_jar("ok"))))
        .await;
    let result = f.core.probe_media_formats(&id).await;
    let FormatsResult::Ok {
        title, used_login, ..
    } = &result
    else {
        panic!("{result:?}");
    };
    assert_eq!((title.as_str(), *used_login), ("Info", false));
    let runs = f.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(cookie_file(&runs[0]), None, "no session for yt-dlp");
    f.core
        .confirm_media(
            &id,
            MediaChoice::Format { option: h720() },
            decision(&f.dir("v"), DecisionMode::Later),
        )
        .await
        .unwrap();
    let records = f.quit_and_read_state().await;
    assert!(
        records[0]["stream"]["origin"].get("cookies").is_none(),
        "{}",
        records[0]
    );
    assert_eq!(records[0]["filename"], "Info.mp4");
}

#[tokio::test(flavor = "multi_thread")]
async fn uses_the_browser_session_only_when_the_video_asks_for_a_login_and_keeps_it_for_the_download()
 {
    let mut f = Fixture::start().await;
    let id = f
        .media(page("https://video.example/login", Some(login_jar("ok"))))
        .await;
    let result = f.core.probe_media_formats(&id).await;
    let FormatsResult::Ok {
        title,
        used_login,
        options,
    } = result
    else {
        panic!("{result:?}");
    };
    assert_eq!((title.as_str(), used_login), ("Info", true));
    assert!(f.core.get_pending_media(&id).unwrap().use_login);
    // the first run has no session; only the retry after the login answer gets it, through a
    // temporary cookie file that is gone afterwards
    let runs = f.runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(cookie_file(&runs[0]), None);
    let file = cookie_file(&runs[1]).expect("the retry gets the session");
    assert!(!Path::new(file).exists(), "{file} is left behind");
    assert!(runs.iter().flatten().all(|a| !a.contains("session")));
    f.core
        .confirm_media(
            &id,
            MediaChoice::Format {
                option: options[0].clone(),
            },
            decision(&f.dir("v"), DecisionMode::Later),
        )
        .await
        .unwrap();
    let view = f.core.snapshot().downloads[0].record.clone();
    assert!(view.stream.is_none());
    let records = f.quit_and_read_state().await;
    let origin = &records[0]["stream"]["origin"];
    assert_eq!(origin["type"], "ytdlp");
    assert_eq!(
        origin["cookies"],
        serde_json::to_value(login_jar("ok")).unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn explains_what_to_do_when_a_video_needs_a_login_and_no_browser_session_came_with_it() {
    let mut f = Fixture::start().await;
    let id = f.media(page("https://video.example/login", None)).await;
    let FormatsResult::Err { error } = f.core.probe_media_formats(&id).await else {
        panic!("probed");
    };
    assert!(error.contains("in your browser while signed in"), "{error}");
    assert_eq!(f.runs().len(), 1, "no retry without a session");
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn says_so_when_even_the_browser_session_cannot_open_the_video() {
    let mut f = Fixture::start().await;
    let id = f
        .media(page(
            "https://video.example/login",
            Some(login_jar("expired")),
        ))
        .await;
    let FormatsResult::Err { error } = f.core.probe_media_formats(&id).await else {
        panic!("probed");
    };
    assert!(
        error.contains("with your browser session either"),
        "{error}"
    );
    let runs = f.runs();
    assert_eq!(runs.len(), 2);
    assert!(!Path::new(cookie_file(&runs[1]).unwrap()).exists());
    assert!(!f.core.get_pending_media(&id).unwrap().use_login);
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_window_closed_during_the_probe_gets_no_login_retry() {
    let mut f = Fixture::start().await;
    let id = f
        .media(page(
            "https://video.example/login-gated",
            Some(login_jar("ok")),
        ))
        .await;
    let probe_id = id.clone();
    let mut reply = f
        .core
        .spawn(move |core| async move { core.probe_media_formats(&probe_id).await });
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.runs().is_empty() {
        assert!(Instant::now() < deadline, "yt-dlp didn't start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // the window closes while the first run waits, then that run says a login is needed
    f.core.cancel_pending(&id);
    std::fs::write(f.root.path().join("ytdlp-gate"), b"").unwrap();
    let result = loop {
        if let Some(result) = reply.try_take() {
            break result;
        }
        assert!(Instant::now() < deadline, "the probe didn't end");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        result,
        FormatsResult::Err {
            error: "This request no longer exists.".into()
        }
    );
    let runs = f.runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs.iter().all(|run| cookie_file(run).is_none()));
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn does_not_use_the_browser_session_for_other_failures() {
    let mut f = Fixture::start().await;
    let id = f
        .media(page("https://video.example/error", Some(login_jar("ok"))))
        .await;
    assert_eq!(
        f.core.probe_media_formats(&id).await,
        FormatsResult::Err {
            error: "[generic] Unsupported URL: https://video.example/error".into()
        }
    );
    let runs = f.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(cookie_file(&runs[0]), None);
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_quit_calls_off_a_probe_and_kills_ytdlps_tree() {
    let mut f = Fixture::start().await;
    let id = f.media(page("https://video.example/tree", None)).await;
    let mut reply = f
        .core
        .spawn(move |core| async move { core.probe_media_formats(&id).await });
    let pids_file = f.root.path().join("ytdlp-pids.txt");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pids_file.exists() {
        assert!(Instant::now() < deadline, "yt-dlp didn't start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pids: Vec<u32> = std::fs::read_to_string(&pids_file)
        .unwrap()
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    let started = Instant::now();
    f.core.shutdown().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the quit waited"
    );
    assert_eq!(
        reply.try_take(),
        Some(FormatsResult::Err {
            error: "TurboDL is quitting.".into()
        })
    );
    assert!(
        wait_until_gone(&pids, Duration::from_secs(5)),
        "yt-dlp's tree outlived the quit"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_a_pages_chosen_quality_with_turbodls_engine_and_ytdlp_only_for_the_addresses() {
    let server = TestServer::start().await;
    let video = random_bytes(300 * 1024, 1);
    let audio = random_bytes(100 * 1024, 2);
    server.set_file("/yt/v.mp4", FileSpec::new(video.clone()));
    server.set_file("/yt/a.m4a", FileSpec::new(audio.clone()));
    let info = json!({
        "title": "Local Video",
        "formats": [{ "height": 240, "vcodec": "avc1" }],
        "requested_formats": [
            { "format_id": "v1", "protocol": "https", "url": server.url("/yt/v.mp4"), "ext": "mp4",
              "vcodec": "avc1", "acodec": "none", "filesize": video.len(),
              "downloader_options": { "http_chunk_size": 16384 } },
            { "format_id": "a1", "protocol": "https", "url": server.url("/yt/a.m4a"), "ext": "m4a",
              "vcodec": "none", "acodec": "mp4a", "filesize": audio.len() }
        ]
    });
    server.set_file(
        "/yt/page.info.json",
        FileSpec::new(info.to_string().into_bytes()),
    );
    let mut f = Fixture::start().await;
    let id = f.media(page(&server.url("/yt/page"), None)).await;
    let result = f.core.probe_media_formats(&id).await;
    let FormatsResult::Ok { title, options, .. } = result else {
        panic!("{result:?}");
    };
    assert_eq!(title, "Local Video");
    f.core
        .confirm_media(
            &id,
            MediaChoice::Format {
                option: options[0].clone(),
            },
            decision(&f.dir("v"), DecisionMode::Now),
        )
        .await
        .unwrap();
    let record = f.wait_completed().await;
    assert_eq!(record.kind, DownloadKind::Stream);
    assert_eq!(record.filename, "Local Video.mp4");
    assert!(f.dir("v").join("Local Video.mp4").is_file());
    let ranged = server
        .requests()
        .iter()
        .filter(|r| r.path == "/yt/v.mp4")
        .filter(|r| r.range.as_deref().is_some_and(|r| r != "bytes=0-0"))
        .count();
    assert!(ranged > 1, "requests of 16 KiB: {ranged}");
    f.core.shutdown().await.unwrap();
    server.close().await;
}

/// The page's cookies (the request's `cookies`) are for the page itself: yt-dlp never gets them,
/// not when it lists qualities, not in the login retry, not when a download resolves its
/// addresses, and not when it downloads a captured stream itself.
#[tokio::test(flavor = "multi_thread")]
async fn the_pages_cookies_never_reach_ytdlp() {
    let server = TestServer::start().await;
    let video = random_bytes(64 * 1024, 3);
    server.set_file("/yt/v.mp4", FileSpec::new(video.clone()));
    let info = json!({
        "title": "Local Video",
        "formats": [{ "height": 240, "vcodec": "avc1" }],
        "requested_formats": [
            { "format_id": "v1", "protocol": "https", "url": server.url("/yt/v.mp4"), "ext": "mp4",
              "vcodec": "avc1", "acodec": "mp4a", "filesize": video.len() }
        ]
    });
    server.set_file(
        "/yt/page.info.json",
        FileSpec::new(info.to_string().into_bytes()),
    );
    let mut f = Fixture::start().await;
    let with_cookies = |req: MediaRequest| MediaRequest {
        cookies: Some("page=1".into()),
        ..req
    };

    // the login retry
    let id = f
        .media(with_cookies(page(
            "https://video.example/login",
            Some(login_jar("ok")),
        )))
        .await;
    assert!(matches!(
        f.core.probe_media_formats(&id).await,
        FormatsResult::Ok {
            used_login: true,
            ..
        }
    ));
    f.core.cancel_pending(&id);

    // the qualities, then the download resolving its addresses
    let id = f
        .media(with_cookies(page(&server.url("/yt/page"), None)))
        .await;
    let FormatsResult::Ok { options, .. } = f.core.probe_media_formats(&id).await else {
        panic!("no qualities");
    };
    f.core
        .confirm_media(
            &id,
            MediaChoice::Format {
                option: options[0].clone(),
            },
            decision(&f.dir("v"), DecisionMode::Now),
        )
        .await
        .unwrap();
    f.wait_completed().await;

    // a captured stream without a quality, downloaded by yt-dlp
    let id = f
        .media(with_cookies(MediaRequest {
            title: "Captured".into(),
            items: vec![MediaItem {
                url: "https://video.example/stream.m3u8".into(),
                kind: MediaKind::Hls,
                content_type: None,
                size: None,
                cookies: None,
            }],
            ..page("https://video.example/w", None)
        }))
        .await;
    f.core
        .confirm_media(
            &id,
            MediaChoice::Item {
                index: 0,
                option: None,
            },
            decision(&f.dir("c"), DecisionMode::Later),
        )
        .await
        .unwrap();
    let captured = f
        .core
        .snapshot()
        .downloads
        .into_iter()
        .find(|d| d.record.filename == "Captured.mp4")
        .unwrap()
        .record
        .id;
    f.core.resume(vec![captured.clone()]);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let snapshot = f.core.snapshot();
        let record = &snapshot
            .downloads
            .iter()
            .find(|d| d.record.id == captured)
            .unwrap()
            .record;
        if record.status == DownloadStatus::Completed {
            break;
        }
        assert!(
            record.status != DownloadStatus::Error && Instant::now() < deadline,
            "{:?}: {:?}",
            record.status,
            record.error
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let runs = f.runs();
    // login (2), qualities, the download's addresses, the captured stream
    assert!(runs.len() >= 5, "{runs:?}");
    for arg in runs.iter().flatten() {
        assert!(!arg.contains("page=1"), "the page's cookies in {runs:?}");
        assert!(
            !arg.to_ascii_lowercase().starts_with("cookie:"),
            "a Cookie header in {runs:?}"
        );
    }
    let last = runs.last().unwrap();
    assert_eq!(
        last.last().map(String::as_str),
        Some("https://video.example/stream.m3u8")
    );
    assert_eq!(cookie_file(last), None, "no cookies came with the item");
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_the_chosen_quality_of_a_captured_hls_item_itself() {
    let server = TestServer::start().await;
    let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
    for i in 0..3 {
        server.set_file(
            &format!("/live/av/seg{i}.ts"),
            FileSpec {
                content_type: Some("video/mp2t".into()),
                ..FileSpec::new(random_bytes(20 * 1024, 10 + i))
            },
        );
        playlist.push_str(&format!("#EXTINF:0.5,\nseg{i}.ts\n"));
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    server.set_file("/live/av/index.m3u8", FileSpec::new(playlist.into_bytes()));
    server.set_file(
        "/live/master.m3u8",
        FileSpec::new(
            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=320x240\nav/index.m3u8\n"
                .to_vec(),
        ),
    );
    let mut f = Fixture::start().await;
    let id = f
        .media(MediaRequest {
            title: "Stream".into(),
            items: vec![MediaItem {
                url: server.url("/live/master.m3u8"),
                kind: MediaKind::Hls,
                content_type: None,
                size: None,
                cookies: Some("c=1".into()),
            }],
            ..page("https://video.example/w", None)
        })
        .await;
    let result = f.core.probe_stream(&id, 0).await;
    let FormatsResult::Ok { options, .. } = result else {
        panic!("{result:?}");
    };
    f.core
        .confirm_media(
            &id,
            MediaChoice::Item {
                index: 0,
                option: Some(options[0].clone()),
            },
            decision(&f.dir("v"), DecisionMode::Now),
        )
        .await
        .unwrap();
    let record = f.wait_completed().await;
    assert_eq!(record.filename, "Stream.mp4");
    assert!(f.runs().is_empty(), "no yt-dlp for a captured stream");
    let url = server.url("/live/master.m3u8");
    let records = f.quit_and_read_state().await;
    // a finished stream keeps its origin
    assert_eq!(
        records[0]["stream"]["origin"],
        json!({ "type": "hls", "url": url, "variant": "320x240@700000" })
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_download_stopped_by_the_quit_goes_on_with_the_next_start() {
    const SEGMENTS: usize = 6;
    const SIZE: usize = 64 * 1024;
    let server = TestServer::start().await;
    let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
    let mut segments = Vec::new();
    for i in 0..SEGMENTS {
        let data = random_bytes(SIZE, 40 + i as u64);
        server.set_file(
            &format!("/resume/av/seg{i}.ts"),
            FileSpec {
                content_type: Some("video/mp2t".into()),
                // half a second each, one at a time
                throttle_bytes_per_sec: Some(2 * SIZE as u64),
                ..FileSpec::new(data.clone())
            },
        );
        playlist.push_str(&format!("#EXTINF:0.5,\nseg{i}.ts\n"));
        segments.push(data);
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    server.set_file(
        "/resume/av/index.m3u8",
        FileSpec::new(playlist.into_bytes()),
    );
    server.set_file(
        "/resume/master.m3u8",
        FileSpec::new(
            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=320x240\nav/index.m3u8\n"
                .to_vec(),
        ),
    );
    let settings = json!({ "maxConnections": 1 });
    let mut f = Fixture::start_in(tempfile::tempdir().unwrap(), settings.clone()).await;
    let id = f
        .media(MediaRequest {
            title: "Resumed".into(),
            items: vec![MediaItem {
                url: server.url("/resume/master.m3u8"),
                kind: MediaKind::Hls,
                content_type: None,
                size: None,
                cookies: None,
            }],
            ..page("https://video.example/w", None)
        })
        .await;
    let FormatsResult::Ok { options, .. } = f.core.probe_stream(&id, 0).await else {
        panic!("no qualities");
    };
    let dir = f.dir("v");
    f.core
        .confirm_media(
            &id,
            MediaChoice::Item {
                index: 0,
                option: Some(options[0].clone()),
            },
            decision(&dir, DecisionMode::Now),
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while f.core.snapshot().downloads[0].record.received < 2 * SIZE as u64 {
        assert!(Instant::now() < deadline, "no fragments arrived");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // the quit stops it mid-way: saved as queued with the finished fragments
    let root = f.quit().await;
    let state: Value =
        serde_json::from_slice(&std::fs::read(root.path().join("user/state.json")).unwrap())
            .unwrap();
    let saved = &state["downloads"][0];
    assert_eq!(saved["status"], "queued", "{saved}");
    let kept = saved["stream"]["tracks"][0]["frag"]["done"]
        .as_u64()
        .unwrap();
    assert!((2..SEGMENTS as u64).contains(&kept), "{saved}");

    // the next start goes on from there
    let f = Fixture::start_in(root, settings).await;
    let record = f.wait_completed().await;
    assert_eq!(record.filename, "Resumed.mp4");
    for i in 0..kept {
        let hits = server
            .requests()
            .iter()
            .filter(|r| r.path == format!("/resume/av/seg{i}.ts"))
            .count();
        assert_eq!(hits, 1, "seg{i} fetched again");
    }
    let join = turbodl_testkit::fake_ffmpeg::read_join(&dir.join("Resumed.mp4"))
        .expect("a file the fake ffmpeg wrote");
    assert_eq!(join.inputs.len(), 1);
    assert_eq!(join.inputs[0].data, segments.concat());
    f.core.shutdown().await.unwrap();
    server.close().await;
}
