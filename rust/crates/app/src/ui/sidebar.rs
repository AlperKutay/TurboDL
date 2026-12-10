//! The sidebar (`Sidebar.tsx`, `.sidebar` / `.side-item` in `styles.css`): all downloads, the
//! categories and the status filters with their counts. The Instagram block is not in this slice.

use eframe::egui::{
    self, Align2, CornerRadius, CursorIcon, FontId, Frame, Margin, RichText, Sense, Vec2, vec2,
};
use turbodl_core::model::Category;

use super::icons::{self, IconName};
use super::model::{Counts, Filter, StatusFilter, category_icon};
use super::theme::{Palette, palette_of};

/// `.sidebar`'s width, padding and border included.
pub const WIDTH: f32 = 210.0;

/// TS `STATUS_FILTERS`.
const STATUS_FILTERS: [(StatusFilter, &str, IconName); 3] = [
    (StatusFilter::Active, "Active", IconName::Download),
    (StatusFilter::Completed, "Completed", IconName::Check),
    (StatusFilter::Queue, "Queue", IconName::Queue),
];

/// The frame of `.sidebar`: `--panel`, padding 10/8 (the border is the panel's separator line).
pub fn frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::symmetric(8, 10))
}

/// `.side-title`: margin 14 10 6, 11px, uppercase, `--muted`.
fn title(ui: &mut egui::Ui, p: &Palette, text: &str) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(
            RichText::new(text.to_uppercase())
                .size(11.0)
                .strong()
                .color(p.muted),
        );
    });
    ui.add_space(6.0);
}

/// `.side-item`: icon (16), label, count (11px, `--muted`); padding 6/10, radius 7, gap 9.
fn item(
    ui: &mut egui::Ui,
    p: &Palette,
    icon: IconName,
    label: &str,
    count: usize,
    active: bool,
) -> bool {
    let color = if active { p.accent } else { p.text };
    let label = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(13.0), color);
    let count = ui
        .painter()
        .layout_no_wrap(count.to_string(), FontId::proportional(11.0), p.muted);
    let height = 6.0 + label.size().y.max(16.0) + 6.0;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if active {
            Some(p.accent_soft)
        } else if response.hovered() {
            Some(p.panel_2)
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
        }
        let mid = rect.center().y;
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 10.0 + 8.0, mid),
            Vec2::splat(16.0),
        );
        icons::image(icon, 16.0, color).paint_at(ui, icon_rect);
        let label_rect =
            Align2::LEFT_CENTER.anchor_size(egui::pos2(icon_rect.right() + 9.0, mid), label.size());
        ui.painter().galley(label_rect.min, label, color);
        let count_rect =
            Align2::RIGHT_CENTER.anchor_size(egui::pos2(rect.right() - 10.0, mid), count.size());
        ui.painter().galley(count_rect.min, count, p.muted);
    }
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// Draws the sidebar's contents; the filter clicked, if any.
pub fn show(ui: &mut egui::Ui, counts: &Counts, filter: Filter) -> Option<Filter> {
    let p = palette_of(ui);
    let mut chosen = None;
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut entry = |ui: &mut egui::Ui, f: Filter, label: &str, icon, count| {
            if item(ui, p, icon, label, count, f == filter) {
                chosen = Some(f);
            }
        };
        entry(ui, Filter::All, "All downloads", IconName::List, counts.all);
        title(ui, p, "Categories");
        for category in Category::ALL {
            let icon = IconName::from_name(category_icon(category)).unwrap_or(IconName::File);
            entry(
                ui,
                Filter::Category(category),
                category.label(),
                icon,
                counts.category(category),
            );
        }
        title(ui, p, "Status");
        for (status, label, icon) in STATUS_FILTERS {
            let count = match status {
                StatusFilter::Active => counts.active,
                StatusFilter::Completed => counts.completed,
                StatusFilter::Queue => counts.queue,
            };
            entry(ui, Filter::Status(status), label, icon, count);
        }
    });
    chosen
}
