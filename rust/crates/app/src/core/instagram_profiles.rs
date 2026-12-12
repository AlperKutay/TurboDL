//! The Profiles section's commands and a profile's screen's (TS `controller.ts`: `profileLoad`, `profilePage`,
//! `openProfilePicks`, `loadHighlight`, `openHighlightPicks`, `highlightsBackupPlan`, `startHighlightsBackup`,
//! `profileBackupPlan`, `startProfileBackup`, `instagramProfiles`, `removeInstagramProfile`, `closeProfile`). Each
//! is an `async fn` the UI runs with [`AppCore::spawn`]: the profile's pages, the ledgers and the Profiles index are
//! never touched on its thread, and a page let go closes on the blocking threads. The long reads and the screen
//! job's start are called off as the app quits (see `core/instagram_saved.rs`).

use futures_util::FutureExt;
use turbodl_core::instagram::backups::{BackupPlan, StartResult};
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::InstagramItem;
use turbodl_core::instagram::options::{ProfileSaveOptions, encode_uri_component, profile_url};
use turbodl_core::instagram::pacer::{FailedPage, SLOW_DOWN, failed_page};
use turbodl_core::instagram::profile_index::ProfileEntry;
use turbodl_core::instagram::profile_service::{HighlightResult, ProfileResult};
use turbodl_core::instagram::saved_service::SavedPageResult;

use super::instagram_picker::{NOTHING_PICKED, Picks};
use super::instagram_saved::{no_plan, quit_page};
use super::{AppCore, QUITTING};
use crate::instagram::view::OpenRequest;

/// TS `openProfilePicks`: what a session Instagram no longer takes answers.
const SIGNED_OUT: &str = "Instagram signed TurboDL out. Sign in to Instagram again.";
const POSTS_UNREAD: &str = "Couldn't read these posts.";
const HIGHLIGHTS_UNREAD: &str = "Couldn't read these highlights.";

impl AppCore {
    /// TS `profileLoad`: opens the profile's page (the screen's one page) and loads it; without a session, a public
    /// profile shows as signed-out visitors see it (`limited`). Takes a profile link's request to show this
    /// profile (it shows now).
    pub async fn profile_load(&self, username: &str) -> ProfileResult {
        self.screen_acts(&OpenRequest::Profiles {
            username: username.to_string(),
        });
        let quit = ProfileResult::Failed {
            message: QUITTING.to_string(),
        };
        self.until_quit(self.instagram.profiles.load(username), quit)
            .await
    }

    /// TS `profilePage`: a page of the open profile's posts, next pages in the account's pace.
    pub async fn profile_page(&self, username: &str, cursor: Option<String>) -> SavedPageResult {
        let read = self.instagram.profiles.page(username, cursor.as_deref());
        self.until_quit(read, quit_page()).await
    }

    /// TS `openProfilePicks`: the picker over the picked posts' items, in pick order, into the profile's own folder
    /// (what it holds already isn't downloaded again). A post known only by its cover is read from its own page
    /// first; no picker opens with part of the picks when Instagram pushes back, or with no browser to read them.
    pub async fn open_profile_picks(
        &self,
        username: &str,
        post_ids: Vec<String>,
    ) -> Result<(), String> {
        if post_ids.is_empty() {
            return Err(NOTHING_PICKED.to_string());
        }
        let profiles = &self.instagram.profiles;
        let read = profiles.read_picks(&post_ids).map(Some);
        let items: Vec<InstagramItem> = match self.until_quit(read, None).await {
            None => return Err(QUITTING.to_string()),
            Some(Ok(items)) => items,
            Some(Err(err)) => {
                return Err(match failed_page(&*err) {
                    FailedPage::RateLimited => SLOW_DOWN.to_string(),
                    FailedPage::SignedOut => SIGNED_OUT.to_string(),
                    FailedPage::Failed { message } => message,
                });
            }
        };
        if items.is_empty() {
            return Err(POSTS_UNREAD.to_string());
        }
        self.open_picks(Picks {
            items,
            page_url: profile_url(username),
            link: InstagramLink::Profile {
                username: username.to_string(),
            },
            default_dir: profiles.folder(username),
            keeps_folder: Some(format!("Instagram › {username}")),
        });
        Ok(())
    }

    /// TS `loadHighlight`: one highlight's stories from its own page, in the account's pace; kept for its picks.
    pub async fn load_highlight(&self, _username: &str, id: &str) -> HighlightResult {
        let quit = HighlightResult::Failed {
            message: QUITTING.to_string(),
        };
        self.until_quit(self.instagram.profiles.load_highlight(id), quit)
            .await
    }

    /// TS `openHighlightPicks`: the picker over the read highlights' stories, in pick order, into the highlights
    /// folder; highlights that showed nothing are left out.
    pub async fn open_highlight_picks(
        &self,
        username: &str,
        ids: Vec<String>,
    ) -> Result<(), String> {
        let profiles = &self.instagram.profiles;
        let items = profiles.picked_stories(&ids);
        let Some(first) = ids.first().filter(|_| !items.is_empty()) else {
            return Err(HIGHLIGHTS_UNREAD.to_string());
        };
        self.open_picks(Picks {
            items,
            page_url: format!(
                "https://www.instagram.com/stories/highlights/{}/",
                encode_uri_component(first)
            ),
            link: InstagramLink::Highlight { id: first.clone() },
            default_dir: profiles.highlights_folder(username),
            keeps_folder: Some(format!("Instagram › {username} · Highlights")),
        });
        Ok(())
    }

    /// TS `highlightsBackupPlan`: what a highlights backup's confirmation says (read on the blocking threads).
    pub async fn highlights_backup_plan(&self, username: &str) -> BackupPlan {
        let (profiles, username) = (self.instagram.profiles.clone(), username.to_string());
        self.blocking(move || profiles.highlights_plan(&username))
            .await
            .unwrap_or_else(|_| no_plan())
    }

    /// TS `startHighlightsBackup`: the Highlights tab's own backup, every highlight's stories of the kinds picked;
    /// refused while the screen's profile job goes on.
    pub async fn start_highlights_backup(
        &self,
        username: &str,
        photos: bool,
        videos: bool,
    ) -> StartResult {
        self.instagram
            .screen
            .start_highlights_backup(username, photos, videos)
            .await
    }

    /// TS `profileBackupPlan`: what a profile's backup confirmation says (read on the blocking threads).
    pub async fn profile_backup_plan(&self, username: &str) -> BackupPlan {
        let (profiles, username) = (self.instagram.profiles.clone(), username.to_string());
        self.blocking(move || profiles.plan(&username))
            .await
            .unwrap_or_else(|_| no_plan())
    }

    /// TS `startProfileBackup`: "Back up this profile", the ticked parts in turn (posts, highlights, tagged posts,
    /// the last only with a session) as one profile job. Answered once its first backup runs, or with the error the
    /// job ended with first; the screens hear of the job until it ends (`CoreEvent::ScreenBackup`). The app's quit
    /// calls the wait off.
    pub async fn start_profile_backup(
        &self,
        username: &str,
        options: ProfileSaveOptions,
    ) -> StartResult {
        let started = self
            .instagram
            .screen
            .start_profile_backup(username, &options);
        self.until_quit(started, StartResult::failed(QUITTING))
            .await
    }

    /// TS `instagramProfiles`: the backed-up profiles, newest run first (the index and the ledgers, read on the
    /// blocking threads).
    pub async fn instagram_profiles(&self) -> Vec<ProfileEntry> {
        let profiles = self.instagram.profiles.clone();
        self.blocking(move || profiles.profiles_list())
            .await
            .unwrap_or_default()
    }

    /// TS `removeInstagramProfile`: forgets a profile and its ledgers; its files stay. `Err` when the index couldn't
    /// be written.
    pub async fn remove_instagram_profile(&self, id: &str) -> Result<(), String> {
        let (profiles, id) = (self.instagram.profiles.clone(), id.to_string());
        self.blocking(move || profiles.remove(&id).map_err(|err| err.to_string()))
            .await?
    }

    /// TS `closeProfile`: the profile's screen closed; its page goes (on the blocking threads), unless a backup is
    /// using it.
    pub async fn close_profile(&self, username: &str) {
        self.instagram.profiles.close(username);
    }
}
