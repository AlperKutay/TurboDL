//! An Instagram page in a browser nobody sees, as the readers need it (TS `PageDriver` in `finder.ts`,
//! `ProfileDriver` in `profile-feed.ts`, `TaggedDriver` in `tagged-feed.ts`), and what opens such pages. The app's
//! implementation drives an installed Chrome or Edge over the DevTools protocol; tests use `fake_page`.
//!
//! Every method takes `&self`: a reader starts `load` and looks at `documents` while the load runs, and `close` may
//! come at any time, also in the middle of a load.

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::json::Json;
use super::posts_request::{PagingRequest, SentRequest};
use super::saved::SavedError;
use crate::model::BrowserCookie;

/// What a query sent from inside the page got back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub text: String,
}

/// A signed-out query called off.
pub const CANCELLED: &str = "Cancelled.";

/// Why no page could be opened when neither browser is installed: then no page ever opens, so what asked for one
/// (a backup, a list, picks) ends with it, where a page that failed to open for another reason counts as showing
/// nothing. The app's browser code fails with exactly this text.
pub const NO_BROWSER: &str =
    "TurboDL reads Instagram through Google Chrome or Microsoft Edge, and neither is installed.";

/// Tells the page's own paging request (its posts, or its tagged posts) from the rest by the request and its
/// answer: `posts_request` or `tagged_request`.
pub type PagingMatcher = fn(&SentRequest, &str) -> Option<PagingRequest>;

/// An Instagram page loaded in a hidden browser tab, as the finder and the collections reader need it.
#[async_trait]
pub trait PageDriver: Send + Sync {
    /// Loads `url`; done once the page has loaded (a redirect, to the sign-in page say, is no failure). Fails only
    /// when no page could be opened at all (no browser, say), with a message for the user.
    async fn load(&self, url: &str) -> Result<(), String>;
    /// The JSON embedded in the page, then the JSON (and Instagram's scripts) it has received so far, in the order
    /// it got them.
    async fn documents(&self) -> Vec<String>;
    /// The address the page is at now; `about:blank` before it loads and once it is closed.
    fn final_url(&self) -> String;
    /// Scrolls the page to its end, for pages that load more as they scroll.
    async fn scroll_to_end(&self);
    /// Closes the page and everything it ran in. Safe to call more than once, and while a load runs.
    fn close(&self);
}

/// A page that pages on by sending its own paging request again (TS `TaggedDriver`).
#[async_trait]
pub trait TaggedDriver: PageDriver {
    /// The page's own paging request (its posts, or its tagged posts) sent again from after `cursor`, from inside
    /// the page; `None` until the page has made one. Fails with `badAnswer` when it fails or takes longer than 30 s.
    async fn resend(&self, cursor: &str) -> Result<Option<Answer>, SavedError>;
    /// The first load is read: its answers are forgotten and no more are kept (each posts answer is over a
    /// megabyte). The paging request is still recognized after this.
    fn stop_collecting(&self);
    /// The answers kept so far that came from the usertags address (`/api/v1/usertags/…`), in the order the page
    /// got them: the only REST feeds that are a profile's tagged posts.
    fn usertags_answers(&self) -> Vec<String>;
}

/// A profile page, read signed in or signed out (TS `ProfileDriver`).
#[async_trait]
pub trait ProfileDriver: TaggedDriver {
    /// One of Instagram's signed-out queries, sent from inside the page with its lsd and credentials, with the id
    /// known as the call starts; `None` while that id is unknown. Fails with `NO_ANSWER` when the page is gone, the
    /// call fails or takes longer than 30 s, `NO_LSD` when the page has no lsd, and `CANCELLED` when called off;
    /// never with `badAnswer`.
    async fn signed_out_query(
        &self,
        name: &str,
        variables: &Json,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Answer>, String>;
    /// Once per app run, when a signed-out query's id wasn't among the scripts as they arrived: the scripts the page
    /// lists as loaded are fetched again and scanned for the ids.
    async fn rescan_scripts(&self);
}

/// Opens hidden Instagram pages: each with the kept cookies put in before it loads, and with `paging` telling its
/// own paging request from the rest.
pub trait PageFactory: Send + Sync {
    fn open(&self, cookies: &[BrowserCookie], paging: PagingMatcher) -> Box<dyn ProfileDriver>;
}

/// Instagram's own sign-in page (or the check page `at` a hidden page landed on) in a window the user sees.
#[async_trait]
pub trait SignInWindow: Send + Sync {
    /// `Ok(Some(..))` with Instagram's cookies once signed in (see `partition::signed_in_now`); `Ok(None)` when the
    /// window is closed (or the browser quits) first; `Err` with a message for the user when no window could be
    /// opened at all (no browser, it didn't start, it showed no window). `cookies`: the session the check page
    /// belongs to, put in before it loads. Never reads the password.
    async fn sign_in(
        &self,
        at: Option<&str>,
        cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String>;
}
