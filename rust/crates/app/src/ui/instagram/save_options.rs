//! What a profile backup saves (`SaveOptions.tsx`; `.save-options`, `.save-row` in `styles.css`): its parts (posts,
//! highlights, tagged posts) and the kinds of media in them. Tagged needs a session: without one it shows unticked
//! and can't be ticked, while the remembered choice stays for after a sign-in.

use eframe::egui::{self, CornerRadius, Frame, Margin, RichText, vec2};
use turbodl_core::instagram::options::{ProfileSaveOptions, TAGGED_AVAILABLE};
use turbodl_core::settings::SaveOptions;

use crate::ui::modals::link_button_enabled;
use crate::ui::theme::palette_of;

/// What a backup seen signed out costs: one page per post (TS `SIGNED_OUT_PACE`).
pub const SIGNED_OUT_PACE: &str = "Seen signed out, each post is read from its own page, a few seconds apart: a 50-post \
                                   profile takes a few minutes; a 1,000-post profile takes hours.";

/// The settings' remembered choice as a backup's options.
pub fn from_settings(s: &SaveOptions) -> ProfileSaveOptions {
    ProfileSaveOptions {
        posts: s.posts,
        highlights: s.highlights,
        tagged: s.tagged,
        photos: s.photos,
        videos: s.videos,
    }
}

/// What the options were asked for this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Answer {
    /// A box was ticked or unticked.
    pub changed: bool,
    /// "Sign in" (Tagged needs a session).
    pub sign_in: bool,
}

/// A `.check.inline` box showing `shown` (off and muted unless `enabled`); `value` takes a click.
fn check_box(ui: &mut egui::Ui, value: &mut bool, label: &str, shown: bool, enabled: bool) -> bool {
    let p = palette_of(ui);
    let mut checked = shown;
    let color = if enabled { p.text } else { p.muted };
    let response = ui.add_enabled(
        enabled,
        egui::Checkbox::new(&mut checked, RichText::new(label).color(color)),
    );
    if response.changed() && enabled {
        *value = checked;
        return true;
    }
    false
}

/// `.save-row`: its label (`.save-row-label`, at least 48 wide), then its boxes 16 apart.
fn row(ui: &mut egui::Ui, label: &str, boxes: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    let p = palette_of(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(16.0, 6.0);
        ui.scope(|ui| {
            ui.set_min_width(48.0);
            ui.label(RichText::new(label).color(p.muted));
        });
        boxes(ui)
    })
    .inner
}

/// `SaveOptions`: the parts' row (unless `kinds_only`, the Highlights tab's backup), the sign-in line while Tagged
/// can't be ticked, and the kinds' row. `signing_in`: a sign-in is going on, its link waits.
pub fn show(
    ui: &mut egui::Ui,
    value: &mut ProfileSaveOptions,
    signed_in: bool,
    kinds_only: bool,
    signing_in: bool,
) -> Answer {
    let p = palette_of(ui);
    let mut answer = Answer::default();
    ui.add_space(12.0);
    Frame::new()
        .fill(p.panel_2)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            if !kinds_only {
                answer.changed |= row(ui, "Save:", |ui| {
                    let mut changed = false;
                    let posts = value.posts;
                    changed |= check_box(ui, &mut value.posts, "Posts", posts, true);
                    let highlights = value.highlights;
                    changed |= check_box(ui, &mut value.highlights, "Highlights", highlights, true);
                    if TAGGED_AVAILABLE {
                        let shown = signed_in && value.tagged;
                        changed |= check_box(ui, &mut value.tagged, "Tagged", shown, signed_in);
                    }
                    changed
                });
                if TAGGED_AVAILABLE && !signed_in {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(
                            RichText::new("Tagged needs a sign-in to Instagram. ")
                                .size(12.0)
                                .color(p.muted),
                        );
                        answer.sign_in = link_button_enabled(ui, "Sign in", !signing_in);
                    });
                }
            }
            answer.changed |= row(ui, "Kinds:", |ui| {
                let mut changed = false;
                let photos = value.photos;
                changed |= check_box(ui, &mut value.photos, "Photos", photos, true);
                let videos = value.videos;
                changed |= check_box(ui, &mut value.videos, "Videos", videos, true);
                changed
            });
        });
    ui.add_space(4.0);
    answer
}
