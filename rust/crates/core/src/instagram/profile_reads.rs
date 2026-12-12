//! How the profile service reads Instagram's pages (TS `profile-service.ts` `paged`, `paced`, `walled`, `readPost`,
//! `readHighlight`, `readTrayPage`, `readDetails`, and the controller's `findPost`/`findHighlight`/`findPostDetails`):
//! in the account's pace, Instagram's slow-down holding everything, signed-out reads in the jobs' read slot.
//!
//! Kept apart from the service's own state so what a backup holds on to (its page source, its post reader) holds no
//! service and no backup slot.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::backup::SourceError;
use super::driver::{CANCELLED, NO_BROWSER};
use super::finder::FindOutcome;
use super::lane::InstagramLane;
use super::links::InstagramLink;
use super::media::{InstagramItem, PostDetails};
use super::pacer::InstagramPacer;
use super::page_close::PageCloser;
use super::profile::Highlight;
use super::profile_pages::{ProfilePages, ProfileSource};
use super::saved::{SavedError, SavedErrorKind, SavedPage, SavedPost};
use super::saved_service::SharedSession;
use super::tagged_feed::TaggedSource;
use crate::model::BrowserCookie;

/// What a post's own page showed: its items (and details), only to signed-in visitors, or nothing.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PostPage<T> {
    Shown(T),
    SignInOnly,
    Nothing,
}

/// A page of posts, as the grid, a backup and a list page through it.
#[async_trait]
pub(crate) trait Listing: Send + Sync {
    async fn list(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError>;
}

#[async_trait]
impl Listing for dyn ProfileSource {
    async fn list(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        self.page(cursor, cancel).await
    }
}

#[async_trait]
impl Listing for dyn TaggedSource {
    async fn list(
        &self,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        Ok(self.page(cursor, cancel).await?)
    }
}

/// No page can be opened at all: no browser is installed ([`NO_BROWSER`]). Unlike a page that showed nothing, failed
/// to open once or couldn't be read, it ends what asked for the page (a backup, a list, picks), saying why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageNotOpened(pub String);

impl fmt::Display for PageNotOpened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PageNotOpened {}

/// The kind of a `SavedError` the error is itself (the TS `instanceof SavedError`).
pub(crate) fn kind_of(err: &SourceError) -> Option<SavedErrorKind> {
    err.downcast_ref::<SavedError>().map(|e| e.kind)
}

pub(crate) fn saved_error(kind: SavedErrorKind) -> SourceError {
    Box::new(SavedError::new(kind))
}

/// "Cancelled.", as a read called off fails.
pub(crate) fn cancelled() -> SourceError {
    CANCELLED.into()
}

fn is_cancelled(cancel: Option<&CancellationToken>) -> bool {
    cancel.is_some_and(CancellationToken::is_cancelled)
}

/// Everything a read of Instagram's pages takes: the session, the pages, the account's pace and the jobs' read slot.
pub(crate) struct Reads {
    pub(crate) session: SharedSession,
    pub(crate) pages: Arc<dyn ProfilePages>,
    pub(crate) pacer: Arc<InstagramPacer>,
    pub(crate) lane: InstagramLane,
    pub(crate) closer: Arc<PageCloser>,
}

impl Reads {
    pub(crate) fn signed_in(&self) -> bool {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .signed_in()
    }

    pub(crate) fn cookies(&self) -> Vec<BrowserCookie> {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cookies()
    }

    /// Without a session, a page that asks to sign in is Instagram's login wall for this computer: a slow-down.
    pub(crate) async fn walled<T>(
        &self,
        request: impl Future<Output = Result<T, SourceError>>,
    ) -> Result<T, SourceError> {
        match request.await {
            Err(err) if kind_of(&err) == Some(SavedErrorKind::SignedOut) && !self.signed_in() => {
                Err(saved_error(SavedErrorKind::RateLimited))
            }
            other => other,
        }
    }

    /// `request` after the hold check and the account's pace; its slow-down holds the account.
    async fn after_pace<T, Fut>(
        &self,
        request: impl FnOnce() -> Fut,
        cancel: Option<&CancellationToken>,
    ) -> Result<T, SourceError>
    where
        Fut: Future<Output = Result<T, SourceError>>,
    {
        let pacer = &self.pacer;
        if pacer.held() {
            return Err(saved_error(SavedErrorKind::RateLimited));
        }
        pacer.pace(cancel).await;
        if pacer.held() {
            return Err(saved_error(SavedErrorKind::RateLimited));
        }
        if is_cancelled(cancel) {
            return Err(cancelled());
        }
        pacer.ask(request()).await
    }

    /// `read` in the jobs' read slot; "Cancelled." when `cancel` fires before the slot is its.
    pub(crate) async fn slotted<T, Fut>(
        &self,
        read: impl FnOnce() -> Fut,
        cancel: Option<&CancellationToken>,
    ) -> Result<T, SourceError>
    where
        Fut: Future<Output = Result<T, SourceError>>,
    {
        match self.lane.read(cancel, read).await {
            Ok(read) => read,
            Err(called_off) => Err(Box::new(called_off)),
        }
    }

    /// `request` after the hold check and the account's pace; signed out (or `slotted`) in the read slot.
    pub(crate) async fn paced<T, Fut>(
        &self,
        request: impl FnOnce() -> Fut,
        cancel: Option<&CancellationToken>,
        slotted: bool,
    ) -> Result<T, SourceError>
    where
        Fut: Future<Output = Result<T, SourceError>>,
    {
        if slotted || !self.signed_in() {
            self.slotted(|| self.after_pace(request, cancel), cancel)
                .await
        } else {
            self.after_pace(request, cancel).await
        }
    }

    /// The first page from what the page loaded; next pages are requests Instagram sees, in the account's pace.
    pub(crate) async fn paged<L: Listing + ?Sized>(
        &self,
        source: &L,
        cursor: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        let Some(cursor) = cursor else {
            return source.list(None, cancel).await;
        };
        self.after_pace(|| self.walled(source.list(Some(cursor), cancel)), cancel)
            .await
    }

    /// A post known only by its cover, read from its own page in the shared read slot and the account's pace: with
    /// its items, as shown only to signed-in visitors (`sign_in_only`), or with none. Fails with
    /// `SavedError(rateLimited)` while Instagram's slow-down holds, and when its page lands on the login wall (the
    /// hold starts then).
    pub(crate) async fn read_post(
        &self,
        post: SavedPost,
        cancel: Option<&CancellationToken>,
    ) -> Result<SavedPost, SourceError> {
        // as the TS `!code`: an empty code is none
        let Some(code) = post.code.clone().filter(|code| !code.is_empty()) else {
            return Ok(SavedPost {
                items: Vec::new(),
                ..post
            });
        };
        let found = self
            .slotted(
                || self.after_pace(|| self.find_post(&code, cancel), cancel),
                cancel,
            )
            .await?;
        Ok(match found {
            PostPage::SignInOnly => SavedPost {
                sign_in_only: Some(true),
                ..post
            },
            PostPage::Shown(items) if !items.is_empty() => SavedPost {
                items,
                unread: Some(false),
                ..post
            },
            _ => SavedPost {
                items: Vec::new(),
                ..post
            },
        })
    }

    /// One highlight's stories from its own page, in the account's pace; signed out also in the shared read slot.
    /// Fails with `SavedError(rateLimited)` while Instagram's slow-down holds, and when a signed-out page lands on
    /// the login wall.
    pub(crate) async fn read_highlight(
        &self,
        id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<InstagramItem>>, SourceError> {
        self.paced(|| self.find_highlight(id, cancel), cancel, false)
            .await
    }

    /// The tray's next page (signed out), in the read slot and the account's pace; `None` when there is none.
    pub(crate) async fn read_tray_page(
        &self,
        source: &dyn ProfileSource,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        self.paced(|| self.walled(source.more_highlights(cancel)), cancel, true)
            .await
    }

    /// A post's page with its details, in the shared read slot and the account's pace.
    pub(crate) async fn read_details(
        &self,
        code: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<PostPage<(Vec<InstagramItem>, PostDetails)>, SourceError> {
        self.paced(|| self.find_post_details(code, cancel), cancel, true)
            .await
    }

    /// A link's page through the finder: a sign-in landing is the login wall without a session (a slow-down) and
    /// the session's end with one. With no browser installed it fails with the reason ([`PageNotOpened`]); a page
    /// that failed to open otherwise showed nothing.
    async fn find(
        &self,
        link: InstagramLink,
        cancel: Option<&CancellationToken>,
    ) -> Result<FindOutcome, SourceError> {
        match self.pages.find(&link, self.cookies(), cancel).await {
            FindOutcome::SignedOut { .. } => Err(saved_error(if self.signed_in() {
                SavedErrorKind::SignedOut
            } else {
                SavedErrorKind::RateLimited
            })),
            // no browser: no page will ever open, so what asked ends, saying why
            FindOutcome::Failed(message) if message == NO_BROWSER => {
                Err(Box::new(PageNotOpened(message)))
            }
            // a page that failed to open this once (a browser slow to start, say) counts as one that showed
            // nothing, as a page that never showed anything does in the TS
            FindOutcome::Failed(_) => Ok(FindOutcome::Nothing),
            found => Ok(found),
        }
    }

    /// One highlight's stories from its own page; `None` when it showed none.
    pub(crate) async fn find_highlight(
        &self,
        id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<InstagramItem>>, SourceError> {
        let link = InstagramLink::Highlight { id: id.to_string() };
        Ok(match self.find(link, cancel).await? {
            FindOutcome::Items { items, .. } => Some(items),
            _ => None,
        })
    }

    /// One post's items from its own page (it works signed out for public posts).
    pub(crate) async fn find_post(
        &self,
        code: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<PostPage<Vec<InstagramItem>>, SourceError> {
        let link = InstagramLink::Post {
            code: code.to_string(),
        };
        Ok(match self.find(link, cancel).await? {
            FindOutcome::Items { items, .. } => PostPage::Shown(items),
            FindOutcome::SignInOnly => PostPage::SignInOnly,
            _ => PostPage::Nothing,
        })
    }

    /// As [`Self::find_post`], with what the same page says of the post: its time, caption, owner, tagged users.
    pub(crate) async fn find_post_details(
        &self,
        code: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<PostPage<(Vec<InstagramItem>, PostDetails)>, SourceError> {
        let link = InstagramLink::Post {
            code: code.to_string(),
        };
        Ok(match self.find(link, cancel).await? {
            FindOutcome::Items { items, details } => {
                PostPage::Shown((items, details.unwrap_or_else(no_details)))
            }
            FindOutcome::SignInOnly => PostPage::SignInOnly,
            _ => PostPage::Nothing,
        })
    }
}

/// A post's details when nothing says more of it.
pub(crate) fn no_details() -> PostDetails {
    PostDetails {
        taken_at: None,
        caption: None,
        tagged_users: Vec::new(),
        owner: None,
        pinned: None,
    }
}
