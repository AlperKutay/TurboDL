//! What the bot keeps between runs, `<userData>/telegram-state.json` (TS `telegram/state.ts`), in the TS shape so the
//! file carries over. It is read as the TS `isBotStateFile` reads it: numbers as JavaScript sees them (`2.0` is a
//! whole number), the flags only ever `true`, unknown fields ignored; anything else is not a state file, and the
//! store then starts from [`EMPTY_STATE`].

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Largest integer a JavaScript number holds exactly (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A job the bot started and still shows a progress message for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenJob {
    pub job_id: String,
    pub chat_id: i64,
    pub message_id: i64,
    /// The job's kind as the API names it (`file`, `instagramProfile`, …); any text, as in TS.
    pub kind: String,
    pub label: String,
    /// The job has ended and its last words were on their way: a restart must not call it unfinished.
    #[serde(skip_serializing_if = "is_false")]
    pub ended: bool,
    /// The job got as far as a file or some progress: a link job's download is then in the app's list and resumes
    /// there.
    #[serde(skip_serializing_if = "is_false")]
    pub started: bool,
}

/// The list message in the chat, and whether the bot still follows the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListMessage {
    pub chat_id: i64,
    pub message_id: i64,
    pub active: bool,
}

/// What the bot keeps between runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotStateFile {
    /// The bot the state belongs to; another bot starts from scratch.
    pub bot_id: Option<i64>,
    /// The next getUpdates offset: updates below it are handled.
    pub offset: i64,
    pub jobs: Vec<OpenJob>,
    pub list: Option<ListMessage>,
}

pub const EMPTY_STATE: BotStateFile = BotStateFile {
    bot_id: None,
    offset: 0,
    jobs: Vec::new(),
    list: None,
};

impl Default for BotStateFile {
    fn default() -> Self {
        EMPTY_STATE
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// JS `Number.isSafeInteger`.
fn safe_int(v: Option<&Value>) -> Option<i64> {
    let n = v?.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER).then_some(n as i64)
}

/// An optional flag: absent, or `true` (anything else is refused).
fn flag(v: Option<&Value>) -> Option<bool> {
    match v {
        None => Some(false),
        Some(Value::Bool(true)) => Some(true),
        Some(_) => None,
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    v?.as_str().map(String::from)
}

impl OpenJob {
    fn from_json(v: &Map<String, Value>) -> Option<Self> {
        Some(Self {
            job_id: text(v.get("jobId"))?,
            chat_id: safe_int(v.get("chatId"))?,
            message_id: safe_int(v.get("messageId"))?,
            kind: text(v.get("kind"))?,
            label: text(v.get("label"))?,
            ended: flag(v.get("ended"))?,
            started: flag(v.get("started"))?,
        })
    }
}

impl BotStateFile {
    /// The state in `v`, or None when `v` is not a state file (TS `isBotStateFile`).
    pub fn from_json(v: &Value) -> Option<Self> {
        let v = v.as_object()?;
        let bot_id = match v.get("botId")? {
            Value::Null => None,
            id => Some(safe_int(Some(id))?),
        };
        let offset = safe_int(v.get("offset")).filter(|n| *n >= 0)?;
        let jobs = v
            .get("jobs")?
            .as_array()?
            .iter()
            .map(|j| OpenJob::from_json(j.as_object()?))
            .collect::<Option<Vec<_>>>()?;
        let list = match v.get("list")? {
            Value::Null => None,
            list => {
                let list = list.as_object()?;
                Some(ListMessage {
                    chat_id: safe_int(list.get("chatId"))?,
                    message_id: safe_int(list.get("messageId"))?,
                    active: list.get("active")?.as_bool()?,
                })
            }
        };
        Some(Self {
            bot_id,
            offset,
            jobs,
            list,
        })
    }
}

/// Whether `v` is a bot state file (TS `isBotStateFile`).
pub fn is_bot_state_file(v: &Value) -> bool {
    BotStateFile::from_json(v).is_some()
}

impl<'de> Deserialize<'de> for BotStateFile {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Self::from_json(&v).ok_or_else(|| D::Error::custom("not a Telegram bot state file"))
    }
}
