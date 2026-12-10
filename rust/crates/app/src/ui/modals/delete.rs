//! Delete downloads (`DeleteModal.tsx`): removes the downloads from the list, with their files
//! when the box is ticked ("Delete with file" opens it ticked).

use eframe::egui::{self, RichText};

use super::super::theme::palette_of;
use super::{ButtonKind, Shown, button};

#[derive(Debug, Clone)]
pub struct DeleteForm {
    ids: Vec<String>,
    pub delete_files: bool,
    /// Delete was clicked: the window waits for the removal, then closes.
    busy: bool,
}

impl DeleteForm {
    pub fn new(ids: Vec<String>, with_files: bool) -> Self {
        Self {
            ids,
            delete_files: with_files,
            busy: false,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "{} download(s) will be removed from the list.",
            self.ids.len()
        )
    }

    /// What to remove, and whether with the files; once.
    pub fn confirm(&mut self) -> Option<(Vec<String>, bool)> {
        if std::mem::replace(&mut self.busy, true) {
            return None;
        }
        Some((self.ids.clone(), self.delete_files))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteAction {
    Confirm,
}

pub fn show(ctx: &egui::Context, form: &mut DeleteForm) -> Shown<DeleteAction> {
    super::show(
        ctx,
        "Delete downloads",
        form,
        |ui, form| {
            let p = palette_of(ui);
            ui.label(RichText::new(form.message()).color(p.text));
            ui.add_space(13.0);
            ui.checkbox(&mut form.delete_files, "Also delete the files from disk");
            ui.add_space(10.0);
            None
        },
        |ui, _| {
            let delete = button(ui, "Delete", ButtonKind::Danger, true);
            if button(ui, "Cancel", ButtonKind::Plain, true) {
                ui.close();
            }
            delete.then_some(DeleteAction::Confirm)
        },
    )
}
