//! Turns a stream download's origin into the tracks to fetch (TS `media/resolve.ts`): yt-dlp's
//! chosen formats, an HLS playlist or a DASH manifest, read again on every start. A stream
//! TurboDL can't fetch itself (live, other protocols) is left to yt-dlp's own downloader.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::cookies::with_cookie_file;
use super::dash::{DashRepresentation, DashSource, RepKind, best_audio, dash_options, parse_mpd};
use super::hls::{
    HlsMedia, HlsPlaylist, audio_for, best_variant, hls_options, lowest_variant, parse_hls,
    pick_variant, variant_key,
};
use super::js::js_num_string;
use super::quality::{audio_only, single_option};
use super::tools::ToolPaths;
use super::ytdlp::{login_hint, needs_login};
use super::ytdlp_process::{MediaInfoOptions, YtdlpCommand, fetch_media_info};
use crate::engine::fragments::{FragmentPlan, headers_for};
use crate::engine::http::{EngineError, Headers, HttpClient};
use crate::engine::worker::{next_chunk, with_idle};
use crate::model::{DownloadRecord, MediaFormatOption, StreamOrigin, TrackRole};

pub const DRM_MESSAGE: &str = "This video is DRM-protected and cannot be downloaded.";
pub const STREAM_DRM_MESSAGE: &str = "This stream is DRM-protected and cannot be downloaded.";
const GONE: &str = "The selected quality is no longer available.";
const LIVE: &str = "This is a live stream; TurboDL records it with yt-dlp.";
const UNSUPPORTED: &str =
    "TurboDL cannot download this stream format itself; it is downloaded with yt-dlp.";
const EMPTY: &str = "No downloadable video or audio was found in this stream.";
const MISSING: &str = "Stream information is missing.";
const TOO_LARGE: &str = "The playlist is too large.";
const MAX_MANIFEST: usize = 20 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq)]
pub enum TrackSource {
    /// One file; `chunk_size` caps each request (YouTube slows down bigger ranges).
    File {
        url: String,
        size: Option<u64>,
        chunk_size: Option<u64>,
    },
    Fragments(FragmentPlan),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackPlan {
    pub id: String,
    pub role: TrackRole,
    pub ext: String,
    pub headers: Headers,
    /// The Cookie header only goes to this host.
    pub cookie_host: Option<String>,
    pub source: TrackSource,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    Tracks(Vec<TrackPlan>),
    /// Download it with yt-dlp's own downloader.
    Fallback,
}

/// A captured stream's manifest type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Hls,
    Dash,
}

/// A playlist or manifest and the address it came from after redirects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedText {
    pub text: String,
    pub url: String,
}

fn other(message: &str) -> EngineError {
    EngineError::Other(message.to_string())
}

/// GETs a playlist or manifest (at most 20 MiB, 20 s of silence).
pub async fn fetch_text(
    client: &HttpClient,
    url: &str,
    headers: &Headers,
    cancel: &CancellationToken,
) -> Result<FetchedText, EngineError> {
    let mut res = with_idle(FETCH_TIMEOUT, client.get(url, headers, None, cancel)).await?;
    let status = res.status().as_u16();
    if status >= 400 {
        return Err(EngineError::Http(status));
    }
    let final_url = res.url().to_string();
    let mut body = Vec::new();
    while let Some(chunk) = next_chunk(&mut res, cancel, FETCH_TIMEOUT).await? {
        if body.len() + chunk.len() > MAX_MANIFEST {
            return Err(other(TOO_LARGE));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(FetchedText {
        text: String::from_utf8_lossy(&body).into_owned(),
        url: final_url,
    })
}

fn host_of(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
}

/// JavaScript truthiness of a JSON field (absent counts as `undefined`).
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `String(value)` for the scalars yt-dlp writes (other values as JSON text).
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) => js_num_string(f),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

/// A positive number, floored; `None` otherwise.
fn positive(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n.floor() as u64)
}

fn string_headers(v: Option<&Value>) -> Headers {
    let mut out = Headers::new();
    if let Some(Value::Object(map)) = v {
        for (k, x) in map {
            if let Value::String(s) = x {
                out.insert(k.clone(), s.clone());
            }
        }
    }
    out
}

const COOKIE_ATTRIBUTES: [&str; 7] = [
    "domain", "path", "expires", "max-age", "secure", "httponly", "samesite",
];

/// yt-dlp's per-format cookies ("a=1; Domain=.x; Path=/; Secure; b=2") as a Cookie header.
pub fn cookie_header_from_ytdlp(value: &Value) -> Option<String> {
    let Value::String(value) = value else {
        return None;
    };
    let pairs: Vec<&str> = value
        .split(';')
        .map(str::trim)
        .filter(|p| match p.find('=') {
            Some(eq) if eq > 0 => !COOKIE_ATTRIBUTES.contains(&p[..eq].to_lowercase().as_str()),
            _ => false,
        })
        .collect();
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

fn role_of(f: &Value) -> TrackRole {
    if f.get("vcodec").and_then(Value::as_str) == Some("none") {
        TrackRole::Audio
    } else if f.get("acodec").and_then(Value::as_str) == Some("none") {
        TrackRole::Video
    } else {
        TrackRole::Av
    }
}

fn hls_track(
    id: String,
    role: TrackRole,
    media: &HlsMedia,
    headers: &Headers,
    cookie_host: Option<String>,
) -> TrackPlan {
    TrackPlan {
        id,
        role,
        ext: if media.fmp4 { "mp4" } else { "ts" }.to_string(),
        headers: headers.clone(),
        cookie_host,
        source: TrackSource::Fragments(media.plan.clone()),
    }
}

fn has_drm(f: &Value) -> bool {
    truthy(f.get("has_drm")) || truthy(f.get("_has_drm"))
}

/// The tracks of the formats yt-dlp chose (`-J -f`): plain files and HLS playlists are fetched by
/// TurboDL; live videos and any other protocol fall back to yt-dlp. DRM is refused.
pub async fn tracks_from_ytdlp_info(
    client: &HttpClient,
    info: &Value,
    cancel: &CancellationToken,
) -> Result<Resolved, EngineError> {
    let empty = Value::Object(Map::new());
    let obj = if info.is_object() { info } else { &empty };
    if truthy(obj.get("is_live")) {
        return Ok(Resolved::Fallback);
    }
    if has_drm(obj) {
        return Err(other(DRM_MESSAGE));
    }
    let formats: Vec<&Value> = match obj.get("requested_formats") {
        Some(Value::Array(list)) if !list.is_empty() => list.iter().collect(),
        _ => vec![obj],
    };
    let mut tracks = Vec::new();
    for f in formats {
        if has_drm(f) {
            return Err(other(DRM_MESSAGE));
        }
        let Some(url) = f.get("url").and_then(Value::as_str) else {
            return Ok(Resolved::Fallback);
        };
        let mut headers = string_headers(f.get("http_headers"));
        if let Some(cookie) = f.get("cookies").and_then(cookie_header_from_ytdlp) {
            headers.insert("Cookie".into(), cookie);
        }
        let id = match f.get("format_id") {
            None | Some(Value::Null) => tracks.len().to_string(),
            Some(v) => js_string(v),
        };
        let role = role_of(f);
        let protocol = match f.get("protocol") {
            None | Some(Value::Null) => "https".to_string(),
            Some(v) => js_string(v),
        };
        match protocol.as_str() {
            "https" | "http" => {
                let ext = match f.get("ext") {
                    Some(v) if truthy(Some(v)) => js_string(v),
                    _ => "mp4".to_string(),
                };
                let chunk_size = positive(
                    f.get("downloader_options")
                        .and_then(|d| d.get("http_chunk_size")),
                );
                tracks.push(TrackPlan {
                    id,
                    role,
                    ext,
                    headers,
                    cookie_host: host_of(url),
                    source: TrackSource::File {
                        url: url.to_string(),
                        size: positive(f.get("filesize")),
                        chunk_size,
                    },
                });
            }
            "m3u8_native" | "m3u8" => {
                let loaded = fetch_text(client, url, &headers, cancel).await?;
                let media =
                    match parse_hls(&loaded.text, &loaded.url).map_err(EngineError::Other)? {
                        HlsPlaylist::Media(media) if !media.live => media,
                        _ => return Ok(Resolved::Fallback),
                    };
                if media.drm {
                    return Err(other(DRM_MESSAGE));
                }
                tracks.push(hls_track(id, role, &media, &headers, host_of(&loaded.url)));
            }
            _ => return Ok(Resolved::Fallback),
        }
    }
    Ok(if tracks.is_empty() {
        Resolved::Fallback
    } else {
        Resolved::Tracks(tracks)
    })
}

/// One media playlist of a master; `None` when it turned out to be live.
async fn hls_media_track(
    client: &HttpClient,
    id: String,
    role: TrackRole,
    url: &str,
    headers: &Headers,
    cookie_host: &Option<String>,
    cancel: &CancellationToken,
) -> Result<Option<TrackPlan>, EngineError> {
    let request_headers = headers_for(headers, url, cookie_host.as_deref());
    let loaded = fetch_text(client, url, &request_headers, cancel).await?;
    let HlsPlaylist::Media(media) =
        parse_hls(&loaded.text, &loaded.url).map_err(EngineError::Other)?
    else {
        return Err(other(UNSUPPORTED));
    };
    if media.drm {
        return Err(other(STREAM_DRM_MESSAGE));
    }
    Ok((!media.live).then(|| hls_track(id, role, &media, headers, cookie_host.clone())))
}

fn all_or_fallback(tracks: Vec<Option<TrackPlan>>) -> Resolved {
    tracks
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .map_or(Resolved::Fallback, Resolved::Tracks)
}

/// The tracks of a captured HLS stream. `variant`: the chosen quality key, `"audio"` for audio
/// only, `None` for the best quality.
pub async fn resolve_hls(
    client: &HttpClient,
    url: &str,
    variant: Option<&str>,
    headers: &Headers,
    cancel: &CancellationToken,
) -> Result<Resolved, EngineError> {
    let cookie_host = host_of(url);
    let first = fetch_text(client, url, headers, cancel).await?;
    let master = match parse_hls(&first.text, &first.url).map_err(EngineError::Other)? {
        HlsPlaylist::Media(media) => {
            if media.drm {
                return Err(other(STREAM_DRM_MESSAGE));
            }
            if media.live {
                return Ok(Resolved::Fallback);
            }
            let track = hls_track("media".into(), TrackRole::Av, &media, headers, cookie_host);
            return Ok(Resolved::Tracks(vec![track]));
        }
        HlsPlaylist::Master(master) => master,
    };
    let media = |id: String, role: TrackRole, url: String| {
        let cookie_host = &cookie_host;
        async move { hls_media_track(client, id, role, &url, headers, cookie_host, cancel).await }
    };
    let audio_url = |a: &super::hls::HlsAudio| a.url.clone().filter(|u| !u.is_empty());
    let mut tracks = Vec::new();
    if variant == Some(audio_only().format_selector.as_str()) {
        let audio = best_variant(&master).and_then(|best| audio_for(&master, best));
        match audio.and_then(|a| audio_url(a).map(|u| (a, u))) {
            Some((a, u)) => {
                let id = format!("a:{}:{}", a.group_id, a.name);
                tracks.push(media(id, TrackRole::Audio, u).await?);
            }
            None => {
                let low = lowest_variant(&master).ok_or_else(|| other(GONE))?;
                let id = format!("v:{}", variant_key(low));
                tracks.push(media(id, TrackRole::Av, low.url.clone()).await?);
            }
        }
    } else {
        let chosen = match variant.filter(|v| !v.is_empty()) {
            Some(key) => pick_variant(&master, key),
            None => best_variant(&master),
        };
        let chosen = chosen.ok_or_else(|| other(GONE))?;
        let audio = audio_for(&master, chosen);
        let role = if audio.is_some() {
            TrackRole::Video
        } else {
            TrackRole::Av
        };
        let id = format!("v:{}", variant_key(chosen));
        tracks.push(media(id, role, chosen.url.clone()).await?);
        if let Some((a, u)) = audio.and_then(|a| audio_url(a).map(|u| (a, u))) {
            let id = format!("a:{}:{}", a.group_id, a.name);
            tracks.push(media(id, TrackRole::Audio, u).await?);
        }
    }
    Ok(all_or_fallback(tracks))
}

fn dash_ext(r: &DashRepresentation) -> &'static str {
    if r.mime_type.contains("webm") {
        "webm"
    } else if r.kind == RepKind::Audio {
        "m4a"
    } else {
        "mp4"
    }
}

/// `None`: TurboDL can't fetch this representation (no usable source).
fn dash_track(
    r: &DashRepresentation,
    role: TrackRole,
    headers: &Headers,
    cookie_host: &Option<String>,
) -> Result<Option<TrackPlan>, EngineError> {
    if r.protected {
        return Err(other(STREAM_DRM_MESSAGE));
    }
    let Some(source) = &r.source else {
        return Ok(None);
    };
    let ext = dash_ext(r).to_string();
    Ok(Some(match source {
        DashSource::File { url } => TrackPlan {
            id: r.id.clone(),
            role,
            ext,
            headers: headers_for(headers, url, cookie_host.as_deref()),
            cookie_host: None,
            source: TrackSource::File {
                url: url.clone(),
                size: None,
                chunk_size: None,
            },
        },
        DashSource::Fragments(plan) => TrackPlan {
            id: r.id.clone(),
            role,
            ext,
            headers: headers.clone(),
            cookie_host: cookie_host.clone(),
            source: TrackSource::Fragments(plan.clone()),
        },
    }))
}

/// The tracks of a captured DASH stream. `video`: the representation id, `None` for audio only;
/// `audio`: the representation id, `None` for the best audio.
pub async fn resolve_dash(
    client: &HttpClient,
    url: &str,
    video: Option<&str>,
    audio: Option<&str>,
    headers: &Headers,
    cancel: &CancellationToken,
) -> Result<Resolved, EngineError> {
    let loaded = fetch_text(client, url, headers, cancel).await?;
    let m = parse_mpd(&loaded.text, &loaded.url).map_err(EngineError::Other)?;
    if m.live || m.multi_period {
        return Ok(Resolved::Fallback);
    }
    let cookie_host = host_of(url);
    let wanted_audio = audio.filter(|a| !a.is_empty());
    let audio_rep = match wanted_audio {
        Some(id) => m
            .representations
            .iter()
            .find(|r| r.kind == RepKind::Audio && r.id == id),
        None => best_audio(&m),
    };
    if wanted_audio.is_some() && audio_rep.is_none() {
        return Err(other(GONE));
    }
    let mut tracks = Vec::new();
    if let Some(id) = video.filter(|v| !v.is_empty()) {
        let video_rep = m
            .representations
            .iter()
            .find(|r| r.kind == RepKind::Video && r.id == id)
            .ok_or_else(|| other(GONE))?;
        let role = if audio_rep.is_some() {
            TrackRole::Video
        } else {
            TrackRole::Av
        };
        tracks.push(dash_track(video_rep, role, headers, &cookie_host)?);
    }
    if let Some(a) = audio_rep {
        tracks.push(dash_track(a, TrackRole::Audio, headers, &cookie_host)?);
    }
    if tracks.is_empty() {
        return Err(other(GONE));
    }
    Ok(all_or_fallback(tracks))
}

/// Qualities of a captured HLS/DASH item, read by TurboDL itself.
pub async fn stream_options(
    client: &HttpClient,
    kind: StreamKind,
    url: &str,
    headers: &Headers,
) -> Result<Vec<MediaFormatOption>, EngineError> {
    let loaded = fetch_text(client, url, headers, &CancellationToken::new()).await?;
    if kind == StreamKind::Hls {
        return match parse_hls(&loaded.text, &loaded.url).map_err(EngineError::Other)? {
            HlsPlaylist::Master(master) => Ok(hls_options(&master)),
            HlsPlaylist::Media(media) if media.drm => Err(other(STREAM_DRM_MESSAGE)),
            HlsPlaylist::Media(media) if media.live => Err(other(LIVE)),
            HlsPlaylist::Media(_) => Ok(vec![single_option(), audio_only()]),
        };
    }
    let m = parse_mpd(&loaded.text, &loaded.url).map_err(EngineError::Other)?;
    if m.live {
        return Err(other(LIVE));
    }
    if m.multi_period {
        return Err(other(UNSUPPORTED));
    }
    if m.representations.iter().any(|r| r.protected) {
        return Err(other(STREAM_DRM_MESSAGE));
    }
    let options = dash_options(&m);
    if options.is_empty() {
        return Err(other(EMPTY));
    }
    Ok(options)
}

/// Where `create_resolver` gets yt-dlp from.
pub type ToolsFn = Arc<dyn Fn() -> BoxFuture<'static, Result<ToolPaths, String>> + Send + Sync>;

#[derive(Clone)]
pub struct ResolverDeps {
    pub client: HttpClient,
    pub tools: ToolsFn,
    pub command: Option<YtdlpCommand>,
}

/// Resolves a stream record's origin; cancelling stops it with `EngineError::Aborted`.
pub type Resolver = Arc<
    dyn Fn(&DownloadRecord, CancellationToken) -> BoxFuture<'static, Result<Resolved, EngineError>>
        + Send
        + Sync,
>;

pub fn create_resolver(deps: ResolverDeps) -> Resolver {
    Arc::new(move |record: &DownloadRecord, cancel: CancellationToken| {
        let deps = deps.clone();
        let origin = record.stream.as_ref().map(|s| s.origin.clone());
        let headers = record.headers.clone();
        Box::pin(async move { resolve_origin(&deps, origin, headers, &cancel).await })
    })
}

async fn resolve_origin(
    deps: &ResolverDeps,
    origin: Option<StreamOrigin>,
    headers: BTreeMap<String, String>,
    cancel: &CancellationToken,
) -> Result<Resolved, EngineError> {
    let request_headers = || headers.clone().into_iter().collect::<Headers>();
    let (page_url, format_selector, cookies) = match origin {
        Some(StreamOrigin::Hls { url, variant, .. }) => {
            return resolve_hls(
                &deps.client,
                &url,
                variant.as_deref(),
                &request_headers(),
                cancel,
            )
            .await;
        }
        Some(StreamOrigin::Dash {
            url, video, audio, ..
        }) => {
            return resolve_dash(
                &deps.client,
                &url,
                video.as_deref(),
                audio.as_deref(),
                &request_headers(),
                cancel,
            )
            .await;
        }
        Some(StreamOrigin::Ytdlp {
            page_url,
            format_selector,
            cookies,
            ..
        }) => (page_url, format_selector, cookies),
        None | Some(StreamOrigin::Other(_)) => return Err(other(MISSING)),
    };
    let paths = (deps.tools)().await.map_err(EngineError::Other)?;
    // The page's cookies reach yt-dlp only as a domain-scoped cookie file.
    let mut headers = headers;
    headers.remove("Cookie");
    let options = MediaInfoOptions {
        command: deps.command.clone(),
        format_selector: Some(format_selector),
        ..MediaInfoOptions::default()
    };
    let fetched = with_cookie_file(cookies.as_deref(), |cookie_file| {
        let options = MediaInfoOptions {
            cookie_file,
            ..options
        };
        let (paths, headers) = (&paths, &headers);
        async move { fetch_media_info(paths, &page_url, headers, &options, cancel).await }
    })
    .await
    .map_err(|err| EngineError::Other(err.to_string()))
    .and_then(|result| result);
    let info = fetched.map_err(|err| match err {
        EngineError::Aborted => EngineError::Aborted,
        err => {
            let reason = err.describe();
            let tried_cookies = cookies.as_ref().is_some_and(|c| !c.is_empty());
            EngineError::Other(if needs_login(&reason) {
                login_hint(&reason, tried_cookies)
            } else {
                reason
            })
        }
    })?;
    tracks_from_ytdlp_info(&deps.client, &info, cancel).await
}
