//! The Instagram picker and the links that open Instagram's screens (TS `controller.ts`: `handleDownloadRequest` and
//! `handleMediaRequest`'s Instagram lines, `openInstagram`, `openSaved`, `openProfile`, `takeOpenRequest`,
//! `findInstagram`, `confirmInstagram`, `forgetInstagram`).
//!
//! A link's picker reads its page when the window asks (`find_instagram`, on a runtime task, called off when the
//! picker closes or the app quits); picks made in Saved, on a profile or among highlights come with their items
//! ([`AppCore::open_picks`]), which a find then answers without reading a page. A link that came from the browser brings the browser's session along: it is
//! taken (saved under the session's writers' gate) before the picker or the screen opens, so the page is read with
//! it.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::folders::instagram_folder;
use turbodl_core::instagram::item_download::{ItemTarget, item_download};
use turbodl_core::instagram::links::{InstagramLink, parse_instagram_link};
use turbodl_core::instagram::media::InstagramItem;
use turbodl_core::manager::Mode;
use turbodl_core::model::BrowserCookie;

use super::instagram::{Instagram, read};
use super::{AppCore, CoreEvent, REQUEST_GONE, lock};
use crate::instagram::view::{InstagramFindResult, OpenRequest};
use crate::pending::PendingInstagram;

/// TS `handleDownloadRequest`: an Instagram page TurboDL doesn't read (it is never handed to yt-dlp, which would get
/// the session's cookies).
pub(super) const OPENS_INSTAGRAM: &str =
    "TurboDL opens Instagram posts, reels, stories and highlights.";
pub(super) const NOTHING_PICKED: &str = "Nothing was picked.";

/// The open pickers' state, by pending id (TS `instagramItems`, `instagramChecks`, `instagramSearches`).
#[derive(Default)]
pub(super) struct Pickers {
    /// What each picker was shown: its page's items, or the picks it came with.
    items: HashMap<String, Vec<InstagramItem>>,
    /// The check page each picker's page landed on (its sign-in opens there).
    checks: HashMap<String, String>,
    /// Each picker's page read under way (by its number), called off when the picker closes.
    searches: HashMap<String, (u64, CancellationToken)>,
    /// The last read's number.
    reads: u64,
}

impl Instagram {
    fn pickers(&self) -> MutexGuard<'_, Pickers> {
        self.pickers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The check page the picker's page landed on.
    pub(super) fn check_of(&self, pending_id: &str) -> Option<String> {
        self.pickers().checks.get(pending_id).cloned()
    }

    /// TS `forgetInstagram`: what the picker was shown, where it landed, and its read (called off).
    pub(super) fn forget_picker(&self, pending_id: &str) {
        let mut pickers = self.pickers();
        pickers.items.remove(pending_id);
        pickers.checks.remove(pending_id);
        if let Some((_, search)) = pickers.searches.remove(pending_id) {
            search.cancel();
        }
    }
}

/// Picks to open a picker over (see [`AppCore::open_picks`]).
pub(super) struct Picks {
    pub items: Vec<InstagramItem>,
    /// The page they were picked on.
    pub page_url: String,
    pub link: InstagramLink,
    /// Where they go when downloads aren't kept per account.
    pub default_dir: PathBuf,
    /// A profile's or its highlights' picks: their backups' folder, whose files aren't downloaded again.
    pub keeps_folder: Option<String>,
}

/// What a picked item is named after when Instagram gave it no id (TS `confirmInstagram`'s `fallback`).
fn fallback(link: &InstagramLink) -> String {
    match link {
        InstagramLink::Post { code } => code.clone(),
        InstagramLink::Story { username, item } => item.clone().unwrap_or_else(|| username.clone()),
        InstagramLink::Highlight { id } => id.clone(),
        _ => "instagram".into(),
    }
}

impl AppCore {
    /// TS `handleDownloadRequest` and `handleMediaRequest`'s first lines: a post, reel, story or highlight opens
    /// the picker, a saved page opens Saved and a profile opens Profiles, each taking the browser's session (the
    /// `cookie_jar` the extension sent) first. False for any other address.
    pub(super) async fn open_instagram_link(
        &self,
        url: &str,
        cookie_jar: Option<Vec<BrowserCookie>>,
    ) -> bool {
        let Some(link) = parse_instagram_link(url) else {
            return false;
        };
        if let Some(jar) = cookie_jar {
            self.take_instagram_session(jar).await;
        }
        match link {
            InstagramLink::Saved { .. } => {
                // TS `openSaved`
                *lock(&self.instagram.open_request) = Some(OpenRequest::Saved);
                self.emit(CoreEvent::OpenSaved);
            }
            InstagramLink::Profile { username } => {
                // TS `openProfile`
                *lock(&self.instagram.open_request) = Some(OpenRequest::Profiles {
                    username: username.clone(),
                });
                self.emit(CoreEvent::OpenProfile(username));
            }
            link => {
                // TS `openInstagram`
                let base_dir = self.settings().base_dir;
                let pending_id = self.pending.open_instagram(PendingInstagram {
                    pending_id: String::new(),
                    page_url: url.to_string(),
                    link,
                    default_dir: instagram_folder(Path::new(&base_dir))
                        .to_string_lossy()
                        .into_owned(),
                    keeps_folder: None,
                });
                self.emit(CoreEvent::PendingOpened(pending_id));
            }
        }
        true
    }

    /// A picker over items already known (TS `openSavedPicks`, `openProfilePicks`, `openHighlightPicks`): picks
    /// made in Saved, on a profile or among highlights, nothing picked in it yet. Its items are kept before the
    /// picker can be seen (in the snapshot or by its event), so its find answers them and reads no page.
    pub(super) fn open_picks(&self, picks: Picks) {
        let pending_id = {
            let mut pickers = self.instagram.pickers();
            let pending_id = self.pending.open_instagram(PendingInstagram {
                pending_id: String::new(),
                page_url: picks.page_url,
                link: picks.link,
                default_dir: picks.default_dir.to_string_lossy().into_owned(),
                keeps_folder: picks.keeps_folder,
            });
            pickers.items.insert(pending_id.clone(), picks.items);
            pending_id
        };
        self.emit(CoreEvent::PendingOpened(pending_id));
    }

    /// TS `takeOpenRequest`: the screen the last link asked for, once (the main window takes it when it is ready,
    /// or as `OpenSaved` / `OpenProfile` arrive).
    pub fn take_open_request(&self) -> Option<OpenRequest> {
        lock(&self.instagram.open_request).take()
    }

    /// The screen a link asked for acts on it now (Saved's collections, the profile's load): the request is taken,
    /// so a window opened or resynced from now on doesn't show itself for it again. A request for another screen
    /// (another profile, say) stays.
    pub(super) fn screen_acts(&self, screen: &OpenRequest) {
        let mut request = lock(&self.instagram.open_request);
        let same = match (&*request, screen) {
            (Some(OpenRequest::Saved), OpenRequest::Saved) => true,
            (
                Some(OpenRequest::Profiles { username: asked }),
                OpenRequest::Profiles { username },
            ) => asked.to_lowercase() == username.to_lowercase(),
            _ => false,
        };
        if same {
            *request = None;
        }
    }

    /// Tests only: the pickers' page reads still kept as under way.
    #[doc(hidden)]
    pub fn instagram_reads_under_way(&self) -> usize {
        self.instagram.pickers().searches.len()
    }

    /// The Instagram picker `pending_id`; `None` when it is gone or of another kind.
    pub fn get_pending_instagram(&self, pending_id: &str) -> Option<PendingInstagram> {
        self.pending.get_instagram(pending_id)
    }

    /// TS `findInstagram`: reads the link's items from its page, signed in when a session is kept; without one,
    /// public posts, reels and highlights still read (a story link answers `SignedOut` without loading its page,
    /// and so does a post Instagram shows only to signed-in visitors). Picks answer the items they came with. A new
    /// read calls off the picker's previous one; closing the picker or quitting calls it off (`Gone`). `Failed`
    /// says why no page could be opened (no browser).
    pub async fn find_instagram(&self, pending_id: &str) -> InstagramFindResult {
        let Some(p) = self.pending.get_instagram(pending_id) else {
            return InstagramFindResult::Gone;
        };
        // read first: the session's lock may be held a moment by a save, the pickers' never is
        let (signed_in, cookies) = {
            let session = read(&self.instagram.session);
            (session.signed_in(), session.cookies())
        };
        let search = {
            let mut pickers = self.instagram.pickers();
            // picked in Saved, on a profile or among highlights: the items came with the pick
            if let Some(items) = pickers.items.get(pending_id) {
                return InstagramFindResult::Items {
                    items: items.clone(),
                };
            }
            if matches!(
                p.link,
                InstagramLink::Saved { .. } | InstagramLink::Profile { .. }
            ) {
                return InstagramFindResult::Gone;
            }
            // stories show only to signed-in visitors: no page is loaded for nothing
            if matches!(p.link, InstagramLink::Story { .. }) && !signed_in {
                return InstagramFindResult::SignedOut { at: None };
            }
            pickers.reads += 1;
            let search = (pickers.reads, CancellationToken::new());
            if let Some((_, previous)) = pickers
                .searches
                .insert(pending_id.to_string(), search.clone())
            {
                previous.cancel();
            }
            (search, cookies)
        };
        let ((number, search), cookies) = search;
        // TS: a read that throws answers nothing; a finder that panics does too, the picker free to read again
        let read = AssertUnwindSafe(self.instagram.pages.find(&p.link, cookies, Some(&search)))
            .catch_unwind()
            .map(|read| read.unwrap_or(FindOutcome::Nothing));
        let outcome = tokio::select! {
            outcome = read => Some(outcome),
            () = self.quitting.cancelled() => None,
        };
        let mut pickers = self.instagram.pickers();
        if pickers
            .searches
            .get(pending_id)
            .is_some_and(|(n, _)| *n == number)
        {
            pickers.searches.remove(pending_id);
        }
        let Some(outcome) = outcome else {
            search.cancel();
            return InstagramFindResult::Gone;
        };
        if search.is_cancelled() || self.pending.get_instagram(pending_id).is_none() {
            return InstagramFindResult::Gone;
        }
        match &outcome {
            FindOutcome::SignedOut { at: Some(at) } => {
                pickers.checks.insert(pending_id.to_string(), at.clone());
            }
            _ => {
                pickers.checks.remove(pending_id);
            }
        }
        match outcome {
            FindOutcome::Items { items, .. } => {
                pickers.items.insert(pending_id.to_string(), items.clone());
                InstagramFindResult::Items { items }
            }
            FindOutcome::SignedOut { at } => InstagramFindResult::SignedOut { at },
            // a post shown only to signed-in visitors asks the picker to sign in, like a hidden one always did
            FindOutcome::SignInOnly => InstagramFindResult::SignedOut { at: None },
            FindOutcome::Nothing => InstagramFindResult::Nothing,
            FindOutcome::Failed(message) => InstagramFindResult::Failed { message },
        }
    }

    /// TS `confirmInstagram`: queues the picked items (none picked: all of them), one download each, named by
    /// Instagram's id, into its account's folder when downloads are kept per account; a profile's or its
    /// highlights' picks skip what their backup folder holds already. The picker closes on `Ok`.
    pub async fn confirm_instagram(
        &self,
        pending_id: &str,
        indices: Vec<usize>,
        mode: Mode,
    ) -> Result<(), String> {
        if self.is_closed() {
            return Err(REQUEST_GONE.to_string());
        }
        let p = self.pending.get_instagram(pending_id);
        let items = self.instagram.pickers().items.get(pending_id).cloned();
        let (Some(p), Some(items)) = (p, items) else {
            return Err(REQUEST_GONE.to_string());
        };
        let chosen: Vec<InstagramItem> = if indices.is_empty() {
            items
        } else {
            indices
                .into_iter()
                .filter_map(|i| items.get(i).cloned())
                .collect()
        };
        if chosen.is_empty() {
            return Err(NOTHING_PICKED.to_string());
        }
        let settings = self.settings();
        let target = ItemTarget {
            default_dir: PathBuf::from(&p.default_dir),
            base_dir: PathBuf::from(&settings.base_dir),
            by_account: settings.instagram_by_account,
            highlight: matches!(p.link, InstagramLink::Highlight { .. }),
            fallback: fallback(&p.link),
            page_url: p.page_url.clone(),
            agent: self.instagram.agent.get().await,
        };
        let named: Vec<_> = chosen
            .iter()
            .enumerate()
            .map(|(k, item)| item_download(item, k, &target))
            .collect();
        let fresh = match &p.keeps_folder {
            // what is there already isn't downloaded again
            Some(folder) => {
                let fresh = self
                    .blocking(move || {
                        named
                            .into_iter()
                            .filter(|d| !Path::new(&d.dir).join(&d.filename).exists())
                            .collect::<Vec<_>>()
                    })
                    .await?;
                if fresh.is_empty() {
                    return Err(format!("These are already in {folder}."));
                }
                fresh
            }
            None => named,
        };
        // taken only now: of two confirms at once only the first adds the downloads
        self.pending
            .take_instagram(pending_id)
            .ok_or_else(|| REQUEST_GONE.to_string())?;
        self.instagram.forget_picker(pending_id);
        let _rt = self.handle.enter();
        for download in fresh {
            self.manager.add(download, mode);
        }
        Ok(())
    }
}
