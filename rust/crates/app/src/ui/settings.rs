//! Settings (`SettingsModal.tsx`): the Downloads, Browser (with the extension install box),
//! Instagram, Telegram ([`super::telegram_section`], which saves through its own calls), Command line and System
//! sections. Until cutover the Command line section says the command comes after the switch from the Electron app
//! ([`crate::cli_install::INSTALL_CLI_COMMAND`]).
//!
//! As in the TSX the dialog edits a draft of the settings it opened with, and Save sends it to
//! `AppCore::update_settings` and closes once that answered; Cancel, Escape or the backdrop drop
//! it. The TSX has no messages of its own for bad values: the number fields go through
//! `Number(...)` and core's `normalize_settings` clamps them (connections 1–16, downloads 1–10,
//! port 1024–65535) and drops extensions it can't take. The patch holds only the fields whose
//! value changed, so a field the dialog doesn't show never goes back stale.

use std::path::PathBuf;

use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, vec2};
use serde_json::{Map, Value};
use turbodl_core::settings::Settings;
use turbodl_core::telegram::types::TelegramStatus;

use super::fonts;
use super::modals::{
    self, ButtonKind, Shown, button, check, error_text, field_label, input, link_button, text_area,
    two_columns,
};
use super::telegram_section::{self, TelegramCall, TelegramForm};
use super::theme::palette_of;
use crate::cli_install::{self, CliStatus};

/// Chromium browsers load the extension folder from their extensions page: `(address, browsers)`.
pub const EXTENSION_PAGES: [(&str, &str); 3] = [
    ("chrome://extensions", "(Chrome, Brave, Vivaldi, Arc)"),
    ("edge://extensions", "(Edge)"),
    ("opera://extensions", "(Opera)"),
];

/// The Command line section's texts (TSX).
pub const CLI_INSTALL: &str = "Install command line tool";
pub const CLI_INSTALL_NOTE: &str = "Adds the turbodl command to your PATH.";
pub const CLI_REMOVE: &str = "Remove";
/// Linux, when `~/.local/bin` isn't on the PATH (TSX `cli.onPath === false`); the TSX shows the `export` in code.
pub const LOCAL_BIN_NOTE: &str = "~/.local/bin isn't on your PATH yet. Log out and back in: most systems add it at \
                                  login once it exists. If turbodl still isn't found, add export \
                                  PATH=\"$HOME/.local/bin:$PATH\" to ~/.profile.";
const LOCAL_BIN_CODE: &str = "export PATH=\"$HOME/.local/bin:$PATH\"";
const HELP_CODE: &str = "turbodl --help";

/// What the TSX says once the command is installed (`turbodl --help` in code there).
pub fn cli_installed_note(location: &str) -> String {
    format!(
        "The turbodl command is installed ({location}). Open a new terminal and run {HELP_CODE}."
    )
}

/// What the Command line section shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliView<'a> {
    /// The status isn't read yet: nothing (TS `cli` null).
    Reading,
    /// Not from this app: the note.
    Unsupported(&'static str),
    /// The install button and its note.
    Install,
    /// Where it went, the `~/.local/bin` note when that isn't on the PATH, and Remove.
    Installed { location: &'a str, path_note: bool },
}

pub const TITLE: &str = "Settings";
/// `<Modal width={620}>`.
pub const WIDTH: f32 = 620.0;
/// The dialog's header, footer and body padding: the body scrolls within the rest of the window
/// (`.modal`'s `max-height: calc(100vh - 40px)`, `.modal-body`'s `overflow-y: auto`).
const CHROME: f32 = 40.0 + 130.0;

/// The footer's note.
pub fn version_note(version: &str) -> String {
    format!("TurboDL {version}")
}

/// What Save asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum SaveRequest {
    /// A save is running.
    Busy,
    /// Nothing changed: the dialog just closes.
    Unchanged,
    /// The changed fields, camelCase as in settings.json; the dialog waits for
    /// [`SettingsForm::finish`].
    Patch(Value),
}

/// The dialog's draft: the settings it shows, as their fields hold them.
#[derive(Debug, Clone)]
pub struct SettingsForm {
    /// The settings the dialog opened with (TS `useState(settings)`).
    initial: Settings,
    pub base_dir: String,
    pub max_connections: String,
    pub max_concurrent: String,
    pub confirm_before_download: bool,
    pub notify_on_complete: bool,
    pub capture_enabled: bool,
    pub watch_clipboard: bool,
    /// `captureExtensions.join(" ")`.
    pub extensions: String,
    /// `Math.round(minCaptureSize / 1024)`.
    pub min_kb: String,
    pub bridge_port: String,
    pub launch_at_login: bool,
    pub close_to_tray: bool,
    pub instagram_by_account: bool,
    saving: bool,
    picking: bool,
    /// "Install the browser extension…" is running.
    installing: bool,
    /// What the last install answered: the folder to load in the browser, or why not.
    install: Option<Result<PathBuf, String>>,
    /// The command line tool's status (TS `cli`), its last error and whether a change runs.
    cli: Option<CliStatus>,
    cli_error: String,
    cli_busy: bool,
    /// The Telegram section (never part of Save's patch).
    pub telegram: TelegramForm,
}

/// `Math.round(bytes / 1024)`.
fn kb_text(bytes: u64) -> String {
    ((bytes as f64 / 1024.0) + 0.5).floor().to_string()
}

/// `Number(text)` of a number input: a browser reads "" for text it can't parse, and
/// `Number("")` is 0.
fn js_number(text: &str) -> f64 {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

fn number(n: f64) -> Value {
    serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// `extensions.split(/[\s,;]+/).filter(Boolean)`.
fn split_extensions(text: &str) -> Vec<Value> {
    text.split(|c: char| c.is_whitespace() || c == '\u{feff}' || c == ',' || c == ';')
        .filter(|part| !part.is_empty())
        .map(|part| Value::String(part.to_string()))
        .collect()
}

impl SettingsForm {
    pub fn new(settings: &Settings) -> Self {
        Self {
            initial: settings.clone(),
            base_dir: settings.base_dir.clone(),
            max_connections: settings.max_connections.to_string(),
            max_concurrent: settings.max_concurrent.to_string(),
            confirm_before_download: settings.confirm_before_download,
            notify_on_complete: settings.notify_on_complete,
            capture_enabled: settings.capture_enabled,
            watch_clipboard: settings.watch_clipboard,
            extensions: settings.capture_extensions.join(" "),
            min_kb: kb_text(settings.min_capture_size),
            bridge_port: settings.bridge_port.to_string(),
            launch_at_login: settings.launch_at_login,
            close_to_tray: settings.close_to_tray,
            instagram_by_account: settings.instagram_by_account,
            saving: false,
            picking: false,
            installing: false,
            install: None,
            cli: None,
            cli_error: String::new(),
            cli_busy: false,
            telegram: TelegramForm::new(),
        }
    }

    /// The command line tool's status arrived (TS `setCli`).
    pub fn cli_read(&mut self, status: CliStatus) {
        self.cli = Some(status);
    }

    pub fn cli_view(&self) -> CliView<'_> {
        match &self.cli {
            None => CliView::Reading,
            Some(cli) if !cli.supported => CliView::Unsupported(cli_install::unsupported_note()),
            Some(cli) if !cli.installed => CliView::Install,
            Some(cli) => CliView::Installed {
                location: &cli.location,
                path_note: cli.on_path == Some(false),
            },
        }
    }

    pub fn cli_error(&self) -> &str {
        &self.cli_error
    }

    /// Install or Remove: true when a change is to start (not while one runs).
    pub fn start_cli_change(&mut self) -> bool {
        !std::mem::replace(&mut self.cli_busy, true)
    }

    pub fn is_cli_busy(&self) -> bool {
        self.cli_busy
    }

    /// The change answered, with the status afterwards (TS `changeCli`).
    pub fn cli_changed(&mut self, result: Result<(), String>, status: CliStatus) {
        self.cli_busy = false;
        self.cli_error = result.err().unwrap_or_default();
        self.cli = Some(status);
    }

    /// The install button: true when an install is to start (not while one runs).
    pub fn start_install(&mut self) -> bool {
        !std::mem::replace(&mut self.installing, true)
    }

    pub fn is_installing(&self) -> bool {
        self.installing
    }

    /// The install answered (TS `setInstall`): the steps, or the error, replace the last ones.
    pub fn installed(&mut self, result: Result<PathBuf, String>) {
        self.installing = false;
        self.install = Some(result);
    }

    pub fn install_result(&self) -> Option<&Result<PathBuf, String>> {
        self.install.as_ref()
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    /// The fields that differ from what the dialog opened with (a text field compares its text,
    /// so an untouched rounded KB value changes nothing).
    fn patch(&self) -> Map<String, Value> {
        let i = &self.initial;
        let mut patch = Map::new();
        let mut text = |key: &str, now: &str, then: String, value: &dyn Fn(&str) -> Value| {
            if now != then {
                patch.insert(key.to_string(), value(now));
            }
        };
        text("baseDir", &self.base_dir, i.base_dir.clone(), &|t| {
            Value::String(t.to_string())
        });
        text(
            "maxConnections",
            &self.max_connections,
            i.max_connections.to_string(),
            &|t| number(js_number(t)),
        );
        text(
            "maxConcurrent",
            &self.max_concurrent,
            i.max_concurrent.to_string(),
            &|t| number(js_number(t)),
        );
        text(
            "captureExtensions",
            &self.extensions,
            i.capture_extensions.join(" "),
            &|t| Value::Array(split_extensions(t)),
        );
        text(
            "minCaptureSize",
            &self.min_kb,
            kb_text(i.min_capture_size),
            &|t| number(js_number(t).max(0.0) * 1024.0),
        );
        text(
            "bridgePort",
            &self.bridge_port,
            i.bridge_port.to_string(),
            &|t| number(js_number(t)),
        );
        for (key, now, then) in [
            (
                "confirmBeforeDownload",
                self.confirm_before_download,
                i.confirm_before_download,
            ),
            (
                "notifyOnComplete",
                self.notify_on_complete,
                i.notify_on_complete,
            ),
            ("captureEnabled", self.capture_enabled, i.capture_enabled),
            ("watchClipboard", self.watch_clipboard, i.watch_clipboard),
            ("launchAtLogin", self.launch_at_login, i.launch_at_login),
            ("closeToTray", self.close_to_tray, i.close_to_tray),
            (
                "instagramByAccount",
                self.instagram_by_account,
                i.instagram_by_account,
            ),
        ] {
            if now != then {
                patch.insert(key.to_string(), Value::Bool(now));
            }
        }
        patch
    }

    /// Save: the changed fields, once.
    pub fn save(&mut self) -> SaveRequest {
        if self.saving {
            return SaveRequest::Busy;
        }
        let patch = self.patch();
        if patch.is_empty() {
            return SaveRequest::Unchanged;
        }
        self.saving = true;
        SaveRequest::Patch(Value::Object(patch))
    }

    /// The core answered.
    pub fn finish(&mut self) {
        self.saving = false;
    }

    /// Browse…: the folder to start the picker in, unless one is open already.
    pub fn start_pick(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.picking, true) {
            return None;
        }
        Some(self.base_dir.clone())
    }

    pub fn is_picking(&self) -> bool {
        self.picking
    }

    /// The picker's answer (`None`: cancelled).
    pub fn picked(&mut self, folder: Option<PathBuf>) {
        self.picking = false;
        if let Some(folder) = folder {
            self.base_dir = folder.to_string_lossy().into_owned();
        }
    }
}

/// What a click asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsAction {
    Save,
    Browse,
    /// "Install the browser extension…".
    Install,
    /// A page address's Copy.
    CopyAddress(&'static str),
    /// The "Releases page" link.
    OpenReleases,
    /// "Install command line tool".
    InstallCli,
    /// The command line tool's Remove.
    RemoveCli,
    /// The Telegram section's call.
    Telegram(TelegramCall),
}

pub fn show(
    ctx: &egui::Context,
    form: &mut SettingsForm,
    version: &str,
    telegram: &TelegramStatus,
) -> Shown<SettingsAction> {
    modals::show_sized(
        ctx,
        TITLE,
        WIDTH,
        form,
        |ui, form| {
            let height = (ui.ctx().content_rect().height() - CHROME).max(120.0);
            // a bar that shows there is more below, as `overflow-y: auto` does (egui's floating
            // bars hide until hovered)
            ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
            ScrollArea::vertical()
                .max_height(height)
                .auto_shrink([false, true])
                .show(ui, |ui| body(ui, form, telegram))
                .inner
        },
        |ui, form| {
            let save = button(ui, "Save", ButtonKind::Primary, !form.is_saving());
            if button(ui, "Cancel", ButtonKind::Plain, true) {
                ui.close();
            }
            // `.footer-note`: pushed to the left
            let p = palette_of(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(
                    RichText::new(version_note(version))
                        .size(11.5)
                        .color(p.muted),
                );
            });
            save.then_some(SettingsAction::Save)
        },
    )
}

/// `.modal-body h3`: 13px, bold, `--accent`, 14 above and 10 below.
fn heading(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.add_space(14.0);
    ui.label(RichText::new(text).font(fonts::bold(13.0)).color(p.accent));
    ui.add_space(10.0);
}

/// A `.field` with an input `width` wide, 12 below.
fn text_field(ui: &mut egui::Ui, label: &str, value: &mut String, width: f32) {
    field_label(ui, label);
    input(ui, value, "", width, label);
    ui.add_space(12.0);
}

/// `.install-box`: the install button and, after an install, the error or the steps to load the
/// copy in the browser (`.steps`, `.pages`, `.path`), then the Firefox note.
fn install_box(ui: &mut egui::Ui, form: &SettingsForm) -> Option<SettingsAction> {
    let p = palette_of(ui);
    let mut action = None;
    let width = ui.available_width();
    ui.add_space(4.0);
    Frame::new()
        .fill(p.panel_2)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(width - 24.0);
            if button(
                ui,
                "Install the browser extension…",
                ButtonKind::Plain,
                !form.is_installing(),
            ) {
                action = Some(SettingsAction::Install);
            }
            match form.install_result() {
                Some(Err(error)) => {
                    ui.add_space(8.0);
                    error_text(ui, error);
                }
                Some(Ok(folder)) => {
                    if let Some(copy) = steps(ui, folder) {
                        action = Some(copy);
                    }
                }
                None => {}
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(
                    RichText::new("Firefox: install the TurboDL add-on (.xpi) from the ")
                        .color(p.muted),
                );
                if link_button(ui, "Releases page") {
                    action = Some(SettingsAction::OpenReleases);
                }
                ui.label(RichText::new(".").color(p.muted));
            });
        });
    ui.add_space(8.0);
    action
}

/// `ol.steps`: what to do with the installed copy. The TSX's last line (the extension starts
/// TurboDL by itself) is left out until the native host is on.
fn steps(ui: &mut egui::Ui, folder: &std::path::Path) -> Option<SettingsAction> {
    let p = palette_of(ui);
    let mut action = None;
    let step = |ui: &mut egui::Ui, number: u32, text: &str| {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(20.0);
            ui.label(RichText::new(format!("{number}. {text}")).color(p.text));
        });
        ui.add_space(4.0);
    };
    ui.add_space(10.0);
    step(ui, 1, "Open your browser's extensions page:");
    // `.steps .pages`: 18 in, 4 above and below
    ui.add_space(4.0);
    for (address, browsers) in EXTENSION_PAGES {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(20.0 + 18.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new("•").color(p.text));
            ui.label(RichText::new(address).monospace().color(p.text));
            ui.label(RichText::new(browsers).color(p.text));
            if link_button(ui, "Copy") {
                action = Some(SettingsAction::CopyAddress(address));
            }
        });
        ui.add_space(4.0);
    }
    step(ui, 2, "Turn on “Developer mode”.");
    step(ui, 3, "Click “Load unpacked” and choose this folder:");
    // `.steps .path`: no number, monospace, selectable
    ui.horizontal_wrapped(|ui| {
        ui.add_space(20.0);
        ui.add(
            egui::Label::new(
                RichText::new(folder.to_string_lossy())
                    .monospace()
                    .color(p.text),
            )
            .selectable(true)
            .wrap(),
        );
    });
    ui.add_space(4.0);
    action
}

/// A muted line with one part in code (the TSX's `<code>`).
fn muted_with_code(ui: &mut egui::Ui, before: &str, code: &str, after: &str) {
    let p = palette_of(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(RichText::new(before).color(p.muted));
        ui.label(RichText::new(code).monospace().color(p.text));
        ui.label(RichText::new(after).color(p.muted));
    });
    ui.add_space(8.0);
}

/// The Command line section's `.install-box`.
fn cli_box(ui: &mut egui::Ui, form: &SettingsForm) -> Option<SettingsAction> {
    let p = palette_of(ui);
    let mut action = None;
    let width = ui.available_width();
    ui.add_space(4.0);
    Frame::new()
        .fill(p.panel_2)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(width - 24.0);
            match form.cli_view() {
                CliView::Reading => {}
                CliView::Unsupported(note) => modals::muted(ui, note),
                CliView::Install => {
                    if button(ui, CLI_INSTALL, ButtonKind::Plain, !form.is_cli_busy()) {
                        action = Some(SettingsAction::InstallCli);
                    }
                    ui.add_space(8.0);
                    modals::muted(ui, CLI_INSTALL_NOTE);
                }
                CliView::Installed {
                    location,
                    path_note,
                } => {
                    let note = cli_installed_note(location);
                    let (before, after) = note.split_once(HELP_CODE).unwrap_or((&note, ""));
                    muted_with_code(ui, before, HELP_CODE, after);
                    if path_note {
                        let (before, after) = LOCAL_BIN_NOTE
                            .split_once(LOCAL_BIN_CODE)
                            .unwrap_or((LOCAL_BIN_NOTE, ""));
                        muted_with_code(ui, before, LOCAL_BIN_CODE, after);
                    }
                    if button(ui, CLI_REMOVE, ButtonKind::Plain, !form.is_cli_busy()) {
                        action = Some(SettingsAction::RemoveCli);
                    }
                }
            }
            if !form.cli_error().is_empty() {
                ui.add_space(8.0);
                error_text(ui, form.cli_error());
            }
        });
    ui.add_space(8.0);
    action
}

fn body(
    ui: &mut egui::Ui,
    form: &mut SettingsForm,
    telegram: &TelegramStatus,
) -> Option<SettingsAction> {
    let mut action = None;
    ui.spacing_mut().item_spacing = vec2(8.0, 0.0);

    heading(ui, "Downloads");
    let folder = "Download folder (files are sorted into subfolders by type)";
    field_label(ui, folder);
    // `.field-row`: the input takes what the button leaves (one row high: a right-to-left
    // layout straight in the body would take all of its height)
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if button(ui, "Browse…", ButtonKind::Plain, !form.is_picking()) {
                action = Some(SettingsAction::Browse);
            }
            input(ui, &mut form.base_dir, "", ui.available_width(), folder);
        });
    });
    ui.add_space(12.0);
    two_columns(
        ui,
        |ui, w| {
            text_field(
                ui,
                "Connections per file (1–16)",
                &mut form.max_connections,
                w,
            )
        },
        |ui, w| {
            text_field(
                ui,
                "Simultaneous downloads (1–10)",
                &mut form.max_concurrent,
                w,
            )
        },
    );
    check(
        ui,
        &mut form.confirm_before_download,
        "Show a confirmation window before downloading",
    );
    check(
        ui,
        &mut form.notify_on_complete,
        "Notify when a download finishes",
    );

    heading(ui, "Browser");
    check(ui, &mut form.capture_enabled, "Capture browser downloads");
    check(
        ui,
        &mut form.watch_clipboard,
        "Capture copied download links (extensions above)",
    );
    let extensions = "File extensions to capture";
    field_label(ui, extensions);
    text_area(
        ui,
        &mut form.extensions,
        3,
        ui.available_width(),
        extensions,
    );
    ui.add_space(12.0);
    two_columns(
        ui,
        |ui, w| text_field(ui, "Minimum file size (KB)", &mut form.min_kb, w),
        |ui, w| text_field(ui, "Extension connection port", &mut form.bridge_port, w),
    );
    if let Some(install) = install_box(ui, form) {
        action = action.or(Some(install));
    }

    heading(ui, "Instagram");
    check(
        ui,
        &mut form.instagram_by_account,
        "Put Instagram downloads in a folder per account",
    );
    // `.field-note`: under its box
    modals::muted(
        ui,
        "Instagram › account (its highlights in Instagram › account › Highlights). Off: single \
         links and Saved picks go to Instagram.",
    );

    heading(ui, telegram_section::HEADING);
    if let Some(call) = telegram_section::section(ui, &mut form.telegram, telegram) {
        action = action.or(Some(SettingsAction::Telegram(call)));
    }

    heading(ui, "Command line");
    // the first click of a frame wins (a Telegram call already on its way is kept)
    if let Some(cli) = cli_box(ui, form) {
        action = action.or(Some(cli));
    }

    heading(ui, "System");
    check(
        ui,
        &mut form.launch_at_login,
        "Start TurboDL when the computer starts",
    );
    check(
        ui,
        &mut form.close_to_tray,
        "Keep running in the system tray when the window is closed",
    );
    action
}
