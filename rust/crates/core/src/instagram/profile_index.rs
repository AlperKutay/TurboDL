//! The backed-up profiles, in one file next to their ledgers (TS `profile-index.ts`; file `instagram-profiles.json`).

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ledger::LedgerStore;
use super::profile::InstagramProfile;

/// A backed-up profile in the Profiles list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileEntry {
    /// The account's number.
    pub id: String,
    pub username: String,
    pub full_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// When its last backup started, ms.
    pub last_run: i64,
    /// Items its backups saved.
    pub saved: usize,
}

/// A row of the file: an entry without what its ledgers say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProfileRecord {
    id: String,
    username: String,
    full_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
    last_run: i64,
}

impl ProfileRecord {
    /// A row with an id, a username and a time; anything else it lacks is empty (as TS reads such a row).
    fn from_value(row: &Value) -> Option<Self> {
        let id = row.get("id")?.as_str()?;
        let username = row.get("username")?.as_str()?;
        let last_run = row.get("lastRun")?.as_f64()?;
        Some(Self {
            id: id.to_string(),
            username: username.to_string(),
            full_name: row
                .get("fullName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            picture: row
                .get("picture")
                .and_then(Value::as_str)
                .map(str::to_string),
            last_run: last_run as i64,
        })
    }
}

/// A profile's backups' ledgers: its posts', its highlights', its tagged posts'.
fn ledger_ids(id: &str) -> [String; 3] {
    [
        format!("profile-{id}"),
        format!("highlights-{id}"),
        format!("tagged-{id}"),
    ]
}

/// The backed-up profiles, in one file next to their ledgers, so the list doesn't open every ledger to name them.
#[derive(Debug, Clone)]
pub struct ProfileIndex {
    file: PathBuf,
    ledgers: LedgerStore,
}

impl ProfileIndex {
    pub fn new(file: impl Into<PathBuf>, ledgers: LedgerStore) -> Self {
        Self {
            file: file.into(),
            ledgers,
        }
    }

    /// Newest run first, with what its backups (posts, highlights and tagged posts) saved.
    pub fn list(&self) -> Vec<ProfileEntry> {
        let mut records = self.load();
        records.sort_by_key(|r| std::cmp::Reverse(r.last_run));
        records
            .into_iter()
            .map(|r| {
                let saved = ledger_ids(&r.id)
                    .iter()
                    .map(|id| self.ledgers.load(id).saved.len())
                    .sum();
                ProfileEntry {
                    id: r.id,
                    username: r.username,
                    full_name: r.full_name,
                    picture: r.picture,
                    last_run: r.last_run,
                    saved,
                }
            })
            .collect()
    }

    /// Adds the profile, or refreshes its name, picture and the time of its last run.
    pub fn record(&self, profile: &InstagramProfile, at: i64) {
        let mut records: Vec<ProfileRecord> = self
            .load()
            .into_iter()
            .filter(|r| r.id != profile.id)
            .collect();
        records.push(ProfileRecord {
            id: profile.id.clone(),
            username: profile.username.clone(),
            full_name: profile.full_name.clone(),
            picture: profile.picture.clone().filter(|p| !p.is_empty()),
            last_run: at,
        });
        self.save(&records);
    }

    /// Forgets the profile and what its backups saved; its files stay.
    pub fn remove(&self, id: &str) -> io::Result<()> {
        let kept: Vec<ProfileRecord> = self.load().into_iter().filter(|r| r.id != id).collect();
        self.save(&kept);
        for ledger in ledger_ids(id) {
            self.ledgers.remove(&ledger)?;
        }
        Ok(())
    }

    fn load(&self) -> Vec<ProfileRecord> {
        let Some(Value::Array(rows)) = fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            return Vec::new();
        };
        rows.iter().filter_map(ProfileRecord::from_value).collect()
    }

    /// Written through a temp file and a rename (the Electron app writes in place); the list is a convenience, the
    /// ledgers are what count, so a failure is not reported.
    fn save(&self, records: &[ProfileRecord]) {
        let _ = (|| -> io::Result<()> {
            let text = serde_json::to_string(records).map_err(io::Error::other)?;
            let mut temp = self.file.clone().into_os_string();
            temp.push(".tmp");
            let temp = PathBuf::from(temp);
            fs::write(&temp, text)?;
            fs::rename(&temp, &self.file)
        })();
    }
}
