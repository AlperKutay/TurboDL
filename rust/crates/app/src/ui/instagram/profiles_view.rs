//! Instagram → Profiles (`ProfilesView.tsx`; `.saved` in `styles.css`): the open profile, with "All profiles" to
//! leave it. Made afresh each time Profiles shows, as the TS view mounts afresh; the profile open stays (the window
//! keeps its name).

use std::sync::Arc;

use eframe::egui::{self, Frame, Margin, RichText};

use super::pictures::Pictures;
use super::profile_view::ProfileScreen;
use crate::core::AppCore;
use crate::ui::modals::link_button;
use crate::ui::state::UiState;
use crate::ui::theme::palette_of;

/// Rust only, until the list of profiles comes.
pub const PROFILES_LATER: &str = "Profiles aren't in this preview yet.";

/// The Profiles screen.
#[derive(Default)]
pub struct ProfilesScreen {
    /// The open profile's screen, for the name the window keeps.
    profile: Option<ProfileScreen>,
}

impl ProfilesScreen {
    /// Draws Profiles: the profile `open` names, or the list. "All profiles" lets the profile go (its page closes).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
        open: &mut Option<String>,
    ) {
        let p = palette_of(ui);
        Frame::new()
            .inner_margin(Margin {
                left: 16,
                right: 16,
                top: 12,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing.y = 10.0;
                let Some(username) = open.clone() else {
                    self.profile = None;
                    ui.label(RichText::new(PROFILES_LATER).color(p.muted));
                    return;
                };
                // another profile: its screen afresh (TS `key={open}`)
                if self.profile.as_ref().map(ProfileScreen::username) != Some(username.as_str()) {
                    self.profile = Some(ProfileScreen::new(core, &username));
                }
                // .saved-head
                if link_button(ui, "All profiles") {
                    let name = username.clone();
                    drop(core.spawn(move |c| async move { c.close_profile(&name).await }));
                    *open = None;
                    self.profile = None;
                    return;
                }
                if let Some(profile) = &mut self.profile {
                    profile.show(ui, core, pictures, state);
                }
            });
    }
}
