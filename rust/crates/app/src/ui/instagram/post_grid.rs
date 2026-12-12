//! A grid of posts loaded page by page (`PostGrid.tsx`: `useFeed`, `PostGrid`, `PickBar`; `.saved-scroll`,
//! `.saved-end`, `.saved-actions` in `styles.css`): the first page as soon as a feed is chosen, the next when the end
//! of the grid comes into view, one request at a time per feed; click to pick (numbered), hold to see one large; the
//! feed's state under the tiles; the bar with Next over the picked posts. Saved's grid now, a profile's (Task 12).

use std::sync::Arc;

use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke, vec2};
use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::saved::SavedPost;
use turbodl_core::instagram::saved_service::SavedPageResult;

use super::PICK_HINT;
use super::grid::{self, BadgeAt, PressPreview, Tile};
use super::pictures::Pictures;
use super::state::saved::{FeedSource, FeedStatus, SavedState};
use crate::core::{AppCore, Reply};
use crate::ui::modals::{ButtonKind, button, link_button, link_button_enabled};
use crate::ui::theme::palette_of;

pub const LOADING: &str = "Loading…";

/// Asks for one page of a feed (`source`, after `cursor`) through the core.
pub type PageFetch = fn(&Arc<AppCore>, FeedSource, Option<String>) -> Reply<SavedPageResult>;

/// A grid's feed and the page it waits for (TS `useFeed`).
pub struct Feed {
    pub state: SavedState,
    /// The page asked for, for the feed (generation) it was asked for.
    asking: Option<(u64, Reply<SavedPageResult>)>,
    fetch: PageFetch,
    pub preview: PressPreview<String>,
    /// The feed (generation) the grid last showed: another one starts at the top.
    shown: Option<u64>,
}

impl Feed {
    /// The feed of `source`, its first page asked for when first drawn.
    pub fn new(source: FeedSource, fetch: PageFetch) -> Self {
        let mut state = SavedState::new();
        state.select(source);
        Self {
            state,
            asking: None,
            fetch,
            preview: PressPreview::default(),
            shown: None,
        }
    }

    /// Shows `source` afresh (TS `select`), unless it shows it already.
    pub fn select(&mut self, source: FeedSource) {
        self.state.select(source);
    }

    /// Asks for the next page, unless one is asked for this feed already or there is none to ask for.
    pub fn load_more(&mut self, core: &Arc<AppCore>) {
        let generation = self.state.generation;
        if self.asking.as_ref().is_some_and(|(g, _)| *g == generation)
            || !self.state.can_load_more()
        {
            return;
        }
        self.state.set_loading();
        let reply = (self.fetch)(core, self.state.source.clone(), self.state.next.clone());
        self.asking = Some((generation, reply));
    }

    /// Takes the page that came; one for a feed no longer shown is dropped.
    pub fn poll(&mut self) {
        let answer = match &mut self.asking {
            Some((generation, reply)) => reply.try_take().map(|answer| (*generation, answer)),
            None => None,
        };
        if let Some((generation, answer)) = answer {
            self.asking = None;
            self.state.answered(generation, answer);
        }
    }
}

/// What the grid asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridAction {
    SignIn,
}

/// TS `large`: what a post's tile shows large: its first photo, or a video's cover.
fn large(post: &SavedPost) -> Option<&str> {
    let first = post.items.first();
    match first {
        Some(item) if item.kind == InstagramMediaKind::Image => Some(&item.url),
        Some(item) => item.thumbnail.as_deref().or(post.cover.as_deref()),
        None => post.cover.as_deref(),
    }
}

/// A post's badges: pinned, how many items, a single video's length; one known only by its cover says what it holds.
fn badges(post: &SavedPost) -> Vec<(String, BadgeAt)> {
    let mut badges = Vec::new();
    if post.pinned == Some(true) {
        badges.push(("Pinned".to_string(), BadgeAt::Top));
    }
    if post.items.len() > 1 {
        badges.push((format!("{} items", post.items.len()), BadgeAt::Bottom));
    }
    if let [only] = post.items.as_slice()
        && only.kind == InstagramMediaKind::Video
    {
        let text = match only.duration {
            Some(d) => format!("▶ {}", grid::video_length(d)),
            None => "▶ Video".to_string(),
        };
        badges.push((text, BadgeAt::Bottom));
    }
    if post.unread == Some(true) {
        match post.media_type {
            Some(8) => badges.push(("Carousel".to_string(), BadgeAt::Bottom)),
            Some(2) => badges.push(("▶ Video".to_string(), BadgeAt::Bottom)),
            _ => {}
        }
    }
    badges
}

/// Posts as tiles in `height`: click to pick (numbered), hold to see one large; the feed's state below them. Asks
/// for the next page when the end comes into view, and the first as soon as a feed is chosen.
pub fn show(
    ui: &mut egui::Ui,
    core: &Arc<AppCore>,
    feed: &mut Feed,
    pictures: &Pictures,
    empty_text: &str,
    busy: bool,
    height: f32,
) -> Option<GridAction> {
    let p = palette_of(ui);
    feed.poll();
    // a new feed starts loading as soon as it is chosen
    if feed.state.status == FeedStatus::Idle && feed.state.posts.is_empty() {
        feed.load_more(core);
    }
    let mut action = None;
    let mut end_seen = false;
    let mut toggled = None;
    // one scroll state for every feed (none kept per feed): a feed chosen afresh starts at the top
    let mut scroll = egui::ScrollArea::vertical().id_salt("post-grid");
    if feed.shown != Some(feed.state.generation) {
        feed.shown = Some(feed.state.generation);
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let (count, side) = grid::columns(ui.available_width());
            let posts = &feed.state.posts;
            for (r, row) in posts.chunks(count).enumerate() {
                let row_rect =
                    egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), side));
                if !ui.is_rect_visible(row_rect) {
                    // off screen: its room only
                    ui.add_space(side + grid::GAP);
                    continue;
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = grid::GAP;
                    for (c, post) in row.iter().enumerate() {
                        let i = r * count + c;
                        let tile = Tile {
                            label: format!("Post {}", i + 1),
                            picture: post.cover.as_deref(),
                            pick: feed.state.pick_number(&post.id),
                            badges: badges(post),
                        };
                        let response = grid::tile(ui, side, &tile, pictures);
                        if grid::pressed(ui, &response, &post.id, &mut feed.preview) {
                            toggled = Some(post.id.clone());
                        }
                    }
                });
                ui.add_space(grid::GAP);
            }
            // .saved-end: the feed's state; its coming into view asks for the next page
            let end = egui::Frame::new()
                .inner_margin(Margin {
                    left: 0,
                    right: 0,
                    top: 8,
                    bottom: 16,
                })
                .show(ui, |ui| {
                    ui.set_min_height(32.0 - 24.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        match feed.state.status {
                            FeedStatus::Loading => {
                                ui.label(RichText::new(LOADING).color(p.muted));
                            }
                            FeedStatus::End if feed.state.posts.is_empty() => {
                                ui.label(RichText::new(empty_text).color(p.muted));
                            }
                            FeedStatus::SignedOut => {
                                ui.label(
                                    RichText::new("Instagram signed TurboDL out. ").color(p.text),
                                );
                                if link_button_enabled(ui, "Sign in again", !busy) {
                                    action = Some(GridAction::SignIn);
                                }
                            }
                            FeedStatus::RateLimited => {
                                ui.label(
                                    RichText::new(
                                        "Instagram asked TurboDL to slow down. Try again later. ",
                                    )
                                    .color(p.text),
                                );
                                if link_button(ui, "Try again") {
                                    feed.state.retry();
                                }
                            }
                            FeedStatus::Failed => {
                                let error = feed.state.error.clone().unwrap_or_default();
                                ui.label(RichText::new(format!("{error} ")).color(p.danger));
                                if link_button(ui, "Retry") {
                                    feed.state.retry();
                                }
                            }
                            _ => {}
                        }
                    });
                });
            end_seen = ui.is_rect_visible(end.response.rect);
        });
    if let Some(id) = toggled {
        feed.state.toggle(&id);
    }
    grid::tick(ui, &mut feed.preview);
    if end_seen {
        feed.load_more(core);
    }
    let shown = feed
        .preview
        .viewing()
        .and_then(|id| feed.state.posts.iter().find(|p| &p.id == id))
        .and_then(large)
        .map(str::to_string);
    if let Some(url) = shown {
        grid::large_preview(ui.ctx(), pictures, &url);
    }
    action
}

/// `.saved-actions`'s height: 10 + the button + 12, and its top border.
pub const PICK_BAR_HEIGHT: f32 = 10.0 + 32.0 + 12.0 + 1.0;

/// The bottom bar: why the last action failed, and Next over the picked posts (or what Next is doing). True when
/// Next was clicked.
pub fn pick_bar(
    ui: &mut egui::Ui,
    picked: usize,
    error: Option<&str>,
    working: Option<&str>,
) -> bool {
    let p = palette_of(ui);
    let (top, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter()
        .hline(top.x_range(), top.center().y, Stroke::new(1.0, p.border));
    ui.add_space(10.0);
    let next = ui
        .with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let next = button(
                ui,
                &format!("Next ({picked})"),
                ButtonKind::Primary,
                picked > 0 && working.is_none(),
            );
            ui.label(RichText::new(working.unwrap_or(PICK_HINT)).color(p.muted));
            // a long reason (no browser, say) wraps in what is left of the bar
            if let Some(error) = error {
                ui.add(egui::Label::new(RichText::new(error).color(p.danger)).wrap());
            }
            next
        })
        .inner;
    ui.add_space(12.0);
    next
}
