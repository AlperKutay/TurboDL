//! The Instagram picker window (`InstagramWindow.tsx`, `.dialog.instagram` in `dialogs.css`): a post's, story's or
//! highlight's photos and videos, read from its page (or come with picks made in Saved or on a profile): click to
//! pick (numbered), hold to see one large; nothing picked downloads them all. It is a kind of confirmation window
//! (`confirm_window.rs`): closing it cancels, and its commands run through `AppCore::spawn`.
//!
//! [`PickerForm`] is the window's state without egui; [`PickerWindow`] adds the commands in flight.

use std::sync::Arc;

use eframe::egui::{
    self, Align, CornerRadius, Frame, Key, Label, Layout, Margin, RichText, Sense, vec2,
};
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::manager::Mode;

use super::grid::{self, BadgeAt, PressPreview, Tile};
use super::pictures::Pictures;
use super::{NOT_SIGNED_IN, PICK_HINT};
use crate::core::{AppCore, Reply};
use crate::instagram::view::InstagramFindResult;
use crate::pending::PendingInstagram;
use crate::ui::confirm_window::StateIds;
use crate::ui::fonts;
use crate::ui::icons::{self, IconName};
use crate::ui::modals::{ButtonKind, button, error_text, link_button, link_button_enabled};
use crate::ui::theme::{paint_gradient, palette_of};

/// `windows.ts` `openDialog` for Instagram.
pub const TITLE: &str = "Instagram";
pub const SIZE: [f32; 2] = [920.0, 660.0];

pub const READING: &str = "Reading Instagram…";
pub const GONE: &str = "This request no longer exists.";
pub const NOTHING: &str = "Nothing to download on this page.";
pub const CHECK_PAGE: &str = "Instagram wants to check it's you before it shows this page.";
pub const SIGNED_IN_ONLY: &str = "Instagram shows this only to signed-in visitors. Sign in to read it, or, if you are \
                                  signed in in your browser, use “Open in TurboDL” there.";

/// TS `TITLES`: the heading of a link's picker.
pub fn heading(link: &InstagramLink) -> &'static str {
    match link {
        InstagramLink::Post { .. } => "Instagram post",
        InstagramLink::Story { .. } => "Instagram story",
        InstagramLink::Highlight { .. } => "Instagram highlight",
        InstagramLink::Profile { .. } => "Instagram profile",
        InstagramLink::Saved { .. } => "Instagram saved posts",
    }
}

/// What a tile (`large` false) and the large preview show: the photo itself, or a video's cover.
pub fn picture(item: &InstagramItem, large: bool) -> Option<&str> {
    match item.kind {
        InstagramMediaKind::Image if large => Some(&item.url),
        InstagramMediaKind::Image => Some(item.thumbnail.as_deref().unwrap_or(&item.url)),
        InstagramMediaKind::Video => item.thumbnail.as_deref(),
    }
}

/// A command the form wants run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerCommand {
    /// Read the page (again).
    Find,
    /// Instagram's sign-in, on the check page the page landed on if any.
    SignIn,
    /// Download the picked items (none picked: all).
    Confirm { picked: Vec<usize>, mode: Mode },
}

/// The page's answer, or that it is being read.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    Loading,
    Answer(InstagramFindResult),
}

/// The picker's state.
#[derive(Debug, Clone)]
pub struct PickerForm {
    pending: PendingInstagram,
    pub found: Found,
    /// Item indices, in the order they were picked.
    pub picked: Vec<usize>,
    pub preview: PressPreview<usize>,
    busy: bool,
    pub error: Option<String>,
    commands: Vec<PickerCommand>,
    /// The widget state this form leaves in egui's memory.
    pub(crate) owned: StateIds,
}

impl PickerForm {
    /// The picker as it opens: the page being read.
    pub fn new(pending: PendingInstagram) -> Self {
        let mut form = Self {
            pending,
            found: Found::Loading,
            picked: Vec::new(),
            preview: PressPreview::default(),
            busy: false,
            error: None,
            commands: Vec::new(),
            owned: StateIds::default(),
        };
        form.find();
        form
    }

    pub fn pending_id(&self) -> &str {
        &self.pending.pending_id
    }

    pub fn page_url(&self) -> &str {
        &self.pending.page_url
    }

    pub fn heading(&self) -> &'static str {
        heading(&self.pending.link)
    }

    /// The items read, none while reading or when there are none.
    pub fn items(&self) -> &[InstagramItem] {
        match &self.found {
            Found::Answer(InstagramFindResult::Items { items }) => items,
            _ => &[],
        }
    }

    /// TS `find`: reads the page (again).
    pub fn find(&mut self) {
        self.found = Found::Loading;
        self.error = None;
        self.commands.push(PickerCommand::Find);
    }

    pub fn found(&mut self, answer: InstagramFindResult) {
        self.found = Found::Answer(answer);
    }

    /// Picks the item, or takes it out of the picks.
    pub fn toggle(&mut self, index: usize) {
        match self.picked.iter().position(|&i| i == index) {
            Some(at) => {
                self.picked.remove(at);
            }
            None => self.picked.push(index),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Sign in (or continue on Instagram's check page).
    pub fn sign_in(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.commands.push(PickerCommand::SignIn);
    }

    /// The sign-in's answer: signed in, the page is read again; else why not.
    pub fn signed_in(&mut self, answer: Result<bool, String>) {
        self.busy = false;
        match answer {
            Ok(true) => self.find(),
            Ok(false) => self.error = Some(NOT_SIGNED_IN.into()),
            Err(err) => self.error = Some(err),
        }
    }

    /// Download now / later: items there and no answer awaited.
    pub fn can_submit(&self) -> bool {
        !self.busy && !self.items().is_empty()
    }

    /// Asks for the picked items (all when none) to be downloaded in `mode`.
    pub fn submit(&mut self, mode: Mode) {
        if !self.can_submit() {
            return;
        }
        self.busy = true;
        self.error = None;
        self.commands.push(PickerCommand::Confirm {
            picked: self.picked.clone(),
            mode,
        });
    }

    /// The core's answer to a download: `true` when the window closes, else its error is shown.
    pub fn finish(&mut self, result: Result<(), String>) -> bool {
        match result {
            Ok(()) => true,
            Err(err) => {
                self.error = Some(err);
                self.busy = false;
                false
            }
        }
    }

    /// The main button's words.
    pub fn download_label(&self) -> String {
        if self.picked.is_empty() {
            format!("Download all {}", self.items().len())
        } else {
            format!("Download {}", self.picked.len())
        }
    }

    /// The commands asked for since the last call.
    pub fn take_commands(&mut self) -> Vec<PickerCommand> {
        std::mem::take(&mut self.commands)
    }
}

/// What the window asked for besides what changes the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerAction {
    Cancel,
    /// The request is gone: close.
    Close,
}

/// The picker's form and the commands it waits for.
pub struct PickerWindow {
    pub form: PickerForm,
    find: Option<Reply<InstagramFindResult>>,
    sign_in: Option<Reply<Result<bool, String>>>,
    confirm: Option<Reply<Result<(), String>>>,
}

/// What [`PickerWindow::poll`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Polled {
    /// An answer came: the window is to be repainted.
    pub changed: bool,
    /// The download was taken: the window closes.
    pub done: bool,
}

impl PickerWindow {
    pub fn new(pending: PendingInstagram) -> Self {
        Self {
            form: PickerForm::new(pending),
            find: None,
            sign_in: None,
            confirm: None,
        }
    }

    /// Starts the commands the form asked for. A new read replaces one in flight (the core calls the old one off).
    pub fn start_commands(&mut self, core: &Arc<AppCore>) {
        for command in self.form.take_commands() {
            let id = self.form.pending_id().to_string();
            match command {
                PickerCommand::Find => {
                    self.find =
                        Some(core.spawn(move |c| async move { c.find_instagram(&id).await }));
                }
                PickerCommand::SignIn => {
                    self.sign_in = Some(
                        core.spawn(move |c| async move { c.instagram_sign_in(Some(&id)).await }),
                    );
                }
                PickerCommand::Confirm { picked, mode } => {
                    self.confirm = Some(core.spawn(move |c| async move {
                        c.confirm_instagram(&id, picked, mode).await
                    }));
                }
            }
        }
    }

    /// Takes the answers that came.
    pub fn poll(&mut self) -> Polled {
        let mut polled = Polled::default();
        if let Some(answer) = self.find.as_mut().and_then(Reply::try_take) {
            self.find = None;
            self.form.found(answer);
            polled.changed = true;
        }
        if let Some(answer) = self.sign_in.as_mut().and_then(Reply::try_take) {
            self.sign_in = None;
            self.form.signed_in(answer);
            polled.changed = true;
        }
        if let Some(answer) = self.confirm.as_mut().and_then(Reply::try_take) {
            self.confirm = None;
            polled.changed = true;
            polled.done = self.form.finish(answer);
        }
        polled
    }
}

/// `.dialog-icon` with the image icon.
fn dialog_icon(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
    paint_gradient(ui, rect, CornerRadius::same(10), 1.0);
    let inner = egui::Rect::from_center_size(rect.center(), vec2(22.0, 22.0));
    icons::image(IconName::Image, 22.0, egui::Color32::WHITE).paint_at(ui, inner);
}

/// Draws the window's contents; what was asked of the window.
pub fn draw(ui: &mut egui::Ui, form: &mut PickerForm, pictures: &Pictures) -> Option<PickerAction> {
    let p = palette_of(ui);
    let mut action = None;
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        action = Some(PickerAction::Cancel);
    }
    let gone = matches!(form.found, Found::Answer(InstagramFindResult::Gone));
    let footer_salt = ("instagram-actions", form.pending_id().to_string());
    form.owned.record(ui.scope_id().with(&footer_salt));
    let footer = egui::Panel::bottom(footer_salt)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(p.panel).inner_margin(Margin {
            left: 20,
            right: 20,
            top: 12,
            bottom: 16,
        }))
        .show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if gone {
                    return button(ui, "Close", ButtonKind::Plain, true)
                        .then_some(PickerAction::Close);
                }
                let ready = form.can_submit();
                if button(ui, &form.download_label(), ButtonKind::Primary, ready) {
                    form.submit(Mode::Now);
                }
                if button(ui, "Download later", ButtonKind::Plain, ready) {
                    form.submit(Mode::Later);
                }
                button(ui, "Cancel", ButtonKind::Plain, !form.is_busy())
                    .then_some(PickerAction::Cancel)
            })
            .inner
        })
        .inner;
    egui::CentralPanel::no_frame()
        .frame(Frame::new().fill(p.panel).inner_margin(Margin {
            left: 20,
            right: 20,
            top: 18,
            bottom: 0,
        }))
        .show(ui, |ui| {
            let id = form.pending_id().to_string();
            ui.push_id(id, |ui| body(ui, form, pictures));
        });
    let large = form
        .preview
        .viewing()
        .and_then(|&i| form.items().get(i))
        .and_then(|item| picture(item, true))
        .map(str::to_string);
    if let Some(url) = large {
        grid::large_preview(ui.ctx(), pictures, &url);
    }
    action.or(footer)
}

/// Everything above the buttons.
fn body(ui: &mut egui::Ui, form: &mut PickerForm, pictures: &Pictures) {
    let p = palette_of(ui);
    ui.spacing_mut().item_spacing.y = 0.0;
    if matches!(form.found, Found::Answer(InstagramFindResult::Gone)) {
        ui.label(RichText::new(GONE).color(p.text));
        return;
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        dialog_icon(ui);
        ui.vertical(|ui| {
            ui.add(
                Label::new(
                    RichText::new(form.heading())
                        .font(fonts::bold(16.0))
                        .color(p.text),
                )
                .wrap(),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(RichText::new(form.page_url()).size(12.0).color(p.muted))
                    .wrap()
                    .selectable(true),
            )
            .on_hover_text(form.page_url());
        });
    });
    ui.add_space(16.0);
    match form.found.clone() {
        Found::Loading => spinner_line(ui, READING),
        Found::Answer(InstagramFindResult::SignedOut { at }) => {
            let (text, label) = if at.is_some() {
                (CHECK_PAGE, "Continue on Instagram")
            } else {
                (SIGNED_IN_ONLY, "Sign in to Instagram")
            };
            ui.add(Label::new(RichText::new(text).color(p.text)).wrap());
            ui.add_space(10.0);
            if button(ui, label, ButtonKind::Primary, !form.is_busy()) {
                form.sign_in();
            }
            ui.add_space(12.0);
        }
        Found::Answer(InstagramFindResult::Nothing) => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(RichText::new(format!("{NOTHING} ")).color(p.muted));
                if link_button(ui, "Try again") {
                    form.find();
                }
                ui.label(RichText::new(" · ").color(p.muted));
                if link_button_enabled(ui, "Sign in again", !form.is_busy()) {
                    form.sign_in();
                }
            });
            ui.add_space(12.0);
        }
        // Rust only: no page could be opened (no browser): the reason as the core gives it
        Found::Answer(InstagramFindResult::Failed { message }) => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(RichText::new(format!("{message} ")).color(p.danger));
                if link_button(ui, "Try again") {
                    form.find();
                }
            });
            ui.add_space(12.0);
        }
        Found::Answer(InstagramFindResult::Items { .. } | InstagramFindResult::Gone) => {}
    }
    if !form.items().is_empty() {
        let hint_height = 26.0;
        let error_height = if form.error.is_some() { 28.0 } else { 0.0 };
        let height = (ui.available_height() - hint_height - error_height).max(60.0);
        let shown = egui::ScrollArea::vertical()
            .id_salt("instagram-items")
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| items_grid(ui, form, pictures));
        // its scroll state goes with the window
        form.owned.record(shown.id);
        ui.add_space(8.0);
        ui.label(RichText::new(PICK_HINT).color(p.muted));
        ui.add_space(8.0);
    }
    if let Some(error) = form.error.clone() {
        error_text(ui, &error);
    }
}

/// `.muted.spinner`: a turning ring, then the text.
pub(crate) fn spinner_line(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add(egui::Spinner::new().size(12.0).color(p.accent));
        ui.label(RichText::new(text).color(p.muted));
    });
    ui.add_space(12.0);
}

/// The items as tiles: click to pick (numbered), hold to see one large.
fn items_grid(ui: &mut egui::Ui, form: &mut PickerForm, pictures: &Pictures) {
    let (count, side) = grid::columns(ui.available_width());
    let items = form.items().to_vec();
    let mut toggled = None;
    for (r, row) in items.chunks(count).enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = grid::GAP;
            for (c, item) in row.iter().enumerate() {
                let i = r * count + c;
                let badges = match item.kind {
                    InstagramMediaKind::Video => vec![(
                        match item.duration {
                            Some(d) => format!("▶ {}", grid::video_length(d)),
                            None => "▶ Video".into(),
                        },
                        BadgeAt::Bottom,
                    )],
                    InstagramMediaKind::Image => Vec::new(),
                };
                let tile = Tile {
                    label: format!("Item {}", i + 1),
                    picture: picture(item, false),
                    pick: form.picked.iter().position(|&p| p == i),
                    badges,
                };
                let response = grid::tile(ui, side, &tile, pictures);
                if grid::pressed(ui, &response, &i, &mut form.preview) {
                    toggled = Some(i);
                }
            }
        });
        ui.add_space(grid::GAP);
    }
    grid::tick(ui, &mut form.preview);
    if let Some(i) = toggled {
        form.toggle(i);
    }
}
