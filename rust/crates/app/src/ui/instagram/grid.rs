//! What the picker's grid and the screens' post grids share (`.ig-grid`, `.ig-tile`, `.ig-pick`, `.ig-badge`,
//! `.ig-large` in `styles.css`; `press-preview.ts`): tiles to click (picked, numbered) or hold (seen large), their
//! badges, and the large preview over the window.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Rect, Sense, Stroke, StrokeKind,
    TextureHandle, pos2, vec2,
};

use super::pictures::{LARGE, Pictures, TILE};
use crate::ui::fonts;
use crate::ui::theme::palette_of;

/// Seconds the button is held before the picture shows large.
pub const HOLD: f64 = 0.35;
/// `.ig-grid`: tiles at least 150 wide, 8 apart.
const MIN_TILE: f32 = 150.0;
pub const GAP: f32 = 8.0;

/// A picture shown large while its tile is held down, as on the iPhone; a short click still picks. The click that
/// ends a hold picks nothing (TS `usePressPreview`). Times are egui's input time, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct PressPreview<T> {
    /// The tile pressed, and since when.
    pressing: Option<(T, f64)>,
    viewing: Option<T>,
    /// The press under way became a hold.
    held: bool,
}

impl<T> Default for PressPreview<T> {
    fn default() -> Self {
        Self {
            pressing: None,
            viewing: None,
            held: false,
        }
    }
}

impl<T: Clone + PartialEq> PressPreview<T> {
    /// A tile's pointer state this frame: `down` while the primary button pressed on it is held over it.
    pub fn track(&mut self, item: &T, down: bool, now: f64) {
        let this = self.pressing.as_ref().is_some_and(|(i, _)| i == item);
        if down && !this {
            self.pressing = Some((item.clone(), now));
            self.viewing = None;
            self.held = false;
        } else if !down && this {
            self.release();
        }
    }

    /// The button went up, or the pointer left the tile.
    pub fn release(&mut self) {
        self.pressing = None;
        self.viewing = None;
    }

    /// Turns a press held long enough into a hold; the seconds left until it would, while one is pressed.
    pub fn tick(&mut self, now: f64) -> Option<f64> {
        let (item, since) = self.pressing.as_ref()?;
        if self.viewing.is_some() {
            return None;
        }
        let left = HOLD - (now - since);
        if left <= 0.0 {
            self.viewing = Some(item.clone());
            self.held = true;
            None
        } else {
            Some(left)
        }
    }

    /// The tile held down now.
    pub fn viewing(&self) -> Option<&T> {
        self.viewing.as_ref()
    }

    /// True for the click that ends a hold: it must not pick.
    pub fn ended_hold(&mut self) -> bool {
        std::mem::take(&mut self.held)
    }
}

/// `repeat(auto-fill, minmax(150px, 1fr))` with an 8 px gap in `width`: how many columns, and each tile's side.
pub fn columns(width: f32) -> (usize, f32) {
    let count = (((width + GAP) / (MIN_TILE + GAP)).floor() as usize).max(1);
    let side = ((width - GAP * (count - 1) as f32) / count as f32).max(1.0);
    (count, side)
}

/// TS `length`: a video's length as "m:ss".
pub fn video_length(seconds: f64) -> String {
    let total = seconds.round().max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Where a badge sits on its tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeAt {
    /// `.ig-badge`: bottom left.
    Bottom,
    /// `.ig-pin`: top left.
    Top,
}

/// What a tile shows.
pub struct Tile<'a> {
    /// Its name for screen readers ("Item 1", "Post 1").
    pub label: String,
    /// The picture's address, if it has one (else `.ig-blank`).
    pub picture: Option<&'a str>,
    /// Its place among the picks (0 first).
    pub pick: Option<usize>,
    pub badges: Vec<(String, BadgeAt)>,
}

/// The part of a `size` texture that covers a square (`object-fit: cover`), in texture coordinates.
fn cover_uv(size: [usize; 2]) -> Rect {
    let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
    if w > h {
        let part = h / w;
        Rect::from_min_max(pos2((1.0 - part) / 2.0, 0.0), pos2((1.0 + part) / 2.0, 1.0))
    } else {
        let part = w / h;
        Rect::from_min_max(pos2(0.0, (1.0 - part) / 2.0), pos2(1.0, (1.0 + part) / 2.0))
    }
}

/// Paints `texture` over `rect` as `object-fit: cover`, or the blank `fill` while there is none.
pub fn paint_cover(
    ui: &egui::Ui,
    rect: Rect,
    radius: CornerRadius,
    texture: Option<&TextureHandle>,
    fill: Color32,
) {
    match texture {
        Some(texture) => {
            ui.painter().add(
                egui::epaint::RectShape::filled(rect, radius, Color32::WHITE)
                    .with_texture(texture.id(), cover_uv(texture.resolution())),
            );
        }
        None => {
            ui.painter().rect_filled(rect, radius, fill);
        }
    }
}

/// `.ig-tile`: a `side` square, its picture covering it, a 3 px accent border and the number filled when picked,
/// its badges. Its response senses clicks.
pub fn tile(ui: &mut egui::Ui, side: f32, tile: &Tile<'_>, pictures: &Pictures) -> egui::Response {
    let p = palette_of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    let picked = tile.pick.is_some();
    // what it shows (its number when picked, its badges) is its value for screen readers (and the tests)
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::selected(egui::Role::Button, true, picked, &tile.label);
        let shown: Vec<String> = tile
            .pick
            .map(|n| (n + 1).to_string())
            .into_iter()
            .chain(tile.badges.iter().map(|(text, _)| text.clone()))
            .collect();
        if !shown.is_empty() {
            info.current_text_value = Some(shown.join(" · "));
        }
        info
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let radius = CornerRadius::same(8);
    let texture = tile
        .picture
        .and_then(|url| pictures.get(ui.ctx(), url, TILE));
    // the border (3 px) is inside the tile; the picture fills what it leaves
    paint_cover(
        ui,
        rect.shrink(3.0),
        CornerRadius::same(5),
        texture.as_ref(),
        p.panel_2,
    );
    if picked {
        ui.painter()
            .rect_stroke(rect, radius, Stroke::new(3.0, p.accent), StrokeKind::Inside);
    }
    // .ig-pick: 22 px, 6 from the top right, a white 2 px ring
    let center = pos2(rect.right() - 6.0 - 11.0, rect.top() + 6.0 + 11.0);
    let fill = if picked {
        p.accent
    } else {
        Color32::from_black_alpha(64)
    };
    ui.painter()
        .circle(center, 10.0, fill, Stroke::new(2.0, Color32::WHITE));
    if let Some(n) = tile.pick {
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            (n + 1).to_string(),
            fonts::bold(12.0),
            Color32::WHITE,
        );
    }
    for (text, at) in &tile.badges {
        let galley =
            ui.painter()
                .layout_no_wrap(text.clone(), FontId::proportional(11.0), Color32::WHITE);
        let size = galley.size() + vec2(12.0, 2.0);
        let min = match at {
            BadgeAt::Bottom => pos2(rect.left() + 6.0, rect.bottom() - 6.0 - size.y),
            BadgeAt::Top => pos2(rect.left() + 6.0, rect.top() + 6.0),
        };
        let badge = Rect::from_min_size(min, size);
        ui.painter()
            .rect_filled(badge, CornerRadius::same(6), Color32::from_black_alpha(140));
        ui.painter()
            .galley(badge.min + vec2(6.0, 1.0), galley, Color32::WHITE);
    }
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A tile's press this frame: tracks the hold and says whether it picks (a click that didn't end a hold).
pub fn pressed<T: Clone + PartialEq>(
    ui: &egui::Ui,
    response: &egui::Response,
    item: &T,
    preview: &mut PressPreview<T>,
) -> bool {
    let down = response.is_pointer_button_down_on() && response.contains_pointer();
    let now = ui.input(|i| i.time);
    preview.track(item, down, now);
    response.clicked() && !preview.ended_hold()
}

/// After the tiles: turns a long press into a hold, and asks for a frame when one would.
pub fn tick<T: Clone + PartialEq>(ui: &egui::Ui, preview: &mut PressPreview<T>) {
    // the button went up over no tile (or over one scrolled away): the press is over
    if !ui.input(|i| i.pointer.primary_down()) {
        preview.release();
    }
    let now = ui.input(|i| i.time);
    if let Some(left) = preview.tick(now) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(left.max(0.0)));
    }
}

/// The large preview's layer in `ctx`'s window.
fn large_layer(ctx: &egui::Context) -> egui::LayerId {
    egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique(("turbodl-ig-large", ctx.viewport_id())),
    )
}

/// Whether the large preview showed in `ctx`'s window's last frame (tests: it has no accessibility node, as the
/// TS `aria-hidden`).
pub fn large_preview_shown(ctx: &egui::Context) -> bool {
    let layer = large_layer(ctx);
    ctx.memory(|m| m.areas().visible_layer_ids().contains(&layer))
}

/// `.ig-large`: the picture at `url` whole over the window, 40 from its edges, never in the pointer's way; hidden
/// from screen readers (TS `aria-hidden`).
pub fn large_preview(ctx: &egui::Context, pictures: &Pictures, url: &str) {
    let screen = ctx.content_rect().shrink(40.0);
    egui::Area::new(large_layer(ctx).id)
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .interactable(false)
        .show(ctx, |ui| {
            let rect = egui::Rect::from_min_size(screen.min, screen.size());
            ui.set_min_size(screen.size());
            let Some(texture) = pictures.get(ctx, url, LARGE) else {
                return;
            };
            let [w, h] = texture.resolution().map(|v| v.max(1) as f32);
            let scale = (rect.width() / w).min(rect.height() / h);
            let shown = Rect::from_center_size(rect.center(), vec2(w * scale, h * scale));
            let p = palette_of(ui);
            ui.painter().add(
                egui::Shadow {
                    offset: [0, 10],
                    blur: 30,
                    spread: 0,
                    color: p.shadow,
                }
                .as_shape(shown, CornerRadius::same(10)),
            );
            ui.painter().add(
                egui::epaint::RectShape::filled(shown, CornerRadius::same(10), Color32::WHITE)
                    .with_texture(
                        texture.id(),
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    ),
            );
        });
}
