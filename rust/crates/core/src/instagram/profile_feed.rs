//! A profile page read page by page, signed in or as signed-out visitors see it (TS `profile-feed.ts`).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::backup::SourceError;
use super::driver::{Answer, CANCELLED, ProfileDriver, TaggedDriver};
use super::js_json::{object, string};
use super::json::Json;
use super::media::is_sign_in_path;
use super::options::encode_uri_component;
use super::profile::{
    Highlight, InstagramProfile, ProfilePosts, SIGNED_OUT_POSTS_QUERY, SIGNED_OUT_TRAY_QUERY,
    highlights_tray, profile_in, profile_posts, profile_posts_answer, signed_out_posts_answer,
    signed_out_profile, signed_out_profile_view, signed_out_tray_answer,
};
use super::reading::{LoadOnce, after, is_cancelled, sleep, start_load, within};
use super::saved::{SavedError, SavedErrorKind, SavedPage};
use super::signed_out::{OperationIds, STALE_SIGNED_OUT, STALE_SIGNED_OUT_TRAY, operation_ids};

/// ms one look at the page may take
pub const LOOK: u64 = 3000;

/// posts per signed-out page, as Instagram's own page asks for them
const SIGNED_OUT_PAGE: f64 = 12.0;

/// A look through a page's scripts again, shared by everyone waiting for it.
type Rescan = Shared<BoxFuture<'static, ()>>;

/// What every profile feed of a run shares for Instagram's signed-out queries (TS: the `operationIds` singleton and
/// `rescanning`): the queries' ids the pages noted, and the look through a page's scripts again that is under way,
/// whichever feed began it. The app looks once per run, so another profile's feed that meets a stale id meanwhile
/// waits for that look instead of giving up.
///
/// The app has one, process-wide ([`signed_out_state`], over [`operation_ids`]); it is passed to each feed in
/// [`ProfileFeedOptions`] (the default) so tests, which run side by side in one process, can each bring their own.
/// A feed and the pages it reads must use the same ids.
pub struct SignedOutState {
    pub ids: &'static OperationIds,
    rescanning: Mutex<Option<Rescan>>,
}

impl SignedOutState {
    pub fn new(ids: &'static OperationIds) -> Self {
        Self {
            ids,
            rescanning: Mutex::new(None),
        }
    }

    fn slot(&self) -> MutexGuard<'_, Option<Rescan>> {
        self.rescanning.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The look under way, or one through `driver`'s scripts begun now. It runs on its own task to its end, also
    /// when every read waiting for it is called off; once it ends, the next stale id begins another. Whoever saw it
    /// end calls [`Self::done`].
    fn rescan(&'static self, driver: Arc<dyn ProfileDriver>) -> Rescan {
        let mut slot = self.slot();
        if let Some(running) = slot.as_ref() {
            return running.clone();
        }
        let look = tokio::spawn(async move {
            // made as the task starts, so a task dropped unstarted (the runtime going away) clears nothing
            let _done = Cleared(self);
            driver.rescan_scripts().await;
        });
        let running = async move {
            // a look that failed counts as done
            let _ = look.await;
        }
        .boxed()
        .shared();
        *slot = Some(running.clone());
        running
    }
}

impl SignedOutState {
    /// `look` has ended: it is no longer the one under way. The look's task clears it itself as it ends; this
    /// covers a task that never ran (dropped with its runtime), whose look would otherwise stay "under way".
    fn done(&self, look: &Rescan) {
        let mut slot = self.slot();
        if slot.as_ref().is_some_and(|running| running.ptr_eq(look)) {
            *slot = None;
        }
    }
}

/// Clears the look under way when its task ends (TS `finally`), however it ends.
struct Cleared(&'static SignedOutState);

impl Drop for Cleared {
    fn drop(&mut self) {
        *self.0.slot() = None;
    }
}

/// The app's one signed-out state, over the app's one id store.
pub fn signed_out_state() -> &'static SignedOutState {
    static STATE: OnceLock<SignedOutState> = OnceLock::new();
    STATE.get_or_init(|| SignedOutState::new(operation_ids()))
}

#[derive(Clone)]
pub struct ProfileFeedOptions {
    /// ms between looks at the page
    pub poll: u64,
    /// ms the first load may take
    pub first_load: u64,
    /// ms more the first load waits for the highlights tray once the profile and posts are in
    pub tray_wait: u64,
    /// ms a next page waits for the page to make its own posts request
    pub request_wait: u64,
    /// ms more a signed-out first load waits for the posts query's id, when the profile has more posts
    pub op_wait: u64,
    /// where the page is loaded from: Instagram, or a stand-in in end-to-end tests
    pub site: String,
    /// the page was loaded with a session: its signed-out view counts only when the signed-in one never comes
    pub signed_in: bool,
    /// the signed-out queries' ids and the shared look through the scripts: the app's one unless a test brings its
    /// own
    pub signed_out: &'static SignedOutState,
}

impl Default for ProfileFeedOptions {
    fn default() -> Self {
        Self {
            poll: 500,
            first_load: 15_000,
            tray_wait: 2000,
            request_wait: 6000,
            op_wait: 3000,
            site: "https://www.instagram.com".into(),
            signed_in: false,
            signed_out: signed_out_state(),
        }
    }
}

#[derive(Default)]
struct FeedState {
    first: Option<ProfilePosts>,
    /// the profile's number, for the signed-out tray query
    profile_id: Option<String>,
    highlights: Vec<Highlight>,
    limited: bool,
    tray_cursor: Option<String>,
}

struct Inner {
    driver: Arc<dyn ProfileDriver>,
    username: String,
    o: ProfileFeedOptions,
    state: Mutex<FeedState>,
    /// the page's scripts fetched again for a stale query id: once for this feed, shared by every read that meets
    /// one
    rescan: Mutex<Option<Rescan>>,
}

/// A profile's posts, page by page: the first ones from its loaded page, the rest by sending the page's own posts
/// request again with the last cursor (Instagram answers REST requests for profiles as spam), or signed out
/// Instagram's own signed-out query. Keeps nothing per caller, so the grid and a backup page through it alike.
pub struct ProfileFeed {
    inner: Arc<Inner>,
    loading: LoadOnce<Result<InstagramProfile, LoadError>>,
}

/// Why a first load failed: Instagram's answer (signed out, nothing readable), or no page at all (no browser, say),
/// with the reason for the user. Cloned for every caller of a shared load; given out as a [`SourceError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoadError {
    Saved(SavedError),
    Failed(String),
}

impl LoadError {
    /// A `SavedError` boxed as it is (so `failed_page`/`push_back` find it), a reason as its text.
    pub(crate) fn into_source(self) -> SourceError {
        match self {
            Self::Saved(e) => Box::new(e),
            Self::Failed(message) => message.into(),
        }
    }
}

impl From<SavedError> for LoadError {
    fn from(e: SavedError) -> Self {
        Self::Saved(e)
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Saved(e) => e.fmt(f),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl ProfileFeed {
    pub fn new(
        driver: Arc<dyn ProfileDriver>,
        username: impl Into<String>,
        o: ProfileFeedOptions,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                driver,
                username: username.into(),
                o,
                state: Mutex::new(FeedState::default()),
                rescan: Mutex::new(None),
            }),
            loading: LoadOnce::default(),
        }
    }

    pub fn username(&self) -> &str {
        &self.inner.username
    }

    /// The profile's highlights, once it is loaded; empty when it has none or the page didn't send them in time.
    pub fn highlights(&self) -> Vec<Highlight> {
        self.inner.state().highlights.clone()
    }

    /// Seen as signed-out visitors see it: its posts by their covers, the next pages through the signed-out query.
    pub fn limited(&self) -> bool {
        self.inner.state().limited
    }

    /// The tray's next page when it has more (signed out).
    pub fn tray_cursor(&self) -> Option<String> {
        self.inner.state().tray_cursor.clone()
    }

    /// Loads the profile page once and waits for the profile and its first posts. Everyone asking meanwhile gets
    /// the same outcome; a failed load may be tried again. Fails with a [`SavedError`] (boxed as it is: signed
    /// out, nothing readable), or with the reason in words when no page could be opened (no browser, say).
    pub async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        let inner = self.inner.clone();
        self.loading
            .get(move || inner.load().boxed())
            .await
            .map_err(LoadError::into_source)
    }

    /// No cursor: the posts the page loaded; otherwise the page after it. Fails with a [`SavedError`] (boxed as
    /// it is) when Instagram pushes back or answers nothing readable, otherwise with the reason in words
    /// (`STALE_SIGNED_OUT`, the signed-out query's own failure, "Cancelled.").
    pub async fn page(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        let (first, limited) = {
            let s = self.inner.state();
            (s.first.clone(), s.limited)
        };
        let Some(first) = first else {
            return Err(bad_answer().into());
        };
        let Some(cursor) = cursor else {
            return Ok(to_page(first));
        };
        if limited {
            let variables = object([
                ("after", string(cursor)),
                ("first", Json::Number(SIGNED_OUT_PAGE)),
                ("username", string(&self.inner.username)),
                (
                    "__relay_internal__pv__PolarisSEOIsCrawlerrelayprovider",
                    Json::Bool(false),
                ),
            ]);
            let posts = self
                .inner
                .signed_out(
                    SIGNED_OUT_POSTS_QUERY,
                    &variables,
                    signed_out_posts_answer,
                    STALE_SIGNED_OUT,
                    cancel,
                )
                .await?;
            return Ok(to_page(posts));
        }
        let o = &self.inner.o;
        let driver: &dyn TaggedDriver = &*self.inner.driver;
        let answer = resend_paging(driver, cursor, o.poll, o.request_wait, cancel).await?;
        Ok(to_page(profile_posts_answer(&answer.text, answer.status)?))
    }

    /// The tray's next page, seen signed out (Instagram's signed-out tray query); `None` when there is none, and
    /// always signed in. Fails as a signed-out page of posts does.
    pub async fn more_highlights(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        let (after, id) = {
            let s = self.inner.state();
            match (s.limited, &s.tray_cursor, &s.profile_id) {
                (true, Some(after), Some(id)) => (after.clone(), id.clone()),
                _ => return Ok(None),
            }
        };
        let variables = object([
            ("after", string(&after)),
            ("first", Json::Number(SIGNED_OUT_PAGE)),
            ("id", string(&id)),
        ]);
        let tray = self
            .inner
            .signed_out(
                SIGNED_OUT_TRAY_QUERY,
                &variables,
                signed_out_tray_answer,
                STALE_SIGNED_OUT_TRAY,
                cancel,
            )
            .await?;
        let mut s = self.inner.state();
        s.tray_cursor = if tray.has_next {
            tray.cursor.filter(|c| !c.is_empty())
        } else {
            None
        };
        // the tray read so far stays on the feed: a profile opened again keeps all of it
        s.highlights.extend(tray.highlights.iter().cloned());
        Ok(Some(tray.highlights))
    }

    /// Closes the page. It may block a while (see `PageDriver::close`): never on the UI thread.
    pub fn close(&self) {
        self.inner.driver.close();
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, FeedState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn load(self: Arc<Self>) -> Result<InstagramProfile, LoadError> {
        let o = &self.o;
        let driver = &self.driver;
        let deadline = after(o.first_load);
        let failed = start_load(
            driver.clone(),
            format!("{}/{}/", o.site, encode_uri_component(&self.username)),
        )
        .await;
        let mut last_look = false;
        while !last_look {
            last_look = Instant::now() >= deadline;
            if let Some(message) = failed.get() {
                return Err(LoadError::Failed(message.clone()));
            }
            if on_sign_in_page(&driver.final_url()) {
                return Err(SavedError::new(SavedErrorKind::SignedOut).into());
            }
            let mut documents = within(driver.documents(), Some(after(LOOK)), None)
                .await
                .unwrap_or_default();
            let profile = profile_in(&documents, &self.username);
            let posts = profile_posts(&documents);
            // posts carry their owner without the count and may come before the profile does; only the last look
            // settles for that
            if let (Some(profile), Some(posts)) = (&profile, posts)
                && (profile.post_count.is_some() || last_look)
            {
                let mut tray = highlights_tray(&documents);
                let tray_deadline = after(o.tray_wait);
                while tray.is_none() && Instant::now() < tray_deadline {
                    sleep(o.poll).await;
                    if let Some(seen) = within(driver.documents(), Some(after(LOOK)), None).await {
                        documents = seen;
                    }
                    tray = highlights_tray(&documents);
                }
                {
                    let mut s = self.state();
                    s.first = Some(profile_posts(&documents).unwrap_or(posts));
                    s.highlights = tray.unwrap_or_default();
                }
                driver.stop_collecting();
                return Ok(profile.clone());
            }
            // a public profile as signed-out visitors see it (with a session: only when the signed-in view never
            // came), once its posts' piece is in too (a private profile has none)
            if let Some(open) = signed_out_profile(&documents, &self.username)
                && (!o.signed_in || last_look)
                && (open.timeline || open.profile.is_private || last_look)
            {
                let cursor = open.cursor.filter(|c| !c.is_empty());
                let tray_cursor = open
                    .tray_cursor
                    .filter(|c| open.tray_has_next && !c.is_empty());
                // the queries' ids come in the scripts the page is still loading; the next pages of posts and of
                // the tray need them
                let mut needed = Vec::new();
                if open.has_next && cursor.is_some() {
                    needed.push(SIGNED_OUT_POSTS_QUERY);
                }
                if tray_cursor.is_some() {
                    needed.push(SIGNED_OUT_TRAY_QUERY);
                }
                {
                    let mut s = self.state();
                    s.first = Some(ProfilePosts {
                        posts: open.posts,
                        cursor,
                        has_next: open.has_next,
                    });
                    s.highlights = open.highlights;
                    if tray_cursor.is_some() {
                        s.tray_cursor = tray_cursor;
                    }
                    s.profile_id = Some(open.profile.id.clone());
                    s.limited = true;
                }
                let ids = o.signed_out.ids;
                let op_deadline = after(o.op_wait);
                while needed.iter().any(|name| ids.get(name).is_none())
                    && Instant::now() < op_deadline
                {
                    sleep(o.poll).await;
                }
                driver.stop_collecting();
                return Ok(open.profile);
            }
            if signed_out_profile_view(&documents, &self.username) {
                return Err(SavedError::new(SavedErrorKind::SignedOut).into());
            }
            if !last_look {
                sleep(o.poll).await;
            }
        }
        Err(bad_answer().into())
    }

    /// One of Instagram's signed-out queries, its answer read by `read`. An unknown id, or an answer without what
    /// was asked for (`read` fails with badAnswer: a stale id), is tried once more: at once with a newer id another
    /// page noted meanwhile, otherwise after the feed's one look through the page's scripts again (a read that
    /// meets a stale id while a look runs, this feed's or another's, waits for it). Still nothing: fails with
    /// `stale`. Anything else (Instagram's push-back, no answer at all) fails as it is and keeps the id. Called
    /// off: "Cancelled.".
    async fn signed_out<T>(
        &self,
        name: &str,
        variables: &Json,
        read: fn(&str, u16) -> Result<T, SavedError>,
        stale: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<T, SourceError> {
        let ids = self.o.signed_out.ids;
        let mut retried = false;
        loop {
            if is_cancelled(cancel) {
                return Err(CANCELLED.into());
            }
            // the id the page sends with: it takes the one known as the call starts
            let doc_id = ids.get(name);
            let answer = self
                .driver
                .signed_out_query(name, variables, cancel)
                .await?;
            if let Some(answer) = answer {
                match read(&answer.text, answer.status) {
                    Ok(found) => return Ok(found),
                    Err(e) if e.kind != SavedErrorKind::BadAnswer => return Err(e.into()),
                    Err(_) => {}
                }
                if let Some(doc_id) = &doc_id {
                    ids.forget(name, Some(doc_id));
                }
            }
            if retried {
                return Err(stale.into());
            }
            retried = true;
            if ids.get(name).is_none() {
                let rescan = {
                    let mut mine = self.rescan.lock().unwrap_or_else(|e| e.into_inner());
                    mine.get_or_insert_with(|| self.o.signed_out.rescan(self.driver.clone()))
                        .clone()
                };
                if within(rescan.clone(), None, cancel).await.is_some() {
                    self.o.signed_out.done(&rescan);
                }
            }
        }
    }
}

fn bad_answer() -> SavedError {
    SavedError::new(SavedErrorKind::BadAnswer)
}

/// The page's own paging request sent again from after `cursor`. The page makes that request only once it is
/// scrolled: until it has, the page is scrolled to its end once and asked again every `poll` ms for up to
/// `request_wait` ms (or until `cancel` fires). Fails with badAnswer when the page never makes one.
pub async fn resend_paging(
    driver: &dyn TaggedDriver,
    cursor: &str,
    poll: u64,
    request_wait: u64,
    cancel: Option<&CancellationToken>,
) -> Result<Answer, SavedError> {
    let mut answer = driver.resend(cursor).await?;
    if answer.is_none() {
        driver.scroll_to_end().await;
        let deadline = after(request_wait);
        while answer.is_none() && Instant::now() < deadline && !is_cancelled(cancel) {
            sleep(poll).await;
            answer = driver.resend(cursor).await?;
        }
    }
    answer.ok_or_else(bad_answer)
}

pub fn to_page(posts: ProfilePosts) -> SavedPage {
    let next = if posts.has_next {
        posts.cursor.filter(|c| !c.is_empty())
    } else {
        None
    };
    SavedPage {
        posts: posts.posts,
        next,
    }
}

/// Instagram sent the page to sign-in, or to a check.
pub fn on_sign_in_page(address: &str) -> bool {
    Url::parse(address).is_ok_and(|u| is_sign_in_path(u.path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state of its own, as in the integration tests.
    fn own_state() -> &'static SignedOutState {
        let ids: &'static OperationIds = Box::leak(Box::new(OperationIds::new()));
        Box::leak(Box::new(SignedOutState::new(ids)))
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn a_look_whose_task_never_ran_doesnt_hold_the_slot() {
        use super::super::fake_page::{FakePage, FakeScript};
        const LOGGED_OUT: &str = include_str!(
            "../../../../../packages/shared/src/instagram/fixtures/instagram-profile-loggedout.json"
        );
        const STALE: &str = r#"{"errors":[{"message":"A server error missing_required_variable_value occured."}],"data":null}"#;
        let state = own_state();
        let defines = format!(
            "__d(\"{SIGNED_OUT_POSTS_QUERY}_instagramRelayOperation\",[],(function(t,n,r,o,a,i){{a.exports=\"111\"}}),null);"
        );
        // a profile seen signed out whose query id is always stale
        let stale_page = || {
            FakePage::new(FakeScript {
                steps: vec![serde_json::from_str(LOGGED_OUT).unwrap()],
                queries: vec![Ok(Some(Answer {
                    status: 200,
                    text: STALE.into(),
                }))],
                ..FakeScript::default()
            })
        };
        let feed = |page: &FakePage| {
            ProfileFeed::new(
                Arc::new(page.clone()),
                "sample.user",
                ProfileFeedOptions {
                    poll: 5,
                    op_wait: 10,
                    signed_out: state,
                    ..ProfileFeedOptions::default()
                },
            )
        };
        // the runtime goes away before the look's task ever runs
        let never = FakePage::new(FakeScript::default());
        runtime().block_on(async {
            // nobody waits for it here: the look is left to its task, which never runs
            drop(state.rescan(Arc::new(never.clone())));
        });
        runtime().block_on(async {
            // the first feed to meet a stale id waits for that look (over at once) and sees it end
            let a = stale_page();
            let fa = feed(&a);
            fa.profile().await.unwrap();
            state.ids.note(&defines);
            let err = fa.page(Some("c1"), None).await.unwrap_err();
            assert_eq!(err.to_string(), STALE_SIGNED_OUT);
            assert_eq!(a.record().rescans, 0);
            // so the next one looks for itself
            let b = stale_page();
            let fb = feed(&b);
            fb.profile().await.unwrap();
            state.ids.note(&defines);
            let err = fb.page(Some("c1"), None).await.unwrap_err();
            assert_eq!(err.to_string(), STALE_SIGNED_OUT);
            assert_eq!(b.record().rescans, 1);
        });
        assert_eq!(never.record().rescans, 0);
        assert!(state.slot().is_none());
    }

    #[test]
    fn a_page_goes_on_only_with_more_and_a_cursor() {
        let posts = |cursor: Option<&str>, has_next| ProfilePosts {
            posts: Vec::new(),
            cursor: cursor.map(String::from),
            has_next,
        };
        assert_eq!(to_page(posts(Some("c"), true)).next.as_deref(), Some("c"));
        assert_eq!(to_page(posts(Some("c"), false)).next, None);
        assert_eq!(to_page(posts(Some(""), true)).next, None);
        assert_eq!(to_page(posts(None, true)).next, None);
    }

    #[test]
    fn knows_instagrams_sign_in_and_check_pages() {
        assert!(on_sign_in_page(
            "https://www.instagram.com/accounts/login/?next=x"
        ));
        assert!(on_sign_in_page("https://www.instagram.com/challenge/1/"));
        assert!(!on_sign_in_page("https://www.instagram.com/someone/"));
        assert!(!on_sign_in_page("about:blank"));
        assert!(!on_sign_in_page(""));
    }
}
