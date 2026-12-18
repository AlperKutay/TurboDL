//! What the app shows of the bot (TS `packages/shared/src/telegram.ts`: `TelegramState`, `TelegramStatus`,
//! `TelegramPairResult`, `chatIdProblem`), in camelCase with unset fields left out, and the parts of the Telegram Bot
//! API objects the bot reads (TS `telegram/types.ts`), in Telegram's snake_case. The token is never in any of these.
//!
//! The Bot API objects are read tolerantly: unknown fields are ignored, a chat's type is plain text, and the kinds of
//! update the bot never acts on (`edited_message`, `channel_post`) are kept as raw JSON, so a field, a chat type or
//! an odd sibling Telegram sends never makes an update unreadable.
//!
//! Deliberately required, because Telegram always sends them and the bot can do nothing safe without them:
//! `Update.update_id`; a message's `message_id` and `chat` (with the chat's `id`); a callback query's `id` and `from`
//! (with the user's `id`); a document's `file_id`. Everything else is optional. An update missing a required field
//! doesn't read as an [`Update`]: the bot loop parses each update on its own (the client hands them over as JSON)
//! and moves its offset past one that doesn't read, so it is ignored and never holds up the others.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// How long a pairing code is valid, in ms.
pub const PAIRING_MS: i64 = 10 * 60 * 1000;

/// Why a value is not a chat id (TS `chatIdProblem`).
pub const CHAT_ID_PROBLEM: &str = "A chat id is a whole number above 0.";

/// None for a positive safe integer (as JavaScript reads the JSON: `42.0` and `1e3` are whole numbers); otherwise
/// why it is not a chat id.
pub fn chat_id_problem(value: &Value) -> Option<&'static str> {
    match crate::settings::valid_chat_id(Some(value)) {
        Some(_) => None,
        None => Some(CHAT_ID_PROBLEM),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TelegramState {
    Off,
    NoToken,
    Connecting,
    Ok,
    TokenRejected,
    TokenUnreadable,
    Conflict,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramPairing {
    pub code: String,
    /// Epoch ms, the app's clock.
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramStatus {
    pub state: TelegramState,
    /// A token is loaded, or a token file is there but can't be read.
    pub token_set: bool,
    /// The bot's @name, once Telegram told it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<String>,
    /// The bound chat; `null` until a chat is paired.
    pub chat_id: Option<u64>,
    pub enabled: bool,
    /// Only while a pairing is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<TelegramPairing>,
    /// When a chat last paired with the bot (epoch ms, the app's clock); kept until the app quits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<i64>,
    /// The running bot's last problem, scrubbed of the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What a pairing request gives (TS `({ok: true; bot?} & TelegramPairing) | {ok: false; error}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramPairResult {
    Paired {
        bot: Option<String>,
        pairing: TelegramPairing,
    },
    Refused {
        error: String,
    },
}

/// Why a token change didn't go through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenChangeError {
    /// The app's refusal (TS `{ok: false, error}`): the API answers 400 with it, the window shows it.
    Refused(String),
    /// The change itself failed (TS: its promise rejected): the API answers 500 with the text, the window says it
    /// couldn't change the bot. Scrubbed of the token.
    Failed(String),
}

/// [`TelegramPairResult`] on the wire: one flat object told apart by `ok`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairResultWire {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Serialize for TelegramPairResult {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Paired { bot, pairing } => PairResultWire {
                ok: true,
                bot: bot.clone(),
                code: Some(pairing.code.clone()),
                expires_at: Some(pairing.expires_at),
                error: None,
            },
            Self::Refused { error } => PairResultWire {
                ok: false,
                bot: None,
                code: None,
                expires_at: None,
                error: Some(error.clone()),
            },
        };
        wire.serialize(s)
    }
}

impl<'de> Deserialize<'de> for TelegramPairResult {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let wire = PairResultWire::deserialize(d)?;
        if !wire.ok {
            let error = wire.error.ok_or_else(|| D::Error::missing_field("error"))?;
            return Ok(Self::Refused { error });
        }
        let code = wire.code.ok_or_else(|| D::Error::missing_field("code"))?;
        let expires_at = wire
            .expires_at
            .ok_or_else(|| D::Error::missing_field("expiresAt"))?;
        Ok(Self::Paired {
            bot: wire.bot,
            pairing: TelegramPairing { code, expires_at },
        })
    }
}

// The Bot API objects (Telegram's own field names).

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgChat {
    /// Negative for groups and channels.
    pub id: i64,
    /// `private`, `group`, `supergroup` or `channel`.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub chat_type: Option<String>,
}

impl TgChat {
    /// A one-to-one chat with a user.
    pub fn is_private(&self) -> bool {
        self.chat_type.as_deref() == Some("private")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgUser {
    pub id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgDocument {
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgMessage {
    pub message_id: i64,
    /// Unix seconds; not used by the bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<i64>,
    pub chat: TgChat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<TgUser>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<TgDocument>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgCallbackQuery {
    pub id: String,
    pub from: TgUser,
    /// The message the button was on; Telegram leaves it out when the message is too old.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<TgMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<TgMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_query: Option<TgCallbackQuery>,
    /// Never acted on: kept as it came, so its shape can't make the update unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_message: Option<Value>,
    /// Never acted on, as `edited_message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_post: Option<Value>,
}

/// One button under a message. `callback_data` is at most 64 bytes (UTF-8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineButton {
    pub text: String,
    pub callback_data: String,
}

impl InlineButton {
    pub fn new(text: impl Into<String>, callback_data: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            callback_data: callback_data.into(),
        }
    }
}

/// Rows of buttons.
pub type Keyboard = Vec<Vec<InlineButton>>;
