//! The Saved section's service (TS `saved-service.ts`; the "Instagram Saved" cases of `controller.test.ts` and the
//! backup slot's busy cases, plus the paths of its code no TS test names): a fake Instagram, a clock that moves only
//! when it waits, a fake CDN, real ledger and collections files in a temp folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, Headers};
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::{BackupState, BackupView, MediaFetch, SourceError};
use turbodl_core::instagram::backups::{
    BACKUP_RUNNING, Backups, BackupsDeps, NOTHING_TO_CONTINUE, StartReason, StartResult,
};
use turbodl_core::instagram::collections::CollectionsOptions;
use turbodl_core::instagram::collections_cache::CollectionsFile;
use turbodl_core::instagram::fake_page::{FakePage, FakePages, FakeScript};
use turbodl_core::instagram::ledger::LedgerStore;
use turbodl_core::instagram::pacer::{InstagramPacer, PaceClock, SLOW_DOWN};
use turbodl_core::instagram::saved::{SavedCollection, SavedSource};
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::{
    CollectionsResult, CollectionsSource, InstagramAccount, PageCollections, SavedPageResult,
    SavedService, SavedServiceDeps, SessionGate, SharedSession,
};
use turbodl_core::instagram::session::{Crypt, InstagramSession};
use turbodl_core::model::BrowserCookie;

const COLLECTIONS_1: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-1.json");

const CDN: &str = "https://cdn.test/ig";

// --- Instagram stood in for ---

/// A clock that moves only when it waits (or is told to).
#[derive(Default)]
struct Clock {
    now: Mutex<u64>,
    waits: Mutex<Vec<u64>>,
}

impl Clock {
    fn advance(&self, ms: u64) {
        *self.now.lock().unwrap() += ms;
    }
}

#[async_trait]
impl PaceClock for Clock {
    fn now(&self) -> u64 {
        *self.now.lock().unwrap()
    }

    async fn wait(&self, ms: u64, _cancel: Option<&CancellationToken>) {
        self.waits.lock().unwrap().push(ms);
        self.advance(ms);
    }
}

fn picture(name: &str) -> Value {
    json!({ "candidates": [{ "url": format!("{CDN}/{name}.jpg"), "width": 640, "height": 640 }] })
}

fn photo(pk: &str) -> Value {
    json!({ "pk": pk, "code": format!("C{pk}"), "image_versions2": picture(pk) })
}

fn video(pk: &str) -> Value {
    json!({
        "pk": pk,
        "code": format!("C{pk}"),
        "image_versions2": picture(&format!("{pk}-cover")),
        "video_versions": [{ "url": format!("{CDN}/{pk}.mp4"), "width": 640, "height": 640 }],
    })
}

fn carousel(pk: &str, children: Vec<Value>) -> Value {
    json!({ "pk": pk, "code": format!("C{pk}"), "image_versions2": picture(pk), "carousel_media": children })
}

/// Instagram's REST answers: the account's username, and every feed these posts on one page (TS `savedGet`).
struct FakeInstagram {
    posts: Vec<Value>,
    /// The first feed request answers 429.
    limit_first: bool,
    /// What the username request answers with.
    username_status: u16,
    feeds: AtomicUsize,
    /// Each request with the clock's time when it was sent.
    sent: Arc<Mutex<Vec<(String, u64)>>>,
    clock: Arc<Clock>,
}

#[async_trait]
impl HttpGet for FakeInstagram {
    async fn get(
        &self,
        url: &str,
        _headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.sent
            .lock()
            .unwrap()
            .push((url.to_string(), self.clock.now()));
        if url.ends_with("/web_form_data/") {
            let body = json!({ "form_data": { "username": "sample.user" }, "status": "ok" });
            return Ok(HttpAnswer {
                status: self.username_status,
                body: body.to_string(),
            });
        }
        if self.limit_first && self.feeds.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(HttpAnswer {
                status: 429,
                body: String::new(),
            });
        }
        let items: Vec<Value> = self.posts.iter().map(|m| json!({ "media": m })).collect();
        let body = json!({ "items": items, "more_available": false, "status": "ok" });
        Ok(HttpAnswer {
            status: 200,
            body: body.to_string(),
        })
    }
}

/// The saved page's collections reader: answers what it is told, counting the calls.
struct FakeCollections {
    answer: Mutex<Result<Option<Vec<SavedCollection>>, String>>,
    calls: Mutex<Vec<(String, Vec<BrowserCookie>)>>,
    /// When set, a read answers only once this is notified.
    gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

#[async_trait]
impl CollectionsSource for FakeCollections {
    async fn collections(
        &self,
        username: &str,
        cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((username.to_string(), cookies));
        let gate = self.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        self.answer.lock().unwrap().clone()
    }
}

/// The CDN: 800 bytes a photo, 1600 a video; with `hang`, the first fetch waits to be called off, then takes 50 ms
/// to clean up.
#[derive(Default)]
struct FakeCdn {
    hang: bool,
    hung: AtomicBool,
    cleaned: Arc<AtomicBool>,
    /// Told once the first fetch hangs.
    hanging: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl MediaFetch for FakeCdn {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        _headers: &Headers,
        _progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        if self.hang && !self.hung.swap(true, Ordering::SeqCst) {
            self.hanging.notify_one();
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.cleaned.store(true, Ordering::SeqCst);
            return Err("Cancelled.".into());
        }
        let bytes = if url.ends_with(".mp4") {
            vec![6; 1600]
        } else {
            vec![5; 800]
        };
        fs::write(file, bytes).unwrap();
        Ok(())
    }
}

/// A stand-in store (no real one is ever touched) whose key takes until `release` to forget, telling `entered` as
/// it starts, or fails to forget.
struct KeyStore {
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    fails: bool,
}

impl KeyStore {
    /// The store, what tells the test the forget started, and what lets it end.
    fn slow() -> (
        Arc<Self>,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (entered, started) = std::sync::mpsc::channel();
        let (go, release) = std::sync::mpsc::channel();
        let store = Self {
            entered: Mutex::new(entered),
            release: Mutex::new(release),
            fails: false,
        };
        (Arc::new(store), started, go)
    }

    fn failing() -> Arc<Self> {
        let (store, _, go) = Self::slow();
        go.send(()).unwrap();
        let store = Arc::into_inner(store).unwrap();
        Arc::new(Self {
            fails: true,
            ..store
        })
    }
}

impl Crypt for KeyStore {
    fn available(&self) -> bool {
        false
    }
    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        Ok(sealed.to_vec())
    }
    fn forget(&self) -> io::Result<()> {
        let _ = self.entered.lock().unwrap().send(());
        let _ = self.release.lock().unwrap().recv();
        if self.fails {
            Err(io::Error::other("the key is locked"))
        } else {
            Ok(())
        }
    }
}

/// A system store that keeps the session on disk, saying what it did; forgetting the key waits until let go.
struct Recording {
    did: Mutex<Vec<&'static str>>,
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Recording {
    fn did(&self) -> Vec<&'static str> {
        self.did.lock().unwrap().clone()
    }
}

impl Crypt for Recording {
    fn available(&self) -> bool {
        true
    }
    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        self.did.lock().unwrap().push("encrypt");
        Ok(plain.to_vec())
    }
    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        Ok(sealed.to_vec())
    }
    fn forget(&self) -> io::Result<()> {
        self.did.lock().unwrap().push("forget");
        let _ = self.entered.lock().unwrap().send(());
        let _ = self.release.lock().unwrap().recv();
        self.did.lock().unwrap().push("forgotten");
        Ok(())
    }
}

/// No system store: the session is kept in memory only.
struct NoStore;

impl Crypt for NoStore {
    fn available(&self) -> bool {
        false
    }
    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        Ok(sealed.to_vec())
    }
}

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

fn session_jar(id: &str) -> Vec<BrowserCookie> {
    vec![cookie("sessionid", id), cookie("csrftoken", "c")]
}

fn collection(id: &str, name: &str, count: Option<i64>, is_all: bool) -> SavedCollection {
    SavedCollection {
        id: id.into(),
        name: name.into(),
        count,
        cover: None,
        is_all,
    }
}

fn own_collections() -> Vec<SavedCollection> {
    vec![
        collection("100", "All posts", Some(40), true),
        collection("102", "Trips", Some(2), false),
    ]
}

// --- the rig ---

struct Setup {
    posts: Vec<Value>,
    collections: Result<Option<Vec<SavedCollection>>, String>,
    limit_first: bool,
    username_status: u16,
    hang: bool,
    crypt: Arc<dyn Crypt>,
    /// The browser's agent, which every request with the session needs.
    agent: Agent,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            posts: vec![carousel("3", vec![photo("31"), video("32")]), photo("1")],
            collections: Ok(Some(own_collections())),
            limit_first: false,
            username_status: 200,
            hang: false,
            crypt: Arc::new(NoStore),
            agent: "TestAgent/1".into(),
        }
    }
}

struct Rig {
    service: SavedService,
    session: SharedSession,
    /// What every writer of the session holds (a sign-in's save, a sign-out's clear).
    gate: SessionGate,
    clock: Arc<Clock>,
    sent: Arc<Mutex<Vec<(String, u64)>>>,
    collections: Arc<FakeCollections>,
    sign_outs: Arc<AtomicUsize>,
    views: Arc<Mutex<Vec<BackupView>>>,
    backups: Backups,
    cleaned: Arc<AtomicBool>,
    hanging: Arc<tokio::sync::Notify>,
    user_data: PathBuf,
    downloads: PathBuf,
    _root: tempfile::TempDir,
}

impl Rig {
    fn sign_in(&self, id: &str) {
        assert!(
            self.session
                .write()
                .unwrap()
                .take(&session_jar(id))
                .unwrap()
        );
    }

    fn asked(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect()
    }

    fn feeds(&self) -> Vec<(String, u64)> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter(|(u, _)| u.contains("/feed/"))
            .cloned()
            .collect()
    }

    fn waits(&self) -> Vec<u64> {
        self.clock.waits.lock().unwrap().clone()
    }

    fn cache(&self) -> CollectionsFile {
        CollectionsFile::in_dir(&self.user_data)
    }

    async fn backup_ends(&self) -> BackupView {
        for _ in 0..400 {
            if let Some(view) = self.backups.view()
                && view.state != BackupState::Running
            {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the backup didn't end: {:?}", self.backups.view());
    }
}

fn rig(o: Setup) -> Rig {
    let root = tempfile::tempdir().unwrap();
    let user_data = root.path().join("data");
    let downloads = root.path().join("dl");
    fs::create_dir_all(&user_data).unwrap();
    let clock = Arc::new(Clock::default());
    let pacer = Arc::new(InstagramPacer::new(clock.clone()));
    let views: Arc<Mutex<Vec<BackupView>>> = Arc::default();
    let cdn = FakeCdn {
        hang: o.hang,
        ..FakeCdn::default()
    };
    let cleaned = cdn.cleaned.clone();
    let hanging = cdn.hanging.clone();
    let backups = Backups::new(BackupsDeps {
        ledgers: Arc::new(LedgerStore::new(user_data.join("instagram-backups"))),
        fetch: Arc::new(cdn),
        clock: clock.clone(),
        headers: Arc::new(Headers::new),
        held: Arc::new({
            let pacer = pacer.clone();
            move || pacer.held()
        }),
        on_backup: Arc::new({
            let views = views.clone();
            move |view: &BackupView| views.lock().unwrap().push(view.clone())
        }),
    });
    let session: SharedSession = Arc::new(RwLock::new(InstagramSession::new(
        user_data.join("instagram-session.bin"),
        o.crypt,
    )));
    let gate = SessionGate::default();
    let sent: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
    let collections = Arc::new(FakeCollections {
        answer: Mutex::new(o.collections),
        calls: Mutex::default(),
        gate: Mutex::default(),
    });
    let sign_outs = Arc::new(AtomicUsize::new(0));
    let service = SavedService::new(SavedServiceDeps {
        session: session.clone(),
        writer: gate.clone(),
        agent: o.agent,
        get: Box::new(FakeInstagram {
            posts: o.posts,
            limit_first: o.limit_first,
            username_status: o.username_status,
            feeds: AtomicUsize::new(0),
            sent: sent.clone(),
            clock: clock.clone(),
        }),
        collections: collections.clone(),
        sign_out: Arc::new({
            let sign_outs = sign_outs.clone();
            move || {
                sign_outs.fetch_add(1, Ordering::SeqCst);
                async {}.boxed()
            }
        }),
        user_data_dir: user_data.clone(),
        base_dir: Arc::new({
            let downloads = downloads.clone();
            move || downloads.clone()
        }),
        pacer,
        backups: backups.clone(),
    });
    Rig {
        service,
        session,
        gate,
        clock,
        sent,
        collections,
        sign_outs,
        views,
        backups,
        cleaned,
        hanging,
        user_data,
        downloads,
        _root: root,
    }
}

fn signed_in(o: Setup) -> Rig {
    let r = rig(o);
    r.sign_in("s");
    r
}

/// The ids listed, by a read that said nothing went wrong.
fn list(result: CollectionsResult) -> Vec<String> {
    match result {
        CollectionsResult::List { list, error: None } => list.into_iter().map(|c| c.id).collect(),
        other => panic!("{other:?}"),
    }
}

fn no_collections() -> CollectionsResult {
    CollectionsResult::List {
        list: vec![],
        error: None,
    }
}

fn page_ids(result: &SavedPageResult) -> Vec<String> {
    match result {
        SavedPageResult::Page { page } => page.posts.iter().map(|p| p.id.clone()).collect(),
        other => panic!("{other:?}"),
    }
}

fn collection_source(id: &str) -> SavedSource {
    SavedSource::Collection { id: id.into() }
}

// --- the account (controller.test "Instagram Saved") ---

#[tokio::test]
async fn shows_the_signed_in_accounts_username_and_asks_instagram_nothing_without_a_session() {
    let r = rig(Setup::default());
    assert_eq!(
        r.service.account_info().await,
        InstagramAccount {
            signed_in: false,
            username: None
        }
    );
    assert!(r.asked().is_empty());
    r.sign_in("s");
    assert_eq!(
        r.service.account_info().await,
        InstagramAccount {
            signed_in: true,
            username: Some("sample.user".into())
        }
    );
}

#[tokio::test]
async fn asks_the_username_once_per_session() {
    let r = signed_in(Setup::default());
    assert_eq!(
        r.service.username_if_any().await.as_deref(),
        Some("sample.user")
    );
    r.service.account_info().await;
    assert_eq!(r.asked().len(), 1);
    // another session is another account, maybe
    r.sign_in("t");
    r.service.account_info().await;
    assert_eq!(r.asked().len(), 2);
}

#[tokio::test]
async fn takes_a_session_instagram_turned_away_for_signed_out_and_one_it_wont_name_for_signed_in() {
    let r = signed_in(Setup {
        username_status: 401,
        ..Setup::default()
    });
    assert_eq!(
        r.service.account_info().await,
        InstagramAccount {
            signed_in: false,
            username: None
        }
    );
    let r = signed_in(Setup {
        username_status: 500,
        ..Setup::default()
    });
    assert_eq!(
        r.service.account_info().await,
        InstagramAccount {
            signed_in: true,
            username: None
        }
    );
    assert_eq!(r.service.username_if_any().await, None);
}

#[tokio::test]
async fn knows_the_username_from_memory_then_from_the_collections_file_without_asking() {
    let r = signed_in(Setup::default());
    assert_eq!(r.service.known_username(), None);
    r.cache().write("cached.user", &own_collections()).unwrap();
    assert_eq!(r.service.known_username().as_deref(), Some("cached.user"));
    r.service.account_info().await;
    assert_eq!(r.service.known_username().as_deref(), Some("sample.user"));
    // another session's name is not this one's
    r.sign_in("t");
    assert_eq!(r.service.known_username().as_deref(), Some("cached.user"));
    assert_eq!(r.asked().len(), 1);
}

#[tokio::test]
async fn forgets_the_session_on_sign_out() {
    let r = signed_in(Setup::default());
    r.service.collections(true).await;
    r.service.page(&SavedSource::All, None).await;
    r.service.sign_out().await.unwrap();
    assert_eq!(
        r.service.account_info().await,
        InstagramAccount {
            signed_in: false,
            username: None
        }
    );
    assert_eq!(r.sign_outs.load(Ordering::SeqCst), 1);
    assert!(!r.session.read().unwrap().signed_in());
    // the collections file says nothing any more, and nothing served is picked
    assert_eq!(
        fs::read_to_string(r.user_data.join("instagram-collections.json")).unwrap(),
        "{}"
    );
    assert_eq!(r.service.known_username(), None);
    assert!(r.service.picked_items(&["1".into()]).is_empty());
    assert_eq!(
        r.service.collections(false).await,
        CollectionsResult::SignedOut
    );
    r.sign_in("t");
    assert_eq!(r.service.collections(false).await, no_collections());
}

#[tokio::test]
async fn stops_the_backup_and_waits_for_its_item_in_flight_before_signing_out() {
    let r = signed_in(Setup {
        hang: true,
        ..Setup::default()
    });
    r.service.collections(true).await;
    assert_eq!(r.service.start_backup("102").await, StartResult::Ok);
    r.hanging.notified().await;
    r.service.sign_out().await.unwrap();
    assert!(r.cleaned.load(Ordering::SeqCst));
    assert_eq!(r.backups.view().unwrap().state, BackupState::Stopped);
}

#[tokio::test]
async fn forgets_the_key_without_holding_the_session_and_after_forgetting_the_rest() {
    let (store, started, go) = KeyStore::slow();
    let r = signed_in(Setup {
        crypt: store,
        ..Setup::default()
    });
    let signing_out = tokio::spawn({
        let service = r.service.clone();
        async move { service.sign_out().await }
    });
    let mut entered = false;
    for _ in 0..5000 {
        if started.try_recv().is_ok() {
            entered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(entered);
    // the session is gone from memory already, and free to be read or signed in again meanwhile
    assert!(!r.session.try_read().unwrap().signed_in());
    assert!(r.session.try_write().is_ok());
    go.send(()).unwrap();
    signing_out.await.unwrap().unwrap();
    assert_eq!(r.sign_outs.load(Ordering::SeqCst), 1);
}

/// A sign-in that lands while a sign-out forgets the key waits for it (it holds the writers' gate from clearing the
/// session through forgetting the key): saved before, it would be sealed with the key being forgotten and lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_during_a_sign_out_waits_until_the_key_is_forgotten() {
    let (entered, started) = std::sync::mpsc::channel();
    let (go, release) = std::sync::mpsc::channel();
    let store = Arc::new(Recording {
        did: Mutex::default(),
        entered: Mutex::new(entered),
        release: Mutex::new(release),
    });
    let r = signed_in(Setup {
        crypt: store.clone(),
        ..Setup::default()
    });
    store.did.lock().unwrap().clear();
    let signing_out = tokio::spawn({
        let service = r.service.clone();
        async move { service.sign_out().await }
    });
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    // a sign-in now, as the app saves one: under the writers' gate
    let signing_in = std::thread::spawn({
        let (gate, session) = (r.gate.clone(), r.session.clone());
        move || {
            let _writer = gate.lock().unwrap();
            session.write().unwrap().take(&session_jar("new")).unwrap()
        }
    });
    // a negative check: a short settle, and the sign-in hasn't saved (the order below proves it waited)
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(store.did(), ["forget"]);
    go.send(()).unwrap();
    signing_out.await.unwrap().unwrap();
    assert!(signing_in.join().unwrap());
    assert_eq!(store.did(), ["forget", "forgotten", "encrypt"]);
    assert!(r.session.read().unwrap().signed_in());
}

#[tokio::test]
async fn signs_out_all_the_way_and_says_so_when_the_key_cant_be_forgotten() {
    let r = signed_in(Setup {
        crypt: KeyStore::failing(),
        ..Setup::default()
    });
    r.service.collections(true).await;
    let err = r.service.sign_out().await.unwrap_err();
    assert_eq!(err.to_string(), "the key is locked");
    // every step ran all the same
    assert!(!r.session.read().unwrap().signed_in());
    assert_eq!(
        fs::read_to_string(r.user_data.join("instagram-collections.json")).unwrap(),
        "{}"
    );
    assert_eq!(r.service.known_username(), None);
    assert_eq!(r.sign_outs.load(Ordering::SeqCst), 1);
}

// --- collections ---

#[tokio::test]
async fn answers_signed_out_for_collections_without_a_session() {
    let r = rig(Setup::default());
    assert_eq!(
        r.service.collections(true).await,
        CollectionsResult::SignedOut
    );
    assert_eq!(
        r.service.collections(false).await,
        CollectionsResult::SignedOut
    );
    assert!(r.asked().is_empty());
}

#[tokio::test]
async fn reads_the_collections_with_the_session_and_keeps_them_in_the_electron_files_shape() {
    let r = signed_in(Setup::default());
    assert_eq!(list(r.service.collections(true).await), ["100", "102"]);
    let calls = r.collections.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "sample.user");
    assert_eq!(calls[0].1, session_jar("s"));
    let file: Value = serde_json::from_str(
        &fs::read_to_string(r.user_data.join("instagram-collections.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        file,
        json!({ "username": "sample.user", "list": [
            { "id": "100", "name": "All posts", "count": 40, "isAll": true },
            { "id": "102", "name": "Trips", "count": 2, "isAll": false },
        ] })
    );
}

#[tokio::test]
async fn shows_the_kept_collections_without_reading_them_unless_refreshed() {
    let r = signed_in(Setup::default());
    assert_eq!(r.service.collections(false).await, no_collections());
    r.cache().write("sample.user", &own_collections()).unwrap();
    assert_eq!(list(r.service.collections(false).await), ["100", "102"]);
    // what was shown stays, though the file changes
    r.cache().clear().unwrap();
    assert_eq!(list(r.service.collections(false).await), ["100", "102"]);
    assert!(r.asked().is_empty());
    assert!(r.collections.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn keeps_the_kept_collections_of_the_same_account_when_the_page_lists_none() {
    let r = signed_in(Setup {
        collections: Ok(None),
        ..Setup::default()
    });
    r.cache().write("sample.user", &own_collections()).unwrap();
    assert_eq!(list(r.service.collections(true).await), ["100", "102"]);
    // another account's are not shown
    r.cache().write("someone.else", &own_collections()).unwrap();
    assert_eq!(r.service.collections(true).await, no_collections());
}

#[tokio::test]
async fn keeps_what_it_showed_when_the_page_lists_none_and_the_file_is_another_accounts() {
    let r = signed_in(Setup::default());
    assert_eq!(list(r.service.collections(true).await), ["100", "102"]);
    *r.collections.answer.lock().unwrap() = Ok(None);
    r.cache()
        .write("someone.else", &[collection("7", "Other", None, false)])
        .unwrap();
    assert_eq!(list(r.service.collections(true).await), ["100", "102"]);
}

#[tokio::test]
async fn keeps_nothing_of_a_collections_read_a_sign_out_came_in_the_middle_of() {
    let r = signed_in(Setup::default());
    let gate = Arc::new(tokio::sync::Notify::new());
    *r.collections.gate.lock().unwrap() = Some(gate.clone());
    let reading = tokio::spawn({
        let service = r.service.clone();
        async move { service.collections(true).await }
    });
    while r.collections.calls.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    r.service.sign_out().await.unwrap();
    gate.notify_one();
    // the read's answer is shown to whoever asked, but neither kept nor written
    assert_eq!(list(reading.await.unwrap()), ["100", "102"]);
    assert_eq!(
        fs::read_to_string(r.user_data.join("instagram-collections.json")).unwrap(),
        "{}"
    );
    r.sign_in("t");
    assert_eq!(r.service.collections(false).await, no_collections());
}

#[tokio::test]
async fn shows_what_it_has_and_says_why_when_the_saved_page_could_not_be_opened() {
    let r = signed_in(Setup {
        collections: Err("No Chrome or Edge was found.".into()),
        ..Setup::default()
    });
    // what one that listed none would show, and the reason
    r.cache().write("sample.user", &own_collections()).unwrap();
    assert_eq!(
        r.service.collections(true).await,
        CollectionsResult::List {
            list: own_collections(),
            error: Some("No Chrome or Edge was found.".into()),
        }
    );
    r.cache().write("someone.else", &own_collections()).unwrap();
    assert_eq!(
        r.service.collections(true).await,
        CollectionsResult::List {
            list: vec![],
            error: Some("No Chrome or Edge was found.".into()),
        }
    );
    // nothing written over what was kept
    assert_eq!(r.cache().read().unwrap().username, "someone.else");
}

#[tokio::test]
async fn shows_what_it_has_and_why_when_instagram_wont_name_the_account_and_signed_out_when_it_turns_the_session_away()
 {
    let r = signed_in(Setup {
        username_status: 500,
        ..Setup::default()
    });
    r.cache().write("sample.user", &own_collections()).unwrap();
    let CollectionsResult::List { list: shown, error } = r.service.collections(true).await else {
        panic!("no list");
    };
    let ids: Vec<String> = shown.into_iter().map(|c| c.id).collect();
    assert_eq!(ids, ["100", "102"]);
    assert!(error.is_some_and(|e| e.contains("500")));
    // Instagram asking to slow down: what it has, and nothing more said
    let r = signed_in(Setup {
        username_status: 429,
        ..Setup::default()
    });
    r.cache().write("sample.user", &own_collections()).unwrap();
    assert_eq!(list(r.service.collections(true).await), ["100", "102"]);
    let r = signed_in(Setup {
        username_status: 401,
        ..Setup::default()
    });
    assert_eq!(
        r.service.collections(true).await,
        CollectionsResult::SignedOut
    );
    assert!(r.collections.calls.lock().unwrap().is_empty());
}

/// Asking the account's username needs the browser's agent first: with no browser installed, a refresh shows what
/// was known and says why, as the feeds do (the saved page is never asked for).
#[tokio::test]
async fn says_why_the_collections_werent_read_when_no_browser_gives_the_agent() {
    let r = signed_in(Setup {
        agent: Agent::resolved_by(Arc::new(|| {
            async { Err("No Chrome or Edge was found.".to_string()) }.boxed()
        })),
        ..Setup::default()
    });
    r.cache().write("sample.user", &own_collections()).unwrap();
    assert_eq!(
        r.service.collections(true).await,
        CollectionsResult::List {
            list: own_collections(),
            error: Some("No Chrome or Edge was found.".into()),
        }
    );
    assert!(r.collections.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reads_the_collections_from_the_accounts_saved_page_with_the_session() {
    let page = FakePage::new(FakeScript::documents(vec![COLLECTIONS_1.into()]));
    let pages = FakePages::new([page.clone()]);
    let source = PageCollections {
        pages: Arc::new(pages.clone()),
        options: CollectionsOptions {
            poll: 5,
            timeout: 200,
            ..CollectionsOptions::default()
        },
    };
    let listed = source
        .collections("sample.user", session_jar("s"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(listed[0].name, "All posts");
    let opened = pages.opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].cookies, session_jar("s"));
    assert_eq!(
        page.record().loads,
        ["https://www.instagram.com/sample.user/saved/"]
    );
    assert!(page.wait_closed().await);
}

#[tokio::test]
async fn says_why_the_saved_page_could_not_be_opened() {
    let page = FakePage::new(FakeScript {
        load_error: Some("No Chrome or Edge was found.".into()),
        ..FakeScript::default()
    });
    let source = PageCollections {
        pages: Arc::new(FakePages::new([page])),
        options: CollectionsOptions {
            poll: 5,
            timeout: 200,
            ..CollectionsOptions::default()
        },
    };
    assert_eq!(
        source.collections("sample.user", session_jar("s")).await,
        Err("No Chrome or Edge was found.".to_string())
    );
}

// --- pages and picks ---

#[tokio::test]
async fn never_asks_for_saved_pages_closer_than_1_5_s_apart() {
    let r = signed_in(Setup::default());
    let (a, b) = tokio::join!(
        r.service.page(&SavedSource::All, None),
        r.service.page(&SavedSource::All, None)
    );
    assert_eq!(page_ids(&a), ["3", "1"]);
    assert_eq!(page_ids(&b), ["3", "1"]);
    assert_eq!(r.waits(), [1500]);
}

#[tokio::test]
async fn sends_only_the_latest_feeds_request_when_the_grid_switched_feeds_before_the_others_were_sent()
 {
    let r = signed_in(Setup::default());
    let (trips, other) = (collection_source("102"), collection_source("103"));
    let (a, b, c) = tokio::join!(
        r.service.page(&trips, None),
        r.service.page(&other, None),
        r.service.page(&SavedSource::All, None)
    );
    let dropped = SavedPageResult::Failed {
        message: "Another feed was asked for.".into(),
    };
    assert_eq!(a, dropped);
    assert_eq!(b, dropped);
    assert_eq!(page_ids(&c), ["3", "1"]);
    assert_eq!(
        r.feeds().into_iter().map(|f| f.0).collect::<Vec<_>>(),
        ["https://www.instagram.com/api/v1/feed/saved/posts/"]
    );
}

#[tokio::test]
async fn asks_a_collections_feed_with_the_cursor_it_was_given() {
    let r = signed_in(Setup::default());
    r.service
        .page(&collection_source("102"), Some("abc="))
        .await;
    assert_eq!(
        r.feeds()[0].0,
        "https://www.instagram.com/api/v1/feed/collection/102/posts/?max_id=abc%3D"
    );
}

#[tokio::test]
async fn answers_signed_out_for_a_page_without_a_session_asking_nothing() {
    let r = rig(Setup::default());
    assert_eq!(
        r.service.page(&SavedSource::All, None).await,
        SavedPageResult::SignedOut
    );
    assert!(r.asked().is_empty());
}

#[tokio::test]
async fn opens_picked_posts_items_in_pick_order_without_reading_a_page() {
    let r = signed_in(Setup::default());
    let answer = r.service.page(&SavedSource::All, None).await;
    assert_eq!(page_ids(&answer), ["3", "1"]);
    let asked = r.asked().len();
    let items = r
        .service
        .picked_items(&["1".into(), "3".into(), "never-served".into()]);
    assert_eq!(
        items
            .iter()
            .map(|i| i.media_id.clone().unwrap())
            .collect::<Vec<_>>(),
        ["1", "31", "32"]
    );
    assert_eq!(r.asked().len(), asked);
}

#[tokio::test]
async fn asks_instagram_nothing_for_a_while_after_it_asked_to_slow_down_neither_for_the_grid_nor_for_a_backup()
 {
    let r = signed_in(Setup {
        limit_first: true,
        ..Setup::default()
    });
    r.service.collections(true).await;
    assert_eq!(
        r.service.page(&SavedSource::All, None).await,
        SavedPageResult::RateLimited
    );
    let sent = r.asked().len();
    assert_eq!(
        r.service.page(&SavedSource::All, None).await,
        SavedPageResult::RateLimited
    );
    assert_eq!(
        r.service.start_backup("102").await,
        StartResult::refused(SLOW_DOWN, StartReason::RateLimited)
    );
    assert_eq!(r.asked().len(), sent);
    r.clock.advance(2 * 60_000);
    assert!(matches!(
        r.service.page(&SavedSource::All, None).await,
        SavedPageResult::Page { .. }
    ));
}

#[tokio::test]
async fn says_what_failed_for_a_feed_instagram_answered_with_an_error() {
    struct Failing;
    #[async_trait]
    impl HttpGet for Failing {
        async fn get(
            &self,
            url: &str,
            _headers: &Headers,
            _cancel: &CancellationToken,
        ) -> Result<HttpAnswer, EngineError> {
            if url.contains("/feed/") {
                Ok(HttpAnswer {
                    status: 500,
                    body: "oops".into(),
                })
            } else {
                Err(EngineError::Other("offline".into()))
            }
        }
    }
    let r = signed_in(Setup::default());
    let service = SavedService::new(SavedServiceDeps {
        session: r.session.clone(),
        writer: r.gate.clone(),
        agent: "TestAgent/1".into(),
        get: Box::new(Failing),
        collections: r.collections.clone(),
        sign_out: Arc::new(|| async {}.boxed()),
        user_data_dir: r.user_data.clone(),
        base_dir: Arc::new(PathBuf::new),
        pacer: Arc::new(InstagramPacer::new(r.clock.clone())),
        backups: r.backups.clone(),
    });
    assert_eq!(
        service.page(&SavedSource::All, None).await,
        SavedPageResult::Failed {
            message: "Instagram answered HTTP 500.".into()
        }
    );
    assert_eq!(service.username_if_any().await, None);
}

// --- backups ---

#[tokio::test]
async fn backs_up_only_the_owners_collections_one_at_a_time() {
    let r = signed_in(Setup {
        hang: true,
        ..Setup::default()
    });
    r.service.collections(true).await;
    let not_own = StartResult::refused(
        "Only your own collections can be backed up.",
        StartReason::Error,
    );
    assert_eq!(r.service.start_backup("100").await, not_own);
    assert_eq!(r.service.start_backup("999").await, not_own);
    assert_eq!(r.service.start_backup("102").await, StartResult::Ok);
    assert_eq!(
        r.service.start_backup("102").await,
        StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
    );
    r.backups.stop().await;
}

#[tokio::test]
async fn backs_a_collection_up_into_its_folder_and_reports_its_progress() {
    let r = signed_in(Setup::default());
    r.service.collections(true).await;
    assert_eq!(r.service.start_backup("102").await, StartResult::Ok);
    let view = r.backup_ends().await;
    assert_eq!(
        (
            view.state,
            view.name.as_str(),
            view.done,
            view.left,
            view.saved
        ),
        (BackupState::Finished, "Trips", 2, Some(0), 3)
    );
    let folder = r.downloads.join("Instagram").join("Saved").join("Trips");
    assert_eq!(fs::read(folder.join("32.mp4")).unwrap().len(), 1600);
    assert!(folder.join("31.jpg").exists());
    assert!(
        r.views
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.state == BackupState::Running)
    );
    // the backup is the collection's own, kept by its id
    let target = r.backups.target().unwrap();
    assert_eq!(target.id, "102");
    assert!(target.allows_early_stop);
    assert_eq!(target.count, Some(2));
}

#[tokio::test]
async fn reads_a_collection_kept_in_the_file_for_a_backup() {
    let r = signed_in(Setup::default());
    r.cache().write("sample.user", &own_collections()).unwrap();
    assert_eq!(r.service.start_backup("102").await, StartResult::Ok);
    assert_eq!(r.backup_ends().await.state, BackupState::Finished);
}

#[tokio::test]
async fn names_a_collections_folder_safely() {
    let r = signed_in(Setup {
        collections: Ok(Some(vec![collection(
            "105",
            "Trips: 2024/25?",
            None,
            false,
        )])),
        ..Setup::default()
    });
    r.service.collections(true).await;
    r.service.start_backup("105").await;
    r.backup_ends().await;
    let folders: Vec<String> = fs::read_dir(r.downloads.join("Instagram").join("Saved"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(folders.len(), 1);
    assert!(!folders[0].contains([':', '/', '?']));
}

#[tokio::test]
async fn names_a_collection_without_a_name_by_its_id() {
    let r = signed_in(Setup {
        collections: Ok(Some(vec![collection(
            "105",
            " \u{feff}\u{a0}",
            None,
            false,
        )])),
        ..Setup::default()
    });
    r.service.collections(true).await;
    r.service.start_backup("105").await;
    r.backup_ends().await;
    assert!(
        r.downloads
            .join("Instagram")
            .join("Saved")
            .join("Collection 105")
            .is_dir()
    );
}

#[tokio::test]
async fn estimates_a_backup_from_the_posts_loaded_so_far() {
    let r = signed_in(Setup {
        posts: vec![
            carousel("3", vec![video("31"), photo("32")]),
            carousel("4", vec![video("41"), photo("42"), photo("43")]),
        ],
        collections: Ok(Some(vec![collection("102", "Trips", Some(10), false)])),
        ..Setup::default()
    });
    r.service.collections(true).await;
    r.service.page(&collection_source("102"), None).await;
    // the grid's All feed is another feed's sample
    r.service.page(&SavedSource::All, None).await;
    let plan = r.service.plan("102");
    assert_eq!(plan.count, Some(10));
    assert_eq!(
        plan.bytes,
        Some(10.0 * (2.0 * 8_000_000.0 + 3.0 * 600_000.0) / 2.0)
    );
    assert!(!plan.large);
    assert!(!plan.resumes);
    assert!(plan.free_bytes.unwrap() > 0);
}

#[tokio::test]
async fn keeps_each_post_once_in_a_feeds_sample() {
    let r = signed_in(Setup {
        collections: Ok(Some(vec![collection("102", "Trips", Some(10), false)])),
        ..Setup::default()
    });
    r.service.collections(true).await;
    r.service.page(&collection_source("102"), None).await;
    let once = r.service.plan("102").bytes;
    r.service.page(&collection_source("102"), None).await;
    assert_eq!(r.service.plan("102").bytes, once);
}

#[tokio::test]
async fn plans_an_unknown_collection_with_nothing_known() {
    let r = signed_in(Setup::default());
    let plan = r.service.plan("999");
    assert_eq!(
        (plan.count, plan.bytes, plan.large, plan.resumes),
        (None, None, false, false)
    );
}

#[tokio::test]
async fn spaces_every_saved_feed_request_1_5_s_apart_a_backups_and_the_grids_alike() {
    let r = signed_in(Setup::default());
    r.service.collections(true).await;
    r.service.start_backup("102").await;
    r.service.page(&SavedSource::All, None).await;
    r.backup_ends().await;
    let feeds = r.feeds();
    assert_eq!(feeds.len(), 2);
    assert!(feeds[1].1 - feeds[0].1 >= 1500);
}

#[tokio::test]
async fn continues_a_collections_backup_through_the_service_while_it_is_there() {
    let r = signed_in(Setup::default());
    r.service.collections(true).await;
    r.service.start_backup("102").await;
    r.backup_ends().await;
    assert_eq!(r.backups.continue_last().await, StartResult::Ok);
    assert_eq!(r.backup_ends().await.state, BackupState::Finished);
    // the slot keeps no service alive: once it is gone, there is nothing to continue
    let Rig {
        service, backups, ..
    } = r;
    drop(service);
    assert_eq!(
        backups.continue_last().await,
        StartResult::failed(NOTHING_TO_CONTINUE)
    );
}

/// The service's futures can be moved to other threads.
#[allow(dead_code)]
fn futures_are_send(service: SavedService) {
    fn send<F: std::future::Future + Send>(_: F) {}
    let all = SavedSource::All;
    send(service.account_info());
    send(service.username_if_any());
    send(service.sign_out());
    send(service.collections(true));
    send(service.page(&all, None));
    send(service.start_backup("1"));
}
