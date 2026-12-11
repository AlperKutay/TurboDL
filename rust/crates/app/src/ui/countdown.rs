//! The after-all countdown over the window (`CountdownOverlay.tsx`, `.countdown` in
//! `styles.css`): what is about to happen, the seconds left and Cancel. Unlike the dialogs it has
//! no header and no other way out: Escape and the backdrop do nothing.

use eframe::egui::{
    self, Align, CornerRadius, FontId, Frame, Id, Margin, TextFormat, text::LayoutJob, vec2,
};
use turbodl_core::model::{AfterAllAction, CountdownState};

use super::fonts;
use super::modals::{BACKDROP, ButtonKind, button};
use super::theme::palette;

pub const TITLE: &str = "Scheduled downloads finished";
/// `.countdown`'s width.
const WIDTH: f32 = 420.0;

/// TS `TEXT`.
pub fn action_text(action: AfterAllAction) -> &'static str {
    match action {
        AfterAllAction::Shutdown => "The computer will shut down",
        AfterAllAction::Sleep => "The computer will go to sleep",
        AfterAllAction::Quit => "TurboDL will quit",
    }
}

/// The overlay's sentence, as screen readers get it.
pub fn text(state: CountdownState) -> String {
    format!(
        "{} in {} seconds",
        action_text(state.action),
        state.seconds_left
    )
}

/// Draws the overlay; true when Cancel was clicked.
pub fn show(ctx: &egui::Context, state: CountdownState) -> bool {
    let dark = ctx.global_style().visuals.dark_mode;
    let p = palette(dark);
    egui::Modal::new(Id::unique("turbodl-countdown"))
        .backdrop_color(BACKDROP)
        .frame(
            Frame::new()
                .fill(p.panel)
                .corner_radius(CornerRadius::same(12))
                .shadow(ctx.global_style().visuals.window_shadow),
        )
        .show(ctx, |ui| {
            ui.set_width(WIDTH);
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            let sentence = text(state);
            let message = Frame::new()
                .inner_margin(Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        // the body's `h2`: 1.5em of 13px, bold, 0.83em above and below
                        ui.add_space(16.0);
                        ui.label(
                            egui::RichText::new(TITLE)
                                .font(fonts::bold(19.5))
                                .color(p.text),
                        );
                        ui.add_space(16.0 + 15.0);
                        // `.countdown-text` (15px) with the seconds in `strong` (22px, bold, --danger)
                        let mut job = LayoutJob {
                            halign: Align::Center,
                            ..Default::default()
                        };
                        let plain = TextFormat {
                            font_id: FontId::proportional(15.0),
                            color: p.text,
                            valign: Align::Center,
                            ..Default::default()
                        };
                        job.append(
                            &format!("{} in ", action_text(state.action)),
                            0.0,
                            plain.clone(),
                        );
                        job.append(
                            &state.seconds_left.to_string(),
                            0.0,
                            TextFormat {
                                font_id: fonts::bold(22.0),
                                color: p.danger,
                                ..plain.clone()
                            },
                        );
                        job.append(" seconds", 0.0, plain);
                        ui.label(job);
                        ui.add_space(15.0);
                    });
                });
            // `role="alertdialog" aria-label={text}`
            message.response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::AlertDialog, true, sentence.clone())
            });
            Frame::new()
                .inner_margin(Margin {
                    left: 16,
                    right: 16,
                    top: 12,
                    bottom: 14,
                })
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| button(ui, "Cancel", ButtonKind::Primary, true))
                        .inner
                })
                .inner
        })
        .inner
}
