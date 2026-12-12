//! The pages the profile service reads through (TS `ProfileSource`, and the `openProfile`, `openTagged` and `find`
//! deps the controller gives it): a profile's page, its tagged page and the finder, over hidden browser pages or
//! stand-ins; and what closes those pages away from the runtime's threads.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::backup::SourceError;
use super::driver::{PageDriver, PageFactory, ProfileDriver, TaggedDriver};
use super::finder::{FindOutcome, FinderOptions, InstagramFinder, PageOpener};
use super::links::InstagramLink;
use super::posts_request::{posts_request, tagged_request};
use super::profile::{Highlight, InstagramProfile};
use super::profile_feed::{ProfileFeed, ProfileFeedOptions};
use super::saved::SavedPage;
use super::tagged_feed::{TaggedFeed, TaggedFeedOptions, TaggedSource};
use crate::model::BrowserCookie;

/// A profile's page as the service needs it (`ProfileFeed` over a hidden page, or a stand-in). `highlights`,
/// `limited` and `tray_cursor` are asked each time: a tray read on grows them.
#[async_trait]
pub trait ProfileSource: Send + Sync {
    /// Loads the page once; fails with a `SavedError` (boxed as it is), or with the reason in words when no page
    /// could be opened (no browser, say).
    async fn profile(&self) -> Result<InstagramProfile, SourceError>;
    fn highlights(&self) -> Vec<Highlight>;
    /// Seen as signed-out visitors see it: posts known by their covers.
    fn limited(&self) -> bool;
    /// The tray's next page when it has more (signed out).
    fn tray_cursor(&self) -> Option<String>;
    /// No cursor: the posts its page loaded.
    async fn page(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError>;
    /// The tray's next page; `None` when there is none.
    async fn more_highlights(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError>;
    /// May block a while (a browser page's teardown): never on a runtime's or the UI's thread.
    fn close(&self);
}

#[async_trait]
impl ProfileSource for ProfileFeed {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        ProfileFeed::profile(self).await
    }

    fn highlights(&self) -> Vec<Highlight> {
        ProfileFeed::highlights(self)
    }

    fn limited(&self) -> bool {
        ProfileFeed::limited(self)
    }

    fn tray_cursor(&self) -> Option<String> {
        ProfileFeed::tray_cursor(self)
    }

    async fn page(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        ProfileFeed::page(self, cursor, cancel).await
    }

    async fn more_highlights(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        ProfileFeed::more_highlights(self, cancel).await
    }

    fn close(&self) {
        ProfileFeed::close(self);
    }
}

/// What the profile service opens and reads Instagram's pages with (the TS controller's `openProfile`, `openTagged`
/// and `find`).
#[async_trait]
pub trait ProfilePages: Send + Sync {
    /// A profile's page, read with `cookies` (none: as signed-out visitors see it).
    fn open(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource>;
    /// A profile's tagged page, read with the session (there is none signed out).
    fn open_tagged(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource>;
    /// A post's or a highlight's items from its own page.
    async fn find(
        &self,
        link: &InstagramLink,
        cookies: Vec<BrowserCookie>,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome;
}

/// The app's pages: profile and tagged feeds over hidden browser pages, and the finder, each page opened with the
/// cookies it is read with (TS `index.ts`).
pub struct FeedPages {
    pub pages: Arc<dyn PageFactory>,
    /// Its `signed_in` is set from the cookies of each page.
    pub profile: ProfileFeedOptions,
    pub tagged: TaggedFeedOptions,
    /// Its `signed_in` is set from the cookies of each look.
    pub finder: FinderOptions,
}

/// Whether `cookies` hold a session.
fn has_session(cookies: &[BrowserCookie]) -> bool {
    cookies
        .iter()
        .any(|c| c.name == "sessionid" && !c.value.is_empty())
}

#[async_trait]
impl ProfilePages for FeedPages {
    fn open(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        let o = ProfileFeedOptions {
            signed_in: has_session(&cookies),
            ..self.profile.clone()
        };
        let driver: Arc<dyn ProfileDriver> = Arc::from(self.pages.open(&cookies, posts_request));
        Arc::new(ProfileFeed::new(driver, username, o))
    }

    fn open_tagged(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource> {
        let driver: Arc<dyn ProfileDriver> = Arc::from(self.pages.open(&cookies, tagged_request));
        Arc::new(TaggedFeed::new(
            driver as Arc<dyn TaggedDriver>,
            username,
            self.tagged.clone(),
        ))
    }

    async fn find(
        &self,
        link: &InstagramLink,
        cookies: Vec<BrowserCookie>,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        let o = FinderOptions {
            signed_in: has_session(&cookies),
            ..self.finder.clone()
        };
        let pages = self.pages.clone();
        let page: PageOpener = Arc::new(move || {
            let driver: Arc<dyn ProfileDriver> = Arc::from(pages.open(&cookies, posts_request));
            driver as Arc<dyn PageDriver>
        });
        InstagramFinder::new(page, o).find(link, cancel).await
    }
}

/// Closes pages on the blocking threads (a browser page's close may block a while), counting those under way.
pub(crate) struct PageCloser {
    under_way: watch::Sender<usize>,
}

impl Default for PageCloser {
    fn default() -> Self {
        Self {
            under_way: watch::Sender::new(0),
        }
    }
}

/// Counts a close as done however it ends (a page whose close panics too).
struct Done(watch::Sender<usize>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

impl PageCloser {
    /// Starts `close` on a blocking thread (a thread of its own outside a runtime); the future ends with it, and
    /// dropping the future leaves it going.
    pub(crate) fn close(&self, close: impl FnOnce() + Send + 'static) -> BoxFuture<'static, ()> {
        self.under_way.send_modify(|n| *n += 1);
        let done = Done(self.under_way.clone());
        let run = move || {
            let _done = done;
            close();
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let closing = runtime.spawn_blocking(run);
                async move {
                    let _ = closing.await;
                }
                .boxed()
            }
            Err(_) => {
                let (closed, ended) = tokio::sync::oneshot::channel::<()>();
                std::thread::spawn(move || {
                    run();
                    let _ = closed.send(());
                });
                async move {
                    let _ = ended.await;
                }
                .boxed()
            }
        }
    }

    pub(crate) fn close_profile(&self, source: Arc<dyn ProfileSource>) -> BoxFuture<'static, ()> {
        self.close(move || source.close())
    }

    pub(crate) fn close_tagged(&self, source: Arc<dyn TaggedSource>) -> BoxFuture<'static, ()> {
        self.close(move || source.close())
    }

    /// Resolves once no close is under way.
    pub(crate) fn all_closed(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut count = self.under_way.subscribe();
        async move {
            let _ = count.wait_for(|n| *n == 0).await;
        }
    }
}

/// Runs its closure when dropped, unless disarmed: what a dropped future (the TS has none) leaves to be done, as a
/// page to close.
pub(crate) struct OnDrop(Option<Box<dyn FnOnce() + Send>>);

impl OnDrop {
    pub(crate) fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(f)))
    }

    pub(crate) fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for OnDrop {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

/// Whether two handles are the same page (TS `===`).
pub(crate) fn same<T: ?Sized>(a: &Arc<T>, b: &Arc<T>) -> bool {
    Arc::ptr_eq(a, b)
}
