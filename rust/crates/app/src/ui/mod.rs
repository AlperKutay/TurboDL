//! The window (`MainWindow.tsx`): toolbar, bridge banner, sidebar, the downloads table with its
//! details panel and context menu, the status bar, the dialogs and the scheduler's countdown,
//! drawn with egui from what [`AppCore`] reports, plus a confirmation window per pending download
//! or video page and the tray icon, whose commands (and a second launch's) come in as
//! [`WindowCommand`]s. The scheduler's after-all quit takes the tray Quit's path. The UI-free
//! parts are `model` (texts, filters), `state` (the core's state as events update it),
//! `selection` (the table's selection rules) and the dialogs' forms.

pub mod confirm_window;
pub mod context_menu;
pub mod countdown;
pub mod details;
pub mod fonts;
pub mod icons;
pub mod instagram;
pub mod media_window;
pub mod modals;
pub mod model;
pub mod scheduler;
pub mod selection;
pub mod settings;
pub mod sidebar;
pub mod state;
pub mod status_bar;
pub mod table;
pub mod telegram_section;
pub mod theme;
pub mod toolbar;
pub mod tray;

use std::any::Any;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use eframe::egui::{self, Frame, ViewportCommand, ViewportId};
use turbodl_core::settings::Settings;

use crate::cli_install::CliStatus;
use crate::core::{AppCore, Events, Reply};
use confirm_window::{ConfirmWindows, pick_folder};
use context_menu::{MenuAction, MenuState};
use instagram::pictures::Pictures;
use instagram::screens::Screens;
use modals::add_url::{self, AddUrlForm, clipboard_url};
use modals::delete::{self, DeleteAction, DeleteForm};
use modals::refresh_url::{self, RefreshForm};
use model::{Counts, Filter, sidebar_counts};
use scheduler::{SchedulerAction, SchedulerForm};
use selection::Selection;
use settings::{SaveRequest, SettingsAction, SettingsForm};
use sidebar::{Choice, Section};
use state::UiState;
use table::{OpenAction, Shortcut, TableInput, TableRows, open_action};
use telegram_section::{TelegramAnswer, TelegramCall};
use toolbar::ToolbarAction;
use turbodl_core::telegram::types::{TelegramPairResult, TokenChangeError};

/// The main window's title (`document.title`).
pub const TITLE: &str = "TurboDL";
/// The window's size and minimum size (`windows.ts`).
pub const SIZE: [f32; 2] = [1120.0, 700.0];
pub const MIN_SIZE: [f32; 2] = [780.0, 440.0];

/// The app icon (`assets/icons/icon.png`, the Electron app's), embedded.
pub const ICON_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/icons/icon.png"
));

/// Reads the clipboard's text (`None` when there is none or it can't be read). Injected so tests
/// never touch the owner's clipboard.
pub type ClipboardReader = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The system clipboard.
pub fn system_clipboard() -> ClipboardReader {
    Arc::new(|| arboard::Clipboard::new().ok()?.get_text().ok())
}

/// What closing the main window does (`windows.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Hide it in the tray; downloads go on.
    Hide,
    /// Quit the app.
    Quit,
}

/// `closeToTray` hides the window, but only when there is a tray to bring it back from.
pub fn close_action(close_to_tray: bool, tray_available: bool) -> CloseAction {
    if close_to_tray && tray_available {
        CloseAction::Hide
    } else {
        CloseAction::Quit
    }
}

/// What the main window is asked to do from outside: the tray, a second launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCommand {
    /// Show the window and bring it forward.
    Show,
    /// Pause what runs and waits (`manager.stopAll`).
    PauseAll,
    /// Close the window for good: `main` then shuts the core down.
    Quit,
}

/// Sends [`WindowCommand`]s to the main window from any thread and wakes it, hidden or not.
#[derive(Clone)]
pub struct WindowRemote {
    tx: mpsc::Sender<WindowCommand>,
    ctx: egui::Context,
}

impl WindowRemote {
    /// False (and nothing done) once the window is gone.
    pub fn send(&self, command: WindowCommand) -> bool {
        let sent = self.tx.send(command).is_ok();
        if sent {
            self.ctx.request_repaint_of(ViewportId::ROOT);
        }
        sent
    }
}

/// The dialog on top of the window (TS `ModalState`), with the command it waits for.
enum Modal {
    Add {
        form: AddUrlForm,
        reply: Option<Reply<Result<(), String>>>,
    },
    Delete {
        form: DeleteForm,
        reply: Option<Reply<()>>,
    },
    Refresh(RefreshForm),
    Scheduler {
        form: SchedulerForm,
        reply: Option<Reply<Settings>>,
    },
    Settings {
        form: Box<SettingsForm>,
        reply: Option<Reply<Settings>>,
        /// Browse…'s folder picker, open.
        pick: Option<mpsc::Receiver<Option<PathBuf>>>,
        /// The extension install, running.
        install: Option<Reply<Result<PathBuf, String>>>,
        /// The command line tool's status, being read.
        cli: Option<Reply<CliStatus>>,
        /// Its install or remove, running; then the status afterwards.
        cli_change: Option<Reply<(Result<(), String>, CliStatus)>>,
        /// The Telegram section's call, running.
        telegram: Option<Reply<TelegramAnswer>>,
    },
}

pub struct MainWindow {
    core: Arc<AppCore>,
    events: Events,
    state: UiState,
    filter: Filter,
    /// The listed rows, rebuilt when the downloads or the filter change (`rows_key`).
    rows: TableRows,
    rows_key: Option<(u64, Filter)>,
    counts: Counts,
    /// May hold rows the filter hides (TS keeps `selected` and lists `selectedIds`, the listed
    /// ones); ids of removed downloads are dropped.
    selection: Selection,
    /// The details panel's download: the topmost selected listed row.
    current: Option<String>,
    menu: Option<MenuState>,
    modal: Option<Modal>,
    confirms: ConfirmWindows,
    /// The Instagram screens' and pickers' pictures.
    pictures: Pictures,
    /// Which section shows (the downloads, Saved, Profiles) and Instagram's screens.
    screens: Screens,
    clipboard: ClipboardReader,
    /// Add URL's clipboard link, being read.
    prefill: Option<mpsc::Receiver<String>>,
    /// `--hidden`: hide the window eframe shows after its first frame (if there is a tray).
    hide_on_start: bool,
    remote: WindowRemote,
    commands: mpsc::Receiver<WindowCommand>,
    /// The tray icon, kept alive with the window. Without one, closing quits and `--hidden`
    /// shows the window anyway: nothing could bring it back.
    tray: Option<Box<dyn Any>>,
    /// Quit was chosen: the close that follows is not turned into a hide.
    quitting: bool,
}

impl MainWindow {
    /// `fonts`: [`fonts::system`] in the app; tests pass [`fonts::bundled`], the same on every OS.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        core: Arc<AppCore>,
        hidden: bool,
        clipboard: ClipboardReader,
        fonts: egui::FontDefinitions,
    ) -> Self {
        theme::install(&cc.egui_ctx);
        cc.egui_ctx.set_fonts(fonts);
        icons::install(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        // the main window's pass keeps the state and declares the confirmation windows
        core.set_waker(move || ctx.request_repaint_of(ViewportId::ROOT));
        // subscribe, then take the snapshot: nothing in between is lost
        let events = core.subscribe();
        let state = UiState::new(core.snapshot());
        let pictures = Pictures::default();
        let (tx, commands) = mpsc::channel();
        let remote = WindowRemote {
            tx,
            ctx: cc.egui_ctx.clone(),
        };
        let mut window = Self {
            core,
            events,
            state,
            filter: Filter::All,
            rows: TableRows::default(),
            rows_key: None,
            counts: Counts::default(),
            selection: Selection::default(),
            current: None,
            menu: None,
            modal: None,
            confirms: ConfirmWindows::with_pictures(pictures.clone()),
            pictures,
            screens: Screens::default(),
            clipboard,
            prefill: None,
            hide_on_start: hidden,
            remote,
            commands,
            tray: None,
            quitting: false,
        };
        window.sync_rows();
        window
    }

    /// Sends commands to this window (the tray's handlers, a second launch).
    pub fn remote(&self) -> WindowRemote {
        self.remote.clone()
    }

    /// The list dialog's open dialog for a .txt (tests give one that never shows a window).
    pub fn set_list_file_picker(&mut self, picker: instagram::list_dialog::FilePicker) {
        self.screens.file_picker = picker;
    }

    /// Keeps the tray icon alive with the window; set before its first pass.
    pub fn set_tray(&mut self, tray: Box<dyn Any>) {
        self.tray = Some(tray);
    }

    fn on_command(&mut self, ctx: &egui::Context, command: WindowCommand) {
        match command {
            WindowCommand::Show => {
                // TS `showMain`: restore only a minimized window (a maximized one stays so)
                if ctx.input(|i| i.viewport().minimized) == Some(true) {
                    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Minimized(false));
                }
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(true));
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
            }
            WindowCommand::PauseAll => self.core.stop_all(),
            WindowCommand::Quit => {
                self.quitting = true;
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            }
        }
    }

    /// The OS asked to close the window (its close button, Alt+F4): hide it in the tray, or let
    /// the close go through and quit (`windows.ts`).
    fn on_close_request(&mut self, ctx: &egui::Context) {
        let action = close_action(self.state.settings.close_to_tray, self.tray.is_some());
        match action {
            CloseAction::Hide => {
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::CancelClose);
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(false));
            }
            CloseAction::Quit => self.quitting = true,
        }
    }

    /// Rebuilds the rows (and the sidebar's counts) after a change of the downloads or the
    /// filter; drops removed downloads from the selection and a menu whose download is gone.
    fn sync_rows(&mut self) {
        let revision = self.state.revision();
        let key = (revision, self.filter);
        if self.rows_key == Some(key) {
            return;
        }
        if self.rows_key.map(|(r, _)| r) != Some(revision) {
            self.counts = sidebar_counts(self.state.downloads());
            let state = &self.state;
            self.selection.retain(|id| state.get(id).is_some());
        }
        self.rows_key = Some(key);
        self.rows = TableRows::build(self.state.downloads(), self.filter);
        if let Some(menu) = &self.menu
            && self.state.get(&menu.id).is_none()
        {
            self.menu = None;
        }
        self.selection_changed();
    }

    fn selection_changed(&mut self) {
        self.current = self
            .selection
            .first_in(self.rows.rows())
            .map(str::to_string);
    }

    /// TS `selectedIds.length > 0`: a selected row is listed.
    fn has_selection(&self) -> bool {
        self.current.is_some()
    }

    /// TS `selectedIds`: the selected rows, top to bottom.
    fn selected_ids(&self) -> Vec<String> {
        self.selection.ids_in(self.rows.rows())
    }

    fn on_toolbar(&mut self, ctx: &egui::Context, action: ToolbarAction) {
        match action {
            ToolbarAction::Add => self.open_add_url(ctx),
            ToolbarAction::Resume => self.core.resume(self.selected_ids()),
            ToolbarAction::Pause => self.core.pause(self.selected_ids()),
            ToolbarAction::Delete => self.open_delete(self.selected_ids(), false),
            ToolbarAction::StartAll => self.core.start_all(),
            ToolbarAction::StopAll => self.core.stop_all(),
            ToolbarAction::Scheduler => {
                self.modal = Some(Modal::Scheduler {
                    form: SchedulerForm::new(&self.state.settings.scheduler),
                    reply: None,
                });
            }
            ToolbarAction::Settings => self.open_settings(),
        }
    }

    fn on_table(&mut self, input: TableInput) {
        match input {
            TableInput::Click { row, modifiers } => {
                let id = self.rows.rows()[row].id.clone();
                self.selection.click(self.rows.rows(), &id, modifiers);
                self.selection_changed();
            }
            TableInput::DoubleClick { row } => {
                let row = &self.rows.rows()[row];
                match open_action(row.status) {
                    Some(OpenAction::OpenFile) => self.open_file(row.id.clone()),
                    Some(OpenAction::Resume) => self.core.resume(vec![row.id.clone()]),
                    None => {}
                }
            }
            TableInput::ContextMenu { row, pos } => {
                let id = self.rows.rows()[row].id.clone();
                let ids = self.selection.for_menu(self.rows.rows(), &id);
                self.selection_changed();
                self.menu = Some(MenuState { pos, id, ids });
            }
        }
    }

    fn on_shortcut(&mut self, shortcut: Shortcut) {
        match shortcut {
            Shortcut::Delete => self.open_delete(self.selected_ids(), false),
            Shortcut::SelectAll => {
                self.selection.select_all(self.rows.rows());
                self.selection_changed();
            }
        }
    }

    fn on_menu(&mut self, ctx: &egui::Context, menu: MenuState, action: MenuAction) {
        match action {
            MenuAction::Open => self.open_file(menu.id),
            MenuAction::ShowInFolder => {
                let id = menu.id;
                drop(
                    self.core
                        .spawn(move |core| async move { core.show_in_folder(&id).await }),
                );
            }
            MenuAction::Pause => self.core.pause(menu.ids),
            MenuAction::Resume => self.core.resume(menu.ids),
            MenuAction::CopyLink => {
                if let Some(d) = self.state.get(&menu.id) {
                    // the clipboard watcher must not offer TurboDL's own copy as a new download
                    self.core.note_own_clipboard_text(&d.record.url);
                    ctx.copy_text(d.record.url.clone());
                }
            }
            MenuAction::RefreshLink => self.modal = Some(Modal::Refresh(RefreshForm::new(menu.id))),
            MenuAction::Remove => self.open_delete(menu.ids, false),
            MenuAction::DeleteWithFile => self.open_delete(menu.ids, true),
        }
    }

    /// Opens a finished file in its app, off the UI thread; nothing to show if it is gone.
    fn open_file(&self, id: String) {
        drop(
            self.core
                .spawn(move |core| async move { core.open_file(&id).await }),
        );
    }

    /// The toolbar's Add URL: reads the clipboard on a thread of its own (it can be held by
    /// another app), then opens the dialog with the link found there, if any (TS `clipboardUrl`).
    fn open_add_url(&mut self, ctx: &egui::Context) {
        if self.prefill.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let read = self.clipboard.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(clipboard_url(read().as_deref()));
            ctx.request_repaint_of(ViewportId::ROOT);
        });
        self.prefill = Some(rx);
    }

    /// Opens Add URL with `url`; `auto_submit` checks it at once (a paste).
    fn show_add_url(&mut self, url: String, auto_submit: bool) {
        self.modal = Some(Modal::Add {
            form: AddUrlForm::new(url, auto_submit),
            reply: None,
        });
    }

    fn open_delete(&mut self, ids: Vec<String>, with_files: bool) {
        self.modal = Some(Modal::Delete {
            form: DeleteForm::new(ids, with_files),
            reply: None,
        });
    }

    /// Settings, with a draft of the settings as they are now.
    fn open_settings(&mut self) {
        self.modal = Some(Modal::Settings {
            form: Box::new(SettingsForm::new(&self.state.settings)),
            reply: None,
            pick: None,
            install: None,
            cli: Some(self.core.spawn(|c| async move { c.cli_status().await })),
            cli_change: None,
            telegram: None,
        });
    }

    /// Closes the dialog; the selection goes with a Delete dialog, whatever its answer
    /// (`DeleteModal`'s `onClose` in `MainWindow.tsx`).
    fn close_modal(&mut self) {
        if matches!(self.modal, Some(Modal::Delete { .. })) {
            self.selection.clear();
            self.selection_changed();
        }
        self.modal = None;
    }

    /// Takes what the dialog's command answered; closes it when it is done.
    fn poll_modal(&mut self) {
        let done = match &mut self.modal {
            Some(Modal::Add { form, reply }) => match reply.as_mut().and_then(Reply::try_take) {
                Some(result) => {
                    *reply = None;
                    form.finish(result)
                }
                None => false,
            },
            Some(Modal::Delete { reply, .. }) => reply.as_mut().and_then(Reply::try_take).is_some(),
            Some(Modal::Scheduler { form, reply }) => {
                let answered = reply.as_mut().and_then(Reply::try_take).is_some();
                if answered {
                    form.finish();
                }
                answered
            }
            Some(Modal::Settings {
                form,
                reply,
                pick,
                install,
                cli,
                cli_change,
                telegram,
            }) => {
                // a call that will never answer (it panicked) failed
                if let Some(answer) = telegram.as_mut().and_then(Reply::try_settle) {
                    *telegram = None;
                    form.telegram
                        .answered(answer.unwrap_or(TelegramAnswer::Failed));
                }
                if let Some(result) = install.as_mut().and_then(Reply::try_take) {
                    *install = None;
                    form.installed(result);
                }
                if let Some(status) = cli.as_mut().and_then(Reply::try_take) {
                    *cli = None;
                    form.cli_read(status);
                }
                if let Some((result, status)) = cli_change.as_mut().and_then(Reply::try_take) {
                    *cli_change = None;
                    form.cli_changed(result, status);
                }
                if let Some(rx) = pick {
                    let answer = match rx.try_recv() {
                        Ok(folder) => Some(folder),
                        Err(mpsc::TryRecvError::Empty) => None,
                        Err(mpsc::TryRecvError::Disconnected) => Some(None),
                    };
                    if let Some(folder) = answer {
                        *pick = None;
                        form.picked(folder);
                    }
                }
                match reply.as_mut().and_then(Reply::try_take) {
                    Some(_) => {
                        form.finish();
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        };
        if done {
            self.close_modal();
        }
    }

    /// Draws the dialog and runs what it asked for.
    fn show_modal(&mut self, ctx: &egui::Context) {
        let core = &self.core;
        let close = match &mut self.modal {
            None => return,
            Some(Modal::Add { form, reply }) => {
                let pasted = form.auto_submit();
                let shown = add_url::show(ctx, form);
                let url = pasted.or_else(|| shown.action.and_then(|_| form.submit()));
                if let Some(url) = url {
                    *reply = Some(core.spawn(move |c| async move { c.add_url(url).await }));
                }
                shown.close
            }
            Some(Modal::Delete { form, reply }) => {
                let shown = delete::show(ctx, form);
                if shown.action == Some(DeleteAction::Confirm)
                    && let Some((ids, files)) = form.confirm()
                {
                    *reply = Some(core.spawn(move |c| async move { c.remove(ids, files).await }));
                }
                shown.close
            }
            Some(Modal::Refresh(form)) => {
                let shown = refresh_url::show(ctx, form);
                let saved =
                    shown.action.is_some() && form.submit(|id, url| core.refresh_url(id, url));
                shown.close || saved
            }
            Some(Modal::Scheduler { form, reply }) => {
                let shown = scheduler::show(ctx, form);
                if shown.action == Some(SchedulerAction::Save)
                    && let Some(patch) = form.save()
                {
                    *reply =
                        Some(core.spawn(move |c| async move { c.update_settings(patch).await }));
                }
                shown.close
            }
            Some(Modal::Settings {
                form,
                reply,
                pick,
                install,
                cli_change,
                telegram,
                ..
            }) => {
                let shown = settings::show(ctx, form, &self.state.version, &self.state.telegram);
                let mut unchanged = false;
                match shown.action {
                    Some(SettingsAction::Save) => match form.save() {
                        SaveRequest::Patch(patch) => {
                            *reply = Some(
                                core.spawn(move |c| async move { c.update_settings(patch).await }),
                            );
                        }
                        SaveRequest::Unchanged => unchanged = true,
                        SaveRequest::Busy => {}
                    },
                    Some(SettingsAction::Browse) => {
                        if let Some(dir) = form.start_pick() {
                            *pick = Some(pick_folder(ctx, dir));
                        }
                    }
                    Some(SettingsAction::Install) => {
                        if form.start_install() {
                            *install = Some(
                                core.spawn(move |c| async move { c.install_extension().await }),
                            );
                        }
                    }
                    Some(SettingsAction::CopyAddress(address)) => {
                        // the clipboard watcher must not offer TurboDL's own copy as a download
                        core.note_own_clipboard_text(address);
                        ctx.copy_text(address.to_string());
                    }
                    Some(SettingsAction::OpenReleases) => {
                        drop(core.spawn(move |c| async move { c.open_releases_page().await }));
                    }
                    Some(SettingsAction::InstallCli) => {
                        start_cli_change(core, form, cli_change, true)
                    }
                    Some(SettingsAction::RemoveCli) => {
                        start_cli_change(core, form, cli_change, false)
                    }
                    Some(SettingsAction::Telegram(call)) => {
                        *telegram =
                            Some(core.spawn(move |c| async move { telegram_call(&c, call).await }));
                    }
                    None => {}
                }
                shown.close || unchanged
            }
        };
        if close {
            self.close_modal();
        }
    }

    /// Opens a window for each newly reported confirmation, of its kind: "New download" for a
    /// download, "Download video" for a video page, the Instagram picker for an Instagram link or
    /// picks. A main window hidden in the tray may only be
    /// running its logic: it then asks for one full pass, which declares the windows (the ruling:
    /// they appear from the tray as in the Electron app). Also runs the video windows' commands.
    fn open_confirmations(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        for id in self.state.take_pending() {
            if self.confirms.is_open(&id) {
                continue;
            }
            if let Some(pending) = self.core.get_pending(&id) {
                changed |= self.confirms.open(pending);
            } else if let Some(media) = self.core.get_pending_media(&id) {
                changed |= self.confirms.open_media(media);
            } else if let Some(instagram) = self.core.get_pending_instagram(&id) {
                changed |= self.confirms.open_instagram(instagram);
            }
        }
        self.confirms.poll(ctx, &self.core);
        self.pictures.pump(ctx, &self.core);
        changed |= self.confirms.prune(ctx);
        if changed {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint_of(ViewportId::ROOT);
        }
    }
}

impl eframe::App for MainWindow {
    /// macOS ends the app from its menu (Cmd+Q), the Dock or a log-out without closing the window, and the process
    /// goes right after this: `main` never gets to its shutdown, so it happens here. A quit through the window
    /// leaves it to `main`, once the window is gone.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.quitting {
            return;
        }
        if let Err(err) = self.core.shutdown_blocking() {
            eprintln!("State file problem: {err}");
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.hide_on_start) && self.tray.is_some() {
            // eframe 0.38 creates the window hidden and shows it once its first frame is painted
            // (`epi_integration.rs`, `post_rendering`), whatever the viewport builder said; this
            // command runs right after that, in the same event. The window may flash for a frame.
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(false));
        }
        while let Ok(command) = self.commands.try_recv() {
            self.on_command(ctx, command);
        }
        // read here, in the logic every pass runs: a hidden window may run nothing else
        if !self.quitting && ctx.input(|i| i.viewport().close_requested()) {
            self.on_close_request(ctx);
        }
        let counting = self.state.countdown.is_some();
        while let Some(event) = self.events.try_recv() {
            self.state.apply(event);
        }
        if !counting && self.state.countdown.is_some() {
            // TS `onCountdown`'s `showMain`: the countdown can be cancelled from a window hidden
            // in the tray too
            self.on_command(ctx, WindowCommand::Show);
        }
        if self.state.take_show_main() {
            // TS `openSaved` / `openProfile`'s `showMain`: a saved or profile link brings the window
            // forward
            self.on_command(ctx, WindowCommand::Show);
        }
        // the screen a link asked for, taken at once: a later Resync won't bring the window forward
        // for it again (TS `takeOpenRequest`)
        if self.state.take_open_screen()
            && let Some(request) = self.core.take_open_request()
        {
            self.screens.open(request);
        }
        if !self.quitting && self.core.quit_requested() {
            // the scheduler's after-all quit: as the tray's Quit
            self.on_command(ctx, WindowCommand::Quit);
        }
        self.open_confirmations(ctx);
        if let Some(rx) = &self.prefill {
            let url = match rx.try_recv() {
                Ok(url) => Some(url),
                Err(mpsc::TryRecvError::Empty) => None,
                // the reading thread died: open it empty, as TS does when the read fails
                Err(mpsc::TryRecvError::Disconnected) => Some(String::new()),
            };
            if let Some(url) = url {
                self.prefill = None;
                if self.modal.is_none() {
                    self.show_add_url(url, false);
                }
            }
        }
        self.poll_modal();
        self.sync_rows();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let p = theme::palette_of(ui);
        let ctx = ui.ctx().clone();
        self.confirms.show(&ctx, &self.core);
        let downloads = self.screens.section() == Section::Downloads;
        if self.modal.is_none() && self.state.countdown.is_none() {
            if let Some(url) = add_url::pasted_link(&ctx) {
                self.show_add_url(url, true);
            } else if downloads && let Some(shortcut) = table::shortcut(&ctx, self.has_selection())
            {
                // the table's keys, only while it shows (`MainWindow.tsx`)
                self.on_shortcut(shortcut);
            }
        }
        let has_selection = self.has_selection();
        let scheduler_on = self.state.settings.scheduler.enabled;
        let action = egui::Panel::top("toolbar")
            .resizable(false)
            .frame(toolbar::frame(p))
            .show(ui, |ui| toolbar::show(ui, has_selection, scheduler_on))
            .inner;
        if let Some(action) = action {
            self.on_toolbar(&ctx, action);
        }
        if let Some(text) = status_bar::banner_text(&self.state.bridge) {
            egui::Panel::top("banner")
                .resizable(false)
                .show_separator_line(false)
                .frame(status_bar::banner_frame(p))
                .show(ui, |ui| status_bar::show_banner(ui, &text));
        }
        egui::Panel::bottom("status_bar")
            .resizable(false)
            .frame(status_bar::frame(p))
            .show(ui, |ui| {
                status_bar::show(
                    ui,
                    self.state.downloads(),
                    &self.state.bridge,
                    self.state.instagram_backup.as_ref(),
                )
            });
        let chosen = egui::Panel::left("sidebar")
            .resizable(false)
            .exact_size(sidebar::WIDTH)
            .frame(sidebar::frame(p))
            .show(ui, |ui| {
                sidebar::show(ui, &self.counts, self.filter, self.screens.section())
            })
            .inner;
        match chosen {
            // a filter shows the downloads, filtered
            Some(Choice::Filter(filter)) => {
                self.filter = filter;
                self.screens.set_section(Section::Downloads);
                self.sync_rows();
            }
            Some(Choice::Section(section)) => self.screens.set_section(section),
            None => {}
        }
        if self.screens.section() != Section::Downloads {
            let (core, pictures, state) = (&self.core, &self.pictures, &self.state);
            let screens = &mut self.screens;
            egui::CentralPanel::no_frame()
                .frame(Frame::new().fill(p.bg))
                .show(ui, |ui| screens.show(ui, core, pictures, state));
            self.show_modal(&ctx);
            self.show_countdown(&ctx);
            return;
        }
        let current = self.current.as_deref().and_then(|id| self.state.get(id));
        let input = egui::CentralPanel::no_frame()
            .frame(Frame::new().fill(p.bg))
            .show(ui, |ui| {
                if let Some(d) = current {
                    details::panel(ui, d);
                }
                table::show(ui, &self.rows, &self.selection)
            })
            .inner;
        if let Some(input) = input {
            self.on_table(input);
        }
        if let Some(menu) = self.menu.clone() {
            match self.state.get(&menu.id) {
                None => self.menu = None,
                Some(d) => {
                    let mut open = true;
                    let action = context_menu::show(ui, &menu, d, &mut open);
                    if !open {
                        self.menu = None;
                    }
                    if let Some(action) = action {
                        self.on_menu(&ctx, menu, action);
                    }
                }
            }
        }
        self.show_modal(&ctx);
        self.show_countdown(&ctx);
    }
}

impl MainWindow {
    /// The after-all countdown, over any dialog, as it comes after them in `MainWindow.tsx`.
    fn show_countdown(&self, ctx: &egui::Context) {
        if let Some(state) = self.state.countdown
            && countdown::show(ctx, state)
        {
            self.core.cancel_countdown();
        }
    }
}

/// The Telegram section's call (TS `run`): the app's refusal is shown, a failure says the bot couldn't change.
async fn telegram_call(core: &AppCore, call: TelegramCall) -> TelegramAnswer {
    let refused = |result: Result<(), String>| match result {
        Ok(()) => TelegramAnswer::Done,
        Err(error) => TelegramAnswer::Refused(error),
    };
    match call {
        TelegramCall::Enabled(on) => refused(core.telegram_set_enabled(on).await),
        TelegramCall::Chat(chat_id) => refused(core.telegram_set_chat(chat_id).await),
        TelegramCall::Token(token) => match core.telegram_set_token(token).await {
            Ok(()) => TelegramAnswer::Done,
            Err(TokenChangeError::Refused(error)) => TelegramAnswer::Refused(error),
            Err(TokenChangeError::Failed(_)) => TelegramAnswer::Failed,
        },
        TelegramCall::Pair => match core.telegram_pair().await {
            TelegramPairResult::Paired { .. } => TelegramAnswer::Done,
            TelegramPairResult::Refused { error } => TelegramAnswer::Refused(error),
        },
    }
}

/// Settings' Install or Remove (TS `changeCli`): one at a time; the answer comes back through `cli_change`.
fn start_cli_change(
    core: &Arc<AppCore>,
    form: &mut SettingsForm,
    cli_change: &mut Option<Reply<(Result<(), String>, CliStatus)>>,
    install: bool,
) {
    if form.start_cli_change() {
        *cli_change = Some(core.spawn(move |c| async move { c.change_cli(install).await }));
    }
}
