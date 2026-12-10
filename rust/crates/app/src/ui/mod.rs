//! The window (`MainWindow.tsx`): toolbar, bridge banner, sidebar, the downloads and the status
//! bar, drawn with egui from what [`AppCore`] reports. The UI-free parts are `model` (texts,
//! filters) and `state` (the core's state as events update it).

pub mod icons;
pub mod model;
pub mod sidebar;
pub mod state;
pub mod status_bar;
pub mod theme;
pub mod toolbar;

use std::sync::Arc;

use eframe::egui::{self, Frame};

use crate::core::{AppCore, Events};
use model::{Filter, matches_filter, sidebar_counts};
use state::UiState;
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

pub struct MainWindow {
    core: Arc<AppCore>,
    events: Events,
    state: UiState,
    filter: Filter,
    /// The table's selection (Task 4 fills it).
    selected: Vec<String>,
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
        Self {
            core,
            events,
            state,
            filter: Filter::All,
            selected: Vec::new(),
            hide_on_start: hidden,
        }
    }

    /// TS `selectedIds`: the selected downloads the table lists.
    fn selected_ids(&self) -> Vec<String> {
        self.state
            .downloads
            .iter()
            .filter(|d| matches_filter(d, self.filter) && self.selected.contains(&d.record.id))
            .map(|d| d.record.id.clone())
            .collect()
    }

    fn on_toolbar(&mut self, action: ToolbarAction) {
        match action {
            ToolbarAction::Add => self.open_add_url(),
            ToolbarAction::Resume => self.core.resume(self.selected_ids()),
            ToolbarAction::Pause => self.core.pause(self.selected_ids()),
            ToolbarAction::Delete => self.open_delete(),
            ToolbarAction::StartAll => self.core.start_all(),
            ToolbarAction::StopAll => self.core.stop_all(),
            ToolbarAction::Settings => self.open_settings(),
        }
    }

    /// Add URL: the modal comes with Task 5.
    fn open_add_url(&mut self) {}

    /// Delete: the modal comes with Task 5.
    fn open_delete(&mut self) {}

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
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let p = theme::palette_of(ui);
        let has_selection = !self.selected_ids().is_empty();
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
                status_bar::show(ui, &self.state.downloads, &self.state.bridge)
            });
        let counts = sidebar_counts(&self.state.downloads);
        let chosen = egui::Panel::left("sidebar")
            .resizable(false)
            .exact_size(sidebar::WIDTH)
            .frame(sidebar::frame(p))
            .show(ui, |ui| sidebar::show(ui, &counts, self.filter))
            .inner;
        if let Some(filter) = chosen {
            self.filter = filter;
        }
        // the downloads table comes with Task 4
        egui::CentralPanel::no_frame()
            .frame(Frame::new().fill(p.bg))
            .show(ui, |_ui| {});
    }
}
