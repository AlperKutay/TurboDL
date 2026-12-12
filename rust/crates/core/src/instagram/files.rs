//! A picked item's file extension (TS `files.ts`).

use url::Url;

use super::media::{InstagramItem, InstagramMediaKind};
use crate::categories::get_extension;

/// A photo's or video's extension, from its address (Instagram serves .jpg, .webp, .heic, .mp4). An address that
/// does not parse has none, so the kind's default.
pub fn instagram_extension(item: &InstagramItem) -> String {
    let ext = Url::parse(&item.url)
        .map(|u| get_extension(u.path()))
        .unwrap_or_default();
    match item.kind {
        InstagramMediaKind::Video => {
            if ext == "mp4" || ext == "mov" {
                ext
            } else {
                "mp4".to_string()
            }
        }
        InstagramMediaKind::Image => {
            if ["jpg", "jpeg", "png", "webp", "heic"].contains(&ext.as_str()) {
                ext
            } else {
                "jpg".to_string()
            }
        }
    }
}
