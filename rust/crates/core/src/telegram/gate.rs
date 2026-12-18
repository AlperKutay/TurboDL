//! Who the bot listens to (TS `telegram/gate.ts`): only the bound private chat, and from any private chat only
//! `/start <code>` while a pairing waits. Everything else gets no reply at all.

use std::sync::LazyLock;

use regex::Regex;

use super::types::{TgMessage, Update};
use crate::instagram::json::js_trim;

/// An update from the bound chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerUpdate {
    Message(TgMessage),
    Press {
        /// The callback query's id, to answer it.
        id: String,
        chat_id: i64,
        /// The message the button was on.
        message_id: i64,
        data: String,
    },
}

/// Only updates from the bound private chat; for presses the presser must be that chat's user too.
pub fn owner_update(update: &Update, chat_id: Option<u64>) -> Option<OwnerUpdate> {
    // a private chat's id is the user's: positive, and the settings hold only positive ids
    let bound = i64::try_from(chat_id?).ok()?;
    if let Some(message) = &update.message {
        return (message.chat.is_private() && message.chat.id == bound)
            .then(|| OwnerUpdate::Message(message.clone()));
    }
    let press = update.callback_query.as_ref()?;
    let origin = press.message.as_ref()?;
    let data = press.data.as_ref()?;
    (origin.chat.is_private() && origin.chat.id == bound && press.from.id == bound).then(|| {
        OwnerUpdate::Press {
            id: press.id.clone(),
            chat_id: bound,
            message_id: origin.message_id,
            data: data.clone(),
        }
    })
}

/// A chat that sent a pairing code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingStart {
    pub chat_id: i64,
    pub code: String,
}

/// `/^\/start(?:@\w+)?\s+(\d{6})\s*$/i` as JavaScript reads it: `\w` and `\d` in ASCII, `\s` its own whitespace
/// (which Rust's `\s` doesn't quite match), and no Unicode case folding.
static START: LazyLock<Regex> = LazyLock::new(|| {
    let space = r"[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";
    Regex::new(&format!(
        r"^/[sS][tT][aA][rR][tT](?:@[A-Za-z0-9_]+)?{space}+([0-9]{{6}}){space}*$"
    ))
    .expect("valid regex")
});

/// "/start 123456" or "/start@bot 123456" from any private chat.
pub fn pairing_start(update: &Update) -> Option<PairingStart> {
    let message = update.message.as_ref()?;
    if !message.chat.is_private() {
        return None;
    }
    let text = message.text.as_deref().filter(|t| !t.is_empty())?;
    let code = START.captures(js_trim(text))?.get(1)?.as_str().to_string();
    Some(PairingStart {
        chat_id: message.chat.id,
        code,
    })
}
