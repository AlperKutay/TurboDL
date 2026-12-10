//! The confirmation window (`NewDownloadWindow.tsx`, `.dialog` in `dialogs.css`): a separate OS
//! window per download waiting for confirmation, sized and titled as in `windows.ts`
//! (`openDialog`). It shows the link, the file name and folder (Browse… opens the system's folder
//! picker on a thread of its own), size, category and whether it can resume; Download now /
//! Download later / Cancel answer `AppCore` and close it. Closing the window cancels, as in TS
//! (`onDialogClosed`).
//!
//! The windows are egui deferred viewports: the main window declares them in each of its passes
//! (it keeps running while hidden in the tray, see `MainWindow::logic`), and each one repaints on
//! its own.

use std::path::PathBuf;
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};

use eframe::egui::{
    self, Align, CornerRadius, Frame, Key, Label, Layout, Margin, RichText, ViewportBuilder,
    ViewportClass, ViewportCommand, ViewportId, WindowLevel, vec2,
};
use turbodl_core::filename::sanitize_filename;
use turbodl_core::format::format_size;
use turbodl_core::manager::Mode;
use turbodl_core::model::{Category, NewDownload};

use super::icons::{self, IconName};
use super::modals::{ButtonKind, button, error_text, input};
use super::model::category_icon;
use super::theme::{paint_gradient, palette_of};
use crate::core::AppCore;
use crate::pending::{DownloadDecision, PendingDownload};

/// `windows.ts` `openDialog` for a download.
pub const TITLE: &str = "New download";
pub const SIZE: [f32; 2] = [580.0, 420.0];
pub const MIN_SIZE: [f32; 2] = [480.0, 360.0];

/// The window's form.
#[derive(Debug, Clone)]
pub struct ConfirmForm {
    pending_id: String,
    item: NewDownload,
    pub filename: String,
    pub dir: String,
    pub error: Option<String>,
    picking: bool,
    /// The name field took the keyboard (TS `autoFocus`).
    focused: bool,
}

impl ConfirmForm {
    pub fn new(pending: PendingDownload) -> Self {
        Self {
            filename: pending.item.filename.clone(),
            dir: pending.item.dir.clone(),
            pending_id: pending.pending_id,
            item: pending.item,
            error: None,
            picking: false,
            focused: false,
        }
    }

    pub fn pending_id(&self) -> &str {
        &self.pending_id
    }

    pub fn url(&self) -> &str {
        &self.item.url
    }

    pub fn category(&self) -> Category {
        self.item.category
    }

    /// `.facts`: each label with its value (in `<strong>`).
    pub fn facts(&self) -> [(&'static str, String); 2] {
        let size = match self.item.size {
            None => "Unknown".to_string(),
            size => format_size(size),
        };
        [
            ("Size: ", size),
            // TS reads "Kategori:", a Turkish leftover; the app is English
            ("Category: ", self.item.category.label().to_string()),
        ]
    }

    pub fn resumable_text(&self) -> &'static str {
        if self.item.resumable {
            "Can be resumed"
        } else {
            "Cannot be resumed"
        }
    }

    /// TS disables both download buttons while the name is blank.
    pub fn can_submit(&self) -> bool {
        !self.filename.trim().is_empty()
    }

    /// What to answer for `mode`, with the name made safe for the disk; `None` while the name
    /// is blank. Clears the last error.
    pub fn decision(&mut self, mode: Mode) -> Option<DownloadDecision> {
        if !self.can_submit() {
            return None;
        }
        self.error = None;
        Some(DownloadDecision {
            filename: sanitize_filename(&self.filename),
            dir: self.dir.clone(),
            mode,
        })
    }

    /// The core's answer: `true` when the window closes, else its error is shown.
    pub fn finish(&mut self, result: Result<(), String>) -> bool {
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

/// What the window asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    Now,
    Later,
    Cancel,
    Browse,
}

/// `.dialog-icon`: 40×40, radius 10, the accent gradient, the category's icon in white.
fn dialog_icon(ui: &mut egui::Ui, category: Category) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), egui::Sense::hover());
    paint_gradient(ui, rect, CornerRadius::same(10), 1.0);
    let icon = IconName::from_name(category_icon(category)).unwrap_or(IconName::File);
    let inner = egui::Rect::from_center_size(rect.center(), vec2(22.0, 22.0));
    icons::image(icon, 22.0, egui::Color32::WHITE).paint_at(ui, inner);
}

/// Draws the window's contents; what was clicked or pressed.
pub fn draw(ui: &mut egui::Ui, form: &mut ConfirmForm) -> Option<ConfirmAction> {
    let p = palette_of(ui);
    let mut action = None;
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        action = Some(ConfirmAction::Cancel);
    }
    // .dialog-actions: right-aligned at the bottom, 12 above, the dialog's 16 below. The ids are
    // the pending download's: egui keeps widget state by id across all windows.
    let footer = egui::Panel::bottom(("confirm-actions", &form.pending_id))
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
                    return Some(ConfirmAction::Now);
                }
                if button(ui, "Download later", ButtonKind::Plain, ready) {
                    return Some(ConfirmAction::Later);
                }
                button(ui, "Cancel", ButtonKind::Plain, true).then_some(ConfirmAction::Cancel)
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
            ui.push_id(form.pending_id.clone(), |ui| body(ui, form))
                .inner
        })
        .inner;
    action.or(footer).or(body)
}

/// Everything above the buttons.
fn body(ui: &mut egui::Ui, form: &mut ConfirmForm) -> Option<ConfirmAction> {
    let p = palette_of(ui);
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        dialog_icon(ui, form.category());
        ui.vertical(|ui| {
            ui.add(
                Label::new(
                    RichText::new("File download details")
                        .size(16.0)
                        .strong()
                        .color(p.text),
                )
                .wrap(),
            );
            ui.add_space(2.0);
            ui.add(
                Label::new(RichText::new(form.url()).size(12.0).color(p.muted))
                    .wrap()
                    .selectable(true),
            )
            .on_hover_text(form.url());
        });
    });
    ui.add_space(16.0);

    let label = |ui: &mut egui::Ui, text: &str| {
        ui.label(RichText::new(text).size(12.0).color(p.muted));
        ui.add_space(5.0);
    };
    label(ui, "File name");
    let name = input(
        ui,
        &mut form.filename,
        "",
        ui.available_width(),
        "File name",
    );
    if !std::mem::replace(&mut form.focused, true) {
        name.request_focus();
    }
    ui.add_space(12.0);

    label(ui, "Save to folder");
    let mut browse = false;
    // the input takes what the button leaves (one row high: the `horizontal` keeps the
    // right-to-left layout from taking the window's height)
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            browse = button(ui, "Browse…", ButtonKind::Plain, !form.is_picking());
            input(
                ui,
                &mut form.dir,
                "",
                ui.available_width(),
                "Save to folder",
            );
        });
    });
    ui.add_space(14.0);

    // .facts: wrapping, 6 apart vertically and 18 across
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
        for (fact, value) in form.facts() {
            ui.label(RichText::new(fact).color(p.muted));
            ui.label(RichText::new(value).strong().color(p.text));
            ui.add_space(18.0);
        }
        ui.label(RichText::new(form.resumable_text()).color(p.muted));
    });
    ui.add_space(10.0);
    if let Some(error) = &form.error {
        error_text(ui, error);
    }
    browse.then_some(ConfirmAction::Browse)
}

/// One confirmation window: its form and whether it is done.
pub struct ConfirmWindow {
    pub form: ConfirmForm,
    closed: bool,
    /// The folder picker's answer, while it is open.
    pick: Option<mpsc::Receiver<Option<PathBuf>>>,
}

impl ConfirmWindow {
    fn new(pending: PendingDownload) -> Self {
        Self {
            form: ConfirmForm::new(pending),
            closed: false,
            pick: None,
        }
    }

    /// Done: confirmed, cancelled or closed. The main window drops it at its next pass.
    pub fn close(&mut self) {
        self.closed = true;
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

fn lock(window: &Mutex<ConfirmWindow>) -> MutexGuard<'_, ConfirmWindow> {
    window.lock().unwrap_or_else(|e| e.into_inner())
}

/// The open confirmation windows, oldest first: one per pending download.
#[derive(Default)]
pub struct ConfirmWindows {
    windows: Vec<(String, Arc<Mutex<ConfirmWindow>>)>,
    icon: Option<Arc<egui::IconData>>,
}

impl ConfirmWindows {
    /// Opens a window for `pending` unless one is open for its id (the snapshot, `PendingOpened`
    /// and a `Resync` can all report the same id). `true` when it opened one.
    pub fn open(&mut self, pending: PendingDownload) -> bool {
        if self.is_open(&pending.pending_id) {
            return false;
        }
        let id = pending.pending_id.clone();
        self.windows
            .push((id, Arc::new(Mutex::new(ConfirmWindow::new(pending)))));
        true
    }

    pub fn is_open(&self, pending_id: &str) -> bool {
        self.windows.iter().any(|(id, _)| id == pending_id)
    }

    pub fn ids(&self) -> Vec<&str> {
        self.windows.iter().map(|(id, _)| id.as_str()).collect()
    }

    pub fn get(&self, pending_id: &str) -> Option<Arc<Mutex<ConfirmWindow>>> {
        self.windows
            .iter()
            .find(|(id, _)| id == pending_id)
            .map(|(_, window)| window.clone())
    }

    /// Drops the windows that are done; `true` when any was.
    pub fn prune(&mut self) -> bool {
        let before = self.windows.len();
        self.windows.retain(|(_, window)| !lock(window).is_closed());
        self.windows.len() != before
    }

    /// Declares every open window for this pass of the main window.
    pub fn show(&mut self, ctx: &egui::Context, core: &Arc<AppCore>) {
        let icon = self
            .icon
            .get_or_insert_with(|| {
                Arc::new(eframe::icon_data::from_png_bytes(super::ICON_PNG).unwrap_or_default())
            })
            .clone();
        for (id, window) in &self.windows {
            let builder = ViewportBuilder::default()
                .with_title(TITLE)
                .with_inner_size(SIZE)
                .with_min_inner_size(MIN_SIZE)
                .with_minimize_button(false)
                .with_maximize_button(false)
                .with_window_level(WindowLevel::AlwaysOnTop)
                .with_icon(icon.clone());
            let (id, window, core) = (id.clone(), window.clone(), core.clone());
            ctx.show_viewport_deferred(
                ViewportId::from_hash_of(("turbodl-confirm", &id)),
                builder,
                move |ui, class| {
                    run(ui, class, &id, &mut lock(&window), &core);
                },
            )
        }
    }
}

/// One pass of a confirmation window.
fn run(
    ui: &mut egui::Ui,
    _class: ViewportClass,
    pending_id: &str,
    window: &mut ConfirmWindow,
    core: &AppCore,
) {
    if window.is_closed() {
        return;
    }
    let ctx = ui.ctx().clone();
    if let Some(rx) = &window.pick {
        let answer = match rx.try_recv() {
            Ok(folder) => Some(folder),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        };
        if let Some(folder) = answer {
            window.pick = None;
            window.form.picked(folder);
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        }
    }
    let action = if ui.input(|i| i.viewport().close_requested()) {
        Some(ConfirmAction::Cancel)
    } else {
        draw(ui, &mut window.form)
    };
    match action {
        Some(ConfirmAction::Now | ConfirmAction::Later) => {
            let mode = if action == Some(ConfirmAction::Now) {
                Mode::Now
            } else {
                Mode::Later
            };
            if let Some(decision) = window.form.decision(mode)
                && window
                    .form
                    .finish(core.confirm_download(pending_id, decision))
            {
                window.close();
            }
        }
        Some(ConfirmAction::Cancel) => {
            core.cancel_pending(pending_id);
            window.close();
        }
        Some(ConfirmAction::Browse) => {
            if let Some(dir) = window.form.start_pick() {
                // the picker has no parent window: an always-on-top window could hide it
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
                window.pick = Some(pick_folder(&ctx, dir));
            }
        }
        None => {}
    }
    if window.is_closed() {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}

/// The system's folder picker (TS `chooseFolder`), on a thread of its own so no window waits for
/// it; repaints the window that asked when it answers.
pub(crate) fn pick_folder(ctx: &egui::Context, start: String) -> mpsc::Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    let viewport = ctx.viewport_id();
    std::thread::spawn(move || {
        let mut dialog = rfd::AsyncFileDialog::new();
        if !start.trim().is_empty() {
            dialog = dialog.set_directory(&start);
        }
        let folder = pollster::block_on(dialog.pick_folder()).map(|f| f.path().to_path_buf());
        let _ = tx.send(folder);
        ctx.request_repaint_of(viewport);
    });
    rx
}
