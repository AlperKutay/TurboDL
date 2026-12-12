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
use turbodl_core::instagram::driver::{NO_BROWSER, SignInWindow};
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::pacer::PaceClock;
use turbodl_core::instagram::pacer::SLOW_DOWN;
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::profile_service::{HighlightResult, ProfileResult};
use turbodl_core::instagram::saved::{SavedPage, SavedSource};
use turbodl_core::instagram::saved_client::HttpGet;
use turbodl_core::instagram::saved_service::{
    CollectionsResult, CollectionsSource, SavedPageResult,
};
use turbodl_core::instagram::session::Crypt;
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::instagram::texts::profile_showed_nothing;
use turbodl_core::jobs::screen_job::{ScreenBackupState, ScreenBackupView};
use turbodl_core::manager::Mode;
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
/// pick's, a highlight's, a backup's).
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
    let error = match app.core.start_profile_backup("demo.open", POSTS_ONLY).await {
        StartResult::Refused { error, .. } => error,
        StartResult::Ok => app.backup_ends().await.error.unwrap_or_default(),
    };
    assert_eq!(error, NO_BROWSER);
    app.quit().await;
}
