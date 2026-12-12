//! The profile list's commands (TS `controller.ts`: `readProfileList`, `startProfileList`, `stopProfileList`,
//! `continueProfileList`, `closeProfileList`, and the list's deps' `onChange`/`notify`, which `core/instagram.rs`
//! turns into events). Each is an `async fn` the UI runs with [`AppCore::spawn`].
//!
//! A list's profiles run as ordinary profile jobs, each created on the list's own task (never here, never under a
//! lock their listeners take). A list's first profile starts there an instant after `start_profile_list` or
//! `continue_profile_list` returns: the snapshot taken right then shows its first row still waiting, with no job
//! yet; the `ProfileList` events follow every change from then on.

use std::path::Path;

use serde_json::json;
use turbodl_core::instagram::options::{ProfileSaveOptions, effective_save_options};
use turbodl_core::instagram::profile_list::{ProfileListView, parse_profile_list};
use turbodl_core::jobs::list_jobs::continue_problem;
use turbodl_core::jobs::model::Job;
use turbodl_core::jobs::profile_lists::ListStart;

use super::AppCore;
use super::instagram::read;
use crate::instagram::view::ProfileListText;

/// A profile list's .txt, at most.
const LIST_FILE_MAX_BYTES: u64 = 1024 * 1024;
const LIST_FILE_UNREADABLE: &str = "TurboDL couldn't read this file.";
const LIST_FILE_TOO_LARGE: &str = "This file is too large for a list of profiles (over 1 MB).";
const LIST_FILE_NOT_TEXT: &str = "A list of profiles is a .txt file.";

/// Reads and parses a list's .txt, or says why not (not a .txt file, missing, not a file, unreadable, over 1 MB).
fn read_list_file(file: &Path) -> Result<ProfileListText, String> {
    // the path comes from the window: nothing but a .txt file is read
    let is_text = file
        .extension()
        .is_some_and(|ext| ext.to_string_lossy().to_lowercase() == "txt");
    if !is_text {
        return Err(LIST_FILE_NOT_TEXT.to_string());
    }
    let unreadable = |_| LIST_FILE_UNREADABLE.to_string();
    let meta = std::fs::metadata(file).map_err(unreadable)?;
    if !meta.is_file() {
        return Err(LIST_FILE_UNREADABLE.to_string());
    }
    if meta.len() > LIST_FILE_MAX_BYTES {
        return Err(LIST_FILE_TOO_LARGE.to_string());
    }
    let bytes = std::fs::read(file).map_err(unreadable)?;
    Ok(ProfileListText {
        name: file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        list: parse_profile_list(&String::from_utf8_lossy(&bytes)),
    })
}

impl AppCore {
    /// TS `readProfileList`: a profile list's .txt, read (on the blocking threads) and parsed, named by its file;
    /// or why not.
    pub async fn read_profile_list(&self, file: &Path) -> Result<ProfileListText, String> {
        let file = file.to_path_buf();
        self.blocking(move || read_list_file(&file)).await?
    }

    /// TS `startProfileList`: the Profiles screen's list (its dialog). It saves what the dialog showed ticked
    /// (tagged posts only with a session), its names checked again and kept as Instagram's addresses have them;
    /// once it started, its wait and options are what the next list starts with (signed out, the tagged tick from
    /// before is kept for when there is a session). Refused while a list that hasn't finished is there.
    pub async fn start_profile_list(&self, o: ListStart) -> Result<(), String> {
        let signed_in = read(&self.instagram.session).signed_in();
        let options = effective_save_options(&o.options, signed_in);
        let wait = o.wait;
        self.instagram
            .lists
            .begin(ListStart { options, ..o }, signed_in)?;
        let remembered = if signed_in {
            options
        } else {
            ProfileSaveOptions {
                tagged: self.settings().instagram_save.tagged,
                ..options
            }
        };
        self.update_settings(json!({
            "listWait": { "min": wait.min, "max": wait.max },
            "instagramSave": remembered,
        }))
        .await;
        Ok(())
    }

    /// TS `stopProfileList`: the list's own Stop (never the screen's `stop_backup`): its wait, or its profile's
    /// job, between that job's parts too. Done once it has stopped.
    pub async fn stop_profile_list(&self) {
        self.instagram.lists.stop().await;
    }

    /// TS `continueProfileList`: runs the stopped list on from its row; not while it could save nothing (tagged
    /// posts alone, signed out).
    pub async fn continue_profile_list(&self) -> Result<(), String> {
        let signed_in = read(&self.instagram.session).signed_in();
        let problem = move |list: &ProfileListView| continue_problem(list, signed_in);
        self.instagram.lists.continue_list(Some(&problem))
    }

    /// TS `closeProfileList`: forgets a list that isn't going on by itself, its file first (a short delete, done
    /// here).
    pub async fn close_profile_list(&self) -> Result<(), String> {
        self.instagram.lists.close()
    }

    /// Tests only, for now: the Instagram jobs the app ran, newest first (TS `jobs.list()`), a list's profiles and the
    /// screens' profile backups. The CLI/API slice exposes them (its jobs handlers).
    #[doc(hidden)]
    pub fn instagram_jobs(&self) -> Vec<Job> {
        self.instagram.jobs.list()
    }
}
