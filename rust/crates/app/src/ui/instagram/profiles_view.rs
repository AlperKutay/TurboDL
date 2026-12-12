//! Instagram → Profiles (`ProfilesView.tsx`; `.saved`, `.profile-open`, `.profile-list`, `.profile-row`,
//! `.list-banner` in `styles.css`): the open profile (by link, username, or one backed up before), with the line
//! leading back to an unfinished profile list above it; or the field to open one or back up a list, the list's panel,
//! and the profiles backed up so far, newest run first, each removed after asking. Made afresh each time Profiles
//! shows, as the TS view mounts afresh; the profile open stays (the window keeps its name).
//!
//! Every command runs through `AppCore::spawn`; the screen takes the answers as it is drawn.

use std::sync::Arc;

use chrono::{DateTime, Local, TimeZone};
use eframe::egui::{
    self, Align, CornerRadius, Frame, Key, Label, Layout, Margin, RichText, Sense, Stroke, vec2,
};
use turbodl_core::instagram::options::profile_name;
use turbodl_core::instagram::profile_index::ProfileEntry;
use turbodl_core::instagram::profile_list::{ListRowState, ListState, ListWait, ProfileListView};
use turbodl_core::instagram::saved_service::InstagramAccount;

use super::grid::paint_cover;
use super::list_dialog::{FilePicker, ListDialog, ListForm};
use super::list_panel::ListPanel;
use super::pictures::{COVER, Pictures};
use super::profile_view::ProfileScreen;
use super::save_options::from_settings;
use super::state::grouped;
use super::state::profile_list::{LIST_UNFINISHED, list_banner};
use crate::core::{AppCore, Reply};
use crate::ui::fonts;
use crate::ui::modals::{ButtonKind, button, input, link_button};
use crate::ui::state::UiState;
use crate::ui::theme::{BODY_SIZE, palette_of};

pub const FIELD: &str = "Profile link or @username";
pub const NONE_YET: &str = "Profiles you back up are listed here.";
const ENTER_A_NAME: &str = "Enter a profile link or a username.";
const ASK_REMOVE: &str = "Remove from the list? Its files stay; a later backup starts over.";

/// `toLocaleDateString()` of a time (epoch ms) in `zone`: the day as the app's other dates show it (en-GB,
/// "dd/mm/yyyy").
pub fn local_day_in<Tz: TimeZone>(ts_ms: i64, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match DateTime::from_timestamp_millis(ts_ms) {
        Some(utc) => utc.with_timezone(zone).format("%d/%m/%Y").to_string(),
        None => "Invalid Date".to_string(),
    }
}

/// An entry's line: how much its backups saved, and when the last one ran (local time).
pub fn entry_line(entry: &ProfileEntry) -> String {
    format!(
        "{} saved · last backup {}",
        grouped(entry.saved as u64),
        local_day_in(entry.last_run, &Local)
    )
}

/// How many of the list's rows have ended: the backed-up profiles are read again as each joins the index.
fn ended_rows(list: Option<&ProfileListView>) -> usize {
    list.map_or(0, |l| {
        l.rows
            .iter()
            .filter(|r| !matches!(r.state, ListRowState::Waiting | ListRowState::Running))
            .count()
    })
}

/// The list of profiles' state (TS `ProfileList`).
#[derive(Default)]
struct ProfileList {
    text: String,
    error: Option<String>,
    /// `None` until read.
    entries: Option<Vec<ProfileEntry>>,
    reading: Option<Reply<Vec<ProfileEntry>>>,
    /// The list's ended rows the entries were last read for.
    read_for: Option<usize>,
    /// The entry whose Remove asks to be sure.
    removing: Option<String>,
    remove: Option<Reply<Result<(), String>>>,
    panel: ListPanel,
    /// "Back up a list…": the account being read, then the list's dialog.
    account: Option<Reply<InstagramAccount>>,
    dialog: Option<ListDialog>,
}

impl ProfileList {
    fn refresh(&mut self, core: &Arc<AppCore>) {
        self.reading = Some(core.spawn(|c| async move { c.instagram_profiles().await }));
    }

    fn poll(&mut self, core: &Arc<AppCore>, state: &UiState, picker: &FilePicker) {
        if let Some(account) = self.account.as_mut().and_then(Reply::try_take) {
            self.account = None;
            let s = &state.settings;
            let wait = ListWait {
                min: s.list_wait.min,
                max: s.list_wait.max,
            };
            let form = ListForm::new(from_settings(&s.instagram_save), wait, account.signed_in);
            self.dialog = Some(ListDialog::new(form, picker.clone()));
        }
        let list = state.profile_list.as_ref();
        if let Some(entries) = self.reading.as_mut().and_then(Reply::try_take) {
            self.reading = None;
            self.entries = Some(entries);
        }
        if let Some(answer) = self.remove.as_mut().and_then(Reply::try_take) {
            self.remove = None;
            self.removing = None;
            // Rust only: the index couldn't be written
            if let Err(err) = answer {
                self.error = Some(err);
            }
            self.refresh(core);
        }
        let ended = ended_rows(list);
        if self.read_for != Some(ended) {
            self.read_for = Some(ended);
            self.refresh(core);
        }
    }

    /// "Back up a list…": one list at a time, a finished one makes way for the next; the dialog opens with whether
    /// Instagram's session is there.
    fn back_up_list(&mut self, core: &Arc<AppCore>, list: Option<&ProfileListView>) {
        if list.is_some_and(|l| l.state != ListState::Finished) {
            self.error = Some(LIST_UNFINISHED.into());
            return;
        }
        self.error = None;
        if self.account.is_none() && self.dialog.is_none() {
            self.account = Some(core.spawn(|c| async move { c.instagram_account().await }));
        }
    }

    /// Open: the profile the field names, or why not.
    fn submit(&mut self) -> Option<String> {
        match profile_name(&self.text) {
            Some(name) => {
                self.error = None;
                Some(name)
            }
            None => {
                self.error = Some(ENTER_A_NAME.into());
                None
            }
        }
    }

    /// Draws the field, the errors and the profiles; the profile to open, if one was asked for.
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
        picker: &FilePicker,
    ) -> Option<String> {
        self.poll(core, state, picker);
        let p = palette_of(ui);
        let mut open = None;
        // .profile-open: at most 520 wide, the field taking what the buttons leave
        ui.horizontal(|ui| {
            ui.set_max_width(520.0);
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, "Back up a list…", ButtonKind::Plain, true) {
                    self.back_up_list(core, state.profile_list.as_ref());
                }
                let open_clicked = button(ui, "Open", ButtonKind::Primary, true);
                let field = input(ui, &mut self.text, FIELD, ui.available_width(), FIELD);
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if open_clicked || entered {
                    open = self.submit();
                }
            });
        });
        if let Some(error) = &self.error {
            ui.add(Label::new(RichText::new(error).color(p.danger)).wrap());
        }
        // Rust only: why the kept session couldn't be read or kept
        if let Some(note) = &state.instagram.session_note {
            ui.add(Label::new(RichText::new(note).color(p.warn)).wrap());
        }
        if let Some(list) = &state.profile_list
            && let Some(name) = self
                .panel
                .show(ui, core, list, state.instagram_backup.as_ref())
        {
            open = Some(name);
        }
        if let Some(dialog) = &mut self.dialog
            && dialog.show(ui.ctx(), core)
        {
            self.dialog = None;
        }
        if let Some(entries) = &self.entries
            && entries.is_empty()
        {
            ui.label(RichText::new(NONE_YET).color(p.muted));
        }
        let entries = self.entries.clone().unwrap_or_default();
        egui::ScrollArea::vertical()
            .id_salt("profile-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                for entry in &entries {
                    if let Some(name) = self.entry(ui, core, pictures, entry) {
                        open = Some(name);
                    }
                }
            });
        open
    }

    /// An entry's row (opens its profile) and, centred beside it, its Remove or the question Remove asks (`li`: a
    /// flex row, `align-items: center`, gap 12). The row takes what its side leaves; the question wraps rather than
    /// leave it less than half (the row's `flex: 1` keeps its content's width in CSS).
    fn entry(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        entry: &ProfileEntry,
    ) -> Option<String> {
        let asking = self.removing.as_deref() == Some(entry.id.as_str());
        let full = ui.available_width();
        let side = if asking {
            Question::width(ui).min((full - ROW_GAP) / 2.0)
        } else {
            text_width(ui, "Remove")
        };
        let mut open = None;
        let size = vec2(full, ROW_HEIGHT);
        ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = ROW_GAP;
            if profile_row(ui, pictures, entry, full - ROW_GAP - side) {
                open = Some(entry.username.clone());
            }
            if !asking {
                if link_button(ui, "Remove") {
                    self.removing = Some(entry.id.clone());
                }
            } else {
                match Question::show(ui, side) {
                    Some(true) if self.remove.is_none() => {
                        let id = entry.id.clone();
                        self.remove =
                            Some(core.spawn(move |c| async move {
                                c.remove_instagram_profile(&id).await
                            }));
                    }
                    Some(false) => self.removing = None,
                    _ => {}
                }
            }
        });
        open
    }
}

/// A `.profile-row`'s height: its picture, padding and border.
const ROW_HEIGHT: f32 = 56.0 + 2.0 * 8.0 + 2.0;
/// `.profile-list li`'s gap.
const ROW_GAP: f32 = 12.0;
/// `.profile-remove`: the gap between its words and links.
const QUESTION_GAP: f32 = 4.0;

/// How wide `text` is in the body font, on one line.
fn text_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, egui::Color32::WHITE))
        .size()
        .x
}

/// `.profile-remove`: "Remove from the list? … Remove Cancel".
struct Question;

impl Question {
    /// Its width on one line.
    fn width(ui: &egui::Ui) -> f32 {
        text_width(ui, ASK_REMOVE)
            + text_width(ui, "Remove")
            + text_width(ui, "Cancel")
            + 2.0 * QUESTION_GAP
    }

    /// Draws it in `width`, centred on the row: on one line when it fits, else its words wrapped over its links.
    /// `Some(true)`: Remove; `Some(false)`: Cancel.
    fn show(ui: &mut egui::Ui, width: f32) -> Option<bool> {
        let p = palette_of(ui);
        let mut answer = None;
        let links = |ui: &mut egui::Ui, answer: &mut Option<bool>| {
            ui.spacing_mut().item_spacing.x = QUESTION_GAP;
            if link_button(ui, "Remove") {
                *answer = Some(true);
            }
            if link_button(ui, "Cancel") {
                *answer = Some(false);
            }
        };
        let words = RichText::new(ASK_REMOVE).color(p.text);
        if Self::width(ui) <= width + 0.5 {
            // on the row's own line, each centred on it
            ui.spacing_mut().item_spacing.x = QUESTION_GAP;
            ui.label(words);
            links(ui, &mut answer);
            return answer;
        }
        // the words wrapped, the links under them: the whole measured first, to centre it
        let words = egui::WidgetText::from(words).into_galley(
            ui,
            Some(egui::TextWrapMode::Wrap),
            width,
            egui::TextStyle::Body,
        );
        let spacing = ui.spacing();
        let links_height = spacing
            .interact_size
            .y
            .max(ui.text_style_height(&egui::TextStyle::Body));
        let height = words.size().y + spacing.item_spacing.y + links_height;
        ui.allocate_ui_with_layout(vec2(width, height), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.add(Label::new(words));
            ui.horizontal(|ui| links(ui, &mut answer));
        });
        answer
    }
}

/// `.profile-row`, `width` wide: the picture (56, round), @username over the full name, and how much was saved when,
/// at the right. True when clicked.
fn profile_row(ui: &mut egui::Ui, pictures: &Pictures, entry: &ProfileEntry, width: f32) -> bool {
    let p = palette_of(ui);
    let shown = Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            // inside the padding and the border
            let inner = width - 2.0 * 10.0 - 2.0;
            ui.set_width(inner);
            let size = vec2(inner, 56.0);
            ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
                let texture = entry
                    .picture
                    .as_deref()
                    .and_then(|url| pictures.get(ui.ctx(), url, COVER));
                paint_cover(
                    ui,
                    rect,
                    CornerRadius::same(28),
                    texture.as_ref(),
                    p.panel_2,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(format!("@{}", entry.username))
                            .font(fonts::bold(BODY_SIZE))
                            .color(p.text),
                    );
                    ui.label(RichText::new(&entry.full_name).color(p.muted));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(entry_line(entry)).color(p.muted));
                });
            });
        });
    let response = ui.interact(
        shown.response.rect,
        ui.make_persistent_id(("profile-row", &entry.id)),
        Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("@{}", entry.username))
    });
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// The Profiles screen.
pub struct ProfilesScreen {
    list: ProfileList,
    /// The list dialog's open dialog for a .txt.
    picker: FilePicker,
    /// The open profile's screen, for the name the window keeps.
    profile: Option<ProfileScreen>,
}

impl ProfilesScreen {
    pub fn new(picker: FilePicker) -> Self {
        Self {
            list: ProfileList::default(),
            picker,
            profile: None,
        }
    }

    /// Draws Profiles: the profile `open` names, or the list. "All profiles" lets the profile go (its page closes).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
        open: &mut Option<String>,
    ) {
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
                let Some(username) = open.clone() else {
                    self.profile = None;
                    if let Some(name) = self.list.show(ui, core, pictures, state, &self.picker) {
                        *open = Some(name);
                    }
                    return;
                };
                // another profile: its screen afresh (TS `key={open}`)
                if self.profile.as_ref().map(ProfileScreen::username) != Some(username.as_str()) {
                    self.profile = Some(ProfileScreen::new(core, &username));
                }
                // .saved-head, and the line leading back to an unfinished list (`.list-banner`)
                let mut back = link_button(ui, "All profiles");
                if let Some(banner) = list_banner(state.profile_list.as_ref()) {
                    back |= banner_line(ui, &banner);
                }
                if back {
                    let name = username.clone();
                    drop(core.spawn(move |c| async move { c.close_profile(&name).await }));
                    *open = None;
                    self.profile = None;
                    // the list as it mounts afresh
                    self.list = ProfileList::default();
                    ui.ctx().request_repaint();
                    return;
                }
                if let Some(profile) = &mut self.profile {
                    profile.show(ui, core, pictures, state);
                }
            });
    }
}

/// `.list-banner`: "List: 5 of 14 — @name", which leads back to the list. True when clicked.
fn banner_line(ui: &mut egui::Ui, banner: &str) -> bool {
    let p = palette_of(ui);
    let mut clicked = false;
    Frame::new()
        .fill(p.accent_soft)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            clicked = link_button(ui, banner);
        });
    clicked
}
