//! The confirmation window (`NewDownloadWindow.tsx`, `.dialog` in `dialogs.css`): a separate OS
//! window per download waiting for confirmation, sized and titled as in `windows.ts`
//! (`openDialog`). It shows the link, the file name and folder (Browse… opens the system's folder
//! picker on a thread of its own), size, category and whether it can resume; Download now /
//! Download later / Cancel answer `AppCore` and close it. Closing the window cancels, as in TS
//! (`onDialogClosed`).
//!
//! A video page waiting for its choice gets the other kind of confirmation window, "Download
//! video" (`media_window.rs`), and an Instagram link (or picks from Saved or a profile) the
//! Instagram picker (`instagram/picker.rs`), with the same machinery: one window per pending id,
//! closing it cancels.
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
use turbodl_core::model::{Category, DecisionMode, NewDownload, PendingMedia};

use super::fonts;
use super::icons::{self, IconName};
use super::instagram::picker::{self, PickerAction, PickerWindow};
use super::instagram::pictures::Pictures;
use super::media_window::{self, MediaAction, MediaWindow};
use super::modals::{ButtonKind, button, error_text, input};
use super::model::category_icon;
use super::theme::{BODY_SIZE, paint_gradient, palette_of};
use crate::core::AppCore;
use crate::pending::{DownloadDecision, PendingDownload, PendingInstagram};

/// `windows.ts` `openDialog` for a download.
pub const TITLE: &str = "New download";
pub const SIZE: [f32; 2] = [580.0, 420.0];
pub const MIN_SIZE: [f32; 2] = [480.0, 360.0];

/// The ids of the egui state a window's widgets keep in the context's memory (a text field's
/// `TextEditState`, a panel's `PanelState`, a scroll area's state). egui never frees any of it:
/// once the window is gone, [`Self::forget`] does.
#[derive(Debug, Clone, Default)]
pub struct StateIds(Vec<egui::Id>);

impl StateIds {
    /// Notes that a widget with `id` keeps state for this window.
    pub fn record(&mut self, id: egui::Id) {
        if !self.0.contains(&id) {
            self.0.push(id);
        }
    }

    pub fn ids(&self) -> &[egui::Id] {
        &self.0
    }

    /// Removes the noted state (and the keyboard focus, if one of them has it) from `ctx`.
    pub fn forget(&self, ctx: &egui::Context) {
        ctx.data_mut(|data| {
            for id in &self.0 {
                data.remove::<egui::widgets::text_edit::TextEditState>(*id);
                data.remove::<egui::PanelState>(*id);
                data.remove::<egui::containers::scroll_area::State>(*id);
            }
        });
        ctx.memory_mut(|memory| {
            for id in &self.0 {
                memory.surrender_focus(*id);
            }
        });
    }
}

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
    /// The widget state this form leaves in egui's memory.
    pub(crate) owned: StateIds,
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
            owned: StateIds::default(),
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
    let footer_salt = ("confirm-actions", form.pending_id.clone());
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
                        .font(fonts::bold(16.0))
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
    form.owned.record(name.id);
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
    ui.add_space(14.0);

    // .facts: wrapping, 6 apart vertically and 18 across
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
        for (fact, value) in form.facts() {
            ui.label(RichText::new(fact).color(p.muted));
            ui.label(
                RichText::new(value)
                    .font(fonts::bold(BODY_SIZE))
                    .color(p.text),
            );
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

/// What a confirmation window holds: a download's form, a video page's window, or an Instagram
/// picker.
pub enum Contents {
    Download(Box<ConfirmForm>),
    Media(Box<MediaWindow>),
    Instagram(Box<PickerWindow>),
}

impl Contents {
    /// The OS window's title and size (`windows.ts` `openDialog`).
    pub fn title_and_size(&self) -> (&'static str, [f32; 2]) {
        match self {
            Contents::Download(_) => (TITLE, SIZE),
            Contents::Media(_) => (media_window::TITLE, media_window::SIZE),
            Contents::Instagram(_) => (picker::TITLE, picker::SIZE),
        }
    }

    /// The widget state this window leaves in egui's memory.
    pub fn owned(&self) -> &StateIds {
        match self {
            Contents::Download(form) => &form.owned,
            Contents::Media(media) => &media.form.owned,
            Contents::Instagram(window) => &window.form.owned,
        }
    }

    fn picked(&mut self, folder: Option<PathBuf>) {
        match self {
            Contents::Download(form) => form.picked(folder),
            Contents::Media(media) => media.form.picked(folder),
            // the picker has no folder to pick
            Contents::Instagram(_) => {}
        }
    }
}

/// One confirmation window: what it shows and whether it is done.
pub struct ConfirmWindow {
    pub contents: Contents,
    closed: bool,
    /// The folder picker's answer, while it is open.
    pick: Option<mpsc::Receiver<Option<PathBuf>>>,
}

impl ConfirmWindow {
    fn new(contents: Contents) -> Self {
        Self {
            contents,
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

    /// Takes the answers a video window waits for (closing it once its choice was taken);
    /// `true` when one came.
    fn poll(&mut self) -> bool {
        let (changed, done) = match &mut self.contents {
            Contents::Media(media) => {
                let polled = media.poll();
                (polled.changed, polled.done)
            }
            Contents::Instagram(window) => {
                let polled = window.poll();
                (polled.changed, polled.done)
            }
            Contents::Download(_) => return false,
        };
        if done {
            self.close();
        }
        changed
    }
}

fn lock(window: &Mutex<ConfirmWindow>) -> MutexGuard<'_, ConfirmWindow> {
    window.lock().unwrap_or_else(|e| e.into_inner())
}

fn viewport_id(pending_id: &str) -> ViewportId {
    ViewportId::from_hash_of(("turbodl-confirm", pending_id))
}

/// The open confirmation windows, oldest first: one per pending confirmation, of any kind.
#[derive(Default)]
pub struct ConfirmWindows {
    windows: Vec<(String, Arc<Mutex<ConfirmWindow>>)>,
    icon: Option<Arc<egui::IconData>>,
    /// The pictures the pickers show (shared with the main window).
    pictures: Pictures,
}

impl ConfirmWindows {
    /// The windows, their pictures from `pictures`.
    pub fn with_pictures(pictures: Pictures) -> Self {
        Self {
            pictures,
            ..Self::default()
        }
    }

    /// Opens a window for `pending` unless one is open for its id (the snapshot, `PendingOpened`
    /// and a `Resync` can all report the same id). `true` when it opened one.
    pub fn open(&mut self, pending: PendingDownload) -> bool {
        let id = pending.pending_id.clone();
        self.push(id, || {
            Contents::Download(Box::new(ConfirmForm::new(pending)))
        })
    }

    /// [`Self::open`] for a video page: the "Download video" window.
    pub fn open_media(&mut self, pending: PendingMedia) -> bool {
        let id = pending.pending_id.clone();
        self.push(id, || Contents::Media(Box::new(MediaWindow::new(pending))))
    }

    /// [`Self::open`] for an Instagram link or picks: the picker, reading its page at once.
    pub fn open_instagram(&mut self, pending: PendingInstagram) -> bool {
        let id = pending.pending_id.clone();
        self.push(id, || {
            Contents::Instagram(Box::new(PickerWindow::new(pending)))
        })
    }

    fn push(&mut self, id: String, contents: impl FnOnce() -> Contents) -> bool {
        if self.is_open(&id) {
            return false;
        }
        self.windows
            .push((id, Arc::new(Mutex::new(ConfirmWindow::new(contents())))));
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

    /// Drops the windows that are done, and the widget state egui kept for them in `ctx`;
    /// `true` when any was.
    pub fn prune(&mut self, ctx: &egui::Context) -> bool {
        let before = self.windows.len();
        self.windows.retain(|(_, window)| {
            let window = lock(window);
            let closed = window.is_closed();
            if closed {
                window.contents.owned().forget(ctx);
            }
            !closed
        });
        self.windows.len() != before
    }

    /// Runs the video windows' commands from the main window's logic: starts the probes they
    /// asked for and takes the answers that came, repainting each window that got one. (The core
    /// wakes only the main window when a command ends, and a deferred window runs only when it is
    /// repainted.) A window whose choice was taken closes ([`Self::prune`] drops it).
    pub fn poll(&self, ctx: &egui::Context, core: &Arc<AppCore>) {
        for (id, window) in &self.windows {
            let mut window = lock(window);
            match &mut window.contents {
                Contents::Media(media) => media.start_probes(core),
                Contents::Instagram(picker) => picker.start_commands(core),
                Contents::Download(_) => {}
            }
            if window.poll() {
                ctx.request_repaint_of(viewport_id(id));
            }
        }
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
            let (title, size, instagram) = {
                let window = lock(window);
                let (title, size) = window.contents.title_and_size();
                (
                    title,
                    size,
                    matches!(window.contents, Contents::Instagram(_)),
                )
            };
            // `windows.ts`: the picker can be minimized and maximized, and isn't kept on top
            let level = if instagram {
                WindowLevel::Normal
            } else {
                WindowLevel::AlwaysOnTop
            };
            let builder = ViewportBuilder::default()
                .with_title(title)
                .with_inner_size(size)
                .with_min_inner_size(MIN_SIZE)
                .with_minimize_button(instagram)
                .with_maximize_button(instagram)
                .with_window_level(level)
                .with_icon(icon.clone());
            let (id, window, core) = (id.clone(), window.clone(), core.clone());
            let pictures = self.pictures.clone();
            ctx.show_viewport_deferred(viewport_id(&id), builder, move |ui, class| {
                run(ui, class, &id, &mut lock(&window), &core, &pictures);
            })
        }
    }
}

/// What a window's contents asked of the window.
enum WindowAction {
    Close,
    /// Open the folder picker in this folder.
    Browse(String),
}

/// One pass of a confirmation window.
fn run(
    ui: &mut egui::Ui,
    _class: ViewportClass,
    pending_id: &str,
    window: &mut ConfirmWindow,
    core: &Arc<AppCore>,
    pictures: &Pictures,
) {
    let ctx = ui.ctx().clone();
    window.poll();
    if window.is_closed() {
        ctx.request_repaint_of(ViewportId::ROOT);
        return;
    }
    if let Some(rx) = &window.pick {
        let answer = match rx.try_recv() {
            Ok(folder) => Some(folder),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        };
        if let Some(folder) = answer {
            window.pick = None;
            window.contents.picked(folder);
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        }
    }
    let close_requested = ui.input(|i| i.viewport().close_requested());
    let action = match &mut window.contents {
        Contents::Download(form) => run_download(ui, close_requested, pending_id, form, core),
        Contents::Media(media) => run_media(ui, close_requested, pending_id, media, core),
        Contents::Instagram(picker) => {
            run_instagram(ui, close_requested, pending_id, picker, core, pictures)
        }
    };
    match action {
        Some(WindowAction::Close) => window.close(),
        Some(WindowAction::Browse(dir)) => {
            // the picker has no parent window: an always-on-top window could hide it
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
            window.pick = Some(pick_folder(&ctx, dir));
        }
        None => {}
    }
    if window.is_closed() {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}

/// One pass of a download's window: the core takes the choice at once.
fn run_download(
    ui: &mut egui::Ui,
    close_requested: bool,
    pending_id: &str,
    form: &mut ConfirmForm,
    core: &AppCore,
) -> Option<WindowAction> {
    let action = if close_requested {
        Some(ConfirmAction::Cancel)
    } else {
        draw(ui, form)
    };
    match action? {
        action @ (ConfirmAction::Now | ConfirmAction::Later) => {
            let mode = if action == ConfirmAction::Now {
                Mode::Now
            } else {
                Mode::Later
            };
            let decision = form.decision(mode)?;
            form.finish(core.confirm_download(pending_id, decision))
                .then_some(WindowAction::Close)
        }
        ConfirmAction::Cancel => {
            core.cancel_pending(pending_id);
            Some(WindowAction::Close)
        }
        ConfirmAction::Browse => form.start_pick().map(WindowAction::Browse),
    }
}

/// One pass of a video page's window: probes and the choice go to the core through `spawn`; the
/// window closes once the choice was taken ([`ConfirmWindow::poll`]).
fn run_media(
    ui: &mut egui::Ui,
    close_requested: bool,
    pending_id: &str,
    media: &mut MediaWindow,
    core: &Arc<AppCore>,
) -> Option<WindowAction> {
    let action = if close_requested {
        Some(MediaAction::Cancel)
    } else {
        media_window::draw(ui, &mut media.form)
    };
    let result = match action {
        Some(MediaAction::Now) => {
            media.submit(core, DecisionMode::Now);
            None
        }
        Some(MediaAction::Later) => {
            media.submit(core, DecisionMode::Later);
            None
        }
        Some(MediaAction::Cancel) => {
            core.cancel_pending(pending_id);
            Some(WindowAction::Close)
        }
        Some(MediaAction::Browse) => media.form.start_pick().map(WindowAction::Browse),
        None => None,
    };
    // what a click asked for (Get qualities, a stream item)
    media.start_probes(core);
    result
}

/// One pass of an Instagram picker: its read, sign-in and download go to the core through `spawn`;
/// the window closes once the download was taken ([`ConfirmWindow::poll`]).
fn run_instagram(
    ui: &mut egui::Ui,
    close_requested: bool,
    pending_id: &str,
    window: &mut PickerWindow,
    core: &Arc<AppCore>,
    pictures: &Pictures,
) -> Option<WindowAction> {
    let action = if close_requested {
        Some(PickerAction::Cancel)
    } else {
        picker::draw(ui, &mut window.form, pictures)
    };
    // what a click asked for (Try again, sign in, a download)
    window.start_commands(core);
    match action? {
        // TS: closing the window cancels the request (`onDialogClosed`), whatever closed it
        PickerAction::Cancel | PickerAction::Close => {
            core.cancel_pending(pending_id);
            Some(WindowAction::Close)
        }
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
