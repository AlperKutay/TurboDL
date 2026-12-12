//! Where Instagram's files go under the downloads folder (TS `folders.ts`).

use std::path::{Path, PathBuf};

use super::media::InstagramItem;
use crate::filename::sanitize_filename;

/// `<base_dir>/Instagram`: single links' and Saved picks' items when they aren't kept per account.
pub fn instagram_folder(base_dir: &Path) -> PathBuf {
    base_dir.join("Instagram")
}

/// `<base_dir>/Instagram/<username>`: an account's posts, picked or backed up.
pub fn account_folder(base_dir: &Path, username: &str) -> PathBuf {
    instagram_folder(base_dir).join(sanitize_filename(username))
}

/// An account's highlights: under its folder, or beside it (`<username> · Highlights`) when not kept per account.
pub fn highlights_folder(base_dir: &Path, username: &str, by_account: bool) -> PathBuf {
    if by_account {
        account_folder(base_dir, username).join("Highlights")
    } else {
        instagram_folder(base_dir).join(sanitize_filename(&format!("{username} · Highlights")))
    }
}

/// The posts an account is tagged in: under its folder, or beside it (`<username> · Tagged`) when not kept per
/// account.
pub fn tagged_folder(base_dir: &Path, username: &str, by_account: bool) -> PathBuf {
    if by_account {
        account_folder(base_dir, username).join("Tagged")
    } else {
        instagram_folder(base_dir).join(sanitize_filename(&format!("{username} · Tagged")))
    }
}

/// What decides where one picked item goes.
pub struct ItemPlace<'a> {
    pub base_dir: &'a Path,
    pub by_account: bool,
    pub highlight: bool,
}

/// Where one picked item goes: its account's folder (its highlights' for a highlight's stories) when kept per
/// account, else `default_dir`.
pub fn item_folder(default_dir: &Path, item: &InstagramItem, place: &ItemPlace) -> PathBuf {
    let owner = item.owner.as_deref().filter(|o| !o.is_empty());
    match owner {
        Some(owner) if place.by_account => {
            if place.highlight {
                highlights_folder(place.base_dir, owner, true)
            } else {
                account_folder(place.base_dir, owner)
            }
        }
        _ => default_dir.to_path_buf(),
    }
}
