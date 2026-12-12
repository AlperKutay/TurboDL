//! The main window run headless with Instagram stood in for, for the Instagram screens' tests (the picker window,
//! Saved): egui frames with injected input, widgets found through their accessibility nodes, a real `AppCore` on its
//! own runtime. Instagram is the demo (`DemoPlatform`), with what a test needs changed: the finder's answer, Saved's
//! feed, the collections page, the pictures (made in memory and recorded). No browser, no network, no keyring.
//!
//! A plain `egui::Context` embeds deferred viewports, so a picker window shows inside the main one here.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use eframe::App;
use eframe::egui::{
    self, Event, FullOutput, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2,
    RawInput, Rect, TouchPhase, Vec2, pos2,
};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::pictures::{PictureFetch, png_of};
use turbodl_app::instagram::platform::InstagramPlatform;
use turbodl_app::ui::MainWindow;
use turbodl_core::engine::http::{EngineError, Headers};
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::{MediaFetch, SourceError};
use turbodl_core::instagram::driver::SignInWindow;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::pacer::PaceClock;
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::saved::{SavedCollection, SavedError, SavedErrorKind, SavedPage};
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::CollectionsSource;
use turbodl_core::instagram::session::Crypt;
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::model::BrowserCookie;

pub const BASE: &str = "http://127.0.0.1:9";

/// Holds what passes it until it is opened.
#[derive(Clone)]
pub struct Gate(Arc<watch::Sender<bool>>);

impl Gate {
    pub fn new(open: bool) -> Self {
        Self(Arc::new(watch::Sender::new(open)))
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    pub fn hold(&self) {
        self.0.send_replace(false);
    }

    pub async fn pass(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

/// The pictures, made in memory (a colour per address), each ask recorded with its headers.
pub struct Pictures {
    pub asked: Mutex<Vec<(String, Headers)>>,
    pub gate: Gate,
}

#[async_trait]
impl PictureFetch for Pictures {
    async fn picture(
        &self,
        url: &str,
        headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String> {
        self.asked
            .lock()
            .unwrap()
            .push((url.to_string(), headers.clone()));
        self.gate.pass().await;
        let shade = url
            .bytes()
            .fold(0u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
        Ok(png_of(64, 64, [shade, 120, 200]))
    }
}

impl Pictures {
    /// The addresses asked for, each once, in order.
    pub fn urls(&self) -> Vec<String> {
        let mut seen = Vec::new();
        for (url, _) in self.asked.lock().unwrap().iter() {
            if !seen.contains(url) {
                seen.push(url.clone());
            }
        }
        seen
    }

    pub fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

/// The finder: the demo's, or what a test says; held while `gate` is. A profile's page (each opened recorded with
/// its cookies' names) loads while `profile_gate` lets it, and fails with `profile_fails` when set.
pub struct Finder {
    demo: Arc<dyn ProfilePages>,
    pub answer: Mutex<Option<FindOutcome>>,
    pub gate: Gate,
    pub looked: Mutex<Vec<InstagramLink>>,
    pub opened: Mutex<Vec<(String, Vec<String>)>>,
    pub profile_gate: Gate,
    pub profile_fails: Mutex<Option<Refusal>>,
    /// The profiles whose page closed, in order.
    pub closed: Arc<Mutex<Vec<String>>>,
}

/// Why a profile's page doesn't load.
#[derive(Debug, Clone)]
pub enum Refusal {
    /// It couldn't be opened (no browser, say).
    Message(String),
    /// Instagram's sign-in page.
    SignedOut,
}

/// A demo profile's page that waits at a gate and may fail to load.
struct HeldPage {
    username: String,
    page: Arc<dyn ProfileSource>,
    gate: Gate,
    fails: Option<Refusal>,
    closed: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ProfileSource for HeldPage {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        self.gate.pass().await;
        match &self.fails {
            Some(Refusal::Message(message)) => Err(message.clone().into()),
            Some(Refusal::SignedOut) => Err(Box::new(SavedError::new(SavedErrorKind::SignedOut))),
            None => self.page.profile().await,
        }
    }

    fn highlights(&self) -> Vec<Highlight> {
        self.page.highlights()
    }

    fn limited(&self) -> bool {
        self.page.limited()
    }

    fn tray_cursor(&self) -> Option<String> {
        self.page.tray_cursor()
    }

    async fn page(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        self.gate.pass().await;
        self.page.page(cursor, cancel).await
    }

    async fn more_highlights(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        self.page.more_highlights(cancel).await
    }

    fn close(&self) {
        self.closed.lock().unwrap().push(self.username.clone());
        self.page.close();
    }
}

#[async_trait]
impl ProfilePages for Finder {
    fn open(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        let names = cookies.iter().map(|c| c.name.clone()).collect();
        self.opened
            .lock()
            .unwrap()
            .push((username.to_string(), names));
        Arc::new(HeldPage {
            username: username.to_string(),
            closed: self.closed.clone(),
            page: self.demo.open(username, cookies),
            gate: self.profile_gate.clone(),
            fails: self.profile_fails.lock().unwrap().clone(),
        })
    }

    fn open_tagged(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource> {
        self.demo.open_tagged(username, cookies)
    }

    async fn find(
        &self,
        link: &InstagramLink,
        cookies: Vec<BrowserCookie>,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        self.looked.lock().unwrap().push(link.clone());
        self.gate.pass().await;
        let answer = self.answer.lock().unwrap().clone();
        match answer {
            Some(answer) => answer,
            None => self.demo.find(link, cookies, cancel).await,
        }
    }
}

/// Saved's REST answers: the demo's, or All as `posts` posts in pages of `page` (each page's posts `p<n>`, the
/// next page asked with `max_id=<k>`); every answer held while `gate` is, or answered with `status` when set.
pub struct Feed {
    demo: Box<dyn HttpGet>,
    pub big: Mutex<Option<(usize, usize)>>,
    pub status: Mutex<Option<u16>>,
    pub gate: Gate,
    pub asked: Mutex<Vec<String>>,
}

fn post_json(n: usize) -> Value {
    json!({
        "pk": format!("p{n}"),
        "code": format!("C{n}"),
        "image_versions2": { "candidates": [{ "url": format!("{BASE}/ig/{n}.png"), "width": 640, "height": 640 }] },
    })
}

#[async_trait]
impl HttpGet for Feed {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.asked.lock().unwrap().push(url.to_string());
        self.gate.pass().await;
        if let Some(status) = *self.status.lock().unwrap()
            && !url.contains("web_form_data")
        {
            return Ok(HttpAnswer {
                status,
                body: json!({ "status": "fail", "message": "" }).to_string(),
            });
        }
        let big = *self.big.lock().unwrap();
        let is_all = !url.contains("web_form_data") && !url.contains("/feed/collection/");
        if let (Some((posts, size)), true) = (big, is_all) {
            let page: usize = url::Url::parse(url)
                .ok()
                .and_then(|u| {
                    u.query_pairs()
                        .find(|(k, _)| k == "max_id")
                        .and_then(|(_, v)| v.parse().ok())
                })
                .unwrap_or(0);
            let first = page * size;
            let last = (first + size).min(posts);
            let items: Vec<Value> = (first..last)
                .map(|n| json!({ "media": post_json(n) }))
                .collect();
            let mut answer =
                json!({ "items": items, "more_available": last < posts, "status": "ok" });
            if last < posts {
                answer["next_max_id"] = json!((page + 1).to_string());
            }
            return Ok(HttpAnswer {
                status: 200,
                body: answer.to_string(),
            });
        }
        self.demo.get(url, headers, cancel).await
    }
}

/// The pace's clock: the demo's, moved ahead by `ahead` ms (a test lets Instagram's "slow down" hold run out).
pub struct PaceAhead {
    demo: Arc<dyn PaceClock>,
    pub ahead: std::sync::atomic::AtomicU64,
}

#[async_trait]
impl PaceClock for PaceAhead {
    fn now(&self) -> u64 {
        self.demo.now() + self.ahead.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn wait(&self, ms: u64, cancel: Option<&CancellationToken>) {
        self.demo.wait(ms, cancel).await;
    }
}

/// The collections page: the demo's, or a failure to open it; Trips with a cover when `covers`.
pub struct Collections {
    demo: Arc<dyn CollectionsSource>,
    pub fails: Mutex<Option<String>>,
    pub covers: std::sync::atomic::AtomicBool,
}

/// The cover the collections page gives Trips when asked to.
pub const TRIPS_COVER: &str = "http://127.0.0.1:9/ig/77.png";

#[async_trait]
impl CollectionsSource for Collections {
    async fn collections(
        &self,
        username: &str,
        cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        if let Some(message) = self.fails.lock().unwrap().clone() {
            return Err(message);
        }
        let mut list = self.demo.collections(username, cookies).await?;
        if self.covers.load(std::sync::atomic::Ordering::SeqCst)
            && let Some(list) = &mut list
        {
            for c in list.iter_mut().filter(|c| c.name == "Trips") {
                c.cover = Some(TRIPS_COVER.into());
            }
        }
        Ok(list)
    }
}

/// The CDN of backups: a few bytes per file, each held while `gate` is, but for the first `free` ones.
pub struct Cdn {
    pub gate: Gate,
    pub free: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl MediaFetch for Cdn {
    async fn fetch(
        &self,
        _url: &str,
        file: &std::path::Path,
        _headers: &Headers,
        progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        progress(0.3);
        let free = self
            .free
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok();
        if !free {
            tokio::select! {
                () = self.gate.pass() => {}
                () = cancel.cancelled() => return Err("The backup was stopped.".into()),
            }
        }
        let file = file.to_path_buf();
        tokio::task::spawn_blocking(move || std::fs::write(file, b"demo"))
            .await
            .map_err(|e| e.to_string())??;
        progress(1.0);
        Ok(())
    }
}

/// The sign-in window: the demo's (it always signs in), or what a test says it answered; the page each sign-in
/// opened on (`at`) recorded.
pub struct SignIn {
    demo: Arc<dyn SignInWindow>,
    pub answer: Mutex<Option<Result<Option<Vec<BrowserCookie>>, String>>>,
    pub opened_at: Mutex<Vec<Option<String>>>,
    /// Each sign-in answers only once it is open (the window stays up until then).
    pub gate: Gate,
}

#[async_trait]
impl SignInWindow for SignIn {
    async fn sign_in(
        &self,
        at: Option<&str>,
        cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String> {
        self.opened_at.lock().unwrap().push(at.map(str::to_string));
        self.gate.pass().await;
        let answer = self.answer.lock().unwrap().clone();
        match answer {
            Some(answer) => answer,
            None => self.demo.sign_in(at, cookies).await,
        }
    }
}

/// The demo with what the tests change.
pub struct TestIg {
    demo: DemoPlatform,
    pub finder: Arc<Finder>,
    pub pictures: Arc<Pictures>,
    feed: Mutex<Option<Feed>>,
    pub collections: Arc<Collections>,
    pub cdn: Arc<Cdn>,
    pub sign_in: Arc<SignIn>,
    pub pace: Arc<PaceAhead>,
}

impl TestIg {
    pub fn new(signed_out: bool) -> Arc<TestIg> {
        let demo = DemoPlatform::new(BASE, signed_out);
        Arc::new(TestIg {
            finder: Arc::new(Finder {
                demo: demo.pages(),
                answer: Mutex::default(),
                gate: Gate::new(true),
                looked: Mutex::default(),
                opened: Mutex::default(),
                profile_gate: Gate::new(true),
                profile_fails: Mutex::default(),
                closed: Arc::default(),
            }),
            pictures: Arc::new(Pictures {
                asked: Mutex::default(),
                gate: Gate::new(true),
            }),
            feed: Mutex::new(Some(Feed {
                demo: demo.get(),
                big: Mutex::default(),
                status: Mutex::default(),
                gate: Gate::new(true),
                asked: Mutex::default(),
            })),
            collections: Arc::new(Collections {
                demo: demo.collections(),
                fails: Mutex::default(),
                covers: Default::default(),
            }),
            cdn: Arc::new(Cdn {
                gate: Gate::new(true),
                free: Default::default(),
            }),
            sign_in: Arc::new(SignIn {
                demo: demo.sign_in_window(),
                answer: Mutex::default(),
                opened_at: Mutex::default(),
                gate: Gate::new(true),
            }),
            pace: Arc::new(PaceAhead {
                demo: demo.clock(),
                ahead: Default::default(),
            }),
            demo,
        })
    }
}

/// Saved's feed as the core holds it (the platform's `get` is asked once, at start): shared with the test.
pub struct SharedFeed(pub Arc<Feed>);

#[async_trait]
impl HttpGet for SharedFeed {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.0.get(url, headers, cancel).await
    }
}

/// The platform the core is started with: `TestIg`'s parts, the feed shared with the test.
pub struct Platform {
    pub ig: Arc<TestIg>,
    pub feed: Arc<Feed>,
}

impl InstagramPlatform for Platform {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        self.ig.finder.clone()
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        self.ig.sign_in.clone()
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        self.ig.demo.crypt()
    }

    fn agent(&self) -> Agent {
        "TestAgent/1".into()
    }

    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(SharedFeed(self.feed.clone()))
    }

    fn collections(&self) -> Arc<dyn CollectionsSource> {
        self.ig.collections.clone()
    }

    fn fetch(&self) -> Arc<dyn MediaFetch> {
        self.ig.cdn.clone()
    }

    fn clock(&self) -> Arc<dyn PaceClock> {
        self.ig.pace.clone()
    }

    fn start_session(&self) -> Option<Vec<BrowserCookie>> {
        self.ig.demo.start_session()
    }

    fn pictures(&self) -> Arc<dyn PictureFetch> {
        self.ig.pictures.clone()
    }
}

pub struct Shell {
    /// What the list dialog's open dialog answers (`None`: cancelled); how often it was shown.
    pub list_file: Arc<Mutex<Option<std::path::PathBuf>>>,
    pub list_file_asked: Arc<std::sync::atomic::AtomicUsize>,
    pub rt: tokio::runtime::Runtime,
    pub root: tempfile::TempDir,
    pub core: Arc<AppCore>,
    pub ig: Arc<TestIg>,
    pub feed: Arc<Feed>,
    window: MainWindow,
    frame: eframe::Frame,
    pub ctx: egui::Context,
    /// The window's size (1120×700 unless a test makes it another).
    pub size: Vec2,
    time: f64,
}

impl Shell {
    /// Signed in as demo.user unless `signed_out`.
    pub fn start(signed_out: bool) -> Shell {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let settings = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        let ig = TestIg::new(signed_out);
        let feed = Arc::new(ig.feed.lock().unwrap().take().unwrap());
        let platform = Arc::new(Platform {
            ig: ig.clone(),
            feed: feed.clone(),
        });
        let options = StartOptions {
            port: Some(0),
            save_debounce: Duration::from_millis(50),
            opener: Arc::new(NoOpener),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            instagram: platform,
            quit_wait: Duration::from_secs(5),
            ..StartOptions::default()
        };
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
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut window = MainWindow::new(
            &cc,
            core.clone(),
            false,
            Arc::new(|| None),
            turbodl_app::ui::fonts::bundled(),
        );
        let list_file: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::default();
        let list_file_asked: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        let (file, asked) = (list_file.clone(), list_file_asked.clone());
        window.set_list_file_picker(Arc::new(move || {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            file.lock().unwrap().clone()
        }));
        Shell {
            list_file,
            list_file_asked,
            rt,
            root,
            core,
            ig,
            feed,
            window,
            frame: eframe::Frame::_new_kittest(),
            ctx,
            size: Vec2::new(1120.0, 700.0),
            time: 0.0,
        }
    }

    /// One frame of the window (`size`) with these events, 50 ms after the last.
    pub fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.frame_with(events, false)
    }

    /// A frame where the OS asks the window to close (its close button) when `close`. A plain context embeds the
    /// pickers in the main window: they read the main window's close request as theirs.
    pub fn frame_with(&mut self, events: Vec<Event>, close: bool) -> FullOutput {
        self.time += 0.05;
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        if close {
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
        }
        let (window, frame) = (&mut self.window, &mut self.frame);
        let mut output = self.ctx.run_ui(input, |ui| {
            window.logic(&ui.ctx().clone(), frame);
            window.ui(ui, frame);
        });
        output.textures_delta.clear();
        output
    }

    /// Frames until `done` accepts one (the core answers on its own threads), within 10 s.
    pub fn until(&mut self, what: &str, mut done: impl FnMut(&FullOutput) -> bool) -> FullOutput {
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

    pub fn press(&mut self, pos: Pos2) -> FullOutput {
        self.frame(vec![Event::PointerMoved(pos)]);
        self.frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }])
    }

    pub fn release(&mut self, pos: Pos2) -> FullOutput {
        self.frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }])
    }

    pub fn click(&mut self, pos: Pos2) -> FullOutput {
        self.press(pos);
        self.release(pos)
    }

    /// Clicks the topmost widget named `text`.
    pub fn click_on(&mut self, out: &FullOutput, text: &str) -> FullOutput {
        let at = top(out, text).rect.center();
        self.click(at)
    }

    pub fn key(&mut self, key: Key) -> FullOutput {
        let event = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![event(true), event(false)])
    }

    /// Types `text` into the field that has the keyboard.
    pub fn type_text(&mut self, text: &str) -> FullOutput {
        self.frame(vec![Event::Text(text.to_string())])
    }

    /// The wheel over `at`, `dy` points (negative: down the page).
    pub fn scroll(&mut self, at: Pos2, dy: f32) -> FullOutput {
        self.frame(vec![
            Event::PointerMoved(at),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0.0, dy),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            },
        ])
    }

    /// The input time of the last frame, in seconds.
    pub fn time(&self) -> f64 {
        self.time
    }

    /// Whether the large preview showed in the last frame (it has no accessibility node).
    pub fn large_shown(&self) -> bool {
        turbodl_app::ui::instagram::grid::large_preview_shown(&self.ctx)
    }

    /// Holds the primary button on `at` until the large preview shows (not before 350 ms), then lets go at once;
    /// how long the button was held, in input time.
    pub fn hold(&mut self, at: Pos2) -> f64 {
        self.press(at);
        let pressed = self.time;
        for _ in 0..3 {
            self.frame(vec![]);
            assert!(!self.large_shown(), "not before 350 ms");
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.frame(vec![]);
            if self.large_shown() {
                break;
            }
            assert!(Instant::now() < deadline, "the large picture within 10 s");
        }
        self.release(at);
        self.time - pressed
    }

    /// Runs `command` on the core's runtime and waits for it.
    pub fn run<T: Send + 'static, F>(&self, command: impl FnOnce(Arc<AppCore>) -> F) -> T
    where
        F: Future<Output = T> + Send + 'static,
    {
        let work = command(self.core.clone());
        self.rt.block_on(work)
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // nothing left held: the quit doesn't wait on a test's gate
        self.ig.finder.gate.open();
        self.ig.finder.profile_gate.open();
        self.ig.pictures.gate.open();
        self.ig.cdn.gate.open();
        self.feed.gate.open();
        let core = self.core.clone();
        let _ = self.rt.block_on(async move { core.shutdown().await });
    }
}

pub struct Node {
    pub rect: Rect,
    pub disabled: bool,
    pub value: Option<String>,
    pub toggled: Option<bool>,
}

/// The accessibility nodes labelled (or with the value) `text`, top to bottom.
pub fn nodes(output: &FullOutput, text: &str) -> Vec<Node> {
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
    found.dedup_by(|a, b| a.rect == b.rect && a.value == b.value);
    found
}

pub fn has(output: &FullOutput, text: &str) -> bool {
    !nodes(output, text).is_empty()
}

/// Whether a node's label or value holds `part`.
pub fn has_text(output: &FullOutput, part: &str) -> bool {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return false;
    };
    update.nodes.iter().any(|(_, node)| {
        node.label().is_some_and(|l| l.contains(part))
            || node.value().is_some_and(|v| v.contains(part))
    })
}

/// The topmost node named `text`.
pub fn top(output: &FullOutput, text: &str) -> Node {
    nodes(output, text)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no widget {text:?}"))
}

/// How many nodes are named `prefix` followed by a number ("Item 1", "Post 12").
pub fn numbered(output: &FullOutput, prefix: &str) -> BTreeMap<usize, Node> {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return BTreeMap::new();
    };
    let mut found = BTreeMap::new();
    for (_, node) in &update.nodes {
        let Some(n) = node
            .label()
            .and_then(|l| l.strip_prefix(prefix))
            .and_then(|rest| rest.strip_prefix(' '))
            .and_then(|n| n.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(b) = node.bounds() else { continue };
        found.insert(
            n,
            Node {
                rect: Rect::from_min_max(
                    pos2(b.x0 as f32, b.y0 as f32),
                    pos2(b.x1 as f32, b.y1 as f32),
                ),
                disabled: node.is_disabled(),
                value: node.value().map(str::to_string),
                toggled: node.toggled().map(|t| t == egui::accesskit::Toggled::True),
            },
        );
    }
    found
}
