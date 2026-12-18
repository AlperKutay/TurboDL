//! What the command reads from the app, kept as the app wrote it: `--json` passes the API's own objects on (TS
//! `JSON.stringify` of what it parsed), so fields this version doesn't know and the app's key order survive, while
//! the text output and the exit codes read the typed value.

use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use turbodl_core::instagram::profile_list::{ProfileListRow, ProfileListView};
use turbodl_core::jobs::model::{Job, JobEvent};

use crate::exit::JobEnd;

/// A value read from the app, with its JSON text.
#[derive(Debug, Clone)]
pub struct Received<T> {
    pub value: T,
    pub raw: Box<RawValue>,
}

impl<T: Serialize> Received<T> {
    /// A value with the text serde writes for it (tests, and what the command builds itself).
    pub fn new(value: T) -> Self {
        let text = serde_json::to_string(&value).expect("a value the API sends can be written");
        let raw = RawValue::from_string(text).expect("serde writes JSON");
        Self { value, raw }
    }
}

impl<T: DeserializeOwned> Received<T> {
    /// The value in a piece of the app's JSON.
    pub fn from_raw(raw: Box<RawValue>) -> serde_json::Result<Self> {
        let value = serde_json::from_str(raw.get())?;
        Ok(Self { value, raw })
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Received<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(d)?;
        Self::from_raw(raw).map_err(serde::de::Error::custom)
    }
}

impl Received<ProfileListView> {
    /// The list's rows, each with its own text.
    pub fn rows(&self) -> Vec<Received<ProfileListRow>> {
        #[derive(Deserialize)]
        struct Rows {
            rows: Vec<Received<ProfileListRow>>,
        }
        match serde_json::from_str::<Rows>(self.raw.get()) {
            Ok(rows) => rows.rows,
            // the typed list read, so its rows do: this is only for a value built by hand
            Err(_) => self.value.rows.iter().cloned().map(Received::new).collect(),
        }
    }
}

/// One line of a job's event stream.
#[derive(Debug, Clone)]
pub struct EventLine {
    /// The line as the app wrote it, without its line break.
    pub text: String,
    /// The event, when it is one this version reads; None for anything else (an event it doesn't know).
    pub event: Option<JobEvent>,
    /// For an `end` line, what its job's code is read from, even when the job isn't one this version reads whole
    /// (a newer app's kind or reason): the stream ends at it all the same, as the TS ends on `type == "end"`.
    pub end: Option<JobEnd>,
}

impl EventLine {
    /// Reads one line; an error when it isn't JSON at all.
    pub fn parse(text: &str) -> serde_json::Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let end = (value.get("type").and_then(Value::as_str) == Some("end")).then(|| {
            let job = value.get("job");
            let text = |key: &str| {
                job.and_then(|j| j.get(key))
                    .and_then(Value::as_str)
                    .map(String::from)
            };
            JobEnd {
                state: text("state").unwrap_or_default(),
                reason: text("reason"),
                limited: job.and_then(|j| j.get("limited")) == Some(&Value::Bool(true)),
            }
        });
        Ok(Self {
            text: text.to_string(),
            event: serde_json::from_str(text).ok(),
            end,
        })
    }

    /// The line the app writes for `event`.
    pub fn from_event(event: &JobEvent) -> Self {
        let text = serde_json::to_string(event).expect("an event can be written");
        Self::parse(&text).expect("serde writes JSON")
    }
}

/// A job as the job list shows it, read by its fields' texts (TS `list` prints `j.id`, `j.state`, `j.kind`, `j.url`
/// whatever they hold), so a newer app's job this version can't read whole still has its row.
#[derive(Debug, Clone)]
pub struct ListedJob {
    pub id: String,
    pub state: String,
    pub kind: String,
    pub url: String,
    pub raw: Box<RawValue>,
}

impl ListedJob {
    pub fn from_raw(raw: Box<RawValue>) -> serde_json::Result<Self> {
        let value: Value = serde_json::from_str(raw.get())?;
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Ok(Self {
            id: text("id"),
            state: text("state"),
            kind: text("kind"),
            url: text("url"),
            raw,
        })
    }

    /// The row of a job this version reads.
    pub fn of(job: &Received<Job>) -> Self {
        Self::from_raw(job.raw.clone()).expect("a job is JSON")
    }
}

impl<'de> Deserialize<'de> for ListedJob {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(d)?;
        Self::from_raw(raw).map_err(serde::de::Error::custom)
    }
}
