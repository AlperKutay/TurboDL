//! The main window's dialogs (`components/Modal.tsx`, `.modal` / `.btn` / `.field` in
//! `styles.css`): Add URL, Delete and Refresh link. Each keeps its form in a UI-free struct the
//! tests drive; drawing returns what was clicked and the window runs it through `AppCore`.

pub mod add_url;
pub mod delete;
pub mod refresh_url;

use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Layout, Margin,
    RichText, Sense, Stroke, TextEdit, vec2,
};

use super::fonts;
use super::icons::{self, IconName};
use super::theme::{Palette, palette_of};

/// `.modal-backdrop`: `rgba(10, 12, 20, 0.45)`.
pub const BACKDROP: Color32 = Color32::from_rgba_unmultiplied_const(10, 12, 20, 115);
/// `Modal`'s default width.
pub const WIDTH: f32 = 480.0;

/// What a dialog reports: the action its body or footer asked for, and whether it is to close.
pub struct Shown<A> {
    pub action: Option<A>,
    /// The close button, Escape or a click on the backdrop (TS `onClose`).
    pub close: bool,
}

/// `Modal.tsx`: a `.modal` box over the backdrop with the header (title and close button), the
/// body and the footer (`.modal-footer`, buttons right-aligned, drawn right to left). Both draw
/// the form `state`.
pub fn show<S, A>(
    ctx: &egui::Context,
    title: &str,
    state: &mut S,
    body: impl FnOnce(&mut egui::Ui, &mut S) -> Option<A>,
    footer: impl FnOnce(&mut egui::Ui, &mut S) -> Option<A>,
) -> Shown<A> {
    show_sized(ctx, title, WIDTH, state, body, footer)
}

/// [`show`] with `Modal`'s `width`.
pub fn show_sized<S, A>(
    ctx: &egui::Context,
    title: &str,
    width: f32,
    state: &mut S,
    body: impl FnOnce(&mut egui::Ui, &mut S) -> Option<A>,
    footer: impl FnOnce(&mut egui::Ui, &mut S) -> Option<A>,
) -> Shown<A> {
    let dark = ctx.global_style().visuals.dark_mode;
    let p = super::theme::palette(dark);
    let mut close = false;
    let response = egui::Modal::new(Id::unique(("turbodl-modal", title)))
        .backdrop_color(BACKDROP)
        .frame(
            Frame::new()
                .fill(p.panel)
                .corner_radius(CornerRadius::same(12))
                .shadow(ctx.global_style().visuals.window_shadow),
        )
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            Frame::new()
                .inner_margin(Margin {
                    left: 16,
                    right: 16,
                    top: 14,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).font(fonts::bold(16.0)).color(p.text));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close = close_button(ui, p);
                        });
                    });
                });
            let body = Frame::new()
                .inner_margin(Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    body(ui, state)
                })
                .inner;
            let footer = Frame::new()
                .inner_margin(Margin {
                    left: 16,
                    right: 16,
                    top: 12,
                    bottom: 14,
                })
                .show(ui, |ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| footer(ui, state))
                        .inner
                })
                .inner;
            body.or(footer)
        });
    close |= response.should_close();
    Shown {
        action: response.inner,
        close,
    }
}

/// `.icon-button` with the close icon (28×28, `--muted`, `--panel-2` on hover).
fn close_button(ui: &mut egui::Ui, p: &Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Close"));
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.panel_2);
    }
    let icon = egui::Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
    icons::image(IconName::Close, 16.0, p.muted).paint_at(ui, icon);
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// The look of a `.btn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Plain,
    /// `.btn-primary`: `--accent`, white text.
    Primary,
    /// `.btn-danger`: `--danger`, white text.
    Danger,
}

/// `.btn`: padding 7/14, radius 8, a 1px border; disabled at half opacity.
pub fn button(ui: &mut egui::Ui, label: &str, kind: ButtonKind, enabled: bool) -> bool {
    let p = palette_of(ui);
    let (fill, hover, stroke, text) = match kind {
        ButtonKind::Plain => (p.panel, p.panel_2, p.border, p.text),
        ButtonKind::Primary => (p.accent, p.accent, p.accent, Color32::WHITE),
        ButtonKind::Danger => (p.danger, p.danger, p.danger, Color32::WHITE),
    };
    let alpha = if enabled { 1.0 } else { 0.5 };
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(13.0),
        text.gamma_multiply(alpha),
    );
    let size = galley.size() + vec2(28.0, 14.0) + vec2(2.0, 2.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if ui.is_rect_visible(rect) {
        let mut fill = if enabled && response.hovered() {
            hover
        } else {
            fill
        };
        if kind != ButtonKind::Plain && enabled && response.hovered() {
            // `filter: brightness(1.08)`
            fill = brighten(fill, 1.08);
        }
        ui.painter().rect(
            rect,
            CornerRadius::same(8),
            fill.gamma_multiply(alpha),
            Stroke::new(1.0, stroke.gamma_multiply(alpha)),
            egui::StrokeKind::Inside,
        );
        let pos = rect.center() - galley.size() / 2.0;
        ui.painter().galley(pos, galley, text);
    }
    if enabled {
        response.clone().on_hover_cursor(CursorIcon::PointingHand);
    }
    enabled && response.clicked()
}

fn brighten(c: Color32, by: f32) -> Color32 {
    let f = |v: u8| (v as f32 * by).round().min(255.0) as u8;
    Color32::from_rgb(f(c.r()), f(c.g()), f(c.b()))
}

/// `.field`: the label (12px, `--muted`) over a one-line input (padding 7/9, radius 7), 12 below.
/// `focus` gives it the keyboard (TS `autoFocus`). Enter in it says `submit`.
pub struct Field {
    pub response: egui::Response,
    pub submit: bool,
}

pub fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str, focus: bool) -> Field {
    let p = palette_of(ui);
    ui.label(RichText::new(label).size(12.0).color(p.muted));
    ui.add_space(5.0);
    let response = input(ui, value, hint, ui.available_width(), label);
    if focus {
        response.request_focus();
    }
    let submit = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    ui.add_space(12.0);
    Field { response, submit }
}

/// The `input` of `styles.css`, `width` wide, named `name` for screen readers.
pub fn input(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    name: &str,
) -> egui::Response {
    text_edit(ui, value, hint, width, name, None, false)
}

/// A password `input`: what is typed shows as dots, and screen readers get no value.
pub fn password_input(
    ui: &mut egui::Ui,
    value: &mut String,
    width: f32,
    name: &str,
) -> egui::Response {
    text_edit(ui, value, "", width, name, None, true)
}

/// The `textarea` of `styles.css`: `input`'s look, `rows` lines high.
pub fn text_area(
    ui: &mut egui::Ui,
    value: &mut String,
    rows: usize,
    width: f32,
    name: &str,
) -> egui::Response {
    text_edit(ui, value, "", width, name, Some(rows), false)
}

/// An `input` (`rows: None`) or a `textarea` of `rows` lines; `password` hides what is typed.
fn text_edit(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    name: &str,
    rows: Option<usize>,
    password: bool,
) -> egui::Response {
    let p = palette_of(ui);
    let id = ui.make_persistent_id(("field", name));
    let focused = ui.memory(|m| m.has_focus(id));
    let stroke = if focused { p.accent } else { p.border };
    let response = ui
        .scope(|ui| {
            let v = ui.visuals_mut();
            for state in [
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
            ] {
                state.bg_stroke = Stroke::new(1.0, stroke);
                state.corner_radius = CornerRadius::same(7);
            }
            v.selection.stroke = Stroke::new(1.0, p.accent);
            let edit = match rows {
                None => TextEdit::singleline(value),
                Some(rows) => TextEdit::multiline(value).desired_rows(rows),
            };
            edit.id(id)
                .password(password)
                .hint_text(hint)
                .margin(Margin::symmetric(9, 7))
                // the whole width, margin included (`width: 100%`)
                .desired_width(width)
                .text_color(p.text)
                .show(ui)
                .response
                .response
        })
        .inner;
    // named after its label, for screen readers (and the tests); a password's text is no one's to read
    let text = if password { "" } else { value.as_str() };
    response.widget_info(|| egui::WidgetInfo {
        label: Some(name.to_string()),
        ..egui::WidgetInfo::text_edit(true, text, text, hint)
    });
    response
}

/// `.error-text`: `--danger`.
pub fn error_text(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.add(egui::Label::new(RichText::new(text).color(p.danger)).wrap());
    ui.add_space(8.0);
}

/// `.field > span`: 12px, `--muted`, 5 above the input.
pub fn field_label(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.label(RichText::new(text).size(12.0).color(p.muted));
    ui.add_space(5.0);
}

/// `.field-grid`: two equal columns 14 apart.
pub fn two_columns(
    ui: &mut egui::Ui,
    left: impl FnOnce(&mut egui::Ui, f32),
    right: impl FnOnce(&mut egui::Ui, f32),
) {
    let gap = 14.0;
    let width = (ui.available_width() - gap) / 2.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            left(ui, width)
        });
        ui.add_space(gap);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            right(ui, width)
        });
    });
}

/// `.check`: a checkbox with its label, 10 below.
pub fn check(ui: &mut egui::Ui, value: &mut bool, label: &str) {
    let p = palette_of(ui);
    ui.checkbox(value, RichText::new(label).color(p.text));
    ui.add_space(10.0);
}

/// `.link-button`: accent text, underlined, in a line of text.
pub fn link_button(ui: &mut egui::Ui, label: &str) -> bool {
    link_button_enabled(ui, label, true)
}

/// [`link_button`], drawn off (half opacity, not clickable) unless `enabled` (a `disabled` button).
pub fn link_button_enabled(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    let p = palette_of(ui);
    let color = if enabled {
        p.accent
    } else {
        p.accent.gamma_multiply(0.5)
    };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let mut response =
        ui.add(egui::Label::new(RichText::new(label).color(color).underline()).sense(sense));
    if enabled {
        response = response.on_hover_cursor(CursorIcon::PointingHand);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    enabled && response.clicked()
}

/// `.muted` paragraph.
pub fn muted(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.add(egui::Label::new(RichText::new(text).color(p.muted)).wrap());
    ui.add_space(8.0);
}
