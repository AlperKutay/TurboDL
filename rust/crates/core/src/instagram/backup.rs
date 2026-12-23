//! One backup run (TS `backup.ts`): every item of the kinds asked of every post of a collection or a profile, one by
//! one, recorded in its ledger so a stopped run continues and a later run only saves what is new (or of a kind
//! earlier runs left out). Paced so it never looks like a burst; stops at Instagram's first push-back.

use std::collections::{HashSet, VecDeque};
use std::error::Error;
use std::future::Future;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures_util::FutureExt;
use indexmap::IndexSet;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::fetch_media::fetch_media;
use super::files::instagram_extension;
use super::ledger::{
    BackupLedger, LedgerStore, PerKind, allows_early_stop, item_id, post_done, wanted_items,
};
use super::media::{InstagramItem, InstagramMediaKind};
use super::options::MEDIA_KINDS;
use super::pacer::PaceClock;
use super::saved::{SavedError, SavedErrorKind, SavedPage, SavedPost};
use crate::engine::http::{Headers, HttpClient};
use crate::filename::sanitize_filename;

/// ms between posts fetched (picked at random in the range) and before each next page, as the iPhone app waits.
const POST_GAP: (f64, f64) = (1500.0, 3000.0);
const PAGE_GAP: f64 = 2000.0;
/// The share of the post count a listing must reach for its end to count, when the target checks it.
const LISTED_ENOUGH: f64 = 0.9;
/// ms between progress reports while an item is fetched.
const PROGRESS_EVERY: u64 = 100;
/// The error of a run that panicked (the TS `describeError` fallback).
const PANIC_ERROR: &str = "Unknown error.";
/// A listing whose next page is one it already gave, or that brings only posts it already listed.
const LISTING_STALLED: &str =
    "Instagram kept answering the same posts; TurboDL stopped the backup.";

/// What a page source, a post reader or a fetch fails with. Instagram pushing back is a [`SavedError`] (kind
/// `SignedOut` or `RateLimited`): boxed as it is, or anywhere in the error's `source()` chain when a source wraps it;
/// [`push_back`] finds it either way. Any other error fails the run with its text.
pub type SourceError = Box<dyn Error + Send + Sync>;

/// The push-back a source's error carries (signed out, slow down), itself or in its `source()` chain.
pub fn push_back(err: &(dyn Error + 'static)) -> Option<SavedErrorKind> {
    let mut at: Option<&(dyn Error + 'static)> = Some(err);
    while let Some(err) = at {
        if let Some(saved) = err.downcast_ref::<SavedError>()
            && matches!(
                saved.kind,
                SavedErrorKind::SignedOut | SavedErrorKind::RateLimited
            )
        {
            return Some(saved.kind);
        }
        at = err.source();
    }
    None
}

/// What is backed up: one of the account's collections, a profile's posts, its highlights, or the posts it is
/// tagged in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupKind {
    Collection,
    Profile,
    Highlights,
    Tagged,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupState {
    Running,
    #[default]
    Stopped,
    Finished,
    SignedOut,
    RateLimited,
    Failed,
}

/// A backup as its progress panel shows it (TS `BackupView`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupView {
    pub target_id: String,
    pub kind: BackupKind,
    pub name: String,
    pub state: BackupState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Posts with every item saved, earlier runs' included.
    pub done: u64,
    pub failed: u64,
    /// Posts still to go, when Instagram said how many there are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<u64>,
    /// Items this run saved.
    pub saved: u64,
    /// The post being saved now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// Of the item being fetched now, 0…1.
    pub progress: f64,
    /// Posts shown only to signed-in visitors, left out of a signed-out backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_only: Option<u64>,
    /// Something the person should know about this backup, when it isn't an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Set (only ever `true`) while a run seen signed out reads each post from its own page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<bool>,
}

/// A note for the run's warning when its listing ends, asked then.
pub type EndNote = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// What a backup goes through: one of the account's collections, or a profile.
#[derive(Clone)]
pub struct BackupTarget {
    /// The ledger's name; it stays when the collection or the account is renamed.
    pub id: String,
    pub kind: BackupKind,
    pub name: String,
    /// How many posts it holds, when Instagram says.
    pub count: Option<u64>,
    /// Where its files go.
    pub dir: PathBuf,
    /// A later run may stop at the first page already saved: where the newest come first and old ones don't change.
    pub allows_early_stop: bool,
    /// ms before each next page, picked at random in the range, where a page costs more than a feed request.
    pub page_gap: Option<(u64, u64)>,
    /// The listing's end counts only when it listed at least 90% of `count` (a profile seen signed out may list
    /// fewer).
    pub check_count: bool,
    /// A note for the run's warning when its listing ends (a listing that stopped before everything was read).
    pub end_note: Option<EndNote>,
    /// The kinds of media it saves; photos and videos unless given.
    pub kinds: Option<Vec<InstagramMediaKind>>,
}

impl BackupTarget {
    /// A target with nothing optional: no count, no early stop, the default gaps, photos and videos.
    pub fn new(id: &str, kind: BackupKind, name: &str, dir: impl Into<PathBuf>) -> Self {
        Self {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            count: None,
            dir: dir.into(),
            allows_early_stop: false,
            page_gap: None,
            check_count: false,
            end_note: None,
            kinds: None,
        }
    }
}

/// The listing a backup goes through, page by page.
#[async_trait]
pub trait PageSource: Send + Sync {
    /// No cursor: the first page.
    async fn page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, SourceError>;
}

/// Reads a post known only by its cover (`unread`, a profile seen signed out) from its own page: with its items,
/// `sign_in_only`, or with none. Fails with a `SavedError` when Instagram pushes back (its login wall is a slow-down).
#[async_trait]
pub trait PostReader: Send + Sync {
    async fn read(
        &self,
        post: SavedPost,
        cancel: &CancellationToken,
    ) -> Result<SavedPost, SourceError>;
}

/// One photo or video into `file`, whole or not at all.
#[async_trait]
pub trait MediaFetch: Send + Sync {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        headers: &Headers,
        progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), SourceError>;
}

/// The CDN through the engine's client ([`fetch_media`]).
pub struct HttpMediaFetch(pub HttpClient);

#[async_trait]
impl MediaFetch for HttpMediaFetch {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        headers: &Headers,
        progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        fetch_media(&self.0, url, file, headers, Some(progress), cancel)
            .await
            .map_err(|e| Box::new(e) as SourceError)
    }
}

/// Where the ledgers are kept ([`LedgerStore`], or a stand-in in tests).
pub trait Ledgers: Send + Sync {
    fn load(&self, id: &str) -> BackupLedger;
    fn save(&self, id: &str, ledger: &BackupLedger) -> io::Result<()>;
}

impl Ledgers for LedgerStore {
    fn load(&self, id: &str) -> BackupLedger {
        LedgerStore::load(self, id)
    }

    fn save(&self, id: &str, ledger: &BackupLedger) -> io::Result<()> {
        LedgerStore::save(self, id, ledger)
    }
}

/// Every view a run reports.
pub type OnChange = Arc<dyn Fn(&BackupView) + Send + Sync>;
/// Each item put in the folder: fetched now (`false`), or found there already (`true`).
pub type OnFile = Arc<dyn Fn(&Path, bool) + Send + Sync>;

/// What a run works with.
#[derive(Clone)]
pub struct BackupDeps {
    pub pages: Arc<dyn PageSource>,
    pub fetch: Arc<dyn MediaFetch>,
    pub ledgers: Arc<dyn Ledgers>,
    /// Its waits (over early when the run is stopped) and the beat of its progress reports; tests record instead of
    /// sleeping.
    pub clock: Arc<dyn PaceClock>,
    /// 0…1, for the gaps; a random draw unless given.
    pub random: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
    /// What the CDN gets with every fetch.
    pub headers: Headers,
    pub on_file: Option<OnFile>,
    /// Set for a profile seen signed out: each post known only by its cover is read from its own page.
    pub read: Option<Arc<dyn PostReader>>,
}

#[derive(Default)]
struct Inner {
    state: BackupState,
    error: Option<String>,
    done: u64,
    failed: u64,
    saved: u64,
    /// Posts left for a sign-in.
    sign_in_only: u64,
    warning: Option<String>,
    cover: Option<String>,
    progress: f64,
    last_report: u64,
    /// Set from the start of a run until it has ended; cancelled by a stop.
    stopper: Option<CancellationToken>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Fetched,
    OnDisk,
    Failed,
}

/// Backs up a collection or a profile; can be started again after any end.
pub struct BackupRun {
    target: BackupTarget,
    deps: BackupDeps,
    on_change: OnChange,
    inner: Mutex<Inner>,
    /// `true` while no run goes on (a stopped one that still drops its item in flight included).
    idle: watch::Sender<bool>,
    /// Views waiting for `on_change`, in the order they were taken; one thread at a time hands them over.
    pending: Mutex<VecDeque<BackupView>>,
    delivering: AtomicBool,
}

/// Ends a drive however it ends (a panic while reporting included): the run is no longer going, and is settled.
struct Settle<'a>(&'a BackupRun);

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        self.0.lock().stopper = None;
        self.0.idle.send_replace(true);
    }
}

impl BackupRun {
    pub fn new(target: BackupTarget, deps: BackupDeps, on_change: OnChange) -> Arc<Self> {
        Arc::new(Self {
            target,
            deps,
            on_change,
            inner: Mutex::new(Inner::default()),
            idle: watch::Sender::new(true),
            pending: Mutex::new(VecDeque::new()),
            delivering: AtomicBool::new(false),
        })
    }

    pub fn target(&self) -> &BackupTarget {
        &self.target
    }

    pub fn view(&self) -> BackupView {
        self.view_of(&self.lock())
    }

    pub fn is_running(&self) -> bool {
        self.lock()
            .stopper
            .as_ref()
            .is_some_and(|stopper| !stopper.is_cancelled())
    }

    /// Runs until the end, a stop or Instagram pushing back; comes back then. Can be called again after any of
    /// them; a call while it runs comes back at once.
    pub async fn start(self: &Arc<Self>) {
        if self.is_running() {
            return;
        }
        // a stopped run may still be recording its last item; it finishes before this one reads the ledger
        self.settled().await;
        let Some(token) = self.claim() else { return };
        // in its own task: a caller that goes away doesn't leave the run half-ended
        let _ = tokio::spawn(self.clone().drive(token)).await;
    }

    /// Stops at once; the future resolves once the item in flight is dropped. Everything saved so far is already
    /// recorded.
    pub fn stop(&self) -> impl Future<Output = ()> + Send + use<> {
        let stopped = {
            let mut inner = self.lock();
            match inner.stopper.clone() {
                Some(stopper) if !stopper.is_cancelled() => {
                    inner.state = BackupState::Stopped;
                    stopper.cancel();
                    true
                }
                _ => false,
            }
        };
        if stopped {
            self.report();
        }
        self.settled()
    }

    /// Resolves when no run is going on any more (a stopped one included).
    pub fn settled(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut idle = self.idle.subscribe();
        async move {
            let _ = idle.wait_for(|idle| *idle).await;
        }
    }

    /// Takes the run for a start: `None` when one already goes on. Reports it running.
    pub(crate) fn claim(&self) -> Option<CancellationToken> {
        let token = {
            let mut inner = self.lock();
            if inner.stopper.is_some() {
                return None;
            }
            let token = CancellationToken::new();
            *inner = Inner {
                state: BackupState::Running,
                stopper: Some(token.clone()),
                last_report: inner.last_report,
                ..Inner::default()
            };
            self.idle.send_replace(false);
            token
        };
        self.report();
        Some(token)
    }

    /// The run a [`claim`](Self::claim) took, to its end; reports that end and settles.
    pub(crate) async fn drive(self: Arc<Self>, token: CancellationToken) {
        let _settle = Settle(&self);
        let outcome = AssertUnwindSafe(self.run(&token)).catch_unwind().await;
        let error = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some(PANIC_ERROR.to_string()),
        };
        {
            let mut inner = self.lock();
            if let Some(error) = error
                && !token.is_cancelled()
            {
                inner.state = BackupState::Failed;
                inner.error = Some(error);
            }
            inner.stopper = None;
            inner.cover = None;
            inner.progress = 0.0;
        }
        self.report();
        // the end's view is handed over before the run counts as settled, even when another thread hands it over
        while self.delivering.load(Ordering::SeqCst) || !self.pending().is_empty() {
            tokio::task::yield_now().await;
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pending(&self) -> MutexGuard<'_, VecDeque<BackupView>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn view_of(&self, inner: &Inner) -> BackupView {
        let nonempty = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
        BackupView {
            target_id: self.target.id.clone(),
            kind: self.target.kind,
            name: self.target.name.clone(),
            state: inner.state,
            error: nonempty(&inner.error),
            done: inner.done,
            failed: inner.failed,
            left: self
                .target
                .count
                .map(|count| count.saturating_sub(inner.done + inner.failed + inner.sign_in_only)),
            saved: inner.saved,
            cover: nonempty(&inner.cover),
            progress: inner.progress,
            sign_in_only: (inner.sign_in_only > 0).then_some(inner.sign_in_only),
            warning: nonempty(&inner.warning),
            // seen signed out, each post's items come from its own page
            reading: (inner.state == BackupState::Running && self.deps.read.is_some())
                .then_some(true),
        }
    }

    /// Hands the run's view to `on_change`. Views go over in the order they were taken, whichever thread reports
    /// (a stop from the caller's, the run from its own), one at a time; a report made while another thread (or
    /// `on_change` itself) is handing views over is handed over by it. A panicking `on_change` is its own trouble:
    /// the run goes on.
    fn report(&self) {
        {
            let mut inner = self.lock();
            inner.last_report = self.deps.clock.now();
            let view = self.view_of(&inner);
            self.pending().push_back(view);
        }
        loop {
            if self.delivering.swap(true, Ordering::SeqCst) {
                return;
            }
            loop {
                let Some(view) = self.pending().pop_front() else {
                    break;
                };
                let _ = catch_unwind(AssertUnwindSafe(|| (self.on_change)(&view)));
            }
            self.delivering.store(false, Ordering::SeqCst);
            // a view queued between the last look and letting go would otherwise wait for the next report
            if self.pending().is_empty() {
                return;
            }
        }
    }

    fn random(&self) -> f64 {
        match &self.deps.random {
            Some(random) => random(),
            None => fastrand::f64(),
        }
    }

    async fn run(&self, token: &CancellationToken) -> Result<(), String> {
        let target = &self.target;
        let deps = &self.deps;
        std::fs::create_dir_all(&target.dir).map_err(|e| e.to_string())?;
        let kinds: Vec<InstagramMediaKind> =
            target.kinds.clone().unwrap_or_else(|| MEDIA_KINDS.to_vec());
        let ledger = deps.ledgers.load(&target.id);
        let mut book = Book::new(deps.ledgers.as_ref(), &target.id, &ledger, target.kind);
        // the posts left for a sign-in that this run met
        let mut met: HashSet<String> = HashSet::new();
        // a new draw before each page, so the pages never come at a steady beat
        let page_gap = || match target.page_gap {
            Some((low, high)) => low as f64 + self.random() * (high as f64 - low as f64),
            None => PAGE_GAP,
        };
        // newest posts come first, so after a clean complete pass with these kinds a page already saved means
        // nothing new is below it; a run that reads no post's page (signed in) goes all the way while posts wait
        // for a sign-in, to save them
        let early_stop = target.allows_early_stop
            && allows_early_stop(&ledger, &kinds)
            && (deps.read.is_some() || book.sign_in_posts.is_empty());
        let mut listed = 0usize;
        // a listing that comes round again would be read on forever
        let mut cursors: HashSet<String> = HashSet::new();
        let mut listed_ids: HashSet<String> = HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            if cursor.is_some() {
                self.pause(page_gap(), token).await;
            }
            if token.is_cancelled() {
                return Ok(());
            }
            let page = match deps.pages.page(cursor.clone(), token).await {
                Ok(page) => page,
                Err(err) => {
                    if token.is_cancelled() {
                        return Ok(());
                    }
                    return self.pushed_back(err);
                }
            };
            let mut new_posts = 0usize;
            for post in &page.posts {
                new_posts += usize::from(listed_ids.insert(post.id.clone()));
            }
            // two highlights may well hold the same posts
            if new_posts == 0
                && !page.posts.is_empty()
                && page.next.is_some()
                && target.kind != BackupKind::Highlights
            {
                return Err(LISTING_STALLED.into());
            }
            // read from its page signed out, a post only signed-in visitors see is as far as a run gets with it
            let settled = |post: &SavedPost| {
                book.saved_before(post, &kinds)
                    || (post.unread == Some(true) && book.sign_in_posts.contains(&post.id))
            };
            if early_stop && page.posts.iter().all(settled) {
                // this page and everything below it were saved before (or wait for a sign-in, as the ledger knows)
                let done_here = page
                    .posts
                    .iter()
                    .filter(|post| book.is_done(post, &kinds))
                    .count() as u64;
                {
                    let mut inner = self.lock();
                    inner.sign_in_only = book.sign_in_posts.len() as u64;
                    let below = inner.done + done_here;
                    inner.done = match target.count {
                        Some(count) => {
                            (count as i64 - inner.failed as i64 - inner.sign_in_only as i64)
                                .max(below as i64) as u64
                        }
                        None => below,
                    };
                }
                // the end of what is new: a run that recorded something (unfinished since) is finished now
                if book.unfinished {
                    book.record(true)?;
                }
                self.lock().state = BackupState::Finished;
                return Ok(());
            }
            listed += page.posts.len();
            // posts found done before any read (an older ledger knew them only by their items) are written once for
            // the page; a run stopped midway finds them again the same way
            let mut dirty = false;
            for listed_post in page.posts {
                if token.is_cancelled() {
                    return Ok(());
                }
                let mut post = listed_post;
                if book.is_done(&post, &kinds) {
                    self.lock().done += 1;
                    if book.finish(&post, &kinds) {
                        dirty = true;
                    }
                    self.report();
                    continue;
                }
                if post.unread == Some(true) && book.sign_in_posts.contains(&post.id) {
                    // not read again signed out: its page would only ask to sign in
                    met.insert(post.id.clone());
                    self.lock().sign_in_only = met.len() as u64;
                    self.report();
                    continue;
                }
                if post.unread == Some(true)
                    && let Some(read) = &deps.read
                {
                    self.lock().cover = post.cover.clone();
                    self.report();
                    post = match read.read(post, token).await {
                        Ok(post) => post,
                        Err(err) => {
                            if token.is_cancelled() {
                                return Ok(());
                            }
                            return self.pushed_back(err);
                        }
                    };
                    if token.is_cancelled() {
                        return Ok(());
                    }
                    if post.sign_in_only == Some(true) {
                        book.sign_in_posts.insert(post.id.clone());
                        book.failed_posts.shift_remove(&post.id);
                        met.insert(post.id.clone());
                        self.lock().sign_in_only = met.len() as u64;
                        book.record(false)?;
                        self.report();
                        continue;
                    }
                }
                if post.items.is_empty() {
                    // nothing came back for it: not done, tried again next run
                    book.failed_posts.insert(post.id.clone());
                    self.lock().failed += 1;
                    book.record(false)?;
                    self.report();
                    continue;
                }
                if book.is_done(&post, &kinds) {
                    // saved before, known by its items once read
                    self.lock().done += 1;
                    if book.finish(&post, &kinds) {
                        book.record(false)?;
                    }
                    self.report();
                    continue;
                }
                self.lock().cover = post.cover.clone();
                let mut failed = false;
                let mut asked = false;
                for item in wanted_items(&post, &kinds) {
                    let id = item_id(&post, item).to_string();
                    if book.saved.contains(&id) {
                        continue;
                    }
                    let outcome = self.save(&id, item, token).await;
                    if token.is_cancelled() {
                        return Ok(());
                    }
                    if outcome == Outcome::Failed {
                        failed = true;
                    } else {
                        book.saved.insert(id);
                        book.record(false)?;
                    }
                    if outcome != Outcome::OnDisk {
                        asked = true;
                    }
                }
                if failed {
                    book.failed_posts.insert(post.id.clone());
                    self.lock().failed += 1;
                } else {
                    book.finish(&post, &kinds);
                    self.lock().done += 1;
                }
                book.record(false)?;
                self.report();
                if asked {
                    let gap = POST_GAP.0 + self.random() * (POST_GAP.1 - POST_GAP.0);
                    self.pause(gap, token).await;
                }
            }
            if dirty {
                book.record(false)?;
            }
            let Some(next) = page.next else {
                // Instagram's end of the listing; checked against the count where a listing may end short
                let short = target.check_count
                    && target
                        .count
                        .is_some_and(|count| (listed as f64) < count as f64 * LISTED_ENOUGH);
                if short && let Some(count) = target.count {
                    self.lock().warning =
                        Some(format!("Instagram listed {listed} of {count} posts."));
                }
                let note = target.end_note.as_ref().and_then(|note| note());
                if let Some(note) = note.filter(|note| !note.is_empty()) {
                    let mut inner = self.lock();
                    if inner.warning.is_none() {
                        inner.warning = Some(note);
                    }
                }
                for kind in &kinds {
                    *book.reached_end.get_mut(*kind) = !short;
                }
                // a whole listing met every post still there: the others left for a sign-in are gone, or were saved
                if !short {
                    book.sign_in_posts.retain(|id| met.contains(id));
                }
                self.lock().sign_in_only = book.sign_in_posts.len() as u64;
                book.record(true)?;
                self.lock().state = BackupState::Finished;
                return Ok(());
            };
            if !cursors.insert(next.clone()) {
                return Err(LISTING_STALLED.into());
            }
            cursor = Some(next);
        }
    }

    /// Instagram pushing back ends the run in its state (signed out, slow down); anything else fails it.
    fn pushed_back(&self, err: SourceError) -> Result<(), String> {
        let state = match push_back(err.as_ref()) {
            Some(SavedErrorKind::SignedOut) => BackupState::SignedOut,
            Some(SavedErrorKind::RateLimited) => BackupState::RateLimited,
            _ => return Err(err.to_string()),
        };
        self.lock().state = state;
        Ok(())
    }

    /// One item into the target's folder; a file already there counts as saved.
    async fn save(&self, id: &str, item: &InstagramItem, token: &CancellationToken) -> Outcome {
        let name = sanitize_filename(&format!("{id}.{}", instagram_extension(item)));
        let file = self.target.dir.join(name);
        if file.exists() {
            if let Some(on_file) = &self.deps.on_file {
                on_file(&file, true);
            }
            return Outcome::OnDisk;
        }
        self.lock().progress = 0.0;
        let progress = |fraction: f64| {
            let due = {
                let mut inner = self.lock();
                inner.progress = fraction;
                self.deps.clock.now().saturating_sub(inner.last_report) >= PROGRESS_EVERY
            };
            if due {
                self.report();
            }
        };
        let fetched = self
            .deps
            .fetch
            .fetch(&item.url, &file, &self.deps.headers, &progress, token)
            .await;
        if fetched.is_err() {
            return Outcome::Failed;
        }
        self.lock().saved += 1;
        if let Some(on_file) = &self.deps.on_file {
            on_file(&file, false);
        }
        Outcome::Fetched
    }

    async fn pause(&self, ms: f64, token: &CancellationToken) {
        self.deps.clock.wait(ms.round() as u64, Some(token)).await;
    }
}

/// What a run knows of its ledger, in the order the ids came (as the Electron app's sets keep them), written
/// through at every record. The run is its only writer.
struct Book<'a> {
    ledgers: &'a dyn Ledgers,
    id: &'a str,
    /// New stories land in old highlights: a highlight is never done by its id, only by the stories it shows now.
    by_id: bool,
    saved: IndexSet<String>,
    failed_posts: IndexSet<String>,
    sign_in_posts: IndexSet<String>,
    /// Per kind: a run asking for photos only leaves the videos' marks as they were, for a later run asking for
    /// videos.
    done: PerKind<IndexSet<String>>,
    reached_end: PerKind<bool>,
    /// What the ledger says: a run is unfinished from its first record until it gets to the listing's end.
    unfinished: bool,
}

impl<'a> Book<'a> {
    fn new(ledgers: &'a dyn Ledgers, id: &'a str, ledger: &BackupLedger, kind: BackupKind) -> Self {
        let by_id = kind != BackupKind::Highlights;
        let set = |ids: &[String]| ids.iter().cloned().collect::<IndexSet<String>>();
        let done = |ids: &[String]| if by_id { set(ids) } else { IndexSet::new() };
        Self {
            ledgers,
            id,
            by_id,
            saved: set(&ledger.saved),
            failed_posts: set(&ledger.failed_posts),
            sign_in_posts: set(&ledger.sign_in_posts),
            done: PerKind {
                image: done(&ledger.done.image),
                video: done(&ledger.done.video),
            },
            reached_end: ledger.reached_end.clone(),
            unfinished: ledger.unfinished,
        }
    }

    /// Writes the ledger; `end`: the run got to the listing's end.
    fn record(&mut self, end: bool) -> Result<(), String> {
        self.unfinished = !end;
        let list = |set: &IndexSet<String>| set.iter().cloned().collect::<Vec<_>>();
        let ledger = BackupLedger {
            saved: list(&self.saved),
            failed_posts: list(&self.failed_posts),
            sign_in_posts: list(&self.sign_in_posts),
            done: PerKind {
                image: list(&self.done.image),
                video: list(&self.done.video),
            },
            reached_end: self.reached_end.clone(),
            unfinished: self.unfinished,
        };
        self.ledgers
            .save(self.id, &ledger)
            .map_err(|e| e.to_string())
    }

    /// A post with nothing to save (a highlight whose page showed nothing) is done only by its id.
    fn is_done(&self, post: &SavedPost, kinds: &[InstagramMediaKind]) -> bool {
        post_done(post, kinds, &self.done, &self.saved)
    }

    /// Done by what earlier runs recorded: its marks, or items of these kinds all saved. A post with none of these
    /// kinds and no mark needs nothing saved, but no run went past it yet: new posts may be waiting below it.
    fn saved_before(&self, post: &SavedPost, kinds: &[InstagramMediaKind]) -> bool {
        let marked = kinds.iter().all(|k| self.done.get(*k).contains(&post.id));
        (marked || !wanted_items(post, kinds).is_empty()) && self.is_done(post, kinds)
    }

    /// The post is done for this run's kinds: neither failed nor waiting for a sign-in any more; true when that is
    /// news for the ledger.
    fn finish(&mut self, post: &SavedPost, kinds: &[InstagramMediaKind]) -> bool {
        let failed_before = self.failed_posts.shift_remove(&post.id);
        let waited = self.sign_in_posts.shift_remove(&post.id);
        // a kind this run didn't ask for may still be missing in the post: a later run asking for it goes through
        // to the end again, instead of stopping at a page above the post that needs nothing of that kind
        let mut unended = false;
        if self.by_id {
            for kind in MEDIA_KINDS {
                if kinds.contains(&kind)
                    || !*self.reached_end.get(kind)
                    || post_done(post, &[kind], &self.done, &self.saved)
                {
                    continue;
                }
                *self.reached_end.get_mut(kind) = false;
                unended = true;
            }
        }
        let known = !self.by_id || kinds.iter().all(|k| self.done.get(*k).contains(&post.id));
        if self.by_id {
            for kind in kinds {
                self.done.get_mut(*kind).insert(post.id.clone());
            }
        }
        failed_before || waited || unended || !known
    }
}
