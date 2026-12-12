//! The Saved section's collections, kept between runs (TS `saved-service.ts`; file `instagram-collections.json`).

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use super::saved::SavedCollection;

/// The file's name under the user data folder.
pub const COLLECTIONS_FILE: &str = "instagram-collections.json";

/// The account's collections as last read: `{ "username": …, "list": […] }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionsCache {
    pub username: String,
    pub list: Vec<SavedCollection>,
}

/// The collections file; signing out empties it (`{}`).
#[derive(Debug, Clone)]
pub struct CollectionsFile {
    file: PathBuf,
}

impl CollectionsFile {
    /// `<user data dir>/instagram-collections.json`.
    pub fn in_dir(user_data_dir: impl Into<PathBuf>) -> Self {
        Self::new(user_data_dir.into().join(COLLECTIONS_FILE))
    }

    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self { file: file.into() }
    }

    /// None when the file is missing, unreadable or has no username and list (a signed-out `{}`). A list entry that
    /// is not a collection is left out.
    pub fn read(&self) -> Option<CollectionsCache> {
        let data: Value = serde_json::from_str(&fs::read_to_string(&self.file).ok()?).ok()?;
        let username = data.get("username")?.as_str()?.to_string();
        let list = data
            .get("list")?
            .as_array()?
            .iter()
            .filter_map(|c| serde_json::from_value(c.clone()).ok())
            .collect();
        Some(CollectionsCache { username, list })
    }

    /// Written through a temp file and a rename (the Electron app writes in place).
    pub fn write(&self, username: &str, list: &[SavedCollection]) -> io::Result<()> {
        self.put(
            &serde_json::to_string(&CollectionsView { username, list })
                .map_err(io::Error::other)?,
        )
    }

    /// Signing out: `{}`.
    pub fn clear(&self) -> io::Result<()> {
        self.put("{}")
    }

    fn put(&self, text: &str) -> io::Result<()> {
        let mut temp = self.file.clone().into_os_string();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        fs::write(&temp, text)?;
        fs::rename(&temp, &self.file)
    }
}

#[derive(Serialize)]
struct CollectionsView<'a> {
    username: &'a str,
    list: &'a [SavedCollection],
}
