//! Add URL (`AddUrlModal.tsx`) and how the main window opens it (`MainWindow.tsx`): the toolbar
//! button pre-fills a link found on the clipboard, and Ctrl/⌘+V with no text field focused opens
//! it with the pasted link and checks it at once.

use eframe::egui::{self, Event};

use super::{ButtonKind, Shown, button, error_text, field, muted};

/// TS `HTTP_LINK`: `/^https?:\/\/\S+$/i`.
pub fn is_http_link(text: &str) -> bool {
    let after = |scheme: &str| {
        text.get(..scheme.len())
            .filter(|head| head.eq_ignore_ascii_case(scheme))
            .map(|_| &text[scheme.len()..])
    };
    let Some(rest) = after("https://").or_else(|| after("http://")) else {
        return false;
    };
    // JS `\s` is Unicode white space plus the BOM
    !rest.is_empty() && !rest.chars().any(|c| c.is_whitespace() || c == '\u{feff}')
}

/// TS `clipboardUrl`: the clipboard's text when it is an http(s) link, else "". `text` is what
/// the clipboard held (`None` when it couldn't be read).
pub fn clipboard_url(text: Option<&str>) -> String {
    let text = text.unwrap_or_default().trim();
    if is_http_link(text) {
        text.to_string()
    } else {
        String::new()
    }
}

/// The paste handler of `MainWindow.tsx`: an http(s) link pasted this frame while no text field
/// has the keyboard. (The caller skips it while a dialog is open.)
pub fn pasted_link(ctx: &egui::Context) -> Option<String> {
    if ctx.text_edit_focused() {
        return None;
    }
    ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            Event::Paste(text) => Some(text.trim())
                .filter(|t| is_http_link(t))
                .map(str::to_string),
            _ => None,
        })
    })
}

/// The dialog's state.
#[derive(Debug, Clone)]
pub struct AddUrlForm {
    pub url: String,
    pub error: Option<String>,
    busy: bool,
    /// Opened by a paste: the link is checked without a click, once.
    auto_submit: bool,
    /// The address field took the keyboard (TS `autoFocus`).
    focused: bool,
}

impl AddUrlForm {
    pub fn new(url: String, auto_submit: bool) -> Self {
        Self {
            url,
            error: None,
            busy: false,
            auto_submit,
            focused: false,
        }
    }

    /// The link is being checked.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn can_submit(&self) -> bool {
        !self.busy && !self.url.trim().is_empty()
    }

    pub fn submit_label(&self) -> &'static str {
        if self.busy { "Checking…" } else { "Add" }
    }

    /// The address to check, when the Add button is enabled; the form waits for [`Self::finish`].
    pub fn submit(&mut self) -> Option<String> {
        if !self.can_submit() {
            return None;
        }
        self.busy = true;
        self.error = None;
        Some(self.url.clone())
    }

    /// The pasted link, the first time it is asked for.
    pub fn auto_submit(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.auto_submit) || self.url.is_empty() {
            return None;
        }
        self.submit()
    }

    /// The core's answer: `true` when the dialog closes (the link was taken), else the error is
    /// shown.
    pub fn finish(&mut self, result: Result<(), String>) -> bool {
        self.busy = false;
        match result {
            Ok(()) => true,
            Err(err) => {
                self.error = Some(err);
                false
            }
        }
    }
}

/// What a click asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddUrlAction {
    Submit,
}

/// The help line under the field. TS's first sentence (a video page opens the quality window) is
/// left out: there are no video downloads in this build. "⌘V" reads "Cmd+V": egui's fonts have no
/// ⌘ glyph.
pub const HELP: &str = "In the main window, Ctrl+V (Cmd+V on Mac) adds the copied link directly.";

pub fn show(ctx: &egui::Context, form: &mut AddUrlForm) -> Shown<AddUrlAction> {
    super::show(
        ctx,
        "Add URL",
        form,
        |ui, form| {
            let focus = !std::mem::replace(&mut form.focused, true);
            let input = field(ui, "Download address", &mut form.url, "https://…", focus);
            if let Some(error) = &form.error {
                error_text(ui, error);
            }
            muted(ui, HELP);
            input.submit.then_some(AddUrlAction::Submit)
        },
        |ui, form| {
            let add = button(
                ui,
                form.submit_label(),
                ButtonKind::Primary,
                form.can_submit(),
            );
            if button(ui, "Cancel", ButtonKind::Plain, true) {
                ui.close();
            }
            add.then_some(AddUrlAction::Submit)
        },
    )
}
