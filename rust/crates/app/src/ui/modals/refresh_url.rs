//! Refresh link (`RefreshUrlModal.tsx`): points a stopped download at a new address.

use eframe::egui;

use super::{ButtonKind, Shown, button, error_text, field, muted};

#[derive(Debug, Clone)]
pub struct RefreshForm {
    id: String,
    pub url: String,
    pub error: Option<String>,
    focused: bool,
}

impl RefreshForm {
    pub fn new(id: String) -> Self {
        Self {
            id,
            url: String::new(),
            error: None,
            focused: false,
        }
    }

    pub fn can_submit(&self) -> bool {
        !self.url.trim().is_empty()
    }

    /// Sends the address through `refresh` (`AppCore::refresh_url`): `true` when the dialog
    /// closes, else its error is shown.
    pub fn submit(&mut self, refresh: impl FnOnce(&str, &str) -> Result<(), String>) -> bool {
        if !self.can_submit() {
            return false;
        }
        match refresh(&self.id, &self.url) {
            Ok(()) => true,
            Err(err) => {
                self.error = Some(err);
                false
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshAction {
    Submit,
}

pub fn show(ctx: &egui::Context, form: &mut RefreshForm) -> Shown<RefreshAction> {
    super::show(
        ctx,
        "Refresh link",
        form,
        |ui, form| {
            muted(
                ui,
                "If the link has expired, paste the file's new download address. If the file is the same, the download continues where it left off.",
            );
            let focus = !std::mem::replace(&mut form.focused, true);
            let input = field(ui, "New address", &mut form.url, "https://…", focus);
            if let Some(error) = &form.error {
                error_text(ui, error);
            }
            input.submit.then_some(RefreshAction::Submit)
        },
        |ui, form| {
            let save = button(
                ui,
                "Save and resume",
                ButtonKind::Primary,
                form.can_submit(),
            );
            if button(ui, "Cancel", ButtonKind::Plain, true) {
                ui.close();
            }
            save.then_some(RefreshAction::Submit)
        },
    )
}
