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
use serde_json::json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::platform::InstagramPlatform;
use turbodl_app::instagram::view::InstagramFindResult;
use turbodl_core::engine::http::Headers;
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::{BackupState, BackupView, MediaFetch, SourceError};
use turbodl_core::instagram::backups::{BACKUP_RUNNING, StartReason, StartResult};
use turbodl_core::instagram::driver::SignInWindow;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::pacer::PaceClock;
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::saved::{SavedPage, SavedSource};
use turbodl_core::instagram::saved_client::HttpGet;
use turbodl_core::instagram::saved_service::{
    CollectionsResult, CollectionsSource, SavedPageResult,
};
use turbodl_core::instagram::session::Crypt;
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::model::BrowserCookie;

// --- Instagram stood in for: the demo, its pages recorded, its CDN a fake ---

/// A demo profile's page, saying when it closes.
struct RecordedPage {
    username: String,
    page: Arc<dyn ProfileSource>,
    closed: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ProfileSource for RecordedPage {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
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
/// link looked at.
struct RecordedPages {
    demo: Arc<dyn ProfilePages>,
    opened: Mutex<Vec<(String, Vec<String>)>>,
    closed: Arc<Mutex<Vec<String>>>,
    looked: Mutex<Vec<InstagramLink>>,
    find: Mutex<Option<FindOverride>>,
}

#[async_trait]
impl ProfilePages for RecordedPages {
    fn open(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        let names = cookies.iter().map(|c| c.name.clone()).collect();
        self.opened
            .lock()
            .unwrap()
            .push((username.to_string(), names));
        Arc::new(RecordedPage {
            username: username.to_string(),
            page: self.demo.open(username, cookies),
            closed: self.closed.clone(),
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
        let instead = self.find.lock().unwrap().clone();
        if let Some(outcome) = instead.and_then(|find| find(link)) {
            return outcome;
        }
        self.demo.find(link, cookies, cancel).await
    }
}

/// Instagram's CDN stood in for: every item is a few bytes; every address asked is kept. Held, each fetch waits
/// until it is let go or its run is stopped.
struct Cdn {
    fetched: Mutex<Vec<String>>,
    open: watch::Sender<bool>,
    /// Addresses ending so fail.
    fails: Mutex<Vec<String>>,
}

impl Cdn {
    fn new(held: bool) -> Self {
        Self {
            fetched: Mutex::default(),
            open: watch::Sender::new(!held),
            fails: Mutex::default(),
        }
    }

    fn let_go(&self) {
        self.open.send_replace(true);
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
        let mut open = self.open.subscribe();
        tokio::select! {
            _ = open.wait_for(|open| *open) => {}
            () = cancel.cancelled() => return Err("Cancelled.".into()),
        }
        if self
            .fails
            .lock()
            .unwrap()
            .iter()
            .any(|end| url.ends_with(end))
        {
            return Err("The file is gone.".into());
        }
        self.fetched.lock().unwrap().push(url.to_string());
        std::fs::write(file, b"item").map_err(Into::into)
    }
}

/// The demo, its pages recorded and its CDN a fake (TS `fakeSaved`, `fakeProfiles`, `fakeHighlights`).
struct Studio {
    demo: DemoPlatform,
    pages: Arc<RecordedPages>,
    cdn: Arc<Cdn>,
    collections: Option<Arc<dyn CollectionsSource>>,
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
        });
        Self {
            demo,
            pages,
            cdn: Arc::new(Cdn::new(false)),
            collections: None,
        }
    }

    /// Every fetch waits until `cdn.let_go()`.
    fn held(self) -> Self {
        Self {
            cdn: Arc::new(Cdn::new(true)),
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
        self.0.demo.get()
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
/// saved page, the backup's views come as events, and the snapshot shows the last.
#[tokio::test(flavor = "multi_thread")]
async fn backs_a_collection_up_into_its_folder_and_reports_its_progress() {
    let mut app = start(Studio::new(false)).await;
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
        (BackupState::Finished, "Trips", 3, Some(0), 3)
    );
    assert_eq!(
        files_in(&app.dl().join("Instagram").join("Saved").join("Trips")),
        ["t1.png", "t2.png", "t3.png"]
    );
    let told: Vec<BackupView> = app
        .drain()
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

/// TS "estimates a backup from the posts loaded so far": the plan is read off the UI's thread.
#[tokio::test(flavor = "multi_thread")]
async fn estimates_a_backup_from_the_posts_loaded_so_far() {
    let app = start(Studio::new(false)).await;
    app.core.saved_collections(true).await;
    let source = SavedSource::Collection {
        id: "demo-trips".into(),
    };
    let SavedPageResult::Page { page } = app.core.saved_page(source, None).await else {
        panic!("no page");
    };
    assert_eq!(page.posts.len(), 3);
    let plan = app.core.backup_plan("demo-trips").await;
    assert_eq!(
        (plan.count, plan.large, plan.resumes),
        (Some(3), false, false)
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
