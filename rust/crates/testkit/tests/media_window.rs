//! The "Download video" window (`MediaWindow.tsx`) run headless: the main window against a real
//! `AppCore` whose yt-dlp is the fake one, egui frames with injected input, widgets found through
//! their accessibility nodes (as `crates/app/tests/window_flows.rs` does). Covers a page's
//! qualities with the "used login" note, a captured HLS item's qualities and "Get qualities",
//! errors as they came with "Try again", a slow probe that never holds a frame, and the routing
//! of pending ids by kind. They live here because `CARGO_BIN_EXE_fake-ytdlp` exists only for this
//! crate's tests.
//!
//! A plain `egui::Context` embeds deferred viewports, so the window shows inside the main one.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::App;
use eframe::egui::{
    self, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, pos2,
};
use serde_json::json;
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartOptions};
use turbodl_app::ui::MainWindow;
use turbodl_app::ui::media_window::{
    GET_QUALITIES, ITEMS_HEADING, QUALITY_HEADING, READING_QUALITIES, TRY_AGAIN, USED_LOGIN,
};
use turbodl_core::media::tools::ToolPaths;
use turbodl_core::media::ytdlp_process::{ToolCommand, YtdlpCommand};
use turbodl_core::model::{
    BrowserCookie, DownloadKind, DownloadStatus, MediaItem, MediaKind, MediaRequest,
};
use turbodl_testkit::{FileSpec, TestServer};

const YTDLP: &str = env!("CARGO_BIN_EXE_fake-ytdlp");
const DETAILS: &str = "File download details";
const MASTER: &[u8] =
    b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=320x240\nav/index.m3u8\n";
const QUALITY_240: &str = "240p · 0.7 Mbps";

struct Shell {
    rt: tokio::runtime::Runtime,
    root: tempfile::TempDir,
    server: Option<TestServer>,
    core: Arc<AppCore>,
    window: MainWindow,
    frame: eframe::Frame,
    ctx: egui::Context,
    time: f64,
}

impl Shell {
    fn start() -> Shell {
        Shell::start_with(|_, _, _| {})
    }

    /// `setup` runs on the core and the server before the window opens.
    fn start_with(
        setup: impl FnOnce(&tokio::runtime::Runtime, &Arc<AppCore>, &TestServer),
    ) -> Shell {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let settings = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        // placeholder tools, fresh: nothing is downloaded from GitHub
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
        let server = rt.block_on(async {
            let server = TestServer::start().await;
            server.set_file("/live/master.m3u8", FileSpec::new(MASTER.to_vec()));
            server.set_file(
                "/files/a.zip",
                FileSpec {
                    content_type: Some("application/zip".into()),
                    ..FileSpec::new(vec![7u8; 2000])
                },
            );
            server
        });
        let core = rt
            .block_on(AppCore::start(
                AppPaths {
                    data_dir: data,
                    downloads_dir: root.path().join("Downloads"),
                },
                StartOptions {
                    port: Some(0),
                    save_debounce: Duration::from_millis(50),
                    opener: Arc::new(NoOpener),
                    ytdlp_command: Some(command),
                    ..StartOptions::default()
                },
            ))
            .unwrap();
        setup(&rt, &core, &server);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let window = MainWindow::new(
            &cc,
            core.clone(),
            false,
            Arc::new(|| None),
            turbodl_app::ui::fonts::bundled(),
        );
        Shell {
            rt,
            root,
            server: Some(server),
            core,
            window,
            frame: eframe::Frame::_new_kittest(),
            ctx,
            time: 0.0,
        }
    }

    fn url(&self, path: &str) -> String {
        self.server.as_ref().unwrap().url(path)
    }

    /// yt-dlp's arguments, one list per run so far.
    fn runs(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.root.path().join("ytdlp-runs.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// One frame of a 1120×700 window with these events: the app's logic, then its ui.
    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.time += 0.05;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1120.0, 700.0))),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let (window, frame) = (&mut self.window, &mut self.frame);
        let mut output = self.ctx.run_ui(input, |ui| {
            window.logic(&ui.ctx().clone(), frame);
            window.ui(ui, frame);
        });
        output.textures_delta.clear();
        output
    }

    /// Frames until `done` accepts one (the core answers on its own threads), within 10 s.
    fn until(&mut self, what: &str, mut done: impl FnMut(&FullOutput) -> bool) -> FullOutput {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = self.frame(vec![]);
            if done(&out) {
                return out;
            }
            assert!(
                Instant::now() < deadline,
                "no frame with {what} within 10 s"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn click(&mut self, pos: Pos2) -> FullOutput {
        self.frame(vec![Event::PointerMoved(pos)]);
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)])
    }

    fn click_on(&mut self, out: &FullOutput, text: &str) -> FullOutput {
        self.click(top(out, text).rect.center())
    }

    fn key(&mut self, key: Key) -> FullOutput {
        let event = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![event(true), event(false)])
    }

    fn media(&self, req: MediaRequest) {
        self.rt
            .block_on(self.core.handle_media_request(req))
            .unwrap();
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let core = self.core.clone();
        let server = self.server.take();
        self.rt.block_on(async move {
            core.shutdown().await.unwrap();
            if let Some(server) = server {
                server.close().await;
            }
        });
    }
}

fn page(page_url: &str, title: &str, items: Vec<MediaItem>) -> MediaRequest {
    MediaRequest {
        page_url: page_url.into(),
        title: title.into(),
        items,
        cookies: None,
        cookie_jar: None,
        referrer: None,
        user_agent: None,
    }
}

fn item(url: String, kind: MediaKind, size: Option<u64>) -> MediaItem {
    MediaItem {
        url,
        kind,
        content_type: None,
        size,
        cookies: None,
    }
}

fn login_jar() -> Vec<BrowserCookie> {
    vec![BrowserCookie {
        domain: "video.example".into(),
        host_only: true,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: "session".into(),
        value: "ok".into(),
        http_only: None,
        same_site: None,
    }]
}

struct Node {
    rect: Rect,
    disabled: bool,
    checked: bool,
}

/// The accessibility nodes labelled `text`, top to bottom.
fn nodes(output: &FullOutput, text: &str) -> Vec<Node> {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return Vec::new();
    };
    let mut found: Vec<Node> = update
        .nodes
        .iter()
        .filter(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
        .filter_map(|(_, node)| {
            let b = node.bounds()?;
            Some(Node {
                rect: Rect::from_min_max(
                    pos2(b.x0 as f32, b.y0 as f32),
                    pos2(b.x1 as f32, b.y1 as f32),
                ),
                disabled: node.is_disabled(),
                checked: node.toggled() == Some(egui::accesskit::Toggled::True),
            })
        })
        .collect();
    found.sort_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y));
    // a wrapping label also reports its text as a child node with the same bounds
    found.dedup_by(|a, b| a.rect == b.rect);
    found
}

fn has(output: &FullOutput, text: &str) -> bool {
    !nodes(output, text).is_empty()
}

fn top(output: &FullOutput, text: &str) -> Node {
    nodes(output, text)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no widget {text:?}"))
}

/// The radio button `text` is the chosen one.
fn checked(output: &FullOutput, text: &str) -> bool {
    nodes(output, text).iter().any(|n| n.checked)
}

#[test]
fn a_page_lists_its_qualities_with_the_login_note_and_downloads_the_chosen_one() {
    let mut s = Shell::start();
    s.media(MediaRequest {
        cookie_jar: Some(login_jar()),
        ..page("https://video.example/login", "", Vec::new())
    });
    // no items: the page's qualities are read at once
    let out = s.until("the qualities", |out| has(out, "720p"));
    assert_eq!(nodes(&out, QUALITY_HEADING).len(), 1, "one window");
    assert!(has(&out, "Info"), "yt-dlp's title");
    assert!(has(&out, "https://video.example/login"));
    assert!(has(&out, USED_LOGIN));
    assert!(!has(&out, ITEMS_HEADING));
    assert!(!has(&out, GET_QUALITIES));
    assert!(checked(&out, "720p"), "the best one is chosen");
    assert!(!top(&out, "Download now").disabled);
    assert_eq!(s.runs().len(), 2, "the login retry");

    s.click_on(&out, "Audio only (MP3)");
    let out = s.frame(vec![]);
    assert!(checked(&out, "Audio only (MP3)"));
    assert!(!checked(&out, "720p"));
    s.click_on(&out, "Download later");
    s.until("the window closed", |out| !has(out, QUALITY_HEADING));
    let snapshot = s.core.snapshot();
    assert!(snapshot.pending.is_empty());
    assert_eq!(snapshot.downloads.len(), 1);
    let record = &snapshot.downloads[0].record;
    assert_eq!(record.status, DownloadStatus::Scheduled);
    assert_eq!(record.filename, "Info.mp3");
}

#[test]
fn a_captured_stream_shows_its_qualities_and_the_pages_come_on_request() {
    let mut s = Shell::start();
    let master = s.url("/live/master.m3u8");
    s.media(page(
        "https://video.example/w",
        "Stream",
        vec![
            item(master, MediaKind::Hls, None),
            item(
                "https://cdn.example/clip.mp4".into(),
                MediaKind::File,
                Some(3 * 1024 * 1024),
            ),
        ],
    ));
    let out = s.until("the stream's qualities", |out| has(out, QUALITY_240));
    for text in [
        ITEMS_HEADING,
        "Stream",
        "HLS stream",
        "Video file (mp4)",
        "3.0 MB",
        "cdn.example/clip.mp4",
        GET_QUALITIES,
    ] {
        assert!(has(&out, text), "{text}");
    }
    assert!(checked(&out, "HLS stream"));
    assert!(checked(&out, QUALITY_240), "its best quality");
    assert!(s.runs().is_empty(), "no yt-dlp until asked");

    s.click_on(&out, GET_QUALITIES);
    let out = s.until("the page's qualities", |out| has(out, "720p"));
    assert_eq!(s.runs().len(), 1);
    assert!(has(&out, "Info"), "the title from yt-dlp");
    assert!(!has(&out, USED_LOGIN));
    assert!(checked(&out, QUALITY_240), "the stream stays chosen");
    assert!(!checked(&out, "720p"));

    // another item hides the stream's qualities; back, its best one is chosen again
    s.click_on(&out, "Video file (mp4)");
    let out = s.frame(vec![]);
    assert!(checked(&out, "Video file (mp4)"));
    assert!(!has(&out, QUALITY_240));
    s.click_on(&out, "HLS stream");
    let out = s.frame(vec![]);
    assert!(checked(&out, QUALITY_240));

    s.click_on(&out, "Download later");
    s.until("the window closed", |out| !has(out, QUALITY_HEADING));
    let record = s.core.snapshot().downloads[0].record.clone();
    assert_eq!(record.kind, DownloadKind::Stream);
    assert_eq!(record.status, DownloadStatus::Scheduled);
}

#[test]
fn an_error_shows_as_it_came_and_try_again_asks_again() {
    let mut s = Shell::start();
    s.media(page("https://video.example/error", "", Vec::new()));
    let error = "[generic] Unsupported URL: https://video.example/error";
    let out = s.until("the error", |out| has(out, error));
    assert!(has(&out, TRY_AGAIN));
    assert!(top(&out, "Download now").disabled, "nothing to download");
    assert!(top(&out, "Download later").disabled);
    assert!(!top(&out, "Cancel").disabled);
    assert!(has(&out, "Download video"), "no title at all");

    s.click_on(&out, TRY_AGAIN);
    let log = s.root.path().join("ytdlp-runs.log");
    s.until("a second run", |_| runs_in(&log) == 2);
    s.until("the error again", |out| has(out, error));

    // Escape cancels
    s.key(Key::Escape);
    s.until("the window closed", |out| !has(out, QUALITY_HEADING));
    assert!(s.core.snapshot().pending.is_empty());
}

fn runs_in(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .count()
}

/// A server that answers its one request (with the HLS master playlist) only once `release`
/// gets a message.
fn slow_playlist() -> (String, std::sync::mpsc::Sender<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/slow/master.m3u8",
        listener.local_addr().unwrap().port()
    );
    let (release, wait) = std::sync::mpsc::channel::<()>();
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
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            MASTER.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(MASTER);
    });
    (url, release)
}

/// Every probe runs through `spawn`: while a stream's qualities are read the window keeps drawing.
#[test]
fn a_slow_probe_never_holds_the_window() {
    let mut s = Shell::start();
    let (url, release) = slow_playlist();
    s.media(page(
        "https://video.example/w",
        "Slow",
        vec![item(url, MediaKind::Hls, None)],
    ));
    s.until("the window", |out| has(out, READING_QUALITIES));
    let mut slowest = Duration::ZERO;
    for _ in 0..20 {
        let started = Instant::now();
        let out = s.frame(vec![]);
        slowest = slowest.max(started.elapsed());
        assert!(has(&out, READING_QUALITIES), "still reading");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        slowest < Duration::from_millis(500),
        "a frame took {slowest:?}"
    );
    release.send(()).unwrap();
    let out = s.until("the qualities", |out| has(out, QUALITY_240));
    assert!(!has(&out, READING_QUALITIES));
}

/// Pending ids are routed by kind, from the snapshot as from events, one window each however
/// often they are reported.
#[test]
fn each_confirmation_opens_its_own_kind_of_window_once() {
    let mut s = Shell::start_with(|rt, core, server| {
        // waiting before the window opens: they come with the snapshot
        rt.block_on(core.add_url(server.url("/files/a.zip")))
            .unwrap();
        rt.block_on(core.handle_media_request(page(
            "https://video.example/w",
            "Clip",
            vec![item(server.url("/live/master.m3u8"), MediaKind::Hls, None)],
        )))
        .unwrap();
    });
    let out = s.until("both windows", |out| {
        has(out, DETAILS) && has(out, QUALITY_240)
    });
    assert_eq!(nodes(&out, DETAILS).len(), 1);
    assert_eq!(nodes(&out, QUALITY_HEADING).len(), 1);
    // one more of each kind, reported by events
    let master = s.url("/live/master.m3u8");
    s.media(page(
        "https://video.example/x",
        "Other",
        vec![item(master, MediaKind::Hls, None)],
    ));
    s.rt.block_on(s.core.add_url(s.url("/files/a.zip")))
        .unwrap();
    let out = s.until("four windows", |out| {
        nodes(out, DETAILS).len() == 2 && nodes(out, QUALITY_HEADING).len() == 2
    });
    assert!(has(&out, "Other"));
    for _ in 0..5 {
        let out = s.frame(vec![]);
        assert_eq!(nodes(&out, DETAILS).len(), 2);
        assert_eq!(nodes(&out, QUALITY_HEADING).len(), 2);
    }
    assert_eq!(s.core.snapshot().pending.len(), 4);
}
