//! The details panel under the table (`DetailsPanel.tsx`, `.details` / `.badge` / `.segbar` /
//! `.details-grid` in `styles.css`) for the topmost selected download.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Label, Layout, Margin, RichText, Sense,
    Stroke, vec2,
};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::DownloadStatus;

use super::fonts;
use super::model::details_text;
use super::theme::{BODY_SIZE, Palette, over, paint_gradient, palette_of};

/// `.details`: `--panel`, padding 12/14 (the border is the panel's separator line).
pub fn frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::symmetric(14, 12))
}

/// The panel at the bottom of `ui` for `d`. egui sizes a panel by what it held in the frame
/// before, so a panel that just appeared (or grew, e.g. by an error line) would show cut until the
/// next repaint, which may not come for a while: when its height changes, the pass is redone.
pub fn panel(ui: &mut egui::Ui, d: &DownloadView) {
    let height = egui::Panel::bottom("details")
        .resizable(false)
        .frame(frame(palette_of(ui)))
        .show(ui, |ui| show(ui, d))
        .response
        .rect
        .height();
    let id = egui::Id::unique("turbodl-details-height");
    let ctx = ui.ctx();
    if ctx.data(|data| data.get_temp::<f32>(id)) != Some(height) {
        ctx.data_mut(|data| data.insert_temp(id, height));
        ctx.request_discard("the details panel changed height");
    }
}

/// `.badge-<status>`: its fill and text colour.
fn badge_colors(status: DownloadStatus, p: &Palette) -> (Color32, Color32) {
    match status {
        DownloadStatus::Downloading => (p.accent_soft, p.accent),
        DownloadStatus::Completed => (over(p.panel, p.ok, 0.14), p.ok),
        DownloadStatus::Error => (over(p.panel, p.danger, 0.14), p.danger),
        _ => (p.panel_2, p.muted),
    }
}

/// `.badge`: padding 2/8, a pill, 11px, 600.
fn badge(ui: &mut egui::Ui, p: &Palette, status: DownloadStatus, label: &str) {
    let (fill, color) = badge_colors(status, p);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), fonts::semibold(11.0), color);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(16.0, 4.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, CornerRadius::same(99), fill);
        let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size());
        ui.painter().galley(pos.min, galley, color);
    }
}

/// `.segbar`: 10 high, radius 5, `--panel-2`; a gradient fill per segment, with a 1px
/// `--panel` line at its right end.
fn segment_bar(ui: &mut egui::Ui, p: &Palette, segments: &[super::model::SegmentFill]) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, "Segment status")
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.painter()
        .rect_filled(rect, CornerRadius::same(5), p.panel_2);
    let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(rect));
    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    for s in segments {
        let width = rect.width() * s.width;
        if width <= 0.0 {
            continue;
        }
        let left = rect.left() + rect.width() * s.left;
        let fill = egui::Rect::from_min_size(egui::pos2(left, rect.top()), vec2(width, 10.0));
        // the bar's rounded ends clip the fills at the two edges
        let radius = CornerRadius {
            nw: if s.left <= 0.0 { 5 } else { 0 },
            sw: if s.left <= 0.0 { 5 } else { 0 },
            ne: if fill.right() >= rect.right() - 0.5 {
                5
            } else {
                0
            },
            se: if fill.right() >= rect.right() - 0.5 {
                5
            } else {
                0
            },
        };
        paint_gradient(ui, fill, radius, 1.0);
        ui.painter().vline(
            fill.right() - 0.5,
            fill.y_range(),
            Stroke::new(1.0, p.panel),
        );
    }
}

/// A `dd`: one line, cut with "…", selectable.
fn value(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    ui.add(
        Label::new(RichText::new(text).color(color))
            .truncate()
            .show_tooltip_when_elided(false),
    )
}

/// Draws the panel's contents for `d`.
pub fn show(ui: &mut egui::Ui, d: &DownloadView) {
    let p = palette_of(ui);
    let text = details_text(d);
    // .details-head: the name (strong, cut) and the badge at the right; margin-bottom 8
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            badge(ui, p, d.record.status, text.status);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(
                    Label::new(
                        RichText::new(&text.filename)
                            .font(fonts::bold(BODY_SIZE))
                            .color(p.text),
                    )
                    .selectable(false)
                    .truncate()
                    .show_tooltip_when_elided(false),
                )
                .on_hover_text(&text.filename);
            });
        });
    });
    ui.add_space(8.0);
    segment_bar(ui, p, &text.segments);
    ui.add_space(10.0);
    // .details-grid: 90px titles, gap 4/12
    let mut lines: Vec<(&str, &str, Color32, bool)> = vec![
        ("Address", &d.record.url, p.text, true),
        ("Folder", &d.record.dir, p.text, true),
        ("Downloaded", &text.downloaded, p.text, false),
        ("Connection", &text.connection, p.text, false),
    ];
    if let Some(error) = &text.error {
        lines.push(("Error", error, p.danger, false));
    }
    ui.spacing_mut().item_spacing.y = 4.0;
    for (title, text, color, titled) in lines {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.allocate_ui_with_layout(
                vec2(90.0, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(90.0);
                    ui.add(Label::new(RichText::new(title).color(p.muted)).selectable(false));
                },
            );
            let response = value(ui, text, color);
            if titled {
                response.on_hover_text(text);
            }
        });
    }
}
