//! Data model shared with the Electron app: what `state.json` and the bridge carry.
//! JSON is camelCase and must round-trip what the TypeScript app writes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Video,
    Music,
    Programs,
    Archives,
    Documents,
    Images,
    Other,
}

impl Category {
    /// Display order (TS `CATEGORY_ORDER`).
    pub const ALL: [Category; 7] = [
        Category::Video,
        Category::Music,
        Category::Programs,
        Category::Archives,
        Category::Documents,
        Category::Images,
        Category::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Video => "Video",
            Category::Music => "Music",
            Category::Programs => "Programs",
            Category::Archives => "Archives",
            Category::Documents => "Documents",
            Category::Images => "Images",
            Category::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadStatus {
    Queued,
    Scheduled,
    Downloading,
    Paused,
    Completed,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadKind {
    Http,
    Ytdlp,
    Stream,
}

/// Byte range `[start, end]` (end inclusive); `received` counts bytes written from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub received: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRecord {
    pub id: String,
    pub kind: DownloadKind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    pub filename: String,
    pub dir: String,
    pub category: Category,
    pub size: Option<u64>,
    pub received: u64,
    pub status: DownloadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub resumable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    pub segments: Vec<Segment>,
    /// yt-dlp options; kept as raw JSON until the video engine is ported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ytdlp: Option<Value>,
    /// Stream info; kept as raw JSON until the video engine is ported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<Value>,
    /// Started by the scheduler (stop time and after-all action).
    pub via_scheduler: bool,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDownload {
    pub kind: DownloadKind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    pub filename: String,
    pub dir: String,
    pub category: Category,
    pub size: Option<u64>,
    pub resumable: bool,
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ytdlp: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SameSite {
    NoRestriction,
    Lax,
    Strict,
    Unspecified,
}

/// A browser cookie with the fields yt-dlp's Netscape cookie file needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserCookie {
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    /// Unix seconds; 0 = session cookie.
    pub expires: f64,
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_site: Option<SameSite>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureSource {
    Intercept,
    ContextMenu,
    Media,
    Manual,
    Clipboard,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRequest {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referrer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    pub source: CaptureSource,
    /// The browser's cookies for `url`, used if the link turns out to be a video page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie_jar: Option<Vec<BrowserCookie>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    File,
    Hls,
    Dash,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    pub url: String,
    pub kind: MediaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRequest {
    pub page_url: String,
    pub title: String,
    pub items: Vec<MediaItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<String>,
    /// The browser's cookies for `page_url`, used only when the video needs a login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie_jar: Option<Vec<BrowserCookie>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referrer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeConfig {
    pub capture_enabled: bool,
    pub capture_extensions: Vec<String>,
    pub min_capture_size: u64,
}

/// `{"accepted": true}` or `{"accepted": false, "reason": "..."}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawResponse", into = "RawResponse")]
pub enum DownloadResponse {
    Accepted,
    Rejected { reason: String },
}

impl DownloadResponse {
    pub fn accepted() -> Self {
        Self::Accepted
    }

    pub fn rejected(reason: impl Into<String>) -> Self {
        Self::Rejected {
            reason: reason.into(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct RawResponse {
    accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl From<RawResponse> for DownloadResponse {
    fn from(raw: RawResponse) -> Self {
        if raw.accepted {
            Self::Accepted
        } else {
            Self::Rejected {
                reason: raw.reason.unwrap_or_default(),
            }
        }
    }
}

impl From<DownloadResponse> for RawResponse {
    fn from(response: DownloadResponse) -> Self {
        match response {
            DownloadResponse::Accepted => RawResponse {
                accepted: true,
                reason: None,
            },
            DownloadResponse::Rejected { reason } => RawResponse {
                accepted: false,
                reason: Some(reason),
            },
        }
    }
}

/// `state.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateFile {
    pub version: u32,
    pub downloads: Vec<DownloadRecord>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: 1,
            downloads: Vec::new(),
        }
    }
}
