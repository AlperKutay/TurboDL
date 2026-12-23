//! The whole main window run headless against a real `AppCore`: egui frames with injected input,
//! widgets found through their accessibility nodes, the core on its own runtime as in the app
//! (the test thread has none, like the UI thread). Covers Add URL (clipboard pre-fill and paste),
//! the confirmation window opening once per pending download, the Delete dialog closing and
//! clearing the selection, a selection that a filter hides but keeps (`MainWindow.tsx`), and
//! Settings saving its draft (`SettingsModal.tsx`) and its Telegram section against the fake Telegram
//! (`TelegramSection.tsx`, e2e "shows the Telegram section in Settings"), closing to the tray, the tray's commands
//! and a hidden start (`windows.ts`, `tray.ts`), and the scheduler: its dialog
//! (`SchedulerModal.tsx`), the countdown (`CountdownOverlay.tsx`) and the after-all quit, with a
//! fake clock and a power runner that only records.
//!
//! A plain `egui::Context` embeds deferred viewports, so the confirmation window shows inside the
//! main one here, titled as its OS window would be.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use eframe::App;
use eframe::egui::{
    self, Event, FullOutput, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2,
    RawInput, Rect, TouchPhase, Vec2, ViewportCommand, ViewportEvent, ViewportId, ViewportInfo,
    pos2,
};
use serde_json::json;
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartOptions, TelegramOptions};
use turbodl_app::instagram::platform::MemoryCrypt;
use turbodl_app::power::{PowerAction, RecordingPowerRunner};
use turbodl_app::ui::{ClipboardReader, MainWindow, WindowCommand, countdown};
use turbodl_core::model::DownloadStatus;
use turbodl_core::settings::AfterAll;
use turbodl_core::telegram::types::TelegramState;
use turbodl_testkit::fake_telegram::{FAKE_BOT_NAME, FAKE_TOKEN, FakeTelegram};
use turbodl_testkit::{FileSpec, TestServer};

struct Shell {
    rt: tokio::runtime::Runtime,
    root: tempfile::TempDir,
    server: Option<TestServer>,
    core: Arc<AppCore>,
    window: MainWindow,
    frame: eframe::Frame,
    ctx: egui::Context,
    time: f64,
    clipboard: Arc<Mutex<Option<String>>>,
    scheduled: Option<Scheduled>,
    /// The Telegram stand-in the bot talks to ([`Shell::start_telegram`]).
    telegram: Option<FakeTelegram>,
}

impl Shell {
    fn start() -> Shell {
        Shell::start_with(false, false)
    }

    /// `hidden`: started with `--hidden`; `tray`: a tray icon came up (a stand-in for it).
    fn start_with(hidden: bool, tray: bool) -> Shell {
        Shell::start_scheduled(hidden, tray, None)
    }

    /// With `scheduler` in settings.json, its clock at 01:59 in `clock` (checked every 30 ms) and
    /// a countdown of `countdown` seconds whose power actions `power` records.
    fn start_scheduled(hidden: bool, tray: bool, scheduler: Option<Scheduled>) -> Shell {
        Shell::start_full(hidden, tray, scheduler, false)
    }

    /// The bot pointed at a fake Telegram of its own (`s.telegram`), its token kept in a plain file.
    fn start_telegram() -> Shell {
        Shell::start_full(false, false, None, true)
    }

    fn start_full(hidden: bool, tray: bool, scheduler: Option<Scheduled>, telegram: bool) -> Shell {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let mut settings = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        let mut options = StartOptions {
            port: Some(0),
            save_debounce: Duration::from_millis(50),
            opener: Arc::new(NoOpener),
            // never the real Documents folder
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            ..StartOptions::default()
        };
        if let Some(s) = &scheduler {
            settings["scheduler"] = s.settings.clone();
            let clock = s.clock.clone();
            options.scheduler_clock = Some(Arc::new(move || *clock.lock().unwrap()));
            options.scheduler_interval = Duration::from_millis(30);
            options.countdown_seconds = Some(s.countdown);
            options.power = s.power.clone();
        }
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        let telegram = telegram.then(|| rt.block_on(FakeTelegram::start()));
        options.telegram = telegram.as_ref().map(|fake| TelegramOptions {
            crypt: Arc::new(MemoryCrypt),
            api_base: fake.url().to_string(),
        });
        let server = rt.block_on(async {
            let server = TestServer::start().await;
            for (path, mime) in [
                ("/files/a.zip", "application/zip"),
                ("/files/b.mp3", "audio/mpeg"),
            ] {
                server.set_file(
                    path,
                    FileSpec {
                        content_type: Some(mime.into()),
                        ..FileSpec::new(vec![7u8; 2000])
                    },
                );
            }
            server
        });
        let core = rt
            .block_on(AppCore::start(
                AppPaths {
                    data_dir: data,
                    downloads_dir: root.path().join("Downloads"),
                },
                options,
            ))
            .unwrap();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let clipboard = Arc::new(Mutex::new(None::<String>));
        let reader: ClipboardReader = {
            let clipboard = clipboard.clone();
            Arc::new(move || clipboard.lock().unwrap().clone())
        };
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut window = MainWindow::new(
            &cc,
            core.clone(),
            hidden,
            reader,
            turbodl_app::ui::fonts::bundled(),
        );
        if tray {
            window.set_tray(Box::new(()));
        }
        Shell {
            rt,
            root,
            server: Some(server),
            core,
            window,
            frame: eframe::Frame::_new_kittest(),
            ctx,
            time: 0.0,
            clipboard,
            scheduled: scheduler,
            telegram,
        }
    }

    fn url(&self, path: &str) -> String {
        self.server.as_ref().unwrap().url(path)
    }

    /// One frame of a 1120×700 window with these events: the app's logic, then its ui.
    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.frame_with(events, false)
    }

    /// A frame where the OS asks the window to close (its close button, Alt+F4) when `close`.
    fn frame_with(&mut self, events: Vec<Event>, close: bool) -> FullOutput {
        self.time += 0.05;
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1120.0, 700.0))),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        if close {
            input
                .viewports
                .entry(ViewportId::ROOT)
                .or_default()
                .events
                .push(ViewportEvent::Close);
        }
        let (window, frame) = (&mut self.window, &mut self.frame);
        let mut output = self.ctx.run_ui(input, |ui| {
            window.logic(&ui.ctx().clone(), frame);
            window.ui(ui, frame);
        });
        output.textures_delta.clear();
        output
    }

    /// A pass that runs only the app's logic, as eframe runs a hidden, minimized or occluded
    /// window (`update_logic_only`), with the OS window in this state.
    fn logic_only(&mut self, root: ViewportInfo) -> Vec<ViewportCommand> {
        self.time += 0.05;
        let mut input = RawInput {
            time: Some(self.time),
            ..Default::default()
        };
        input.viewports.insert(ViewportId::ROOT, root);
        let (window, frame) = (&mut self.window, &mut self.frame);
        let output = self.ctx.run_logic(&input, |ctx| window.logic(ctx, frame));
        output
            .viewport_commands
            .get(&ViewportId::ROOT)
            .cloned()
            .unwrap_or_default()
    }

    /// Frames until `done` accepts one (the core answers on its own threads), within 10 s.
    fn until(
        &mut self,
        what: &str,
        mut done: impl FnMut(&FullOutput, &AppCore) -> bool,
    ) -> FullOutput {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = self.frame(vec![]);
            if done(&out, &self.core) {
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

    /// Adds a download the way the window does, without its windows: a scheduled one.
    fn add_later(&mut self, path: &str) {
        let url = self.url(path);
        let core = self.core.clone();
        self.rt.block_on(async move {
            let mut events = core.subscribe();
            core.add_url(url).await.unwrap();
            let pending = loop {
                if let Some(turbodl_app::core::CoreEvent::PendingOpened(id)) = events.recv().await {
                    break id;
                }
            };
            let item = core.get_pending(&pending).unwrap().item;
            core.confirm_download(
                &pending,
                turbodl_app::pending::DownloadDecision {
                    filename: item.filename,
                    dir: item.dir,
                    mode: turbodl_core::manager::Mode::Later,
                },
            )
            .unwrap();
        });
        // its confirmation window opened and closed in no frame: nothing left to show
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let core = self.core.clone();
        let server = self.server.take();
        let telegram = self.telegram.take();
        self.rt.block_on(async move {
            core.shutdown().await.unwrap();
            if let Some(server) = server {
                server.close().await;
            }
            if let Some(telegram) = telegram {
                telegram.close().await;
            }
        });
        let _ = &self.root;
    }
}

/// The scheduler of a [`Shell::start_scheduled`] core.
struct Scheduled {
    settings: serde_json::Value,
    clock: Arc<Mutex<DateTime<Local>>>,
    countdown: u32,
    power: Arc<RecordingPowerRunner>,
}

impl Scheduled {
    /// On at 02:00 with `after_all`; the clock at 01:59.
    fn new(after_all: &str, countdown: u32) -> Scheduled {
        Scheduled {
            settings: json!({ "enabled": true, "startTime": "02:00", "afterAll": after_all }),
            clock: Arc::new(Mutex::new(at(1, 59))),
            countdown,
            power: Arc::new(RecordingPowerRunner::default()),
        }
    }
}

fn at(h: u32, m: u32) -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 10, 12, h, m, 0).unwrap()
}

struct Node {
    rect: Rect,
    disabled: bool,
    value: Option<String>,
    toggled: Option<bool>,
}

/// The accessibility nodes labelled (or with the value) `text`, top to bottom.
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
                value: node.value().map(str::to_string),
                toggled: node.toggled().map(|t| t == egui::accesskit::Toggled::True),
            })
        })
        .collect();
    found.sort_by(|a, b| a.rect.min.y.total_cmp(&b.rect.min.y));
    // a wrapping label also reports its text as a child node with the same bounds
    found.dedup_by(|a, b| a.rect == b.rect && a.value == b.value);
    found
}

fn has(output: &FullOutput, text: &str) -> bool {
    !nodes(output, text).is_empty()
}

/// The topmost node named `text`.
fn top(output: &FullOutput, text: &str) -> Node {
    nodes(output, text)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no widget {text:?}"))
}

/// The lowest node named `text` (a dialog's button below the toolbar's of the same name).
fn bottom(output: &FullOutput, text: &str) -> Node {
    nodes(output, text)
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no widget {text:?}"))
}

/// The text in the input named `name` (its label is a node of the same name, with that value).
fn field_value(output: &FullOutput, name: &str) -> Option<String> {
    nodes(output, name)
        .into_iter()
        .filter_map(|n| n.value)
        .find(|v| v != name)
}

const DETAILS: &str = "File download details";

/// The commands the window sent to its own OS window in this frame.
fn root_commands(output: &FullOutput) -> Vec<ViewportCommand> {
    output
        .viewport_output
        .get(&ViewportId::ROOT)
        .map(|o| o.commands.clone())
        .unwrap_or_default()
}

const HIDE: [ViewportCommand; 2] = [
    ViewportCommand::CancelClose,
    ViewportCommand::Visible(false),
];

#[test]
fn add_url_takes_a_copied_link_and_its_confirmation_window_opens_once() {
    let mut s = Shell::start();
    let url = s.url("/files/a.zip");
    *s.clipboard.lock().unwrap() = Some(format!("  {url}\n"));
    let out = s.frame(vec![]);
    s.click(top(&out, "Add URL").rect.center());
    let out = s.until("the dialog filled in", |out, _| {
        field_value(out, "Download address").as_deref() == Some(url.as_str())
    });
    assert!(has(&out, "Add URL"));
    s.click(bottom(&out, "Add").rect.center());

    // the window comes with the core's pending download, Add URL goes with its call's answer: a frame or more apart
    // on a loaded machine, so both are waited for
    let out = s.until("the confirmation window, Add URL closed", |out, _| {
        has(out, DETAILS) && !has(out, "Download address")
    });
    assert_eq!(nodes(&out, DETAILS).len(), 1);
    for _ in 0..5 {
        assert_eq!(nodes(&s.frame(vec![]), DETAILS).len(), 1, "one window");
    }
    let out = s.frame(vec![]);
    assert_eq!(field_value(&out, "File name").as_deref(), Some("a.zip"));
    // the folder row (input + Browse…) ends where the full-width name input does
    let name = nodes(&out, "File name")
        .into_iter()
        .find(|n| n.value.as_deref() == Some("a.zip"))
        .unwrap();
    let browse = top(&out, "Browse…").rect;
    assert!(
        browse.max.x <= name.rect.max.x + 0.01,
        "Browse… ends at {}, the name input at {}",
        browse.max.x,
        name.rect.max.x
    );
    let folder = nodes(&out, "Save to folder")
        .into_iter()
        .find(|n| n.value.as_deref().is_some_and(|v| v != "Save to folder"))
        .unwrap();
    assert!((folder.rect.min.x - name.rect.min.x).abs() < 0.01);
    assert!((browse.min.x - folder.rect.max.x - 8.0).abs() < 1.0);
    assert!(has(&out, "Archives"), "the category");
    s.click(top(&out, "Download later").rect.center());
    s.until("the window closed", |out, _| !has(out, DETAILS));
    assert!(s.core.snapshot().pending.is_empty());
    let downloads = s.core.snapshot().downloads;
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].record.status, DownloadStatus::Scheduled);
    s.until("the row", |out, _| has(out, "a.zip"));
}

#[test]
fn a_pasted_link_is_checked_at_once_and_errors_stay_in_the_dialog() {
    let mut s = Shell::start();
    s.frame(vec![]);
    // not a link: nothing opens
    let out = s.frame(vec![Event::Paste("hello there".into())]);
    s.frame(vec![]);
    assert!(!has(&out, "Download address"));

    let url = s.url("/files/b.mp3");
    s.frame(vec![Event::Paste(url)]);
    // (Add URL closes with its call's answer, which can come a frame after the window)
    let out = s.until(
        "the confirmation window, Add URL closed by itself",
        |out, _| has(out, DETAILS) && !has(out, "Download address"),
    );
    s.click(top(&out, "Cancel").rect.center());
    s.until("the window closed", |out, _| !has(out, DETAILS));
    assert!(s.core.snapshot().pending.is_empty(), "cancel drops it");

    let missing = s.url("/files/missing.zip");
    s.frame(vec![Event::Paste(missing)]);
    // the answer shows under the address
    let out = s.until("the answer", |out, _| has(out, "Add"));
    assert!(has(&out, "Download address"), "the dialog stays");
    assert!(!has(&out, DETAILS));
    // Escape closes the dialog
    s.key(Key::Escape);
    let out = s.frame(vec![]);
    assert!(!has(&out, "Download address"));
}

/// A server that answers its one request only once `release` gets a message.
fn slow_server() -> (String, std::sync::mpsc::Sender<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/slow.zip",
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
        let _ = stream.write_all(
            b"HTTP/1.1 206 Partial Content\r\nContent-Type: application/zip\r\n\
              Content-Range: bytes 0-0/2000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx",
        );
    });
    (url, release)
}

/// Review Focus 1: while a link is being checked the window keeps drawing (and answering).
#[test]
fn a_slow_link_check_never_holds_the_window() {
    let mut s = Shell::start();
    s.frame(vec![]);
    let (url, release) = slow_server();
    s.frame(vec![Event::Paste(url)]);
    let mut slowest = Duration::ZERO;
    for _ in 0..20 {
        let started = Instant::now();
        let out = s.frame(vec![]);
        slowest = slowest.max(started.elapsed());
        assert!(has(&out, "Checking…"), "still checking");
        assert!(!has(&out, DETAILS));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        slowest < Duration::from_millis(500),
        "a frame took {slowest:?}"
    );
    release.send(()).unwrap();
    let out = s.until("the confirmation window", |out, _| has(out, DETAILS));
    assert_eq!(field_value(&out, "File name").as_deref(), Some("slow.zip"));
}

#[test]
fn deleting_closes_the_dialog_and_clears_the_selection() {
    let mut s = Shell::start();
    s.add_later("/files/a.zip");
    s.add_later("/files/b.mp3");
    let out = s.until("two rows", |out, _| has(out, "a.zip") && has(out, "b.mp3"));
    assert!(top(&out, "Delete").disabled, "nothing selected");

    s.click(top(&out, "a.zip").rect.center());
    s.key(Key::Delete);
    let out = s.frame(vec![]);
    assert!(has(&out, "Delete downloads"));
    assert!(has(&out, "1 download(s) will be removed from the list."));
    s.click(bottom(&out, "Cancel").rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, "Delete downloads"), "cancel closes it");
    assert!(top(&out, "Delete").disabled, "and clears the selection");

    // the keys work again
    s.click(top(&out, "a.zip").rect.center());
    s.key(Key::Delete);
    let out = s.frame(vec![]);
    assert!(has(&out, "Delete downloads"));
    s.click(bottom(&out, "Delete").rect.center());
    // the dialog closes on the command's reply, the row on the core's event a moment later: wait for both on screen
    let out = s.until("the row removed", |out, core| {
        core.snapshot().downloads.len() == 1 && !has(out, "Delete downloads") && !has(out, "a.zip")
    });
    assert!(top(&out, "Delete").disabled);
}

#[test]
fn a_selection_hidden_by_a_filter_comes_back_with_it() {
    let mut s = Shell::start();
    s.add_later("/files/a.zip");
    s.add_later("/files/b.mp3");
    let out = s.until("two rows", |out, _| has(out, "a.zip") && has(out, "b.mp3"));
    s.click(top(&out, "a.zip").rect.center());
    let out = s.frame(vec![]);
    assert!(!top(&out, "Delete").disabled);

    s.click(top(&out, "Music").rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, "a.zip"), "filtered out");
    assert!(top(&out, "Delete").disabled, "nothing listed is selected");

    s.click(top(&out, "All downloads").rect.center());
    let out = s.frame(vec![]);
    assert!(!top(&out, "Delete").disabled, "selected again");
    // the details panel shows it too
    assert_eq!(nodes(&out, "a.zip").len(), 2);
}

const FOLDER: &str = "Download folder (files are sorted into subfolders by type)";
const TRAY: &str = "Keep running in the system tray when the window is closed";

/// `SettingsModal.tsx`: Save sends the draft and closes once it is applied; Cancel drops it.
#[test]
fn settings_save_the_draft_and_cancel_drops_it() {
    let mut s = Shell::start();
    let before = s.core.snapshot().settings;
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = s.frame(vec![]);
    assert!(has(&out, FOLDER));
    assert_eq!(
        field_value(&out, FOLDER).as_deref(),
        Some(before.base_dir.as_str())
    );
    assert!(has(&out, &format!("TurboDL {}", s.core.snapshot().version)));
    // `.field-row`: the input fills what Browse… leaves, from under its label
    let [label, field] = <[Node; 2]>::try_from(nodes(&out, FOLDER))
        .unwrap_or_else(|_| panic!("the label and the input"));
    assert!(
        (field.rect.min.x - label.rect.min.x).abs() < 1.0,
        "input at {} under a label at {}",
        field.rect.min.x,
        label.rect.min.x
    );
    let browse = top(&out, "Browse…").rect;
    assert!((browse.min.x - field.rect.max.x - 8.0).abs() < 1.0);

    // Cancel: nothing changes
    s.click(top(&out, "Notify when a download finishes").rect.center());
    let out = s.frame(vec![]);
    s.click(bottom(&out, "Cancel").rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, FOLDER), "closed");
    assert_eq!(s.core.snapshot().settings, before);

    // Save: applied, then closed. As on the first open, a frame for the dialog to settle its
    // size before its controls are clicked (the first frame's positions can still move).
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = s.frame(vec![]);
    s.click(top(&out, "Notify when a download finishes").rect.center());
    let out = s.frame(vec![]);
    s.click(bottom(&out, "Save").rect.center());
    s.until("saved and closed", |out, core| {
        core.snapshot().settings.notify_on_complete != before.notify_on_complete
            && !has(out, FOLDER)
    });
    let after = s.core.snapshot().settings;
    assert_eq!(
        turbodl_core::settings::Settings {
            notify_on_complete: before.notify_on_complete,
            ..after
        },
        before,
        "only that field changed"
    );

    // nothing changed: Save just closes
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    let out = s.frame(vec![]);
    s.click(bottom(&out, "Save").rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, FOLDER));

    // the body scrolls to the System section, below the fold in a 700-high window
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = s.frame(vec![]);
    assert!(top(&out, TRAY).rect.max.y > bottom(&out, "Save").rect.min.y);
    let over = top(&out, "Notify when a download finishes").rect.center();
    s.frame(vec![
        Event::PointerMoved(over),
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -1000.0),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        },
    ]);
    let out = s.until("the System section in view", |out, _| {
        top(out, TRAY).rect.max.y < bottom(out, "Save").rect.min.y
    });
    s.click(top(&out, TRAY).rect.center());
    let out = s.frame(vec![]);
    s.click(bottom(&out, "Save").rect.center());
    s.until("saved and closed", |out, core| {
        core.snapshot().settings.close_to_tray != before.close_to_tray && !has(out, FOLDER)
    });
}

const BY_ACCOUNT: &str = "Put Instagram downloads in a folder per account";

/// TS e2e "shows the Command line section in Settings": the section, between Instagram and System, with its note.
/// A test run has no install of its own: the note says the installed app has it (TS).
#[test]
fn settings_show_the_command_line_section() {
    const UNAVAILABLE: &str = "Available in the installed app.";
    let mut s = Shell::start();
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = scroll_settings_to(&mut s, UNAVAILABLE);
    let heading = top(&out, "Command line");
    assert!(top(&out, BY_ACCOUNT).rect.max.y < heading.rect.min.y);
    assert!(heading.rect.max.y < top(&out, UNAVAILABLE).rect.min.y);
    assert!(top(&out, UNAVAILABLE).rect.max.y < top(&out, TRAY).rect.min.y);
    assert!(!has(&out, "Install command line tool"));
}

/// `SettingsModal.tsx`'s Instagram section: the folder-per-account box with its note, saved as
/// `instagramByAccount`.
#[test]
fn settings_put_instagram_downloads_in_a_folder_per_account() {
    let mut s = Shell::start();
    let before = s.core.snapshot().settings;
    assert!(before.instagram_by_account, "on by default");
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = scroll_settings_to(&mut s, BY_ACCOUNT);
    assert!(has(&out, "Instagram"));
    assert!(has(
        &out,
        "Instagram › account (its highlights in Instagram › account › Highlights). Off: single \
         links and Saved picks go to Instagram."
    ));
    let field = top(&out, BY_ACCOUNT);
    assert_eq!(field.toggled, Some(true));
    // under the Browser section, above the System one
    assert!(top(&out, INSTALL).rect.max.y < field.rect.min.y);
    assert!(field.rect.max.y < top(&out, TRAY).rect.min.y);
    s.click(field.rect.center());
    let out = s.frame(vec![]);
    assert_eq!(top(&out, BY_ACCOUNT).toggled, Some(false));
    s.click(bottom(&out, "Save").rect.center());
    s.until("saved and closed", |out, core| {
        !core.snapshot().settings.instagram_by_account && !has(out, FOLDER)
    });
    assert_eq!(
        turbodl_core::settings::Settings {
            instagram_by_account: true,
            ..s.core.snapshot().settings
        },
        before,
        "only that field changed"
    );
}

/// Review Focus 2 (`windows.ts`): with `closeToTray` and a tray, closing hides the window and the
/// app goes on; without either, the close goes through and the app quits.
#[test]
fn closing_hides_to_the_tray_or_quits() {
    let mut s = Shell::start_with(false, true);
    assert!(s.core.snapshot().settings.close_to_tray, "on by default");
    s.frame(vec![]);
    let commands = root_commands(&s.frame_with(vec![], true));
    assert!(HIDE.iter().all(|c| commands.contains(c)), "{commands:?}");
    // it keeps running: Show brings it back
    s.window.remote().send(WindowCommand::Show);
    let commands = root_commands(&s.frame(vec![]));
    assert!(
        commands.contains(&ViewportCommand::Visible(true)),
        "{commands:?}"
    );
    assert!(commands.contains(&ViewportCommand::Focus), "{commands:?}");

    // closeToTray off: the close is not called off
    s.rt.block_on(s.core.update_settings(json!({ "closeToTray": false })));
    s.until("the setting", |_, core| {
        !core.snapshot().settings.close_to_tray
    });
    let commands = root_commands(&s.frame_with(vec![], true));
    assert!(
        !commands.contains(&ViewportCommand::CancelClose),
        "{commands:?}"
    );

    // no tray (Linux without a tray host): the same, whatever the setting
    let mut s = Shell::start_with(false, false);
    s.frame(vec![]);
    let commands = root_commands(&s.frame_with(vec![], true));
    assert!(
        !commands.contains(&ViewportCommand::CancelClose),
        "{commands:?}"
    );
}

/// The tray's Pause all pauses what runs and waits (`manager.stopAll`); its Quit closes the window
/// for good (`main` then shuts the core down).
#[test]
fn the_trays_pause_all_and_quit() {
    let mut s = Shell::start_with(false, true);
    s.server.as_ref().unwrap().set_file(
        "/files/slow.bin",
        FileSpec {
            throttle_bytes_per_sec: Some(1000),
            ..FileSpec::new(vec![1u8; 200_000])
        },
    );
    s.add_later("/files/slow.bin");
    let id = s.core.snapshot().downloads[0].record.id.clone();
    s.core.resume(vec![id]);
    s.until("downloading", |_, core| {
        core.snapshot().downloads[0].record.status == DownloadStatus::Downloading
    });
    s.window.remote().send(WindowCommand::PauseAll);
    s.until("paused", |_, core| {
        core.snapshot().downloads[0].record.status == DownloadStatus::Paused
    });

    s.window.remote().send(WindowCommand::Quit);
    let commands = root_commands(&s.frame(vec![]));
    assert!(commands.contains(&ViewportCommand::Close), "{commands:?}");
    // the close that follows is not turned into a hide
    let commands = root_commands(&s.frame_with(vec![], true));
    assert!(
        !commands.contains(&ViewportCommand::CancelClose),
        "{commands:?}"
    );
}

/// A minimized window (or any window on macOS once hidden) only runs its logic: closing it still
/// goes to the tray, Show restores it from the taskbar, and Quit still closes it.
#[test]
fn a_window_that_only_runs_its_logic_still_hides_shows_and_quits() {
    let mut s = Shell::start_with(false, true);
    s.frame(vec![]);
    let minimized = || ViewportInfo {
        minimized: Some(true),
        ..Default::default()
    };
    let commands = s.logic_only(ViewportInfo {
        events: vec![ViewportEvent::Close],
        ..minimized()
    });
    assert!(HIDE.iter().all(|c| commands.contains(c)), "{commands:?}");

    s.window.remote().send(WindowCommand::Show);
    let commands = s.logic_only(minimized());
    for wanted in [
        ViewportCommand::Minimized(false),
        ViewportCommand::Visible(true),
        ViewportCommand::Focus,
    ] {
        assert!(commands.contains(&wanted), "{commands:?}");
    }
    // a window that isn't minimized (e.g. maximized) is left as it is
    s.window.remote().send(WindowCommand::Show);
    let commands = s.logic_only(ViewportInfo {
        minimized: Some(false),
        ..Default::default()
    });
    assert!(
        !commands.contains(&ViewportCommand::Minimized(false)),
        "{commands:?}"
    );

    s.window.remote().send(WindowCommand::Quit);
    let commands = s.logic_only(minimized());
    assert!(commands.contains(&ViewportCommand::Close), "{commands:?}");
    let commands = s.logic_only(ViewportInfo {
        events: vec![ViewportEvent::Close],
        ..minimized()
    });
    assert!(
        !commands.contains(&ViewportCommand::CancelClose),
        "{commands:?}"
    );
}

/// `--hidden` keeps the window in the tray; with no tray to come back from it shows anyway.
#[test]
fn a_hidden_start_needs_a_tray() {
    let mut s = Shell::start_with(true, true);
    let commands = root_commands(&s.frame(vec![]));
    assert!(
        commands.contains(&ViewportCommand::Visible(false)),
        "{commands:?}"
    );
    let commands = root_commands(&s.frame(vec![]));
    assert!(!commands.contains(&ViewportCommand::Visible(false)), "once");

    let mut s = Shell::start_with(true, false);
    let commands = root_commands(&s.frame(vec![]));
    assert!(
        !commands.contains(&ViewportCommand::Visible(false)),
        "{commands:?}"
    );
}

const ENABLE: &str = "Enable the scheduler";

/// `SchedulerModal.tsx` from the toolbar: its fields follow "Enable", Save sends them and
/// closes, a time that is not one holds Save, and the toolbar's Scheduler button is lit while the
/// scheduler is on (`Toolbar.tsx` `active={schedulerOn}`).
#[test]
fn the_scheduler_dialog_saves_and_lights_the_toolbar_button() {
    let mut s = Shell::start();
    let out = s.frame(vec![]);
    assert_eq!(top(&out, "Scheduler").toggled, Some(false));
    s.click(top(&out, "Scheduler").rect.center());
    let out = s.frame(vec![]);
    assert!(has(
        &out,
        "The scheduler starts downloads queued with “Download later” every day at the time you set."
    ));
    assert_eq!(field_value(&out, "Start time").as_deref(), Some("02:00"));
    assert!(
        input(&out, "Start time").disabled,
        "off: the fields are disabled"
    );
    assert!(top(&out, "Do nothing").disabled);

    // Cancel drops the draft
    s.click(top(&out, ENABLE).rect.center());
    let out = s.frame(vec![]);
    s.click(bottom(&out, "Cancel").rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, ENABLE), "closed");
    assert!(!s.core.snapshot().settings.scheduler.enabled);

    s.click(top(&out, "Scheduler").rect.center());
    let out = s.frame(vec![]);
    s.click(top(&out, ENABLE).rect.center());
    let out = s.frame(vec![]);
    assert!(!input(&out, "Start time").disabled);
    // "Stop time" is a checkbox over its own field, off
    let stop = nodes(&out, "Stop time");
    assert!(stop.iter().any(|n| !n.disabled && n.toggled == Some(false)));
    assert!(input(&out, "Stop time").disabled);
    assert_eq!(field_value(&out, "Stop time").as_deref(), Some("07:00"));

    // a time that isn't one holds Save
    s.click(input(&out, "Start time").rect.center());
    s.key(Key::End);
    s.frame(vec![Event::Text("9".into())]);
    let out = s.frame(vec![]);
    assert_eq!(field_value(&out, "Start time").as_deref(), Some("02:009"));
    assert!(bottom(&out, "Save").disabled);
    s.key(Key::Backspace);
    let out = s.frame(vec![]);
    assert!(!bottom(&out, "Save").disabled);

    // after all: Quit TurboDL
    s.click(top(&out, "Do nothing").rect.center());
    let out = s.frame(vec![]);
    s.click(top(&out, "Quit TurboDL").rect.center());
    let out = s.frame(vec![]);
    assert!(has(&out, ENABLE), "the list's click keeps the dialog");
    assert_eq!(
        top(&out, "Quit TurboDL").value.as_deref(),
        Some("Quit TurboDL")
    );
    s.click(bottom(&out, "Save").rect.center());
    s.until("saved and closed", |out, core| {
        core.snapshot().settings.scheduler.enabled && !has(out, ENABLE)
    });
    let saved = s.core.snapshot().settings.scheduler;
    assert_eq!(saved.after_all, AfterAll::Quit);
    assert_eq!(saved.start_time, "02:00");
    assert_eq!(saved.stop_time, None);
    let out = s.until("the button lit", |out, _| {
        top(out, "Scheduler").toggled == Some(true)
    });
    assert!(!has(&out, ENABLE));
}

/// The input named `name` (not its label).
fn input(output: &FullOutput, name: &str) -> Node {
    nodes(output, name)
        .into_iter()
        .find(|n| n.value.as_deref().is_some_and(|v| v != name))
        .unwrap_or_else(|| panic!("no input {name:?}"))
}

/// Logic-only passes (a window hidden in the tray) until `done` accepts the commands of one.
fn logic_until(s: &mut Shell, what: &str, mut done: impl FnMut(&[ViewportCommand]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let commands = s.logic_only(ViewportInfo::default());
        if done(&commands) {
            return;
        }
        assert!(Instant::now() < deadline, "no pass with {what} within 10 s");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A node whose text (a label's is its value) starts with `prefix`.
fn has_prefix(output: &FullOutput, prefix: &str) -> bool {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.value().is_some_and(|l| l.starts_with(prefix)))
        })
}

/// Wheels the Settings dialog's body until the node named `label` sits above the footer and has
/// stopped moving (the dialog lays itself out over its first frames and scrolls smoothly).
fn scroll_settings_to(s: &mut Shell, label: &str) -> FullOutput {
    let mut last = None;
    for _ in 0..60 {
        let out = s.frame(vec![]);
        let at = nodes(&out, label).into_iter().next_back().map(|n| n.rect);
        let in_view = at.is_some_and(|r| r.max.y < bottom(&out, "Save").rect.min.y);
        if in_view && at == last {
            return out;
        }
        last = at;
        if in_view {
            continue;
        }
        s.frame(vec![
            Event::PointerMoved(pos2(560.0, 300.0)),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -120.0),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    panic!("{label:?} never came into view");
}

const INSTALL: &str = "Install the browser extension…";

/// `SettingsModal.tsx`'s install box: the button copies the extension into Documents, then the
/// steps show the folder and the pages to open, each with a Copy; the TSX's last line is not
/// there until the native host is on.
#[test]
fn settings_install_the_extension_and_show_the_steps() {
    let mut s = Shell::start();
    let source = s.root.path().join("extension-src");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("manifest.json"), "{}").unwrap();
    let folder = s.root.path().join("Documents").join("TurboDL Extension");
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = s.frame(vec![]);
    assert!(has(&out, INSTALL));
    assert!(
        !has(&out, "1. Open your browser's extensions page:"),
        "no steps yet"
    );

    let out = scroll_settings_to(&mut s, INSTALL);
    s.click(top(&out, INSTALL).rect.center());
    let steps = "1. Open your browser's extensions page:";
    s.until("the steps", |out, _| has(out, steps));
    assert!(
        folder.join("manifest.json").is_file(),
        "copied into Documents"
    );
    let out = scroll_settings_to(&mut s, &folder.to_string_lossy());
    for text in [
        steps,
        "chrome://extensions",
        "(Chrome, Brave, Vivaldi, Arc)",
        "edge://extensions",
        "(Edge)",
        "opera://extensions",
        "(Opera)",
        "2. Turn on “Developer mode”.",
        "3. Click “Load unpacked” and choose this folder:",
        "Releases page",
    ] {
        assert!(has(&out, text), "{text}");
    }
    assert!(!has_prefix(&out, "The extension starts TurboDL"));
    assert_eq!(nodes(&out, "Copy").len(), 3, "one Copy per address");

    // Copy: the address on the clipboard
    let copy = nodes(&out, "Copy")[1].rect.center();
    s.frame(vec![Event::PointerMoved(copy)]);
    s.frame(vec![Event::PointerButton {
        pos: copy,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    }]);
    let out = s.frame(vec![Event::PointerButton {
        pos: copy,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    }]);
    let copied: Vec<&String> = out
        .platform_output
        .commands
        .iter()
        .filter_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(copied, ["edge://extensions"]);
}

/// A build without the extension's files says so, in the box.
#[test]
fn settings_install_says_when_the_extension_is_not_built() {
    let mut s = Shell::start();
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = scroll_settings_to(&mut s, INSTALL);
    s.click(top(&out, INSTALL).rect.center());
    let message = "Extension files not found. Build the extension first with `pnpm build`.";
    let out = s.until("the error", |out, _| has(out, message));
    assert!(!has_prefix(&out, "1. Open your browser"));
    assert!(!s.root.path().join("Documents/TurboDL Extension").exists());
}

/// `CountdownOverlay.tsx`: when a scheduled cycle ends, the window comes out of the tray
/// (`showMain`) with the countdown over it; Cancel ends it and nothing runs.
#[test]
fn the_countdown_comes_out_of_the_tray_and_cancel_ends_it() {
    let scheduled = Scheduled::new("sleep", 60);
    let mut s = Shell::start_scheduled(false, true, Some(scheduled));
    s.frame(vec![]);
    s.add_later("/files/a.zip");
    *s.scheduled.as_ref().unwrap().clock.lock().unwrap() = at(2, 1);
    logic_until(&mut s, "the window shown", |commands| {
        commands.contains(&ViewportCommand::Visible(true))
            && commands.contains(&ViewportCommand::Focus)
    });
    let out = s.until("the overlay", |out, _| has(out, countdown::TITLE));
    assert!(has_prefix(&out, "The computer will go to sleep in "));
    // `aria-label={text}`: the overlay's sentence names it for screen readers
    s.until("the sentence as its label", |out, core| {
        let labels: Vec<String> = out
            .platform_output
            .accesskit_update
            .iter()
            .flat_map(|u| u.nodes.iter())
            .filter(|(_, n)| n.role() == egui::accesskit::Role::AlertDialog)
            .filter_map(|(_, n)| n.label().map(str::to_string))
            .collect();
        core.snapshot()
            .countdown
            .is_some_and(|state| labels == [countdown::text(state)])
    });
    // no way out but Cancel
    s.key(Key::Escape);
    let out = s.frame(vec![]);
    assert!(has(&out, countdown::TITLE), "Escape leaves it");
    s.click(bottom(&out, "Cancel").rect.center());
    let out = s.until("the countdown gone", |out, core| {
        core.snapshot().countdown.is_none() && !has(out, countdown::TITLE)
    });
    assert!(!has_prefix(&out, "The computer will go to sleep in "));
    let power = s.scheduled.as_ref().unwrap().power.clone();
    assert_eq!(power.actions(), Vec::<PowerAction>::new());
}

/// After-all "Quit TurboDL" quits as the tray's Quit does: the window closes for good (`main`
/// then shuts the core down), from the tray too.
#[test]
fn the_after_all_quit_closes_the_window_like_the_trays_quit() {
    let mut s = Shell::start_scheduled(false, true, Some(Scheduled::new("quit", 1)));
    s.frame(vec![]);
    s.add_later("/files/a.zip");
    *s.scheduled.as_ref().unwrap().clock.lock().unwrap() = at(2, 1);
    logic_until(&mut s, "the close", |commands| {
        commands.contains(&ViewportCommand::Close)
    });
    // the close that follows is not turned into a hide
    let commands = root_commands(&s.frame_with(vec![], true));
    assert!(
        !commands.contains(&ViewportCommand::CancelClose),
        "{commands:?}"
    );
    assert!(s.scheduled.as_ref().unwrap().power.actions().is_empty());
}

/// D8: a signal that ends the process (SIGTERM from `systemctl stop`, a closed console) asks the core
/// to quit; a window hidden in the tray (`--hidden`) closes for good as on the tray's Quit, and
/// `main` then shuts the core down.
#[test]
fn a_quit_request_closes_a_window_hidden_in_the_tray() {
    let mut s = Shell::start_with(true, true);
    s.frame(vec![]);
    let core = s.core.clone();
    core.request_quit();
    logic_until(&mut s, "the close", |commands| {
        commands.contains(&ViewportCommand::Close)
    });
    // the close that follows is not turned into a hide
    let commands = root_commands(&s.frame_with(vec![], true));
    assert!(
        !commands.contains(&ViewportCommand::CancelClose),
        "{commands:?}"
    );
}

/// macOS ends the app from its menu (Cmd+Q), the Dock or a log-out without the window ever closing: the process
/// is gone right after eframe's `on_exit`, so the core shuts down there.
#[test]
fn an_exit_that_did_not_come_through_the_window_shuts_the_core_down() {
    let mut s = Shell::start_with(false, true);
    s.frame(vec![]);
    let port = s.core.snapshot().bridge.port;
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    s.add_later("/files/a.zip");
    eframe::App::on_exit(&mut s.window, None);
    // state.json written and the bridge closed, before `on_exit` returned
    let state = std::fs::read_to_string(s.root.path().join("user/state.json")).unwrap();
    assert!(state.contains("a.zip"), "{state}");
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}

/// The tray's Quit closes the window first; `main` shuts the core down once it is gone, so the window does not
/// stand there frozen meanwhile.
#[test]
fn a_quit_through_the_window_leaves_the_shutdown_to_main() {
    let mut s = Shell::start_with(false, true);
    s.frame(vec![]);
    let port = s.core.snapshot().bridge.port;
    s.window.remote().send(WindowCommand::Quit);
    s.frame(vec![]);
    eframe::App::on_exit(&mut s.window, None);
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
}

// ---- the Telegram section ----

const TELEGRAM_ON: &str = "Enable the Telegram bot";
const OWNER: i64 = 42;

/// Every label and value a screen reader gets in this frame.
fn every_text(output: &FullOutput) -> Vec<String> {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return Vec::new();
    };
    update
        .nodes
        .iter()
        .flat_map(|(_, n)| [n.label(), n.value()])
        .flatten()
        .map(str::to_string)
        .collect()
}

/// The section's last call has answered: its controls, the on/off box among them, are off while one runs. The bot's
/// status (what the waits below look for) can show a change before the call that made it answers, a frame or more
/// apart on a loaded machine, and a click in between does nothing.
fn answered(output: &FullOutput) -> bool {
    !top(output, TELEGRAM_ON).disabled
}

/// The input named `name` (not its label).
fn input_node(output: &FullOutput, name: &str) -> Node {
    nodes(output, name)
        .into_iter()
        .find(|n| n.value.as_deref() != Some(name) && n.value.is_some())
        .unwrap_or_else(|| panic!("no input {name:?}"))
}

/// `TelegramSection.tsx` in the window, against the fake Telegram: the token typed and saved (never shown again),
/// a pairing that binds the owner's chat and turns the bot on, the dialog's Save leaving that alone, then off,
/// unpair and remove; every change through the section's own calls.
#[test]
fn the_telegram_section_saves_the_token_pairs_and_unpairs_through_its_own_calls() {
    let mut s = Shell::start_telegram();
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = scroll_settings_to(&mut s, "Bot token");
    // between the Instagram and the Command line sections
    let heading = top(&out, "Telegram");
    assert!(top(&out, BY_ACCOUNT).rect.max.y < heading.rect.min.y);
    assert!(heading.rect.max.y < top(&out, TELEGRAM_ON).rect.min.y);
    assert!(has(
        &out,
        "Create a bot with @BotFather in Telegram, paste its token here, then pair your chat."
    ));
    assert_eq!(top(&out, TELEGRAM_ON).toggled, Some(false));
    let out = s.until("no token yet", |out, _| has(out, "No bot token yet."));
    assert!(bottom(&out, "Pair").disabled);
    assert!(top(&out, "Save token").disabled, "nothing typed");

    // the token: typed, hidden, saved; the field empties as it goes
    s.click(input_node(&out, "Bot token").rect.center());
    s.frame(vec![Event::Text(FAKE_TOKEN.into())]);
    // a pause after typing (2 s of frames): the field's undo history takes the text in
    for _ in 0..40 {
        s.frame(vec![]);
    }
    let out = s.frame(vec![]);
    assert!(
        every_text(&out).iter().all(|t| !t.contains(FAKE_TOKEN)),
        "the token is shown"
    );
    s.click(top(&out, "Save token").rect.center());
    let out = s.until("saved", |out, core| {
        // ("Saved" alone is also the sidebar's Instagram section)
        core.snapshot().telegram.token_set
            && has(out, "Replace")
            && has(out, "Off.")
            && answered(out)
    });
    assert!(!has(&out, "Save token"), "the field went");
    assert!(!bottom(&out, "Pair").disabled);
    // Replace, then Ctrl+Z in the empty field: the saved token is not in its undo history
    s.click(top(&out, "Replace").rect.center());
    let out = s.frame(vec![]);
    s.click(input_node(&out, "Bot token").rect.center());
    let undo = |pressed| Event::Key {
        key: Key::Z,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    };
    s.frame(vec![undo(true), undo(false)]);
    let out = s.frame(vec![]);
    assert!(top(&out, "Save token").disabled, "the token came back");
    s.click(nodes(&out, "Cancel")[0].rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, "Save token"));

    // Pair: the bot starts for the code and learns its name
    s.click(bottom(&out, "Pair").rect.center());
    let code = {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            s.frame(vec![]);
            if let Some(pairing) = s.core.snapshot().telegram.pairing {
                break pairing.code;
            }
            assert!(Instant::now() < deadline, "no pairing");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let line = format!("Send /start {code} to @{FAKE_BOT_NAME} in Telegram.");
    s.until("the code to send", |out, _| has(out, &line));
    s.telegram
        .as_ref()
        .unwrap()
        .text(OWNER, &format!("/start {code}"));
    let connected = format!("Connected as @{FAKE_BOT_NAME}.");
    let out = s.until("paired", |out, _| {
        has(out, "Bound to 42") && has(out, &connected) && answered(out)
    });
    assert!(has(&out, &format!("Saved (@{FAKE_BOT_NAME})")));
    assert_eq!(top(&out, TELEGRAM_ON).toggled, Some(true));
    assert!(!has(&out, &line), "the code is used up");
    assert!(every_text(&out).iter().all(|t| !t.contains(FAKE_TOKEN)));

    // off, then Unpair, then Remove
    s.click(top(&out, TELEGRAM_ON).rect.center());
    let out = s.until("off", |out, core| {
        !core.snapshot().settings.telegram.enabled && has(out, "Off.") && answered(out)
    });
    assert_eq!(top(&out, TELEGRAM_ON).toggled, Some(false));
    s.click(top(&out, "Unpair").rect.center());
    let out = s.until("unpaired", |out, core| {
        core.snapshot().settings.telegram.chat_id.is_none()
            && !has(out, "Bound to 42")
            && answered(out)
    });
    assert!(input_node(&out, "Chat").value.as_deref() == Some(""));
    s.click(top(&out, "Remove").rect.center());
    let out = s.until("removed", |out, core| {
        !core.snapshot().telegram.token_set && has(out, "No bot token yet.")
    });
    assert!(has(&out, "Save token"));
}

/// The chat field: a bad id is said at once, a good one binds the chat and empties the field; Replace brings the
/// token field back with Cancel. The dialog's Save sends no Telegram field, so a chat bound while it is open stays.
#[test]
fn the_telegram_section_binds_a_chat_and_the_dialogs_save_leaves_the_bot_alone() {
    let mut s = Shell::start_telegram();
    let before = s.core.snapshot().settings;
    let out = s.frame(vec![]);
    s.click(top(&out, "Settings").rect.center());
    s.frame(vec![]);
    let out = scroll_settings_to(&mut s, "Chat");

    s.click(input_node(&out, "Chat").rect.center());
    s.frame(vec![Event::Text("1.5".into())]);
    let out = s.frame(vec![]);
    s.click(top(&out, "Bind").rect.center());
    let out = s.frame(vec![]);
    assert!(has(&out, "A chat id is a whole number above 0."));
    assert_eq!(s.core.snapshot().settings.telegram.chat_id, None);

    s.click(input_node(&out, "Chat").rect.center());
    for _ in 0..3 {
        s.key(Key::Backspace);
    }
    s.frame(vec![Event::Text("42".into())]);
    let out = s.frame(vec![]);
    s.click(top(&out, "Bind").rect.center());
    let out = s.until("bound", |out, core| {
        core.snapshot().settings.telegram.chat_id == Some(42)
            && has(out, "Bound to 42")
            && answered(out)
    });
    assert!(!has(&out, "A chat id is a whole number above 0."));

    // a token saved through the app: Replace shows the field again, Cancel hides it
    let core = s.core.clone();
    assert_eq!(
        s.rt.block_on(async move { core.telegram_set_token(Some(FAKE_TOKEN.into())).await }),
        Ok(())
    );
    let out = s.until("saved", |out, _| has(out, "Replace"));
    s.click(top(&out, "Replace").rect.center());
    let out = s.frame(vec![]);
    assert!(has(&out, "Save token"));
    s.click(nodes(&out, "Cancel")[0].rect.center());
    let out = s.frame(vec![]);
    assert!(!has(&out, "Save token"));

    // a change for Save to send
    let out = scroll_settings_to(&mut s, TRAY);
    s.click(top(&out, TRAY).rect.center());
    let out = s.frame(vec![]);
    s.click(bottom(&out, "Save").rect.center());
    s.until("saved and closed", |out, core| {
        core.snapshot().settings.close_to_tray != before.close_to_tray && !has(out, FOLDER)
    });
    let after = s.core.snapshot();
    assert_eq!(after.settings.telegram.chat_id, Some(42));
    assert!(after.telegram.token_set);
    assert_ne!(after.telegram.state, TelegramState::NoToken);
}
