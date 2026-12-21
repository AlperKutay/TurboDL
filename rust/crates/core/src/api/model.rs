//! What the API's clients read and send besides jobs (TS `api.ts`: `ApiInfo`, `ApiFile`, `ApiLaunch`,
//! `InstagramLoginResult`, `ListRequest`, `API_FEATURES`). Fields left unset are left out of the JSON, as in TS;
//! `ApiFile::port` is the exception: it is `null` while the port is taken.

use serde::{Deserialize, Serialize};

use crate::instagram::options::TAGGED_AVAILABLE;
use crate::instagram::profile_list::ListWait;

/// `GET /v1/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiInfo {
    pub app: String,
    pub version: String,
    pub api: u32,
    /// The account the app is signed in to, as far as it knows it (TS writes this shape inline; it is the login
    /// result's).
    pub instagram: InstagramLoginResult,
    /// What this app version can do beyond the base API, so clients can tell.
    pub features: Vec<String>,
}

/// The features this version reports in [`ApiInfo::features`]; `telegram` only when the app has a Telegram bot.
pub fn api_features(telegram: bool) -> Vec<String> {
    let mut features = vec!["posts", "profileOptions", "lists"];
    if TAGGED_AVAILABLE {
        features.push("tagged");
    }
    // `GET /v1/instagram/profiles/<username>`
    features.push("profile");
    if telegram {
        features.push("telegram");
    }
    features.into_iter().map(String::from).collect()
}

/// The command that starts the app in the background.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiLaunch {
    pub file: String,
    pub args: Vec<String>,
}

/// Contents of `api.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiFile {
    pub api: u32,
    pub version: String,
    /// `null` while the port is taken.
    pub port: Option<u16>,
    /// The app's own message while `port` is null (the port is taken); absent while the port is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub token: String,
    pub launch: ApiLaunch,
}

/// `POST /v1/instagram/login`'s answer, and `ApiInfo::instagram`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramLoginResult {
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// A list's save options as a client sends them (TS `Partial<ProfileSaveOptions>`): what it leaves out takes the
/// list defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posts: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagged: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photos: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub videos: Option<bool>,
}

/// What a client sends to start the profile list (`POST /v1/lists`); what it leaves out takes the list defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRequest {
    /// 1 to 1000 profiles: names, `@names` or profile links.
    pub profiles: Vec<String>,
    /// Posts, highlights and photos and videos on, tagged off, unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ListOptions>,
    /// Minutes between profiles, default 2 to 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<ListWait>,
    /// Default "API list".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}
