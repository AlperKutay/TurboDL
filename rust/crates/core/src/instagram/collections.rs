//! The account's collections, read from its desktop saved page (TS `collections.ts`). The file they are kept in is
//! `collections_cache`.

use std::sync::Arc;

use tokio::time::Instant;

use super::driver::PageDriver;
use super::options::encode_uri_component;
use super::profile_feed::on_sign_in_page;
use super::reading::{Closing, after, failed_at_last, sleep, start_load, within};
use super::saved::{SavedCollection, saved_collections};

#[derive(Debug, Clone)]
pub struct CollectionsOptions {
    /// ms between looks at the page
    pub poll: u64,
    /// ms before giving up
    pub timeout: u64,
    pub max_scrolls: u32,
    /// where the page is loaded from: Instagram, or a stand-in in end-to-end tests
    pub site: String,
}

impl Default for CollectionsOptions {
    fn default() -> Self {
        Self {
            poll: 500,
            timeout: 20_000,
            max_scrolls: 10,
            site: "https://www.instagram.com".into(),
        }
    }
}

/// ms a look at the page, or a scroll, may take
pub const LOOK: u64 = 2000;
/// looks without a new collection, after a scroll, before the list counts as complete
pub const QUIET_LOOKS: u32 = 4;

/// The account's collections, read from its desktop saved page (Instagram's REST list isn't open to web clients),
/// scrolled once per new batch while more are listed. `None` when the page listed nothing in time; the reason when
/// no page could be opened (no browser, say). The page is closed afterwards, without waiting for the teardown (also
/// when this is dropped midway).
pub async fn load_collections(
    page: Arc<dyn PageDriver>,
    username: &str,
    o: &CollectionsOptions,
) -> Result<Option<Vec<SavedCollection>>, String> {
    let deadline = after(o.timeout);
    let _closing = Closing::new(page.clone());
    let failed = start_load(
        page.clone(),
        format!("{}/{}/saved/", o.site, encode_uri_component(username)),
    )
    .await;
    let mut list: Vec<SavedCollection> = Vec::new();
    let mut scrolls = 0;
    let mut count_at_scroll = 0;
    let mut quiet = 0;
    while Instant::now() < deadline {
        sleep(o.poll).await;
        if failed.get().is_some() || on_sign_in_page(&page.final_url()) {
            break;
        }
        let documents = within(page.documents(), Some(deadline.min(after(LOOK))), None).await;
        let found = saved_collections(&documents.unwrap_or_default());
        if found.list.is_empty() {
            continue;
        }
        list = found.list;
        if !found.has_more || scrolls >= o.max_scrolls {
            break;
        }
        if list.len() > count_at_scroll {
            // more are listed as the page scrolls: one scroll per new batch
            count_at_scroll = list.len();
            quiet = 0;
            within(page.scroll_to_end(), Some(after(LOOK)), None).await;
            scrolls += 1;
        } else {
            quiet += 1;
            if quiet >= QUIET_LOOKS {
                break;
            }
        }
    }
    if list.is_empty()
        && let Some(message) = failed_at_last(&failed).await
    {
        return Err(message);
    }
    Ok((!list.is_empty()).then_some(list))
}
