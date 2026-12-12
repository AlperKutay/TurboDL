//! A profile's Highlights (`ProfileView.tsx`'s `ProfileHighlights`; `.hl-cell`, `.hl-title` in `styles.css`): its
//! highlights in its tray's order, picked (numbered) or held to see a cover large; Next reads the picked ones one at a
//! time ("Loading highlight i of n…", Cancel) and opens their stories in the picker. Backed up all at once into their
//! own folder, of the kinds ticked.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Layout, RichText, Stroke, vec2};
use turbodl_core::instagram::backup::BackupView;
use turbodl_core::instagram::backups::BackupPlan;
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::instagram::profile::Highlight;
use turbodl_core::instagram::profile_service::HighlightResult;

use super::grid::{self, PressPreview, Tile};
use super::options_confirm::{OptionsConfirm, OptionsEvent};
use super::pictures::Pictures;
use super::post_grid::{self, PICK_BAR_HEIGHT};
use super::profile_posts::{PlanOf, Resumes, SideEvent, ask_confirm, read_plan};
use super::state::highlight::{HighlightsRead, read_highlights, toggle_pick, unopened_error};
use crate::core::{AppCore, Reply};
use crate::ui::modals::{ButtonKind, button, link_button_enabled};
use crate::ui::theme::palette_of;

pub const NONE: &str = "No highlights";
const SLOW_DOWN: &str = "Instagram asked TurboDL to slow down. Try again later.";

/// How Next ended: the picker opened (or why not), or the reading stopped short.
#[derive(Debug)]
enum NextEnded {
    Opened(Result<(), String>),
    SignedOut,
    RateLimited,
    /// Cancel, a newer Next, or the screen gone: it counts for nothing.
    Cancelled,
}

/// The Highlights side's state.
pub struct ProfileHighlights {
    username: String,
    highlights: Vec<Highlight>,
    picked: Vec<String>,
    /// Bumped by every Next, Cancel and the side going: an older reading stops and its answers count for nothing.
    reading: Arc<AtomicU64>,
    /// The highlight being read (index, total), told by the reading.
    progress: Arc<Mutex<Option<(usize, usize)>>>,
    next: Option<Reply<NextEnded>>,
    error: Option<String>,
    signed_out: bool,
    ask: Option<Reply<(BackupPlan, bool)>>,
    confirming: Option<OptionsConfirm>,
    resumes: Resumes,
    preview: PressPreview<String>,
}

impl Drop for ProfileHighlights {
    fn drop(&mut self) {
        // the screen went: a reading under way stops
        self.reading.fetch_add(1, Ordering::SeqCst);
    }
}

impl ProfileHighlights {
    pub fn new(username: &str, highlights: Vec<Highlight>) -> Self {
        Self {
            username: username.to_string(),
            highlights,
            picked: Vec::new(),
            reading: Arc::default(),
            progress: Arc::default(),
            next: None,
            error: None,
            signed_out: false,
            ask: None,
            confirming: None,
            resumes: Resumes::default(),
            preview: PressPreview::default(),
        }
    }

    /// The highlight being read, while Next reads them.
    fn loading(&self) -> Option<(usize, usize)> {
        self.next
            .as_ref()
            .and_then(|_| *self.progress.lock().unwrap())
    }

    fn poll(&mut self, save_options: ProfileSaveOptions) {
        if let Some(ended) = self.next.as_mut().and_then(Reply::try_take) {
            self.next = None;
            match ended {
                NextEnded::Opened(Ok(())) => self.picked.clear(),
                NextEnded::Opened(Err(err)) => self.error = Some(err),
                NextEnded::SignedOut => self.signed_out = true,
                NextEnded::RateLimited => self.error = Some(SLOW_DOWN.into()),
                NextEnded::Cancelled => {}
            }
        }
        if let Some((plan, signed_in)) = self.ask.as_mut().and_then(Reply::try_take) {
            self.ask = None;
            self.confirming = Some(OptionsConfirm::highlights(
                &self.username,
                plan,
                signed_in,
                save_options,
            ));
        }
    }

    /// Next: each picked highlight's page read in turn (one that shows nothing is left out), then their picker.
    fn start_next(&mut self, ctx: &egui::Context, core: &Arc<AppCore>) {
        let mine = self.reading.fetch_add(1, Ordering::SeqCst) + 1;
        self.error = None;
        self.signed_out = false;
        let picked = self.picked.clone();
        *self.progress.lock().unwrap() = Some((1, picked.len()));
        let (reading, progress) = (self.reading.clone(), self.progress.clone());
        let (username, ctx) = (self.username.clone(), ctx.clone());
        self.next = Some(core.spawn(move |c| async move {
            let still_wanted = || reading.load(Ordering::SeqCst) == mine;
            // the reads' failures, for why no picker opens (Rust only: see `unopened_error`)
            let failures = Mutex::new(Vec::new());
            let load = |id: String| {
                let (c, username, failures) = (c.clone(), username.clone(), &failures);
                async move {
                    let read = c.load_highlight(&username, &id).await;
                    if let HighlightResult::Failed { message } = &read {
                        failures.lock().unwrap().push(message.clone());
                    }
                    read
                }
            };
            let told = |index, total| {
                *progress.lock().unwrap() = Some((index, total));
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            };
            match read_highlights(&picked, load, still_wanted, told).await {
                HighlightsRead::Read if still_wanted() => {
                    let opened = c.open_highlight_picks(&username, picked).await;
                    let failures = failures.into_inner().unwrap();
                    NextEnded::Opened(opened.map_err(|err| unopened_error(err, &failures)))
                }
                HighlightsRead::SignedOut => NextEnded::SignedOut,
                HighlightsRead::RateLimited => NextEnded::RateLimited,
                _ => NextEnded::Cancelled,
            }
        }));
    }

    /// Draws the side. `backing_up`: a backup runs, or the screen's goes on between its parts; `busy`: a sign-in is
    /// going on.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        backup: Option<&BackupView>,
        backing_up: bool,
        save_options: ProfileSaveOptions,
        busy: bool,
    ) -> Option<SideEvent> {
        self.poll(save_options);
        let p = palette_of(ui);
        if self.highlights.is_empty() {
            ui.label(RichText::new(NONE).color(p.muted));
            return None;
        }
        let mut event = None;
        let username = &self.username;
        self.resumes.check(backup, backing_up, || {
            read_plan(core, username, PlanOf::Highlights)
        });
        if !backing_up {
            let label = if self.resumes.resumes {
                "Continue backup"
            } else {
                "Back up highlights"
            };
            if button(ui, label, ButtonKind::Plain, true) && self.ask.is_none() {
                self.ask = Some(ask_confirm(core, &self.username, PlanOf::Highlights));
            }
        }
        if let Some(confirming) = &mut self.confirming {
            match confirming.show(ui.ctx(), core, busy) {
                Some(OptionsEvent::Closed) => self.confirming = None,
                Some(OptionsEvent::SignIn) => event = Some(SideEvent::SignIn),
                None => {}
            }
        }
        let loading = self.loading();
        let height = (ui.available_height() - PICK_BAR_HEIGHT).max(80.0);
        self.grid(ui, pictures, height, loading.is_none());
        ui.spacing_mut().item_spacing.y = 0.0;
        match loading {
            Some((index, total)) => {
                if loading_bar(ui, index, total) {
                    self.reading.fetch_add(1, Ordering::SeqCst);
                    self.next = None;
                }
            }
            None => {
                if self.signed_out {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(RichText::new("Instagram signed TurboDL out. ").color(p.text));
                        if link_button_enabled(ui, "Sign in again", !busy) {
                            event = Some(SideEvent::SignIn);
                        }
                    });
                    ui.add_space(8.0);
                }
                if post_grid::pick_bar(ui, self.picked.len(), self.error.as_deref(), None)
                    && self.next.is_none()
                {
                    self.start_next(ui.ctx(), core);
                }
            }
        }
        event
    }

    /// `.ig-grid` of `.hl-cell`s: each highlight's tile (its cover, its pick number) over its title. Picking is off
    /// while the picked ones are read.
    fn grid(&mut self, ui: &mut egui::Ui, pictures: &Pictures, height: f32, enabled: bool) {
        let p = palette_of(ui);
        let mut toggled = None;
        egui::ScrollArea::vertical()
            .id_salt("highlights-grid")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let (count, side) = grid::columns(ui.available_width());
                for row in self.highlights.chunks(count) {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = grid::GAP;
                        for h in row {
                            let label = if h.title.is_empty() {
                                "Highlight".to_string()
                            } else {
                                h.title.clone()
                            };
                            ui.allocate_ui_with_layout(
                                vec2(side, side + 24.0),
                                Layout::top_down(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    let tile = Tile {
                                        label,
                                        picture: h.cover.as_deref(),
                                        pick: self.picked.iter().position(|id| id == &h.id),
                                        badges: Vec::new(),
                                    };
                                    let response = ui
                                        .add_enabled_ui(enabled, |ui| {
                                            grid::tile(ui, side, &tile, pictures)
                                        })
                                        .inner;
                                    if grid::pressed(ui, &response, &h.id, &mut self.preview) {
                                        toggled = Some(h.id.clone());
                                    }
                                    // .hl-title: 12px, centred, cut short with an ellipsis
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&h.title).size(12.0).color(p.text),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        }
                    });
                    ui.add_space(grid::GAP);
                }
            });
        if let Some(id) = toggled
            && enabled
        {
            toggle_pick(&mut self.picked, &id);
        }
        grid::tick(ui, &mut self.preview);
        let shown = self
            .preview
            .viewing()
            .and_then(|id| self.highlights.iter().find(|h| &h.id == id))
            .and_then(|h| h.cover.clone());
        if let Some(url) = shown {
            grid::large_preview(ui.ctx(), pictures, &url);
        }
    }
}

/// `.saved-actions` while the picked highlights are read: which one, and Cancel. True when Cancel was clicked.
fn loading_bar(ui: &mut egui::Ui, index: usize, total: usize) -> bool {
    let p = palette_of(ui);
    let (top, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter()
        .hline(top.x_range(), top.center().y, Stroke::new(1.0, p.border));
    ui.add_space(10.0);
    let cancel = ui
        .with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let cancel = button(ui, "Cancel", ButtonKind::Plain, true);
            ui.label(
                RichText::new(format!("Loading highlight {index} of {total}…")).color(p.muted),
            );
            cancel
        })
        .inner;
    ui.add_space(12.0);
    cancel
}
