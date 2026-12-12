//! The Saved section's commands and the backup panel's (TS `controller.ts`: `savedCollections`, `savedPage`,
//! `openSavedPicks`, `backupPlan`, `startBackup`, `stopBackup`, `continueBackup`). Each is an `async fn` the UI runs
//! with [`AppCore::spawn`]: Saved's requests, the collections file and the ledgers are never touched on its thread.
//!
//! The screens' long reads and starts (Saved's collections and feed, a profile's page and its next posts, picks read
//! from their pages, a highlight, a screen job's start and Continue) are called off as the app quits, as a picker's
//! read is ([`AppCore::until_quit`]), answering "TurboDL is quitting.": none holds the quit for the commands' wait.
//! Dropping them there is clean: the read slot and the pace are let go when dropped, a backup's start has a drop
//! guard, and a page left half-read is the profile service's, closed with every other page as the app quits.

use std::future::Future;

use futures_util::FutureExt;
use std::path::Path;

use turbodl_core::instagram::backups::{BackupPlan, StartResult};
use turbodl_core::instagram::folders::instagram_folder;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::options::profile_url;
use turbodl_core::instagram::saved::SavedSource;
use turbodl_core::instagram::saved_service::{CollectionsResult, SavedPageResult};

use super::instagram_picker::{NOTHING_PICKED, Picks};
use super::{AppCore, QUITTING};
use crate::instagram::view::OpenRequest;

/// What a page of posts read as the app quits answers.
pub(super) fn quit_page() -> SavedPageResult {
    SavedPageResult::Failed {
        message: QUITTING.to_string(),
    }
}

/// A plan that couldn't be made (the app is quitting): nothing known.
pub(super) fn no_plan() -> BackupPlan {
    BackupPlan {
        count: None,
        bytes: None,
        free_bytes: None,
        large: false,
        resumes: false,
    }
}

impl AppCore {
    /// TS `savedCollections`: the account's collections, those already known unless `refresh` (then read from the
    /// account's saved page and kept); `SignedOut` without a session. `List.error` says why the saved page couldn't
    /// be opened (no browser, say) when the list is only what was known already: the screen shows it. Takes a
    /// saved link's request to show Saved (Saved shows now).
    pub async fn saved_collections(&self, refresh: bool) -> CollectionsResult {
        self.screen_acts(&OpenRequest::Saved);
        let quit = CollectionsResult::List {
            list: Vec::new(),
            error: Some(QUITTING.to_string()),
        };
        self.until_quit(self.instagram.saved.collections(refresh), quit)
            .await
    }

    /// TS `savedPage`: one page of a saved feed for the grid, in the account's pace.
    pub async fn saved_page(&self, source: SavedSource, cursor: Option<String>) -> SavedPageResult {
        let read = self.instagram.saved.page(&source, cursor.as_deref());
        self.until_quit(read, quit_page()).await
    }

    /// TS `openSavedPicks`: the picker over the picked posts' items, in pick order, nothing picked in it yet.
    pub async fn open_saved_picks(&self, post_ids: Vec<String>) -> Result<(), String> {
        let saved = &self.instagram.saved;
        let items = saved.picked_items(&post_ids);
        if items.is_empty() {
            return Err(NOTHING_PICKED.to_string());
        }
        let Some(username) = self
            .until_quit(saved.username_if_any().map(Some), None)
            .await
        else {
            return Err(QUITTING.to_string());
        };
        let username = username.unwrap_or_default();
        let page_url = if username.is_empty() {
            "https://www.instagram.com/".to_string()
        } else {
            format!("{}saved/", profile_url(&username))
        };
        let base_dir = self.settings().base_dir;
        self.open_picks(Picks {
            items,
            page_url,
            link: InstagramLink::Saved { username },
            default_dir: instagram_folder(Path::new(&base_dir)),
            keeps_folder: None,
        });
        Ok(())
    }

    /// TS `backupPlan`: what a collection's backup confirmation says (read from its ledger and the disk, on the
    /// blocking threads).
    pub async fn backup_plan(&self, collection_id: &str) -> BackupPlan {
        let (saved, id) = (self.instagram.saved.clone(), collection_id.to_string());
        self.blocking(move || saved.plan(&id))
            .await
            .unwrap_or_else(|_| no_plan())
    }

    /// TS `startBackup`: backs up one of the account's own collections; refused while the screen's profile job goes
    /// on. Continue then goes to it, not to that job.
    pub async fn start_backup(&self, collection_id: &str) -> StartResult {
        self.instagram
            .screen
            .start_saved_backup(collection_id)
            .await
    }

    /// TS `stopBackup`: stops the backup running (a screen job's part ends its job with it); between a screen job's
    /// parts, cancels the job. Done once it has stopped (its item in flight dropped).
    pub async fn stop_backup(&self) {
        self.instagram.screen.stop_backup().await;
    }

    /// TS `continueBackup`: starts the last backup again, whatever it backs up; a part of the screen's profile job
    /// starts that job again. It may wait for the job's end first: the app's quit calls the wait off.
    pub async fn continue_backup(&self) -> StartResult {
        let continued = self.instagram.screen.continue_backup();
        self.until_quit(continued, StartResult::failed(QUITTING))
            .await
    }

    /// `work`'s answer, or `quit` once the app quits (then, or before it started): a read or start the screens may
    /// wait on long is called off, and holds the quit no longer (see the module).
    pub(super) async fn until_quit<T>(&self, work: impl Future<Output = T>, quit: T) -> T {
        tokio::select! {
            biased;
            () = self.quitting.cancelled() => quit,
            answer = work => answer,
        }
    }
}
