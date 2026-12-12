//! Instagram → Saved (`SavedView.tsx`, `.saved*` in `styles.css`): the account, All and its collections, a grid that
//! loads page by page as it scrolls, posts picked in order and opened in the picker with Next, a collection's backup
//! (its dialog and the backup panel). A fresh screen each time Saved is shown, as the TS view mounts afresh.
//!
//! Every command runs through `AppCore::spawn`; the screen takes the answers as it is drawn.

use std::sync::Arc;

use eframe::egui::{self, CornerRadius, Frame, Label, Margin, RichText, Sense, Stroke, vec2};
use turbodl_core::instagram::backup::{BackupState, BackupView};
use turbodl_core::instagram::backups::{BackupPlan, StartResult};
use turbodl_core::instagram::saved::SavedCollection;
use turbodl_core::instagram::saved_service::{
    CollectionsResult, InstagramAccount, SavedPageResult,
};
use turbodl_core::jobs::screen_job::ScreenBackupState;

use super::NOT_SIGNED_IN;
use super::backup::{self, BackupPanel, Confirm, ConfirmAction, PanelEvent};
use super::grid::paint_cover;
use super::pictures::{COVER, Pictures};
use super::post_grid::{self, Feed, GridAction, PICK_BAR_HEIGHT};
use super::state::saved::{FeedSource, same_feed};
use crate::core::{AppCore, Reply};
use crate::instagram::view::InstagramState;
use crate::ui::modals::{ButtonKind, button, link_button};
use crate::ui::state::UiState;
use crate::ui::theme::{BODY_SIZE, palette_of};

pub const SIGN_IN_PROMPT: &str = "Sign in to Instagram to see your saved posts.";
pub const EMPTY: &str = "Nothing saved here.";
/// Rust only: the session lasts until TurboDL quits (no system keyring keeps it). Not TS copy: the Electron app had
/// no such state to show.
pub const MEMORY_ONLY: &str = "TurboDL can't keep your Instagram sign-in in the system keyring: it lasts until TurboDL quits.";

/// TS `ALL`: there even before the list is read.
fn all() -> SavedCollection {
    SavedCollection {
        id: "all".into(),
        name: "All posts".into(),
        count: None,
        cover: None,
        is_all: true,
    }
}

/// All first, then the account's own collections.
fn with_all(list: Vec<SavedCollection>) -> Vec<SavedCollection> {
    let all = list.iter().find(|c| c.is_all).cloned().unwrap_or_else(all);
    std::iter::once(all)
        .chain(list.into_iter().filter(|c| !c.is_all))
        .collect()
}

fn source_of(c: &SavedCollection) -> FeedSource {
    if c.is_all {
        FeedSource::All
    } else {
        FeedSource::Collection { id: c.id.clone() }
    }
}

/// Saved's feeds only; a grid here never shows a profile.
fn saved_page(
    core: &Arc<AppCore>,
    source: FeedSource,
    cursor: Option<String>,
) -> Reply<SavedPageResult> {
    let source = source.saved();
    core.spawn(move |c| async move {
        match source {
            Some(source) => c.saved_page(source, cursor).await,
            None => SavedPageResult::Failed {
                message: "Not a saved feed.".into(),
            },
        }
    })
}

/// The account and its collections being read (TS `refresh`): who, then the collections known, then fresh ones.
enum Refresh {
    Account(Reply<InstagramAccount>),
    Kept(Reply<CollectionsResult>),
    Fresh(Reply<CollectionsResult>),
}

/// The Saved screen.
pub struct SavedScreen {
    /// `None` until the account is known ("Loading…").
    account: Option<InstagramAccount>,
    collections: Vec<SavedCollection>,
    /// Rust only: why the saved page couldn't be opened (no browser), the list kept as it was.
    collections_error: Option<String>,
    refresh: Option<Refresh>,
    feed: Feed,
    error: Option<String>,
    busy: bool,
    sign_in: Option<Reply<Result<bool, String>>>,
    sign_out: Option<Reply<Result<(), String>>>,
    next: Option<Reply<Result<(), String>>>,
    /// The collection whose backup is being confirmed, and its plan once read.
    confirming: Option<(SavedCollection, Option<BackupPlan>)>,
    ask: Option<Reply<BackupPlan>>,
    start: Option<Reply<StartResult>>,
    /// "Continue backup": an earlier backup of the collection shown stopped before the end.
    resumes: bool,
    /// The collection shown and the backup's state `resumes` was read for.
    resumes_for: Option<(Option<String>, Option<BackupState>)>,
    resumes_reply: Option<Reply<BackupPlan>>,
    panel: BackupPanel,
    account_reply: Option<Reply<InstagramAccount>>,
}

impl SavedScreen {
    /// The screen as Saved shows: the account being read.
    pub fn new(core: &Arc<AppCore>) -> Self {
        let mut screen = Self {
            account: None,
            collections: vec![all()],
            collections_error: None,
            refresh: None,
            feed: Feed::new(FeedSource::All, saved_page),
            error: None,
            busy: false,
            sign_in: None,
            sign_out: None,
            next: None,
            confirming: None,
            ask: None,
            start: None,
            resumes: false,
            resumes_for: None,
            resumes_reply: None,
            panel: BackupPanel::default(),
            account_reply: None,
        };
        screen.refresh(core);
        screen
    }

    fn refresh(&mut self, core: &Arc<AppCore>) {
        self.refresh = Some(Refresh::Account(
            core.spawn(|c| async move { c.instagram_account().await }),
        ));
    }

    fn take_collections(&mut self, answer: CollectionsResult) {
        if let CollectionsResult::List { list, error } = answer {
            self.collections = with_all(list);
            self.collections_error = error;
        }
    }

    /// Takes the answers that came and starts what follows from them.
    fn poll(&mut self, core: &Arc<AppCore>) {
        self.refresh = match self.refresh.take() {
            Some(Refresh::Account(mut reply)) => match reply.try_take() {
                Some(account) => {
                    let signed_in = account.signed_in;
                    self.account = Some(account);
                    signed_in.then(|| {
                        Refresh::Kept(
                            core.spawn(|c| async move { c.saved_collections(false).await }),
                        )
                    })
                }
                None => Some(Refresh::Account(reply)),
            },
            Some(Refresh::Kept(mut reply)) => match reply.try_take() {
                Some(answer) => {
                    self.take_collections(answer);
                    Some(Refresh::Fresh(
                        core.spawn(|c| async move { c.saved_collections(true).await }),
                    ))
                }
                None => Some(Refresh::Kept(reply)),
            },
            Some(Refresh::Fresh(mut reply)) => match reply.try_take() {
                Some(answer) => {
                    self.take_collections(answer);
                    None
                }
                None => Some(Refresh::Fresh(reply)),
            },
            None => None,
        };
        if let Some(account) = self.account_reply.as_mut().and_then(Reply::try_take) {
            self.account_reply = None;
            self.account = Some(account);
        }
        if let Some(answer) = self.sign_in.as_mut().and_then(Reply::try_take) {
            self.sign_in = None;
            self.busy = false;
            match answer {
                Ok(true) => {
                    self.error = None;
                    let source = self.feed.state.source.clone();
                    self.feed.select(source);
                    self.refresh(core);
                }
                Ok(false) => self.error = Some(NOT_SIGNED_IN.into()),
                Err(err) => self.error = Some(err),
            }
        }
        if let Some(answer) = self.sign_out.as_mut().and_then(Reply::try_take) {
            self.sign_out = None;
            self.account = Some(InstagramAccount {
                signed_in: false,
                username: None,
            });
            self.collections = vec![all()];
            self.collections_error = None;
            self.feed.select(FeedSource::All);
            // Rust only: a file or the key that couldn't be removed
            self.error = answer.err();
        }
        if let Some(answer) = self.next.as_mut().and_then(Reply::try_take) {
            self.next = None;
            match answer {
                Ok(()) => self.feed.state.picked.clear(),
                Err(err) => self.error = Some(err),
            }
        }
        if let Some(plan) = self.ask.as_mut().and_then(Reply::try_take) {
            self.ask = None;
            if let Some((_, slot)) = &mut self.confirming {
                *slot = Some(plan);
            }
        }
        if let Some(answer) = self.start.as_mut().and_then(Reply::try_take) {
            self.start = None;
            if let StartResult::Refused { error, .. } = answer {
                self.error = Some(error);
            }
        }
        if let Some(plan) = self.resumes_reply.as_mut().and_then(Reply::try_take) {
            self.resumes_reply = None;
            self.resumes = plan.resumes;
        }
    }

    /// The collection shown, when it is one of the account's own (not All).
    fn shown(&self) -> Option<SavedCollection> {
        match &self.feed.state.source {
            FeedSource::Collection { id } => self
                .collections
                .iter()
                .find(|c| !c.is_all && &c.id == id)
                .cloned(),
            _ => None,
        }
    }

    /// "Continue backup" when an earlier backup of the collection shown stopped before the end: read again when
    /// another collection shows or the backup's state changes.
    fn check_resumes(&mut self, core: &Arc<AppCore>, backup: Option<&BackupView>) {
        let key = (self.shown().map(|c| c.id), backup.map(|b| b.state));
        if self.resumes_for.as_ref() == Some(&key) {
            return;
        }
        self.resumes = false;
        self.resumes_reply = key
            .0
            .clone()
            .map(|id| core.spawn(move |c| async move { c.backup_plan(&id).await }));
        self.resumes_for = Some(key);
    }

    /// Draws Saved: the account, the collections, the backup panel, the grid and the pick bar; the session, the
    /// backup, the screens' job and the profile list as `state` holds them.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
    ) {
        self.poll(core);
        let p = palette_of(ui);
        Frame::new()
            .inner_margin(Margin {
                left: 16,
                right: 16,
                top: 12,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing.y = 10.0;
                let Some(account) = self.account.clone() else {
                    ui.label(RichText::new("Loading…").color(p.muted));
                    return;
                };
                if !account.signed_in {
                    self.signed_out(ui, core, &state.instagram);
                    return;
                }
                self.signed_in(ui, core, pictures, &account, state);
            });
    }

    /// The sign-in prompt (`.saved-empty`).
    fn signed_out(&mut self, ui: &mut egui::Ui, core: &Arc<AppCore>, session: &InstagramState) {
        let p = palette_of(ui);
        ui.add_space(12.0);
        ui.label(RichText::new(SIGN_IN_PROMPT).color(p.text));
        if let Some(note) = &session.session_note {
            ui.add(Label::new(RichText::new(note).color(p.warn)).wrap());
        }
        if button(ui, "Sign in to Instagram", ButtonKind::Primary, !self.busy) {
            self.start_sign_in(core);
        }
        if let Some(error) = &self.error {
            ui.add(Label::new(RichText::new(error).color(p.danger)).wrap());
        }
    }

    fn start_sign_in(&mut self, core: &Arc<AppCore>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.sign_in = Some(core.spawn(|c| async move { c.instagram_sign_in(None).await }));
    }

    fn signed_in(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        account: &InstagramAccount,
        state: &UiState,
    ) {
        let p = palette_of(ui);
        let session = &state.instagram;
        let backup = state.instagram_backup.as_ref();
        let screen = state.screen_backup.as_ref();
        let list = state.profile_list.as_ref();
        // .saved-head
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let who = match &account.username {
                Some(name) => format!("Signed in as @{name}"),
                None => "Signed in to Instagram".to_string(),
            };
            ui.label(RichText::new(who).color(p.muted));
            if link_button(ui, "Sign out") && self.sign_out.is_none() {
                self.sign_out = Some(core.spawn(|c| async move { c.instagram_sign_out().await }));
            }
        });
        // Rust only: why the kept session couldn't be read or kept, else that it lasts until TurboDL quits
        if let Some(note) = &session.session_note {
            ui.add(Label::new(RichText::new(note).color(p.warn)).wrap());
        } else if session.memory_only {
            ui.add(Label::new(RichText::new(MEMORY_ONLY).color(p.muted)).wrap());
        }
        self.tabs(ui, pictures);
        if let Some(error) = &self.collections_error {
            ui.add(Label::new(RichText::new(error).color(p.danger)).wrap());
        }
        if let Some(backup) = backup
            && self
                .panel
                .show(ui, core, pictures, backup, screen, list, None)
                == Some(PanelEvent::SignedIn)
        {
            self.account_reply = Some(core.spawn(|c| async move { c.instagram_account().await }));
        }
        self.check_resumes(core, backup);
        let running = backup.is_some_and(|b| b.state == BackupState::Running)
            || screen.is_some_and(|s| s.state == ScreenBackupState::Running);
        if let Some(shown) = self.shown()
            && !running
        {
            let label = if self.resumes {
                "Continue backup"
            } else {
                "Back up this collection"
            };
            if button(ui, label, ButtonKind::Plain, true) && self.ask.is_none() {
                let id = shown.id.clone();
                self.ask = Some(core.spawn(move |c| async move { c.backup_plan(&id).await }));
                self.confirming = Some((shown, None));
            }
        }
        self.confirm(ui.ctx(), core);
        let height = (ui.available_height() - PICK_BAR_HEIGHT).max(80.0);
        let busy = self.busy;
        if post_grid::show(ui, core, &mut self.feed, pictures, EMPTY, busy, height)
            == Some(GridAction::SignIn)
        {
            self.start_sign_in(core);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let picked = self.feed.state.picked.len();
        if post_grid::pick_bar(ui, picked, self.error.as_deref(), None) && self.next.is_none() {
            self.error = None;
            let ids = self.feed.state.picked.clone();
            self.next = Some(core.spawn(move |c| async move { c.open_saved_picks(ids).await }));
        }
    }

    /// The backup's confirmation, once its plan is read.
    fn confirm(&mut self, ctx: &egui::Context, core: &Arc<AppCore>) {
        let Some((collection, Some(plan))) = &self.confirming else {
            return;
        };
        let title = format!("Back up {}", collection.name);
        let folder = format!("Instagram › Saved › {}", collection.name);
        let action = backup::confirm(
            ctx,
            &Confirm {
                title: &title,
                folder: &folder,
                place: None,
                unit: "posts",
                plan,
                note: None,
                start_blocked: None,
                starting: false,
                error: None,
            },
        );
        match action {
            Some(ConfirmAction::Start) => {
                let id = collection.id.clone();
                self.confirming = None;
                self.start = Some(core.spawn(move |c| async move { c.start_backup(&id).await }));
            }
            Some(ConfirmAction::Close) => self.confirming = None,
            None => {}
        }
    }

    /// `.saved-collections`: All and the account's collections as tabs, side by side, scrolling across.
    fn tabs(&mut self, ui: &mut egui::Ui, pictures: &Pictures) {
        let mut chosen = None;
        egui::ScrollArea::horizontal()
            .id_salt("saved-collections")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for c in &self.collections {
                        let selected = same_feed(&source_of(c), &self.feed.state.source);
                        if collection_tab(ui, pictures, c, selected) {
                            chosen = Some(c.clone());
                        }
                    }
                });
                ui.add_space(4.0);
            });
        if let Some(c) = chosen {
            let source = source_of(&c);
            if !same_feed(&source, &self.feed.state.source) {
                self.feed.select(source);
            }
        }
    }
}

/// `.saved-collection`: its cover (32), name ("Untitled" without one) and count; accent when selected. True when
/// clicked.
fn collection_tab(
    ui: &mut egui::Ui,
    pictures: &Pictures,
    c: &SavedCollection,
    selected: bool,
) -> bool {
    let p = palette_of(ui);
    let name = if c.name.is_empty() {
        "Untitled".to_string()
    } else {
        c.name.clone()
    };
    let name_galley =
        ui.painter()
            .layout_no_wrap(name.clone(), egui::FontId::proportional(BODY_SIZE), p.text);
    let count_galley = c.count.map(|n| {
        ui.painter()
            .layout_no_wrap(n.to_string(), egui::FontId::proportional(12.0), p.muted)
    });
    let count_width = count_galley.as_ref().map_or(0.0, |g| g.size().x + 8.0);
    let size = vec2(
        4.0 + 32.0 + 8.0 + name_galley.size().x + count_width + 10.0,
        42.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, &name));
    if ui.is_rect_visible(rect) {
        let (fill, stroke) = if selected {
            (p.accent_soft, p.accent)
        } else {
            (p.panel, p.border)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(10),
            fill,
            Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        let cover = egui::Rect::from_min_size(rect.min + vec2(5.0, 5.0), vec2(32.0, 32.0));
        let texture = c
            .cover
            .as_deref()
            .and_then(|url| pictures.get(ui.ctx(), url, COVER));
        paint_cover(
            ui,
            cover,
            CornerRadius::same(6),
            texture.as_ref(),
            p.panel_2,
        );
        let mid = rect.center().y;
        let x = cover.right() + 8.0;
        let name_pos = egui::pos2(x, mid - name_galley.size().y / 2.0);
        let name_width = name_galley.size().x;
        ui.painter().galley(name_pos, name_galley, p.text);
        if let Some(count) = count_galley {
            let pos = egui::pos2(x + name_width + 8.0, mid - count.size().y / 2.0);
            ui.painter().galley(pos, count, p.muted);
        }
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}
