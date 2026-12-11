//! The toolbar (`Toolbar.tsx`, `.toolbar` / `.tool-button` in `styles.css`).

use eframe::egui::{
    self, Align, Align2, CornerRadius, CursorIcon, FontId, Frame, Layout, Margin, RichText, Sense,
    Stroke, Vec2, vec2,
};

use super::fonts;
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
    Scheduler,
    Settings,
}

/// One `ToolButton` of `Toolbar.tsx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolButton {
    pub icon: IconName,
    pub label: &'static str,
    pub action: ToolbarAction,
    /// `.primary`: `--accent`.
    pub primary: bool,
    /// Disabled without a selection.
    pub needs_selection: bool,
    /// Lit (`.active`) while the scheduler is on; a toggle for screen readers.
    pub toggle: bool,
}

const fn button(icon: IconName, label: &'static str, action: ToolbarAction) -> ToolButton {
    ToolButton {
        icon,
        label,
        action,
        primary: false,
        needs_selection: false,
        toggle: false,
    }
}

const fn for_selection(button: ToolButton) -> ToolButton {
    ToolButton {
        needs_selection: true,
        ..button
    }
}

/// The buttons after the brand, left to right, a `.tool-sep` between groups.
pub const GROUPS: [&[ToolButton]; 3] = [
    &[ToolButton {
        primary: true,
        ..button(IconName::Plus, "Add URL", ToolbarAction::Add)
    }],
    &[
        for_selection(button(IconName::Play, "Resume", ToolbarAction::Resume)),
        for_selection(button(IconName::Pause, "Pause", ToolbarAction::Pause)),
        for_selection(button(IconName::Trash, "Delete", ToolbarAction::Delete)),
    ],
    &[
        button(IconName::PlayAll, "Start all", ToolbarAction::StartAll),
        button(IconName::Stop, "Stop all", ToolbarAction::StopAll),
    ],
];

/// The buttons after `.tool-spacer`, at the right end.
pub const RIGHT: [ToolButton; 2] = [
    ToolButton {
        toggle: true,
        ..button(IconName::Clock, "Scheduler", ToolbarAction::Scheduler)
    },
    button(IconName::Sliders, "Settings", ToolbarAction::Settings),
];

/// Every button, left to right.
pub fn buttons() -> impl Iterator<Item = &'static ToolButton> {
    GROUPS
        .iter()
        .flat_map(|group| group.iter())
        .chain(RIGHT.iter())
}

/// `.tool-button`: icon (18) over the label (11.5px), at least 64 wide, padding 6/8, radius 8.
/// `active`: `Some` for a toggle, lit (`.active`: `--accent` on `--accent-soft`) when on.
fn tool_button(
    ui: &mut egui::Ui,
    p: &Palette,
    b: &ToolButton,
    enabled: bool,
    active: Option<bool>,
) -> bool {
    let ToolButton {
        icon,
        label,
        primary,
        ..
    } = *b;
    let lit = active == Some(true);
    let mut color = if primary || lit { p.accent } else { p.text };
    if !enabled {
        color = color.gamma_multiply(0.4);
    }
    // `.tool-button.primary` is 600
    let font = if primary {
        fonts::semibold(11.5)
    } else {
        FontId::proportional(11.5)
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, color);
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
    response.widget_info(|| egui::WidgetInfo {
        selected: active,
        ..egui::WidgetInfo::labeled(egui::Role::Button, enabled, label)
    });
    if ui.is_rect_visible(rect) {
        // `:hover:not(:disabled)` outranks `.active` in the CSS
        if enabled && response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.panel_2);
        } else if lit {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.accent_soft);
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

/// `.brand`: the mark and the name (15px, 700, margin-right 14).
fn brand(ui: &mut egui::Ui, p: &Palette) {
    let dark = ui.visuals().dark_mode;
    ui.add(icons::brand(dark));
    ui.add_space(8.0 - ui.spacing().item_spacing.x);
    ui.label(
        RichText::new("TurboDL")
            .font(fonts::bold(15.0))
            .color(p.text),
    );
    ui.add_space(14.0);
}

/// The frame of `.toolbar`: `--panel`, padding 8/12 (the border is the panel's separator line).
pub fn frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::symmetric(12, 8))
        .stroke(Stroke::NONE)
}

/// Draws the toolbar's contents; the button clicked, if any. `scheduler_on` lights Scheduler.
pub fn show(ui: &mut egui::Ui, has_selection: bool, scheduler_on: bool) -> Option<ToolbarAction> {
    let p = palette_of(ui);
    let mut clicked = None;
    let mut draw = |ui: &mut egui::Ui, b: &ToolButton| {
        let enabled = has_selection || !b.needs_selection;
        let active = b.toggle.then_some(scheduler_on);
        if tool_button(ui, p, b, enabled, active) {
            clicked = Some(b.action);
        }
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        brand(ui, p);
        for (i, group) in GROUPS.iter().enumerate() {
            if i > 0 {
                separator(ui, p);
            }
            group.iter().for_each(|b| draw(ui, b));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            RIGHT.iter().rev().for_each(|b| draw(ui, b));
        });
    });
    clicked
}
