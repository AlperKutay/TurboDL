//! `AppCore`, the controller behind the window: port of the matching cases of
//! `apps/desktop/test/controller.test.ts`.
//!
//! Translated: "asks for confirmation, then queues with the chosen name and mode", "downloads
//! straight away when confirmation is off", "declines links that cannot be fetched so Chrome keeps
//! the download", "declines an intercepted download whose link only returns a web page, so Chrome
//! keeps it", "reports a busy bridge port and recovers when the port changes", and the
//! confirmation part of "offers a copied download link in the confirmation window, even when
//! confirmation is off" (manual and clipboard sources always confirm). The TS `ui.closed`
//! assertion is not ported: a pending download ends only through `confirm_download` or
//! `cancel_pending`, which its own window calls, so there is no close event.
//!
//! The clipboard cases ("offers a copied download link in the confirmation window, even when
//! confirmation is off", "ignores copied text that is not a listed download link, pages and dead
//! links", "ignores a link TurboDL itself copied, such as 'Copy link' on a finished download",
//! "does not watch the clipboard when switched off") are translated too, at `handle_clipboard_text`
//! level; the polling itself is `tests/clipboard_watch.rs`.
//!
//! The video page cases (the media dialog, the login retry, `describe("own video engine")`) are
//! `tests/media.rs` and, those that run the fake yt-dlp or ffmpeg,
//! `crates/testkit/tests/app_media.rs`. The scheduler (no case in `controller.test.ts`) is
//! `tests/scheduler.rs`.
//!
//! The Instagram cases are `tests/instagram.rs`; the jobs API's (`api.json` at every bind, the
//! handlers, `runJob`) are `tests/api.rs`; `describe("Telegram")` is `tests/telegram.rs`. Skipped
//! (not in this slice: extension install): "copies the extension to Documents".

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use turbodl_app::autostart::LaunchAtLogin;
use turbodl_app::core::{
    AppCore, AppPaths, BridgeStatus, CoreEvent, Events, NoOpener, Opened, Opener, StartError,
    StartOptions,
};
use turbodl_app::pending::DownloadDecision;
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::manager::Mode;
use turbodl_core::model::{
    CaptureSource, Category, DownloadRequest, DownloadResponse, DownloadStatus,
};
use turbodl_core::settings::Settings;
use turbodl_testkit::{FileSpec, TestServer};

/// Records what would have been opened instead of opening Explorer/Finder.
#[derive(Default)]
struct FakeOpener {
    calls: Mutex<Vec<(&'static str, PathBuf)>>,
}

impl FakeOpener {
    fn calls(&self) -> Vec<(&'static str, PathBuf)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Opener for FakeOpener {
    fn open(&self, path: &Path) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(("open", path.to_path_buf()));
        Ok(())
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(("reveal", path.to_path_buf()));
        Ok(())
    }
}

struct Fixture {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
    opener: Arc<FakeOpener>,
}

impl Fixture {
    fn data_dir(&self) -> PathBuf {
        self.root.path().join("user")
    }

    fn dl(&self) -> PathBuf {
        self.root.path().join("dl")
    }

    /// The next event `pick` accepts, within 10 s.
    async fn event<T>(&mut self, mut pick: impl FnMut(CoreEvent) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(event)) => {
                    if let Some(found) = pick(event) {
                        return found;
                    }
                }
                Ok(None) => panic!("events ended"),
                Err(_) => panic!("no matching event within 10 s"),
            }
        }
    }

    async fn pending_opened(&mut self) -> String {
        self.event(|e| match e {
            CoreEvent::PendingOpened(id) => Some(id),
            _ => None,
        })
        .await
    }

    /// Events received so far, without waiting.
    fn drain(&mut self) -> Vec<CoreEvent> {
        let mut out = Vec::new();
        while let Some(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }

    async fn wait_status(&self, id: &str, status: DownloadStatus) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let now = self
                .core
                .snapshot()
                .downloads
                .into_iter()
                .find(|d| d.record.id == id)
                .map(|d| d.record.status);
            if now == Some(status) {
                return;
            }
            assert!(Instant::now() < deadline, "{id} is {now:?}, not {status:?}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

struct Start {
    settings: Value,
    /// `--port`; `Some(0)` (any free port) unless the settings name a port.
    port: Option<u16>,
    save_debounce: Duration,
    quit_wait: Duration,
    launch_at_login: Option<Arc<dyn LaunchAtLogin>>,
}

impl Start {
    fn new(settings: Value) -> Self {
        let port = if settings.get("bridgePort").is_some() {
            None
        } else {
            Some(0)
        };
        Start {
            settings,
            port,
            save_debounce: Duration::from_millis(50),
            quit_wait: StartOptions::default().quit_wait,
            launch_at_login: None,
        }
    }

    async fn run(self) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        self.run_in(root).await
    }

    async fn run_in(self, root: tempfile::TempDir) -> Fixture {
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let mut settings = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        for (k, v) in self.settings.as_object().unwrap() {
            settings[k] = v.clone();
        }
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        let opener = Arc::new(FakeOpener::default());
        let core = AppCore::start(
            AppPaths {
                data_dir: data,
                downloads_dir: root.path().join("Downloads"),
            },
            StartOptions {
                port: self.port,
                version: "0.0.1".to_string(),
                opener: opener.clone(),
                save_debounce: self.save_debounce,
                quit_wait: self.quit_wait,
                launch_at_login: self.launch_at_login,
                documents_dir: Some(root.path().join("Documents")),
                extension_dir: Some(root.path().join("extension-src")),
                ..StartOptions::default()
            },
        )
        .await
        .unwrap_or_else(|err| panic!("start: {err}"));
        let events = core.subscribe();
        Fixture {
            root,
            core,
            events,
            opener,
        }
    }
}

async fn start(settings: Value) -> Fixture {
    Start::new(settings).run().await
}

async fn server_with_zip() -> TestServer {
    let server = TestServer::start().await;
    server.set_file(
        "/files/a.zip",
        FileSpec {
            content_type: Some("application/zip".into()),
            ..FileSpec::new(vec![7u8; 2000])
        },
    );
    server.set_file(
        "/page",
        FileSpec {
            content_type: Some("text/html; charset=utf-8".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    server
}

fn request(url: String, source: CaptureSource) -> DownloadRequest {
    DownloadRequest {
        url,
        referrer: None,
        cookies: None,
        user_agent: None,
        filename: None,
        file_size: None,
        mime: None,
        source,
        cookie_jar: None,
    }
}

fn decision(filename: &str, dir: &Path, mode: Mode) -> DownloadDecision {
    DownloadDecision {
        filename: filename.to_string(),
        dir: dir.to_string_lossy().into_owned(),
        mode,
    }
}

fn path_of(dir: &Path) -> String {
    dir.to_string_lossy().into_owned()
}

async fn ping(port: u16) -> Option<u16> {
    let res = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}/v1/ping"))
        .header("Origin", EXTENSION_ORIGIN)
        .send()
        .await
        .ok()?;
    Some(res.status().as_u16())
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_for_confirmation_then_queues_with_the_chosen_name_and_mode() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    let res = f
        .core
        .handle_download_request(DownloadRequest {
            cookies: Some("s=1".into()),
            referrer: Some("https://site.example/".into()),
            ..request(server.url("/files/a.zip"), CaptureSource::Intercept)
        })
        .await;
    assert_eq!(res, DownloadResponse::accepted());
    let id = f.pending_opened().await;
    let pending = f.core.get_pending(&id).expect("pending");
    assert_eq!(pending.pending_id, id);
    assert_eq!(pending.source, CaptureSource::Intercept);
    assert_eq!(pending.item.filename, "a.zip");
    assert_eq!(pending.item.category, Category::Archives);
    assert_eq!(pending.item.size, Some(2000));
    assert_eq!(pending.item.dir, path_of(&f.dl().join("Archives")));
    assert_eq!(pending.item.headers.len(), 2);
    assert_eq!(pending.item.headers["Cookie"], "s=1");
    assert_eq!(pending.item.headers["Referer"], "https://site.example/");
    assert!(f.core.snapshot().downloads.is_empty(), "nothing added yet");

    let x = f.root.path().join("x");
    assert_eq!(
        f.core
            .confirm_download(&id, decision("b.zip", &x, Mode::Later)),
        Ok(())
    );
    let downloads = f.core.snapshot().downloads;
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].record.filename, "b.zip");
    assert_eq!(downloads[0].record.status, DownloadStatus::Scheduled);
    assert_eq!(downloads[0].record.dir, path_of(&x));
    assert!(f.core.get_pending(&id).is_none());
    // the same confirmation can't add it twice
    assert_eq!(
        f.core
            .confirm_download(&id, decision("b.zip", &x, Mode::Later)),
        Err("This download no longer exists.".to_string())
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn confirm_now_downloads_into_the_chosen_folder_with_the_categorys_name() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    f.core
        .handle_download_request(request(
            server.url("/files/a.zip"),
            CaptureSource::Intercept,
        ))
        .await;
    let id = f.pending_opened().await;
    // a blank folder keeps the proposed one; a name with no category keeps the item's category
    f.core
        .confirm_download(
            &id,
            DownloadDecision {
                filename: "renamed".into(),
                dir: "   ".into(),
                mode: Mode::Now,
            },
        )
        .unwrap();
    let record = f.core.snapshot().downloads[0].record.clone();
    assert_eq!(record.category, Category::Archives);
    assert_eq!(record.dir, path_of(&f.dl().join("Archives")));
    f.wait_status(&record.id, DownloadStatus::Completed).await;
    assert_eq!(
        std::fs::read(f.dl().join("Archives").join("renamed"))
            .unwrap()
            .len(),
        2000
    );

    // a name that says another category wins
    f.core
        .handle_download_request(request(
            server.url("/files/a.zip"),
            CaptureSource::Intercept,
        ))
        .await;
    let id = f.pending_opened().await;
    let y = f.root.path().join("y");
    f.core
        .confirm_download(&id, decision("clip.mp4", &y, Mode::Later))
        .unwrap();
    let clip = f
        .core
        .snapshot()
        .downloads
        .into_iter()
        .find(|d| d.record.filename == "clip.mp4")
        .unwrap();
    assert_eq!(clip.record.category, Category::Video);
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_straight_away_when_confirmation_is_off() {
    let server = server_with_zip().await;
    let mut f = start(json!({ "confirmBeforeDownload": false })).await;
    let res = f
        .core
        .handle_download_request(request(
            server.url("/files/a.zip"),
            CaptureSource::Intercept,
        ))
        .await;
    assert_eq!(res, DownloadResponse::accepted());
    let id = f.core.snapshot().downloads[0].record.id.clone();
    // the UI hears of the completion
    let done = f
        .event(|e| match e {
            CoreEvent::Completed(view) => Some(view),
            _ => None,
        })
        .await;
    assert_eq!(done.record.id, id);
    assert!(done.record.headers.is_empty(), "a view carries no headers");
    assert_eq!(
        std::fs::read(f.dl().join("Archives").join("a.zip"))
            .unwrap()
            .len(),
        2000
    );
    assert!(
        !f.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::PendingOpened(_))),
        "no confirmation window"
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_and_clipboard_links_always_ask_even_when_confirmation_is_off() {
    let server = server_with_zip().await;
    let mut f = start(json!({ "confirmBeforeDownload": false })).await;
    for source in [CaptureSource::Manual, CaptureSource::Clipboard] {
        let res = f
            .core
            .handle_download_request(request(server.url("/files/a.zip"), source))
            .await;
        assert_eq!(res, DownloadResponse::accepted());
        let id = f.pending_opened().await;
        assert_eq!(f.core.get_pending(&id).unwrap().source, source);
    }
    assert!(f.core.snapshot().downloads.is_empty());
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_drops_the_pending_download() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let id = f.pending_opened().await;
    f.core.cancel_pending(&id);
    assert!(f.core.get_pending(&id).is_none());
    assert_eq!(
        f.core
            .confirm_download(&id, decision("a.zip", &f.root.path().join("x"), Mode::Now)),
        Err("This download no longer exists.".to_string())
    );
    assert!(f.core.snapshot().downloads.is_empty());
    // cancelling twice is harmless
    f.core.cancel_pending(&id);
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn declines_links_that_cannot_be_fetched_so_chrome_keeps_the_download() {
    let server = server_with_zip().await;
    let f = start(json!({})).await;
    let res = f
        .core
        .handle_download_request(request(server.url("/nope.zip"), CaptureSource::Intercept))
        .await;
    let DownloadResponse::Rejected { reason } = res else {
        panic!("accepted a 404");
    };
    assert!(reason.contains("404"), "{reason}");
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn declines_an_intercepted_download_whose_link_only_returns_a_web_page() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    let res = f
        .core
        .handle_download_request(request(server.url("/page"), CaptureSource::Intercept))
        .await;
    assert_eq!(
        res,
        DownloadResponse::rejected("This address returns a web page instead of a file.")
    );
    assert!(
        !f.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::PendingOpened(_))),
        "no confirmation window"
    );
    assert!(f.core.snapshot().downloads.is_empty());
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn add_url_checks_the_address_and_always_asks() {
    let server = server_with_zip().await;
    let mut f = start(json!({ "confirmBeforeDownload": false })).await;
    let invalid = Err("Enter a valid http(s) address.".to_string());
    assert_eq!(f.core.add_url("ftp://host/a.zip".into()).await, invalid);
    assert_eq!(f.core.add_url("   ".into()).await, invalid);
    assert_eq!(f.core.add_url("example.com/a.zip".into()).await, invalid);
    // a refused link answers why
    let err = f.core.add_url(server.url("/nope.zip")).await.unwrap_err();
    assert!(err.contains("404"), "{err}");
    // trimmed, any case of the scheme
    let url = server.url("/files/a.zip").replacen("http://", "HTTP://", 1);
    assert_eq!(f.core.add_url(format!("  {url}\n")).await, Ok(()));
    let id = f.pending_opened().await;
    let pending = f.core.get_pending(&id).unwrap();
    assert_eq!(pending.source, CaptureSource::Manual);
    assert_eq!(pending.item.url, url);
    assert!(f.core.snapshot().downloads.is_empty());
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refresh_url_points_a_stopped_download_at_a_new_link() {
    let server = server_with_zip().await;
    server.set_file("/files/b.zip", FileSpec::new(vec![1u8; 500]));
    let mut f = start(json!({})).await;
    let invalid = Err("Enter a valid http(s) address.".to_string());
    let cannot = Err("This download's link cannot be changed right now.".to_string());
    assert_eq!(f.core.refresh_url("missing", &server.url("/x")), cannot);

    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let pending = f.pending_opened().await;
    f.core
        .confirm_download(&pending, decision("a.zip", &f.dl(), Mode::Later))
        .unwrap();
    let id = f.core.snapshot().downloads[0].record.id.clone();
    assert_eq!(f.core.refresh_url(&id, "not a link"), invalid);
    let fresh = server.url("/files/b.zip");
    assert_eq!(f.core.refresh_url(&id, &format!(" {fresh} ")), Ok(()));
    f.wait_status(&id, DownloadStatus::Completed).await;
    let record = f.core.snapshot().downloads[0].record.clone();
    assert_eq!(record.url, fresh);
    assert_eq!(std::fs::read(f.dl().join("a.zip")).unwrap().len(), 500);
    // a finished download keeps its link
    assert_eq!(f.core.refresh_url(&id, &fresh), cannot);
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn knows_links_that_wait_for_confirmation_or_are_unfinished() {
    let server = server_with_zip().await;
    server.set_file("/files/b.zip", FileSpec::new(vec![1u8; 500]));
    let mut f = start(json!({})).await;
    let a = server.url("/files/a.zip");
    let b = server.url("/files/b.zip");
    assert!(!f.core.is_known_url(&a));
    f.core.add_url(a.clone()).await.unwrap();
    let pending = f.pending_opened().await;
    assert!(f.core.is_known_url(&a), "waiting for confirmation");
    f.core
        .confirm_download(&pending, decision("a.zip", &f.dl(), Mode::Later))
        .unwrap();
    assert!(f.core.is_known_url(&a), "scheduled");

    f.core.add_url(b.clone()).await.unwrap();
    let pending = f.pending_opened().await;
    f.core
        .confirm_download(&pending, decision("b.zip", &f.dl(), Mode::Now))
        .unwrap();
    let id = f
        .core
        .snapshot()
        .downloads
        .into_iter()
        .find(|d| d.record.url == b)
        .unwrap()
        .record
        .id;
    f.wait_status(&id, DownloadStatus::Completed).await;
    assert!(
        !f.core.is_known_url(&b),
        "a completed download may come again"
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_a_busy_bridge_port_and_recovers_when_the_port_changes() {
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = blocker.local_addr().unwrap().port();
    let mut f = start(json!({ "bridgePort": busy })).await;
    assert_eq!(
        f.core.snapshot().bridge,
        BridgeStatus {
            ok: false,
            port: busy,
            error: Some(format!(
                "Port {busy} is used by another program. Choose another port in Settings."
            )),
        }
    );
    let next = free_port();
    let settings = f.core.update_settings(json!({ "bridgePort": next })).await;
    assert_eq!(settings.bridge_port, next);
    let ok = BridgeStatus {
        ok: true,
        port: next,
        error: None,
    };
    assert_eq!(f.core.snapshot().bridge, ok);
    assert_eq!(ping(next).await, Some(200));
    let events = f.drain();
    assert!(events.contains(&CoreEvent::Bridge(ok)), "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CoreEvent::Settings(s) if s.bridge_port == next)),
        "{events:?}"
    );

    // and back onto a busy port: the old one is let go, the banner comes back
    f.core.update_settings(json!({ "bridgePort": busy })).await;
    assert!(!f.core.snapshot().bridge.ok);
    assert_eq!(ping(next).await, None, "the old port is closed");
    drop(blocker);
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_change_rebinds_the_bridge() {
    let mut f = start(json!({ "bridgePort": free_port() })).await;
    let first = f.core.snapshot().bridge.port;
    assert_eq!(ping(first).await, Some(200));
    let next = free_port();
    f.core.update_settings(json!({ "bridgePort": next })).await;
    assert_eq!(ping(next).await, Some(200));
    assert_eq!(ping(first).await, None);
    // other changes leave the bridge alone
    f.drain();
    f.core
        .update_settings(json!({ "notifyOnComplete": false }))
        .await;
    assert!(
        !f.drain().iter().any(|e| matches!(e, CoreEvent::Bridge(_))),
        "no rebind"
    );
    assert_eq!(ping(next).await, Some(200));
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_saved_normalized_and_max_concurrent_takes_effect_at_once() {
    let server = TestServer::start().await;
    for name in ["/one.bin", "/two.bin"] {
        server.set_file(
            name,
            FileSpec {
                throttle_bytes_per_sec: Some(20_000),
                ..FileSpec::new(vec![3u8; 2_000_000])
            },
        );
    }
    let f = start(json!({ "confirmBeforeDownload": false, "maxConcurrent": 1 })).await;
    for name in ["/one.bin", "/two.bin"] {
        f.core
            .handle_download_request(request(server.url(name), CaptureSource::Intercept))
            .await;
    }
    let ids: Vec<String> = f
        .core
        .snapshot()
        .downloads
        .iter()
        .map(|d| d.record.id.clone())
        .collect();
    f.wait_status(&ids[0], DownloadStatus::Downloading).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        f.core.snapshot().downloads[1].record.status,
        DownloadStatus::Queued,
        "one at a time"
    );

    // an out-of-range value is normalized, the rest of the patch applies
    let settings = f
        .core
        .update_settings(json!({ "maxConcurrent": 2, "maxConnections": 999 }))
        .await;
    assert_eq!(settings.max_concurrent, 2);
    assert_eq!(settings.max_connections, 16);
    f.wait_status(&ids[1], DownloadStatus::Downloading).await;
    assert_eq!(f.core.snapshot().settings, settings);

    // settings.json holds the whole normalized settings
    let file = f.data_dir().join("settings.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let saved = loop {
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        if saved["maxConcurrent"] == 2 || Instant::now() > deadline {
            break saved;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(saved, serde_json::to_value(&settings).unwrap());
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_base_dir_applies_to_new_downloads_only() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let before = f.pending_opened().await;
    let other = f.root.path().join("other");
    f.core
        .update_settings(json!({ "baseDir": path_of(&other) }))
        .await;
    // the open confirmation keeps the folder it showed
    assert_eq!(
        f.core.get_pending(&before).unwrap().item.dir,
        path_of(&f.dl().join("Archives"))
    );
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let after = f.pending_opened().await;
    assert_eq!(
        f.core.get_pending(&after).unwrap().item.dir,
        path_of(&other.join("Archives"))
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn open_file_and_show_in_folder_like_the_electron_app() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    assert_eq!(f.core.open_file("missing").await, Ok(Opened::Nothing));
    assert_eq!(f.core.show_in_folder("missing").await, Ok(Opened::Nothing));

    // an unfinished download: no file to open; its folder opens once it exists
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let pending = f.pending_opened().await;
    let later_dir = f.root.path().join("later");
    f.core
        .confirm_download(&pending, decision("a.zip", &later_dir, Mode::Later))
        .unwrap();
    let later = f.core.snapshot().downloads[0].record.id.clone();
    assert_eq!(f.core.open_file(&later).await, Ok(Opened::Nothing));
    assert_eq!(f.core.show_in_folder(&later).await, Ok(Opened::Nothing));
    std::fs::create_dir_all(&later_dir).unwrap();
    assert_eq!(f.core.show_in_folder(&later).await, Ok(Opened::Folder));

    // a finished one: open the file, select it in its folder
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let pending = f.pending_opened().await;
    f.core
        .confirm_download(&pending, decision("done.zip", &f.dl(), Mode::Now))
        .unwrap();
    let done = f
        .core
        .snapshot()
        .downloads
        .into_iter()
        .find(|d| d.record.filename == "done.zip")
        .unwrap()
        .record
        .id;
    f.wait_status(&done, DownloadStatus::Completed).await;
    let file = f.dl().join("done.zip");
    assert_eq!(f.core.open_file(&done).await, Ok(Opened::File));
    assert_eq!(f.core.show_in_folder(&done).await, Ok(Opened::File));

    // moved or deleted: nothing to open, its folder instead of the file
    std::fs::remove_file(&file).unwrap();
    assert_eq!(f.core.open_file(&done).await, Ok(Opened::Nothing));
    assert_eq!(f.core.show_in_folder(&done).await, Ok(Opened::Folder));

    assert_eq!(
        f.opener.calls(),
        vec![
            ("open", later_dir.clone()),
            ("open", file.clone()),
            ("reveal", file.clone()),
            ("open", f.dl()),
        ]
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

/// A server that answers each request only once `release` gets a message.
fn slow_server() -> (String, mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/slow.zip",
        listener.local_addr().unwrap().port()
    );
    let (release, wait) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        if wait.recv().is_err() {
            return;
        }
        let _ = stream.write_all(
            b"HTTP/1.1 206 Partial Content\r\nContent-Type: application/zip\r\n\
              Content-Range: bytes 0-0/2000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx",
        );
    });
    (url, release)
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_do_not_block_the_caller() {
    let server = TestServer::start().await;
    server.set_file(
        "/big.bin",
        FileSpec {
            throttle_bytes_per_sec: Some(50_000),
            ..FileSpec::new(vec![5u8; 2_000_000])
        },
    );
    let mut f = start(json!({})).await;
    f.core.add_url(server.url("/big.bin")).await.unwrap();
    let pending = f.pending_opened().await;
    let dir = f.dl();

    let (slow_url, release) = slow_server();
    let core = f.core.clone();
    // the UI thread: no tokio runtime on it
    let ui = std::thread::spawn(move || {
        let started = Instant::now();
        let mut reply = core.spawn(move |c| async move { c.add_url(slow_url).await });
        let spawned = started.elapsed();
        // plain commands neither block nor panic without a runtime; each one runs after the
        // previous save was written, so each schedules a save of its own
        let mut slowest = Duration::ZERO;
        let mut timed = |command: &dyn Fn()| {
            let started = Instant::now();
            command();
            slowest = slowest.max(started.elapsed());
            std::thread::sleep(Duration::from_millis(150));
        };
        timed(&|| {
            core.confirm_download(&pending, decision("big.bin", &dir, Mode::Now))
                .unwrap()
        });
        let id = core.snapshot().downloads[0].record.id.clone();
        timed(&|| core.stop_all());
        timed(&|| core.start_all());
        timed(&|| core.pause(vec![id.clone()]));
        timed(&|| core.resume(vec![id.clone()]));
        let early = reply.try_take();
        release.send(()).unwrap();
        (spawned, slowest, early, reply.wait())
    });
    let (spawned, slowest, early, result) = tokio::task::spawn_blocking(move || ui.join().unwrap())
        .await
        .unwrap();
    // generous for busy CI runners: a blocking spawn could only return after the server answers,
    // which it does once `spawn` returned (or after the 15 s probe timeout)
    assert!(spawned < Duration::from_secs(2), "spawn took {spawned:?}");
    assert!(
        slowest < Duration::from_secs(2),
        "a command took {slowest:?}"
    );
    assert_eq!(early, None, "the probe was still waiting on the server");
    assert_eq!(result, Some(Ok(())));
    let pending = f.pending_opened().await;
    assert_eq!(
        f.core.get_pending(&pending).unwrap().item.filename,
        "slow.zip"
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn quit_flushes_state() {
    let server = server_with_zip().await;
    let root = tempfile::tempdir().unwrap();
    let mut start = Start::new(json!({}));
    // nothing is written by the timer during this test: only the shutdown's flush
    start.save_debounce = Duration::from_secs(600);
    let mut f = start.run_in(root).await;
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let pending = f.pending_opened().await;
    f.core
        .confirm_download(&pending, decision("a.zip", &f.dl(), Mode::Later))
        .unwrap();
    f.core.update_settings(json!({ "maxConcurrent": 7 })).await;
    let port = f.core.snapshot().bridge.port;
    assert_eq!(ping(port).await, Some(200));
    let state = f.data_dir().join("state.json");
    assert!(!state.exists(), "not written before the quit");

    f.core.shutdown().await.unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(saved["downloads"][0]["filename"], "a.zip");
    assert_eq!(saved["downloads"][0]["status"], "scheduled");
    let settings: Value =
        serde_json::from_slice(&std::fs::read(f.data_dir().join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["maxConcurrent"], 7);
    assert_eq!(ping(port).await, None, "the bridge is closed");

    // the data folder is free again for the next start, which finds the download
    let Fixture { root, core, .. } = f;
    let again = Start::new(json!({})).run_in(root).await;
    assert_eq!(again.core.snapshot().downloads.len(), 1);
    again.core.shutdown().await.unwrap();
    drop(core);
    server.close().await;
}

/// A signal that ends the process (SIGTERM, a closed console) asks to quit as the scheduler's after-all quit does:
/// the quit request completes and the waker runs, so a window hidden in the tray quits too.
#[tokio::test(flavor = "multi_thread")]
async fn a_quit_request_reaches_the_window_and_a_headless_run() {
    let f = start(json!({})).await;
    let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    f.core.set_waker({
        let woken = woken.clone();
        move || {
            woken.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let quit = f.core.quit_request();
    assert!(!f.core.quit_requested());
    f.core.request_quit();
    tokio::time::timeout(Duration::from_secs(10), quit)
        .await
        .expect("no quit request");
    assert!(f.core.quit_requested());
    assert!(woken.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    // twice is the same
    f.core.request_quit();
    assert!(f.core.quit_requested());
    f.core.shutdown().await.unwrap();
}

/// A first start (no settings.json) takes core's defaults as the Electron app does: downloads in
/// `<Downloads>/TurboDL`, the clipboard watched.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_takes_the_electron_apps_defaults() {
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("Downloads");
    let core = AppCore::start(
        AppPaths {
            data_dir: root.path().join("user"),
            downloads_dir: downloads.clone(),
        },
        StartOptions {
            port: Some(0),
            opener: Arc::new(NoOpener),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    let settings = core.snapshot().settings;
    assert_eq!(settings, Settings::defaults(&downloads));
    assert_eq!(
        settings.base_dir,
        downloads.join("TurboDL").to_string_lossy()
    );
    assert!(settings.watch_clipboard);
    core.shutdown().await.unwrap();
}

/// A run that isn't the installed app (a debug build or a test run: `main` sets `isolated`) never
/// shares the installed app's download folder or answers its copied links: a first start
/// downloads into `<Downloads>/TurboDL-dev` and leaves the clipboard alone.
#[tokio::test(flavor = "multi_thread")]
async fn an_isolated_first_start_keeps_off_the_installed_apps_folder_and_clipboard() {
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("Downloads");
    let core = AppCore::start(
        AppPaths {
            data_dir: root.path().join("user"),
            downloads_dir: downloads.clone(),
        },
        StartOptions {
            port: Some(0),
            isolated: true,
            opener: Arc::new(NoOpener),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    let settings = core.snapshot().settings;
    assert_eq!(
        settings.base_dir,
        downloads.join("TurboDL-dev").to_string_lossy()
    );
    assert!(!settings.watch_clipboard);
    // everything else is the Electron app's
    assert_eq!(
        Settings {
            base_dir: Settings::defaults(&downloads).base_dir,
            watch_clipboard: true,
            ..settings
        },
        Settings::defaults(&downloads)
    );
    assert!(
        !StartOptions::default().isolated,
        "the library default is Electron's"
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn one_core_per_data_folder() {
    let f = start(json!({})).await;
    let second = AppCore::start(
        AppPaths {
            data_dir: f.data_dir(),
            downloads_dir: f.root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            opener: Arc::new(NoOpener),
            ..StartOptions::default()
        },
    )
    .await;
    let Err(err) = second else {
        panic!("a second core started");
    };
    assert!(matches!(err, StartError::AlreadyRunning), "{err}");
    assert_eq!(
        err.to_string(),
        "TurboDL is already running with this data folder."
    );
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_snapshot_carries_the_version_and_the_bound_port() {
    let f = start(json!({})).await;
    let snapshot = f.core.snapshot();
    assert_eq!(snapshot.version, "0.0.1");
    assert!(snapshot.bridge.ok);
    assert_ne!(snapshot.bridge.port, 0);
    assert_eq!(ping(snapshot.bridge.port).await, Some(200));
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_before_anyone_listens_waits_in_the_snapshot() {
    let server = server_with_zip().await;
    let f = start(json!({})).await;
    let first = f
        .core
        .handle_download_request(request(
            server.url("/files/a.zip"),
            CaptureSource::Intercept,
        ))
        .await;
    assert_eq!(first, DownloadResponse::accepted());
    f.core
        .handle_download_request(request(server.url("/files/a.zip"), CaptureSource::Manual))
        .await;
    // a window that opens now missed both PendingOpened events: the snapshot lists them
    let mut late = f.core.subscribe();
    let pending = f.core.snapshot().pending;
    assert_eq!(pending.len(), 2);
    assert_eq!(
        f.core.get_pending(&pending[0]).unwrap().source,
        CaptureSource::Intercept,
        "oldest first"
    );
    assert_eq!(late.try_recv(), None);
    f.core.cancel_pending(&pending[0]);
    assert_eq!(f.core.snapshot().pending, vec![pending[1].clone()]);
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_fell_behind_gets_one_resync() {
    let f = start(json!({})).await;
    let mut behind = f.core.subscribe();
    // more events than the channel keeps, none of them received
    for i in 0..1500u32 {
        f.core
            .update_settings(json!({ "maxConnections": 1 + i % 16 }))
            .await;
    }
    let Some(CoreEvent::Resync(snapshot)) = behind.try_recv() else {
        panic!("no resync");
    };
    assert_eq!(snapshot.settings, f.core.snapshot().settings);
    assert_eq!(behind.try_recv(), None, "the stale backlog is dropped");
    // and it goes on as usual
    f.core.update_settings(json!({ "maxConcurrent": 5 })).await;
    assert!(matches!(
        behind.try_recv(),
        Some(CoreEvent::Settings(s)) if s.max_concurrent == 5
    ));
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_happens_after_shutdown() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let pending = f.pending_opened().await;
    let before = f.core.snapshot().settings;
    f.core.shutdown().await.unwrap();
    let saved = std::fs::read(f.data_dir().join("settings.json")).unwrap();

    // no rebind once the data folder is let go, no save
    let port = free_port();
    let after = f.core.update_settings(json!({ "bridgePort": port })).await;
    assert_eq!(after, before);
    assert_eq!(ping(port).await, None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        std::fs::read(f.data_dir().join("settings.json")).unwrap(),
        saved
    );

    let quitting = "TurboDL is quitting.".to_string();
    assert_eq!(
        f.core.add_url(server.url("/files/a.zip")).await,
        Err(quitting.clone())
    );
    assert_eq!(
        f.core
            .handle_download_request(request(
                server.url("/files/a.zip"),
                CaptureSource::Intercept
            ))
            .await,
        DownloadResponse::rejected(quitting)
    );
    assert_eq!(
        f.core
            .confirm_download(&pending, decision("a.zip", &f.dl(), Mode::Now)),
        Err("This download no longer exists.".to_string())
    );
    f.core.start_all();
    f.core.stop_all();
    assert!(f.core.snapshot().downloads.is_empty());
    assert_eq!(
        f.core.shutdown().await.ok(),
        Some(()),
        "a second quit is harmless"
    );
    server.close().await;
}

/// Review Focus 1 meets quit: a delete the window started just before it closed still happens,
/// so the download neither comes back at the next start nor leaves its file behind.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_finishes_a_delete_the_window_started() {
    let server = server_with_zip().await;
    let mut f = start(json!({})).await;
    f.core.add_url(server.url("/files/a.zip")).await.unwrap();
    let pending = f.pending_opened().await;
    f.core
        .confirm_download(&pending, decision("a.zip", &f.dl(), Mode::Later))
        .unwrap();
    let id = f.core.snapshot().downloads[0].record.id.clone();
    std::fs::create_dir_all(f.dl()).unwrap();
    let temp = f.dl().join("a.zip.turbodl");
    std::fs::write(&temp, b"part").unwrap();

    let mut reply = f
        .core
        .spawn(move |c| async move { c.remove(vec![id], true).await });
    f.core.shutdown().await.unwrap();

    assert_eq!(reply.try_take(), Some(()), "the delete finished first");
    assert!(!temp.exists(), "its file is gone");
    let saved: Value =
        serde_json::from_slice(&std::fs::read(f.data_dir().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["downloads"], json!([]));
    server.close().await;
}

/// A link still being checked doesn't hold the quit: it is called off and answers that TurboDL
/// is quitting.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_calls_off_a_link_check() {
    let f = start(json!({})).await;
    let (slow_url, _release) = slow_server();
    let mut reply = f
        .core
        .spawn(move |c| async move { c.add_url(slow_url).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    f.core.shutdown().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "quit took {:?}",
        started.elapsed()
    );
    assert_eq!(
        reply.try_take(),
        Some(Err("TurboDL is quitting.".to_string()))
    );
}

/// A command that never ends holds the quit no longer than `quit_wait`, and nothing new starts
/// once the quit began.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_waits_for_commands_only_so_long() {
    let mut start = Start::new(json!({}));
    start.quit_wait = Duration::from_millis(300);
    let f = start.run().await;
    let mut stuck = f
        .core
        .spawn(|_| async { std::future::pending::<()>().await });
    let mut quick = f.core.spawn(|_| async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        7
    });
    let started = Instant::now();
    f.core.shutdown().await.unwrap();
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(250) && took < Duration::from_secs(2),
        "quit took {took:?}"
    );
    assert_eq!(quick.try_take(), Some(7));
    assert_eq!(stuck.try_take(), None);
    let mut late = f.core.spawn(|_| async { 1 });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(late.try_take(), None);
}

/// Records what launch at login was set to instead of touching the system.
#[derive(Default)]
struct FakeLogin {
    calls: Mutex<Vec<bool>>,
    refresh_at_start: bool,
    fail: bool,
}

impl FakeLogin {
    fn calls(&self) -> Vec<bool> {
        self.calls.lock().unwrap().clone()
    }
}

impl LaunchAtLogin for FakeLogin {
    fn apply(&self, enabled: bool) -> std::io::Result<()> {
        self.calls.lock().unwrap().push(enabled);
        if self.fail {
            return Err(std::io::Error::other("denied"));
        }
        Ok(())
    }

    fn refresh_at_start(&self) -> bool {
        self.refresh_at_start
    }
}

/// TS `updateSettings`: `setLaunchAtLogin` runs when `launchAtLogin` changed, and only then.
#[tokio::test(flavor = "multi_thread")]
async fn launch_at_login_follows_the_setting_when_it_changes() {
    let login = Arc::new(FakeLogin::default());
    let mut start = Start::new(json!({}));
    start.launch_at_login = Some(login.clone());
    let f = start.run().await;
    // Windows and macOS: nothing at start
    assert_eq!(login.calls(), Vec::<bool>::new());
    f.core
        .update_settings(json!({ "notifyOnComplete": false }))
        .await;
    assert_eq!(login.calls(), Vec::<bool>::new());
    let s = f
        .core
        .update_settings(json!({ "launchAtLogin": true }))
        .await;
    assert!(s.launch_at_login);
    assert_eq!(login.calls(), [true]);
    f.core
        .update_settings(json!({ "launchAtLogin": true }))
        .await;
    assert_eq!(login.calls(), [true]);
    f.core
        .update_settings(json!({ "launchAtLogin": false }))
        .await;
    assert_eq!(login.calls(), [true, false]);
    f.core.shutdown().await.unwrap();
    f.core
        .update_settings(json!({ "launchAtLogin": true }))
        .await;
    assert_eq!(login.calls(), [true, false]);
}

/// A failure is logged, as TS warns: the setting is still changed and saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_launch_at_login_still_saves_the_setting() {
    let login = Arc::new(FakeLogin {
        fail: true,
        ..FakeLogin::default()
    });
    let mut start = Start::new(json!({}));
    start.launch_at_login = Some(login.clone());
    let f = start.run().await;
    let s = f
        .core
        .update_settings(json!({ "launchAtLogin": true }))
        .await;
    assert!(s.launch_at_login);
    assert_eq!(login.calls(), [true]);
    f.core.shutdown().await.unwrap();
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(f.data_dir().join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["launchAtLogin"], true);
}

/// TS `index.ts` on Linux: the entry is written again at every start (a moved AppImage).
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_refreshed_at_start_follows_the_saved_setting() {
    for enabled in [true, false] {
        let login = Arc::new(FakeLogin {
            refresh_at_start: true,
            ..FakeLogin::default()
        });
        let mut start = Start::new(json!({ "launchAtLogin": enabled }));
        start.launch_at_login = Some(login.clone());
        let f = start.run().await;
        assert_eq!(login.calls(), [enabled]);
        f.core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn offers_a_copied_download_link_in_the_confirmation_window_even_when_confirmation_is_off() {
    let server = server_with_zip().await;
    let mut f = start(json!({ "confirmBeforeDownload": false, "watchClipboard": true })).await;
    let url = server.url("/files/a.zip");
    f.core.handle_clipboard_text(&format!("  {url} ")).await;
    let id = f.pending_opened().await;
    let pending = f.core.get_pending(&id).unwrap();
    assert_eq!(pending.source, CaptureSource::Clipboard);
    assert_eq!(pending.item.filename, "a.zip");
    // waiting for confirmation: not offered a second time (the Telegram bot's first status comes in its own time
    // after the start)
    f.core.handle_clipboard_text(&url).await;
    let told = f.drain();
    assert!(
        told.iter().all(|e| matches!(e, CoreEvent::Telegram(_))),
        "{told:?}"
    );
    f.core
        .confirm_download(
            &id,
            decision("a.zip", &f.root.path().join("x"), Mode::Later),
        )
        .unwrap();
    // in the list and not completed: still not offered again
    f.core.handle_clipboard_text(&url).await;
    assert!(
        !f.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::PendingOpened(_)))
    );
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ignores_copied_text_that_is_not_a_listed_download_link_pages_and_dead_links() {
    let server = server_with_zip().await;
    server.set_file(
        "/fake.zip",
        FileSpec {
            content_type: Some("text/html".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    let mut f = start(json!({})).await;
    for text in [
        "merhaba".to_string(),
        server.url("/page"),
        server.url("/fake.zip"),
        server.url("/nope.zip"),
    ] {
        f.core.handle_clipboard_text(&text).await;
    }
    assert!(
        !f.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::PendingOpened(_)))
    );
    assert!(f.core.snapshot().pending.is_empty());
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ignores_a_link_turbodl_itself_copied_until_something_else_was_copied() {
    let server = server_with_zip().await;
    let mut f = start(json!({ "watchClipboard": true })).await;
    let own = server.url("/files/a.zip");
    f.core.note_own_clipboard_text(&own);
    f.core.handle_clipboard_text(&own).await;
    assert!(f.core.snapshot().pending.is_empty());
    // once something else was copied, the same link copied from a browser counts again
    f.core.handle_clipboard_text("merhaba").await;
    f.core.handle_clipboard_text(&own).await;
    f.pending_opened().await;
    f.core.shutdown().await.unwrap();
    server.close().await;
}

/// An extension folder as the build leaves it: a manifest, a nested folder and a script.
fn make_extension(dir: &Path) {
    std::fs::create_dir_all(dir.join("icons")).unwrap();
    std::fs::write(dir.join("manifest.json"), r#"{"name":"TurboDL"}"#).unwrap();
    std::fs::write(dir.join("background.js"), "console.log(1)").unwrap();
    std::fs::write(dir.join("icons/16.png"), [1u8, 2, 3]).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn install_extension_copies_the_folder_into_documents_and_opens_it() {
    let f = start(json!({})).await;
    make_extension(&f.root.path().join("extension-src"));
    let target = f.root.path().join("Documents/TurboDL Extension");
    // an older install, with a file the new one doesn't have
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("stale.js"), "old").unwrap();

    let installed = f.core.install_extension().await.unwrap();

    assert_eq!(installed, target);
    assert!(!target.join("stale.js").exists(), "replaced, not merged");
    assert_eq!(
        std::fs::read_to_string(target.join("manifest.json")).unwrap(),
        r#"{"name":"TurboDL"}"#
    );
    assert_eq!(
        std::fs::read_to_string(target.join("background.js")).unwrap(),
        "console.log(1)"
    );
    assert_eq!(
        std::fs::read(target.join("icons/16.png")).unwrap(),
        [1u8, 2, 3]
    );
    assert_eq!(f.opener.calls(), vec![("open", target)]);
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn install_extension_without_a_manifest_says_to_build_it_and_touches_nothing() {
    let f = start(json!({})).await;
    // the source folder is there but holds no manifest
    std::fs::create_dir_all(f.root.path().join("extension-src")).unwrap();
    let target = f.root.path().join("Documents/TurboDL Extension");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "x").unwrap();

    let err = f.core.install_extension().await.unwrap_err();

    assert_eq!(
        err,
        "Extension files not found. Build the extension first with `pnpm build`."
    );
    assert!(target.join("keep.txt").exists(), "the old install stays");
    assert!(f.opener.calls().is_empty());
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn open_releases_page_opens_the_address() {
    let f = start(json!({})).await;
    f.core.open_releases_page().await.unwrap();
    assert_eq!(
        f.opener.calls(),
        vec![(
            "open",
            PathBuf::from("https://github.com/AlperKutay/TurboDL/releases/latest")
        )]
    );
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn does_not_watch_the_clipboard_when_switched_off() {
    let server = server_with_zip().await;
    let f = start(json!({ "watchClipboard": false })).await;
    f.core
        .handle_clipboard_text(&server.url("/files/a.zip"))
        .await;
    assert!(f.core.snapshot().pending.is_empty());
    f.core.shutdown().await.unwrap();
    server.close().await;
}
