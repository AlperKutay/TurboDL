//! Media detection helpers (TS `packages/shared/src/media.ts`).

pub mod cookies;
pub mod dash;
pub mod hls;
mod js;
pub mod mux;
pub mod new_download;
pub mod process;
pub mod quality;
pub mod resolve;
pub mod stream_task;
pub mod tools;
pub mod ytdlp;
pub mod ytdlp_process;
pub mod ytdlp_task;

use url::Url;

use crate::categories::{extension_from_mime, get_extension};
use crate::model::{MediaItem, MediaKind};

const HLS_TYPES: [&str; 4] = [
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
    "audio/mpegurl",
    "audio/x-mpegurl",
];
const DASH_TYPES: [&str; 1] = ["application/dash+xml"];
const SEGMENT_TYPES: [&str; 2] = ["video/mp2t", "video/iso.segment"];
const SEGMENT_EXTENSIONS: [&str; 8] = ["ts", "m4s", "m4f", "cmfv", "cmfa", "aac", "vtt", "key"];
const FILE_EXTENSIONS: [&str; 12] = [
    "mp4", "webm", "mkv", "mov", "m4v", "flv", "mp3", "m4a", "ogg", "opus", "wav", "flac",
];
const AUDIO_EXTENSIONS: [&str; 6] = ["mp3", "m4a", "ogg", "opus", "wav", "flac"];
const IGNORED_HOSTS: [&str; 1] = ["googlevideo.com"];

pub const MIN_MEDIA_FILE_SIZE: u64 = 512 * 1024;
pub const MAX_MEDIA_PER_TAB: usize = 30;

/// A response the browser saw: what `classify_media` looks at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaResponseInfo {
    pub url: String,
    pub content_type: Option<String>,
    pub size: Option<u64>,
}

pub fn classify_media(info: &MediaResponseInfo) -> Option<MediaKind> {
    let url = Url::parse(&info.url).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str().unwrap_or("");
    if IGNORED_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")))
    {
        return None;
    }
    let ext = get_extension(url.path());
    let content_type = info
        .content_type
        .as_deref()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if HLS_TYPES.contains(&content_type.as_str()) || ext == "m3u8" {
        return Some(MediaKind::Hls);
    }
    if DASH_TYPES.contains(&content_type.as_str()) || ext == "mpd" {
        return Some(MediaKind::Dash);
    }
    if SEGMENT_EXTENSIONS.contains(&ext.as_str()) || SEGMENT_TYPES.contains(&content_type.as_str())
    {
        return None;
    }
    let looks_media = content_type.starts_with("video/")
        || content_type.starts_with("audio/")
        || FILE_EXTENSIONS.contains(&ext.as_str());
    if !looks_media {
        return None;
    }
    if info.size.is_some_and(|size| size < MIN_MEDIA_FILE_SIZE) {
        return None;
    }
    Some(MediaKind::File)
}

/// Adds `item` last (dropping an earlier entry with the same URL) and keeps the newest `max`.
pub fn add_media_item(list: Vec<MediaItem>, item: MediaItem, max: usize) -> Vec<MediaItem> {
    let mut next: Vec<MediaItem> = list.into_iter().filter(|m| m.url != item.url).collect();
    next.push(item);
    if next.len() > max {
        next.drain(..next.len() - max);
    }
    next
}

pub fn describe_media(item: &MediaItem) -> String {
    match item.kind {
        MediaKind::Hls => return "HLS stream".to_string(),
        MediaKind::Dash => return "DASH stream".to_string(),
        MediaKind::File => {}
    }
    let mut ext = Url::parse(&item.url)
        .map(|u| get_extension(u.path()))
        .unwrap_or_default();
    if ext.is_empty() {
        ext = extension_from_mime(item.content_type.as_deref()).to_string();
    }
    let audio = item
        .content_type
        .as_deref()
        .is_some_and(|t| t.starts_with("audio/"))
        || AUDIO_EXTENSIONS.contains(&ext.as_str());
    let label = if audio { "Audio file" } else { "Video file" };
    if ext.is_empty() {
        label.to_string()
    } else {
        format!("{label} ({ext})")
    }
}
