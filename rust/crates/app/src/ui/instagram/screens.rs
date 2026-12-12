//! What the main window keeps of Instagram's sections (`MainWindow.tsx`'s `section` and `openProfile`): which
//! section shows, Saved's and Profiles' screens while they show (made afresh each time, as the TS views mount), and
//! the profile Profiles shows, which stays across sections until "All profiles".

use std::sync::Arc;

use eframe::egui;

use super::list_dialog::{FilePicker, system_file_picker};
use super::pictures::Pictures;
use super::profiles_view::ProfilesScreen;
use super::saved_view::SavedScreen;
use crate::core::AppCore;
use crate::instagram::view::OpenRequest;
use crate::ui::sidebar::Section;
use crate::ui::state::UiState;

pub struct Screens {
    section: Section,
    saved: Option<SavedScreen>,
    profiles: Option<ProfilesScreen>,
    /// The profile shown in Profiles; it stays across sections.
    pub open_profile: Option<String>,
    /// The list dialog's open dialog for a .txt (the system's; tests give their own).
    pub file_picker: FilePicker,
}

impl Default for Screens {
    fn default() -> Self {
        Self {
            section: Section::default(),
            saved: None,
            profiles: None,
            open_profile: None,
            file_picker: system_file_picker(),
        }
    }
}

impl Screens {
    pub fn section(&self) -> Section {
        self.section
    }

    /// Shows `section`; Saved is made afresh when it comes to show.
    pub fn set_section(&mut self, section: Section) {
        if section != self.section {
            self.saved = None;
            self.profiles = None;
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
            Section::Profiles => {
                let picker = &self.file_picker;
                let profiles = self
                    .profiles
                    .get_or_insert_with(|| ProfilesScreen::new(picker.clone()));
                profiles.show(ui, core, pictures, state, &mut self.open_profile);
            }
        }
    }
}
