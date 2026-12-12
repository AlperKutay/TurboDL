//! What a collection's backups saved so far, one JSON file per collection (TS `ledger.ts`). The files are the
//! Electron app's: same names, same shape, legacy shapes read.

use std::collections::HashSet;
use std::fs;
use std::hash::BuildHasher;
use std::io;
use std::path::PathBuf;

use indexmap::IndexSet;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::media::{InstagramItem, InstagramMediaKind};
use super::saved::SavedPost;

/// One value per kind of media.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerKind<T> {
    pub image: T,
    pub video: T,
}

impl<T> PerKind<T> {
    pub fn get(&self, kind: InstagramMediaKind) -> &T {
        match kind {
            InstagramMediaKind::Image => &self.image,
            InstagramMediaKind::Video => &self.video,
        }
    }

    pub fn get_mut(&mut self, kind: InstagramMediaKind) -> &mut T {
        match kind {
            InstagramMediaKind::Image => &mut self.image,
            InstagramMediaKind::Video => &mut self.video,
        }
    }
}

/// A set of ids [`post_done`] looks in: a `HashSet`, or the insertion-ordered sets a backup run keeps (its ledger
/// lists ids in the order they came, as the Electron app's do).
pub trait IdSet {
    fn has(&self, id: &str) -> bool;
}

impl<S: BuildHasher> IdSet for HashSet<String, S> {
    fn has(&self, id: &str) -> bool {
        self.contains(id)
    }
}

impl<S: BuildHasher> IdSet for IndexSet<String, S> {
    fn has(&self, id: &str) -> bool {
        self.contains(id)
    }
}

/// What a collection's backups saved so far: item ids only, never addresses (Instagram's expire). "Done" and
/// "reached the end" are kept per kind of media, so a run asking for a kind earlier runs left out goes back through
/// older posts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupLedger {
    pub saved: Vec<String>,
    /// Posts with at least one item that failed; the next run tries them again.
    pub failed_posts: Vec<String>,
    /// Posts Instagram shows only to signed-in visitors, left for a run with a session; not failed.
    pub sign_in_posts: Vec<String>,
    /// Per kind, posts with every item of that kind saved (or none of that kind), by their id: a re-run knows them
    /// before reading their items.
    pub done: PerKind<Vec<String>>,
    /// Per kind, a run asking for it went through to the collection's end.
    pub reached_end: PerKind<bool>,
    /// The last run that recorded anything didn't get to the listing's end (stopped, signed out, slowed down,
    /// failed): Continue goes on with it.
    pub unfinished: bool,
}

/// The items of the kinds asked for.
pub fn wanted_items<'a>(
    post: &'a SavedPost,
    kinds: &[InstagramMediaKind],
) -> Vec<&'a InstagramItem> {
    post.items
        .iter()
        .filter(|item| kinds.contains(&item.kind))
        .collect()
}

/// A carousel child's id, or the post's own for a single photo or video: what the ledger saves it under.
pub fn item_id<'a>(post: &'a SavedPost, item: &'a InstagramItem) -> &'a str {
    item.media_id.as_deref().unwrap_or(&post.id)
}

/// A post is done for `kinds` when it is among the done posts of each of them, or every one of its items of those
/// kinds is saved; a post with items but none of those kinds has nothing to save and is done. A post with no items
/// never is.
pub fn post_done<D: IdSet, S: IdSet>(
    post: &SavedPost,
    kinds: &[InstagramMediaKind],
    done: &PerKind<D>,
    saved: &S,
) -> bool {
    if !kinds.is_empty() && kinds.iter().all(|k| done.get(*k).has(&post.id)) {
        return true;
    }
    !post.items.is_empty()
        && wanted_items(post, kinds)
            .iter()
            .all(|item| saved.has(item_id(post, item)))
}

/// Only after a complete pass for each kind asked, with nothing left failed, may a run stop at the first page it
/// already has; and never after a run that stopped before the listing's end (what is below its last page isn't
/// known).
pub fn allows_early_stop(ledger: &BackupLedger, kinds: &[InstagramMediaKind]) -> bool {
    !kinds.is_empty()
        && kinds.iter().all(|k| *ledger.reached_end.get(*k))
        && ledger.failed_posts.is_empty()
        && !ledger.unfinished
}

/// One JSON file per collection.
#[derive(Debug, Clone)]
pub struct LedgerStore {
    folder: PathBuf,
}

impl LedgerStore {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    /// A missing or unreadable ledger is an empty one; one written before a field existed has it empty. One written
    /// before kinds were kept (`donePosts`, a single `reachedEnd`) counts for photos and videos alike. One written
    /// before `unfinished` is unfinished unless it reached the end for both kinds (what Continue was offered by
    /// then).
    pub fn load(&self, id: &str) -> BackupLedger {
        let data = fs::read_to_string(self.file(id))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(|data| !data.is_null());
        let Some(data) = data else {
            return BackupLedger::default();
        };
        let strings = |v: Option<&Value>| -> Vec<String> {
            v.and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let old_done = match (data.get("done"), data.get("donePosts")) {
            (None, Some(posts)) if posts.is_array() => Some(strings(Some(posts))),
            _ => None,
        };
        let old_end = data.get("reachedEnd").and_then(Value::as_bool);
        let end_of = |kind: &str| {
            old_end.unwrap_or_else(|| {
                data.get("reachedEnd")
                    .and_then(|r| r.get(kind))
                    .and_then(Value::as_bool)
                    == Some(true)
            })
        };
        let reached_end = PerKind {
            image: end_of("image"),
            video: end_of("video"),
        };
        let done_of = |kind: &str| match &old_done {
            Some(posts) => posts.clone(),
            None => strings(data.get("done").and_then(|d| d.get(kind))),
        };
        BackupLedger {
            saved: strings(data.get("saved")),
            failed_posts: strings(data.get("failedPosts")),
            sign_in_posts: strings(data.get("signInPosts")),
            done: PerKind {
                image: done_of("image"),
                video: done_of("video"),
            },
            unfinished: data
                .get("unfinished")
                .and_then(Value::as_bool)
                .unwrap_or(!(reached_end.image && reached_end.video)),
            reached_end,
        }
    }

    /// Writes the ledger at once, through a temp file and a rename, so a crash leaves the old or the new one.
    pub fn save(&self, id: &str, ledger: &BackupLedger) -> io::Result<()> {
        fs::create_dir_all(&self.folder)?;
        let file = self.file(id);
        let mut temp = file.clone().into_os_string();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        let text = serde_json::to_string(ledger).map_err(io::Error::other)?;
        fs::write(&temp, text)?;
        fs::rename(&temp, &file)
    }

    /// Forgets everything backups of it saved; the next backup starts over.
    pub fn remove(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.file(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// `<folder>/<id>.json`, every character but letters, digits, `_` and `-` replaced by `_` (one for each UTF-16
    /// unit, as the Electron app names them).
    fn file(&self, id: &str) -> PathBuf {
        let mut name = String::new();
        for c in id.chars() {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                name.push(c);
            } else {
                name.extend(std::iter::repeat_n('_', c.len_utf16()));
            }
        }
        self.folder.join(format!("{name}.json"))
    }
}
