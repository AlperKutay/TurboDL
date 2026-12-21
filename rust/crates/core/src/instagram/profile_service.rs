//! Profiles in the app (TS `profile-service.ts`): one hidden page per open profile (it holds the request its posts
//! are paged with), paced next pages, picks, highlights, backups into `Instagram/<username>`, the Profiles list, and
//! the post lists the API and the bot send (`post_list`).
//!
//! What a backup pages through is in `profile_backups`, how pages are read (the pace, the read slot, the login wall)
//! in `profile_reads`, and the pages themselves in `profile_pages`.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::backup::{BackupKind, BackupTarget, PageSource, PostReader, SourceError};
use super::backups::{
    Again, BACKUP_RUNNING, BackupPlan, Backups, NOTHING_TO_CONTINUE, StartReason, StartResult,
};
use super::folders::{account_folder, highlights_folder, tagged_folder};
use super::lane::{InstagramLane, slowed_down};
use super::media::{InstagramItem, InstagramMediaKind};
use super::pacer::{FailedPage, InstagramPacer, failed_page};
use super::page_close::{OnDrop, PageCloser};
use super::post_list::{self, PostListOptions, PostListOutcome, PostRead};
use super::profile::{Highlight, InstagramProfile, is_locked};
use super::profile_backups::{HighlightPages, PostPages, ProfilePosts, TaggedPosts};
use super::profile_index::{ProfileEntry, ProfileIndex};
use super::profile_info::{self, ProfileInfo};
use super::profile_pages::{ProfilePages, ProfileSource, same};
use super::profile_reads::{PageNotOpened, Reads, kind_of, saved_error};
use super::saved::{SavedErrorKind, SavedPage, SavedPost};
use super::saved_service::{SavedPageResult, SharedSession};
use super::tagged_feed::TaggedSource;
use super::texts::profile_showed_nothing;

pub const TAGGED_NEEDS_SIGN_IN: &str = "Tagged posts need a sign-in to Instagram.";
pub const NO_TAGGED: &str = "This profile has no tagged posts.";
pub const NO_HIGHLIGHTS: &str = "This profile has no highlights.";
const PRIVATE: &str = "This account is private.";
const OPEN_FIRST: &str = "Open the profile first.";
const SIGN_IN_AGAIN: &str = "Sign in to Instagram again.";
/// Posts kept per profile for estimates.
const SAMPLE: usize = 500;

/// What a backup of a profile's tagged page says when TurboDL couldn't read the page.
pub fn tagged_unreadable(username: &str) -> String {
    format!(
        "TurboDL couldn't read @{username}'s tagged posts; Instagram may have changed its page."
    )
}

/// A profile as its screen shows it, or why it can't (TS `ProfileResult`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ProfileResult {
    /// `limited`: seen as signed-out visitors see it (every post is read from its own page, more slowly); only
    /// ever `true`.
    Profile {
        profile: InstagramProfile,
        highlights: Vec<Highlight>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limited: Option<bool>,
    },
    SignedOut,
    RateLimited,
    Failed {
        message: String,
    },
}

impl From<FailedPage> for ProfileResult {
    fn from(failed: FailedPage) -> Self {
        match failed {
            FailedPage::SignedOut => Self::SignedOut,
            FailedPage::RateLimited => Self::RateLimited,
            FailedPage::Failed { message } => Self::Failed { message },
        }
    }
}

/// One highlight's stories as read from its page, or why there are none (TS `HighlightResult`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum HighlightResult {
    Stories { count: usize },
    Nothing,
    SignedOut,
    RateLimited,
    Failed { message: String },
}

impl From<FailedPage> for HighlightResult {
    fn from(failed: FailedPage) -> Self {
        match failed {
            FailedPage::SignedOut => Self::SignedOut,
            FailedPage::RateLimited => Self::RateLimited,
            FailedPage::Failed { message } => Self::Failed { message },
        }
    }
}

pub struct ProfileServiceDeps {
    pub session: SharedSession,
    /// Profile and tagged pages, and the finder.
    pub pages: Arc<dyn ProfilePages>,
    /// Downloads kept in a folder per account.
    pub by_account: Arc<dyn Fn() -> bool + Send + Sync>,
    pub pacer: Arc<InstagramPacer>,
    pub backups: Backups,
    pub index: ProfileIndex,
    pub base_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    /// ms, for the Profiles list's last runs.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// The one read slot the screens and jobs share (TS `deps.read`).
    pub lane: InstagramLane,
}

/// The screen's profile page; `stale` once a sign-in came after it was seen signed out: the next load opens it
/// afresh, its grid pages on meanwhile.
struct Current {
    key: String,
    source: Arc<dyn ProfileSource>,
    stale: bool,
}

#[derive(Default)]
struct State {
    current: Option<Current>,
    /// The page a running backup pages through; it stays open until the backup ends.
    backup_source: Option<Arc<dyn ProfileSource>>,
    backup_key: String,
    /// The tagged page a running backup pages through; closed when the backup ends.
    tagged_source: Option<Arc<dyn TaggedSource>>,
    /// Pages a backup kept that a later backup's page replaced before the earlier one's end was seen (threads
    /// racing): each is closed when its own backup's end is seen, as it may still be in use until then.
    replaced: Vec<Arc<dyn ProfileSource>>,
    replaced_tagged: Vec<Arc<dyn TaggedSource>>,
    /// The profile pages opened with a session, while they live, each with the sign-outs seen before it opened: one
    /// opened before the last sign-out outlived its session, and is never used again (a sign-out lets go of it).
    with_session: Vec<(Weak<dyn ProfileSource>, u64)>,
    /// The same for tagged pages.
    tagged_with_session: Vec<(Weak<dyn TaggedSource>, u64)>,
    /// The sign-outs seen so far.
    sign_outs: u64,
    /// The profile whose page a sign-out let go of while the screen showed it: its grid reads as signed out until
    /// the screen loads a profile again.
    let_go_at_sign_out: Option<String>,
    profiles: HashMap<String, InstagramProfile>,
    /// Each profile's highlights tray, as its page listed it.
    trays: HashMap<String, Vec<Highlight>>,
    /// Each highlight's stories as last read (`None`: its page showed none).
    stories: HashMap<String, Option<Vec<InstagramItem>>>,
    posts: HashMap<String, SavedPost>,
    samples: HashMap<String, Vec<SavedPost>>,
}

/// Takes `page` out of `pages`: whether it was there.
fn take_out<T: ?Sized>(pages: &mut Vec<Arc<T>>, page: &Arc<T>) -> bool {
    match pages.iter().position(|p| same(p, page)) {
        Some(at) => {
            pages.remove(at);
            true
        }
        None => false,
    }
}

impl State {
    fn is_current(&self, source: &Arc<dyn ProfileSource>) -> bool {
        self.current
            .as_ref()
            .is_some_and(|c| same(&c.source, source))
    }

    fn is_backup(&self, source: &Arc<dyn ProfileSource>) -> bool {
        self.backup_source.as_ref().is_some_and(|b| same(b, source))
    }

    /// Whether a backup holds `source`: the running one's page, or a racing backup's whose end wasn't seen yet.
    fn is_kept(&self, source: &Arc<dyn ProfileSource>) -> bool {
        self.is_backup(source) || self.replaced.iter().any(|r| same(r, source))
    }

    /// Whether anyone still holds `source` (the screen or a backup): its last holder closes it, once.
    fn is_held(&self, source: &Arc<dyn ProfileSource>) -> bool {
        self.is_current(source) || self.is_kept(source)
    }

    /// Whether `source` was opened with a session that has since gone.
    fn outlived_its_session(&self, source: &Arc<dyn ProfileSource>) -> bool {
        outlived(&self.with_session, source, self.sign_outs)
    }

    /// Whether `tagged` was opened with a session that has since gone.
    fn tagged_outlived_its_session(&self, tagged: &Arc<dyn TaggedSource>) -> bool {
        outlived(&self.tagged_with_session, tagged, self.sign_outs)
    }

    /// Whether the backup's page, or its tagged page, outlived its session.
    fn backup_outlived_its_session(&self) -> bool {
        self.backup_source
            .as_ref()
            .is_some_and(|b| self.outlived_its_session(b))
            || self
                .tagged_source
                .as_ref()
                .is_some_and(|t| self.tagged_outlived_its_session(t))
    }

    /// Lets go of the open profile's page: the page to close, unless a backup holds it (closed when that backup
    /// ends instead).
    fn release(&mut self) -> Option<Arc<dyn ProfileSource>> {
        let source = self.current.take()?.source;
        (!self.is_kept(&source)).then_some(source)
    }
}

/// Keeps in mind that `page` was opened with the session, after `sign_outs` sign-outs (pages gone are forgotten).
fn remember<T: ?Sized>(opened: &mut Vec<(Weak<T>, u64)>, page: &Arc<T>, sign_outs: u64) {
    opened.retain(|(p, _)| p.strong_count() > 0);
    opened.push((Arc::downgrade(page), sign_outs));
}

/// Whether `page` was opened with a session before the last of `sign_outs`. A live `Weak` keeps its allocation, so
/// a page gone can't share an address with a new one.
fn outlived<T: ?Sized>(opened: &[(Weak<T>, u64)], page: &Arc<T>, sign_outs: u64) -> bool {
    opened
        .iter()
        .any(|(p, at)| *at < sign_outs && std::ptr::addr_eq(p.as_ptr(), Arc::as_ptr(page)))
}

/// `pages` without the ones met before (one page held in two places is closed once).
fn once<T: ?Sized>(pages: impl IntoIterator<Item = Arc<T>>) -> Vec<Arc<T>> {
    let mut seen: Vec<Arc<T>> = Vec::new();
    for page in pages {
        if !seen.iter().any(|s| same(s, &page)) {
            seen.push(page);
        }
    }
    seen
}

/// What the screen shows of a profile ([`Inner::shown`]).
type Shown = (
    Option<Arc<dyn ProfileSource>>,
    Option<InstagramProfile>,
    bool,
);

struct Inner {
    reads: Arc<Reads>,
    by_account: Arc<dyn Fn() -> bool + Send + Sync>,
    backups: Backups,
    /// Its lock keeps its writers one at a time.
    index: Mutex<ProfileIndex>,
    base_dir: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    state: Mutex<State>,
}

/// Profiles in the app: one hidden page per open profile, paced next pages, picks, highlights, backups into
/// `Instagram/<username>`, the Profiles list, and post lists. Clones are the same service.
///
/// Pages are closed on the blocking threads; [`Self::pages_closed`] waits for those under way.
#[derive(Clone)]
pub struct ProfileService {
    inner: Arc<Inner>,
}

impl ProfileService {
    pub fn new(deps: ProfileServiceDeps) -> Self {
        Self {
            inner: Arc::new(Inner {
                reads: Arc::new(Reads {
                    session: deps.session,
                    pages: deps.pages,
                    pacer: deps.pacer,
                    lane: deps.lane,
                    closer: Arc::new(PageCloser::default()),
                }),
                by_account: deps.by_account,
                backups: deps.backups,
                index: Mutex::new(deps.index),
                base_dir: deps.base_dir,
                now: deps.now,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// Opens the profile's page (the screen's one page, kept until another profile opens or the screen closes) and
    /// loads it. Without a session, a public profile shows as signed-out visitors see it (`limited`).
    pub async fn load(&self, username: &str) -> ProfileResult {
        let inner = &self.inner;
        let key = username.to_lowercase();
        // the pages let go close on their own: the TS's close doesn't wait either
        let source = inner.source_for(&key);
        // a slow-down on the page holds the whole account; so does its login wall without a session
        let reads = &inner.reads;
        match reads.pacer.ask(reads.walled(source.profile())).await {
            Ok(profile) => {
                // signed out, the screen shows the tray as far as it was read (the page's first page); a highlights
                // backup reads the rest
                let highlights = source.highlights();
                {
                    let mut state = inner.state();
                    state.profiles.insert(key.clone(), profile.clone());
                    state.trays.insert(key, highlights.clone());
                }
                ProfileResult::Profile {
                    profile,
                    highlights,
                    limited: source.limited().then_some(true),
                }
            }
            Err(err) => {
                // a page that failed is not tried again: the next load opens a fresh one
                let failed = {
                    let mut state = inner.state();
                    if state.is_current(&source) {
                        state.release()
                    } else {
                        None
                    }
                };
                if let Some(failed) = failed {
                    drop(reads.closer.close_profile(failed));
                }
                failed_page(&*err).into()
            }
        }
    }

    /// A page of the open profile's posts; next pages in the account's pace. Its page let go at a sign-out, it reads
    /// as signed out; signed in again since (elsewhere: Saved), the profile is opened afresh with the new session
    /// first (TS: the page read on with the partition's new cookies).
    pub async fn page(&self, username: &str, cursor: Option<&str>) -> SavedPageResult {
        let inner = &self.inner;
        let key = username.to_lowercase();
        let (mut source, mut profile, mut let_go) = inner.shown(&key);
        if let_go {
            // its page went with the session (TS: the page's next read is signed out)
            if !inner.reads.signed_in() {
                return SavedPageResult::SignedOut;
            }
            match self.load(username).await {
                ProfileResult::Profile { .. } => {
                    (source, profile, let_go) = inner.shown(&key);
                    // signed out again meanwhile
                    if let_go {
                        return SavedPageResult::SignedOut;
                    }
                }
                ProfileResult::SignedOut => return SavedPageResult::SignedOut,
                ProfileResult::RateLimited => return SavedPageResult::RateLimited,
                ProfileResult::Failed { message } => return SavedPageResult::Failed { message },
            }
        }
        let (Some(source), Some(profile)) = (source, profile) else {
            return SavedPageResult::Failed {
                message: OPEN_FIRST.to_string(),
            };
        };
        if is_locked(&profile) {
            return SavedPageResult::Page {
                page: SavedPage {
                    posts: Vec::new(),
                    next: None,
                },
            };
        }
        match inner.reads.paged(&*source, cursor, None).await {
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

    /// The picked posts' items, in pick order; a post known only by its cover (seen signed out) is read from its
    /// own page first, and left out when it shows nothing, fails to open or can't be read. Posts never served are
    /// left out. Fails with `SavedError(rateLimited)` while Instagram's slow-down holds or when a post's page lands
    /// on its login wall, `SavedError(signedOut)` when the session expired, and with the reason ([`PageNotOpened`])
    /// when no browser is installed: no part of the picks is answered then.
    pub async fn read_picks(&self, post_ids: &[String]) -> Result<Vec<InstagramItem>, SourceError> {
        let inner = &self.inner;
        let mut items = Vec::new();
        for id in post_ids {
            let Some(post) = inner.state().posts.get(id).cloned() else {
                continue;
            };
            if post.unread != Some(true) || post.code.as_deref().is_none_or(str::is_empty) {
                items.extend(post.items);
                continue;
            }
            if inner.reads.pacer.held() {
                return Err(saved_error(SavedErrorKind::RateLimited));
            }
            match inner.reads.read_post(post, None).await {
                Ok(read) => items.extend(read.items),
                // Instagram pushing back, or no page at all, ends the picks; a post that can't be read otherwise
                // is left out
                Err(err) => {
                    let pushed_back = matches!(
                        kind_of(&err),
                        Some(SavedErrorKind::RateLimited | SavedErrorKind::SignedOut)
                    );
                    if pushed_back || err.is::<PageNotOpened>() {
                        return Err(err);
                    }
                }
            }
        }
        Ok(items)
    }

    /// A profile's posts in the order its page shows them, each with its details and items, saving nothing. It
    /// reads through a page of its own, closed when the list ends (the screen's and a backup's pages are left
    /// alone). A post in `known` is sent as a stub, its page not read; seen signed out, every other post is read
    /// from its own page (one that shows nothing twice is left out, counted in `Done.empty`); signed in, the feed's
    /// items and details are sent as they are. A code met again is skipped. Every page it loads, its profile's
    /// included, takes the jobs' read slot here, in the account's pace: unlike a backup's start, it must not be
    /// called from inside the read slot, which would wait for itself.
    pub async fn list_posts(&self, username: &str, o: PostListOptions) -> PostListOutcome {
        post_list::list_posts(&self.inner.reads, username, o).await
    }

    /// One post or reel link as a list sends a post, read from its own page in the jobs' read slot (taken here, as
    /// `list_posts` does) and the account's pace. Fails with `SavedError(rateLimited)` while Instagram's slow-down
    /// holds and when the page lands on the login wall (the hold starts then), `SavedError(signedOut)` when the
    /// session expired, "Cancelled." when `cancel` fires first, and the reason ([`PageNotOpened`]) when no browser
    /// is installed; a page that failed to open otherwise showed nothing.
    pub async fn read_post_info(
        &self,
        code: &str,
        cancel: &CancellationToken,
    ) -> Result<PostRead, SourceError> {
        post_list::read_post_info(&self.inner.reads, code, cancel).await
    }

    /// One profile as its own page shows it, for an API client, saving nothing: read once through a page of its own,
    /// closed once read (the screen's and a backup's pages are left alone), in the jobs' read slot (taken here, as
    /// `list_posts` does) and the account's pace, signed in too. Without a session, a public profile is `limited`.
    /// While Instagram's slow-down holds no page is opened; a page that never shows the profile says Instagram showed
    /// nothing for it.
    pub async fn read_profile(&self, username: &str) -> ProfileInfo {
        profile_info::read_profile(&self.inner.reads, username).await
    }

    /// Signed in just now: the open profile's page, seen signed out, is let go at the screen's next load, which
    /// opens it with the session; a backup started meanwhile opens its own. A running backup's page stays.
    pub fn reopen_signed_in(&self) {
        let mut state = self.inner.state();
        let backup = state.backup_source.clone();
        if let Some(current) = state.current.as_mut()
            && current.source.limited()
            && !backup.is_some_and(|b| same(&b, &current.source))
        {
            current.stale = true;
        }
    }

    /// Signed out just now, the session cleared (TS: the hidden pages' shared partition is cleared): no page opened
    /// with it is used again, so no later read goes out with that session's cookies.
    /// - The open profile's page, if opened with the session, is let go now and closed off-thread. A backup using it
    ///   was stopped by the sign-out: its end closes the page instead. The screen's grid then reads as signed out
    ///   (until signed in again), and its next load opens the profile afresh without the session.
    /// - A backup going on from a page or tagged page opened with the session is stopped too, without waiting: one
    ///   started in the sign-out's gap, after its stop of the backups (a click, or a job between its parts). Its end
    ///   closes the page. A backup whose start opened its page before and keeps it after is stopped as it keeps it.
    /// - Single reads' pages go when they are done.
    pub fn reopen_signed_out(&self) {
        let inner = &self.inner;
        let (ended, released, stop) = {
            let mut state = inner.state();
            state.sign_outs += 1;
            let ended = inner.see_ended_backup(&mut state);
            let released = match &state.current {
                Some(current) if state.outlived_its_session(&current.source) => {
                    state.let_go_at_sign_out = Some(current.key.clone());
                    state.release()
                }
                _ => None,
            };
            let stop = inner.backups.is_running() && state.backup_outlived_its_session();
            (ended, released, stop)
        };
        if stop {
            inner.stop_backup();
        }
        let closer = &inner.reads.closer;
        for page in once(ended.into_iter().chain(released)) {
            drop(closer.close_profile(page));
        }
    }

    /// `<baseDir>/Instagram/<username>`: a profile's picks and backups.
    pub fn folder(&self, username: &str) -> PathBuf {
        self.inner.folder(username)
    }

    /// What a profile's backup confirmation says. Reads the ledger and the disk: not for a UI thread.
    pub fn plan(&self, username: &str) -> BackupPlan {
        let inner = &self.inner;
        let key = username.to_lowercase();
        let (profile, sample) = {
            let state = inner.state();
            (
                state.profiles.get(&key).cloned(),
                state.samples.get(&key).cloned().unwrap_or_default(),
            )
        };
        let id = profile
            .as_ref()
            .map(|p| format!("profile-{}", p.id))
            .unwrap_or_default();
        let dir = inner.folder(profile.as_ref().map_or(username, |p| &p.username));
        inner.backups.plan(
            &id,
            profile.as_ref().and_then(|p| count_of(p.post_count)),
            &sample,
            &dir,
        )
    }

    /// Backs up a profile into its username's folder, its ledger keyed by the account's number: through the open
    /// profile's page, or a page of its own when the profile isn't open (Continue after leaving it). Seen signed
    /// out (with or without a session), each post's items are read from its own page, and every page it reads (its
    /// listing's next pages too) takes the shared read slot.
    pub fn start_backup(
        &self,
        username: &str,
        kinds: &[InstagramMediaKind],
    ) -> BoxFuture<'static, StartResult> {
        start_backup(self.inner.clone(), username.to_lowercase(), kinds.to_vec())
    }

    /// One highlight's stories, from its own page, in the account's pace; remembered for picks.
    pub async fn load_highlight(&self, id: &str) -> HighlightResult {
        let inner = &self.inner;
        // a highlight's page is a page read in the account's pace; signed out it takes the read slot too
        match inner.reads.read_highlight(id, None).await {
            Ok(found) => {
                let count = found.as_ref().map_or(0, Vec::len);
                inner.state().stories.insert(id.to_string(), found);
                if count > 0 {
                    HighlightResult::Stories { count }
                } else {
                    HighlightResult::Nothing
                }
            }
            Err(err) => failed_page(&*err).into(),
        }
    }

    /// The read stories of the picked highlights, in pick order; highlights that showed nothing left out.
    pub fn picked_stories(&self, ids: &[String]) -> Vec<InstagramItem> {
        let state = self.inner.state();
        ids.iter()
            .filter_map(|id| state.stories.get(id).cloned().flatten())
            .flatten()
            .collect()
    }

    /// A profile's highlight picks and backups: `Instagram/<username>/Highlights`, or
    /// `Instagram/<username> · Highlights`.
    pub fn highlights_folder(&self, username: &str) -> PathBuf {
        self.inner.highlights_folder(username)
    }

    /// What a highlights backup's confirmation says; a tray that may have more pages isn't counted (the open
    /// page's own tray: it grows as a backup pages it). Not for a UI thread.
    pub fn highlights_plan(&self, username: &str) -> BackupPlan {
        let inner = &self.inner;
        let key = username.to_lowercase();
        let (profile, count) = {
            let state = inner.state();
            let open = match &state.current {
                Some(current) if current.key == key => Some(current.source.clone()),
                _ if state.backup_key == key => state.backup_source.clone(),
                _ => None,
            };
            let count = match &open {
                Some(open) if open.limited() && open.tray_cursor().is_some() => None,
                Some(open) => Some(open.highlights().len()),
                None => state.trays.get(&key).map(Vec::len),
            };
            (state.profiles.get(&key).cloned(), count)
        };
        let id = profile
            .as_ref()
            .map(|p| format!("highlights-{}", p.id))
            .unwrap_or_default();
        let dir = inner.highlights_folder(profile.as_ref().map_or(username, |p| &p.username));
        inner.backups.plan(&id, count.map(|n| n as u64), &[], &dir)
    }

    /// Backs up every story of every highlight, one highlight per page (its own page load, 3–6 s apart), into its
    /// own folder. New stories land in old highlights, so every run goes through all of them: no early stop.
    pub fn start_highlights_backup(
        &self,
        username: &str,
        kinds: &[InstagramMediaKind],
    ) -> BoxFuture<'static, StartResult> {
        start_highlights_backup(self.inner.clone(), username.to_lowercase(), kinds.to_vec())
    }

    /// A profile's tagged posts: `Instagram/<username>/Tagged`, or `Instagram/<username> · Tagged`.
    pub fn tagged_folder(&self, username: &str) -> PathBuf {
        self.inner.tagged_folder(username)
    }

    /// Backs up the posts a profile is tagged in, from its tagged page, into their own folder, the ledger keyed by
    /// the account's number. Signed in only: Instagram shows the tab to nobody else, so no page is opened without a
    /// session. The profile's page is read first (the account's number, and whether it shows its posts); the
    /// tagged page, a page load of its own in the account's pace, stays open until the backup ends. Newest first: a
    /// later run may stop early.
    pub fn start_tagged_backup(
        &self,
        username: &str,
        kinds: &[InstagramMediaKind],
    ) -> BoxFuture<'static, StartResult> {
        start_tagged_backup(self.inner.clone(), username.to_lowercase(), kinds.to_vec())
    }

    /// The backed-up profiles, newest run first. Reads files: not for a UI thread.
    pub fn profiles_list(&self) -> Vec<ProfileEntry> {
        self.inner.index().list()
    }

    /// Forgets a profile and what its backups saved; its files stay.
    pub fn remove(&self, id: &str) -> io::Result<()> {
        self.inner.index().remove(id)
    }

    /// The profile screen closed: its page goes, unless a backup is using it.
    pub fn close(&self, username: &str) {
        let inner = &self.inner;
        let key = username.to_lowercase();
        let released = {
            let mut state = inner.state();
            if state.let_go_at_sign_out.as_deref() == Some(&key) {
                state.let_go_at_sign_out = None;
            }
            if state.current.as_ref().is_some_and(|c| c.key == key) {
                state.release()
            } else {
                None
            }
        };
        if let Some(released) = released {
            drop(inner.reads.closer.close_profile(released));
        }
    }

    /// Every page the service holds goes (the app quits): the screen's, and a running backup's.
    pub fn close_all(&self) {
        let inner = &self.inner;
        let (released, backup, tagged, replaced, replaced_tagged) = {
            let mut state = inner.state();
            state.let_go_at_sign_out = None;
            (
                state.release(),
                state.backup_source.take(),
                state.tagged_source.take(),
                std::mem::take(&mut state.replaced),
                std::mem::take(&mut state.replaced_tagged),
            )
        };
        let closer = &inner.reads.closer;
        for page in once(released.into_iter().chain(backup).chain(replaced)) {
            drop(closer.close_profile(page));
        }
        for tagged in once(tagged.into_iter().chain(replaced_tagged)) {
            drop(closer.close_tagged(tagged));
        }
    }

    /// Resolves once no page the service let go of is still closing (nothing else waits for a page's teardown).
    /// At shutdown, call [`Self::close_all`] first: a page the service still holds is no close under way. A close
    /// the runtime refused to start (it was shutting down) counts as done.
    pub fn pages_closed(&self) -> impl Future<Output = ()> + Send + use<> {
        self.inner.reads.closer.all_closed()
    }
}

/// A backup that didn't start because the account is private and not followed (Instagram shows it to nobody else).
fn private() -> StartResult {
    StartResult::refused(PRIVATE, StartReason::Private)
}

fn busy() -> StartResult {
    StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
}

/// A profile's post count as a backup takes it (a negative one is none).
fn count_of(count: Option<i64>) -> Option<u64> {
    count.and_then(|n| u64::try_from(n).ok())
}

/// How a backup is started again: through the service while it is there.
fn again(
    inner: &Arc<Inner>,
    key: String,
    kinds: Vec<InstagramMediaKind>,
    start: fn(Arc<Inner>, String, Vec<InstagramMediaKind>) -> BoxFuture<'static, StartResult>,
) -> Again {
    let weak: Weak<Inner> = Arc::downgrade(inner);
    Arc::new(move || match weak.upgrade() {
        Some(inner) => start(inner, key.clone(), kinds.clone()),
        None => async { StartResult::failed(NOTHING_TO_CONTINUE) }.boxed(),
    })
}

fn start_backup(
    inner: Arc<Inner>,
    key: String,
    kinds: Vec<InstagramMediaKind>,
) -> BoxFuture<'static, StartResult> {
    async move {
        if inner.backups.is_running() {
            return busy();
        }
        // no page is opened for a backup that wouldn't start
        if inner.reads.pacer.held() {
            return slowed_down();
        }
        let (profile, source) = match inner.page_for(&key).await {
            Ok(opened) => opened,
            Err(refused) => return refused,
        };
        let hold = inner.hold(&source);
        if is_locked(&profile) {
            hold.disarm();
            inner.let_go(&source);
            return private();
        }
        let limited = source.limited();
        let mut target = BackupTarget::new(
            &format!("profile-{}", profile.id),
            BackupKind::Profile,
            &profile.username,
            inner.folder(&profile.username),
        );
        target.count = count_of(profile.post_count);
        target.allows_early_stop = true;
        target.kinds = Some(kinds.clone());
        // the signed-out listing may end short of the count
        target.check_count = limited;
        let reads = inner.reads.clone();
        let pages: Arc<dyn PageSource> = Arc::new(ProfilePosts {
            reads: reads.clone(),
            source: source.clone(),
            limited,
        });
        let read = limited.then(|| Arc::new(PostPages { reads }) as Arc<dyn PostReader>);
        let again = again(&inner, key.clone(), kinds, start_backup);
        // while this waits for the last backup to settle, the page is held by no one but this start: the screen's
        // `close` may close it meanwhile, as the TS `closeProfile` does (`release` there spares only `backupSource`,
        // set after `backups.start` comes back); the run's next pages then fail
        let result = inner.backups.start(target, pages, again, read).await;
        hold.disarm();
        if !result.is_ok() {
            inner.let_go(&source);
            return result;
        }
        inner.record(&profile);
        inner.keep_until_settled(source, key);
        result
    }
    .boxed()
}

fn start_highlights_backup(
    inner: Arc<Inner>,
    key: String,
    kinds: Vec<InstagramMediaKind>,
) -> BoxFuture<'static, StartResult> {
    async move {
        if inner.backups.is_running() {
            return busy();
        }
        if inner.reads.pacer.held() {
            return slowed_down();
        }
        let (profile, source) = match inner.page_for(&key).await {
            Ok(opened) => opened,
            Err(refused) => return refused,
        };
        let mut hold = Some(inner.hold(&source));
        if is_locked(&profile) {
            if let Some(hold) = hold.take() {
                hold.disarm();
            }
            inner.let_go(&source);
            return private();
        }
        // the tray as the page listed it; a signed-out tray with more pages is read on, page by page, while the
        // backup runs
        let tray = Arc::new(HighlightPages::new(inner.reads.clone(), source.clone()));
        inner.state().trays.insert(key.clone(), source.highlights());
        // a tray that may have more pages has no known count
        let counted = !(source.limited() && source.tray_cursor().is_some());
        let listed = tray.len();
        // the page stays open for the tray's next pages only; let go of now otherwise, once (the TS lets go of it
        // again after the start)
        let keeps_page = listed > 0 && tray.more();
        if !keeps_page {
            if let Some(hold) = hold.take() {
                hold.disarm();
            }
            inner.let_go(&source);
        }
        if listed == 0 {
            return StartResult::refused(NO_HIGHLIGHTS, StartReason::Empty);
        }
        let mut target = BackupTarget::new(
            &format!("highlights-{}", profile.id),
            BackupKind::Highlights,
            &format!("{} · Highlights", profile.username),
            inner.highlights_folder(&profile.username),
        );
        target.count = counted.then_some(listed as u64);
        target.allows_early_stop = false;
        target.kinds = Some(kinds.clone());
        target.page_gap = Some((3000, 6000));
        target.end_note = Some(Arc::new({
            let tray = tray.clone();
            move || tray.end_note()
        }));
        let again = again(&inner, key.clone(), kinds, start_highlights_backup);
        let pages: Arc<dyn PageSource> = tray.clone();
        let result = inner.backups.start(target, pages, again, None).await;
        if let Some(hold) = hold.take() {
            hold.disarm();
        }
        if !keeps_page {
            if result.is_ok() {
                inner.record(&profile);
            }
            return result;
        }
        if !result.is_ok() {
            inner.let_go(&source);
            return result;
        }
        inner.record(&profile);
        inner.keep_until_settled(source, key);
        result
    }
    .boxed()
}

fn start_tagged_backup(
    inner: Arc<Inner>,
    key: String,
    kinds: Vec<InstagramMediaKind>,
) -> BoxFuture<'static, StartResult> {
    async move {
        let reads = inner.reads.clone();
        if !reads.signed_in() {
            return StartResult::refused(TAGGED_NEEDS_SIGN_IN, StartReason::SignInRequired);
        }
        if inner.backups.is_running() {
            return busy();
        }
        let pacer = &reads.pacer;
        if pacer.held() {
            return slowed_down();
        }
        let (profile, source) = match inner.page_for(&key).await {
            Ok(opened) => opened,
            Err(refused) => return refused,
        };
        // the profile's page has told all the tagged part needs of it
        inner.let_go(&source);
        if is_locked(&profile) {
            return private();
        }
        pacer.pace(None).await;
        if pacer.held() {
            return slowed_down();
        }
        let tagged = inner.open_tagged(&key);
        let hold = OnDrop::new({
            let closer = reads.closer.clone();
            let tagged = tagged.clone();
            move || drop(closer.close_tagged(tagged))
        });
        // a slow-down on the page holds the whole account
        let first = async {
            pacer.ask(tagged.load()).await?;
            reads.paged(&*tagged, None, None).await
        }
        .await;
        let first = match first {
            Ok(first) => first,
            Err(err) => {
                hold.disarm();
                drop(reads.closer.close_tagged(tagged));
                return tagged_refusal(&err, &profile.username);
            }
        };
        if first.posts.is_empty() && first.next.as_deref().is_none_or(str::is_empty) {
            hold.disarm();
            drop(reads.closer.close_tagged(tagged));
            return StartResult::refused(NO_TAGGED, StartReason::Empty);
        }
        let mut target = BackupTarget::new(
            &format!("tagged-{}", profile.id),
            BackupKind::Tagged,
            &format!("{} · Tagged", profile.username),
            inner.tagged_folder(&profile.username),
        );
        target.allows_early_stop = true;
        target.kinds = Some(kinds.clone());
        let pages: Arc<dyn PageSource> = Arc::new(TaggedPosts {
            reads: reads.clone(),
            tagged: tagged.clone(),
        });
        let again = again(&inner, key, kinds, start_tagged_backup);
        let result = inner.backups.start(target, pages, again, None).await;
        hold.disarm();
        if !result.is_ok() {
            drop(reads.closer.close_tagged(tagged));
            return result;
        }
        inner.record(&profile);
        inner.keep_tagged_until_settled(tagged);
        result
    }
    .boxed()
}

/// Why a profile's tagged page wasn't backed up from: a page TurboDL couldn't read, the session gone, Instagram's
/// slow-down, or the reason in words.
fn tagged_refusal(err: &SourceError, username: &str) -> StartResult {
    if kind_of(err) == Some(SavedErrorKind::BadAnswer) {
        return StartResult::refused(tagged_unreadable(username), StartReason::Unreadable);
    }
    match failed_page(&**err) {
        FailedPage::SignedOut => StartResult::refused(SIGN_IN_AGAIN, StartReason::SignInRequired),
        FailedPage::RateLimited => slowed_down(),
        FailedPage::Failed { message } => StartResult::refused(message, StartReason::Error),
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn index(&self) -> MutexGuard<'_, ProfileIndex> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn folder(&self, username: &str) -> PathBuf {
        account_folder(&(self.base_dir)(), username)
    }

    fn highlights_folder(&self, username: &str) -> PathBuf {
        highlights_folder(&(self.base_dir)(), username, (self.by_account)())
    }

    fn tagged_folder(&self, username: &str) -> PathBuf {
        tagged_folder(&(self.base_dir)(), username, (self.by_account)())
    }

    /// Adds the profile to the Profiles list, or marks its run.
    fn record(&self, profile: &InstagramProfile) {
        let at = (self.now)();
        self.index().record(profile, at);
    }

    /// The screen's page for `key` and its profile, if it shows `key`; and whether a sign-out let go of that page.
    fn shown(&self, key: &str) -> Shown {
        let state = self.state();
        let source = state
            .current
            .as_ref()
            .filter(|c| c.key == key)
            .map(|c| c.source.clone());
        let let_go = source.is_none() && state.let_go_at_sign_out.as_deref() == Some(key);
        (source, state.profiles.get(key).cloned(), let_go)
    }

    /// A new page for `key` with the session's cookies (none signed out), kept in mind when it has the session. Under
    /// the state lock: a sign-out's [`ProfileService::reopen_signed_out`] sees it.
    fn open(&self, state: &mut State, key: &str) -> Arc<dyn ProfileSource> {
        let cookies = self.reads.cookies();
        let with_session = !cookies.is_empty();
        let source = self.reads.pages.open(key, cookies);
        if with_session {
            let sign_outs = state.sign_outs;
            remember(&mut state.with_session, &source, sign_outs);
        }
        source
    }

    /// A new tagged page for `key` with the session's cookies, kept in mind as [`Self::open`] does.
    fn open_tagged(&self, key: &str) -> Arc<dyn TaggedSource> {
        let mut state = self.state();
        let cookies = self.reads.cookies();
        let with_session = !cookies.is_empty();
        let tagged = self.reads.pages.open_tagged(key, cookies);
        if with_session {
            let sign_outs = state.sign_outs;
            remember(&mut state.tagged_with_session, &tagged, sign_outs);
        }
        tagged
    }

    /// Stops the backup going on, without waiting for its end (which closes its pages). Never with the state locked:
    /// the stop tells the backup's watchers at once.
    fn stop_backup(&self) {
        drop(self.backups.stop());
    }

    /// The screen's page for `key`: the open one, a running backup's, or a new one (the one open before let go,
    /// closing off-thread).
    fn source_for(&self, key: &str) -> Arc<dyn ProfileSource> {
        let closer = &self.reads.closer;
        let mut state = self.state();
        if let Some(ended) = self.see_ended_backup(&mut state) {
            drop(closer.close_profile(ended));
        }
        if let Some(current) = &state.current
            && current.key == key
            && !current.stale
            && !state.outlived_its_session(&current.source)
        {
            return current.source.clone();
        }
        if let Some(released) = state.release() {
            drop(closer.close_profile(released));
        }
        // a running backup's page is the profile's page too, unless it outlived its session
        let source = match state.backup_source.clone() {
            Some(backup) if state.backup_key == key && !state.outlived_its_session(&backup) => {
                backup
            }
            _ => self.open(&mut state, key),
        };
        state.let_go_at_sign_out = None;
        state.current = Some(Current {
            key: key.to_string(),
            source: source.clone(),
            stale: false,
        });
        source
    }

    /// The open profile's page and profile, a running backup's, or a page of its own for a backup (without a
    /// session too), or why there is none.
    async fn page_for(
        &self,
        key: &str,
    ) -> Result<(InstagramProfile, Arc<dyn ProfileSource>), StartResult> {
        let (ended, reused) = {
            let mut state = self.state();
            let ended = self.see_ended_backup(&mut state);
            // a page seen signed out before a sign-in isn't backed up from: the backup opens one with the session;
            // nor is one that outlived its session
            let reused = match &state.current {
                Some(current) if current.key == key && !current.stale => {
                    Some(current.source.clone())
                }
                _ if state.backup_key == key => state.backup_source.clone(),
                _ => None,
            }
            .filter(|source| !state.outlived_its_session(source));
            let reused = match (reused, state.profiles.get(key).cloned()) {
                (Some(source), Some(known)) => {
                    // the tray as that page has read it so far
                    state.trays.insert(key.to_string(), source.highlights());
                    Some((known, source))
                }
                _ => None,
            };
            (ended, reused)
        };
        let reads = &self.reads;
        if let Some(ended) = ended {
            drop(reads.closer.close_profile(ended));
        }
        if let Some(reused) = reused {
            return Ok(reused);
        }
        if !reads.signed_in() {
            // a signed-out page load in the account's pace (not the read slot: a job starting a backup already
            // holds it)
            reads.pacer.pace(None).await;
            if reads.pacer.held() {
                return Err(slowed_down());
            }
        }
        let source = self.open(&mut self.state(), key);
        let hold = OnDrop::new({
            let closer = reads.closer.clone();
            let source = source.clone();
            move || drop(closer.close_profile(source))
        });
        // a slow-down on the page holds the whole account
        match reads.pacer.ask(reads.walled(source.profile())).await {
            Ok(profile) => {
                hold.disarm();
                let mut state = self.state();
                state.profiles.insert(key.to_string(), profile.clone());
                state.trays.insert(key.to_string(), source.highlights());
                Ok((profile, source))
            }
            Err(err) => {
                hold.disarm();
                drop(reads.closer.close_profile(source));
                if kind_of(&err) == Some(SavedErrorKind::BadAnswer) {
                    return Err(StartResult::refused(
                        profile_showed_nothing(key),
                        StartReason::Error,
                    ));
                }
                Err(match failed_page(&*err) {
                    FailedPage::Failed { message } => {
                        StartResult::refused(message, StartReason::Error)
                    }
                    FailedPage::SignedOut => {
                        StartResult::refused(SIGN_IN_AGAIN, StartReason::SignInRequired)
                    }
                    FailedPage::RateLimited => slowed_down(),
                })
            }
        }
    }

    /// Closes a page `page_for` opened only for a backup that isn't using it; the screen's and a running backup's
    /// stay. The close goes on off-thread.
    fn let_go(&self, source: &Arc<dyn ProfileSource>) {
        let close = !self.state().is_held(source);
        if close {
            drop(self.reads.closer.close_profile(source.clone()));
        }
    }

    /// What lets go of `source` should a start be dropped before it ends.
    fn hold(self: &Arc<Self>, source: &Arc<dyn ProfileSource>) -> OnDrop {
        let inner = self.clone();
        let source = source.clone();
        OnDrop::new(move || inner.let_go(&source))
    }

    /// What the end of the backup that kept `source` does (TS: the `settled().then` of `keepUntilSettled`): the page
    /// is no longer the backup's, and is to be closed (`true`) unless it is the screen's; the screen's, seen signed
    /// out before a sign-in meanwhile, is then let go at its next load. Nothing once `source` isn't the backup's page.
    fn backup_ended(&self, state: &mut State, source: &Arc<dyn ProfileSource>) -> bool {
        if !state.is_backup(source) {
            return false;
        }
        state.backup_source = None;
        self.let_go_of_kept(state, source)
    }

    /// What a backup that held `source` does once it lets go: the page is to be closed (`true`) when nobody holds it
    /// any more (a racing backup may still: its end closes it then); when the screen shows it, and no running backup
    /// uses it, a page seen signed out before a sign-in meanwhile is let go at the screen's next load.
    fn let_go_of_kept(&self, state: &mut State, source: &Arc<dyn ProfileSource>) -> bool {
        if !state.is_current(source) {
            return !state.is_held(source);
        }
        if !state.is_backup(source)
            && source.limited()
            && self.reads.signed_in()
            && let Some(current) = state.current.as_mut()
        {
            current.stale = true;
        }
        false
    }

    /// The kept page of a backup that has ended though its end wasn't seen yet (the TS sees it in the same turn, before
    /// anything else can start): seen now, so a start or a load never takes over a page that end would close. The
    /// page to close, if any.
    fn see_ended_backup(&self, state: &mut State) -> Option<Arc<dyn ProfileSource>> {
        let source = state.backup_source.clone()?;
        if self.backups.is_running() {
            return None;
        }
        self.backup_ended(state, &source).then_some(source)
    }

    /// A running backup's page stays open until the backup ends; the screen's, seen signed out before a sign-in
    /// meanwhile, is then let go at its next load. A page opened with a session that a sign-out ended meanwhile (the
    /// start opened it before the sign-out) stops the backup at once.
    fn keep_until_settled(self: &Arc<Self>, source: Arc<dyn ProfileSource>, key: String) {
        let outlived = {
            let mut state = self.state();
            // another backup's page whose end wasn't seen yet (only threads racing get here: starts see an ended
            // backup's page first): that backup may still run, so its own end closes the page
            if let Some(earlier) = state.backup_source.replace(source.clone())
                && !same(&earlier, &source)
            {
                state.replaced.push(earlier);
            }
            state.backup_key = key;
            state.outlived_its_session(&source)
        };
        if outlived {
            self.stop_backup();
        }
        let settled = self.backups.settled();
        let weak = Arc::downgrade(self);
        let reads = self.reads.clone();
        tokio::spawn(async move {
            settled.await;
            let Some(inner) = weak.upgrade() else {
                reads.closer.close_profile(source).await;
                return;
            };
            let closing = {
                let mut state = inner.state();
                if take_out(&mut state.replaced, &source) {
                    inner.let_go_of_kept(&mut state, &source)
                } else {
                    inner.backup_ended(&mut state, &source)
                }
            };
            if closing {
                reads.closer.close_profile(source).await;
            }
        });
    }

    /// A running tagged backup's page stays open until the backup ends; one that outlived its session stops the
    /// backup at once, as [`Self::keep_until_settled`] does.
    fn keep_tagged_until_settled(self: &Arc<Self>, tagged: Arc<dyn TaggedSource>) {
        let outlived = {
            let mut state = self.state();
            // another tagged backup's page whose end wasn't seen yet: its own end closes it
            if let Some(earlier) = state.tagged_source.replace(tagged.clone())
                && !same(&earlier, &tagged)
            {
                state.replaced_tagged.push(earlier);
            }
            state.tagged_outlived_its_session(&tagged)
        };
        if outlived {
            self.stop_backup();
        }
        let settled = self.backups.settled();
        let weak = Arc::downgrade(self);
        let reads = self.reads.clone();
        tokio::spawn(async move {
            settled.await;
            if let Some(inner) = weak.upgrade() {
                let mut state = inner.state();
                if !take_out(&mut state.replaced_tagged, &tagged) {
                    if !state
                        .tagged_source
                        .as_ref()
                        .is_some_and(|t| same(t, &tagged))
                    {
                        return;
                    }
                    state.tagged_source = None;
                }
                // still held elsewhere: its last holder closes it
                let held = state
                    .tagged_source
                    .as_ref()
                    .is_some_and(|t| same(t, &tagged))
                    || state.replaced_tagged.iter().any(|t| same(t, &tagged));
                if held {
                    return;
                }
            }
            reads.closer.close_tagged(tagged).await;
        });
    }
}

#[cfg(test)]
mod tests {
    //! The service's own state where no public path reaches it deterministically: two backups keeping pages in the
    //! same moment, which only threads racing can bring about, and what the screen does with such a page meanwhile.

    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use async_trait::async_trait;

    use super::*;
    use crate::engine::http::Headers;
    use crate::instagram::backup::MediaFetch;
    use crate::instagram::backups::BackupsDeps;
    use crate::instagram::finder::FindOutcome;
    use crate::instagram::lane::LaneDeps;
    use crate::instagram::ledger::LedgerStore;
    use crate::instagram::links::InstagramLink;
    use crate::instagram::pacer::SystemClock;
    use crate::instagram::saved::SavedError;
    use crate::instagram::session::{Crypt, InstagramSession};
    use crate::model::BrowserCookie;

    /// A page that counts its closes; its profile loads unless told to fail.
    #[derive(Default)]
    struct Page {
        closes: AtomicUsize,
        fails: AtomicBool,
        /// seen as signed-out visitors see it
        limited: AtomicBool,
    }

    impl Page {
        fn closes(&self) -> usize {
            self.closes.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl ProfileSource for Page {
        async fn profile(&self) -> Result<InstagramProfile, SourceError> {
            if self.fails.load(Ordering::SeqCst) {
                return Err(Box::new(SavedError::new(SavedErrorKind::BadAnswer)));
            }
            Ok(InstagramProfile {
                id: "1".into(),
                username: "someone".into(),
                full_name: String::new(),
                is_private: false,
                following: false,
                picture: None,
                post_count: None,
            })
        }
        fn highlights(&self) -> Vec<Highlight> {
            Vec::new()
        }
        fn limited(&self) -> bool {
            self.limited.load(Ordering::SeqCst)
        }
        fn tray_cursor(&self) -> Option<String> {
            None
        }
        async fn page(
            &self,
            _cursor: Option<&str>,
            _cancel: Option<&CancellationToken>,
        ) -> Result<SavedPage, SourceError> {
            Err("unused".into())
        }
        async fn more_highlights(
            &self,
            _cancel: Option<&CancellationToken>,
        ) -> Result<Option<Vec<Highlight>>, SourceError> {
            Ok(None)
        }
        fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A tagged page that counts its closes.
    #[derive(Default)]
    struct Tagged {
        closes: AtomicUsize,
    }

    #[async_trait]
    impl TaggedSource for Tagged {
        async fn load(&self) -> Result<(), SourceError> {
            Ok(())
        }
        async fn page(
            &self,
            _cursor: Option<&str>,
            _cancel: Option<&CancellationToken>,
        ) -> Result<SavedPage, SavedError> {
            Err(SavedError::new(SavedErrorKind::BadAnswer))
        }
        fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Pages whose profiles load; tagged pages that load. Each one opened is kept, to be looked at.
    #[derive(Default)]
    struct Pages {
        opened: Mutex<Vec<Arc<Page>>>,
        tagged: Mutex<Vec<Arc<Tagged>>>,
    }

    #[async_trait]
    impl ProfilePages for Pages {
        fn open(&self, _username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
            let page = Arc::new(Page::default());
            self.opened.lock().unwrap().push(page.clone());
            page
        }
        fn open_tagged(
            &self,
            _username: &str,
            _cookies: Vec<BrowserCookie>,
        ) -> Arc<dyn TaggedSource> {
            let tagged = Arc::new(Tagged::default());
            self.tagged.lock().unwrap().push(tagged.clone());
            tagged
        }
        async fn find(
            &self,
            _link: &InstagramLink,
            _cookies: Vec<BrowserCookie>,
            _cancel: Option<&CancellationToken>,
        ) -> FindOutcome {
            FindOutcome::Nothing
        }
    }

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

    struct NoFetch;

    #[async_trait]
    impl MediaFetch for NoFetch {
        async fn fetch(
            &self,
            _url: &str,
            _file: &Path,
            _headers: &Headers,
            _progress: &(dyn Fn(f64) + Send + Sync),
            _cancel: &CancellationToken,
        ) -> Result<(), SourceError> {
            Err("unused".into())
        }
    }

    /// A listing that answers nothing until its run is stopped.
    struct Endless;

    #[async_trait]
    impl PageSource for Endless {
        async fn page(
            &self,
            _cursor: Option<String>,
            cancel: &CancellationToken,
        ) -> Result<SavedPage, SourceError> {
            cancel.cancelled().await;
            Err("Cancelled.".into())
        }
    }

    struct Rig {
        service: ProfileService,
        backups: Backups,
        pages: Arc<Pages>,
        _dir: tempfile::TempDir,
    }

    /// A session's cookie jar.
    fn session_jar() -> [BrowserCookie; 1] {
        [BrowserCookie {
            domain: ".instagram.com".into(),
            host_only: false,
            path: "/".into(),
            secure: true,
            expires: 0.0,
            name: "sessionid".into(),
            value: "s".into(),
            http_only: None,
            same_site: None,
        }]
    }

    impl Rig {
        fn inner(&self) -> &Arc<Inner> {
            &self.service.inner
        }

        fn sign_in(&self) {
            let session = self.inner().reads.session.clone();
            assert!(session.write().unwrap().take(&session_jar()).unwrap());
        }

        /// The session goes, and the service hears of it (as Saved's sign-out hook tells it).
        fn sign_out(&self) {
            let session = self.inner().reads.session.clone();
            session.write().unwrap().clear().unwrap();
            self.service.reopen_signed_out();
        }

        /// A profile page the service opens for `key`, with the session's cookies.
        fn open(&self, key: &str) -> Arc<Page> {
            let inner = self.inner();
            inner.open(&mut inner.state(), key);
            self.pages.opened.lock().unwrap().last().unwrap().clone()
        }

        /// A tagged page the service opens for `key`, with the session's cookies.
        fn open_tagged(&self, key: &str) -> Arc<Tagged> {
            self.inner().open_tagged(key);
            self.pages.tagged.lock().unwrap().last().unwrap().clone()
        }

        /// Another backup is running: one that pages until stopped.
        async fn running(&self) {
            let target = BackupTarget::new("profile-1", BackupKind::Profile, "other", "dl");
            let again: Again = Arc::new(|| async { StartResult::Ok }.boxed());
            let started = self
                .backups
                .start(target, Arc::new(Endless), again, None)
                .await;
            assert!(started.is_ok());
        }

        /// The service's own tasks (the backups' ends seen) have run, and the closes they began are done.
        async fn settle(&self) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.service.pages_closed().await;
        }

        /// The running backup stops, and its end is seen.
        async fn stop(&self) {
            self.backups.stop().await;
            self.settle().await;
        }

        /// The screen shows `page` as `key`'s profile.
        fn show(&self, key: &str, page: &Arc<Page>) {
            let source: Arc<dyn ProfileSource> = page.clone();
            self.inner().state().current = Some(Current {
                key: key.into(),
                source,
                stale: false,
            });
        }

        /// The running backup kept `others` (the screen's page); then this one's backup kept a page of its own before
        /// the other's end was seen, so `others` is in `replaced`.
        fn kept_in_a_race(&self, others: &Arc<Page>) -> Arc<Page> {
            let inner = self.inner();
            inner.keep_until_settled(others.clone(), "sample.user".into());
            let ours = Arc::new(Page::default());
            inner.keep_until_settled(ours.clone(), "x".into());
            assert_eq!(inner.state().replaced.len(), 1);
            ours
        }
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(SystemClock::new());
        let pacer = Arc::new(InstagramPacer::new(clock.clone()));
        let ledgers = LedgerStore::new(dir.path().join("instagram-backups"));
        let backups = Backups::new(BackupsDeps {
            ledgers: Arc::new(ledgers.clone()),
            fetch: Arc::new(NoFetch),
            clock: clock.clone(),
            headers: Arc::new(Headers::new),
            held: Arc::new(|| false),
            on_backup: Arc::new(|_| {}),
        });
        let lane = InstagramLane::new(LaneDeps {
            clock,
            random: Arc::new(|| 0.5),
            held: Arc::new(|| false),
            settled: Arc::new({
                let backups = backups.clone();
                move || backups.settled().boxed()
            }),
        });
        let pages = Arc::new(Pages::default());
        let service = ProfileService::new(ProfileServiceDeps {
            session: Arc::new(std::sync::RwLock::new(InstagramSession::new(
                dir.path().join("instagram-session.bin"),
                Arc::new(NoStore),
            ))),
            pages: pages.clone(),
            by_account: Arc::new(|| true),
            pacer,
            backups: backups.clone(),
            index: ProfileIndex::new(dir.path().join("instagram-profiles.json"), ledgers),
            base_dir: Arc::new(|| PathBuf::from("dl")),
            now: Arc::new(|| 0),
            lane,
        });
        Rig {
            service,
            backups,
            pages,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn closes_a_page_another_backup_kept_only_once_that_backup_has_ended() {
        // another thread's backup started and kept its page after this one's start ended (this run was over at once)
        // and before this one kept its own: the other's page is still in use until the other ends
        let rig = rig();
        rig.running().await;
        let others = Arc::new(Page::default());
        let ours = rig.kept_in_a_race(&others);
        rig.settle().await;
        assert_eq!(others.closes(), 0);
        // once the other ends, its page goes, as does this one's
        rig.stop().await;
        assert_eq!((others.closes(), ours.closes()), (1, 1));
    }

    #[tokio::test]
    async fn keeps_a_racing_backups_page_the_screen_closes_until_that_backup_ends() {
        let rig = rig();
        rig.running().await;
        let others = Arc::new(Page::default());
        rig.show("sample.user", &others);
        let ours = rig.kept_in_a_race(&others);
        rig.service.close("sample.user");
        rig.settle().await;
        assert_eq!(others.closes(), 0);
        rig.stop().await;
        assert_eq!((others.closes(), ours.closes()), (1, 1));
    }

    #[tokio::test]
    async fn keeps_a_racing_backups_page_when_the_screen_opens_another_profile_until_that_backup_ends()
     {
        let rig = rig();
        rig.running().await;
        let others = Arc::new(Page::default());
        rig.show("sample.user", &others);
        let ours = rig.kept_in_a_race(&others);
        assert!(matches!(
            rig.service.load("other.user").await,
            ProfileResult::Profile { .. }
        ));
        rig.settle().await;
        assert_eq!(others.closes(), 0);
        rig.stop().await;
        assert_eq!((others.closes(), ours.closes()), (1, 1));
    }

    #[tokio::test]
    async fn keeps_a_racing_backups_page_whose_load_on_the_screen_failed_until_that_backup_ends() {
        let rig = rig();
        rig.running().await;
        let others = Arc::new(Page::default());
        rig.show("sample.user", &others);
        let ours = rig.kept_in_a_race(&others);
        others.fails.store(true, Ordering::SeqCst);
        assert!(matches!(
            rig.service.load("sample.user").await,
            ProfileResult::Failed { .. }
        ));
        rig.settle().await;
        assert_eq!(others.closes(), 0);
        rig.stop().await;
        assert_eq!((others.closes(), ours.closes()), (1, 1));
    }

    #[tokio::test]
    async fn closes_every_page_exactly_once_when_the_app_quits_mid_race() {
        let rig = rig();
        rig.running().await;
        let others = Arc::new(Page::default());
        rig.show("sample.user", &others);
        let ours = rig.kept_in_a_race(&others);
        rig.service.close_all();
        rig.settle().await;
        assert_eq!((others.closes(), ours.closes()), (1, 1));
        rig.stop().await;
        assert_eq!((others.closes(), ours.closes()), (1, 1));
    }

    /// P is kept, then Q (P into `replaced`), then P again: P is both the backup's page and a racing backup's.
    fn kept_three_times(rig: &Rig) -> (Arc<Page>, Arc<Page>) {
        let inner = rig.inner();
        let p = Arc::new(Page::default());
        let q = Arc::new(Page::default());
        inner.keep_until_settled(p.clone(), "p".into());
        inner.keep_until_settled(q.clone(), "q".into());
        inner.keep_until_settled(p.clone(), "p".into());
        (p, q)
    }

    #[tokio::test]
    async fn closes_a_page_kept_three_times_once_when_the_app_quits() {
        let rig = rig();
        rig.running().await;
        let (p, q) = kept_three_times(&rig);
        rig.service.close_all();
        rig.settle().await;
        assert_eq!((p.closes(), q.closes()), (1, 1));
        rig.stop().await;
        assert_eq!((p.closes(), q.closes()), (1, 1));
    }

    #[tokio::test]
    async fn closes_a_page_kept_three_times_once_when_the_backups_end() {
        let rig = rig();
        rig.running().await;
        let (p, q) = kept_three_times(&rig);
        rig.settle().await;
        assert_eq!((p.closes(), q.closes()), (0, 0));
        rig.stop().await;
        assert_eq!((p.closes(), q.closes()), (1, 1));
    }

    /// T is kept, then U, then T again, for tagged pages.
    fn tagged_three_times(rig: &Rig) -> (Arc<Tagged>, Arc<Tagged>) {
        let inner = rig.inner();
        let t = Arc::new(Tagged::default());
        let u = Arc::new(Tagged::default());
        inner.keep_tagged_until_settled(t.clone());
        inner.keep_tagged_until_settled(u.clone());
        inner.keep_tagged_until_settled(t.clone());
        (t, u)
    }

    fn tagged_closes(t: &Tagged, u: &Tagged) -> (usize, usize) {
        (
            t.closes.load(Ordering::SeqCst),
            u.closes.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn closes_a_tagged_page_kept_three_times_once_when_the_app_quits() {
        let rig = rig();
        rig.running().await;
        let (t, u) = tagged_three_times(&rig);
        rig.service.close_all();
        rig.settle().await;
        assert_eq!(tagged_closes(&t, &u), (1, 1));
        rig.stop().await;
        assert_eq!(tagged_closes(&t, &u), (1, 1));
    }

    #[tokio::test]
    async fn closes_a_tagged_page_kept_three_times_once_when_the_backups_end() {
        let rig = rig();
        rig.running().await;
        let (t, u) = tagged_three_times(&rig);
        rig.settle().await;
        assert_eq!(tagged_closes(&t, &u), (0, 0));
        rig.stop().await;
        assert_eq!(tagged_closes(&t, &u), (1, 1));
    }

    #[tokio::test]
    async fn lets_the_screen_open_afresh_a_racing_backups_page_seen_signed_out_once_signed_in() {
        // as a backup's end does with its page: the screen keeps it, and its next load opens it with the session
        let rig = rig();
        rig.running().await;
        let others = Arc::new(Page::default());
        others.limited.store(true, Ordering::SeqCst);
        rig.show("sample.user", &others);
        rig.kept_in_a_race(&others);
        rig.sign_in();
        rig.stop().await;
        assert_eq!(others.closes(), 0);
        assert!(
            rig.inner()
                .state()
                .current
                .as_ref()
                .is_some_and(|c| c.stale)
        );
    }

    #[tokio::test]
    async fn closes_a_tagged_page_another_backup_kept_only_once_that_backup_has_ended() {
        let rig = rig();
        rig.running().await;
        let inner = rig.inner();
        let others = Arc::new(Tagged::default());
        inner.keep_tagged_until_settled(others.clone());
        let ours = Arc::new(Tagged::default());
        inner.keep_tagged_until_settled(ours.clone());
        assert_eq!(inner.state().replaced_tagged.len(), 1);
        rig.settle().await;
        assert_eq!(others.closes.load(Ordering::SeqCst), 0);
        rig.stop().await;
        assert_eq!(others.closes.load(Ordering::SeqCst), 1);
        assert_eq!(ours.closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stops_a_backup_whose_tagged_page_was_opened_with_the_session_at_sign_out() {
        // a tagged backup started in the sign-out's gap (after its stop of the backups)
        let rig = rig();
        rig.sign_in();
        rig.running().await;
        let tagged = rig.open_tagged("someone");
        rig.inner().keep_tagged_until_settled(tagged.clone());
        rig.sign_out();
        assert!(!rig.backups.is_running());
        rig.settle().await;
        assert_eq!(tagged.closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stops_a_backup_that_kept_a_page_opened_with_the_session_after_the_sign_out() {
        // its start opened the page before the sign-out and kept it after: profile and tagged pages alike
        let rig = rig();
        rig.sign_in();
        let page = rig.open("someone");
        rig.sign_out();
        rig.running().await;
        rig.inner()
            .keep_until_settled(page.clone(), "someone".into());
        assert!(!rig.backups.is_running());
        rig.settle().await;
        assert_eq!(page.closes(), 1);

        rig.sign_in();
        let tagged = rig.open_tagged("someone");
        rig.sign_out();
        rig.running().await;
        rig.inner().keep_tagged_until_settled(tagged.clone());
        assert!(!rig.backups.is_running());
        rig.settle().await;
        assert_eq!(tagged.closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn never_reuses_a_page_opened_with_a_session_since_signed_out() {
        let rig = rig();
        rig.sign_in();
        let old: Arc<dyn ProfileSource> = rig.open("someone");
        rig.sign_out();
        // signed in again: the page still has the old session's cookies. It is the screen's and a backup's page
        // while a backup goes on (another start, say: only a race gets here)
        rig.sign_in();
        rig.running().await;
        let profile = old.profile().await.unwrap();
        {
            let inner = rig.inner();
            let mut state = inner.state();
            state.backup_source = Some(old.clone());
            state.backup_key = "someone".into();
            state.current = Some(Current {
                key: "someone".into(),
                source: old.clone(),
                stale: false,
            });
            state.profiles.insert("someone".into(), profile);
        }
        let Ok((_, for_backup)) = rig.inner().page_for("someone").await else {
            panic!("no page for the backup");
        };
        assert!(!same(&for_backup, &old));
        let for_screen = rig.inner().source_for("someone");
        assert!(!same(&for_screen, &old));
        assert_eq!(rig.pages.opened.lock().unwrap().len(), 3);
    }
}
