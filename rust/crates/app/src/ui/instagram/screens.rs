//! What the main window keeps of Instagram's sections (`MainWindow.tsx`'s `section` and `openProfile`): which
//! section shows, Saved's screen while it shows (made afresh each time, as the TS view mounts), and the profile a
//! link asked Profiles to show.

use std::sync::Arc;

use eframe::egui;

use super::pictures::Pictures;
use super::saved_view::SavedScreen;
use crate::core::AppCore;
use crate::instagram::view::OpenRequest;
use crate::ui::sidebar::Section;
use crate::ui::state::UiState;

/// Rust only, until Task 12 brings the Profiles section.
pub const PROFILES_LATER: &str = "Profiles aren't in this preview yet.";

#[derive(Default)]
pub struct Screens {
    section: Section,
    saved: Option<SavedScreen>,
    /// The profile shown in Profiles (Task 12 draws it); it stays across sections.
    pub open_profile: Option<String>,
}

impl Screens {
    pub fn section(&self) -> Section {
        self.section
    }

    /// Shows `section`; Saved is made afresh when it comes to show.
    pub fn set_section(&mut self, section: Section) {
        if section != self.section {
            self.saved = None;
            self.section = section;
        }
    }

    /// The screen a link asked for (TS `takeOpenRequest`'s answer).
    pub fn open(&mut self, request: OpenRequest) {
        match request {
            OpenRequest::Saved => self.set_section(Section::Saved),
            OpenRequest::Profiles { username } => {
                self.set_section(Section::Profiles);
                self.open_profile = Some(username);
            }
        }
    }

    /// Draws the section shown, unless it is the downloads (the window's own).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        core: &Arc<AppCore>,
        pictures: &Pictures,
        state: &UiState,
    ) {
        match self.section {
            Section::Downloads => {}
            Section::Saved => {
                let saved = self.saved.get_or_insert_with(|| SavedScreen::new(core));
                saved.show(ui, core, pictures, state);
            }
            // Task 12: until then, a line saying so
            Section::Profiles => {
                let p = crate::ui::theme::palette_of(ui);
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 24))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(PROFILES_LATER).color(p.muted));
                    });
            }
        }
    }
}
