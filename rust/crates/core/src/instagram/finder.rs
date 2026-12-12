//! Reads a post's, story's or highlight's items from its page in a hidden browser tab (TS `finder.ts`).

use std::sync::Arc;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::driver::PageDriver;
use super::links::InstagramLink;
use super::media::{
    InstagramItem, PostDetails, is_sign_in_path, logged_out_view, post_details, post_items,
    post_needs_sign_in, story_items,
};
use super::options::encode_uri_component;
use super::reading::{
    Closing, Report, after, failed_at_last, is_cancelled, sleep, start_load, within,
};

/// What a look at a link's page found.
#[derive(Debug, Clone, PartialEq)]
pub enum FindOutcome {
    /// `details`: a post's time, caption, owner and tagged users, from the same page (post links only).
    Items {
        items: Vec<InstagramItem>,
        details: Option<PostDetails>,
    },
    /// `at`: the check page (not the sign-in page) Instagram sent the page to, for the sign-in window to open.
    SignedOut {
        at: Option<String>,
    },
    /// Read signed out, the post exists but Instagram shows it only to signed-in visitors.
    SignInOnly,
    Nothing,
    /// No page could be opened (no browser, say): the reason, for the user.
    Failed(String),
}

/// Opens a hidden page for each look (the app's browser pages, or a stand-in in tests).
pub type PageOpener = Arc<dyn Fn() -> Arc<dyn PageDriver> + Send + Sync>;

#[derive(Clone)]
pub struct FinderOptions {
    /// ms between looks at the page
    pub poll: u64,
    /// ms before giving up
    pub timeout: u64,
    /// what the page held when nothing was found, for a debug dump
    pub report: Option<Report>,
    /// where the pages are loaded from: Instagram, or a stand-in in end-to-end tests
    pub site: String,
    /// whether the page is read with a live session; signed out, a gated post is `SignInOnly` and a bare
    /// logged-out view is `Nothing`
    pub signed_in: bool,
}

impl Default for FinderOptions {
    fn default() -> Self {
        Self {
            poll: 500,
            timeout: 12_000,
            report: None,
            site: SITE.to_string(),
            signed_in: true,
        }
    }
}

const SITE: &str = "https://www.instagram.com";

/// ms one look at the page may take
pub const LOOK: u64 = 3000;

/// The page a link's items are read from; profiles and saved pages are read elsewhere.
pub fn page_for(link: &InstagramLink, site: &str) -> Option<String> {
    match link {
        InstagramLink::Post { code } => Some(format!("{site}/p/{}/", encode_uri_component(code))),
        InstagramLink::Story { username, item } => Some(format!(
            "{site}/stories/{}/{}",
            encode_uri_component(username),
            item.as_deref()
                .map(|item| format!("{}/", encode_uri_component(item)))
                .unwrap_or_default()
        )),
        InstagramLink::Highlight { id } => Some(format!(
            "{site}/stories/highlights/{}/",
            encode_uri_component(id)
        )),
        InstagramLink::Profile { .. } | InstagramLink::Saved { .. } => None,
    }
}

/// Reads a post's, story's or highlight's items from its signed-in page, the way the iPhone app's share sheet does.
pub struct InstagramFinder {
    page: PageOpener,
    o: FinderOptions,
}

impl InstagramFinder {
    pub fn new(page: PageOpener, o: FinderOptions) -> Self {
        Self { page, o }
    }

    /// Looks while the page loads (its JSON comes long before its last picture, and a load may never end), until
    /// the deadline; `cancel` calls it off. Whatever happens, the page is closed afterwards (also when this is
    /// dropped midway).
    pub async fn find(
        &self,
        link: &InstagramLink,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        let Some(url) = page_for(link, &self.o.site) else {
            return FindOutcome::Nothing;
        };
        if is_cancelled(cancel) {
            return FindOutcome::Nothing;
        }
        let deadline = after(self.o.timeout);
        let page = (self.page)();
        // closed once the look ends, without waiting for the teardown
        let _closing = Closing::new(page.clone());
        self.look(&page, link, url, deadline, cancel).await
    }

    async fn look(
        &self,
        page: &Arc<dyn PageDriver>,
        link: &InstagramLink,
        url: String,
        deadline: Instant,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        let failed = start_load(page.clone(), url.clone()).await;
        let mut documents: Vec<String> = Vec::new();
        loop {
            if let Some(message) = failed.get() {
                return FindOutcome::Failed(message.clone());
            }
            if let Some(landing) = sign_in_landing(&page.final_url()) {
                return landing;
            }
            // a look at a page between loads may never answer
            let seen = within(page.documents(), Some(deadline.min(after(LOOK))), cancel).await;
            if is_cancelled(cancel) {
                return FindOutcome::Nothing;
            }
            if let Some(seen) = seen {
                documents = seen;
                let items = match link {
                    InstagramLink::Post { code } => post_items(&documents, code),
                    InstagramLink::Story { .. } | InstagramLink::Highlight { .. } => {
                        story_items(&documents, link)
                    }
                    _ => Vec::new(),
                };
                if !items.is_empty() {
                    let details = match link {
                        InstagramLink::Post { code } => Some(post_details(&documents, code)),
                        _ => None,
                    };
                    return FindOutcome::Items { items, details };
                }
                // the signed-out page keeps a post it won't show as an empty field: no need to wait for it
                if let InstagramLink::Post { code } = link
                    && post_needs_sign_in(&documents, code)
                {
                    return if self.o.signed_in {
                        FindOutcome::SignedOut { at: None }
                    } else {
                        FindOutcome::SignInOnly
                    };
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            within(sleep(self.o.poll), None, cancel).await;
            if is_cancelled(cancel) {
                return FindOutcome::Nothing;
            }
        }
        // the page may have failed to open during the last look: nothing to report then
        if let Some(message) = failed_at_last(&failed).await {
            return FindOutcome::Failed(message);
        }
        // the session TurboDL keeps no longer works: Instagram served the page as to a signed-out visitor
        if self.o.signed_in && logged_out_view(&documents) {
            return FindOutcome::SignedOut { at: None };
        }
        if let Some(report) = &self.o.report {
            report(&url, &documents);
        }
        FindOutcome::Nothing
    }
}

/// Instagram sent the page to sign-in, or to a check (kept as `at`, the sign-in window opens there).
fn sign_in_landing(address: &str) -> Option<FindOutcome> {
    let u = Url::parse(address).ok()?;
    if !is_sign_in_path(u.path()) {
        return None;
    }
    Some(FindOutcome::SignedOut {
        at: u.path().starts_with("/challenge").then(|| u.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_sign_in_and_check_pages_apart() {
        assert_eq!(
            sign_in_landing("https://www.instagram.com/accounts/login/?next=x"),
            Some(FindOutcome::SignedOut { at: None })
        );
        assert_eq!(
            sign_in_landing("https://www.instagram.com/challenge/xyz/"),
            Some(FindOutcome::SignedOut {
                at: Some("https://www.instagram.com/challenge/xyz/".into())
            })
        );
        assert_eq!(sign_in_landing("https://www.instagram.com/p/C1/"), None);
        assert_eq!(sign_in_landing("about:blank"), None);
        assert_eq!(sign_in_landing("not an address"), None);
    }
}
