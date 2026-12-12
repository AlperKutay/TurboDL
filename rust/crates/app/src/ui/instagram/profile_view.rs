//! Someone's profile (`ProfileView.tsx`; `.profile-head`, `.profile-limited` in `styles.css`): who it is, then its
//! Posts and its Highlights, each side with its own picks, Next and backup. Read once as the screen comes ("Reading
//! Instagram…"); signed out, rate limited or failed with Try again; a private profile not followed says so; one seen
//! as signed-out visitors see it says how that reads it, with a sign-in. A sign-in that brings the session reads it
//! again (both sides start afresh, as the TS view's sides remount).
//!
//! Every command runs through `AppCore::spawn`; the screen takes the answers as it is drawn.

use std::sync::Arc;

use eframe::egui::{self, CornerRadius, Frame, Label, Margin, RichText, Sense, Stroke, vec2};
use turbodl_core::instagram::backup::BackupState;
use turbodl_core::instagram::profile::{InstagramProfile, is_locked};
use turbodl_core::instagram::profile_service::ProfileResult;
use turbodl_core::jobs::screen_job::ScreenBackupState;

use super::backup::BackupPanel;
use super::grid::paint_cover;
use super::pictures::{COVER, Pictures};
use super::profile_highlights::ProfileHighlights;
use super::profile_posts::{ProfilePosts, SideEvent};
use super::save_options::from_settings;
use super::state::grouped;
use crate::core::{AppCore, Reply};
use crate::ui::fonts;
use crate::ui::modals::{ButtonKind, button, link_button, link_button_enabled};
use crate::ui::state::UiState;
use crate::ui::theme::{BODY_SIZE, palette_of};

pub const READING: &str = "Reading Instagram…";
pub const SIGN_IN_PROMPT: &str = "Sign in to Instagram to see this profile's posts.";
pub const PRIVATE: &str = "This account is private";
const SLOW_DOWN: &str = "Instagram asked TurboDL to slow down. Try again later.";

/// The two sides of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Posts,
    Highlights,
}

/// A profile read, with its two sides (both kept, each with its own picks; only the one chosen shows).
struct Loaded {
    profile: InstagramProfile,
    limited: bool,
    highlight_count: usize,
    posts: ProfilePosts,
    highlights: ProfileHighlights,
}

/// What the screen shows.
enum Shown {
    Loading(Reply<ProfileResult>),
    Profile(Box<Loaded>),
    /// Signed out, rate limited or failed.
    Refused(ProfileResult),
}

/// The screen of one profile.
pub struct ProfileScreen {
    username: String,
    shown: Shown,
    tab: Tab,
    busy: bool,
    sign_in: Option<Reply<Result<bool, String>>>,
    /// Rust only: why the sign-in couldn't open (no browser, say).
    sign_in_error: Option<String>,
    panel: BackupPanel,
}

impl ProfileScreen {
    /// The screen of `username`, its profile being read.
    pub fn new(core: &Arc<AppCore>, username: &str) -> Self {
        Self {
            username: username.to_string(),
            shown: Shown::Loading(load(core, username)),
            tab: Tab::Posts,
            busy: false,
            sign_in: None,
            sign_in_error: None,
            panel: BackupPanel::default(),
        }
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    /// Reads the profile again.
    fn reload(&mut self, core: &Arc<AppCore>) {
        self.shown = Shown::Loading(load(core, &self.username));
    }

    fn start_sign_in(&mut self, core: &Arc<AppCore>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.sign_in_error = None;
        self.sign_in = Some(core.spawn(|c| async move { c.instagram_sign_in(None).await }));
    }

    fn poll(&mut self, core: &Arc<AppCore>) {
        if let Shown::Loading(reply) = &mut self.shown
            && let Some(answer) = reply.try_take()
        {
            self.shown = match answer {
                ProfileResult::Profile {
                    profile,
                    highlights,
                    limited,
                } => {
                    let limited = limited == Some(true);
                    Shown::Profile(Box::new(Loaded {
                        posts: ProfilePosts::new(&profile.username, limited),
                        highlight_count: highlights.len(),
                        highlights: ProfileHighlights::new(&profile.username, highlights),
                        profile,
                        limited,
                    }))
                }
                refused => Shown::Refused(refused),
            };
        }
        if let Some(answer) = self.sign_in.as_mut().and_then(Reply::try_take) {
            self.sign_in = None;
            self.busy = false;
            match answer {
                Ok(true) => self.reload(core),
                // TS: nothing is said when the window closed without a session
                Ok(false) => {}
                Err(err) => self.sign_in_error = Some(err),
            }
        }
    }

    /// Draws the screen in what `ui` leaves.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
    ) {
        self.poll(core);
        let p = palette_of(ui);
        let note = state.instagram.session_note.as_deref();
        match &mut self.shown {
            Shown::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0).color(p.muted));
                    ui.label(RichText::new(READING).color(p.muted));
                });
            }
            Shown::Refused(ProfileResult::SignedOut) => {
                ui.label(RichText::new(SIGN_IN_PROMPT).color(p.text));
                // Rust only: why the kept session couldn't be read
                if let Some(note) = note {
                    ui.add(Label::new(RichText::new(note).color(p.warn)).wrap());
                }
                if button(ui, "Sign in to Instagram", ButtonKind::Primary, !self.busy) {
                    self.start_sign_in(core);
                }
                self.sign_in_error_line(ui);
            }
            Shown::Refused(refused) => {
                let text = match refused {
                    ProfileResult::RateLimited => SLOW_DOWN.to_string(),
                    ProfileResult::Failed { message } => message.clone(),
                    _ => String::new(),
                };
                let mut again = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(RichText::new(format!("{text} ")).color(p.text));
                    again = link_button(ui, "Try again");
                });
                if again {
                    self.reload(core);
                }
            }
            Shown::Profile(_) => self.profile(ui, core, pictures, state),
        }
    }

    /// Rust only: the sign-in's error where the TS shows nothing.
    fn sign_in_error_line(&self, ui: &mut egui::Ui) {
        if let Some(error) = &self.sign_in_error {
            let p = palette_of(ui);
            ui.add(Label::new(RichText::new(error).color(p.danger)).wrap());
        }
    }

    fn profile(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
    ) {
        let Shown::Profile(loaded) = &mut self.shown else {
            return;
        };
        let p = palette_of(ui);
        header(ui, pictures, &loaded.profile);
        if is_locked(&loaded.profile) {
            ui.label(RichText::new(PRIVATE).color(p.text));
            return;
        }
        let mut sign_in = false;
        if loaded.limited {
            sign_in |= limited_banner(ui, self.busy);
        }
        self.sign_in_error_line(ui);
        if let Some(note) = &state.instagram.session_note {
            ui.add(Label::new(RichText::new(note).color(p.warn)).wrap());
        }
        let Shown::Profile(loaded) = &mut self.shown else {
            return;
        };
        let backup = state.instagram_backup.as_ref();
        let screen = state.screen_backup.as_ref();
        if let Some(backup) = backup {
            self.panel.show(
                ui,
                core,
                pictures,
                backup,
                screen,
                state.profile_list.as_ref(),
                Some(&self.username),
            );
        }
        // .saved-collections: the two sides as tabs
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if tab(ui, "Posts", None, self.tab == Tab::Posts) {
                self.tab = Tab::Posts;
            }
            let count = loaded.highlight_count.to_string();
            if tab(ui, "Highlights", Some(&count), self.tab == Tab::Highlights) {
                self.tab = Tab::Highlights;
            }
        });
        // a backup runs, or the screen's goes on between its parts: no other starts
        let backing_up = backup.is_some_and(|b| b.state == BackupState::Running)
            || screen.is_some_and(|s| s.state == ScreenBackupState::Running);
        let save_options = from_settings(&state.settings.instagram_save);
        let event = match self.tab {
            Tab::Posts => loaded.posts.show(
                ui,
                core,
                pictures,
                backup,
                backing_up,
                save_options,
                self.busy,
            ),
            Tab::Highlights => loaded.highlights.show(
                ui,
                core,
                pictures,
                backup,
                backing_up,
                save_options,
                self.busy,
            ),
        };
        if sign_in || event == Some(SideEvent::SignIn) {
            self.start_sign_in(core);
        }
    }
}

fn load(core: &Arc<AppCore>, username: &str) -> Reply<ProfileResult> {
    let username = username.to_string();
    core.spawn(move |c| async move { c.profile_load(&username).await })
}

/// `.profile-head`: the picture (56, round), the name, @username and how many posts.
fn header(ui: &mut egui::Ui, pictures: &Pictures, profile: &InstagramProfile) {
    let p = palette_of(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
        let texture = profile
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
            let name = if profile.full_name.is_empty() {
                &profile.username
            } else {
                &profile.full_name
            };
            ui.label(
                RichText::new(name)
                    .font(fonts::bold(BODY_SIZE))
                    .color(p.text),
            );
            ui.label(RichText::new(format!("@{}", profile.username)).color(p.muted));
            if let Some(count) = profile.post_count {
                let count = grouped(count.max(0) as u64);
                ui.label(RichText::new(format!("{count} posts")).color(p.muted));
            }
        });
    });
}

/// `.profile-limited`: seen signed out, how that reads it, with a sign-in. True when its sign-in was clicked.
fn limited_banner(ui: &mut egui::Ui, busy: bool) -> bool {
    let p = palette_of(ui);
    let mut sign_in = false;
    Frame::new()
        .fill(p.accent_soft)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(
                    RichText::new("Seen signed out:")
                        .font(fonts::bold(BODY_SIZE))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(" TurboDL reads each post from its own page, which is slower. ")
                        .color(p.text),
                );
                sign_in = link_button_enabled(ui, "Sign in to Instagram", !busy);
            });
        });
    sign_in
}

/// `.saved-collection` as a tab: its name and, after it, a count; accent when selected. True when clicked.
fn tab(ui: &mut egui::Ui, name: &str, count: Option<&str>, selected: bool) -> bool {
    let p = palette_of(ui);
    let name_galley = ui.painter().layout_no_wrap(
        name.to_string(),
        egui::FontId::proportional(BODY_SIZE),
        p.text,
    );
    let count_galley = count.map(|n| {
        ui.painter()
            .layout_no_wrap(n.to_string(), egui::FontId::proportional(12.0), p.muted)
    });
    let count_width = count_galley.as_ref().map_or(0.0, |g| g.size().x + 8.0);
    let size = vec2(12.0 + name_galley.size().x + count_width + 12.0, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::selected(egui::Role::Tab, true, selected, name);
        info.current_text_value = count.map(str::to_string);
        info
    });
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
        let mid = rect.center().y;
        let name_pos = egui::pos2(rect.left() + 12.0, mid - name_galley.size().y / 2.0);
        let name_width = name_galley.size().x;
        ui.painter().galley(name_pos, name_galley, p.text);
        if let Some(count) = count_galley {
            let pos = egui::pos2(
                rect.left() + 12.0 + name_width + 8.0,
                mid - count.size().y / 2.0,
            );
            ui.painter().galley(pos, count, p.muted);
        }
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}
