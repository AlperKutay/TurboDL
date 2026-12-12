//! The profile list on the Profiles screen (`ProfileListPanel.tsx`; `.list-panel`, `.list-rows`, `.list-row` in
//! `styles.css`): its file, where it is, its state (the wait before the next profile counting down), Stop, Sign in,
//! Continue and Close as its state calls for, and a row per profile, which opens that profile.
//!
//! The list's first row starts on the list's own task an instant after Start or Continue returns: until then the
//! list runs with that row still waiting, which is no error and is drawn as it comes.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Align, CornerRadius, Frame, Label, Layout, Margin, RichText, Stroke};
use turbodl_core::instagram::backup::BackupView;
use turbodl_core::instagram::profile_list::{ListRowState, ListState, ProfileListView};

use super::NOT_SIGNED_IN;
use super::state::profile_list::{
    list_actions, list_position, list_state_line, row_text, while_busy,
};
use crate::core::{AppCore, Reply};
use crate::ui::fonts;
use crate::ui::modals::{ButtonKind, button};
use crate::ui::theme::{BODY_SIZE, palette_of};

/// What a click on the panel asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelAction {
    Stop,
    SignIn,
    Continue,
    Close,
    /// A row: its profile.
    Open(String),
}

/// The panel's own state (TS `busy` and `error`) and the command it waits for.
#[derive(Default)]
pub struct ListPanel {
    error: Option<String>,
    reply: Option<Reply<Result<(), String>>>,
}

impl ListPanel {
    /// An action runs: the buttons wait.
    pub fn busy(&self) -> bool {
        self.reply.is_some()
    }

    fn poll(&mut self) {
        if let Some(answer) = self.reply.as_mut().and_then(Reply::try_take) {
            self.reply = None;
            if let Err(err) = answer {
                self.error = Some(err);
            }
        }
    }

    /// Runs a button's action, the buttons off until it answers; an answer that never came is its error.
    fn act(&mut self, core: &Arc<AppCore>, action: &PanelAction) {
        if self.busy() {
            return;
        }
        self.error = None;
        let action = action.clone();
        self.reply = Some(core.spawn(move |c| async move {
            let run = async {
                match action {
                    PanelAction::Stop => {
                        c.stop_profile_list().await;
                        Ok(())
                    }
                    PanelAction::Continue => c.continue_profile_list().await,
                    PanelAction::Close => c.close_profile_list().await,
                    // signed out midway: sign in, then Continue goes on from the profile it stopped at
                    PanelAction::SignIn => match c.instagram_sign_in(None).await {
                        Ok(true) => Ok(()),
                        Ok(false) => Err(NOT_SIGNED_IN.to_string()),
                        Err(err) => Err(err),
                    },
                    PanelAction::Open(_) => Ok(()),
                }
            };
            while_busy(|_| {}, run).await
        }));
    }

    /// Draws the panel and runs what was clicked; the profile a row asked to open.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        list: &ProfileListView,
        backup: Option<&BackupView>,
    ) -> Option<String> {
        self.poll();
        let now = chrono::Utc::now().timestamp_millis();
        match self.draw(ui, list, backup, now)? {
            PanelAction::Open(username) => Some(username),
            action => {
                self.act(core, &action);
                None
            }
        }
    }

    /// Draws the panel as `list` stands at `now` (epoch ms); what was clicked. While the wait counts down, asks for
    /// a frame each second.
    pub fn draw(
        &self,
        ui: &mut egui::Ui,
        list: &ProfileListView,
        backup: Option<&BackupView>,
        now: i64,
    ) -> Option<PanelAction> {
        let p = palette_of(ui);
        let actions = list_actions(list.state);
        let enabled = !self.busy();
        if list.state == ListState::Waiting && list.next_at.is_some() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        let mut clicked = None;
        let panel = Frame::new()
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                // .list-panel-head: the words, then the buttons in the TSX's order (drawn right to left)
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let buttons = [
                            (
                                actions.close,
                                "Close",
                                ButtonKind::Plain,
                                PanelAction::Close,
                            ),
                            (
                                actions.continue_,
                                "Continue",
                                ButtonKind::Plain,
                                PanelAction::Continue,
                            ),
                            (
                                actions.sign_in,
                                "Sign in",
                                ButtonKind::Primary,
                                PanelAction::SignIn,
                            ),
                            (actions.stop, "Stop", ButtonKind::Plain, PanelAction::Stop),
                        ];
                        for (shown, label, kind, action) in buttons {
                            if shown && button(ui, label, kind, enabled) {
                                clicked = Some(action);
                            }
                        }
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                RichText::new(format!("{} · {}", list.name, list_position(list)))
                                    .font(fonts::bold(BODY_SIZE))
                                    .color(p.text),
                            );
                            let line = list_state_line(list, now, backup);
                            ui.add(Label::new(RichText::new(line).color(p.text)).wrap());
                            if list.state == ListState::Running
                                && let Some(note) =
                                    list.progress.as_ref().and_then(|p| p.note.as_ref())
                            {
                                ui.add(Label::new(RichText::new(note).color(p.muted)).wrap());
                            }
                            if let Some(error) = &self.error {
                                ui.add(Label::new(RichText::new(error).color(p.danger)).wrap());
                            }
                        });
                    });
                });
                // .list-rows: at most 180 high, scrolling
                egui::ScrollArea::vertical()
                    .id_salt("list-rows")
                    .max_height(180.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for row in &list.rows {
                            if list_row(ui, &row_text(row), row.state, &row.username) {
                                clicked = Some(PanelAction::Open(row.username.clone()));
                            }
                        }
                    });
            });
        panel
            .response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Profile list"));
        clicked
    }
}

/// `.list-row`: a row's text on one line, cut short with an ellipsis; muted while waiting, danger when it failed;
/// `--panel-2` under the pointer. True when clicked.
fn list_row(ui: &mut egui::Ui, text: &str, state: ListRowState, username: &str) -> bool {
    let p = palette_of(ui);
    let color = match state {
        ListRowState::Waiting => p.muted,
        ListRowState::Failed => p.danger,
        _ => p.text,
    };
    let width = ui.available_width();
    let galley = egui::WidgetText::from(RichText::new(text).color(color)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        width - 12.0,
        egui::TextStyle::Body,
    );
    let height = galley.size().y + 6.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    if ui.is_rect_visible(rect) {
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), p.panel_2);
        }
        let pos = egui::pos2(rect.left() + 6.0, rect.top() + 3.0);
        ui.painter().galley(pos, galley, color);
    }
    response
        .on_hover_text(format!("Open @{username}"))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}
