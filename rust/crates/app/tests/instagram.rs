//! `AppCore`'s Instagram half: port of the matching cases of `apps/desktop/test/controller.test.ts` (the session, the
//! picker, the bridge's Instagram links), over Instagram stood in for (a fake platform, or the demo). No browser, no
//! network but a local test server, no keyring: every platform here keeps the session with a fake `Crypt`.
//!
//! Translated: from `describe("Instagram links")` every case; from `describe("Instagram Saved")` "shows the
//! signed-in account's username, and asks Instagram nothing without a session", "forgets the session on sign-out"
//! and "opens Saved for a saved link, taking the browser's session"; from `describe("Instagram profiles")` "opens a
//! profile link in Profiles, and a post under a username in the picker" and "keeps a link's request to open a screen
//! until the main window takes it, once". The shutdown cases ("waits, when quitting, for a backup's item in flight to
//! be dropped", "writes the list's last change when the app quits") are `core/instagram.rs`'s own tests, over the
//! core's private parts until the backup and list commands exist.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::platform::{InstagramPlatform, MemoryCrypt, NoInstagram};
use turbodl_app::instagram::view::{InstagramFindResult, InstagramState, OpenRequest};
use turbodl_app::instagram_browser::RunningBrowsers;
use turbodl_core::engine::http::{EngineError, Headers};
use turbodl_core::instagram::driver::{NO_BROWSER, SignInWindow};
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::saved::SavedCollection;
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::{CollectionsSource, InstagramAccount, SignOutHook};
use turbodl_core::instagram::session::{Crypt, InstagramSession};
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::manager::Mode;
use turbodl_core::model::{
    BrowserCookie, CaptureSource, DownloadRequest, DownloadResponse, DownloadStatus, MediaRequest,
};
use turbodl_testkit::{FileSpec, TestServer};

// --- Instagram stood in for ---

fn cookie(name: &str, value: &str) -> BrowserCookie {
    BrowserCookie {
        domain: ".instagram.com".into(),
        host_only: false,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: name.into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }
}

/// The browser's Instagram cookies (TS `sessionJar`).
fn session_jar() -> Vec<BrowserCookie> {
    vec![cookie("sessionid", "s"), cookie("csrftoken", "c")]
}

/// What a page shows: decided per look, from the look's number and its cancel.
type Outcome = Arc<
    dyn Fn(usize, CancellationToken) -> futures_util::future::BoxFuture<'static, FindOutcome>
        + Send
        + Sync,
>;

/// Instagram's pages: what a look finds, and every look (its link's code, the cookies' names).
struct FakePages {
    outcome: Mutex<Outcome>,
    finds: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakePages {
    fn finds(&self) -> Vec<(String, Vec<String>)> {
        self.finds.lock().unwrap().clone()
    }

    fn codes(&self) -> Vec<String> {
        self.finds().into_iter().map(|(code, _)| code).collect()
    }
}

#[async_trait]
impl ProfilePages for FakePages {
    fn open(&self, _username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        unreachable!("no profile is opened here")
    }

    fn open_tagged(&self, _username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource> {
        unreachable!("no tagged page is opened here")
    }

    async fn find(
        &self,
        link: &InstagramLink,
        cookies: Vec<BrowserCookie>,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        let code = match link {
            InstagramLink::Post { code } => code.clone(),
            InstagramLink::Story { .. } => "story".into(),
            InstagramLink::Highlight { .. } => "highlight".into(),
            other => format!("{other:?}"),
        };
        let look = {
            let mut finds = self.finds.lock().unwrap();
            finds.push((code, cookies.into_iter().map(|c| c.name).collect()));
            finds.len() - 1
        };
        let outcome = self.outcome.lock().unwrap().clone();
        outcome(look, cancel.cloned().unwrap_or_default()).await
    }
}

/// Instagram's sign-in window: what it gives, and the page each one opened at.
struct FakeSignIn {
    gives: Mutex<Result<Option<Vec<BrowserCookie>>, String>>,
    /// Held open until the app quits.
    hangs: bool,
    pages: Mutex<Vec<Option<String>>>,
}

#[async_trait]
impl SignInWindow for FakeSignIn {
    async fn sign_in(
        &self,
        at: Option<&str>,
        _cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String> {
        self.pages.lock().unwrap().push(at.map(str::to_string));
        if self.hangs {
            std::future::pending::<()>().await;
        }
        self.gives.lock().unwrap().clone()
    }
}

/// Saved's REST answers: the account is sample.user (TS `savedGet`); every request asked.
#[derive(Default)]
struct FakeGet {
    asked: Mutex<Vec<String>>,
}

/// The fake's answers, shared with the test.
struct SharedGet(Arc<FakeGet>);

#[async_trait]
impl HttpGet for SharedGet {
    async fn get(
        &self,
        url: &str,
        _headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.0.asked.lock().unwrap().push(url.to_string());
        let body = if url.ends_with("/web_form_data/") {
            json!({ "form_data": { "username": "sample.user" }, "status": "ok" })
        } else {
            json!({ "items": [], "more_available": false, "status": "ok" })
        };
        Ok(HttpAnswer {
            status: 200,
            body: body.to_string(),
        })
    }
}

struct NoCollections;

#[async_trait]
impl CollectionsSource for NoCollections {
    async fn collections(
        &self,
        _username: &str,
        _cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        Ok(None)
    }
}

/// A system store that seals by flipping bits, and says what it did; `forget` may wait until let go.
struct FakeStore {
    did: Mutex<Vec<&'static str>>,
    decrypts: bool,
    /// False: the keyring refuses to keep the session.
    encrypts: bool,
    /// Told when a forget starts; it then waits for `release`.
    forgetting: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    /// Told when a seal starts; it then waits for `release`.
    sealing: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl FakeStore {
    fn new() -> Self {
        Self {
            did: Mutex::default(),
            decrypts: true,
            encrypts: true,
            forgetting: Mutex::default(),
            sealing: Mutex::default(),
        }
    }

    fn did(&self) -> Vec<&'static str> {
        self.did.lock().unwrap().clone()
    }
}

impl Crypt for FakeStore {
    fn available(&self) -> bool {
        true
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        self.did.lock().unwrap().push("encrypt");
        let waits = self.sealing.lock().unwrap().take();
        if let Some((started, release)) = waits {
            let _ = started.send(());
            let _ = release.recv();
        }
        if !self.encrypts {
            return Err(io::Error::other("the keyring is locked"));
        }
        Ok(plain.iter().map(|b| b ^ 0x5a).collect())
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        if !self.decrypts {
            return Err(io::Error::other("the key is gone"));
        }
        Ok(sealed.iter().map(|b| b ^ 0x5a).collect())
    }

    fn forget(&self) -> io::Result<()> {
        self.did.lock().unwrap().push("forget");
        let waits = self.forgetting.lock().unwrap().take();
        if let Some((started, release)) = waits {
            let _ = started.send(());
            let _ = release.recv();
        }
        self.did.lock().unwrap().push("forgotten");
        Ok(())
    }
}

/// Instagram stood in for (TS `fakeInstagram` and `fakeSaved`): its pages, its sign-in, Saved's answers, the
/// session's store, a count of sign-outs.
struct Fake {
    pages: Arc<FakePages>,
    sign_in: Arc<FakeSignIn>,
    get: Arc<FakeGet>,
    crypt: Arc<dyn Crypt>,
    sign_outs: Arc<AtomicUsize>,
    /// The platform's browsers, as a test counts them.
    running: RunningBrowsers,
}

impl Fake {
    fn new(outcome: Outcome) -> Self {
        Self {
            pages: Arc::new(FakePages {
                outcome: Mutex::new(outcome),
                finds: Mutex::default(),
            }),
            sign_in: Arc::new(FakeSignIn {
                gives: Mutex::new(Ok(None)),
                hangs: false,
                pages: Mutex::default(),
            }),
            get: Arc::default(),
            crypt: Arc::new(MemoryCrypt),
            sign_outs: Arc::default(),
            running: RunningBrowsers::default(),
        }
    }

    /// A page that shows nothing.
    fn nothing() -> Self {
        Self::new(Arc::new(|_, _| async { FindOutcome::Nothing }.boxed()))
    }

    /// The sign-in window gives `jar`.
    fn signs_in(self, jar: Vec<BrowserCookie>) -> Self {
        *self.sign_in.gives.lock().unwrap() = Ok(Some(jar));
        self
    }

    fn with_crypt(self, crypt: Arc<dyn Crypt>) -> Self {
        Self { crypt, ..self }
    }
}

/// The platform over a shared [`Fake`].
struct FakePlatform(Arc<Fake>);

impl InstagramPlatform for FakePlatform {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        self.0.pages.clone()
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        self.0.sign_in.clone()
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        self.0.crypt.clone()
    }

    fn agent(&self) -> turbodl_core::instagram::agent::Agent {
        "TestAgent/1".into()
    }

    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(SharedGet(self.0.get.clone()))
    }

    fn collections(&self) -> Arc<dyn CollectionsSource> {
        Arc::new(NoCollections)
    }

    fn sign_out(&self) -> SignOutHook {
        let sign_outs = self.0.sign_outs.clone();
        Arc::new(move || {
            sign_outs.fetch_add(1, Ordering::SeqCst);
            async {}.boxed()
        })
    }

    fn running_browsers(&self) -> RunningBrowsers {
        self.0.running.clone()
    }
}

// --- the app ---

struct App {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
}

impl App {
    fn data_dir(&self) -> PathBuf {
        self.root.path().join("user")
    }

    fn dl(&self) -> PathBuf {
        self.root.path().join("dl")
    }

    /// The confirmation the next `PendingOpened` names.
    async fn opened(&mut self) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(CoreEvent::PendingOpened(id))) => return id,
                Ok(Some(_)) => {}
                Ok(None) => panic!("events ended"),
                Err(_) => panic!("no confirmation within 10 s"),
            }
        }
    }

    /// Sends a link the way the extension does.
    async fn link(
        &self,
        url: &str,
        source: CaptureSource,
        jar: Option<Vec<BrowserCookie>>,
    ) -> DownloadResponse {
        self.core
            .handle_download_request(DownloadRequest {
                url: url.into(),
                referrer: None,
                cookies: None,
                user_agent: None,
                filename: None,
                file_size: None,
                mime: None,
                source,
                cookie_jar: jar,
            })
            .await
    }

    /// The downloads' names, sorted.
    fn filenames(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .core
            .snapshot()
            .downloads
            .into_iter()
            .map(|d| d.record.filename)
            .collect();
        names.sort();
        names
    }

    /// Events received so far, without waiting.
    fn drain(&mut self) -> Vec<CoreEvent> {
        let mut out = Vec::new();
        while let Some(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }

    /// The session's states the windows were told of so far.
    fn told(&mut self) -> Vec<InstagramState> {
        self.drain()
            .into_iter()
            .filter_map(|e| match e {
                CoreEvent::Instagram(state) => Some(state),
                _ => None,
            })
            .collect()
    }

    async fn quit(self) -> tempfile::TempDir {
        tokio::time::timeout(Duration::from_secs(20), self.core.shutdown())
            .await
            .expect("the quit hung")
            .unwrap();
        self.root
    }
}

async fn start_in(root: tempfile::TempDir, platform: Arc<dyn InstagramPlatform>) -> App {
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
            instagram: platform,
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    let events = core.subscribe();
    App { root, core, events }
}

async fn start(platform: Arc<dyn InstagramPlatform>) -> App {
    start_in(tempfile::tempdir().unwrap(), platform).await
}

async fn start_fake(fake: &Arc<Fake>) -> App {
    start(Arc::new(FakePlatform(fake.clone()))).await
}

fn signed_out() -> InstagramAccount {
    InstagramAccount {
        signed_in: false,
        username: None,
    }
}

// --- the session ---

#[tokio::test(flavor = "multi_thread")]
async fn starts_signed_in_with_the_demos_session_kept_in_memory_only() {
    let app = start(Arc::new(DemoPlatform::new("http://127.0.0.1:9", false))).await;
    assert_eq!(
        app.core.snapshot().instagram,
        InstagramState {
            signed_in: true,
            memory_only: true,
            session_note: None,
        }
    );
    assert_eq!(
        app.core.instagram_account().await,
        InstagramAccount {
            signed_in: true,
            username: Some("demo.user".into())
        }
    );
    app.quit().await;
    let app = start(Arc::new(DemoPlatform::new("http://127.0.0.1:9", true))).await;
    assert!(!app.core.snapshot().instagram.signed_in);
    app.quit().await;
    let app = start(Arc::new(NoInstagram)).await;
    assert_eq!(
        app.core.snapshot().instagram,
        InstagramState {
            signed_in: false,
            memory_only: true,
            session_note: None,
        }
    );
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_kept_session_through_the_platforms_store_and_starts_signed_out_when_it_cant() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let store = Arc::new(FakeStore::new());
    let mut kept = InstagramSession::new(data.join("instagram-session.bin"), store.clone());
    assert!(kept.take(&session_jar()).unwrap());
    let fake = Arc::new(Fake::nothing().with_crypt(store));
    let app = start_in(root, Arc::new(FakePlatform(fake))).await;
    assert_eq!(
        app.core.snapshot().instagram,
        InstagramState {
            signed_in: true,
            memory_only: false,
            session_note: None,
        }
    );
    let root = app.quit().await;
    // the key is gone (or the keyring failed for a moment): signed out, the file left as it is
    let lost = FakeStore {
        decrypts: false,
        ..FakeStore::new()
    };
    let fake = Arc::new(Fake::nothing().with_crypt(Arc::new(lost)));
    let app = start_in(root, Arc::new(FakePlatform(fake))).await;
    let state = app.core.snapshot().instagram;
    assert!(!state.signed_in);
    // told apart from a plain signed-out start
    assert_eq!(
        state.session_note.as_deref(),
        Some(
            "TurboDL couldn't read the kept Instagram session (the key is gone), so it starts signed out. Sign in to Instagram again."
        )
    );
    assert!(app.data_dir().join("instagram-session.bin").exists());
    app.quit().await;
}

/// A keyring that refuses the session: it is kept in memory all the same (signed in until TurboDL quits), and the
/// windows are told it is memory-only.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_keyring_refuses_is_kept_in_memory_and_said_to_be() {
    // a session kept from before (another account's, maybe), which the keyring still opens
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("instagram-session.bin");
    let mut kept = InstagramSession::new(file.clone(), Arc::new(FakeStore::new()));
    assert!(kept.take(&[cookie("sessionid", "older")]).unwrap());
    let store = FakeStore {
        encrypts: false,
        ..FakeStore::new()
    };
    let fake = Arc::new(
        Fake::nothing()
            .signs_in(session_jar())
            .with_crypt(Arc::new(store)),
    );
    let mut app = start_in(root, Arc::new(FakePlatform(fake))).await;
    assert_eq!(
        app.core.snapshot().instagram,
        InstagramState {
            signed_in: true,
            memory_only: false,
            session_note: None,
        }
    );
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    let in_memory = InstagramState {
        signed_in: true,
        memory_only: true,
        session_note: Some(
            "TurboDL couldn't keep your Instagram sign-in in the system keyring (the keyring is locked): it lasts until TurboDL quits.".into(),
        ),
    };
    assert_eq!(app.core.snapshot().instagram, in_memory);
    assert_eq!(app.told(), [in_memory]);
    // the older session is gone from disk: the next start can't read it back
    assert!(!file.exists());
    // a sign-out leaves nothing to say, and nothing kept in memory only
    app.core.instagram_sign_out().await.unwrap();
    assert_eq!(app.core.snapshot().instagram, InstagramState::default());
    app.quit().await;
}

/// The keyring may be slow to keep a sign-in: the session is read meanwhile (a picker's read, the account),
/// as it was, without waiting for it.
#[tokio::test(flavor = "multi_thread")]
async fn the_session_is_read_while_the_keyring_keeps_a_sign_in() {
    let store = Arc::new(FakeStore::new());
    let (started_tx, started) = mpsc::channel();
    let (go, release) = mpsc::channel();
    *store.sealing.lock().unwrap() = Some((started_tx, release));
    let fake = Arc::new(
        Fake::nothing()
            .signs_in(session_jar())
            .with_crypt(store.clone()),
    );
    let mut app = start_fake(&fake).await;
    app.link(
        "https://www.instagram.com/stories/someone/",
        CaptureSource::Manual,
        None,
    )
    .await;
    let story = app.opened().await;
    let signing_in = app
        .core
        .spawn(|c| async move { c.instagram_sign_in(None).await });
    tokio::task::spawn_blocking(move || started.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    // on its own task: a read that waits blocks its thread, and must not keep the test from letting the seal go
    let reading = tokio::spawn({
        let core = app.core.clone();
        async move { core.find_instagram(&story).await }
    });
    let read = tokio::time::timeout(Duration::from_secs(2), reading).await;
    go.send(()).unwrap();
    assert_eq!(
        read.expect("the read waited for the keyring").unwrap(),
        InstagramFindResult::SignedOut { at: None }
    );
    let signed_in = tokio::task::spawn_blocking(move || signing_in.wait())
        .await
        .unwrap();
    assert_eq!(signed_in, Some(Ok(true)));
    assert!(app.core.snapshot().instagram.signed_in);
    app.quit().await;
}

/// TS "shows the signed-in account's username, and asks Instagram nothing without a session".
#[tokio::test(flavor = "multi_thread")]
async fn shows_the_signed_in_accounts_username_and_asks_instagram_nothing_without_a_session() {
    let fake = Arc::new(Fake::nothing().signs_in(session_jar()));
    let mut app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_account().await, signed_out());
    assert!(fake.get.asked.lock().unwrap().is_empty());
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert_eq!(
        app.core.instagram_account().await,
        InstagramAccount {
            signed_in: true,
            username: Some("sample.user".into())
        }
    );
    assert_eq!(
        app.told(),
        [InstagramState {
            signed_in: true,
            memory_only: true,
            session_note: None,
        }]
    );
    app.quit().await;
}

/// TS "forgets the session on sign-out".
#[tokio::test(flavor = "multi_thread")]
async fn forgets_the_session_on_sign_out() {
    let fake = Arc::new(Fake::nothing().signs_in(session_jar()));
    let mut app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    app.core.instagram_sign_out().await.unwrap();
    assert_eq!(app.core.instagram_account().await, signed_out());
    assert_eq!(fake.sign_outs.load(Ordering::SeqCst), 1);
    assert!(!app.core.snapshot().instagram.signed_in);
    let told: Vec<bool> = app.told().into_iter().map(|s| s.signed_in).collect();
    assert_eq!(told, [true, false]);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_window_closed_first_signs_nothing_in_and_one_that_cant_open_says_why() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(false));
    // cookies without a session are no sign-in
    *fake.sign_in.gives.lock().unwrap() = Ok(Some(vec![cookie("csrftoken", "c")]));
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(false));
    *fake.sign_in.gives.lock().unwrap() = Err(NO_BROWSER.into());
    assert_eq!(
        app.core.instagram_sign_in(None).await,
        Err(NO_BROWSER.to_string())
    );
    assert!(!app.core.snapshot().instagram.signed_in);
    assert!(app.told().is_empty());
    assert_eq!(*fake.sign_in.pages.lock().unwrap(), [None, None, None]);
    app.quit().await;
}

/// A sign-in that lands while a sign-out forgets the key waits for it: saved before, it would be sealed with the key
/// being forgotten.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_during_a_sign_out_is_saved_only_once_the_key_is_forgotten() {
    let store = Arc::new(FakeStore::new());
    let fake = Arc::new(
        Fake::nothing()
            .signs_in(session_jar())
            .with_crypt(store.clone()),
    );
    let app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    let (started_tx, started) = mpsc::channel();
    let (go, release) = mpsc::channel();
    *store.forgetting.lock().unwrap() = Some((started_tx, release));
    store.did.lock().unwrap().clear();
    let signing_out = app
        .core
        .spawn(|c| async move { c.instagram_sign_out().await });
    tokio::task::spawn_blocking(move || started.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    let mut signing_in = app
        .core
        .spawn(|c| async move { c.instagram_sign_in(None).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(store.did(), ["forget"]);
    assert!(signing_in.try_take().is_none());
    go.send(()).unwrap();
    let signed_out = tokio::task::spawn_blocking(move || signing_out.wait())
        .await
        .unwrap();
    assert_eq!(signed_out, Some(Ok(())));
    let signed_in = tokio::task::spawn_blocking(move || signing_in.wait())
        .await
        .unwrap();
    assert_eq!(signed_in, Some(Ok(true)));
    assert_eq!(store.did(), ["forget", "forgotten", "encrypt"]);
    assert!(app.core.snapshot().instagram.signed_in);
    app.quit().await;
}

/// The account's look at the session shows what it read under the writers' gate: while a sign-out holds the gate
/// (its key being forgotten) the look waits, so it can never show a session the sign-out has since forgotten.
#[tokio::test(flavor = "multi_thread")]
async fn the_accounts_look_at_the_session_waits_for_a_sign_out_under_way() {
    let store = Arc::new(FakeStore::new());
    let fake = Arc::new(
        Fake::nothing()
            .signs_in(session_jar())
            .with_crypt(store.clone()),
    );
    let mut app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    let (started_tx, started) = mpsc::channel();
    let (go, release) = mpsc::channel();
    *store.forgetting.lock().unwrap() = Some((started_tx, release));
    let signing_out = app
        .core
        .spawn(|c| async move { c.instagram_sign_out().await });
    tokio::task::spawn_blocking(move || started.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    let mut looking = app
        .core
        .spawn(|c| async move { c.instagram_account().await });
    // a negative check: a short settle, then the look still waits for the gate
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(looking.try_take().is_none());
    go.send(()).unwrap();
    let signed_out = tokio::task::spawn_blocking(move || signing_out.wait())
        .await
        .unwrap();
    assert_eq!(signed_out, Some(Ok(())));
    let looked = tokio::task::spawn_blocking(move || looking.wait())
        .await
        .unwrap();
    assert!(looked.is_some());
    assert!(!app.core.snapshot().instagram.signed_in);
    let told: Vec<bool> = app.told().into_iter().map(|s| s.signed_in).collect();
    assert_eq!(told, [true, false]);
    app.quit().await;
}

/// The quit waits for the platform's browsers still being torn down (a sign-in window it closed, a read it called
/// off), so the runtime's end doesn't cut a teardown short; for a while only (3 s), then it goes on without them.
#[tokio::test(flavor = "multi_thread")]
async fn the_quit_waits_a_while_for_browsers_still_being_torn_down() {
    let fake = Arc::new(Fake::nothing());
    let app = start_fake(&fake).await;
    let tearing_down = fake.running.count();
    let core = app.core.clone();
    let quitting = tokio::spawn(async move { core.shutdown().await });
    // a negative check: a short settle, then the quit still waits
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!quitting.is_finished());
    let let_go = std::time::Instant::now();
    drop(tearing_down);
    tokio::time::timeout(Duration::from_secs(2), quitting)
        .await
        .expect("the quit went on waiting")
        .unwrap()
        .unwrap();
    assert!(let_go.elapsed() < Duration::from_secs(2));
    drop(app);

    // a teardown that never ends holds the quit 3 s at most
    let fake = Arc::new(Fake::nothing());
    let app = start_fake(&fake).await;
    let _stuck = fake.running.count();
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(10), app.core.shutdown())
        .await
        .expect("the quit hung")
        .unwrap();
    let took = started.elapsed();
    assert!(
        // bounded, not hung: the 3 s bound, plus the manager, the flush and the bridge on a loaded machine
        took >= Duration::from_secs(3) && took < Duration::from_secs(8),
        "{took:?}"
    );
}

/// The sign-in window doesn't hold the quit: it closes, and the sign-in answers that TurboDL is quitting.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_closes_a_sign_in_window_left_open() {
    let fake = Arc::new(Fake {
        sign_in: Arc::new(FakeSignIn {
            gives: Mutex::new(Ok(None)),
            hangs: true,
            pages: Mutex::default(),
        }),
        ..Fake::nothing()
    });
    let app = start_fake(&fake).await;
    let signing_in = app
        .core
        .spawn(|c| async move { c.instagram_sign_in(None).await });
    while fake.sign_in.pages.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let started = std::time::Instant::now();
    let core = app.core.clone();
    app.quit().await;
    assert!(started.elapsed() < Duration::from_secs(2));
    let answer = tokio::task::spawn_blocking(move || signing_in.wait())
        .await
        .unwrap();
    assert_eq!(answer, Some(Err("TurboDL is quitting.".to_string())));
    drop(core);
}

/// No service keeps the core or another service alive: once quit and dropped, nothing holds the platform's parts.
#[tokio::test(flavor = "multi_thread")]
async fn lets_go_of_every_part_of_the_platform_once_quit_and_dropped() {
    let fake = Arc::new(Fake::nothing().signs_in(session_jar()));
    let app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert_eq!(
        app.core.instagram_account().await.username.as_deref(),
        Some("sample.user")
    );
    let _root = app.quit().await;
    for _ in 0..500 {
        if Arc::strong_count(&fake.pages) == 1
            && Arc::strong_count(&fake.sign_in) == 1
            && Arc::strong_count(&fake.get) == 1
            && Arc::strong_count(&fake.sign_outs) == 1
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "still held: pages {}, sign-in {}, get {}, sign-out {}",
        Arc::strong_count(&fake.pages),
        Arc::strong_count(&fake.sign_in),
        Arc::strong_count(&fake.get),
        Arc::strong_count(&fake.sign_outs)
    );
}

// --- the picker (TS `describe("Instagram links")`) ---

/// A photo and a video on the local server (TS `items`).
fn items(server: &TestServer) -> Vec<InstagramItem> {
    let item = |kind, path: &str, id: &str| InstagramItem {
        kind,
        url: server.url(path),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: Some(id.into()),
        shared: None,
        owner: None,
    };
    vec![
        item(
            InstagramMediaKind::Image,
            "/ig/photo.jpg",
            "3800000000000000001",
        ),
        item(
            InstagramMediaKind::Video,
            "/ig/clip.mp4",
            "3800000000000000002",
        ),
    ]
}

async fn server() -> TestServer {
    let server = TestServer::start().await;
    server.set_file(
        "/ig/photo.jpg",
        FileSpec {
            content_type: Some("image/jpeg".into()),
            ..FileSpec::new(vec![3u8; 1500])
        },
    );
    server.set_file(
        "/ig/clip.mp4",
        FileSpec {
            content_type: Some("video/mp4".into()),
            ..FileSpec::new(vec![4u8; 2500])
        },
    );
    server
}

/// Every look finds the server's photo and video.
fn finding(server: &TestServer) -> Fake {
    let found = items(server);
    Fake::new(Arc::new(move |_, _| {
        let items = found.clone();
        async move {
            FindOutcome::Items {
                items,
                details: None,
            }
        }
        .boxed()
    }))
}

fn is_items(result: &InstagramFindResult) -> bool {
    matches!(result, InstagramFindResult::Items { .. })
}

const POST: &str = "https://www.instagram.com/p/C1abcDEF/";
const OPENS_INSTAGRAM: &str = "TurboDL opens Instagram posts, reels, stories and highlights.";

#[tokio::test(flavor = "multi_thread")]
async fn opens_a_post_link_in_the_instagram_picker_without_fetching_the_page_itself() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    let res = app
        .link(
            "https://www.instagram.com/p/C1abcDEF/?igsh=x",
            CaptureSource::ContextMenu,
            Some(session_jar()),
        )
        .await;
    assert_eq!(res, DownloadResponse::Accepted);
    let id = app.opened().await;
    let pending = app.core.get_pending_instagram(&id).unwrap();
    assert_eq!(
        pending.link,
        InstagramLink::Post {
            code: "C1abcDEF".into()
        }
    );
    assert_eq!(
        pending.page_url,
        "https://www.instagram.com/p/C1abcDEF/?igsh=x"
    );
    assert_eq!(
        PathBuf::from(&pending.default_dir),
        app.dl().join("Instagram")
    );
    assert_eq!(pending.keeps_folder, None);
    assert_eq!(app.core.snapshot().pending, [id]);
    assert!(server.requests().is_empty());
    assert!(fake.pages.finds().is_empty());
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn takes_the_extensions_cookie_jar_as_the_instagram_session() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    app.link(
        "https://www.instagram.com/reel/C2reel/",
        CaptureSource::ContextMenu,
        Some(session_jar()),
    )
    .await;
    let id = app.opened().await;
    assert!(app.core.snapshot().instagram.signed_in);
    assert!(is_items(&app.core.find_instagram(&id).await));
    assert_eq!(
        fake.pages.finds(),
        [(
            "C2reel".to_string(),
            vec!["sessionid".to_string(), "csrftoken".to_string()]
        )]
    );
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn adds_one_download_per_pick_named_by_instagrams_id_with_the_cdns_headers_and_no_cookies() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::ContextMenu, Some(session_jar()))
        .await;
    let id = app.opened().await;
    assert!(is_items(&app.core.find_instagram(&id).await));
    assert_eq!(
        app.core.confirm_instagram(&id, vec![1], Mode::Now).await,
        Ok(())
    );
    let downloads = app.core.snapshot().downloads;
    assert_eq!(downloads.len(), 1);
    let record = &downloads[0].record;
    assert_eq!(record.filename, "3800000000000000002.mp4");
    assert_eq!(PathBuf::from(&record.dir), app.dl().join("Instagram"));
    assert_eq!(
        serde_json::to_value(record.category).unwrap(),
        json!("video")
    );
    // the picker is done
    assert!(app.core.get_pending_instagram(&id).is_none());
    assert!(app.core.snapshot().pending.is_empty());
    let file = app.dl().join("Instagram").join("3800000000000000002.mp4");
    for _ in 0..500 {
        if file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(std::fs::read(&file).unwrap().len(), 2500);
    // the CDN's headers: Instagram as the referrer, the agent, and no cookies
    let asked = server.requests();
    let clip = asked.iter().find(|r| r.path == "/ig/clip.mp4").unwrap();
    assert_eq!(clip.header("referer"), Some("https://www.instagram.com/"));
    assert_eq!(clip.header("user-agent"), Some("TestAgent/1"));
    assert_eq!(clip.header("cookie"), None);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_every_item_when_none_is_picked() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::Manual, Some(session_jar()))
        .await;
    let id = app.opened().await;
    app.core.find_instagram(&id).await;
    assert_eq!(
        app.core.confirm_instagram(&id, Vec::new(), Mode::Now).await,
        Ok(())
    );
    assert_eq!(
        app.filenames(),
        ["3800000000000000001.jpg", "3800000000000000002.mp4"]
    );
    // the picker is gone: a second confirm adds nothing
    assert_eq!(
        app.core.confirm_instagram(&id, Vec::new(), Mode::Now).await,
        Err("This request no longer exists.".to_string())
    );
    assert_eq!(app.filenames().len(), 2);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn says_nothing_was_picked_and_queues_for_later_when_asked() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::Manual, None).await;
    let id = app.opened().await;
    // nothing read yet
    assert_eq!(
        app.core.confirm_instagram(&id, Vec::new(), Mode::Now).await,
        Err("This request no longer exists.".to_string())
    );
    app.core.find_instagram(&id).await;
    assert_eq!(
        app.core.confirm_instagram(&id, vec![7], Mode::Now).await,
        Err("Nothing was picked.".to_string())
    );
    // a confirm that went wrong leaves the picker open
    assert!(app.core.get_pending_instagram(&id).is_some());
    assert_eq!(
        app.core
            .confirm_instagram(&id, vec![0, 9], Mode::Later)
            .await,
        Ok(())
    );
    let downloads = app.core.snapshot().downloads;
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].record.filename, "3800000000000000001.jpg");
    assert_eq!(downloads[0].record.status, DownloadStatus::Scheduled);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gives_each_link_its_own_picker_closing_one_leaves_the_other() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::ContextMenu, Some(session_jar()))
        .await;
    let first = app.opened().await;
    app.link(POST, CaptureSource::ContextMenu, Some(session_jar()))
        .await;
    let second = app.opened().await;
    assert_ne!(first, second);
    app.core.cancel_pending(&first);
    assert_eq!(
        app.core.find_instagram(&first).await,
        InstagramFindResult::Gone
    );
    assert!(is_items(&app.core.find_instagram(&second).await));
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_a_public_post_without_a_session_as_instagram_shows_it_to_anyone() {
    let server = server().await;
    let fake = Arc::new(finding(&server));
    let mut app = start_fake(&fake).await;
    app.link(
        "https://www.instagram.com/reel/C2reel/",
        CaptureSource::Manual,
        None,
    )
    .await;
    let id = app.opened().await;
    assert!(is_items(&app.core.find_instagram(&id).await));
    assert_eq!(fake.pages.finds(), [("C2reel".to_string(), Vec::new())]);
    assert!(fake.sign_in.pages.lock().unwrap().is_empty());
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_to_sign_in_when_instagram_shows_the_page_only_to_signed_in_visitors_and_signing_in_lets_it_be_read()
 {
    let server = server().await;
    let found = items(&server);
    let fake = Arc::new(
        Fake::new(Arc::new(move |look, _| {
            let items = found.clone();
            async move {
                if look == 0 {
                    FindOutcome::SignedOut { at: None }
                } else {
                    FindOutcome::Items {
                        items,
                        details: None,
                    }
                }
            }
            .boxed()
        }))
        .signs_in(session_jar()),
    );
    let mut app = start_fake(&fake).await;
    app.link(
        "https://www.instagram.com/stories/highlights/17900000000000002/",
        CaptureSource::Manual,
        None,
    )
    .await;
    let id = app.opened().await;
    assert_eq!(
        app.core.find_instagram(&id).await,
        InstagramFindResult::SignedOut { at: None }
    );
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert!(is_items(&app.core.find_instagram(&id).await));
    let cookies: Vec<Vec<String>> = fake.pages.finds().into_iter().map(|(_, c)| c).collect();
    assert_eq!(
        cookies,
        [
            Vec::<String>::new(),
            vec!["sessionid".to_string(), "csrftoken".to_string()]
        ]
    );
    assert_eq!(fake.sign_in.pages.lock().unwrap().len(), 1);
    app.quit().await;
}

/// A post Instagram shows only to signed-in visitors asks the picker to sign in, as a hidden one does.
#[tokio::test(flavor = "multi_thread")]
async fn shows_a_post_for_signed_in_visitors_only_to_the_picker_as_signed_out() {
    let fake = Arc::new(Fake::new(Arc::new(|_, _| {
        async { FindOutcome::SignInOnly }.boxed()
    })));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::Manual, None).await;
    let id = app.opened().await;
    assert_eq!(
        app.core.find_instagram(&id).await,
        InstagramFindResult::SignedOut { at: None }
    );
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_a_signed_out_picker_to_sign_in_for_a_story_link_loading_no_page_for_it() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    app.link(
        "https://www.instagram.com/stories/someone/3800000000000000001/",
        CaptureSource::Manual,
        None,
    )
    .await;
    let story = app.opened().await;
    assert_eq!(
        app.core.find_instagram(&story).await,
        InstagramFindResult::SignedOut { at: None }
    );
    assert!(fake.pages.finds().is_empty());
    app.link(
        "https://www.instagram.com/stories/highlights/17900000000000002/",
        CaptureSource::Manual,
        None,
    )
    .await;
    let highlight = app.opened().await;
    assert_eq!(
        app.core.find_instagram(&highlight).await,
        InstagramFindResult::Nothing
    );
    assert_eq!(fake.pages.codes(), ["highlight"]);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn opens_an_accounts_stories_link_with_no_story_in_it_in_the_picker_signed_in_or_not() {
    let server = server().await;
    let fake = Arc::new(finding(&server).signs_in(session_jar()));
    let mut app = start_fake(&fake).await;
    assert_eq!(
        app.link(
            "https://www.instagram.com/stories/someone/",
            CaptureSource::Manual,
            None
        )
        .await,
        DownloadResponse::Accepted
    );
    let id = app.opened().await;
    assert_eq!(
        app.core.get_pending_instagram(&id).unwrap().link,
        InstagramLink::Story {
            username: "someone".into(),
            item: None
        }
    );
    assert_eq!(
        app.core.find_instagram(&id).await,
        InstagramFindResult::SignedOut { at: None }
    );
    assert!(fake.pages.finds().is_empty());
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    assert!(is_items(&app.core.find_instagram(&id).await));
    assert_eq!(fake.pages.codes(), ["story"]);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_the_page_off_when_its_picker_is_closed() {
    let aborted = Arc::new(AtomicUsize::new(0));
    let fake = Arc::new(Fake::new(Arc::new({
        let aborted = aborted.clone();
        move |_, cancel: CancellationToken| {
            let aborted = aborted.clone();
            async move {
                cancel.cancelled().await;
                aborted.fetch_add(1, Ordering::SeqCst);
                FindOutcome::Nothing
            }
            .boxed()
        }
    })));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::ContextMenu, Some(session_jar()))
        .await;
    let id = app.opened().await;
    let search = app.core.spawn({
        let id = id.clone();
        move |c| async move { c.find_instagram(&id).await }
    });
    while fake.pages.finds().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    app.core.cancel_pending(&id);
    let answer = tokio::task::spawn_blocking(move || search.wait())
        .await
        .unwrap();
    assert_eq!(answer, Some(InstagramFindResult::Gone));
    assert_eq!(aborted.load(Ordering::SeqCst), 1);
    app.quit().await;
}

/// A new read calls off the picker's previous one, which answers `Gone`.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_read_calls_off_the_pickers_previous_one() {
    let server = server().await;
    let found = items(&server);
    let fake = Arc::new(Fake::new(Arc::new(
        move |look, cancel: CancellationToken| {
            let items = found.clone();
            async move {
                if look == 0 {
                    cancel.cancelled().await;
                    return FindOutcome::Nothing;
                }
                FindOutcome::Items {
                    items,
                    details: None,
                }
            }
            .boxed()
        },
    )));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::Manual, None).await;
    let id = app.opened().await;
    let first = app.core.spawn({
        let id = id.clone();
        move |c| async move { c.find_instagram(&id).await }
    });
    while fake.pages.finds().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(is_items(&app.core.find_instagram(&id).await));
    let first = tokio::task::spawn_blocking(move || first.wait())
        .await
        .unwrap();
    assert_eq!(first, Some(InstagramFindResult::Gone));
    // once read, the picker answers what it was shown without reading again
    assert!(is_items(&app.core.find_instagram(&id).await));
    assert_eq!(fake.pages.finds().len(), 2);
    app.quit().await;
}

/// TS "answers nothing, not a stuck picker, when reading the page fails": a find that couldn't open a page says
/// why (no browser) instead of throwing.
#[tokio::test(flavor = "multi_thread")]
async fn says_why_when_no_page_could_be_opened_for_the_picker() {
    let fake = Arc::new(Fake::new(Arc::new(|_, _| {
        async { FindOutcome::Failed(NO_BROWSER.into()) }.boxed()
    })));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::ContextMenu, Some(session_jar()))
        .await;
    let id = app.opened().await;
    assert_eq!(
        app.core.find_instagram(&id).await,
        InstagramFindResult::Failed {
            message: NO_BROWSER.into()
        }
    );
    app.quit().await;
}

/// TS: a read that throws answers "nothing". A finder that panics does too, and leaves the picker able to read
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_panics_answers_nothing_and_the_picker_reads_again() {
    let server = server().await;
    let found = items(&server);
    let fake = Arc::new(Fake::new(Arc::new(move |look, _| {
        let items = found.clone();
        async move {
            if look == 0 {
                panic!("the page broke");
            }
            FindOutcome::Items {
                items,
                details: None,
            }
        }
        .boxed()
    })));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::Manual, None).await;
    let id = app.opened().await;
    let first = app.core.spawn({
        let id = id.clone();
        move |c| async move { c.find_instagram(&id).await }
    });
    let first = tokio::task::spawn_blocking(move || first.wait())
        .await
        .unwrap();
    assert_eq!(first, Some(InstagramFindResult::Nothing));
    // no read is left under way for it
    assert_eq!(app.core.instagram_reads_under_way(), 0);
    assert!(is_items(&app.core.find_instagram(&id).await));
    assert_eq!(app.core.instagram_reads_under_way(), 0);
    app.quit().await;
}

/// The picker's read doesn't hold the quit: it is called off.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_calls_off_a_pickers_read() {
    let fake = Arc::new(Fake::new(Arc::new(|_, _| {
        async {
            std::future::pending::<()>().await;
            FindOutcome::Nothing
        }
        .boxed()
    })));
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::Manual, None).await;
    let id = app.opened().await;
    let search = app
        .core
        .spawn(move |c| async move { c.find_instagram(&id).await });
    while fake.pages.finds().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let started = std::time::Instant::now();
    app.quit().await;
    assert!(started.elapsed() < Duration::from_secs(2));
    let answer = tokio::task::spawn_blocking(move || search.wait())
        .await
        .unwrap();
    assert_eq!(answer, Some(InstagramFindResult::Gone));
}

#[tokio::test(flavor = "multi_thread")]
async fn opens_the_sign_in_window_on_instagrams_check_page_when_that_is_where_the_page_landed() {
    let at = "https://www.instagram.com/challenge/xyz/";
    let fake = Arc::new(
        Fake::new(Arc::new(move |_, _| {
            async move {
                FindOutcome::SignedOut {
                    at: Some(at.into()),
                }
            }
            .boxed()
        }))
        .signs_in(session_jar()),
    );
    let mut app = start_fake(&fake).await;
    app.link(POST, CaptureSource::ContextMenu, Some(session_jar()))
        .await;
    let id = app.opened().await;
    assert_eq!(
        app.core.find_instagram(&id).await,
        InstagramFindResult::SignedOut {
            at: Some(at.into())
        }
    );
    assert_eq!(app.core.instagram_sign_in(Some(&id)).await, Ok(true));
    // a sign-in from elsewhere opens the sign-in page
    app.core.instagram_sign_in(None).await.unwrap();
    assert_eq!(
        *fake.sign_in.pages.lock().unwrap(),
        [Some(at.to_string()), None]
    );
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn declines_instagram_pages_it_doesnt_read_yet_instead_of_handing_them_to_ytdlp() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    for url in [
        "https://www.instagram.com/explore/",
        "https://www.instagram.com/direct/inbox/",
        "https://www.instagram.com/",
    ] {
        assert_eq!(
            app.link(url, CaptureSource::ContextMenu, Some(session_jar()))
                .await,
            DownloadResponse::rejected(OPENS_INSTAGRAM),
            "{url}"
        );
    }
    assert!(app.core.snapshot().pending.is_empty());
    assert!(
        !app.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::PendingOpened(_)))
    );
    app.quit().await;
}

fn media(page_url: &str) -> MediaRequest {
    MediaRequest {
        page_url: page_url.into(),
        title: "x".into(),
        items: Vec::new(),
        cookies: None,
        cookie_jar: Some(session_jar()),
        referrer: None,
        user_agent: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_an_instagram_page_from_the_media_button_to_the_picker_too() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    app.core
        .handle_media_request(media("https://www.instagram.com/reel/C2reel/"))
        .await
        .unwrap();
    let id = app.opened().await;
    assert_eq!(
        app.core.get_pending_instagram(&id).unwrap().link,
        InstagramLink::Post {
            code: "C2reel".into()
        }
    );
    assert!(app.core.snapshot().instagram.signed_in);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_the_instagram_session_from_ytdlp_on_the_media_buttons_instagram_pages_it_doesnt_read()
 {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    app.core
        .handle_media_request(media("https://www.instagram.com/explore/"))
        .await
        .unwrap();
    let id = app.opened().await;
    assert!(
        app.core
            .get_pending_media(&id)
            .unwrap()
            .cookie_jar
            .is_empty()
    );
    // a page that isn't Instagram's keeps its jar
    app.core
        .handle_media_request(media("https://video.example/watch"))
        .await
        .unwrap();
    let id = app.opened().await;
    assert_eq!(
        app.core.get_pending_media(&id).unwrap().cookie_jar,
        session_jar()
    );
    app.quit().await;
}

/// TS `addUrl`: an Instagram link typed in Add URL opens the picker too.
#[tokio::test(flavor = "multi_thread")]
async fn add_url_opens_an_instagram_post_in_the_picker() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    assert_eq!(app.core.add_url(format!(" {POST} ")).await, Ok(()));
    let id = app.opened().await;
    assert_eq!(
        app.core.get_pending_instagram(&id).unwrap().link,
        InstagramLink::Post {
            code: "C1abcDEF".into()
        }
    );
    assert_eq!(
        app.core
            .add_url("https://www.instagram.com/explore/".into())
            .await,
        Err(OPENS_INSTAGRAM.to_string())
    );
    app.quit().await;
}

// --- links that open a screen ---

fn opens(events: Vec<CoreEvent>) -> Vec<CoreEvent> {
    events
        .into_iter()
        .filter(|e| matches!(e, CoreEvent::OpenSaved | CoreEvent::OpenProfile(_)))
        .collect()
}

/// TS "opens Saved for a saved link, taking the browser's session".
#[tokio::test(flavor = "multi_thread")]
async fn opens_saved_for_a_saved_link_taking_the_browsers_session() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    assert_eq!(
        app.link(
            "https://www.instagram.com/sample.user/saved/",
            CaptureSource::ContextMenu,
            Some(session_jar())
        )
        .await,
        DownloadResponse::Accepted
    );
    assert_eq!(opens(app.drain()), [CoreEvent::OpenSaved]);
    assert!(app.core.snapshot().instagram.signed_in);
    assert!(app.core.snapshot().pending.is_empty());
    app.quit().await;
}

/// TS "opens a profile link in Profiles, and a post under a username in the picker".
#[tokio::test(flavor = "multi_thread")]
async fn opens_a_profile_link_in_profiles_and_a_post_under_a_username_in_the_picker() {
    let fake = Arc::new(Fake::nothing());
    let mut app = start_fake(&fake).await;
    for url in [
        "https://www.instagram.com/sample.user/",
        "https://instagram.com/sample.user/reels/",
        "https://www.instagram.com/Sample.User/tagged/?igsh=x",
    ] {
        assert_eq!(
            app.link(url, CaptureSource::Manual, Some(session_jar()))
                .await,
            DownloadResponse::Accepted
        );
    }
    let profile = CoreEvent::OpenProfile("sample.user".into());
    assert_eq!(
        opens(app.drain()),
        [profile.clone(), profile.clone(), profile]
    );
    assert!(app.core.snapshot().instagram.signed_in);
    app.link(
        "https://www.instagram.com/sample.user/p/C1abcDEF/",
        CaptureSource::Manual,
        None,
    )
    .await;
    app.link(
        "https://www.instagram.com/sample.user/reel/C2reel/",
        CaptureSource::Manual,
        None,
    )
    .await;
    let links: Vec<InstagramLink> = app
        .core
        .snapshot()
        .pending
        .iter()
        .map(|id| app.core.get_pending_instagram(id).unwrap().link)
        .collect();
    assert_eq!(
        links,
        [
            InstagramLink::Post {
                code: "C1abcDEF".into()
            },
            InstagramLink::Post {
                code: "C2reel".into()
            }
        ]
    );
    app.quit().await;
}

/// TS "keeps a link's request to open a screen until the main window takes it, once".
#[tokio::test(flavor = "multi_thread")]
async fn keeps_a_links_request_to_open_a_screen_until_the_main_window_takes_it_once() {
    let fake = Arc::new(Fake::nothing());
    let app = start_fake(&fake).await;
    assert_eq!(app.core.take_open_request(), None);
    app.link(
        "https://www.instagram.com/sample.user/",
        CaptureSource::ContextMenu,
        Some(session_jar()),
    )
    .await;
    let profile = Some(OpenRequest::Profiles {
        username: "sample.user".into(),
    });
    // the snapshot shows it (for a window opened, or resynced, after the link) without taking it
    assert_eq!(app.core.snapshot().open_request, profile);
    assert_eq!(app.core.snapshot().open_request, profile);
    assert_eq!(app.core.take_open_request(), profile);
    assert_eq!(app.core.snapshot().open_request, None);
    assert_eq!(app.core.take_open_request(), None);
    app.link(
        "https://www.instagram.com/sample.user/saved/",
        CaptureSource::ContextMenu,
        None,
    )
    .await;
    assert_eq!(app.core.take_open_request(), Some(OpenRequest::Saved));
    app.quit().await;
}

// --- a folder per account ---

/// TS "puts a link's items in their account's folder, highlights under it, and in Instagram when that is switched
/// off".
#[tokio::test(flavor = "multi_thread")]
async fn puts_a_links_items_in_their_accounts_folder_highlights_under_it_and_in_instagram_when_switched_off()
 {
    let fake = Arc::new(
        Fake::new(Arc::new(|look, _| {
            async move {
                FindOutcome::Items {
                    items: vec![InstagramItem {
                        kind: InstagramMediaKind::Image,
                        url: format!("https://cdn.example/{look}.jpg"),
                        width: None,
                        height: None,
                        duration: None,
                        thumbnail: None,
                        media_id: Some(format!("{look}")),
                        shared: None,
                        owner: Some("someone".into()),
                    }],
                    details: None,
                }
            }
            .boxed()
        }))
        .signs_in(session_jar()),
    );
    let mut app = start_fake(&fake).await;
    assert_eq!(app.core.instagram_sign_in(None).await, Ok(true));
    async fn pick(app: &mut App, url: &str) -> Vec<PathBuf> {
        app.link(url, CaptureSource::Manual, None).await;
        let id = app.opened().await;
        assert!(matches!(
            app.core.find_instagram(&id).await,
            InstagramFindResult::Items { .. }
        ));
        app.core
            .confirm_instagram(&id, Vec::new(), Mode::Later)
            .await
            .unwrap();
        app.core
            .snapshot()
            .downloads
            .into_iter()
            .map(|d| PathBuf::from(d.record.dir))
            .collect()
    }
    let instagram = app.dl().join("Instagram");
    assert_eq!(
        pick(&mut app, "https://www.instagram.com/p/C1abcDEF/").await,
        [instagram.join("someone")]
    );
    assert!(
        pick(
            &mut app,
            "https://www.instagram.com/stories/highlights/17900000000000009/"
        )
        .await
        .contains(&instagram.join("someone").join("Highlights"))
    );
    app.core
        .update_settings(json!({ "instagramByAccount": false }))
        .await;
    let ids = app
        .core
        .snapshot()
        .downloads
        .into_iter()
        .map(|d| d.record.id)
        .collect();
    app.core.remove(ids, false).await;
    assert_eq!(
        pick(&mut app, "https://www.instagram.com/p/C1abcDEF/").await,
        [instagram]
    );
    app.quit().await;
}

// --- the demo ---

/// The demo's picker: three photos for a post, read signed in already; a pick downloads from the demo's server.
#[tokio::test(flavor = "multi_thread")]
async fn the_demos_picker_reads_three_photos_and_downloads_the_picked_one() {
    let server = TestServer::start().await;
    for n in 0..3u8 {
        server.set_file(
            &format!("/ig/{n}.png"),
            FileSpec {
                content_type: Some("image/png".into()),
                ..FileSpec::new(vec![n; 100])
            },
        );
    }
    let mut app = start(Arc::new(DemoPlatform::new(&server.url(""), false))).await;
    app.link(POST, CaptureSource::ContextMenu, None).await;
    let id = app.opened().await;
    let InstagramFindResult::Items { items } = app.core.find_instagram(&id).await else {
        panic!("no items");
    };
    let ids: Vec<_> = items.iter().filter_map(|i| i.media_id.clone()).collect();
    assert_eq!(ids, ["demo0", "demo1", "demo2"]);
    app.core
        .confirm_instagram(&id, vec![2], Mode::Now)
        .await
        .unwrap();
    let file = app.dl().join("Instagram").join("demo2.png");
    for _ in 0..500 {
        if file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(std::fs::read(&file).unwrap(), vec![2u8; 100]);
    app.quit().await;
}
