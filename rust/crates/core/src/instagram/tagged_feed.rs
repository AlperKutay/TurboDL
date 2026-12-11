//! The posts a profile is tagged in, page by page, from its signed-in Tagged tab (TS `tagged-feed.ts`).

use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures_util::FutureExt;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::backup::SourceError;
use super::driver::TaggedDriver;
use super::options::encode_uri_component;
use super::profile::ProfilePosts;
use super::profile_feed::{LOOK, on_sign_in_page, resend_paging, to_page};
use super::reading::{
    LoadError, LoadOnce, Report, after, failed_at_last, sleep, start_load, within,
};
use super::saved::{SavedError, SavedErrorKind, SavedPage};
use super::tagged::{tagged_answer, tagged_posts};

/// A profile's tagged posts as the service needs them (`TaggedFeed` over a hidden page, or a demo).
#[async_trait]
pub trait TaggedSource: Send + Sync {
    /// Loads `/<username>/tagged/` once; fails with a [`SavedError`] (boxed as it is): signedOut on the sign-in
    /// page, badAnswer when nothing readable came; or with the reason in words when no page could be opened (no
    /// browser, say).
    async fn load(&self) -> Result<(), SourceError>;
    /// No cursor: the posts the page loaded.
    async fn page(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SavedError>;
    fn close(&self);
}

#[derive(Clone)]
pub struct TaggedFeedOptions {
    /// ms between looks at the page
    pub poll: u64,
    /// ms the first load may take
    pub first_load: u64,
    /// ms a next page waits for the page to make its own paging request
    pub request_wait: u64,
    /// where the page is loaded from: Instagram, or a stand-in in end-to-end tests
    pub site: String,
    /// what the page held when nothing readable was on it, for a debug dump
    pub report: Option<Report>,
}

impl Default for TaggedFeedOptions {
    fn default() -> Self {
        Self {
            poll: 500,
            first_load: 15_000,
            request_wait: 6000,
            site: "https://www.instagram.com".into(),
            report: None,
        }
    }
}

struct Inner {
    driver: Arc<dyn TaggedDriver>,
    username: String,
    o: TaggedFeedOptions,
    first: Mutex<Option<ProfilePosts>>,
}

/// The posts a profile is tagged in, page by page, as its signed-in Tagged tab shows them: the first ones from the
/// loaded page, the rest by sending the page's own paging request again with the last cursor. There is no
/// signed-out view of the tab. Keeps nothing per caller.
pub struct TaggedFeed {
    inner: Arc<Inner>,
    loading: LoadOnce<Result<(), LoadError>>,
}

impl TaggedFeed {
    pub fn new(
        driver: Arc<dyn TaggedDriver>,
        username: impl Into<String>,
        o: TaggedFeedOptions,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                driver,
                username: username.into(),
                o,
                first: Mutex::new(None),
            }),
            loading: LoadOnce::default(),
        }
    }

    pub fn username(&self) -> &str {
        &self.inner.username
    }
}

#[async_trait]
impl TaggedSource for TaggedFeed {
    async fn load(&self) -> Result<(), SourceError> {
        let inner = self.inner.clone();
        self.loading
            .get(move || inner.read().boxed())
            .await
            .map_err(LoadError::into_source)
    }

    async fn page(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SavedError> {
        let Some(first) = self.inner.first().clone() else {
            return Err(SavedError::new(SavedErrorKind::BadAnswer));
        };
        let Some(cursor) = cursor else {
            return Ok(to_page(first));
        };
        let o = &self.inner.o;
        let answer =
            resend_paging(&*self.inner.driver, cursor, o.poll, o.request_wait, cancel).await?;
        Ok(to_page(tagged_answer(&answer.text, answer.status)?))
    }

    /// Closes the page. It may block a while (see `PageDriver::close`): never on the UI thread.
    fn close(&self) {
        self.inner.driver.close();
    }
}

impl Inner {
    fn first(&self) -> MutexGuard<'_, Option<ProfilePosts>> {
        self.first.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn read(self: Arc<Self>) -> Result<(), LoadError> {
        let o = &self.o;
        let driver = &self.driver;
        let url = format!(
            "{}/{}/tagged/",
            o.site,
            encode_uri_component(&self.username)
        );
        let deadline = after(o.first_load);
        let failed = start_load(driver.clone(), url.clone()).await;
        let mut documents: Vec<String> = Vec::new();
        let mut last_look = false;
        while !last_look {
            if let Some(message) = failed.get() {
                // no page ever opened: nothing to report
                return Err(LoadError::Failed(message.clone()));
            }
            last_look = Instant::now() >= deadline;
            if on_sign_in_page(&driver.final_url()) {
                return Err(SavedError::new(SavedErrorKind::SignedOut).into());
            }
            if let Some(seen) = within(driver.documents(), Some(after(LOOK)), None).await {
                documents = seen;
            }
            if let Some(posts) = tagged_posts(&documents, &driver.usertags_answers()) {
                *self.first() = Some(posts);
                driver.stop_collecting();
                return Ok(());
            }
            if !last_look {
                sleep(o.poll).await;
            }
        }
        // the page may have failed to open during the last look: nothing to report then
        if let Some(message) = failed_at_last(&failed).await {
            return Err(LoadError::Failed(message));
        }
        if let Some(report) = &o.report {
            report(&url, &documents);
        }
        Err(SavedError::new(SavedErrorKind::BadAnswer).into())
    }
}
