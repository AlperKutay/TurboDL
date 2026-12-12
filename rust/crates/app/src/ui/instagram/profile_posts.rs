//! A profile's Posts (`ProfileView.tsx`'s `ProfilePosts`): its posts page by page (pinned first, as on Instagram),
//! picked in order and opened in the picker with Next (posts seen signed out are read from their own pages first),
//! and "Back up this profile" with what it saves.

use std::sync::Arc;

use eframe::egui;
use turbodl_core::instagram::backup::{BackupState, BackupView};
use turbodl_core::instagram::backups::BackupPlan;
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::instagram::saved_service::SavedPageResult;

use super::options_confirm::{OptionsConfirm, OptionsEvent};
use super::pictures::Pictures;
use super::post_grid::{self, Feed, GridAction, PICK_BAR_HEIGHT};
use super::state::saved::FeedSource;
use crate::core::{AppCore, Reply};
use crate::ui::modals::{ButtonKind, button};

pub const EMPTY: &str = "No posts yet";
pub const READING_PICKS: &str = "Reading the picked posts…";

/// A profile's feed only.
fn profile_page(
    core: &Arc<AppCore>,
    source: FeedSource,
    cursor: Option<String>,
) -> Reply<SavedPageResult> {
    core.spawn(move |c| async move {
        match source {
            FeedSource::Profile { username } => c.profile_page(&username, cursor).await,
            _ => SavedPageResult::Failed {
                message: "Not a profile's feed.".into(),
            },
        }
    })
}

/// Which of a profile's backups a plan is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanOf {
    Profile,
    Highlights,
}

/// The plan of a profile's backup (`of`), on the core's threads.
pub fn read_plan(core: &Arc<AppCore>, username: &str, of: PlanOf) -> Reply<BackupPlan> {
    let username = username.to_string();
    core.spawn(move |c| async move { plan(&c, &username, of).await })
}

async fn plan(core: &AppCore, username: &str, of: PlanOf) -> BackupPlan {
    match of {
        PlanOf::Profile => core.profile_backup_plan(username).await,
        PlanOf::Highlights => core.highlights_backup_plan(username).await,
    }
}

/// A backup's plan and whether Instagram's session is there (tagged posts need it), read together (TS
/// `askConfirm`).
pub fn ask_confirm(core: &Arc<AppCore>, username: &str, of: PlanOf) -> Reply<(BackupPlan, bool)> {
    let username = username.to_string();
    core.spawn(move |c| async move {
        let (plan, account) = futures_util::join!(plan(&c, &username, of), c.instagram_account());
        (plan, account.signed_in)
    })
}

/// "Continue backup" when an earlier backup stopped before the end: its plan, read again when the backup's state or
/// whether one goes on changes.
#[derive(Default)]
pub struct Resumes {
    pub resumes: bool,
    read_for: Option<(Option<BackupState>, bool)>,
    reply: Option<Reply<BackupPlan>>,
}

impl Resumes {
    pub fn check(
        &mut self,
        backup: Option<&BackupView>,
        backing_up: bool,
        read: impl FnOnce() -> Reply<BackupPlan>,
    ) {
        if let Some(plan) = self.reply.as_mut().and_then(Reply::try_take) {
            self.reply = None;
            self.resumes = plan.resumes;
        }
        let key = (backup.map(|b| b.state), backing_up);
        if self.read_for == Some(key) {
            return;
        }
        self.read_for = Some(key);
        self.reply = Some(read());
    }
}

/// What the side asked of its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideEvent {
    SignIn,
}

/// What the profile's screen draws a side (Posts or Highlights) with.
pub struct SideContext<'a> {
    pub core: &'a Arc<AppCore>,
    pub pictures: &'a Pictures,
    /// The running or last backup.
    pub backup: Option<&'a BackupView>,
    /// A backup runs, or the screen's goes on between its parts.
    pub backing_up: bool,
    /// What the backups' dialogs start from.
    pub save_options: ProfileSaveOptions,
    /// A sign-in is going on.
    pub busy: bool,
}

/// The Posts side's state.
pub struct ProfilePosts {
    username: String,
    /// Seen as signed-out visitors see it.
    limited: bool,
    feed: Feed,
    error: Option<String>,
    ask: Option<Reply<(BackupPlan, bool)>>,
    confirming: Option<OptionsConfirm>,
    resumes: Resumes,
    /// Next's picks being read and opened.
    next: Option<Reply<Result<(), String>>>,
}

impl ProfilePosts {
    pub fn new(username: &str, limited: bool) -> Self {
        Self {
            username: username.to_string(),
            limited,
            feed: Feed::new(
                FeedSource::Profile {
                    username: username.to_string(),
                },
                profile_page,
            ),
            error: None,
            ask: None,
            confirming: None,
            resumes: Resumes::default(),
            next: None,
        }
    }

    fn poll(&mut self, save_options: ProfileSaveOptions) {
        if let Some(answer) = self.next.as_mut().and_then(Reply::try_take) {
            self.next = None;
            match answer {
                Ok(()) => self.feed.state.picked.clear(),
                Err(err) => self.error = Some(err),
            }
        }
        if let Some((plan, signed_in)) = self.ask.as_mut().and_then(Reply::try_take) {
            self.ask = None;
            self.confirming = Some(OptionsConfirm::profile(
                &self.username,
                plan,
                signed_in,
                self.limited,
                save_options,
            ));
        }
    }

    /// Draws the side: its backup button and dialog, the grid and the pick bar.
    pub fn show(&mut self, ui: &mut egui::Ui, cx: &SideContext) -> Option<SideEvent> {
        let SideContext {
            core,
            pictures,
            backup,
            backing_up,
            save_options,
            busy,
        } = *cx;
        self.poll(save_options);
        let mut event = None;
        let username = &self.username;
        self.resumes.check(backup, backing_up, || {
            read_plan(core, username, PlanOf::Profile)
        });
        if !backing_up {
            let label = if self.resumes.resumes {
                "Continue backup"
            } else {
                "Back up this profile"
            };
            if button(ui, label, ButtonKind::Plain, true) && self.ask.is_none() {
                self.ask = Some(ask_confirm(core, &self.username, PlanOf::Profile));
            }
        }
        if let Some(confirming) = &mut self.confirming {
            match confirming.show(ui.ctx(), core, busy) {
                Some(OptionsEvent::Closed) => self.confirming = None,
                Some(OptionsEvent::SignIn) => event = Some(SideEvent::SignIn),
                None => {}
            }
        }
        let height = (ui.available_height() - PICK_BAR_HEIGHT).max(80.0);
        if post_grid::show(ui, core, &mut self.feed, pictures, EMPTY, busy, height)
            == Some(GridAction::SignIn)
        {
            event = Some(SideEvent::SignIn);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let picked = self.feed.state.picked.len();
        let working = self.next.is_some().then_some(READING_PICKS);
        if post_grid::pick_bar(ui, picked, self.error.as_deref(), working) && self.next.is_none() {
            // posts seen signed out are read from their own pages first, which takes a moment each
            self.error = None;
            let (username, ids) = (self.username.clone(), self.feed.state.picked.clone());
            self.next = Some(
                core.spawn(move |c| async move { c.open_profile_picks(&username, ids).await }),
            );
        }
        event
    }
}
