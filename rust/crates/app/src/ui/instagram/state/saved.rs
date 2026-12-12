//! A grid's feed and the backup panel's words (`saved-state.ts`): the posts of Saved's or a profile's feed, loaded page
//! by page, a page for a feed no longer shown dropped by its generation; the posts picked, in pick order; what the
//! backup panel says of a backup and offers.

use std::collections::HashSet;

use turbodl_core::instagram::backup::{BackupKind, BackupState, BackupView};
use turbodl_core::instagram::pacer::FailedPage;
use turbodl_core::instagram::saved::{SavedPage, SavedPost, SavedSource};
use turbodl_core::instagram::saved_service::SavedPageResult;
use turbodl_core::jobs::screen_job::{ScreenBackupState, ScreenBackupView};

/// What a grid shows: All, one of the account's collections, or someone's profile (TS `FeedSource`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedSource {
    All,
    Collection { id: String },
    Profile { username: String },
}

impl FeedSource {
    /// Saved's feed this is, if it is one of Saved's.
    pub fn saved(&self) -> Option<SavedSource> {
        match self {
            FeedSource::All => Some(SavedSource::All),
            FeedSource::Collection { id } => Some(SavedSource::Collection { id: id.clone() }),
            FeedSource::Profile { .. } => None,
        }
    }
}

impl From<SavedSource> for FeedSource {
    fn from(source: SavedSource) -> Self {
        match source {
            SavedSource::All => FeedSource::All,
            SavedSource::Collection { id } => FeedSource::Collection { id },
        }
    }
}

/// Whether two grids show the same feed (TS `sameFeed`).
pub fn same_feed(a: &FeedSource, b: &FeedSource) -> bool {
    match (a, b) {
        (FeedSource::All, FeedSource::All) => true,
        (FeedSource::Collection { id: a }, FeedSource::Collection { id: b }) => a == b,
        (FeedSource::Profile { username: a }, FeedSource::Profile { username: b }) => {
            a.to_lowercase() == b.to_lowercase()
        }
        _ => false,
    }
}

/// How a feed's loading stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedStatus {
    Idle,
    Loading,
    End,
    SignedOut,
    RateLimited,
    Failed,
}

/// A grid (Saved's or a profile's): one feed, loaded page by page, and the posts picked in it (TS `SavedState`).
#[derive(Debug, Clone, PartialEq)]
pub struct SavedState {
    pub source: FeedSource,
    pub posts: Vec<SavedPost>,
    /// The next page's cursor; none before the first page and after the last.
    pub next: Option<String>,
    pub status: FeedStatus,
    pub error: Option<String>,
    /// Post ids, in the order they were picked.
    pub picked: Vec<String>,
    /// Bumped by [`Self::select`], so a page that arrives for an earlier feed is dropped.
    pub generation: u64,
}

impl Default for SavedState {
    fn default() -> Self {
        Self::new()
    }
}

impl SavedState {
    /// TS `initialSaved`.
    pub fn new() -> Self {
        Self {
            source: FeedSource::All,
            posts: Vec::new(),
            next: None,
            status: FeedStatus::Idle,
            error: None,
            picked: Vec::new(),
            generation: 0,
        }
    }

    /// Shows `source` afresh: no posts, no picks, no cursor.
    pub fn select(&mut self, source: FeedSource) {
        *self = Self {
            source,
            generation: self.generation + 1,
            ..Self::new()
        };
    }

    /// Whether the next page may be asked for now.
    pub fn can_load_more(&self) -> bool {
        self.status == FeedStatus::Idle && (self.posts.is_empty() || self.next.is_some())
    }

    /// A page is being asked for (TS `loading`).
    pub fn set_loading(&mut self) {
        self.status = FeedStatus::Loading;
        self.error = None;
    }

    /// The page asked for at `generation` came; a post already shown isn't shown twice.
    pub fn page_arrived(&mut self, generation: u64, page: SavedPage) {
        if generation != self.generation {
            return;
        }
        let mut known: HashSet<String> = self.posts.iter().map(|p| p.id.clone()).collect();
        let fresh = page
            .posts
            .into_iter()
            .filter(|p| known.insert(p.id.clone()));
        self.posts.extend(fresh);
        self.status = if page.next.is_some() {
            FeedStatus::Idle
        } else {
            FeedStatus::End
        };
        self.next = page.next;
    }

    /// The page asked for at `generation` didn't come.
    pub fn page_failed(&mut self, generation: u64, failed: FailedPage) {
        if generation != self.generation {
            return;
        }
        match failed {
            FailedPage::SignedOut => self.status = FeedStatus::SignedOut,
            FailedPage::RateLimited => self.status = FeedStatus::RateLimited,
            FailedPage::Failed { message } => {
                self.status = FeedStatus::Failed;
                self.error = Some(message);
            }
        }
    }

    /// The answer to the page asked for at `generation`, whatever it is.
    pub fn answered(&mut self, generation: u64, answer: SavedPageResult) {
        match answer {
            SavedPageResult::Page { page } => self.page_arrived(generation, page),
            SavedPageResult::SignedOut => self.page_failed(generation, FailedPage::SignedOut),
            SavedPageResult::RateLimited => self.page_failed(generation, FailedPage::RateLimited),
            SavedPageResult::Failed { message } => {
                self.page_failed(generation, FailedPage::Failed { message })
            }
        }
    }

    /// After a failure or Instagram asking to slow down, when the owner asks again.
    pub fn retry(&mut self) {
        if matches!(self.status, FeedStatus::Failed | FeedStatus::RateLimited) {
            self.status = FeedStatus::Idle;
            self.error = None;
        }
    }

    /// Picks the post, or takes it out of the picks.
    pub fn toggle(&mut self, post_id: &str) {
        toggle_in(&mut self.picked, post_id);
    }

    /// The post's place among the picks (0 first), if it is picked.
    pub fn pick_number(&self, post_id: &str) -> Option<usize> {
        self.picked.iter().position(|id| id == post_id)
    }
}

/// Ids in the order they were picked; picking one again takes it out.
pub(crate) fn toggle_in(picked: &mut Vec<String>, id: &str) {
    match picked.iter().position(|p| p == id) {
        Some(at) => {
            picked.remove(at);
        }
        None => picked.push(id.to_string()),
    }
}

/// Whether the backup is one of the profile's parts: its posts' ("sample.user"), highlights' or tagged posts'
/// ("sample.user · Highlights").
pub fn belongs_to(backup: &BackupView, username: &str) -> bool {
    let name = backup.name.to_lowercase();
    let user = username.to_lowercase();
    match backup.kind {
        BackupKind::Profile => name == user,
        BackupKind::Highlights => name == format!("{user} · highlights"),
        BackupKind::Tagged => name == format!("{user} · tagged"),
        BackupKind::Collection => false,
    }
}

/// The screen's backup, when it is the one the panel's backup is a part of: one that never ran, or ran for another
/// profile, isn't.
fn own_screen<'a>(
    backup: &BackupView,
    screen: Option<&'a ScreenBackupView>,
) -> Option<&'a ScreenBackupView> {
    screen.filter(|s| s.ran && belongs_to(backup, &s.username))
}

/// What the backup panel says of a backup's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelState {
    pub state: BackupState,
    pub error: Option<String>,
}

/// What the backup panel says of the backup: its own state, except while the screen's profile backup goes on
/// (between its parts too, when no backup runs: Stop), and how that ended once its last part had finished (stopped
/// between parts, or a later part refused). Only for the screen's own profile's backup: a screen backup refused
/// before it ran, or running for another profile, leaves the panel alone.
pub fn panel_state(backup: &BackupView, screen: Option<&ScreenBackupView>) -> PanelState {
    let own = own_screen(backup, screen);
    let shown = |state, error| PanelState { state, error };
    match own.map(|s| s.state) {
        Some(ScreenBackupState::Running) => return shown(BackupState::Running, None),
        Some(ScreenBackupState::Cancelled) if backup.state == BackupState::Finished => {
            return shown(BackupState::Stopped, None);
        }
        Some(ScreenBackupState::Failed) if backup.state == BackupState::Finished => {
            return shown(BackupState::Failed, own.and_then(|s| s.error.clone()));
        }
        _ => {}
    }
    let error = (backup.state == BackupState::Failed)
        .then(|| backup.error.clone())
        .flatten();
    shown(backup.state, error)
}

/// What the screen's backup warned of beyond the backup's own progress; the part's own warning (shown with it) not
/// twice.
pub fn panel_warnings(backup: &BackupView, screen: Option<&ScreenBackupView>) -> Vec<String> {
    own_screen(backup, screen)
        .map(|s| {
            s.warnings
                .iter()
                .filter(|w| Some(w.as_str()) != backup.warning.as_deref())
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a backup is the unfinished profile list's own: "active" while the list goes on by itself (its slow-down
/// wait runs that profile again), "resumable" when the list's Continue is the one to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    Active,
    Resumable,
}

/// What a backup's panel offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupAction {
    Stop,
    Continue,
    SignIn,
    None,
}

/// What a backup's panel offers: Stop while it runs, sign-in when Instagram signed TurboDL out, else Continue. A
/// backup a profile list goes on with by itself (`listed` active: its slow-down wait) offers no more than Stop.
pub fn backup_action(state: BackupState, listed: Option<Listed>) -> BackupAction {
    if state == BackupState::Running {
        return BackupAction::Stop;
    }
    if listed == Some(Listed::Active) {
        return BackupAction::None;
    }
    match state {
        BackupState::SignedOut => BackupAction::SignIn,
        BackupState::Finished => BackupAction::None,
        _ => BackupAction::Continue,
    }
}
