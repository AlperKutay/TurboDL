//! What the command reads from the app, kept as the app wrote it: `--json` passes the API's own objects on (TS
//! `JSON.stringify` of what it parsed), so fields this version doesn't know and the app's key order survive, while
//! the text output and the exit codes read the typed value.

use serde::de::{DeserializeOwned, Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use turbodl_core::instagram::profile_list::{ProfileListRow, ProfileListView};
use turbodl_core::jobs::model::JobEvent;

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
}

impl EventLine {
    /// Reads one line; an error when it isn't JSON at all.
    pub fn parse(text: &str) -> serde_json::Result<Self> {
        serde_json::from_str::<IgnoredAny>(text)?;
        Ok(Self {
            text: text.to_string(),
            event: serde_json::from_str(text).ok(),
        })
    }

    /// The line the app writes for `event`.
    pub fn from_event(event: &JobEvent) -> Self {
        Self {
            text: serde_json::to_string(event).expect("an event can be written"),
            event: Some(event.clone()),
        }
    }
}
