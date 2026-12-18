//! What the window holds of `AppCore`'s state, kept current by its events (TS `useAppState`).

use std::collections::{HashMap, HashSet};

use turbodl_core::instagram::backup::BackupView;
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::screen_job::ScreenBackupView;
use turbodl_core::manager::DownloadView;
use turbodl_core::model::CountdownState;
use turbodl_core::settings::Settings;
use turbodl_core::telegram::types::TelegramStatus;

use crate::core::{BridgeStatus, CoreEvent, Snapshot};
use crate::instagram::view::InstagramState;

pub struct UiState {
    /// In the order the core reported them; [`Self::get`] finds one by id through `index`.
    downloads: Vec<DownloadView>,
    /// id → position in `downloads`.
    index: HashMap<String, usize>,
    /// Goes up whenever `downloads` changes, so the window knows when to rebuild its rows.
    revision: u64,
    pub settings: Settings,
    pub bridge: BridgeStatus,
    pub version: String,
    /// The after-all countdown, while it runs (its overlay shows).
    pub countdown: Option<CountdownState>,
    /// The Instagram session: signed in, and whether it is kept in memory only.
    pub instagram: InstagramState,
    /// The Instagram backup going on, or the last one run.
    pub instagram_backup: Option<BackupView>,
    /// The screens' profile job ("Back up this profile").
    pub screen_backup: Option<ScreenBackupView>,
    /// The profile list.
    pub profile_list: Option<ProfileListView>,
    /// The Telegram bot's status (never its token).
    pub telegram: TelegramStatus,
    /// Confirmations whose window is still to be opened, oldest first.
    pending: Vec<String>,
    /// A link asked for an Instagram screen: the main window is to show itself.
    show_main: bool,
    /// A link's screen waits in the core: the window is to take it (`take_open_request`) now.
    open_screen: bool,
}

impl UiState {
    pub fn new(snapshot: Snapshot) -> Self {
        let mut state = Self {
            downloads: snapshot.downloads,
            index: HashMap::new(),
            revision: 0,
            settings: snapshot.settings,
            bridge: snapshot.bridge,
            version: snapshot.version,
            countdown: snapshot.countdown,
            instagram: snapshot.instagram,
            instagram_backup: snapshot.instagram_backup,
            screen_backup: snapshot.screen_backup,
            profile_list: snapshot.profile_list,
            telegram: snapshot.telegram,
            pending: snapshot.pending,
            // a screen a link asked for before this window (or this state) was there
            show_main: snapshot.open_request.is_some(),
            open_screen: snapshot.open_request.is_some(),
        };
        state.reindex();
        state
    }

    pub fn downloads(&self) -> &[DownloadView] {
        &self.downloads
    }

    /// The download with this id.
    pub fn get(&self, id: &str) -> Option<&DownloadView> {
        self.index.get(id).map(|&i| &self.downloads[i])
    }

    /// Changes with every change of [`Self::downloads`].
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn apply(&mut self, event: CoreEvent) {
        match event {
            CoreEvent::Downloads(views) => {
                views.into_iter().for_each(|v| self.upsert(v));
                self.revision += 1;
            }
            CoreEvent::Completed(view) => {
                self.upsert(*view);
                self.revision += 1;
            }
            CoreEvent::Removed(ids) => {
                let gone: HashSet<&str> = ids.iter().map(String::as_str).collect();
                self.downloads
                    .retain(|d| !gone.contains(d.record.id.as_str()));
                self.reindex();
                self.revision += 1;
            }
            CoreEvent::Settings(settings) => self.settings = settings,
            CoreEvent::Bridge(bridge) => self.bridge = bridge,
            CoreEvent::Countdown(state) => self.countdown = state,
            CoreEvent::Instagram(state) => self.instagram = state,
            CoreEvent::OpenSaved | CoreEvent::OpenProfile(_) => {
                self.show_main = true;
                self.open_screen = true;
            }
            CoreEvent::InstagramBackup(view) => self.instagram_backup = Some(*view),
            CoreEvent::ScreenBackup(view) => self.screen_backup = view.map(|v| *v),
            CoreEvent::ProfileList(list) => self.profile_list = list.map(|l| *l),
            // a notification, which the notify module shows
            CoreEvent::ListNotice(_) => {}
            // the bot's status, which the Settings dialog's Telegram section shows
            CoreEvent::Telegram(status) => self.telegram = status,
            CoreEvent::PendingOpened(id) => {
                if !self.pending.contains(&id) {
                    self.pending.push(id);
                }
            }
            CoreEvent::Resync(snapshot) => {
                let revision = self.revision;
                // a link's request to show the window is no event the snapshot carries
                let (show_main, open_screen) = (self.show_main, self.open_screen);
                *self = UiState::new(*snapshot);
                self.show_main |= show_main;
                self.open_screen |= open_screen;
                self.revision = revision + 1;
            }
        }
    }

    /// Whether a link asked for an Instagram screen since this was last asked (the main window
    /// shows itself, TS `showMain`; the screen comes with `take_open_request`).
    pub fn take_show_main(&mut self) -> bool {
        std::mem::take(&mut self.show_main)
    }

    /// Whether a link's screen waits to be taken (`AppCore::take_open_request`), since this was last
    /// asked: on `OpenSaved` / `OpenProfile`, and when a snapshot shows one (the window opened, or
    /// resynced, after the link). The window takes it at once, so a later `Resync` doesn't bring
    /// the window forward for it again.
    pub fn take_open_screen(&mut self) -> bool {
        std::mem::take(&mut self.open_screen)
    }

    /// The confirmations to open a window for, once each. After a `Resync` the list holds every
    /// pending id again: the window code skips ids whose window is already open.
    pub fn take_pending(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }

    fn upsert(&mut self, view: DownloadView) {
        match self.index.get(&view.record.id) {
            Some(&i) => self.downloads[i] = view,
            None => {
                self.index
                    .insert(view.record.id.clone(), self.downloads.len());
                self.downloads.push(view);
            }
        }
    }

    fn reindex(&mut self) {
        self.index = self
            .downloads
            .iter()
            .enumerate()
            .map(|(i, d)| (d.record.id.clone(), i))
            .collect();
    }
}
