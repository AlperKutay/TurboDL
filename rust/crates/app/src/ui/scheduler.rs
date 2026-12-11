//! The Scheduler dialog (`SchedulerModal.tsx`): on or off, the daily start time, an optional stop
//! time and what to do when the scheduled downloads are done.
//!
//! As in the TSX, the fields after "Enable the scheduler" are disabled while it is off, Save
//! sends the whole scheduler to `AppCore::update_settings` and the dialog closes once that
//! answered. The TSX's `<input type="time">` can only hold a time; these are text fields, so a
//! enabled field that doesn't read as one (`H:MM` or `HH:MM`) gets a `--danger` border and holds
//! Save (the TSX has no message for it; core's `normalize_settings` would quietly put the default
//! back). A disabled field is not checked.

use eframe::egui::{self, ComboBox, CornerRadius, RichText, Stroke, StrokeKind};
use serde_json::{Value, json};
use turbodl_core::settings::{AfterAll, SchedulerSettings};

use super::modals::{self, ButtonKind, Shown, button, check, field_label, input, two_columns};
use super::theme::palette_of;

pub const TITLE: &str = "Scheduler";
pub const INTRO: &str =
    "The scheduler starts downloads queued with “Download later” every day at the time you set.";
/// The stop time a scheduler without one offers.
pub const DEFAULT_STOP: &str = "07:00";
/// The after-all choices, in the TSX's order (`AFTER_ALL`).
pub const AFTER_ALL: [(AfterAll, &str); 4] = [
    (AfterAll::None, "Do nothing"),
    (AfterAll::Sleep, "Put the computer to sleep"),
    (AfterAll::Shutdown, "Shut down the computer"),
    (AfterAll::Quit, "Quit TurboDL"),
];

/// A typed time as a time input holds it (`HH:MM`): an hour of one or two digits, two digits of
/// minutes, blanks around ignored.
pub fn normalize_time(text: &str) -> Option<String> {
    let (h, m) = text.trim().split_once(':')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(h) || h.len() > 2 || !digits(m) || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then(|| format!("{h:02}:{m:02}"))
}

fn label_of(after_all: AfterAll) -> &'static str {
    AFTER_ALL
        .iter()
        .find(|(value, _)| *value == after_all)
        .map_or("", |(_, label)| label)
}

/// The dialog's draft (TS `useState` per field).
#[derive(Debug, Clone)]
pub struct SchedulerForm {
    pub enabled: bool,
    pub start: String,
    pub use_stop: bool,
    pub stop: String,
    pub after_all: AfterAll,
    /// What the dialog opened with: a time left unreadable while the scheduler is off is not
    /// checked, and Save then keeps the saved one.
    saved: SchedulerSettings,
    saving: bool,
}

impl SchedulerForm {
    pub fn new(s: &SchedulerSettings) -> Self {
        Self {
            enabled: s.enabled,
            start: s.start_time.clone(),
            use_stop: s.stop_time.is_some(),
            stop: s.stop_time.clone().unwrap_or_else(|| DEFAULT_STOP.into()),
            after_all: s.after_all,
            saved: s.clone(),
            saving: false,
        }
    }

    /// The start time and the after-all choice: `disabled={!enabled}`.
    pub fn start_enabled(&self) -> bool {
        self.enabled
    }

    /// The stop time: `disabled={!enabled || !useStop}`.
    pub fn stop_enabled(&self) -> bool {
        self.enabled && self.use_stop
    }

    pub fn start_valid(&self) -> bool {
        normalize_time(&self.start).is_some()
    }

    pub fn stop_valid(&self) -> bool {
        normalize_time(&self.stop).is_some()
    }

    /// Not while a save runs, nor with an enabled time field that holds no time: only the fields
    /// that are enabled count (the start time with the scheduler on, the stop time when it is
    /// used too), so Save is never held by a field the dialog shows as disabled.
    pub fn can_save(&self) -> bool {
        let start_ok = !self.start_enabled() || self.start_valid();
        let stop_ok = !self.stop_enabled() || self.stop_valid();
        !self.saving && start_ok && stop_ok
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    /// Save: the settings patch (`{ scheduler: { enabled, startTime, stopTime, afterAll } }`),
    /// once; `None` when Save is held.
    pub fn save(&mut self) -> Option<Value> {
        if !self.can_save() {
            return None;
        }
        // a disabled field that holds no time keeps the saved one
        let start = normalize_time(&self.start).unwrap_or_else(|| self.saved.start_time.clone());
        let stop = if self.use_stop {
            normalize_time(&self.stop).or_else(|| self.saved.stop_time.clone())
        } else {
            None
        };
        self.saving = true;
        Some(json!({ "scheduler": {
            "enabled": self.enabled,
            "startTime": start,
            "stopTime": stop,
            "afterAll": self.after_all,
        } }))
    }

    /// The core answered.
    pub fn finish(&mut self) {
        self.saving = false;
    }
}

/// What a click asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerAction {
    Save,
}

pub fn show(ctx: &egui::Context, form: &mut SchedulerForm) -> Shown<SchedulerAction> {
    modals::show(
        ctx,
        TITLE,
        form,
        |ui, form| {
            body(ui, form);
            None
        },
        |ui, form| {
            let save = button(ui, "Save", ButtonKind::Primary, form.can_save());
            if button(ui, "Cancel", ButtonKind::Plain, true) {
                ui.close();
            }
            save.then_some(SchedulerAction::Save)
        },
    )
}

/// A time field `width` wide, named `name`; a `--danger` border while it holds no time.
fn time_input(ui: &mut egui::Ui, value: &mut String, width: f32, name: &str, enabled: bool) {
    let p = palette_of(ui);
    ui.add_enabled_ui(enabled, |ui| {
        let response = input(ui, value, "", width, name);
        if enabled && normalize_time(value).is_none() {
            ui.painter().rect_stroke(
                response.rect,
                CornerRadius::same(7),
                Stroke::new(1.0, p.danger),
                StrokeKind::Inside,
            );
        }
    });
}

fn body(ui: &mut egui::Ui, form: &mut SchedulerForm) {
    let p = palette_of(ui);
    let (start_enabled, stop_enabled) = (form.start_enabled(), form.stop_enabled());
    modals::muted(ui, INTRO);
    ui.add_space(5.0);
    check(ui, &mut form.enabled, "Enable the scheduler");
    let SchedulerForm {
        start,
        use_stop,
        stop,
        ..
    } = form;
    two_columns(
        ui,
        |ui, w| {
            field_label(ui, "Start time");
            time_input(ui, start, w, "Start time", start_enabled);
            ui.add_space(12.0);
        },
        |ui, w| {
            // `.check.inline` inside the field's label
            ui.add_enabled_ui(start_enabled, |ui| {
                ui.checkbox(
                    use_stop,
                    RichText::new("Stop time").size(12.0).color(p.muted),
                );
            });
            ui.add_space(5.0);
            time_input(ui, stop, w, "Stop time", stop_enabled);
            ui.add_space(12.0);
        },
    );
    field_label(ui, "When all scheduled downloads finish");
    let width = ui.available_width();
    ui.add_enabled_ui(start_enabled, |ui| {
        ComboBox::from_id_salt("scheduler-after-all")
            .width(width)
            .selected_text(label_of(form.after_all))
            .show_ui(ui, |ui| {
                for (value, label) in AFTER_ALL {
                    ui.selectable_value(&mut form.after_all, value, label);
                }
            });
    });
    ui.add_space(12.0);
}
