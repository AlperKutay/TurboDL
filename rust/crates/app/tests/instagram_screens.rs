//! `AppCore`'s Instagram screens: Saved, profiles, highlights, the screens' backups and the profile list. Port of the
//! cases of `apps/desktop/test/controller.test.ts` that assert on what only the app has (its commands' answers, the
//! snapshot, the events, the pickers, the settings a list remembers, the list's notices, the jobs seen through the
//! app); the cases about a service's own behaviour are ported where that service is (the core's
//! `instagram_saved_service`, `instagram_profile_service`, `instagram_screen_jobs` and `instagram_profile_lists`
//! tests).
//!
//! Instagram is the demo (`DemoPlatform`) with its pages recorded and its CDN stood in for: nothing reaches the
//! network, no browser starts, the session is kept in memory only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::platform::InstagramPlatform;
use turbodl_app::instagram::view::{InstagramFindResult, OpenRequest, ProfileListText};
use turbodl_app::notify::{Notifier, follow_completions};
use turbodl_core::engine::http::{EngineError, Headers};
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::{
    BackupKind, BackupState, BackupView, MediaFetch, SourceError,
};
use turbodl_core::instagram::backups::{BACKUP_RUNNING, StartReason, StartResult};
use turbodl_core::instagram::driver::{NO_BROWSER, SignInWindow};
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::pacer::PaceClock;
use turbodl_core::instagram::pacer::SLOW_DOWN;
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_list::{
    InvalidLine, ListRowState, ListState, ListWait, ParsedProfileList, ProfileListRow,
    ProfileListView,
};
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::profile_service::{HighlightResult, ProfileResult};
use turbodl_core::instagram::saved::{SavedCollection, SavedPage, SavedSource};
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::{
    CollectionsResult, CollectionsSource, SavedPageResult, SignOutHook,
};
use turbodl_core::instagram::session::Crypt;
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::instagram::texts::profile_showed_nothing;
use turbodl_core::jobs::model::{JobReason, JobState};
use turbodl_core::jobs::profile_lists::ListStart;
use turbodl_core::jobs::screen_job::{ScreenBackupState, ScreenBackupView};
use turbodl_core::manager::Mode;
use turbodl_core::model::BrowserCookie;

// --- Instagram stood in for: the demo, its pages recorded, its CDN a fake ---

/// Holds what passes it until it is opened.
struct Gate(watch::Sender<bool>);

impl Gate {
    fn new(open: bool) -> Self {
        Self(watch::Sender::new(open))
    }

    fn open(&self) {
        self.0.send_replace(true);
    }

    fn hold(&self) {
        self.0.send_replace(false);
    }

    /// Resolves once the gate is open.
    async fn pass(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }

    /// Waits a moment for `n` reads to be waiting at the gate (each one waiting holds a receiver).
    async fn until_waited_on(&self, n: usize) {
        for _ in 0..500 {
            if self.0.receiver_count() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{n} reads never waited: {}", self.0.receiver_count());
    }
}

/// A demo profile's page, saying when it closes; its profile and its pages wait at its gates, and its profile fails
/// with `fails`.
struct RecordedPage {
    username: String,
    page: Arc<dyn ProfileSource>,
    closed: Arc<Mutex<Vec<String>>>,
    gates: Vec<Arc<Gate>>,
    fails: Option<String>,
}

#[async_trait]
impl ProfileSource for RecordedPage {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        for gate in &self.gates {
            gate.pass().await;
        }
        if let Some(message) = &self.fails {
            return Err(message.clone().into());
        }
        self.page.profile().await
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
        for gate in &self.gates {
            gate.pass().await;
        }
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

/// What a look at a link finds instead of the demo's answer, when it says.
type FindOverride = Arc<dyn Fn(&InstagramLink) -> Option<FindOutcome> + Send + Sync>;

/// The demo's pages: every profile page opened (its username, the session's cookies' names) and closed, and every
/// link looked at. Every profile and every look waits at `reads`; the page opened `nth` waits at its own gate too.
struct RecordedPages {
    demo: Arc<dyn ProfilePages>,
    opened: Mutex<Vec<(String, Vec<String>)>>,
    closed: Arc<Mutex<Vec<String>>>,
    looked: Mutex<Vec<InstagramLink>>,
    find: Mutex<Option<FindOverride>>,
    reads: Arc<Gate>,
    nth: Mutex<Option<(usize, Arc<Gate>)>>,
    /// Pages opened from now on fail to load, saying this.
    fails: Mutex<Option<String>>,
}

#[async_trait]
impl ProfilePages for RecordedPages {
    fn open(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        let names = cookies.iter().map(|c| c.name.clone()).collect();
        let number = {
            let mut opened = self.opened.lock().unwrap();
            opened.push((username.to_string(), names));
            opened.len()
        };
        let mut gates = vec![self.reads.clone()];
        if let Some((nth, gate)) = &*self.nth.lock().unwrap()
            && *nth == number
        {
            gates.push(gate.clone());
        }
        Arc::new(RecordedPage {
            username: username.to_string(),
            page: self.demo.open(username, cookies),
            closed: self.closed.clone(),
            gates,
            fails: self.fails.lock().unwrap().clone(),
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
        self.reads.pass().await;
        let instead = self.find.lock().unwrap().clone();
        if let Some(outcome) = instead.and_then(|find| find(link)) {
            return outcome;
        }
        self.demo.find(link, cookies, cancel).await
    }
}

impl RecordedPages {
    fn opened(&self) -> Vec<(String, Vec<String>)> {
        self.opened.lock().unwrap().clone()
    }

    fn closed(&self) -> Vec<String> {
        self.closed.lock().unwrap().clone()
    }

    /// A look at a link finds what `find` says instead, when it says something.
    fn instead(
        &self,
        find: impl Fn(&InstagramLink) -> Option<FindOutcome> + Send + Sync + 'static,
    ) {
        *self.find.lock().unwrap() = Some(Arc::new(find));
    }

    /// The page opened `nth` (from 1) loads only once the returned gate opens.
    fn hold_open(&self, nth: usize) -> Arc<Gate> {
        let gate = Arc::new(Gate::new(false));
        *self.nth.lock().unwrap() = Some((nth, gate.clone()));
        gate
    }

    /// The posts' codes looked at, in order.
    fn posts_looked(&self) -> Vec<String> {
        self.looked
            .lock()
            .unwrap()
            .iter()
            .filter_map(|link| match link {
                InstagramLink::Post { code } => Some(code.clone()),
                _ => None,
            })
            .collect()
    }

    /// Waits a moment for `n` pages to have closed (a page closes on the blocking threads).
    async fn until_closed(&self, n: usize) -> Vec<String> {
        for _ in 0..500 {
            if self.closed().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.closed()
    }

    /// Waits a moment for `n` pages to have been opened, and `looks` links looked at.
    async fn until_opened(&self, n: usize, looks: usize) {
        for _ in 0..500 {
            if self.opened().len() >= n && self.looked.lock().unwrap().len() >= looks {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{n} pages never opened: {:?}", self.opened());
    }
}

/// Instagram's CDN stood in for: every item is a few bytes; every address asked is kept. Held, each fetch waits
/// until it is let go or its run is stopped.
struct Cdn {
    fetched: Mutex<Vec<String>>,
    open: Gate,
}

impl Cdn {
    fn new(held: bool) -> Self {
        Self {
            fetched: Mutex::default(),
            open: Gate::new(!held),
        }
    }

    fn let_go(&self) {
        self.open.open();
    }

    fn fetched(&self) -> Vec<String> {
        self.fetched.lock().unwrap().clone()
    }
}

#[async_trait]
impl MediaFetch for Cdn {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        _headers: &Headers,
        _progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        tokio::select! {
            () = self.open.pass() => {}
            () = cancel.cancelled() => return Err("Cancelled.".into()),
        }
        self.fetched.lock().unwrap().push(url.to_string());
        std::fs::write(file, b"item").map_err(Into::into)
    }
}

/// Saved's REST answers: the demo's, held at `reads`, its collection's feed `trips` when given.
struct SavedGet {
    demo: Box<dyn HttpGet>,
    reads: Arc<Gate>,
    trips: Option<String>,
}

#[async_trait]
impl HttpGet for SavedGet {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.reads.pass().await;
        match &self.trips {
            Some(feed) if url.contains("/feed/collection/") => Ok(HttpAnswer {
                status: 200,
                body: feed.clone(),
            }),
            _ => self.demo.get(url, headers, cancel).await,
        }
    }
}

/// The account's collections as given.
struct Collections(Vec<SavedCollection>);

#[async_trait]
impl CollectionsSource for Collections {
    async fn collections(
        &self,
        _username: &str,
        _cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        Ok(Some(self.0.clone()))
    }
}

/// The demo, its pages recorded and its CDN a fake (TS `fakeSaved`, `fakeProfiles`, `fakeHighlights`).
struct Studio {
    demo: DemoPlatform,
    pages: Arc<RecordedPages>,
    cdn: Arc<Cdn>,
    collections: Option<Arc<dyn CollectionsSource>>,
    /// Saved's "Trips" feed instead of the demo's.
    trips: Option<String>,
    /// What a sign-out's hook waits at (the session is cleared then, its pages not yet let go).
    sign_out: Arc<Gate>,
}

impl Studio {
    /// `signed_out`: the app starts without the demo's session.
    fn new(signed_out: bool) -> Self {
        let demo = DemoPlatform::new("http://127.0.0.1:9", signed_out);
        let pages = Arc::new(RecordedPages {
            demo: demo.pages(),
            opened: Mutex::default(),
            closed: Arc::default(),
            looked: Mutex::default(),
            find: Mutex::default(),
            reads: Arc::new(Gate::new(true)),
            nth: Mutex::default(),
            fails: Mutex::default(),
        });
        Self {
            demo,
            pages,
            cdn: Arc::new(Cdn::new(false)),
            collections: None,
            trips: None,
            sign_out: Arc::new(Gate::new(true)),
        }
    }

    /// Every fetch waits until `cdn.let_go()`.
    fn held(self) -> Self {
        Self {
            cdn: Arc::new(Cdn::new(true)),
            ..self
        }
    }

    /// Saved's collections: All, and Trips holding `count` posts, whose feed is two carousels (TS `fakeSaved`'s
    /// posts): a video and a photo, then a video and two photos.
    fn with_trips(self, count: i64) -> Self {
        let collection = |id: &str, name: &str, count: i64, is_all: bool| SavedCollection {
            id: id.into(),
            name: name.into(),
            count: Some(count),
            cover: None,
            is_all,
        };
        let picture = |name: &str| json!({ "candidates": [{ "url": format!("http://127.0.0.1:9/ig/{name}.jpg"), "width": 640, "height": 640 }] });
        let photo = |pk: &str| json!({ "pk": pk, "code": format!("C{pk}"), "image_versions2": picture(pk) });
        let video = |pk: &str| {
            json!({
                "pk": pk,
                "code": format!("C{pk}"),
                "image_versions2": picture(&format!("{pk}-cover")),
                "video_versions": [{ "url": format!("http://127.0.0.1:9/ig/{pk}.mp4"), "width": 640, "height": 640 }],
            })
        };
        let carousel = |pk: &str, children: Vec<serde_json::Value>| json!({ "pk": pk, "code": format!("C{pk}"), "image_versions2": picture(pk), "carousel_media": children });
        let feed = json!({
            "items": [
                { "media": carousel("3", vec![video("31"), photo("32")]) },
                { "media": carousel("4", vec![video("41"), photo("42"), photo("43")]) },
            ],
            "more_available": false,
            "status": "ok",
        });
        Self {
            collections: Some(Arc::new(Collections(vec![
                collection("demo-all", "All posts", 40, true),
                collection("demo-trips", "Trips", count, false),
            ]))),
            trips: Some(feed.to_string()),
            ..self
        }
    }
}

/// The platform over a shared [`Studio`].
struct StudioPlatform(Arc<Studio>);

impl InstagramPlatform for StudioPlatform {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        self.0.pages.clone()
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        self.0.demo.sign_in_window()
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        self.0.demo.crypt()
    }

    fn agent(&self) -> Agent {
        "TestAgent/1".into()
    }

    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(SavedGet {
            demo: self.0.demo.get(),
            reads: self.0.pages.reads.clone(),
            trips: self.0.trips.clone(),
        })
    }

    fn collections(&self) -> Arc<dyn CollectionsSource> {
        match &self.0.collections {
            Some(collections) => collections.clone(),
            None => self.0.demo.collections(),
        }
    }

    fn fetch(&self) -> Arc<dyn MediaFetch> {
        self.0.cdn.clone()
    }

    fn clock(&self) -> Arc<dyn PaceClock> {
        self.0.demo.clock()
    }

    fn start_session(&self) -> Option<Vec<BrowserCookie>> {
        self.0.demo.start_session()
    }

    fn sign_out(&self) -> SignOutHook {
        let gate = self.0.sign_out.clone();
        Arc::new(move || {
            let gate = gate.clone();
            async move { gate.pass().await }.boxed()
        })
    }
}

// --- the app ---

struct App {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
    studio: Arc<Studio>,
}

impl App {
    fn dl(&self) -> PathBuf {
        self.root.path().join("dl")
    }

    fn data_dir(&self) -> PathBuf {
        self.root.path().join("user")
    }

    /// The screens' backup views told so far.
    fn screen_told(&mut self) -> Vec<Option<ScreenBackupView>> {
        self.drain()
            .into_iter()
            .filter_map(|e| match e {
                CoreEvent::ScreenBackup(view) => Some(view.map(|v| *v)),
                _ => None,
            })
            .collect()
    }

    /// Events from now on, until `done` says they hold what is waited for (a view is told a moment after the
    /// snapshot shows it: the services tell with their locks released).
    async fn events_until(&mut self, done: impl Fn(&[CoreEvent]) -> bool) -> Vec<CoreEvent> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while !done(&seen) {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(event)) => seen.push(event),
                Ok(None) => panic!("events ended"),
                Err(_) => panic!("not told within 10 s: {seen:?}"),
            }
        }
        seen
    }

    /// Events received so far, without waiting.
    fn drain(&mut self) -> Vec<CoreEvent> {
        let mut out = Vec::new();
        while let Some(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }

    /// The confirmations opened so far, in order.
    fn opened(&mut self) -> Vec<String> {
        self.drain()
            .into_iter()
            .filter_map(|e| match e {
                CoreEvent::PendingOpened(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    /// The backup's view once it no longer runs.
    async fn backup_ends(&self) -> BackupView {
        for _ in 0..1000 {
            if let Some(view) = self
                .core
                .snapshot()
                .instagram_backup
                .filter(|v| v.state != BackupState::Running)
            {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "the backup didn't end: {:?}",
            self.core.snapshot().instagram_backup
        );
    }

    async fn quit(self) {
        tokio::time::timeout(Duration::from_secs(20), self.core.shutdown())
            .await
            .expect("the quit hung")
            .unwrap();
    }
}

/// The files in `dir`, sorted.
fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

async fn start_in(root: tempfile::TempDir, studio: Studio) -> App {
    let studio = Arc::new(studio);
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("settings.json"),
        json!({ "baseDir": root.path().join("dl").to_string_lossy() }).to_string(),
    )
    .unwrap();
    let core = AppCore::start(
        AppPaths {
            data_dir: data,
            downloads_dir: root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            version: "0.0.1".into(),
            opener: Arc::new(NoOpener),
            save_debounce: Duration::from_millis(50),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            instagram: Arc::new(StudioPlatform(studio.clone())),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    let events = core.subscribe();
    App {
        root,
        core,
        events,
        studio,
    }
}

async fn start(studio: Studio) -> App {
    start_in(tempfile::tempdir().unwrap(), studio).await
}

/// A profile's own posts alone (TS `POSTS_ONLY`).
const POSTS_ONLY: ProfileSaveOptions = ProfileSaveOptions {
    highlights: false,
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};

fn ids(found: InstagramFindResult) -> Vec<String> {
    match found {
        InstagramFindResult::Items { items } => items
            .into_iter()
            .map(|i| i.media_id.unwrap_or_default())
            .collect(),
        other => panic!("no items: {other:?}"),
    }
}

// --- Saved ---

/// TS "backs a collection up into its folder and reports its progress": the collections come from the account's
/// saved page, the backup's views come as events, and the snapshot shows the last. Trips holds two carousels: posts
/// done and files saved are told apart.
#[tokio::test(flavor = "multi_thread")]
async fn backs_a_collection_up_into_its_folder_and_reports_its_progress() {
    let mut app = start(Studio::new(false).with_trips(2)).await;
    let CollectionsResult::List { list, error } = app.core.saved_collections(true).await else {
        panic!("signed out");
    };
    assert_eq!(error, None);
    assert_eq!(
        list.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["demo-all", "demo-trips"]
    );
    assert_eq!(app.core.start_backup("demo-trips").await, StartResult::Ok);
    let view = app.backup_ends().await;
    assert_eq!(
        (
            view.state,
            view.name.as_str(),
            view.done,
            view.left,
            view.saved
        ),
        (BackupState::Finished, "Trips", 2, Some(0), 5)
    );
    assert_eq!(
        files_in(&app.dl().join("Instagram").join("Saved").join("Trips")),
        ["31.mp4", "32.jpg", "41.mp4", "42.jpg", "43.jpg"]
    );
    let ended = |e: &CoreEvent| matches!(e, CoreEvent::InstagramBackup(v) if v.state != BackupState::Running);
    let told: Vec<BackupView> = app
        .events_until(|seen| seen.iter().any(ended))
        .await
        .into_iter()
        .filter_map(|e| match e {
            CoreEvent::InstagramBackup(view) => Some(*view),
            _ => None,
        })
        .collect();
    assert!(told.iter().any(|v| v.state == BackupState::Running));
    assert_eq!(told.last(), Some(&view));
    app.quit().await;
}

/// TS "backs up only the owner's collections, one at a time", and Continue with nothing to continue.
#[tokio::test(flavor = "multi_thread")]
async fn backs_up_only_the_owners_collections_one_at_a_time() {
    let app = start(Studio::new(false).held()).await;
    assert_eq!(
        app.core.continue_backup().await,
        StartResult::failed("There is no backup to continue.")
    );
    app.core.saved_collections(true).await;
    assert_eq!(
        app.core.start_backup("demo-all").await,
        StartResult::refused(
            "Only your own collections can be backed up.",
            StartReason::Error
        )
    );
    assert_eq!(app.core.start_backup("demo-trips").await, StartResult::Ok);
    assert_eq!(
        app.core.start_backup("demo-trips").await,
        StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
    );
    app.core.stop_backup().await;
    let view = app.backup_ends().await;
    assert_eq!(view.state, BackupState::Stopped);
    // Continue goes on with it
    app.studio.cdn.let_go();
    assert_eq!(app.core.continue_backup().await, StartResult::Ok);
    assert_eq!(app.backup_ends().await.state, BackupState::Finished);
    app.quit().await;
}

/// TS "estimates a backup from the posts loaded so far": a collection of 10 with 2 posts loaded (a video and a photo,
/// then a video and two photos) is estimated at 10 × (2 videos + 3 photos) / 2; the plan is read off the UI's thread.
#[tokio::test(flavor = "multi_thread")]
async fn estimates_a_backup_from_the_posts_loaded_so_far() {
    let app = start(Studio::new(false).with_trips(10)).await;
    app.core.saved_collections(true).await;
    let source = SavedSource::Collection {
        id: "demo-trips".into(),
    };
    let SavedPageResult::Page { page } = app.core.saved_page(source, None).await else {
        panic!("no page");
    };
    assert_eq!(page.posts.len(), 2);
    let plan = app.core.backup_plan("demo-trips").await;
    assert_eq!(
        (plan.count, plan.bytes, plan.large, plan.resumes),
        (
            Some(10),
            Some(10.0 * (2.0 * 8_000_000.0 + 3.0 * 600_000.0) / 2.0),
            false,
            false
        )
    );
    assert!(plan.free_bytes.is_some_and(|free| free > 0));
    app.quit().await;
}

/// TS "opens picked posts in the picker, their items in pick order, without reading a page".
#[tokio::test(flavor = "multi_thread")]
async fn opens_saved_picks_in_the_picker_their_items_in_pick_order_without_reading_a_page() {
    let mut app = start(Studio::new(false)).await;
    let SavedPageResult::Page { page } = app.core.saved_page(SavedSource::All, None).await else {
        panic!("no page");
    };
    assert_eq!(
        page.posts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["d1", "d2", "d3"]
    );
    assert_eq!(
        app.core
            .open_saved_picks(vec!["d2".into(), "d1".into()])
            .await,
        Ok(())
    );
    let opened = app.opened();
    assert_eq!(opened.len(), 1);
    let pending = app.core.get_pending_instagram(&opened[0]).unwrap();
    assert_eq!(
        pending.link,
        InstagramLink::Saved {
            username: "demo.user".into()
        }
    );
    assert_eq!(
        pending.page_url,
        "https://www.instagram.com/demo.user/saved/"
    );
    assert_eq!(
        PathBuf::from(&pending.default_dir),
        app.dl().join("Instagram")
    );
    assert_eq!(pending.keeps_folder, None);
    let found = app.core.find_instagram(&opened[0]).await;
    assert_eq!(ids(found), ["d2", "d1a", "d1b"]);
    assert!(app.studio.pages.looked.lock().unwrap().is_empty());
    // posts never served pick nothing
    assert_eq!(
        app.core.open_saved_picks(vec!["nope".into()]).await,
        Err("Nothing was picked.".to_string())
    );
    assert!(app.opened().is_empty());
    app.quit().await;
}

// --- profiles ---

/// TS "opens picked posts in the picker, into the profile's own folder".
#[tokio::test(flavor = "multi_thread")]
async fn opens_picked_posts_in_the_picker_into_the_profiles_own_folder() {
    let mut app = start(Studio::new(false)).await;
    let ProfileResult::Profile { profile, .. } = app.core.profile_load("demo.person").await else {
        panic!("no profile");
    };
    assert_eq!(profile.id, "5100000000000000007");
    let SavedPageResult::Page { page } = app.core.profile_page("demo.person", None).await else {
        panic!("no page");
    };
    assert_eq!(page.posts.len(), 3);
    assert_eq!(
        app.core.open_profile_picks("demo.person", Vec::new()).await,
        Err("Nothing was picked.".to_string())
    );
    assert_eq!(
        app.core
            .open_profile_picks("demo.person", vec!["p2".into(), "p1".into()])
            .await,
        Ok(())
    );
    let opened = app.opened();
    assert_eq!(opened.len(), 1);
    let pending = app.core.get_pending_instagram(&opened[0]).unwrap();
    assert_eq!(
        pending.link,
        InstagramLink::Profile {
            username: "demo.person".into()
        }
    );
    assert_eq!(pending.page_url, "https://www.instagram.com/demo.person/");
    assert_eq!(
        PathBuf::from(&pending.default_dir),
        app.dl().join("Instagram").join("demo.person")
    );
    assert_eq!(
        pending.keeps_folder.as_deref(),
        Some("Instagram › demo.person")
    );
    assert_eq!(ids(app.core.find_instagram(&opened[0]).await), ["p2", "p1"]);
    assert!(app.studio.pages.posts_looked().is_empty());
    app.quit().await;
}

/// TS "backs a profile up into its username's folder, keyed by the account's number, and lists it" and "forgets a
/// profile from the list along with its ledger", through the app: the screens hear of the job to its end.
#[tokio::test(flavor = "multi_thread")]
async fn backs_a_profile_up_lists_it_and_forgets_it_along_with_its_ledger() {
    let mut app = start(Studio::new(false)).await;
    app.core.profile_load("demo.person").await;
    assert_eq!(
        app.core
            .start_profile_backup("demo.person", POSTS_ONLY)
            .await,
        StartResult::Ok
    );
    let view = app.backup_ends().await;
    assert_eq!(
        (view.state, view.name.as_str(), view.done, view.saved),
        (BackupState::Finished, "demo.person", 6, 6)
    );
    let folder = app.dl().join("Instagram").join("demo.person");
    assert_eq!(
        files_in(&folder),
        ["p1.png", "p2.png", "p3.png", "p4.png", "p5.png", "p6.png"]
    );
    let ledger = app
        .data_dir()
        .join("instagram-backups")
        .join("profile-5100000000000000007.json");
    assert!(ledger.exists());
    let listed = app.core.instagram_profiles().await;
    assert_eq!(
        listed
            .iter()
            .map(|p| (p.id.as_str(), p.username.as_str(), p.saved))
            .collect::<Vec<_>>(),
        [("5100000000000000007", "demo.person", 6)]
    );
    // the screen heard of its job to its end, and the snapshot shows how it ended
    let mut ended = None;
    for _ in 0..500 {
        ended = app
            .core
            .snapshot()
            .screen_backup
            .filter(|v| v.state != ScreenBackupState::Running);
        if ended.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ended = ended.expect("the screen's job didn't end");
    assert_eq!(
        (ended.username.as_str(), ended.state, ended.ran),
        ("demo.person", ScreenBackupState::Done, true)
    );
    let told = app.screen_told();
    assert_eq!(
        told.first().and_then(|v| v.as_ref().map(|v| v.state)),
        Some(ScreenBackupState::Running)
    );
    assert_eq!(told.last(), Some(&Some(ended)));
    assert_eq!(
        app.core
            .remove_instagram_profile("5100000000000000007")
            .await,
        Ok(())
    );
    assert!(app.core.instagram_profiles().await.is_empty());
    assert!(!ledger.exists());
    // its files stay
    assert_eq!(files_in(&folder).len(), 6);
    app.quit().await;
}

/// TS "doesn't download a picked post again that is already in the profile's folder".
#[tokio::test(flavor = "multi_thread")]
async fn doesnt_download_a_picked_post_again_that_is_already_in_the_profiles_folder() {
    let mut app = start(Studio::new(false)).await;
    app.core.profile_load("demo.person").await;
    app.core
        .start_profile_backup("demo.person", POSTS_ONLY)
        .await;
    app.backup_ends().await;
    app.core.profile_page("demo.person", None).await;
    app.drain();
    app.core
        .open_profile_picks("demo.person", vec!["p1".into(), "p2".into()])
        .await
        .unwrap();
    let all = app.opened().remove(0);
    app.core.find_instagram(&all).await;
    assert_eq!(
        app.core
            .confirm_instagram(&all, Vec::new(), Mode::Now)
            .await,
        Err("These are already in Instagram › demo.person.".to_string())
    );
    assert!(app.core.snapshot().downloads.is_empty());
    let folder = app.dl().join("Instagram").join("demo.person");
    std::fs::remove_file(folder.join("p2.png")).unwrap();
    app.core
        .open_profile_picks("demo.person", vec!["p1".into(), "p2".into()])
        .await
        .unwrap();
    let some = app.opened().remove(0);
    app.core.find_instagram(&some).await;
    assert_eq!(
        app.core
            .confirm_instagram(&some, Vec::new(), Mode::Now)
            .await,
        Ok(())
    );
    let names: Vec<String> = app
        .core
        .snapshot()
        .downloads
        .into_iter()
        .map(|d| d.record.filename)
        .collect();
    assert_eq!(names, ["p2.png"]);
    app.quit().await;
}

/// TS "says why a backup can't start", through the app's commands: a screen's profile backup is answered with the
/// error its job ended with; Saved's and the Highlights tab's own backups are refused while the screen's job runs.
#[tokio::test(flavor = "multi_thread")]
async fn says_why_a_backup_cant_start() {
    let app = start(Studio::new(false).held()).await;
    app.core.saved_collections(true).await;
    assert_eq!(
        app.core.start_profile_backup("nobody", POSTS_ONLY).await,
        StartResult::failed(profile_showed_nothing("nobody"))
    );
    assert_eq!(
        app.core
            .start_profile_backup("demo.locked", POSTS_ONLY)
            .await,
        StartResult::failed("This account is private.")
    );
    assert_eq!(
        app.core
            .start_highlights_backup("demo.plain", true, true)
            .await,
        StartResult::refused("This profile has no highlights.", StartReason::Empty)
    );
    assert_eq!(
        app.core
            .start_highlights_backup("demo.person", false, false)
            .await,
        StartResult::refused("Pick photos, videos or both.", StartReason::Error)
    );
    // the pages opened only for those are closed again
    let mut closed = app.studio.pages.until_closed(3).await;
    closed.sort();
    assert_eq!(closed, ["demo.locked", "demo.plain", "nobody"]);
    assert_eq!(
        app.core
            .start_profile_backup("demo.person", POSTS_ONLY)
            .await,
        StartResult::Ok
    );
    let busy = StartResult::refused(BACKUP_RUNNING, StartReason::Busy);
    assert_eq!(
        app.core
            .start_profile_backup("demo.person", POSTS_ONLY)
            .await,
        StartResult::failed(BACKUP_RUNNING)
    );
    assert_eq!(
        app.core
            .start_highlights_backup("demo.person", true, true)
            .await,
        busy
    );
    assert_eq!(app.core.start_backup("demo-trips").await, busy);
    app.core.stop_backup().await;
    app.quit().await;
}

/// TS "keeps a backed-up profile's page open until its backup ends, even when another profile opens", and
/// `closeProfile`: the screen's page goes when the screen closes, a backup's when the backup ends.
#[tokio::test(flavor = "multi_thread")]
async fn closes_the_screens_page_but_not_a_running_backups() {
    let app = start(Studio::new(false).held()).await;
    let pages = &app.studio.pages;
    app.core.profile_load("demo.person").await;
    app.core
        .start_profile_backup("demo.person", POSTS_ONLY)
        .await;
    app.core.profile_load("demo.plain").await;
    assert!(pages.closed().is_empty());
    app.core.close_profile("demo.plain").await;
    assert_eq!(pages.until_closed(1).await, ["demo.plain"]);
    app.core.stop_backup().await;
    assert_eq!(pages.until_closed(2).await, ["demo.plain", "demo.person"]);
    app.quit().await;
}

/// TS "opens the profile's page afresh with the session on the screen's next load once signed in, its grid paging
/// on until then": the sign-in through the app lets the page seen signed out go at the next load.
#[tokio::test(flavor = "multi_thread")]
async fn opens_the_profiles_page_afresh_with_the_session_on_the_screens_next_load_once_signed_in() {
    let app = start(Studio::new(true)).await;
    let pages = &app.studio.pages;
    let ProfileResult::Profile { limited, .. } = app.core.profile_load("demo.open").await else {
        panic!("no profile");
    };
    assert_eq!(limited, Some(true));
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::Page { .. }
    ));
    assert!(pages.closed().is_empty());
    app.core.profile_load("demo.open").await;
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), Vec::new()),
            ("demo.open".to_string(), vec!["sessionid".to_string()])
        ]
    );
    app.quit().await;
}

/// TS: a sign-out clears the pages' shared partition (`clearStorageData`), so the screen's page reads signed out at
/// once. Here the page opened with the session is let go (closed, once): the grid reads as signed out, and the next
/// load opens a new page without the session.
#[tokio::test(flavor = "multi_thread")]
async fn lets_go_of_the_screens_page_opened_with_the_session_when_signed_out() {
    let app = start(Studio::new(false)).await;
    let pages = &app.studio.pages;
    assert!(matches!(
        app.core.profile_load("demo.open").await,
        ProfileResult::Profile { .. }
    ));
    assert_eq!(app.core.instagram_sign_out().await, Ok(()));
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::SignedOut
    ));
    assert!(matches!(
        app.core.profile_load("demo.open").await,
        ProfileResult::Profile { .. }
    ));
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), vec!["sessionid".to_string()]),
            ("demo.open".to_string(), Vec::new())
        ]
    );
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::Page { .. }
    ));
    assert_eq!(pages.closed(), ["demo.open"]);
    app.quit().await;
}

/// A backup running from the screen's page at a sign-out: the sign-out stops it, and its page goes (once) when it
/// has ended; a backup started afresh opens a page of its own without the session.
#[tokio::test(flavor = "multi_thread")]
async fn lets_go_of_a_running_backups_page_opened_with_the_session_when_signed_out() {
    let app = start(Studio::new(false).held()).await;
    let pages = &app.studio.pages;
    app.core.profile_load("demo.open").await;
    assert_eq!(
        app.core.start_profile_backup("demo.open", POSTS_ONLY).await,
        StartResult::Ok
    );
    assert_eq!(app.core.instagram_sign_out().await, Ok(()));
    assert_eq!(app.backup_ends().await.state, BackupState::Stopped);
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert_eq!(
        app.core.start_profile_backup("demo.open", POSTS_ONLY).await,
        StartResult::Ok
    );
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), vec!["sessionid".to_string()]),
            ("demo.open".to_string(), Vec::new())
        ]
    );
    app.core.stop_backup().await;
    assert_eq!(pages.until_closed(2).await, ["demo.open", "demo.open"]);
    app.quit().await;
}

/// The profile's page and its cookies, after a sign-out: it is closed once, and the screen's next load opens a page
/// without the session, whose grid pages.
async fn reads_on_without_the_session(app: &App) {
    let pages = &app.studio.pages;
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert!(matches!(
        app.core.profile_load("demo.open").await,
        ProfileResult::Profile { .. }
    ));
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::Page { .. }
    ));
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), vec!["sessionid".to_string()]),
            ("demo.open".to_string(), Vec::new())
        ]
    );
    assert_eq!(pages.closed(), ["demo.open"]);
}

/// A backup started from the screen's page in a sign-out's gap (the session cleared, the pages not yet let go; the
/// sign-out's stop of the backups came before it): the sign-out stops it too, and its page goes when it has ended.
#[tokio::test(flavor = "multi_thread")]
async fn stops_a_backup_started_from_the_screens_page_in_the_sign_outs_gap() {
    let app = start(Studio::new(false).held()).await;
    app.core.profile_load("demo.open").await;
    app.studio.sign_out.hold();
    let signing_out = tokio::spawn({
        let core = app.core.clone();
        async move { core.instagram_sign_out().await }
    });
    app.studio.sign_out.until_waited_on(1).await;
    assert_eq!(
        app.core.start_profile_backup("demo.open", POSTS_ONLY).await,
        StartResult::Ok
    );
    app.studio.sign_out.open();
    assert_eq!(signing_out.await.unwrap(), Ok(()));
    assert_eq!(app.backup_ends().await.state, BackupState::Stopped);
    reads_on_without_the_session(&app).await;
    app.quit().await;
}

/// A backup whose start opened its page with the session before a sign-out, and kept it after: it is stopped as it
/// starts, and its page goes when it has ended.
#[tokio::test(flavor = "multi_thread")]
async fn stops_a_backup_that_kept_a_page_opened_with_the_session_before_the_sign_out() {
    let app = start(Studio::new(false).held()).await;
    let loading = app.studio.pages.hold_open(1);
    let starting = tokio::spawn({
        let core = app.core.clone();
        async move { core.start_profile_backup("demo.open", POSTS_ONLY).await }
    });
    loading.until_waited_on(1).await;
    assert_eq!(app.core.instagram_sign_out().await, Ok(()));
    loading.open();
    assert_eq!(starting.await.unwrap(), StartResult::Ok);
    assert_eq!(app.backup_ends().await.state, BackupState::Stopped);
    reads_on_without_the_session(&app).await;
    app.quit().await;
}

/// Signed out, then signed in again elsewhere (Saved) while the profile stays on the screen: its grid's next page
/// opens the profile afresh with the new session, as the TS's page read on with the partition's new cookies.
#[tokio::test(flavor = "multi_thread")]
async fn pages_on_with_the_new_session_when_signed_in_again_after_a_sign_out() {
    let app = start(Studio::new(false)).await;
    let pages = &app.studio.pages;
    app.core.profile_load("demo.open").await;
    assert_eq!(app.core.instagram_sign_out().await, Ok(()));
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::Page { .. }
    ));
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), vec!["sessionid".to_string()]),
            ("demo.open".to_string(), vec!["sessionid".to_string()])
        ]
    );
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::Page { .. }
    ));
    assert_eq!(pages.opened().len(), 2);
    app.quit().await;
}

/// TS "backs up from a page of its own with the session when signed in after the screen opened the profile signed
/// out": the backup's page goes with it; the screen's stays until its next load.
#[tokio::test(flavor = "multi_thread")]
async fn backs_up_from_a_page_of_its_own_with_the_session_when_signed_in_after_the_screen_opened_the_profile_signed_out()
 {
    let app = start(Studio::new(true)).await;
    let pages = &app.studio.pages;
    app.core.profile_load("demo.open").await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert_eq!(
        app.core.start_profile_backup("demo.open", POSTS_ONLY).await,
        StartResult::Ok
    );
    let view = app.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), Vec::new()),
            ("demo.open".to_string(), vec!["sessionid".to_string()])
        ]
    );
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert!(matches!(
        app.core.profile_page("demo.open", Some("1".into())).await,
        SavedPageResult::Page { .. }
    ));
    app.quit().await;
}

/// A post's own page landing on the login wall.
fn wall_on_do2(link: &InstagramLink) -> Option<FindOutcome> {
    match link {
        InstagramLink::Post { code } if code == "DO2" => Some(FindOutcome::SignedOut { at: None }),
        _ => None,
    }
}

/// TS "opens no picker with part of the picks when Instagram pushes back partway": without a session, the login
/// wall on a post's page holds the account; with one, the session expired.
#[tokio::test(flavor = "multi_thread")]
async fn opens_no_picker_with_part_of_the_picks_when_instagram_pushes_back_partway() {
    let mut app = start(Studio::new(true)).await;
    app.studio.pages.instead(wall_on_do2);
    app.core.profile_load("demo.open").await;
    app.core.profile_page("demo.open", None).await;
    app.drain();
    let picks = || vec!["DO1-post".to_string(), "DO2-post".to_string()];
    assert_eq!(
        app.core.open_profile_picks("demo.open", picks()).await,
        Err(SLOW_DOWN.to_string())
    );
    assert_eq!(app.studio.pages.posts_looked(), ["DO1", "DO2"]);
    assert!(app.opened().is_empty());
    // the account is held: nothing more is asked
    assert_eq!(
        app.core
            .open_profile_picks("demo.open", vec!["DO1-post".into()])
            .await,
        Err(SLOW_DOWN.to_string())
    );
    assert_eq!(app.studio.pages.posts_looked().len(), 2);
    app.quit().await;
    // with a session (the demo's clock can't wait the hold out: a run of its own)
    let mut app = start(Studio::new(false)).await;
    app.studio.pages.instead(wall_on_do2);
    app.core.profile_load("demo.open").await;
    app.core.profile_page("demo.open", None).await;
    app.drain();
    assert_eq!(
        app.core.open_profile_picks("demo.open", picks()).await,
        Err("Instagram signed TurboDL out. Sign in to Instagram again.".to_string())
    );
    assert!(app.opened().is_empty());
    // nothing is held: the next pick is read
    assert_eq!(
        app.core
            .open_profile_picks("demo.open", vec!["DO1-post".into()])
            .await,
        Ok(())
    );
    app.quit().await;
}

// --- highlights ---

/// TS "opens the picked highlights' stories in the picker, in pick order, into the highlights folder", "skips a
/// highlight that shows nothing, and says so when none could be read" and "answers signed out when a highlight's
/// page is Instagram's sign-in page".
#[tokio::test(flavor = "multi_thread")]
async fn opens_the_picked_highlights_stories_in_the_picker_in_pick_order_into_the_highlights_folder()
 {
    let mut app = start(Studio::new(false)).await;
    app.studio.pages.instead(|link| match link {
        InstagramLink::Highlight { id } if id == "17900000000000004" => Some(FindOutcome::Nothing),
        _ => None,
    });
    app.core.profile_load("demo.person").await;
    for id in ["17900000000000003", "17900000000000002"] {
        assert_eq!(
            app.core.load_highlight("demo.person", id).await,
            HighlightResult::Stories { count: 2 }
        );
    }
    assert_eq!(
        app.core
            .load_highlight("demo.person", "17900000000000004")
            .await,
        HighlightResult::Nothing
    );
    assert_eq!(
        app.core
            .load_highlight("demo.person", "17900000000000099")
            .await,
        HighlightResult::SignedOut
    );
    app.drain();
    let picked = [
        "17900000000000003",
        "17900000000000004",
        "17900000000000002",
    ];
    assert_eq!(
        app.core
            .open_highlight_picks("demo.person", picked.map(String::from).to_vec())
            .await,
        Ok(())
    );
    let opened = app.opened();
    assert_eq!(opened.len(), 1);
    let pending = app.core.get_pending_instagram(&opened[0]).unwrap();
    assert_eq!(
        pending.link,
        InstagramLink::Highlight {
            id: "17900000000000003".into()
        }
    );
    assert_eq!(
        pending.page_url,
        "https://www.instagram.com/stories/highlights/17900000000000003/"
    );
    assert_eq!(
        PathBuf::from(&pending.default_dir),
        app.dl()
            .join("Instagram")
            .join("demo.person")
            .join("Highlights")
    );
    assert_eq!(
        pending.keeps_folder.as_deref(),
        Some("Instagram › demo.person · Highlights")
    );
    assert_eq!(
        ids(app.core.find_instagram(&opened[0]).await),
        [
            "h17900000000000003-1",
            "h17900000000000003-2",
            "h17900000000000002-1",
            "h17900000000000002-2"
        ]
    );
    assert_eq!(
        app.core
            .open_highlight_picks("demo.person", vec!["17900000000000004".into()])
            .await,
        Err("Couldn't read these highlights.".to_string())
    );
    assert!(app.opened().is_empty());
    app.quit().await;
}

/// TS "backs every highlight up into its folder, by story, counting highlights", through the app, with the plans
/// the confirmations show.
#[tokio::test(flavor = "multi_thread")]
async fn backs_every_highlight_up_into_its_folder_by_story_counting_highlights() {
    let app = start(Studio::new(false)).await;
    app.core.profile_load("demo.person").await;
    let plan = app.core.highlights_backup_plan("demo.person").await;
    assert_eq!((plan.count, plan.resumes), (Some(2), false));
    assert_eq!(
        app.core
            .start_highlights_backup("demo.person", true, true)
            .await,
        StartResult::Ok
    );
    let view = app.backup_ends().await;
    assert_eq!(
        (
            view.state,
            view.name.as_str(),
            view.done,
            view.left,
            view.saved
        ),
        (
            BackupState::Finished,
            "demo.person · Highlights",
            2,
            Some(0),
            4
        )
    );
    let folder = app
        .dl()
        .join("Instagram")
        .join("demo.person")
        .join("Highlights");
    assert_eq!(files_in(&folder).len(), 4);
    assert_eq!(app.studio.cdn.fetched().len(), 4);
    let ledger = app
        .data_dir()
        .join("instagram-backups")
        .join("highlights-5100000000000000007.json");
    assert!(ledger.exists());
    let plan = app.core.profile_backup_plan("demo.person").await;
    assert_eq!(plan.count, Some(6));
    app.quit().await;
}

// --- no browser ---

/// The saved page couldn't be opened: no browser.
struct NoBrowserCollections;

#[async_trait]
impl CollectionsSource for NoBrowserCollections {
    async fn collections(
        &self,
        _username: &str,
        _cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<turbodl_core::instagram::saved::SavedCollection>>, String> {
        Err(NO_BROWSER.to_string())
    }
}

/// Without a browser no page opens: every path says why, where the TS gives its answer (the collections' error, a
/// pick's, a highlight's, a backup's, a profile's load).
#[tokio::test(flavor = "multi_thread")]
async fn says_on_every_path_that_no_browser_could_be_opened() {
    let studio = Studio {
        collections: Some(Arc::new(NoBrowserCollections)),
        ..Studio::new(false)
    };
    let mut app = start(studio).await;
    app.studio
        .pages
        .instead(|_| Some(FindOutcome::Failed(NO_BROWSER.to_string())));
    assert_eq!(
        app.core.saved_collections(true).await,
        CollectionsResult::List {
            list: Vec::new(),
            error: Some(NO_BROWSER.to_string())
        }
    );
    app.core.profile_load("demo.open").await;
    app.core.profile_page("demo.open", None).await;
    app.drain();
    assert_eq!(
        app.core
            .open_profile_picks("demo.open", vec!["DO1-post".into()])
            .await,
        Err(NO_BROWSER.to_string())
    );
    assert!(app.opened().is_empty());
    assert_eq!(
        app.core
            .load_highlight("demo.person", "17900000000000002")
            .await,
        HighlightResult::Failed {
            message: NO_BROWSER.to_string()
        }
    );
    // the backup starts (its profile's page opened), and fails at its first post's page, saying why
    assert_eq!(
        app.core.start_profile_backup("demo.open", POSTS_ONLY).await,
        StartResult::Ok
    );
    let view = app.backup_ends().await;
    assert_eq!(
        (view.state, view.error.as_deref()),
        (BackupState::Failed, Some(NO_BROWSER))
    );
    // a profile's own page that can't be opened
    *app.studio.pages.fails.lock().unwrap() = Some(NO_BROWSER.to_string());
    assert_eq!(
        app.core.profile_load("demo.plain").await,
        ProfileResult::Failed {
            message: NO_BROWSER.to_string()
        }
    );
    app.quit().await;
}

// --- profile lists ---

const WAIT_PROBLEM: &str = "Waits are whole minutes from 0 to 1440, the most at least the least.";
const NO_PART: &str = "Pick at least one of posts, highlights and tagged posts.";
/// Nothing of a profile ticked (TS `NOTHING`).
const NOTHING: ProfileSaveOptions = ProfileSaveOptions {
    posts: false,
    highlights: false,
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};

/// A list of `usernames` as the dialog sends it (TS `list`): posts only, no wait.
fn list(usernames: &[&str]) -> ListStart {
    ListStart {
        name: "friends.txt".into(),
        usernames: usernames.iter().map(|u| u.to_string()).collect(),
        options: POSTS_ONLY,
        wait: ListWait { min: 0, max: 0 },
    }
}

/// The settings' save options as a profile's (the same fields).
fn remembered(settings: &turbodl_core::settings::Settings) -> ProfileSaveOptions {
    let s = settings.instagram_save;
    ProfileSaveOptions {
        posts: s.posts,
        highlights: s.highlights,
        tagged: s.tagged,
        photos: s.photos,
        videos: s.videos,
    }
}

fn list_file(app: &App) -> PathBuf {
    app.data_dir().join("instagram-profile-list.json")
}

impl App {
    /// The list once it no longer goes on by itself.
    async fn list_ends(&self) -> ProfileListView {
        for _ in 0..1000 {
            let list = self.core.snapshot().profile_list;
            if let Some(list) = list.filter(|l| {
                !matches!(
                    l.state,
                    ListState::Running | ListState::Waiting | ListState::SlowedDown
                )
            }) {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the list goes on: {:?}", self.core.snapshot().profile_list);
    }

    /// The lists told so far, and the notices.
    fn list_told(&mut self) -> (Vec<Option<ProfileListView>>, Vec<String>) {
        let (mut lists, mut notices) = (Vec::new(), Vec::new());
        for event in self.drain() {
            match event {
                CoreEvent::ProfileList(list) => lists.push(list.map(|l| *l)),
                CoreEvent::ListNotice(text) => notices.push(text),
                _ => {}
            }
        }
        (lists, notices)
    }

    /// The Instagram jobs, newest first: their addresses and states.
    fn jobs(&self) -> Vec<(String, JobState)> {
        self.core
            .jobs()
            .into_iter()
            .map(|j| (j.url, j.state))
            .collect()
    }
}

/// Notifications shown, as the system would show them.
#[derive(Default)]
struct Shown(Mutex<Vec<(String, String)>>);

impl Notifier for Shown {
    fn notify(&self, title: &str, body: &str) {
        self.0
            .lock()
            .unwrap()
            .push((title.to_string(), body.to_string()));
    }
}

fn row(
    username: &str,
    state: ListRowState,
    files: Option<u64>,
    fetched: Option<u64>,
) -> ProfileListRow {
    ProfileListRow {
        username: username.into(),
        state,
        note: None,
        files,
        fetched,
    }
}

/// TS "runs a list of two profiles through profile jobs and finishes", through the app: every change told, the
/// notice shown whatever `notifyOnComplete` says, its wait and options remembered for the next list, and files
/// already in place counted as saved, not fetched.
#[tokio::test(flavor = "multi_thread")]
async fn runs_a_list_of_two_profiles_through_profile_jobs_and_finishes() {
    let mut app = start(Studio::new(false)).await;
    app.core
        .update_settings(json!({ "notifyOnComplete": false }))
        .await;
    let shown = Arc::new(Shown::default());
    let follower = follow_completions(app.core.clone(), shown.clone());
    app.drain();
    // the names as Instagram's addresses have them
    assert_eq!(
        app.core
            .start_profile_list(list(&["Demo.Person", "@demo.plain"]))
            .await,
        Ok(())
    );
    let view = app.list_ends().await;
    assert_eq!(
        view,
        ProfileListView {
            name: "friends.txt".into(),
            rows: vec![
                // files: what the Profiles list says each one's backups saved; fetched: this run's new files
                row("demo.person", ListRowState::Done, Some(6), Some(6)),
                row("demo.plain", ListRowState::Done, Some(3), Some(3)),
            ],
            index: 2,
            state: ListState::Finished,
            next_at: None,
            message: None,
            options: POSTS_ONLY,
            wait: ListWait { min: 0, max: 0 },
            progress: None,
        }
    );
    assert_eq!(
        files_in(&app.dl().join("Instagram").join("demo.plain")),
        ["p1.png", "p2.mp4", "p3.png"]
    );
    // ordinary profile jobs, one per profile, none of them the screen's
    assert_eq!(
        app.jobs(),
        [
            (
                "https://www.instagram.com/demo.plain/".to_string(),
                JobState::Done
            ),
            (
                "https://www.instagram.com/demo.person/".to_string(),
                JobState::Done
            ),
        ]
    );
    // the Profiles list, newest run first
    let listed = app.core.instagram_profiles().await;
    assert_eq!(
        listed
            .iter()
            .map(|p| (p.username.as_str(), p.saved))
            .collect::<Vec<_>>(),
        [("demo.plain", 3), ("demo.person", 6)]
    );
    let snapshot = app.core.snapshot();
    assert_eq!(snapshot.screen_backup, None);
    assert_eq!(snapshot.profile_list.as_ref(), Some(&view));
    // its wait and options are what the next list starts with
    assert_eq!(snapshot.settings.list_wait.min, 0);
    assert_eq!(snapshot.settings.list_wait.max, 0);
    assert_eq!(remembered(&snapshot.settings), POSTS_ONLY);
    let events = app
        .events_until(|seen| {
            let notice = seen.iter().any(|e| matches!(e, CoreEvent::ListNotice(_)));
            let finished = seen.iter().any(
                |e| matches!(e, CoreEvent::ProfileList(Some(l)) if l.state == ListState::Finished),
            );
            notice && finished
        })
        .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CoreEvent::Settings(s) if s.list_wait.max == 0))
    );
    // every change told
    let lists: Vec<Option<ProfileListView>> = events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::ProfileList(list) => Some(list.as_deref().cloned()),
            _ => None,
        })
        .collect();
    let first = lists[0].as_ref().unwrap();
    assert_eq!(
        (first.name.as_str(), first.state, first.index),
        ("friends.txt", ListState::Running, 0)
    );
    let row_states: Vec<String> = lists
        .iter()
        .map(|l| {
            let rows = l.as_ref().unwrap().rows.iter();
            rows.map(|r| format!("{:?}", r.state))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert!(
        row_states.contains(&"Running Waiting".to_string()),
        "{row_states:?}"
    );
    assert!(
        row_states.contains(&"Done Running".to_string()),
        "{row_states:?}"
    );
    assert_eq!(lists.last(), Some(&Some(view)));
    let notices: Vec<&CoreEvent> = events
        .iter()
        .filter(|e| matches!(e, CoreEvent::ListNotice(_)))
        .collect();
    assert_eq!(
        notices,
        [&CoreEvent::ListNotice(
            "Profile list finished: 2 backed up, 0 skipped.".into()
        )]
    );
    for _ in 0..500 {
        if !shown.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *shown.0.lock().unwrap(),
        [(
            "Profile list finished".to_string(),
            "2 backed up, 0 skipped.".to_string()
        )]
    );
    follower.abort();

    // files already in place count as saved, not as fetched: its ledger forgotten, its files kept
    app.core
        .remove_instagram_profile("5100000000000000007")
        .await
        .unwrap();
    assert_eq!(app.core.close_profile_list().await, Ok(()));
    assert_eq!(
        app.core.start_profile_list(list(&["demo.person"])).await,
        Ok(())
    );
    let again = app.list_ends().await;
    assert_eq!(
        (again.state, again.rows),
        (
            ListState::Finished,
            vec![row("demo.person", ListRowState::Done, Some(6), Some(0))]
        )
    );
    app.quit().await;
}

/// TS "stops the list when its running backup is stopped from the screen": the screen's Stop through the app
/// stops the list's backup, so the list stops; Continue goes on from that profile.
#[tokio::test(flavor = "multi_thread")]
async fn stops_the_list_when_its_running_backup_is_stopped_from_the_screen() {
    let mut app = start(Studio::new(false).held()).await;
    assert_eq!(
        app.core
            .start_profile_list(list(&["demo.person", "demo.plain"]))
            .await,
        Ok(())
    );
    for _ in 0..500 {
        if app
            .core
            .snapshot()
            .instagram_backup
            .is_some_and(|b| b.state == BackupState::Running)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let running = app.core.snapshot().instagram_backup.unwrap();
    assert_eq!(
        (running.kind, running.name.as_str(), running.state),
        (BackupKind::Profile, "demo.person", BackupState::Running)
    );
    app.core.stop_backup().await;
    let stopped = app.list_ends().await;
    assert_eq!((stopped.state, stopped.index), (ListState::Stopped, 0));
    assert_eq!(
        stopped.rows,
        [
            row("demo.person", ListRowState::Waiting, None, None),
            row("demo.plain", ListRowState::Waiting, None, None)
        ]
    );
    let jobs = app.core.jobs();
    assert_eq!(
        jobs.iter().map(|j| (j.state, j.reason)).collect::<Vec<_>>(),
        [(JobState::Cancelled, Some(JobReason::Stopped))]
    );
    assert!(app.list_told().1.is_empty());
    // Continue goes on from that profile
    app.studio.cdn.let_go();
    assert_eq!(app.core.continue_profile_list().await, Ok(()));
    let finished = app.list_ends().await;
    assert_eq!(
        (finished.state, finished.rows),
        (
            ListState::Finished,
            vec![
                row("demo.person", ListRowState::Done, Some(6), Some(6)),
                row("demo.plain", ListRowState::Done, Some(3), Some(3))
            ]
        )
    );
    assert_eq!(app.core.jobs().len(), 3);
    app.quit().await;
}

/// TS "reads a list's .txt, and says why it can't".
#[tokio::test(flavor = "multi_thread")]
async fn reads_a_lists_txt_and_says_why_it_cant() {
    let app = start(Studio::new(false)).await;
    let root = app.root.path();
    let file = root.join("friends.txt");
    std::fs::write(
        &file,
        "\u{feff}sample.user\r\n@Other.User\r\nnot a name!\r\n",
    )
    .unwrap();
    assert_eq!(
        app.core.read_profile_list(&file).await,
        Ok(ProfileListText {
            name: "friends.txt".into(),
            list: ParsedProfileList {
                usernames: vec!["sample.user".into(), "other.user".into()],
                invalid: vec![InvalidLine {
                    line: 3,
                    text: "not a name!".into()
                }],
                too_many: false,
            },
        })
    );
    // .txt in any case
    let upper = root.join("FRIENDS.TXT");
    std::fs::write(&upper, "sample.user\n").unwrap();
    assert_eq!(
        app.core.read_profile_list(&upper).await,
        Ok(ProfileListText {
            name: "FRIENDS.TXT".into(),
            list: ParsedProfileList {
                usernames: vec!["sample.user".into()],
                invalid: Vec::new(),
                too_many: false,
            },
        })
    );
    let unreadable = Err("TurboDL couldn't read this file.".to_string());
    assert_eq!(
        app.core.read_profile_list(&root.join("missing.txt")).await,
        unreadable
    );
    // a folder named like a list isn't read
    std::fs::create_dir(root.join("folder.txt")).unwrap();
    assert_eq!(
        app.core.read_profile_list(&root.join("folder.txt")).await,
        unreadable
    );
    // nothing but a .txt is read, whatever it holds
    let not_text = Err("A list of profiles is a .txt file.".to_string());
    let csv = root.join("friends.csv");
    std::fs::write(&csv, "sample.user\n").unwrap();
    assert_eq!(app.core.read_profile_list(&csv).await, not_text);
    assert_eq!(app.core.read_profile_list(root).await, not_text);
    assert_eq!(app.core.read_profile_list(Path::new("")).await, not_text);
    let large = root.join("large.txt");
    std::fs::write(&large, "sample.user\n".repeat(100_000)).unwrap();
    assert_eq!(
        app.core.read_profile_list(&large).await,
        Err("This file is too large for a list of profiles (over 1 MB).".to_string())
    );
    app.quit().await;
}

/// TS "refuses a list with a bad wait or nothing to save": nothing of a refused list runs, is told, kept or
/// remembered. Its `{ min: 1.5 }` case can't be sent here (a wait is whole minutes by its type); JSON input is
/// checked by the core's `wait_problem` (`core/tests/instagram_profile_list.rs` `refuses_everything_else`) and a
/// stored list's by `is_profile_list_view` (`core/tests/profile_lists.rs` `refuses_anything_else`, its `1.5` row).
#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_list_with_a_bad_wait_or_nothing_to_save() {
    let mut app = start(Studio::new(true)).await;
    app.drain();
    let with = |options: ProfileSaveOptions| ListStart {
        options,
        ..list(&["demo.plain"])
    };
    let refused = [
        (
            ListStart {
                wait: ListWait { min: 5, max: 2 },
                ..list(&["demo.plain"])
            },
            WAIT_PROBLEM,
        ),
        (with(NOTHING), NO_PART),
        // signed out, tagged posts can't be saved: ticked alone, there is nothing to save
        (
            with(ProfileSaveOptions {
                tagged: true,
                ..NOTHING
            }),
            NO_PART,
        ),
        (
            with(ProfileSaveOptions {
                photos: false,
                videos: false,
                ..POSTS_ONLY
            }),
            "Pick photos, videos or both.",
        ),
        (list(&[]), "The list has no profiles."),
        (
            list(&["demo.plain", "not a name"]),
            "\"not a name\" isn't a profile.",
        ),
    ];
    for (start, error) in refused {
        assert_eq!(
            app.core.start_profile_list(start).await,
            Err(error.to_string())
        );
    }
    let many: Vec<String> = (0..1001).map(|k| format!("p{k}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(
        app.core.start_profile_list(list(&many)).await,
        Err("A list can hold at most 1,000 profiles.".to_string())
    );
    // a negative check: a short settle, then nothing was started
    tokio::time::sleep(Duration::from_millis(100)).await;
    let snapshot = app.core.snapshot();
    assert_eq!(snapshot.profile_list, None);
    // (the Telegram bot's first status comes in its own time after the start)
    let told = app.drain();
    assert!(
        told.iter().all(|e| matches!(e, CoreEvent::Telegram(_))),
        "{told:?}"
    );
    assert!(app.core.jobs().is_empty());
    assert!(app.studio.pages.opened().is_empty());
    assert!(!list_file(&app).exists());
    // nothing of a refused list is remembered
    assert_eq!(
        (
            snapshot.settings.list_wait.min,
            snapshot.settings.list_wait.max
        ),
        (2, 5)
    );
    assert_eq!(remembered(&snapshot.settings), DEFAULT_SAVE_OPTIONS);
    app.quit().await;
}

/// TS "keeps tagged posts off in a list started signed out, as its dialog shows them, and remembers the tick for a
/// session".
#[tokio::test(flavor = "multi_thread")]
async fn keeps_tagged_posts_off_in_a_list_started_signed_out_and_remembers_the_tick_for_a_session()
{
    let app = start(Studio::new(true)).await;
    let ticked = ProfileSaveOptions {
        tagged: true,
        ..POSTS_ONLY
    };
    assert_eq!(
        app.core
            .start_profile_list(ListStart {
                options: ticked,
                ..list(&["demo.plain"])
            })
            .await,
        Ok(())
    );
    assert_eq!(
        app.core.snapshot().profile_list.map(|l| l.options),
        Some(POSTS_ONLY)
    );
    let view = app.list_ends().await;
    // nothing was ticked that couldn't be saved: no warning
    assert_eq!(
        (view.state, view.options, view.rows),
        (
            ListState::Finished,
            POSTS_ONLY,
            vec![row("demo.plain", ListRowState::Done, Some(3), Some(3))]
        )
    );
    // signed out, Tagged can't be ticked or unticked: what was ticked before is kept
    assert_eq!(remembered(&app.core.snapshot().settings), ticked);
    app.quit().await;
}

/// TS "shows a list kept from before a restart as stopped, runs it on when continued, and forgets it with its file
/// on Close".
#[tokio::test(flavor = "multi_thread")]
async fn shows_a_list_kept_from_before_a_restart_as_stopped_and_forgets_it_with_its_file_on_close()
{
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let stored = json!({
        "name": "friends.txt",
        "rows": [
            { "username": "demo.person", "state": "done", "files": 6, "fetched": 6 },
            { "username": "demo.plain", "state": "running" },
        ],
        "index": 1,
        "state": "running",
        "progress": { "done": 1, "total": 2 },
        "options": POSTS_ONLY,
        "wait": { "min": 0, "max": 0 },
    });
    let file = data.join("instagram-profile-list.json");
    std::fs::write(&file, stored.to_string()).unwrap();
    let mut app = start_in(root, Studio::new(false)).await;
    assert_eq!(
        app.core.snapshot().profile_list,
        Some(ProfileListView {
            name: "friends.txt".into(),
            rows: vec![
                row("demo.person", ListRowState::Done, Some(6), Some(6)),
                row("demo.plain", ListRowState::Waiting, None, None),
            ],
            index: 1,
            state: ListState::Stopped,
            next_at: None,
            message: None,
            options: POSTS_ONLY,
            wait: ListWait { min: 0, max: 0 },
            progress: None,
        })
    );
    // nothing runs by itself (a negative check: a short settle)
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(app.core.jobs().is_empty());
    app.drain();
    assert_eq!(app.core.close_profile_list().await, Ok(()));
    assert_eq!(app.core.snapshot().profile_list, None);
    assert_eq!(app.list_told().0, [None]);
    assert!(!file.exists());

    assert_eq!(
        app.core.start_profile_list(list(&["demo.plain"])).await,
        Ok(())
    );
    let view = app.list_ends().await;
    assert_eq!(
        (view.state, view.rows),
        (
            ListState::Finished,
            vec![row("demo.plain", ListRowState::Done, Some(3), Some(3))]
        )
    );
    assert_eq!(
        app.core.continue_profile_list().await,
        Err("The list has finished.".to_string())
    );
    assert_eq!(app.core.close_profile_list().await, Ok(()));
    // the deletion holds: no write still pending brings the file back (a negative check: a short settle)
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!file.exists());
    assert_eq!(app.list_told().0.last(), Some(&None));
    app.quit().await;
}

/// TS "doesn't continue a list of tagged posts alone without a session": signed in through the app, it goes on.
#[tokio::test(flavor = "multi_thread")]
async fn doesnt_continue_a_list_of_tagged_posts_alone_without_a_session() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let tagged = ProfileSaveOptions {
        tagged: true,
        ..NOTHING
    };
    let stored = json!({
        "name": "friends.txt",
        "rows": [{ "username": "demo.plain", "state": "waiting" }],
        "index": 0,
        "state": "stopped",
        "options": tagged,
        "wait": { "min": 0, "max": 0 },
    });
    std::fs::write(data.join("instagram-profile-list.json"), stored.to_string()).unwrap();
    let app = start_in(root, Studio::new(true)).await;
    assert_eq!(
        app.core.continue_profile_list().await,
        Err(NO_PART.to_string())
    );
    assert_eq!(
        app.core.snapshot().profile_list.map(|l| l.state),
        Some(ListState::Stopped)
    );
    assert!(app.core.jobs().is_empty());
    // signed in, it goes on
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert_eq!(app.core.continue_profile_list().await, Ok(()));
    let view = app.list_ends().await;
    assert_eq!(
        (
            view.state,
            view.rows.iter().map(|r| r.state).collect::<Vec<_>>()
        ),
        (ListState::Finished, vec![ListRowState::Done])
    );
    app.quit().await;
}

/// TS "starts with no list when its file is broken or doesn't hold a list".
#[tokio::test(flavor = "multi_thread")]
async fn starts_with_no_list_when_its_file_is_broken_or_doesnt_hold_a_list() {
    let texts = [
        "{ not json".to_string(),
        json!({ "name": "friends.txt", "rows": "sample.user", "index": 0, "state": "stopped" })
            .to_string(),
        "null".to_string(),
    ];
    for text in texts {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("instagram-profile-list.json"), text).unwrap();
        let app = start_in(root, Studio::new(false)).await;
        assert_eq!(app.core.snapshot().profile_list, None);
        assert_eq!(
            app.core.continue_profile_list().await,
            Err("There is no list.".to_string())
        );
        app.quit().await;
    }
}

// --- a link's request to open a screen ---

/// Sends a link the way the extension does.
async fn link(app: &App, url: &str) {
    let answer = app
        .core
        .handle_download_request(turbodl_core::model::DownloadRequest {
            url: url.into(),
            referrer: None,
            cookies: None,
            user_agent: None,
            filename: None,
            file_size: None,
            mime: None,
            source: turbodl_core::model::CaptureSource::ContextMenu,
            cookie_jar: None,
        })
        .await;
    assert_eq!(answer, turbodl_core::model::DownloadResponse::accepted());
}

/// The screen a link asked for is taken once its screen acts on it (Saved's collections, the profile's load), so a
/// resync no longer brings the main window forward for it; a command for another screen leaves it.
#[tokio::test(flavor = "multi_thread")]
async fn a_links_request_is_taken_once_its_screen_acts_on_it() {
    let app = start(Studio::new(false)).await;
    link(&app, "https://www.instagram.com/demo.person/").await;
    let asked = Some(OpenRequest::Profiles {
        username: "demo.person".into(),
    });
    assert_eq!(app.core.snapshot().open_request, asked);
    app.core.saved_collections(false).await;
    app.core.profile_load("demo.plain").await;
    assert_eq!(app.core.snapshot().open_request, asked);
    app.core.profile_load("Demo.Person").await;
    assert_eq!(app.core.snapshot().open_request, None);

    link(&app, "https://www.instagram.com/demo.user/saved/").await;
    assert_eq!(app.core.snapshot().open_request, Some(OpenRequest::Saved));
    app.core.profile_load("demo.person").await;
    assert_eq!(app.core.snapshot().open_request, Some(OpenRequest::Saved));
    app.core.saved_collections(false).await;
    assert_eq!(app.core.snapshot().open_request, None);
    assert_eq!(app.core.take_open_request(), None);
    app.quit().await;
}

// --- the screens' backup, and signing in meanwhile ---

/// TS "forgets the screen's ended backup once another backup starts": the screens hear the backups' views through
/// the app, so Saved's backup running makes the screen's ended job old news.
#[tokio::test(flavor = "multi_thread")]
async fn forgets_the_screens_ended_backup_once_another_backup_starts() {
    let mut app = start(Studio::new(false)).await;
    app.core.saved_collections(true).await;
    app.core.profile_load("demo.person").await;
    assert_eq!(
        app.core
            .start_profile_backup("demo.person", POSTS_ONLY)
            .await,
        StartResult::Ok
    );
    let done = |e: &CoreEvent| matches!(e, CoreEvent::ScreenBackup(Some(v)) if v.state == ScreenBackupState::Done);
    app.events_until(|seen| seen.iter().any(done)).await;
    app.backup_ends().await;
    assert_eq!(
        app.core.snapshot().screen_backup.map(|v| v.state),
        Some(ScreenBackupState::Done)
    );
    assert_eq!(app.core.start_backup("demo-trips").await, StartResult::Ok);
    let forgotten = |e: &CoreEvent| matches!(e, CoreEvent::ScreenBackup(None));
    app.events_until(|seen| seen.iter().any(forgotten)).await;
    assert_eq!(app.core.snapshot().screen_backup, None);
    app.backup_ends().await;
    app.quit().await;
}

/// TS "keeps a running signed-out backup's page when signed in meanwhile": a sign-in through the app lets the
/// screen's page go only once the backup using it has ended, at the screen's next load.
#[tokio::test(flavor = "multi_thread")]
async fn keeps_a_running_signed_out_backups_page_when_signed_in_meanwhile() {
    let app = start(Studio::new(true).held()).await;
    let pages = &app.studio.pages;
    app.core.profile_load("demo.open").await;
    assert_eq!(
        app.core.start_profile_backup("demo.open", POSTS_ONLY).await,
        StartResult::Ok
    );
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert!(pages.closed().is_empty());
    app.studio.cdn.let_go();
    let view = app.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert_eq!(pages.opened().len(), 1);
    // once that backup ends, the screen's next load opens the profile afresh with the session (a negative check
    // first: a short settle, and the page isn't closed before that load)
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(pages.closed().is_empty());
    app.core.profile_load("demo.open").await;
    assert_eq!(pages.until_closed(1).await, ["demo.open"]);
    assert_eq!(
        pages.opened(),
        [
            ("demo.open".to_string(), Vec::new()),
            ("demo.open".to_string(), vec!["sessionid".to_string()])
        ]
    );
    app.quit().await;
}

/// Without a browser, a list's profile whose posts can't be read fails, its row saying why; the list goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_says_no_browser_could_be_opened() {
    let app = start(Studio::new(true)).await;
    app.studio
        .pages
        .instead(|_| Some(FindOutcome::Failed(NO_BROWSER.to_string())));
    assert_eq!(
        app.core.start_profile_list(list(&["demo.open"])).await,
        Ok(())
    );
    let view = app.list_ends().await;
    assert_eq!(
        (view.state, view.rows),
        (
            ListState::Finished,
            vec![ProfileListRow {
                note: Some(NO_BROWSER.to_string()),
                ..row("demo.open", ListRowState::Failed, None, None)
            }]
        )
    );
    app.quit().await;
}

// --- the screen job's Continue, and the list's own Stop ---

/// Posts, then highlights: the parts a signed-out backup can save (TS `POSTS_AND_HIGHLIGHTS`).
const POSTS_AND_HIGHLIGHTS: ProfileSaveOptions = ProfileSaveOptions {
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};

/// The screens' job once it no longer runs.
async fn screen_job_ends(app: &App) -> ScreenBackupView {
    for _ in 0..1000 {
        if let Some(view) = app
            .core
            .snapshot()
            .screen_backup
            .filter(|v| v.state != ScreenBackupState::Running)
        {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "the screen's job goes on: {:?}",
        app.core.snapshot().screen_backup
    );
}

/// TS "continues the last backup, of whatever kind, even after its profile was left" and "continues a stopped
/// screen backup through every part", through the app: Continue starts the screen's profile job again, which runs
/// its posts (saved before, so fast) and then its highlights.
#[tokio::test(flavor = "multi_thread")]
async fn continues_a_stopped_screen_backup_through_every_part_even_after_its_profile_was_left() {
    let app = start(Studio::new(false).held()).await;
    app.core.profile_load("demo.person").await;
    assert_eq!(
        app.core
            .start_profile_backup("demo.person", POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    app.core.profile_load("demo.plain").await;
    app.core.stop_backup().await;
    assert_eq!(app.backup_ends().await.state, BackupState::Stopped);
    assert_eq!(
        screen_job_ends(&app).await.state,
        ScreenBackupState::Cancelled
    );
    assert_eq!(app.core.continue_backup().await, StartResult::Ok);
    let running = app.core.snapshot().instagram_backup.unwrap();
    assert_eq!(
        (running.kind, running.name.as_str(), running.state),
        (BackupKind::Profile, "demo.person", BackupState::Running)
    );
    app.studio.cdn.let_go();
    let ended = screen_job_ends(&app).await;
    assert_eq!(
        (ended.username.as_str(), ended.state, ended.ran),
        ("demo.person", ScreenBackupState::Done, true)
    );
    let folder = app.dl().join("Instagram").join("demo.person");
    assert_eq!(
        files_in(&folder).len(),
        7,
        "six posts and the Highlights folder"
    );
    assert_eq!(files_in(&folder.join("Highlights")).len(), 4);
    // the job started again: two of them, the newest done
    let jobs = app.core.jobs();
    assert_eq!(
        jobs.iter().map(|j| j.state).collect::<Vec<_>>(),
        [JobState::Done, JobState::Cancelled]
    );
    app.quit().await;
}

/// TS "the list's Stop stops it between a profile's parts, the screen's Stop doesn't", through the app: between
/// the posts' backup and the highlights' (the second page opened waits), the screen's Stop leaves the list's job
/// going, the list's own Stop cancels it and stops the list.
#[tokio::test(flavor = "multi_thread")]
async fn the_lists_stop_stops_it_between_a_profiles_parts_the_screens_stop_doesnt() {
    let app = start(Studio::new(false)).await;
    let pages = app.studio.pages.clone();
    let second = pages.hold_open(2);
    let started = ListStart {
        options: POSTS_AND_HIGHLIGHTS,
        ..list(&["demo.person", "demo.plain"])
    };
    assert_eq!(app.core.start_profile_list(started).await, Ok(()));
    pages.until_opened(2, 0).await;
    // between the parts: the posts' backup finished, no backup runs
    let backup = app.core.snapshot().instagram_backup.unwrap();
    assert_eq!(
        (backup.kind, backup.state),
        (BackupKind::Profile, BackupState::Finished)
    );
    let job = app.core.jobs().remove(0);
    // the screen's Stop: nothing of the screen's goes on
    app.core.stop_backup().await;
    assert_eq!(app.core.jobs()[0].state, JobState::Running);
    let list_now = app.core.snapshot().profile_list.unwrap();
    assert_eq!((list_now.state, list_now.index), (ListState::Running, 0));
    // the list's: polled once, its cancel is in (it then waits for the job in flight) before the held page opens
    let mut stopping = Box::pin(app.core.stop_profile_list());
    assert!(futures_util::poll!(&mut stopping).is_pending());
    second.open();
    tokio::time::timeout(Duration::from_secs(10), stopping)
        .await
        .expect("the list's Stop hung");
    let jobs = app.core.jobs();
    assert_eq!(
        jobs.iter()
            .map(|j| (j.id.as_str(), j.state))
            .collect::<Vec<_>>(),
        [(job.id.as_str(), JobState::Cancelled)]
    );
    let stopped = app.core.snapshot().profile_list.unwrap();
    assert_eq!(
        (stopped.state, stopped.index, stopped.rows),
        (
            ListState::Stopped,
            0,
            vec![
                row("demo.person", ListRowState::Waiting, None, None),
                row("demo.plain", ListRowState::Waiting, None, None)
            ]
        )
    );
    let highlights = app
        .dl()
        .join("Instagram")
        .join("demo.person")
        .join("Highlights");
    assert!(files_in(&highlights).is_empty());
    app.quit().await;
}

// --- quitting ---

const QUITTING: &str = "TurboDL is quitting.";

/// Quits, and says how long the quit took.
async fn quit_timed(app: &App) -> Duration {
    let began = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(20), app.core.shutdown())
        .await
        .expect("the quit hung")
        .unwrap();
    began.elapsed()
}

/// A profile backup that waits for its first backup (its profile's page doesn't load) answers that TurboDL is
/// quitting as the quit begins: it holds the quit no longer than the commands' wait (`quit_wait`, 5 s).
#[tokio::test(flavor = "multi_thread")]
async fn a_screen_backup_waiting_for_its_start_answers_that_turbodl_is_quitting() {
    let app = start(Studio::new(false).held()).await;
    let pages = app.studio.pages.clone();
    pages.reads.hold();
    let mut started = app
        .core
        .spawn(|core| async move { core.start_profile_backup("demo.person", POSTS_ONLY).await });
    pages.until_opened(1, 0).await;
    pages.reads.until_waited_on(1).await;
    assert_eq!(started.try_take(), None);
    let took = quit_timed(&app).await;
    assert!(took < Duration::from_secs(4), "the quit took {took:?}");
    assert_eq!(started.try_take(), Some(StartResult::failed(QUITTING)));
}

/// The screens' long reads (a profile's page, its next posts, picks read from their pages, a highlight, Saved's
/// collections and feed) are called off as the quit begins, answering that TurboDL is quitting, as a picker's read
/// is: none holds the quit.
#[tokio::test(flavor = "multi_thread")]
async fn the_screens_long_reads_are_called_off_when_the_app_quits() {
    let app = start(Studio::new(false)).await;
    let pages = app.studio.pages.clone();
    app.core.profile_load("demo.open").await;
    app.core.profile_page("demo.open", None).await;
    let (opened, looked) = (pages.opened().len(), pages.looked.lock().unwrap().len());
    pages.reads.hold();
    let mut load = app
        .core
        .spawn(|core| async move { core.profile_load("demo.open").await });
    let mut next = app
        .core
        .spawn(|core| async move { core.profile_page("demo.open", Some("1".into())).await });
    let mut picks = app.core.spawn(|core| async move {
        core.open_profile_picks("demo.open", vec!["DO1-post".into()])
            .await
    });
    let mut highlight = app.core.spawn(|core| async move {
        core.load_highlight("demo.person", "17900000000000002")
            .await
    });
    let mut collections = app
        .core
        .spawn(|core| async move { core.saved_collections(true).await });
    let mut feed = app
        .core
        .spawn(|core| async move { core.saved_page(SavedSource::All, None).await });
    pages.until_opened(opened, looked + 1).await;
    // each of the six reads waits at the gate
    pages.reads.until_waited_on(6).await;
    let took = quit_timed(&app).await;
    assert!(took < Duration::from_secs(4), "the quit took {took:?}");
    let failed = || SavedPageResult::Failed {
        message: QUITTING.into(),
    };
    assert_eq!(
        load.try_take(),
        Some(ProfileResult::Failed {
            message: QUITTING.into()
        })
    );
    assert_eq!(next.try_take(), Some(failed()));
    assert_eq!(picks.try_take(), Some(Err(QUITTING.to_string())));
    assert_eq!(
        highlight.try_take(),
        Some(HighlightResult::Failed {
            message: QUITTING.into()
        })
    );
    assert_eq!(
        collections.try_take(),
        Some(CollectionsResult::List {
            list: Vec::new(),
            error: Some(QUITTING.into())
        })
    );
    assert_eq!(feed.try_take(), Some(failed()));
}
