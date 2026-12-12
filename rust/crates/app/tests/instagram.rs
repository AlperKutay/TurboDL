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
use turbodl_app::instagram::view::InstagramState;
use turbodl_core::engine::http::{EngineError, Headers};
use turbodl_core::instagram::driver::{NO_BROWSER, SignInWindow};
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::saved::SavedCollection;
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::{CollectionsSource, InstagramAccount, SignOutHook};
use turbodl_core::instagram::session::{Crypt, InstagramSession};
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::model::BrowserCookie;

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
    /// Told when a forget starts; it then waits for `release`.
    forgetting: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl FakeStore {
    fn new() -> Self {
        Self {
            did: Mutex::default(),
            decrypts: true,
            forgetting: Mutex::default(),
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
            memory_only: true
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
            memory_only: true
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
            memory_only: false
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
    assert!(!app.core.snapshot().instagram.signed_in);
    assert!(app.data_dir().join("instagram-session.bin").exists());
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
            memory_only: true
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
