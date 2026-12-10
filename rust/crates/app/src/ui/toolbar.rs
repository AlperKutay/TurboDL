//! The toolbar (`Toolbar.tsx`, `.toolbar` / `.tool-button` in `styles.css`). The Scheduler button
//! is not in this slice.

use eframe::egui::{
    self, Align, Align2, CornerRadius, CursorIcon, FontId, Frame, Layout, Margin, RichText, Sense,
    Stroke, Vec2, vec2,
};

use super::icons::{self, IconName};
use super::theme::{Palette, palette_of};

/// What a toolbar click asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    Add,
    Resume,
    Pause,
    Delete,
    StartAll,
    StopAll,
    Settings,
}

/// `.tool-button`: icon (18) over the label (11.5px), at least 64 wide, padding 6/8, radius 8.
fn tool_button(
    ui: &mut egui::Ui,
    p: &Palette,
    icon: IconName,
    label: &str,
    enabled: bool,
    primary: bool,
) -> bool {
    let mut color = if primary { p.accent } else { p.text };
    if !enabled {
        color = color.gamma_multiply(0.4);
    }
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.5), color);
    let size = vec2(
        (galley.size().x + 16.0).max(64.0),
        6.0 + 18.0 + 3.0 + galley.size().y + 6.0,
    );
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        if enabled && response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.panel_2);
        }
        let icon_rect = egui::Rect::from_center_size(
            rect.center_top() + vec2(0.0, 6.0 + 9.0),
            Vec2::splat(18.0),
        );
        icons::image(icon, 18.0, color).paint_at(ui, icon_rect);
        let text_pos = rect.center_top() + vec2(0.0, 6.0 + 18.0 + 3.0);
        let text_rect = Align2::CENTER_TOP.anchor_size(text_pos, galley.size());
        ui.painter().galley(text_rect.min, galley, color);
    }
    let response = response.on_hover_text(label);
    if enabled {
        response.clone().on_hover_cursor(CursorIcon::PointingHand);
    }
    enabled && response.clicked()
}

/// `.tool-sep`: 1×34, margin 0 6 (on top of the toolbar's gap, as in the flex row).
fn separator(ui: &mut egui::Ui, p: &Palette) {
    ui.add_space(6.0);
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, 34.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
    ui.add_space(6.0);
}

/// `.brand`: the mark and the name (15px, margin-right 14).
fn brand(ui: &mut egui::Ui, p: &Palette) {
    let dark = ui.visuals().dark_mode;
    ui.add(icons::brand(dark));
    ui.add_space(8.0 - ui.spacing().item_spacing.x);
    ui.label(RichText::new("TurboDL").size(15.0).strong().color(p.text));
    ui.add_space(14.0);
}

/// The frame of `.toolbar`: `--panel`, padding 8/12 (the border is the panel's separator line).
pub fn frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::symmetric(12, 8))
        .stroke(Stroke::NONE)
}

/// Draws the toolbar's contents; the button clicked, if any.
pub fn show(ui: &mut egui::Ui, has_selection: bool) -> Option<ToolbarAction> {
    let p = palette_of(ui);
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        brand(ui, p);
        let mut button = |ui: &mut egui::Ui, icon, label, enabled, primary, action| {
            if tool_button(ui, p, icon, label, enabled, primary) {
                clicked = Some(action);
            }
        };
        button(
            ui,
            IconName::Plus,
            "Add URL",
            true,
            true,
            ToolbarAction::Add,
        );
        separator(ui, p);
        button(
            ui,
            IconName::Play,
            "Resume",
            has_selection,
            false,
            ToolbarAction::Resume,
        );
        button(
            ui,
            IconName::Pause,
            "Pause",
            has_selection,
            false,
            ToolbarAction::Pause,
        );
        button(
            ui,
            IconName::Trash,
            "Delete",
            has_selection,
            false,
            ToolbarAction::Delete,
        );
        separator(ui, p);
        button(
            ui,
            IconName::PlayAll,
            "Start all",
            true,
            false,
            ToolbarAction::StartAll,
        );
        button(
            ui,
            IconName::Stop,
            "Stop all",
            true,
            false,
            ToolbarAction::StopAll,
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            button(
                ui,
                IconName::Sliders,
                "Settings",
                true,
                false,
                ToolbarAction::Settings,
            );
        });
    });
    clicked
}
