//! What a profile backup saves, and profile names (TS `options.ts`).

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use super::json::js_trim;
use super::links::{InstagramLink, is_username, parse_instagram_link};
use super::media::InstagramMediaKind;

pub const MEDIA_KINDS: [InstagramMediaKind; 2] =
    [InstagramMediaKind::Image, InstagramMediaKind::Video];

/// What a profile backup saves: which parts of the account, and which kinds of media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSaveOptions {
    pub posts: bool,
    pub highlights: bool,
    pub tagged: bool,
    pub photos: bool,
    pub videos: bool,
}

pub const DEFAULT_SAVE_OPTIONS: ProfileSaveOptions = ProfileSaveOptions {
    posts: true,
    highlights: true,
    tagged: true,
    photos: true,
    videos: true,
};

impl Default for ProfileSaveOptions {
    fn default() -> Self {
        DEFAULT_SAVE_OPTIONS
    }
}

/// Whether backups can save tagged posts at all.
pub const TAGGED_AVAILABLE: bool = true;

/// A job's options (TS `api.ts` `JobOptions`): each applies only to the kinds it makes sense for. A client's options
/// are read by hand with `api::parse_job_request` (its checks and texts), never by serde: serde would take a request it
/// should refuse.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<bool>,
    /// Save the profile's posts (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posts: Option<bool>,
    /// Save the posts it is tagged in (default false; needs a session).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagged: Option<bool>,
    /// Save photos (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photos: Option<bool>,
    /// Save videos (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub videos: Option<bool>,
    /// A profile's highlights without its posts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights_only: Option<bool>,
    /// Saved: the collections to back up, by name (any case) or id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collections: Option<Vec<String>>,
    /// Saved: every collection of the account's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_collections: Option<bool>,
    /// A video page or stream: its sound only, as MP3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    /// A video page or stream: the tallest picture to take, in pixels (1 to 100 000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    /// A profile: list its posts instead of downloading them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posts_only: Option<bool>,
    /// A profile: the list stops at the first post taken at or before this time (ISO 8601, as `toISOString` writes
    /// it); up to 3 older posts at the top are still listed, as they may be pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// A profile: at most this many posts (1 to 100 000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// A profile's posts a client already holds, by code: they are listed as known and not read again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<Vec<String>>,
}

pub fn media_kinds(photos: bool, videos: bool) -> Vec<InstagramMediaKind> {
    let mut kinds = Vec::new();
    if photos {
        kinds.push(InstagramMediaKind::Image);
    }
    if videos {
        kinds.push(InstagramMediaKind::Video);
    }
    kinds
}

/// None when a backup can start with these options; otherwise the reason it cannot.
pub fn save_options_problem(o: &ProfileSaveOptions) -> Option<&'static str> {
    if !o.posts && !o.highlights && !o.tagged {
        return Some("Pick at least one of posts, highlights and tagged posts.");
    }
    if !o.photos && !o.videos {
        return Some("Pick photos, videos or both.");
    }
    None
}

/// What a backup really does: tagged posts only with a session and while they are available.
pub fn effective_save_options(o: &ProfileSaveOptions, signed_in: bool) -> ProfileSaveOptions {
    ProfileSaveOptions {
        tagged: o.tagged && signed_in && TAGGED_AVAILABLE,
        ..*o
    }
}

/// The job options for these save options: only what differs from a profile job's defaults (posts, photos and
/// videos on; highlights and tagged off).
pub fn save_job_options(o: &ProfileSaveOptions) -> JobOptions {
    JobOptions {
        posts: (!o.posts).then_some(false),
        highlights: o.highlights.then_some(true),
        tagged: o.tagged.then_some(true),
        photos: (!o.photos).then_some(false),
        videos: (!o.videos).then_some(false),
        ..JobOptions::default()
    }
}

/// The username in a profile link or in what was typed (`@` or not), lowercased; None for anything else.
pub fn profile_name(text: &str) -> Option<String> {
    let typed = js_trim(text);
    let scheme = |prefix: &str| {
        typed
            .as_bytes()
            .get(..prefix.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
    };
    if scheme("http://") || scheme("https://") {
        return match parse_instagram_link(typed)? {
            InstagramLink::Profile { username } => Some(username),
            _ => None,
        };
    }
    let name = typed.strip_prefix('@').unwrap_or(typed);
    is_username(name).then(|| name.to_lowercase())
}

/// What `encodeURIComponent` leaves as it is: letters, digits and `-_.!~*'()`.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// JavaScript's `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    utf8_percent_encode(text, URI_COMPONENT).to_string()
}

/// The link to a profile's page.
pub fn profile_url(name: &str) -> String {
    format!("https://www.instagram.com/{}/", encode_uri_component(name))
}
