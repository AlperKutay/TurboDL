//! The window (`MainWindow.tsx`): toolbar, bridge banner, sidebar, the downloads table with its
//! details panel and context menu, and the status bar, drawn with egui from what [`AppCore`]
//! reports. The UI-free parts are `model` (texts, filters), `state` (the core's state as events
//! update it) and `selection` (the table's selection rules).

pub mod context_menu;
pub mod details;
pub mod icons;
pub mod model;
pub mod selection;
pub mod sidebar;
pub mod state;
pub mod status_bar;
pub mod table;
pub mod theme;
pub mod toolbar;

use std::sync::Arc;

use eframe::egui::{self, Frame};

use crate::core::{AppCore, Events};
use context_menu::{MenuAction, MenuState};
use model::{Counts, Filter, sidebar_counts};
use selection::Selection;
use state::UiState;
use table::{OpenAction, Shortcut, TableInput, TableRows, open_action};
use toolbar::ToolbarAction;

/// The main window's title (`document.title`).
pub const TITLE: &str = "TurboDL";
/// The window's size and minimum size (`windows.ts`).
pub const SIZE: [f32; 2] = [1120.0, 700.0];
pub const MIN_SIZE: [f32; 2] = [780.0, 440.0];

/// The app icon (`apps/desktop/resources/icons/icon.png`), embedded.
pub const ICON_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../apps/desktop/resources/icons/icon.png"
));

/// A dialog the window asked for (TS `ModalState`). Task 5 draws them; until then the request is
/// only held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalRequest {
    /// `DeleteModal`: remove `ids` from the list, with their files when `with_files`.
    Delete { ids: Vec<String>, with_files: bool },
    /// `RefreshUrlModal` for the download `id`.
    Refresh { id: String },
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
    /// Only listed rows: pruned whenever the rows are rebuilt.
    selection: Selection,
    /// The details panel's download: the topmost selected row.
    current: Option<String>,
    menu: Option<MenuState>,
    modal: Option<ModalRequest>,
    /// `--hidden`: hide the window eframe shows after its first frame.
    hide_on_start: bool,
}

impl MainWindow {
    pub fn new(cc: &eframe::CreationContext<'_>, core: Arc<AppCore>, hidden: bool) -> Self {
        theme::install(&cc.egui_ctx);
        icons::install(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        core.set_waker(move || ctx.request_repaint());
        // subscribe, then take the snapshot: nothing in between is lost
        let events = core.subscribe();
        let state = UiState::new(core.snapshot());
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
            hide_on_start: hidden,
        };
        window.sync_rows();
        window
    }

    /// Rebuilds the rows (and the sidebar's counts) after a change of the downloads or the
    /// filter; drops selected rows that are no longer listed (TS `selectedIds`) and a menu whose
    /// download is gone.
    fn sync_rows(&mut self) {
        let revision = self.state.revision();
        let key = (revision, self.filter);
        if self.rows_key == Some(key) {
            return;
        }
        if self.rows_key.map(|(r, _)| r) != Some(revision) {
            self.counts = sidebar_counts(self.state.downloads());
        }
        self.rows_key = Some(key);
        self.rows = TableRows::build(self.state.downloads(), self.filter);
        let rows = &self.rows;
        self.selection.retain(|id| rows.contains(id));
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

    /// TS `selectedIds`: the selected rows, top to bottom.
    fn selected_ids(&self) -> Vec<String> {
        self.selection.ids_in(self.rows.rows())
    }

    fn on_toolbar(&mut self, action: ToolbarAction) {
        match action {
            ToolbarAction::Add => self.open_add_url(),
            ToolbarAction::Resume => self.core.resume(self.selected_ids()),
            ToolbarAction::Pause => self.core.pause(self.selected_ids()),
            ToolbarAction::Delete => self.open_delete(self.selected_ids(), false),
            ToolbarAction::StartAll => self.core.start_all(),
            ToolbarAction::StopAll => self.core.stop_all(),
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
                    ctx.copy_text(d.record.url.clone());
                }
            }
            MenuAction::RefreshLink => self.modal = Some(ModalRequest::Refresh { id: menu.id }),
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

    /// Add URL: the modal comes with Task 5.
    fn open_add_url(&mut self) {}

    fn open_delete(&mut self, ids: Vec<String>, with_files: bool) {
        self.modal = Some(ModalRequest::Delete { ids, with_files });
    }

    /// Settings: the modal comes with Task 6.
    fn open_settings(&mut self) {}
}

impl eframe::App for MainWindow {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.hide_on_start) {
            // eframe makes the window visible once its first frame is painted, whatever the
            // viewport builder said; this command runs right after that
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        while let Some(event) = self.events.try_recv() {
            self.state.apply(event);
        }
        self.sync_rows();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let p = theme::palette_of(ui);
        let ctx = ui.ctx().clone();
        if self.modal.is_none()
            && let Some(shortcut) = table::shortcut(&ctx, !self.selection.is_empty())
        {
            self.on_shortcut(shortcut);
        }
        let has_selection = !self.selection.is_empty();
        let action = egui::Panel::top("toolbar")
            .resizable(false)
            .frame(toolbar::frame(p))
            .show(ui, |ui| toolbar::show(ui, has_selection))
            .inner;
        if let Some(action) = action {
            self.on_toolbar(action);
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
                status_bar::show(ui, self.state.downloads(), &self.state.bridge)
            });
        let chosen = egui::Panel::left("sidebar")
            .resizable(false)
            .exact_size(sidebar::WIDTH)
            .frame(sidebar::frame(p))
            .show(ui, |ui| sidebar::show(ui, &self.counts, self.filter))
            .inner;
        if let Some(filter) = chosen {
            self.filter = filter;
            self.sync_rows();
        }
        let current = self.current.as_deref().and_then(|id| self.state.get(id));
        let input = egui::CentralPanel::no_frame()
            .frame(Frame::new().fill(p.bg))
            .show(ui, |ui| {
                if let Some(d) = current {
                    egui::Panel::bottom("details")
                        .resizable(false)
                        .frame(details::frame(p))
                        .show(ui, |ui| details::show(ui, d));
                }
                table::show(ui, &self.rows, &self.selection)
            })
            .inner;
        if let Some(input) = input {
            self.on_table(input);
        }
        if let Some(menu) = self.menu.clone() {
            let Some(d) = self.state.get(&menu.id) else {
                self.menu = None;
                return;
            };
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
