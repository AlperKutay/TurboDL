//! The "Download video" window (`MediaWindow.tsx`, `.dialog` / `.choice` in `dialogs.css`): a
//! video page waiting for the user's choice. It lists the media the extension found on the page
//! (an HLS or DASH item reads its qualities when chosen), the page's qualities from yt-dlp (with
//! "Get qualities" when there are items, at once when there are none), the folder, and Download
//! now / Download later / Cancel. It is a kind of confirmation window (`confirm_window.rs`):
//! closing it cancels, and every probe runs through `AppCore::spawn` so no frame waits.
//!
//! [`MediaForm`] is the window's state without egui; [`MediaWindow`] adds the commands in flight.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Align, CornerRadius, CursorIcon, Frame, Key, Label, Layout, Margin, RichText, Sense,
    Stroke, vec2,
};
use turbodl_core::format::format_size;
use turbodl_core::model::{
    DecisionMode, FormatsResult, MediaChoice, MediaDecision, MediaFormatOption, MediaItem,
    MediaKind, PendingMedia,
};
use url::Url;

use super::confirm_window::StateIds;
use super::fonts;
use super::icons::{self, IconName};
use super::modals::{ButtonKind, button, error_text, input};
use super::model::describe_media;
use super::theme::{BODY_SIZE, paint_gradient, palette_of};
use crate::core::{AppCore, Reply};

/// `windows.ts` `openDialog` for a video page.
pub const TITLE: &str = "Download video";
pub const SIZE: [f32; 2] = [640.0, 560.0];

pub const ITEMS_HEADING: &str = "Media found on the page";
pub const QUALITY_HEADING: &str = "Choose quality";
pub const GET_QUALITIES: &str = "Get qualities";
pub const TRY_AGAIN: &str = "Try again";
pub const READING_QUALITIES: &str = "Reading qualities…";
pub const INSPECTING: &str = "Inspecting the page… The first time this can take a while because \
                              the video tools are downloaded.";
pub const USED_LOGIN: &str = "Your browser session is used for this video.";

/// TS `shortUrl`: host and path, a path over 48 characters cut to 45 and "…"; what doesn't parse
/// stays as it is.
pub fn short_url(url: &str) -> String {
    let Ok(u) = Url::parse(url) else {
        return url.to_string();
    };
    let path = u.path();
    let path = if path.chars().count() > 48 {
        format!("{}…", path.chars().take(45).collect::<String>())
    } else {
        path.to_string()
    };
    format!("{}{path}", u.host_str().unwrap_or_default())
}

/// Qualities being read, read, or not readable (TS `FormatsState` past `idle`).
#[derive(Debug, Clone, PartialEq)]
pub enum Qualities {
    Loading,
    Done {
        title: String,
        options: Vec<MediaFormatOption>,
        used_login: bool,
    },
    Error(String),
}

impl Qualities {
    fn from_result(result: FormatsResult) -> Self {
        match result {
            FormatsResult::Ok {
                title,
                options,
                used_login,
            } => Qualities::Done {
                title,
                options,
                used_login,
            },
            FormatsResult::Err { error } => Qualities::Error(error),
        }
    }

    fn first_option(&self) -> Option<MediaFormatOption> {
        match self {
            Qualities::Done { options, .. } => options.first().cloned(),
            _ => None,
        }
    }
}

/// A probe the form wants run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// The page's qualities through yt-dlp (`probeMediaFormats`).
    Formats,
    /// The qualities of the captured HLS/DASH item at this index (`probeStream`).
    Stream(usize),
}

/// The window's state.
#[derive(Debug, Clone)]
pub struct MediaForm {
    pending: PendingMedia,
    pub dir: String,
    choice: Option<MediaChoice>,
    /// The page's qualities; `None` until asked for (TS `idle`).
    formats: Option<Qualities>,
    /// Each stream item's qualities, by index, once asked for.
    streams: BTreeMap<usize, Qualities>,
    /// Probes to start, oldest first.
    probes: Vec<Probe>,
    busy: bool,
    pub error: Option<String>,
    picking: bool,
    /// The widget state this form leaves in egui's memory.
    pub(crate) owned: StateIds,
}

impl MediaForm {
    /// The form as the window opens: the first item chosen (its qualities read if it is a
    /// stream), or, with no items, the page's qualities asked for at once.
    pub fn new(pending: PendingMedia) -> Self {
        let mut form = Self {
            dir: pending.default_dir.clone(),
            pending,
            choice: None,
            formats: None,
            streams: BTreeMap::new(),
            probes: Vec::new(),
            busy: false,
            error: None,
            picking: false,
            owned: StateIds::default(),
        };
        if form.pending.items.is_empty() {
            form.load_formats();
        } else {
            form.choice = Some(MediaChoice::Item {
                index: 0,
                option: None,
            });
            if form.is_stream(0) {
                form.load_stream(0);
            }
        }
        form
    }

    pub fn pending_id(&self) -> &str {
        &self.pending.pending_id
    }

    pub fn page_url(&self) -> &str {
        &self.pending.page_url
    }

    pub fn items(&self) -> &[MediaItem] {
        &self.pending.items
    }

    /// The heading: the page's title from yt-dlp, else the one the browser gave, else
    /// "Download video".
    pub fn title(&self) -> &str {
        match &self.formats {
            Some(Qualities::Done { title, .. }) => title,
            _ if !self.pending.title.is_empty() => &self.pending.title,
            _ => TITLE,
        }
    }

    pub fn is_stream(&self, index: usize) -> bool {
        self.pending
            .items
            .get(index)
            .is_some_and(|m| matches!(m.kind, MediaKind::Hls | MediaKind::Dash))
    }

    /// `.choice-main`, `.choice-meta` and `.choice-url` of the item at `index`.
    pub fn item_texts(&self, index: usize) -> (String, String, String) {
        let item = &self.pending.items[index];
        let size = match item.size {
            Some(size) if size > 0 => format_size(Some(size)),
            _ => String::new(),
        };
        (describe_media(item), size, short_url(&item.url))
    }

    pub fn formats(&self) -> Option<&Qualities> {
        self.formats.as_ref()
    }

    pub fn stream(&self, index: usize) -> Option<&Qualities> {
        self.streams.get(&index)
    }

    /// What is chosen; nothing yet while the page's qualities load with no items.
    pub fn choice(&self) -> Option<&MediaChoice> {
        self.choice.as_ref()
    }

    pub fn is_item_chosen(&self, index: usize) -> bool {
        matches!(self.choice, Some(MediaChoice::Item { index: i, .. }) if i == index)
    }

    pub fn is_quality_chosen(&self, index: usize, option_id: &str) -> bool {
        matches!(&self.choice, Some(MediaChoice::Item { index: i, option: Some(o) })
            if *i == index && o.id == option_id)
    }

    pub fn is_format_chosen(&self, option_id: &str) -> bool {
        matches!(&self.choice, Some(MediaChoice::Format { option }) if option.id == option_id)
    }

    /// "Get qualities" / "Try again": reads the page's qualities (again).
    pub fn load_formats(&mut self) {
        self.formats = Some(Qualities::Loading);
        self.probes.push(Probe::Formats);
    }

    fn load_stream(&mut self, index: usize) {
        self.streams.insert(index, Qualities::Loading);
        self.probes.push(Probe::Stream(index));
    }

    /// The page's qualities came: the best one is chosen unless something already is.
    pub fn formats_answer(&mut self, result: FormatsResult) {
        let qualities = Qualities::from_result(result);
        if self.choice.is_none()
            && let Some(option) = qualities.first_option()
        {
            self.choice = Some(MediaChoice::Format { option });
        }
        self.formats = Some(qualities);
    }

    /// A stream item's qualities came: its best one is chosen if the item still is, with none.
    pub fn stream_answer(&mut self, index: usize, result: FormatsResult) {
        let qualities = Qualities::from_result(result);
        if let Some(MediaChoice::Item { index: i, option }) = &mut self.choice
            && *i == index
            && option.is_none()
        {
            *option = qualities.first_option();
        }
        self.streams.insert(index, qualities);
    }

    /// Chooses the item at `index` (with its best quality when read); a stream item's qualities
    /// are read the first time.
    pub fn pick_item(&mut self, index: usize) {
        let option = self.streams.get(&index).and_then(Qualities::first_option);
        self.choice = Some(MediaChoice::Item { index, option });
        if self.is_stream(index) && !self.streams.contains_key(&index) {
            self.load_stream(index);
        }
    }

    pub fn pick_quality(&mut self, index: usize, option: MediaFormatOption) {
        self.choice = Some(MediaChoice::Item {
            index,
            option: Some(option),
        });
    }

    pub fn pick_format(&mut self, option: MediaFormatOption) {
        self.choice = Some(MediaChoice::Format { option });
    }

    /// The probes asked for since the last call.
    pub fn take_probes(&mut self) -> Vec<Probe> {
        std::mem::take(&mut self.probes)
    }

    /// An answer is being waited for.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Download now / later: something chosen and no answer awaited.
    pub fn can_submit(&self) -> bool {
        !self.busy && self.choice.is_some()
    }

    /// Cancel is off while the choice is being sent (Escape and the window's close still cancel).
    pub fn can_cancel(&self) -> bool {
        !self.busy
    }

    /// What to send for `mode`; the form then waits for [`Self::finish`]. Clears the last error.
    pub fn submit(&mut self, mode: DecisionMode) -> Option<(MediaChoice, MediaDecision)> {
        if !self.can_submit() {
            return None;
        }
        self.busy = true;
        self.error = None;
        let choice = self.choice.clone()?;
        Some((
            choice,
            MediaDecision {
                dir: self.dir.clone(),
                mode,
            },
        ))
    }

    /// The core's answer: `true` when the window closes, else its error is shown.
    pub fn finish(&mut self, result: Result<(), String>) -> bool {
        self.busy = false;
        match result {
            Ok(()) => true,
            Err(err) => {
                self.error = Some(err);
                false
            }
        }
    }

    /// Browse…: the folder to start the picker in, unless one is open already.
    pub fn start_pick(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.picking, true) {
            return None;
        }
        Some(self.dir.clone())
    }

    pub fn is_picking(&self) -> bool {
        self.picking
    }

    /// The picker's answer (`None`: cancelled).
    pub fn picked(&mut self, folder: Option<PathBuf>) {
        self.picking = false;
        if let Some(folder) = folder {
            self.dir = folder.to_string_lossy().into_owned();
        }
    }
}

/// The text under a stream item whose qualities could not be read.
pub fn stream_error_text(error: &str) -> String {
    format!("{error} If this item stays selected, it is downloaded with yt-dlp.")
}

/// What the window asked for, besides choices (which change the form directly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    Now,
    Later,
    Cancel,
    Browse,
}

/// The window's form and the commands it waits for.
pub struct MediaWindow {
    pub form: MediaForm,
    formats: Option<Reply<FormatsResult>>,
    streams: Vec<(usize, Reply<FormatsResult>)>,
    confirm: Option<Reply<Result<(), String>>>,
}

/// What [`MediaWindow::poll`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Polled {
    /// An answer came: the window is to be repainted.
    pub changed: bool,
    /// The choice was taken: the window closes.
    pub done: bool,
}

impl MediaWindow {
    pub fn new(pending: PendingMedia) -> Self {
        Self {
            form: MediaForm::new(pending),
            formats: None,
            streams: Vec::new(),
            confirm: None,
        }
    }

    /// Starts the probes the form asked for. A new page probe replaces one in flight.
    pub fn start_probes(&mut self, core: &Arc<AppCore>) {
        for probe in self.form.take_probes() {
            let id = self.form.pending_id().to_string();
            match probe {
                Probe::Formats => {
                    self.formats =
                        Some(core.spawn(move |c| async move { c.probe_media_formats(&id).await }));
                }
                Probe::Stream(index) => {
                    let reply =
                        core.spawn(move |c| async move { c.probe_stream(&id, index).await });
                    self.streams.push((index, reply));
                }
            }
        }
    }

    /// Sends the choice for `mode`, unless one is on its way or nothing is chosen.
    pub fn submit(&mut self, core: &Arc<AppCore>, mode: DecisionMode) {
        if let Some((choice, decision)) = self.form.submit(mode) {
            let id = self.form.pending_id().to_string();
            self.confirm = Some(
                core.spawn(move |c| async move { c.confirm_media(&id, choice, decision).await }),
            );
        }
    }

    /// Takes the answers that came.
    pub fn poll(&mut self) -> Polled {
        let mut polled = Polled::default();
        if let Some(result) = self.formats.as_mut().and_then(Reply::try_take) {
            self.formats = None;
            self.form.formats_answer(result);
            polled.changed = true;
        }
        let mut i = 0;
        while i < self.streams.len() {
            match self.streams[i].1.try_take() {
                Some(result) => {
                    let (index, _) = self.streams.remove(i);
                    self.form.stream_answer(index, result);
                    polled.changed = true;
                }
                None => i += 1,
            }
        }
        if let Some(result) = self.confirm.as_mut().and_then(Reply::try_take) {
            self.confirm = None;
            polled.changed = true;
            polled.done = self.form.finish(result);
        }
        polled
    }
}

/// `.dialog-icon` with the video icon.
fn dialog_icon(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
    paint_gradient(ui, rect, CornerRadius::same(10), 1.0);
    let inner = egui::Rect::from_center_size(rect.center(), vec2(22.0, 22.0));
    icons::image(IconName::Video, 22.0, egui::Color32::WHITE).paint_at(ui, inner);
}

/// `.dialog h2`: 13px, bold, `--accent`, 8 below.
fn heading(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.label(RichText::new(text).font(fonts::bold(13.0)).color(p.accent));
    ui.add_space(8.0);
}

/// A `.muted.spinner` line.
fn spinner_line(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add(egui::Spinner::new().size(12.0).color(p.accent));
        ui.add(Label::new(RichText::new(text).color(p.muted)).wrap());
    });
}

/// One `.choice`: a bordered box with a radio button, the main text (bold), on a full row the
/// meta text on the right and the short address under it; checked it takes the accent. `full`:
/// a list row (else `.compact`, as wide as its text). True when clicked anywhere on it.
fn choice(ui: &mut egui::Ui, checked: bool, main: &str, row: Option<(&str, &str, &str)>) -> bool {
    let p = palette_of(ui);
    let (stroke, fill) = if checked {
        (p.accent, p.accent_soft)
    } else {
        (p.border, egui::Color32::TRANSPARENT)
    };
    let shown = Frame::new()
        .stroke(Stroke::new(1.0, stroke))
        .fill(fill)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 2.0);
            let mut clicked = false;
            match row {
                None => {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    clicked |= ui
                        .radio(
                            checked,
                            RichText::new(main)
                                .font(fonts::semibold(BODY_SIZE))
                                .color(p.text),
                        )
                        .clicked();
                }
                Some((meta, short, full)) => {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        clicked |= ui
                            .radio(
                                checked,
                                RichText::new(main)
                                    .font(fonts::semibold(BODY_SIZE))
                                    .color(p.text),
                            )
                            .clicked();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(meta).size(12.0).color(p.muted));
                        });
                    });
                    ui.horizontal(|ui| {
                        // under the main text: past the radio button and the gap
                        ui.add_space(ui.spacing().icon_width + ui.spacing().icon_spacing);
                        ui.add(
                            Label::new(RichText::new(short).size(11.5).color(p.muted)).truncate(),
                        )
                        .on_hover_text(full);
                    });
                }
            }
            clicked
        });
    let area = shown
        .response
        .interact(Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    shown.inner || area.clicked()
}

/// What a `.compact .choice` adds to its text and radio button: the padding (10 a side) and the
/// border (1 a side).
const COMPACT_EXTRA: f32 = 22.0;

/// The `.choices.compact` qualities, wrapping; the one clicked.
fn quality_list(
    ui: &mut egui::Ui,
    options: &[MediaFormatOption],
    checked: impl Fn(&str) -> bool,
) -> Option<MediaFormatOption> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for option in options {
            // a box that doesn't fit what is left of the row starts the next one (egui only
            // wraps widgets, and would wrap the text inside the box instead)
            let text = ui
                .painter()
                .layout_no_wrap(
                    option.label.clone(),
                    egui::TextStyle::Body.resolve(ui.style()),
                    egui::Color32::WHITE,
                )
                .size()
                .x;
            let spacing = ui.spacing();
            let width = text + spacing.icon_width + spacing.icon_spacing + COMPACT_EXTRA;
            if ui.available_size_before_wrap().x < width {
                ui.end_row();
            }
            if choice(ui, checked(&option.id), &option.label, None) {
                picked = Some(option.clone());
            }
        }
    });
    picked
}

/// Draws the window's contents; what was clicked or pressed.
pub fn draw(ui: &mut egui::Ui, form: &mut MediaForm) -> Option<MediaAction> {
    let p = palette_of(ui);
    let mut action = None;
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        action = Some(MediaAction::Cancel);
    }
    let footer_salt = ("media-actions", form.pending_id().to_string());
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
                let ready = form.can_submit();
                if button(ui, "Download now", ButtonKind::Primary, ready) {
                    return Some(MediaAction::Now);
                }
                if button(ui, "Download later", ButtonKind::Plain, ready) {
                    return Some(MediaAction::Later);
                }
                button(ui, "Cancel", ButtonKind::Plain, form.can_cancel())
                    .then_some(MediaAction::Cancel)
            })
            .inner
        })
        .inner;
    let body = egui::CentralPanel::no_frame()
        .frame(Frame::new().fill(p.panel).inner_margin(Margin {
            left: 20,
            right: 20,
            top: 18,
            bottom: 0,
        }))
        .show(ui, |ui| {
            let id = form.pending_id().to_string();
            let scroll = egui::ScrollArea::vertical()
                .id_salt(("media-body", &id))
                .auto_shrink([false, false])
                .show(ui, |ui| ui.push_id(id, |ui| body(ui, form)).inner);
            form.owned.record(scroll.id);
            scroll.inner
        })
        .inner;
    action.or(footer).or(body)
}

/// Everything above the buttons.
fn body(ui: &mut egui::Ui, form: &mut MediaForm) -> Option<MediaAction> {
    let p = palette_of(ui);
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        dialog_icon(ui);
        ui.vertical(|ui| {
            ui.add(
                Label::new(
                    RichText::new(form.title())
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

    if !form.items().is_empty() {
        heading(ui, ITEMS_HEADING);
        items(ui, form);
        ui.add_space(12.0);
    }

    heading(ui, QUALITY_HEADING);
    formats(ui, form);
    ui.add_space(12.0);

    ui.label(RichText::new("Save to folder").size(12.0).color(p.muted));
    ui.add_space(5.0);
    let mut browse = false;
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            browse = button(ui, "Browse…", ButtonKind::Plain, !form.is_picking());
            let dir = input(
                ui,
                &mut form.dir,
                "",
                ui.available_width(),
                "Save to folder",
            );
            form.owned.record(dir.id);
        });
    });
    ui.add_space(12.0);
    if let Some(error) = &form.error {
        error_text(ui, error);
    }
    browse.then_some(MediaAction::Browse)
}

/// "Media found on the page": a row per item; a chosen stream item shows its qualities.
fn items(ui: &mut egui::Ui, form: &mut MediaForm) {
    let p = palette_of(ui);
    for index in 0..form.items().len() {
        let (main, meta, short) = form.item_texts(index);
        let url = form.items()[index].url.clone();
        if choice(
            ui,
            form.is_item_chosen(index),
            &main,
            Some((&meta, &short, &url)),
        ) && !form.is_item_chosen(index)
        {
            form.pick_item(index);
        }
        if form.is_stream(index) && form.is_item_chosen(index) {
            // .nested: 4 above, 8 below, 28 in
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(28.0);
                ui.vertical(|ui| match form.stream(index).cloned() {
                    Some(Qualities::Loading) => spinner_line(ui, READING_QUALITIES),
                    Some(Qualities::Error(error)) => {
                        ui.add(
                            Label::new(RichText::new(stream_error_text(&error)).color(p.muted))
                                .wrap(),
                        );
                    }
                    Some(Qualities::Done { options, .. }) => {
                        if let Some(option) =
                            quality_list(ui, &options, |id| form.is_quality_chosen(index, id))
                        {
                            form.pick_quality(index, option);
                        }
                    }
                    None => {}
                });
            });
            ui.add_space(8.0);
        }
        ui.add_space(6.0);
    }
}

/// "Choose quality": the page's qualities from yt-dlp.
fn formats(ui: &mut egui::Ui, form: &mut MediaForm) {
    let p = palette_of(ui);
    match form.formats().cloned() {
        None => {
            if button(ui, GET_QUALITIES, ButtonKind::Plain, true) {
                form.load_formats();
            }
        }
        Some(Qualities::Loading) => spinner_line(ui, INSPECTING),
        Some(Qualities::Error(error)) => {
            ui.horizontal_wrapped(|ui| {
                // the space between the error and the link
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(error).color(p.danger));
                // .link-button: accent, underlined
                let again = ui
                    .add(
                        Label::new(RichText::new(TRY_AGAIN).color(p.accent).underline())
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                again
                    .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, TRY_AGAIN));
                if again.clicked() {
                    form.load_formats();
                }
            });
        }
        Some(Qualities::Done {
            options,
            used_login,
            ..
        }) => {
            if let Some(option) = quality_list(ui, &options, |id| form.is_format_chosen(id)) {
                form.pick_format(option);
            }
            if used_login {
                ui.add_space(8.0);
                ui.add(Label::new(RichText::new(USED_LOGIN).color(p.muted)).wrap());
            }
        }
    }
}
