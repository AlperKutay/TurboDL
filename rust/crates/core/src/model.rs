//! Data model shared with the Electron app: what `state.json` and the bridge carry.
//! JSON is camelCase and must round-trip what the TypeScript app writes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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

/// Byte counts in `state.json` are JS numbers: the Electron app may store a float (yt-dlp's
/// `total_bytes_estimate`) or `null` (a `NaN`). They are read floored, a negative or missing value
/// as 0 / unknown, and written back as integers.
mod lenient {
    use std::fmt;

    use serde::Deserializer;
    use serde::de::{self, Visitor};

    struct Count;

    impl<'de> Visitor<'de> for Count {
        type Value = Option<u64>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a number or null")
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(u64::try_from(v).ok())
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
            // `as` saturates a float too large for u64
            Ok((v.is_finite() && v >= 0.0).then(|| v.floor() as u64))
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_any(Count)
        }
    }

    /// A count; `null` or a negative value reads as 0.
    pub fn count<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        Ok(d.deserialize_any(Count)?.unwrap_or(0))
    }

    /// A count that may be unknown (`null`).
    pub fn opt_count<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        d.deserialize_any(Count)
    }
}

/// Byte range `[start, end]` (end inclusive); `received` counts bytes written from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    #[serde(deserialize_with = "lenient::count")]
    pub start: u64,
    #[serde(deserialize_with = "lenient::count")]
    pub end: u64,
    #[serde(deserialize_with = "lenient::count")]
    pub received: u64,
}

/// yt-dlp options of a `ytdlp` download.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtdlpOptions {
    /// Value passed to `yt-dlp -f`.
    pub format_selector: String,
    pub audio_only: bool,
    /// Browser cookies handed to yt-dlp as a cookie file (login-only videos, hls/dash with cookies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<Vec<BrowserCookie>>,
    /// Fields a newer build wrote; kept so a load/save does not lose them.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Where a stream download gets its addresses; resolved again on every start (YouTube links
/// expire). The JSON is internally tagged by `type`. A `type` this build does not know (or a
/// known one whose fields do not fit) is kept as `Other` with the raw JSON, so one odd record
/// never makes `state.json` unparseable, and it is written back unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "Value", into = "Value")]
pub enum StreamOrigin {
    Ytdlp {
        page_url: String,
        format_selector: String,
        cookies: Option<Vec<BrowserCookie>>,
        extra: Map<String, Value>,
    },
    /// `variant`: the chosen quality key, `"audio"` for audio only, `None` for a playlist
    /// without variants.
    Hls {
        url: String,
        variant: Option<String>,
        extra: Map<String, Value>,
    },
    /// Representation ids; `video: None` = audio only, `audio: None` = the best audio.
    Dash {
        url: String,
        video: Option<String>,
        audio: Option<String>,
        extra: Map<String, Value>,
    },
    Other(Value),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum KnownOrigin {
    #[serde(rename_all = "camelCase")]
    Ytdlp {
        page_url: String,
        format_selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cookies: Option<Vec<BrowserCookie>>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    Hls {
        url: String,
        variant: Option<String>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    Dash {
        url: String,
        video: Option<String>,
        audio: Option<String>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
}

impl From<Value> for StreamOrigin {
    fn from(value: Value) -> Self {
        match serde_json::from_value::<KnownOrigin>(value.clone()) {
            Ok(KnownOrigin::Ytdlp {
                page_url,
                format_selector,
                cookies,
                extra,
            }) => Self::Ytdlp {
                page_url,
                format_selector,
                cookies,
                extra,
            },
            Ok(KnownOrigin::Hls {
                url,
                variant,
                extra,
            }) => Self::Hls {
                url,
                variant,
                extra,
            },
            Ok(KnownOrigin::Dash {
                url,
                video,
                audio,
                extra,
            }) => Self::Dash {
                url,
                video,
                audio,
                extra,
            },
            Err(_) => Self::Other(value),
        }
    }
}

impl From<StreamOrigin> for Value {
    fn from(origin: StreamOrigin) -> Self {
        let known = match origin {
            StreamOrigin::Ytdlp {
                page_url,
                format_selector,
                cookies,
                extra,
            } => KnownOrigin::Ytdlp {
                page_url,
                format_selector,
                cookies,
                extra,
            },
            StreamOrigin::Hls {
                url,
                variant,
                extra,
            } => KnownOrigin::Hls {
                url,
                variant,
                extra,
            },
            StreamOrigin::Dash {
                url,
                video,
                audio,
                extra,
            } => KnownOrigin::Dash {
                url,
                video,
                audio,
                extra,
            },
            StreamOrigin::Other(value) => return value,
        };
        serde_json::to_value(known).expect("a stream origin is plain JSON")
    }
}

/// `video`, `audio` or `av`; any other string a newer build writes is kept as `Other` and
/// written back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum TrackRole {
    Video,
    Audio,
    Av,
    Other(String),
}

impl From<String> for TrackRole {
    fn from(s: String) -> Self {
        match s.as_str() {
            "video" => Self::Video,
            "audio" => Self::Audio,
            "av" => Self::Av,
            _ => Self::Other(s),
        }
    }
}

impl From<TrackRole> for String {
    fn from(r: TrackRole) -> Self {
        match r {
            TrackRole::Video => "video".into(),
            TrackRole::Audio => "audio".into(),
            TrackRole::Av => "av".into(),
            TrackRole::Other(s) => s,
        }
    }
}

/// Progress of a fragmented track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FragProgress {
    #[serde(deserialize_with = "lenient::count")]
    pub count: u64,
    pub init_done: bool,
    #[serde(deserialize_with = "lenient::count")]
    pub done: u64,
    #[serde(deserialize_with = "lenient::count")]
    pub bytes: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamTrackState {
    /// Format id / representation id / playlist key: a different id means different content.
    pub id: String,
    pub role: TrackRole,
    pub ext: String,
    pub done: bool,
    /// A single-file track: the inner HTTP download's record (parts, bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<Box<DownloadRecord>>,
    /// A fragmented track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frag: Option<FragProgress>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `mp4` or `mp3`; any other string a newer build writes is kept as `Other` and written back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum StreamOutput {
    Mp4,
    Mp3,
    Other(String),
}

impl From<String> for StreamOutput {
    fn from(s: String) -> Self {
        match s.as_str() {
            "mp4" => Self::Mp4,
            "mp3" => Self::Mp3,
            _ => Self::Other(s),
        }
    }
}

impl From<StreamOutput> for String {
    fn from(o: StreamOutput) -> Self {
        match o {
            StreamOutput::Mp4 => "mp4".into(),
            StreamOutput::Mp3 => "mp3".into(),
            StreamOutput::Other(s) => s,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamInfo {
    pub origin: StreamOrigin,
    pub output: StreamOutput,
    /// Filled on the first start (absent until then).
    #[serde(default)]
    pub tracks: Vec<StreamTrackState>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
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
    #[serde(default, deserialize_with = "lenient::opt_count")]
    pub size: Option<u64>,
    #[serde(deserialize_with = "lenient::count")]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ytdlp: Option<YtdlpOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamInfo>,
    /// Started by the scheduler (stop time and after-all action).
    pub via_scheduler: bool,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    /// Fields a newer build wrote; kept so a load/save does not lose them.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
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
    pub ytdlp: Option<YtdlpOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamInfo>,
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
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserCookie {
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    /// Unix seconds; 0 = session cookie. Written as the TS writes it (`1800000000`, not `1800000000.0`).
    #[serde(serialize_with = "crate::js_number::plain")]
    pub expires: f64,
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_site: Option<SameSite>,
}

/// `{:?}` hides the value: a session cookie must not end up in a log.
impl std::fmt::Debug for BrowserCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserCookie")
            .field("domain", &self.domain)
            .field("host_only", &self.host_only)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("expires", &self.expires)
            .field("name", &self.name)
            .field("value", &"<hidden>")
            .field("http_only", &self.http_only)
            .field("same_site", &self.same_site)
            .finish()
    }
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

/// One quality the user can pick for a video page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaFormatOption {
    pub id: String,
    pub label: String,
    pub format_selector: String,
    pub audio_only: bool,
    /// Pixel height of a video quality, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MediaChoice {
    Item {
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option: Option<MediaFormatOption>,
    },
    Format {
        option: MediaFormatOption,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionMode {
    Now,
    Later,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaDecision {
    pub dir: String,
    pub mode: DecisionMode,
}

/// `{"ok": true, title, options, usedLogin}` or `{"ok": false, "error"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawFormats", into = "RawFormats")]
pub enum FormatsResult {
    Ok {
        title: String,
        options: Vec<MediaFormatOption>,
        used_login: bool,
    },
    Err {
        error: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFormats {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    options: Option<Vec<MediaFormatOption>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_login: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl From<RawFormats> for FormatsResult {
    fn from(raw: RawFormats) -> Self {
        if raw.ok {
            Self::Ok {
                title: raw.title.unwrap_or_default(),
                options: raw.options.unwrap_or_default(),
                used_login: raw.used_login.unwrap_or_default(),
            }
        } else {
            Self::Err {
                error: raw.error.unwrap_or_default(),
            }
        }
    }
}

impl From<FormatsResult> for RawFormats {
    fn from(result: FormatsResult) -> Self {
        match result {
            FormatsResult::Ok {
                title,
                options,
                used_login,
            } => RawFormats {
                ok: true,
                title: Some(title),
                options: Some(options),
                used_login: Some(used_login),
                error: None,
            },
            FormatsResult::Err { error } => RawFormats {
                ok: false,
                title: None,
                options: None,
                used_login: None,
                error: Some(error),
            },
        }
    }
}

/// A video page waiting for the user's quality choice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingMedia {
    pub pending_id: String,
    pub page_url: String,
    pub title: String,
    pub items: Vec<MediaItem>,
    pub headers: BTreeMap<String, String>,
    pub default_dir: String,
    /// The browser's cookies for `page_url`.
    pub cookie_jar: Vec<BrowserCookie>,
    /// Set once yt-dlp needed the browser session for this page.
    pub use_login: bool,
}

/// What the scheduler does once its downloads are done (`AfterAll` without "none").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterAllAction {
    Sleep,
    Shutdown,
    Quit,
}

/// The running after-all countdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CountdownState {
    pub action: AfterAllAction,
    pub seconds_left: u32,
}
