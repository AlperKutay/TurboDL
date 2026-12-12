//! A picked item as the download manager takes it (TS `item-download.ts`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::files::instagram_extension;
use super::folders::{ItemPlace, item_folder};
use super::media::{InstagramItem, InstagramMediaKind};
use crate::filename::sanitize_filename;
use crate::model::{Category, DownloadKind, NewDownload};

/// Where and under which names a batch of picked items goes.
pub struct ItemTarget {
    pub default_dir: PathBuf,
    pub base_dir: PathBuf,
    pub by_account: bool,
    pub highlight: bool,
    /// Names an item that has no id of its own: `<fallback>-<n>`.
    pub fallback: String,
    pub page_url: String,
    /// The user agent the CDN is asked with; none when empty.
    pub agent: String,
}

/// One picked Instagram item as the manager takes it: its account's folder, named by Instagram's id, the CDN's
/// headers.
pub fn item_download(item: &InstagramItem, index: usize, t: &ItemTarget) -> NewDownload {
    let name = match &item.media_id {
        Some(id) => id.clone(),
        None => format!("{}-{}", t.fallback, index + 1),
    };
    let mut headers = BTreeMap::new();
    headers.insert(
        "Referer".to_string(),
        "https://www.instagram.com/".to_string(),
    );
    if !t.agent.is_empty() {
        headers.insert("User-Agent".to_string(), t.agent.clone());
    }
    let dir = item_folder(
        &t.default_dir,
        item,
        &ItemPlace {
            base_dir: &t.base_dir,
            by_account: t.by_account,
            highlight: t.highlight,
        },
    );
    NewDownload {
        kind: DownloadKind::Http,
        url: item.url.clone(),
        page_url: Some(t.page_url.clone()),
        filename: sanitize_filename(&format!("{name}.{}", instagram_extension(item))),
        dir: dir.to_string_lossy().into_owned(),
        category: match item.kind {
            InstagramMediaKind::Video => Category::Video,
            InstagramMediaKind::Image => Category::Images,
        },
        size: None,
        resumable: true,
        headers,
        ytdlp: None,
        stream: None,
    }
}
