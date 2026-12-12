//! The Saved section's side of the app (TS `saved-service.ts`): the account, its collections, paced pages, picks
//! and backups.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::agent::Agent;
use super::backup::{BackupKind, BackupTarget, PageSource, SourceError};
use super::backups::{BackupPlan, Backups, NOTHING_TO_CONTINUE, StartReason, StartResult};
use super::collections::{CollectionsOptions, load_collections};
use super::collections_cache::{CollectionsCache, CollectionsFile};
use super::driver::{PageDriver, PageFactory, ProfileDriver};
use super::folders::instagram_folder;
use super::json::js_trim;
use super::media::InstagramItem;
use super::pacer::{FailedPage, InstagramPacer, failed_page, failure_text};
use super::posts_request::posts_request;
use super::saved::{
    SavedCollection, SavedError, SavedErrorKind, SavedPage, SavedPost, SavedSource,
};
use super::saved_client::{ClientError, HttpGet, SavedClient};
use super::session::InstagramSession;
use crate::filename::sanitize_filename;
use crate::model::BrowserCookie;

/// Posts kept per feed for estimates.
const SAMPLE: usize = 500;
const NOT_OWN: &str = "Only your own collections can be backed up.";
const OTHER_FEED: &str = "Another feed was asked for.";

/// The kept session, shared by the services and the app. Its guard is never held across an await.
pub type SharedSession = Arc<RwLock<InstagramSession>>;

/// What every writer of the shared session holds for the whole of its write, keyring included: a sign-in for its
/// `take` (the jar and its save), a sign-out from clearing the session through forgetting the key. Without it a
/// sign-in landing during a sign-out would be sealed with the key being forgotten. Readers (`signed_in`, `cookies`)
/// don't take it. Never held across an await (a std mutex, taken on the blocking threads).
pub type SessionGate = Arc<Mutex<()>>;

/// Whether TurboDL has a session, and the account's username when Instagram said it (TS `InstagramAccount`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramAccount {
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// A page of saved posts, or why there is none (TS `SavedPageResult`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SavedPageResult {
    Page { page: SavedPage },
    SignedOut,
    RateLimited,
    Failed { message: String },
}

impl From<FailedPage> for SavedPageResult {
    fn from(failed: FailedPage) -> Self {
        match failed {
            FailedPage::SignedOut => Self::SignedOut,
            FailedPage::RateLimited => Self::RateLimited,
            FailedPage::Failed { message } => Self::Failed { message },
        }
    }
}

/// The account's collections, or no session (TS `SavedCollection[] | "signedOut"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionsResult {
    /// The collections to show; `error` says why the saved page couldn't be opened (no browser, say) when that is
    /// why `list` is only what was known already (the TS shows the same list and says nothing).
    List {
        list: Vec<SavedCollection>,
        error: Option<String>,
    },
    SignedOut,
}

impl CollectionsResult {
    fn shown(list: Vec<SavedCollection>) -> Self {
        Self::List { list, error: None }
    }
}

/// The account's collections from its saved page.
#[async_trait]
pub trait CollectionsSource: Send + Sync {
    /// `Ok(None)` when the page listed none in time; `Err` with a message when no page could be opened.
    async fn collections(
        &self,
        username: &str,
        cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String>;
}

/// The collections read from a hidden page of the account's saved page, opened with the session
/// ([`load_collections`]; the page is closed without waiting).
pub struct PageCollections {
    pub pages: Arc<dyn PageFactory>,
    pub options: CollectionsOptions,
}

#[async_trait]
impl CollectionsSource for PageCollections {
    async fn collections(
        &self,
        username: &str,
        cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        let page: Arc<dyn ProfileDriver> = Arc::from(self.pages.open(&cookies, posts_request));
        load_collections(page as Arc<dyn PageDriver>, username, &self.options).await
    }
}

/// Forgets the session in what the hidden pages keep too.
pub type SignOutHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub struct SavedServiceDeps {
    pub session: SharedSession,
    /// The session's writers' gate, shared with the app's sign-ins.
    pub writer: SessionGate,
    /// The user agent Instagram gets.
    pub agent: Agent,
    pub get: Box<dyn HttpGet>,
    pub collections: Arc<dyn CollectionsSource>,
    pub sign_out: SignOutHook,
    pub user_data_dir: PathBuf,
    pub base_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    pub pacer: Arc<InstagramPacer>,
    pub backups: Backups,
}

#[derive(Default)]
struct State {
    /// The account's username, with the `sessionid` it was asked with.
    account: Option<(String, String)>,
    list: Option<Vec<SavedCollection>>,
    /// Every post served, by id, so picks are read from what Instagram answered.
    posts: HashMap<String, SavedPost>,
    /// Posts served per feed (`all` or a collection id).
    samples: HashMap<String, Vec<SavedPost>>,
    /// The grid's latest request; one that waited while another feed was asked for is dropped.
    ticket: u64,
    feed: String,
    /// Bumped by each sign-out: a collections read that began before it keeps nothing.
    signed_out: u64,
}

struct Inner {
    session: SharedSession,
    writer: SessionGate,
    collections: Arc<dyn CollectionsSource>,
    sign_out: SignOutHook,
    base_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    pacer: Arc<InstagramPacer>,
    backups: Backups,
    client: Arc<SavedClient>,
    /// The collections file; its lock keeps its writers (a refresh, a sign-out) one at a time.
    cache: Mutex<CollectionsFile>,
    state: Mutex<State>,
}

/// The Saved section's side of the app: the account, its collections, paced pages, picks and backups. Clones are
/// the same service.
#[derive(Clone)]
pub struct SavedService {
    inner: Arc<Inner>,
}

impl SavedService {
    pub fn new(deps: SavedServiceDeps) -> Self {
        let session = deps.session.clone();
        let cookies = move || session.read().unwrap_or_else(|e| e.into_inner()).cookies();
        Self {
            inner: Arc::new(Inner {
                client: Arc::new(SavedClient::new(cookies, deps.agent, deps.get)),
                session: deps.session,
                writer: deps.writer,
                collections: deps.collections,
                sign_out: deps.sign_out,
                base_dir: deps.base_dir,
                pacer: deps.pacer,
                backups: deps.backups,
                cache: Mutex::new(CollectionsFile::in_dir(deps.user_data_dir)),
                state: Mutex::new(State::default()),
            }),
        }
    }

    pub async fn account_info(&self) -> InstagramAccount {
        if !self.inner.signed_in() {
            return InstagramAccount {
                signed_in: false,
                username: None,
            };
        }
        match self.inner.username().await {
            Ok(username) => InstagramAccount {
                signed_in: true,
                username: Some(username),
            },
            Err(err) => InstagramAccount {
                signed_in: kind_of(&err) != Some(SavedErrorKind::SignedOut),
                username: None,
            },
        }
    }

    /// The account's username, asked once per session; `None` when Instagram won't say.
    pub async fn username_if_any(&self) -> Option<String> {
        self.inner.username().await.ok()
    }

    /// The account's username as far as the app already knows it (memory, then the collections file); never asks
    /// Instagram.
    pub fn known_username(&self) -> Option<String> {
        let session = self.inner.session_id();
        if let Some((of, username)) = &self.inner.state().account
            && *of == session
        {
            return Some(username.clone());
        }
        self.inner.read_cache().map(|cache| cache.username)
    }

    /// Stops the backup going on (once its item in flight is dropped), forgets the session, the account and what
    /// was served, empties the collections file and forgets the session in the hidden pages too.
    ///
    /// Unlike the TS, where a throwing `session.clear()` ends the sign-out there, every step runs here, and the
    /// session's own error (a file or key that couldn't be removed) is returned at the end. The session's lock is
    /// held only while memory and its files are cleared, not while the system's store forgets the key; the writers'
    /// gate ([`SessionGate`]) is held through both, so a sign-in waits until the key is forgotten.
    pub async fn sign_out(&self) -> io::Result<()> {
        let inner = &self.inner;
        inner.backups.stop().await;
        let (session, writer) = (inner.session.clone(), inner.writer.clone());
        // its files and the key in the system's store: not on a runtime thread; no sign-in saves meanwhile
        let cleared = tokio::task::spawn_blocking(move || {
            let _writer = writer.lock().unwrap_or_else(|e| e.into_inner());
            let key = session
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .start_clear();
            key.forget_key()
        })
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)));
        {
            let mut state = inner.state();
            state.account = None;
            state.list = None;
            state.posts.clear();
            state.samples.clear();
            state.signed_out += 1;
        }
        // nothing kept, then
        let _ = inner.cache().clear();
        (inner.sign_out)().await;
        cleared
    }

    /// The collections shown: those already known unless `refresh`, else read from the account's saved page and
    /// kept; when the page lists none, those kept for the same account, or those shown already.
    pub async fn collections(&self, refresh: bool) -> CollectionsResult {
        let inner = &self.inner;
        if !inner.signed_in() {
            return CollectionsResult::SignedOut;
        }
        let cached = inner.read_cache();
        if !refresh {
            let mut state = inner.state();
            if state.list.is_none() {
                state.list = cached.map(|c| c.list);
            }
            return CollectionsResult::shown(state.list.clone().unwrap_or_default());
        }
        let epoch = inner.state().signed_out;
        let username = match inner.username().await {
            Ok(username) => username,
            Err(err) if kind_of(&err) == Some(SavedErrorKind::SignedOut) => {
                return CollectionsResult::SignedOut;
            }
            // what it has, and why it couldn't read more (no browser for the agent, say), unless Instagram asked to
            // slow down (the TS says nothing in every case)
            Err(err) => {
                let shown = inner.state().list.clone();
                let list = shown.or(cached.map(|c| c.list)).unwrap_or_default();
                let error = (kind_of(&err) != Some(SavedErrorKind::RateLimited))
                    .then(|| failure_text(&*err));
                return CollectionsResult::List { list, error };
            }
        };
        // a page that couldn't be opened shows what one that listed none would, and says why
        let (read, error) = match inner
            .collections
            .collections(&username, inner.cookies())
            .await
        {
            Ok(read) => (read, None),
            Err(message) => (None, Some(message)),
        };
        let Some(list) = read else {
            let list = match cached {
                Some(cached) if cached.username == username => cached.list,
                _ => inner.state().list.clone().unwrap_or_default(),
            };
            return CollectionsResult::List { list, error };
        };
        // kept unless signed out meanwhile; under the state's lock, so a sign-out's `{}` comes after it
        let mut state = inner.state();
        if state.signed_out == epoch {
            state.list = Some(list.clone());
            // shown now, read again next time
            let _ = inner.cache().write(&username, &list);
        }
        CollectionsResult::shown(list)
    }

    /// One page of a feed for the grid, in the account's pace (a backup's requests too), not at all while
    /// Instagram's "slow down" holds, or when another feed was asked for meanwhile.
    pub async fn page(&self, source: &SavedSource, cursor: Option<&str>) -> SavedPageResult {
        let inner = &self.inner;
        if !inner.signed_in() {
            return SavedPageResult::SignedOut;
        }
        let key = feed_key(source).to_string();
        let ticket = {
            let mut state = inner.state();
            state.ticket += 1;
            state.feed = key.clone();
            state.ticket
        };
        if inner.pacer.held() {
            return SavedPageResult::RateLimited;
        }
        inner.pacer.pace(None).await;
        // as the TS's await on the pace: a request asked for in the same moment counts as asked for meanwhile
        tokio::task::yield_now().await;
        {
            let state = inner.state();
            if state.ticket != ticket && state.feed != key {
                return SavedPageResult::Failed {
                    message: OTHER_FEED.to_string(),
                };
            }
        }
        if inner.pacer.held() {
            return SavedPageResult::RateLimited;
        }
        let never = CancellationToken::new();
        match inner
            .pacer
            .ask(inner.client.page(source, cursor, &never))
            .await
        {
            Ok(page) => {
                let mut state = inner.state();
                let State { posts, samples, .. } = &mut *state;
                let sample = samples.entry(key).or_default();
                for post in &page.posts {
                    posts.insert(post.id.clone(), post.clone());
                    if sample.len() < SAMPLE && !sample.iter().any(|p| p.id == post.id) {
                        sample.push(post.clone());
                    }
                }
                SavedPageResult::Page { page }
            }
            Err(err) => failed_page(&*err).into(),
        }
    }

    /// The picked posts' items, in pick order; posts never served are left out.
    pub fn picked_items(&self, post_ids: &[String]) -> Vec<InstagramItem> {
        let state = self.inner.state();
        post_ids
            .iter()
            .filter_map(|id| state.posts.get(id))
            .flat_map(|post| post.items.iter().cloned())
            .collect()
    }

    /// What a collection's backup confirmation says. Reads the ledger and the disk: not for a UI thread.
    pub fn plan(&self, collection_id: &str) -> BackupPlan {
        let inner = &self.inner;
        let collection = inner.collection(collection_id);
        let sample = inner
            .state()
            .samples
            .get(collection_id)
            .cloned()
            .unwrap_or_default();
        let dir = match &collection {
            Some(collection) => inner.folder(collection),
            None => (inner.base_dir)(),
        };
        inner.backups.plan(
            collection_id,
            collection.as_ref().and_then(count_of),
            &sample,
            &dir,
        )
    }

    /// Starts backing up one of the account's own collections, in the account's one backup slot.
    pub fn start_backup(&self, collection_id: &str) -> BoxFuture<'static, StartResult> {
        start_backup(self.inner.clone(), collection_id.to_string())
    }
}

/// Starts backing up `id`; its Continue starts it again through the service while the service is there (the slot
/// keeps the closure, which holds no service alive).
fn start_backup(inner: Arc<Inner>, id: String) -> BoxFuture<'static, StartResult> {
    async move {
        if inner.backups.is_running() {
            return StartResult::refused(super::backups::BACKUP_RUNNING, StartReason::Busy);
        }
        let Some(collection) = inner.collection(&id).filter(|c| !c.is_all) else {
            return StartResult::refused(NOT_OWN, StartReason::Error);
        };
        let mut target = BackupTarget::new(
            &collection.id,
            BackupKind::Collection,
            &collection.name,
            inner.folder(&collection),
        );
        target.count = count_of(&collection);
        target.allows_early_stop = true;
        let pages = Arc::new(CollectionPages {
            client: inner.client.clone(),
            pacer: inner.pacer.clone(),
            source: SavedSource::Collection {
                id: collection.id.clone(),
            },
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let again = Arc::new(move || match weak.upgrade() {
            Some(inner) => start_backup(inner, id.clone()),
            None => async { StartResult::failed(NOTHING_TO_CONTINUE) }.boxed(),
        });
        inner.backups.start(target, pages, again, None).await
    }
    .boxed()
}

/// A collection's feed as a backup reads it: in the account's pace, nothing asked while a slow-down holds.
struct CollectionPages {
    client: Arc<SavedClient>,
    pacer: Arc<InstagramPacer>,
    source: SavedSource,
}

#[async_trait]
impl PageSource for CollectionPages {
    async fn page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, SourceError> {
        self.pacer.pace(Some(cancel)).await;
        if self.pacer.held() {
            return Err(Box::new(SavedError::new(SavedErrorKind::RateLimited)));
        }
        self.pacer
            .ask(self.client.page(&self.source, cursor.as_deref(), cancel))
            .await
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cache(&self) -> MutexGuard<'_, CollectionsFile> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn read_cache(&self) -> Option<CollectionsCache> {
        self.cache().read()
    }

    fn cookies(&self) -> Vec<BrowserCookie> {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cookies()
    }

    fn signed_in(&self) -> bool {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .signed_in()
    }

    fn session_id(&self) -> String {
        self.cookies()
            .into_iter()
            .find(|c| c.name == "sessionid")
            .map(|c| c.value)
            .unwrap_or_default()
    }

    async fn username(&self) -> Result<String, ClientError> {
        let session = self.session_id();
        if let Some((of, username)) = &self.state().account
            && *of == session
        {
            return Ok(username.clone());
        }
        // a slow-down on it holds the whole account, though its callers answer with what they already have
        let never = CancellationToken::new();
        let username = self.pacer.ask(self.client.username(&never)).await?;
        self.state().account = Some((session, username.clone()));
        Ok(username)
    }

    fn collection(&self, id: &str) -> Option<SavedCollection> {
        let shown = self.state().list.clone();
        shown
            .or_else(|| self.read_cache().map(|c| c.list))
            .unwrap_or_default()
            .into_iter()
            .find(|c| c.id == id)
    }

    /// `<baseDir>/Instagram/Saved/<collection>`, its name made safe for a folder.
    fn folder(&self, collection: &SavedCollection) -> PathBuf {
        let name = if js_trim(&collection.name).is_empty() {
            format!("Collection {}", collection.id)
        } else {
            sanitize_filename(&collection.name)
        };
        instagram_folder(&(self.base_dir)())
            .join("Saved")
            .join(name)
    }
}

fn feed_key(source: &SavedSource) -> &str {
    match source {
        SavedSource::All => "all",
        SavedSource::Collection { id } => id,
    }
}

/// A collection's post count as a backup takes it (a negative one is none).
fn count_of(collection: &SavedCollection) -> Option<u64> {
    collection.count.and_then(|n| u64::try_from(n).ok())
}

/// The kind of a client's `SavedError` (the TS `instanceof SavedError`).
fn kind_of(err: &ClientError) -> Option<SavedErrorKind> {
    err.downcast_ref::<SavedError>().map(|e| e.kind)
}
