//! Settings' Telegram section (`TelegramSection.tsx`): the bot on or off, its token, the chat it answers and its
//! state. It saves through its own calls (never the dialog's Save, whose patch has no `telegram` field), one at a
//! time; the first click of a frame wins. It keeps no token: the field is emptied (its undo history too) as the call
//! that takes its text goes, or at Cancel, and neither the field nor a call shows the token in its `Debug` text or to
//! screen readers.
//!
//! Beyond the TSX: [`PREVIEW_NOTE`] (D-T4, shown until the switch from the Electron app: [`preview_note`]), and the
//! chat field also refuses ids past 2^53 - 1 itself, in the service's words.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, RichText};
use turbodl_core::instagram::json::js_trim;
use turbodl_core::telegram::types::{CHAT_ID_PROBLEM, TelegramState, TelegramStatus};

use super::modals::{self, ButtonKind, button, check, error_text, field_label, input};
use super::theme::palette_of;
use crate::cli_install::INSTALL_CLI_COMMAND;

pub const HEADING: &str = "Telegram";
pub const ENABLE: &str = "Enable the Telegram bot";
pub const NOTE: &str =
    "Create a bot with @BotFather in Telegram, paste its token here, then pair your chat.";
/// Not in the TSX (D-T4): the preview and the Electron app keep their own bot settings until the switch.
pub const PREVIEW_NOTE: &str = "Preview: use a separate test bot until the switch from the Electron app. Two \
                                apps on one bot token get in each other's way: Telegram lets only one of them \
                                read its messages, and the chat may be answered twice.";
/// [`PREVIEW_NOTE`] until the switch from the Electron app: the same switch that lets the command line be installed
/// ([`INSTALL_CLI_COMMAND`]), so the cutover takes the note away.
pub fn preview_note() -> Option<&'static str> {
    (!INSTALL_CLI_COMMAND).then_some(PREVIEW_NOTE)
}

pub const TOKEN_LABEL: &str = "Bot token";
pub const CHAT_LABEL: &str = "Chat";
pub const SAVE_TOKEN: &str = "Save token";
pub const CANCEL: &str = "Cancel";
pub const REPLACE: &str = "Replace";
pub const REMOVE: &str = "Remove";
pub const UNPAIR: &str = "Unpair";
pub const BIND: &str = "Bind";
pub const PAIR: &str = "Pair";
/// What a call that failed (TS: threw) shows.
pub const COULD_NOT_CHANGE: &str = "Couldn't change the Telegram bot.";

/// The largest chat id JavaScript reads exactly.
const MAX_CHAT_ID: f64 = 9_007_199_254_740_991.0;

/// `statusLine`: "Connected as @bot." while connected, otherwise the state in words.
pub fn status_line(status: &TelegramStatus) -> String {
    let text = match status.state {
        TelegramState::Ok => {
            return format!("Connected as @{}.", status.bot.as_deref().unwrap_or("bot"));
        }
        TelegramState::Off => "Off.",
        TelegramState::NoToken => "No bot token yet.",
        TelegramState::Connecting => "Connecting…",
        TelegramState::TokenRejected => "Telegram rejected the token.",
        TelegramState::TokenUnreadable => "TurboDL couldn't read the saved token. Save it again.",
        TelegramState::Conflict => "Another program is using this bot's token.",
        TelegramState::Offline => "Can't reach Telegram; trying again.",
    };
    text.to_string()
}

/// The saved token's line: "Saved", with the bot's @name once known.
pub fn saved_line(status: &TelegramStatus) -> String {
    match status.bot.as_deref().filter(|bot| !bot.is_empty()) {
        Some(bot) => format!("Saved (@{bot})"),
        None => "Saved".to_string(),
    }
}

pub fn bound_line(chat_id: u64) -> String {
    format!("Bound to {chat_id}")
}

/// What to send the bot while a pairing is open (no chat bound yet, the code not run out at `now_ms`), in the TSX's
/// words (`@your bot` before the bot knows its name).
pub fn pairing_line(status: &TelegramStatus, now_ms: i64) -> Option<String> {
    let pairing = status
        .pairing
        .as_ref()
        .filter(|_| status.chat_id.is_none())?;
    (pairing.expires_at > now_ms).then(|| {
        format!(
            "Send /start {} to @{} in Telegram.",
            pairing.code,
            status.bot.as_deref().unwrap_or("your bot")
        )
    })
}

/// What a click asks of the app.
#[derive(Clone, PartialEq, Eq)]
pub enum TelegramCall {
    Enabled(bool),
    /// None removes the token.
    Token(Option<String>),
    /// None unbinds the chat.
    Chat(Option<i64>),
    Pair,
}

impl fmt::Debug for TelegramCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Enabled(on) => f.debug_tuple("Enabled").field(on).finish(),
            Self::Token(token) => f
                .debug_tuple("Token")
                .field(&token.as_ref().map(|_| "…"))
                .finish(),
            Self::Chat(id) => f.debug_tuple("Chat").field(id).finish(),
            Self::Pair => f.write_str("Pair"),
        }
    }
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramAnswer {
    Done,
    /// The app's refusal, shown as it is.
    Refused(String),
    /// The call failed (TS: it threw): [`COULD_NOT_CHANGE`].
    Failed,
}

/// What a call that worked also does to the section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    Nothing,
    /// The token was saved: the field goes away.
    StopReplacing,
    /// The chat was bound: its field is emptied.
    ClearChat,
}

/// The section's own state.
#[derive(Clone, Default)]
pub struct TelegramForm {
    /// The token field's text, until Save token takes it.
    pub token: String,
    /// The chat id field's text.
    pub chat: String,
    replacing: bool,
    busy: bool,
    error: String,
    after: Option<After>,
}

impl fmt::Debug for TelegramForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelegramForm")
            .field("token", &if self.token.is_empty() { "" } else { "…" })
            .field("chat", &self.chat)
            .field("replacing", &self.replacing)
            .field("busy", &self.busy)
            .field("error", &self.error)
            .finish()
    }
}

impl TelegramForm {
    pub fn new() -> Self {
        Self::default()
    }

    /// A call is running: the buttons are off.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn is_replacing(&self) -> bool {
        self.replacing
    }

    /// The last call's error, or what was wrong with the chat id.
    pub fn error(&self) -> &str {
        &self.error
    }

    /// The token field shows while there is no token, or one is being replaced.
    pub fn shows_token_field(&self, status: &TelegramStatus) -> bool {
        !status.token_set || self.replacing
    }

    pub fn replace(&mut self) {
        self.replacing = true;
    }

    /// Cancel: the saved token stays, what was typed goes.
    pub fn cancel_replace(&mut self) {
        self.replacing = false;
        self.token.clear();
    }

    fn start(&mut self, call: TelegramCall, after: After) -> Option<TelegramCall> {
        if self.busy {
            return None;
        }
        self.busy = true;
        self.after = Some(after);
        Some(call)
    }

    pub fn set_enabled(&mut self, on: bool) -> Option<TelegramCall> {
        self.start(TelegramCall::Enabled(on), After::Nothing)
    }

    /// Save token: the trimmed text, taken out of the field as the call goes.
    pub fn save_token(&mut self) -> Option<TelegramCall> {
        let value = js_trim(&self.token).to_string();
        if value.is_empty() || self.busy {
            return None;
        }
        self.token.clear();
        self.start(TelegramCall::Token(Some(value)), After::StopReplacing)
    }

    pub fn remove_token(&mut self) -> Option<TelegramCall> {
        self.start(TelegramCall::Token(None), After::Nothing)
    }

    /// Bind: the typed id (`Number(...)` of it), or the chat id problem.
    pub fn bind(&mut self) -> Option<TelegramCall> {
        let text = js_trim(&self.chat);
        // Bind is off without text, and while a call runs
        if text.is_empty() || self.busy {
            return None;
        }
        let id = text
            .parse::<f64>()
            .ok()
            .filter(|id| id.is_finite() && id.fract() == 0.0 && *id >= 1.0 && *id <= MAX_CHAT_ID);
        let Some(id) = id else {
            self.error = CHAT_ID_PROBLEM.to_string();
            return None;
        };
        self.start(TelegramCall::Chat(Some(id as i64)), After::ClearChat)
    }

    pub fn unpair(&mut self) -> Option<TelegramCall> {
        self.start(TelegramCall::Chat(None), After::Nothing)
    }

    pub fn pair(&mut self) -> Option<TelegramCall> {
        self.start(TelegramCall::Pair, After::Nothing)
    }

    /// The app answered the call.
    pub fn answered(&mut self, answer: TelegramAnswer) {
        self.busy = false;
        let after = self.after.take().unwrap_or(After::Nothing);
        match answer {
            TelegramAnswer::Done => {
                self.error.clear();
                match after {
                    After::Nothing => {}
                    After::StopReplacing => self.replacing = false,
                    After::ClearChat => self.chat.clear(),
                }
            }
            TelegramAnswer::Refused(error) => self.error = error,
            TelegramAnswer::Failed => self.error = COULD_NOT_CHANGE.to_string(),
        }
    }
}

/// Milliseconds since 1970: what a pairing code's end compares with.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Clears a text field's undo history (egui keeps every text a field held, a password's too, in memory).
fn forget_typing(ctx: &egui::Context, id: egui::Id) {
    if let Some(mut state) = egui::text_edit::TextEditState::load(ctx, id) {
        state.clear_undoer();
        state.store(ctx, id);
    }
}

/// A `.field-row`: the input takes what the buttons (drawn right to left) leave.
fn field_row(
    ui: &mut egui::Ui,
    buttons: impl FnOnce(&mut egui::Ui),
    field: impl FnOnce(&mut egui::Ui, f32),
) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            buttons(ui);
            let width = ui.available_width();
            field(ui, width);
        });
    });
}

/// A `.field-row` of a text and its buttons, left to right.
fn text_row(ui: &mut egui::Ui, text: &str, buttons: impl FnOnce(&mut egui::Ui)) {
    let p = palette_of(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(text).color(p.text));
        buttons(ui);
    });
}

/// Draws the section; what was clicked is the call to make.
pub fn section(
    ui: &mut egui::Ui,
    form: &mut TelegramForm,
    status: &TelegramStatus,
) -> Option<TelegramCall> {
    let p = palette_of(ui);
    let mut call = None;
    let busy = form.is_busy();

    let mut enabled = status.enabled;
    ui.add_enabled_ui(!busy, |ui| check(ui, &mut enabled, ENABLE));
    if enabled != status.enabled {
        call = call.take().or_else(|| form.set_enabled(enabled));
    }
    // `.field-note`: under its box
    modals::muted(ui, NOTE);
    if let Some(note) = preview_note() {
        modals::muted(ui, note);
    }

    let width = ui.available_width();
    ui.add_space(4.0);
    Frame::new()
        .fill(p.panel_2)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(width - 24.0);
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
            if form.shows_token_field(status) {
                field_label(ui, TOKEN_LABEL);
                let replacing = form.is_replacing();
                let can_save = !busy && !js_trim(&form.token).is_empty();
                let (mut save, mut cancel, mut field) = (false, false, None);
                field_row(
                    ui,
                    |ui| {
                        if replacing && button(ui, CANCEL, ButtonKind::Plain, !busy) {
                            cancel = true;
                        }
                        save = button(ui, SAVE_TOKEN, ButtonKind::Plain, can_save);
                    },
                    |ui, width| {
                        field = Some(
                            modals::password_input(ui, &mut form.token, width, TOKEN_LABEL).id,
                        );
                    },
                );
                if save {
                    call = call.take().or_else(|| form.save_token());
                }
                if cancel {
                    form.cancel_replace();
                }
                // what was typed must not come back with Ctrl+Z
                if let Some(id) = field.filter(|_| form.token.is_empty() && (save || cancel)) {
                    forget_typing(ui.ctx(), id);
                }
            } else {
                let (mut replace, mut remove) = (false, false);
                text_row(ui, &saved_line(status), |ui| {
                    replace = button(ui, REPLACE, ButtonKind::Plain, !busy);
                    remove = button(ui, REMOVE, ButtonKind::Plain, !busy);
                });
                if replace {
                    form.replace();
                }
                if remove {
                    call = call.take().or_else(|| form.remove_token());
                }
            }
            ui.add_space(12.0);

            match status.chat_id {
                Some(chat_id) => {
                    let mut unpair = false;
                    text_row(ui, &bound_line(chat_id), |ui| {
                        unpair = button(ui, UNPAIR, ButtonKind::Plain, !busy);
                    });
                    if unpair {
                        call = call.take().or_else(|| form.unpair());
                    }
                }
                None => {
                    field_label(ui, CHAT_LABEL);
                    let can_bind = !busy && !js_trim(&form.chat).is_empty();
                    let can_pair = !busy && status.token_set;
                    let (mut bind, mut pair) = (false, false);
                    field_row(
                        ui,
                        |ui| {
                            pair = button(ui, PAIR, ButtonKind::Plain, can_pair);
                            bind = button(ui, BIND, ButtonKind::Plain, can_bind);
                        },
                        |ui, width| {
                            input(ui, &mut form.chat, "", width, CHAT_LABEL);
                        },
                    );
                    if bind {
                        call = call.take().or_else(|| form.bind());
                    }
                    if pair {
                        call = call.take().or_else(|| form.pair());
                    }
                    let now = now_ms();
                    if let Some(line) = pairing_line(status, now) {
                        ui.add_space(8.0);
                        modals::muted(ui, &line);
                        // the line goes once the code runs out
                        if let Some(pairing) = &status.pairing {
                            let left = u64::try_from(pairing.expires_at - now).unwrap_or(0);
                            ui.ctx()
                                .request_repaint_after(std::time::Duration::from_millis(left + 50));
                        }
                    }
                }
            }
            ui.add_space(12.0);
            modals::muted(ui, &status_line(status));
            if !form.error().is_empty() {
                error_text(ui, form.error());
            }
        });
    ui.add_space(8.0);
    call
}
