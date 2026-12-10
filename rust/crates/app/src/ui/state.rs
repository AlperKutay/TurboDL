//! What the window holds of `AppCore`'s state, kept current by its events (TS `useAppState`).

use turbodl_core::manager::DownloadView;
use turbodl_core::settings::Settings;

use crate::core::{BridgeStatus, CoreEvent, Snapshot};

pub struct UiState {
    pub downloads: Vec<DownloadView>,
    pub settings: Settings,
    pub bridge: BridgeStatus,
    pub version: String,
    /// Confirmations whose window is still to be opened, oldest first.
    pending: Vec<String>,
}

impl UiState {
    pub fn new(snapshot: Snapshot) -> Self {
        Self {
            downloads: snapshot.downloads,
            settings: snapshot.settings,
            bridge: snapshot.bridge,
            version: snapshot.version,
            pending: snapshot.pending,
        }
    }

    pub fn apply(&mut self, event: CoreEvent) {
        match event {
            CoreEvent::Downloads(views) => views.into_iter().for_each(|v| self.upsert(v)),
            CoreEvent::Completed(view) => self.upsert(*view),
            CoreEvent::Removed(ids) => self.downloads.retain(|d| !ids.contains(&d.record.id)),
            CoreEvent::Settings(settings) => self.settings = settings,
            CoreEvent::Bridge(bridge) => self.bridge = bridge,
            CoreEvent::PendingOpened(id) => {
                if !self.pending.contains(&id) {
                    self.pending.push(id);
                }
            }
            CoreEvent::Resync(snapshot) => *self = UiState::new(*snapshot),
        }
    }

    /// The confirmations to open a window for, once each. After a `Resync` the list holds every
    /// pending id again: the window code skips ids whose window is already open.
    pub fn take_pending(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }

    fn upsert(&mut self, view: DownloadView) {
        match self
            .downloads
            .iter_mut()
            .find(|d| d.record.id == view.record.id)
        {
            Some(known) => *known = view,
            None => self.downloads.push(view),
        }
    }
}
