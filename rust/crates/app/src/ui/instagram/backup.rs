//! A backup's dialog and panel (`SavedBackup.tsx`; `.backup-panel`, `.backup-text` in `styles.css`): what starting a
//! backup means (how many posts, roughly how large, where they go, its warnings), and the running or last backup with
//! Done · Left · Failed · New and Stop, Continue or sign-in.

use std::sync::Arc;

use eframe::egui::{
    self, Align, CornerRadius, Frame, Label, Layout, Margin, RichText, Stroke, vec2,
};
use turbodl_core::format::format_bytes;
use turbodl_core::instagram::backup::{BackupState, BackupView};
use turbodl_core::instagram::backups::{BackupPlan, StartResult};
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::screen_job::ScreenBackupView;

use super::NOT_SIGNED_IN;
use super::grid::paint_cover;
use super::pictures::{COVER, Pictures};
use super::state::grouped;
use super::state::profile_list::list_owns_backup;
use super::state::saved::{BackupAction, Listed, backup_action, panel_state, panel_warnings};
use crate::core::{AppCore, Reply};
use crate::ui::fonts;
use crate::ui::modals::{self, ButtonKind, button};
use crate::ui::theme::{BODY_SIZE, paint_gradient, palette_of};

/// What a backup's confirmation shows (TS `BackupConfirm`'s props, those the screens use).
pub struct Confirm<'a> {
    pub title: &'a str,
    pub folder: &'a str,
    /// The whole line saying where the files go, when more than one folder is filled.
    pub place: Option<&'a str>,
    /// What the count counts.
    pub unit: &'a str,
    pub plan: &'a BackupPlan,
    /// What else this backup means (how long it takes seen signed out).
    pub note: Option<&'a str>,
    /// Why the backup can't start with what is chosen: Start is off.
    pub start_blocked: Option<&'a str>,
    /// The start was asked for and isn't answered yet: Start waits, and the dialog stays until the answer.
    pub starting: bool,
    /// Why the start was refused.
    pub error: Option<&'a str>,
}

/// What the confirmation asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    Start,
    Close,
}

/// The lines of the plan's first paragraph: how many, and how large.
pub fn plan_text(plan: &BackupPlan, unit: &str) -> String {
    let count = match plan.count {
        Some(count) => format!("{} {unit}", grouped(count)),
        None => format!("Instagram doesn't say how many {unit} it holds."),
    };
    let size = match plan.bytes {
        Some(bytes) => format!(
            "About {} (an estimate from the posts loaded so far).",
            format_bytes(Some(bytes))
        ),
        None => "No size estimate yet.".to_string(),
    };
    format!("{count} {size}")
}

/// TS `BackupConfirm`: the dialog over the window; what was asked of it.
pub fn confirm(ctx: &egui::Context, c: &Confirm<'_>) -> Option<ConfirmAction> {
    confirm_with(ctx, c, |_| {})
}

/// [`confirm`] with the choice of what the backup saves (TS `children`), drawn after the warnings and before why it
/// can't start.
pub fn confirm_with(
    ctx: &egui::Context,
    c: &Confirm<'_>,
    children: impl FnOnce(&mut egui::Ui),
) -> Option<ConfirmAction> {
    let too_big = matches!((c.plan.bytes, c.plan.free_bytes), (Some(b), Some(f)) if b > f as f64);
    let shown = modals::show(
        ctx,
        c.title,
        &mut (),
        |ui, _| {
            let p = palette_of(ui);
            let para = |ui: &mut egui::Ui, text: &str, color| {
                ui.add(Label::new(RichText::new(text).color(color)).wrap());
                ui.add_space(10.0);
            };
            para(ui, &plan_text(c.plan, c.unit), p.text);
            let place = c.place.map(str::to_string).unwrap_or_else(|| {
                format!(
                    "Every photo and video goes into {}. A later backup saves only what is new.",
                    c.folder
                )
            });
            para(ui, &place, p.muted);
            if let Some(note) = c.note {
                para(ui, note, p.text);
            }
            if c.plan.resumes {
                para(
                    ui,
                    "An earlier backup stopped before the end; this one goes on from there.",
                    p.text,
                );
            }
            if c.plan.large {
                para(
                    ui,
                    "This holds more than 1,000 posts. Backing it up may take many hours, and Instagram may ask \
                     TurboDL to slow down.",
                    p.danger,
                );
            }
            if too_big {
                let free = format_bytes(c.plan.free_bytes.map(|f| f as f64));
                para(
                    ui,
                    &format!("That is more than the free space on this drive ({free} free)."),
                    p.danger,
                );
            }
            children(ui);
            for text in [c.start_blocked, c.error].into_iter().flatten() {
                para(ui, text, p.danger);
            }
            None
        },
        |ui, _| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let label = if c.starting {
                "Starting…"
            } else {
                "Start backup"
            };
            if button(
                ui,
                label,
                ButtonKind::Primary,
                !c.starting && c.start_blocked.is_none(),
            ) {
                return Some(ConfirmAction::Start);
            }
            button(ui, "Cancel", ButtonKind::Plain, !c.starting).then_some(ConfirmAction::Close)
        },
    );
    if shown.close && !c.starting {
        return Some(ConfirmAction::Close);
    }
    shown.action
}

/// TS `STATES`.
pub fn state_text(state: BackupState) -> &'static str {
    match state {
        BackupState::Running => "Backing up…",
        BackupState::Stopped => "Backup stopped",
        BackupState::Finished => "Backup finished",
        BackupState::SignedOut => "Instagram signed TurboDL out. Sign in again, then continue.",
        BackupState::RateLimited => "Instagram asked TurboDL to slow down. Continue later.",
        BackupState::Failed => "Backup failed",
    }
}

/// A backup's start refused: its words.
pub fn start_error(result: StartResult) -> Result<(), String> {
    match result {
        StartResult::Ok => Ok(()),
        StartResult::Refused { error, .. } => Err(error),
    }
}

/// What the panel tells its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelEvent {
    /// Signed in from the panel: the screen reads the account again.
    SignedIn,
}

/// The sign-in's answer and, once it signed in, Continue's.
type SignedInThenResumed = (Result<bool, String>, Result<(), String>);

/// The backup panel's own state (TS `BackupPanel`'s `error` and `busy`) and the commands it waits for.
#[derive(Default)]
pub struct BackupPanel {
    pub error: Option<String>,
    busy: bool,
    resume: Option<Reply<Result<(), String>>>,
    sign_in: Option<Reply<SignedInThenResumed>>,
    /// Continue goes to the list (the backup is the list's).
    listed: Option<Listed>,
}

/// Continue: the list's when the backup is the list's own, else the backup's.
async fn resume(core: Arc<AppCore>, listed: bool) -> Result<(), String> {
    if listed {
        core.continue_profile_list().await
    } else {
        start_error(core.continue_backup().await)
    }
}

impl BackupPanel {
    fn resume(&mut self, core: &Arc<AppCore>) {
        self.error = None;
        let listed = self.listed == Some(Listed::Resumable);
        self.resume = Some(core.spawn(move |c| resume(c, listed)));
    }

    /// Signed out midway: sign in again, then go on where it stopped, in one task (TS `signIn`'s one async
    /// closure), so the backup goes on even when the panel is gone meanwhile (its screen left). What Continue goes
    /// to is taken now, at the click.
    fn sign_in(&mut self, core: &Arc<AppCore>) {
        self.busy = true;
        let listed = self.listed == Some(Listed::Resumable);
        self.sign_in = Some(core.spawn(move |c| async move {
            match c.instagram_sign_in(None).await {
                Ok(true) => (Ok(true), resume(c, listed).await),
                other => (other, Ok(())),
            }
        }));
    }

    /// Takes the answers that came.
    fn poll(&mut self) -> Option<PanelEvent> {
        if let Some(answer) = self.resume.as_mut().and_then(Reply::try_take) {
            self.resume = None;
            if let Err(err) = answer {
                self.error = Some(err);
            }
        }
        let (answer, resumed) = self.sign_in.as_mut().and_then(Reply::try_take)?;
        self.sign_in = None;
        self.busy = false;
        match answer {
            Ok(true) => {
                // went on where it stopped, in the sign-in's task
                self.error = resumed.err();
                Some(PanelEvent::SignedIn)
            }
            Ok(false) => {
                self.error = Some(NOT_SIGNED_IN.into());
                None
            }
            Err(err) => {
                self.error = Some(err);
                None
            }
        }
    }

    /// The running or last backup: its post, Done · Left · Failed · New, and Stop, Continue or sign-in. `screen`:
    /// the profile backup the screen started (it goes on between its parts: Stop); its warnings show on its own
    /// profile's screen (`username`). `list`: the profile list, whose own backup goes on through it.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        backup: &BackupView,
        screen: Option<&ScreenBackupView>,
        list: Option<&ProfileListView>,
        username: Option<&str>,
    ) -> Option<PanelEvent> {
        let event = self.poll();
        let p = palette_of(ui);
        let shown = panel_state(backup, screen);
        self.listed = list_owns_backup(backup, list);
        let action = backup_action(shown.state, self.listed);
        let own = screen
            .filter(|s| username.is_some_and(|u| s.username.to_lowercase() == u.to_lowercase()));
        let warnings = panel_warnings(backup, own);
        Frame::new()
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let (rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), egui::Sense::hover());
                    let texture = backup
                        .cover
                        .as_deref()
                        .and_then(|url| pictures.get(ui.ctx(), url, COVER));
                    paint_cover(ui, rect, CornerRadius::same(8), texture.as_ref(), p.panel_2);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        match action {
                            BackupAction::Stop => {
                                if button(ui, "Stop", ButtonKind::Plain, true) {
                                    drop(core.spawn(|c| async move { c.stop_backup().await }));
                                }
                            }
                            BackupAction::Continue => {
                                if button(ui, "Continue", ButtonKind::Plain, true) {
                                    self.resume(core);
                                }
                            }
                            BackupAction::SignIn => {
                                if button(
                                    ui,
                                    "Sign in to Instagram",
                                    ButtonKind::Primary,
                                    !self.busy,
                                ) {
                                    self.sign_in(core);
                                }
                            }
                            BackupAction::None => {}
                        }
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                RichText::new(&backup.name)
                                    .font(fonts::bold(BODY_SIZE))
                                    .color(p.text),
                            );
                            let mut state = state_text(shown.state).to_string();
                            if let Some(error) = &shown.error {
                                state.push_str(&format!(": {error}"));
                            }
                            ui.add(Label::new(RichText::new(state).color(p.text)).wrap());
                            let muted = |ui: &mut egui::Ui, text: &str| {
                                ui.add(Label::new(RichText::new(text).color(p.muted)).wrap());
                            };
                            if backup.reading == Some(true) {
                                muted(ui, "Signed out: reading each post from its own page");
                            }
                            let left = backup
                                .left
                                .map_or_else(|| "?".to_string(), |l| l.to_string());
                            muted(
                                ui,
                                &format!(
                                    "Done {} · Left {left} · Failed {} · New {}",
                                    backup.done, backup.failed, backup.saved
                                ),
                            );
                            if let Some(n) = backup.sign_in_only.filter(|n| *n > 0) {
                                muted(ui, &format!("{n} shown only to signed-in visitors"));
                            }
                            if let Some(warning) = &backup.warning {
                                muted(ui, warning);
                            }
                            for warning in &warnings {
                                muted(ui, warning);
                            }
                            if shown.state == BackupState::Running {
                                progress(ui, backup.progress);
                            }
                            if let Some(error) = &self.error {
                                ui.add(Label::new(RichText::new(error).color(p.danger)).wrap());
                            }
                        });
                    });
                });
            });
        event
    }
}

/// `<progress>`: 6 high, the whole width, filled as far as `value` (0…1).
fn progress(ui: &mut egui::Ui, value: f64) {
    let p = palette_of(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), p.panel_2);
    let fill = rect.width() * value.clamp(0.0, 1.0) as f32;
    if fill > 0.0 {
        let done = egui::Rect::from_min_size(rect.min, vec2(fill, rect.height()));
        paint_gradient(ui, done, CornerRadius::same(3), 1.0);
    }
}
