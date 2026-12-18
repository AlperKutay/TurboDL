//! The local HTTP endpoint the TurboDL browser extension and the API's clients talk to (port of
//! `bridge-server.ts`; the token-guarded jobs API is in `bridge/api.rs`, [`ApiHandlers`]).
//!
//! Each request is checked in the TS order: its Host; then an API route (a GET or POST, or a DELETE
//! on the lists) takes the token path, where an Origin other than the extension's is refused even
//! with the token; anything else must come from the extension's Origin. A handler that fails or
//! panics answers 500 with its message.
//!
//! Request bodies are parsed by hand, field by field, so an untrusted value of the wrong type is
//! dropped instead of failing the request.

mod api;

pub use api::ApiHandlers;

use std::any::Any;
use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_MAX_AGE, AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN, VARY,
};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_util::{FutureExt, StreamExt};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::consts::{APP_ID, BODY_LIMIT, MAX_COOKIES, MAX_MEDIA_ITEMS};
use crate::model::{
    BridgeConfig, BrowserCookie, CaptureSource, DownloadRequest, DownloadResponse, MediaItem,
    MediaKind, MediaRequest, SameSite,
};

/// What the app does with the extension's requests.
#[async_trait]
pub trait BridgeHandlers: Send + Sync {
    fn version(&self) -> String;
    /// The pinned extension origin (`chrome-extension://<id>`).
    fn allowed_origin(&self) -> String;
    fn config(&self) -> BridgeConfig;
    async fn on_download(&self, req: DownloadRequest) -> DownloadResponse;
    /// `Err(message)` answers 501 `{"error": message}`.
    async fn on_media(&self, req: MediaRequest) -> Result<(), String>;
    /// The token-guarded jobs API; without it its routes are the extension's (404).
    fn api(&self) -> Option<Arc<dyn ApiHandlers>> {
        None
    }
}

// ---------- parsing (TS parse functions) ----------

static DOMAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\.?[a-z0-9-]+(\.[a-z0-9-]+)*$").expect("domain regex"));
static FIREFOX_ORIGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^moz-extension://[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
    )
    .expect("firefox origin regex")
});

/// JS `string.length`: UTF-16 code units, so the limits match the TypeScript ones.
pub(crate) fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// JS `s.slice(0, max)`, never splitting a character.
fn js_prefix(s: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in s.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

fn opt_string(v: Option<&Value>, max: usize) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(js_prefix(s, max)),
        _ => None,
    }
}

fn clean_text(v: Option<&Value>, min: usize, max: usize) -> Option<&str> {
    let Some(Value::String(s)) = v else {
        return None;
    };
    let len = js_len(s);
    let has_control = s.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}');
    (len >= min && len <= max && !has_control).then_some(s.as_str())
}

/// A positive finite number becomes a byte count; anything else (negative, zero, non-numeric) is
/// left out. A fractional value is rounded to the nearest byte (at least 1).
fn positive_size(v: Option<&Value>) -> Option<u64> {
    let Value::Number(n) = v? else {
        return None;
    };
    if let Some(u) = n.as_u64() {
        return (u > 0).then_some(u);
    }
    let f = n.as_f64()?;
    (f.is_finite() && f > 0.0).then(|| (f.round() as u64).max(1))
}

pub fn is_http_url(v: Option<&Value>) -> bool {
    let Some(Value::String(s)) = v else {
        return false;
    };
    js_len(s) <= 16_000 && Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

fn url_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

/// One cookie from the extension, or `None` when any field could corrupt the yt-dlp cookie file.
pub fn parse_cookie(v: &Value) -> Option<BrowserCookie> {
    let o = v.as_object()?;
    let domain = clean_text(o.get("domain"), 1, 253)?;
    let path = clean_text(o.get("path"), 1, 1024)?;
    let name = clean_text(o.get("name"), 1, 256)?;
    let value = clean_text(o.get("value"), 0, 8192)?;
    if !DOMAIN.is_match(domain) || !path.starts_with('/') {
        return None;
    }
    let host_only = o.get("hostOnly")?.as_bool()?;
    let secure = o.get("secure")?.as_bool()?;
    let expires = o
        .get("expires")?
        .as_f64()
        .filter(|e| e.is_finite() && *e >= 0.0)?;
    let same_site = match o.get("sameSite").and_then(Value::as_str) {
        Some("no_restriction") => Some(SameSite::NoRestriction),
        Some("lax") => Some(SameSite::Lax),
        Some("strict") => Some(SameSite::Strict),
        Some("unspecified") => Some(SameSite::Unspecified),
        _ => None,
    };
    Some(BrowserCookie {
        domain: domain.to_string(),
        host_only,
        path: path.to_string(),
        secure,
        expires,
        name: name.to_string(),
        value: value.to_string(),
        http_only: o.get("httpOnly").and_then(Value::as_bool),
        same_site,
    })
}

fn parse_cookie_jar(v: Option<&Value>) -> Option<Vec<BrowserCookie>> {
    let Value::Array(items) = v? else {
        return None;
    };
    let jar: Vec<BrowserCookie> = items
        .iter()
        .filter_map(parse_cookie)
        .take(MAX_COOKIES)
        .collect();
    (!jar.is_empty()).then_some(jar)
}

pub fn parse_download_request(v: &Value) -> Result<DownloadRequest, &'static str> {
    let o = v.as_object().ok_or("body")?;
    if !is_http_url(o.get("url")) {
        return Err("url");
    }
    // the extension may not claim the clipboard source
    let source = match o.get("source").and_then(Value::as_str) {
        Some("context-menu") => CaptureSource::ContextMenu,
        Some("media") => CaptureSource::Media,
        Some("manual") => CaptureSource::Manual,
        _ => CaptureSource::Intercept,
    };
    Ok(DownloadRequest {
        url: url_of(o.get("url")),
        referrer: opt_string(o.get("referrer"), 16_000),
        cookies: opt_string(o.get("cookies"), 64_000),
        user_agent: opt_string(o.get("userAgent"), 1000),
        filename: opt_string(o.get("filename"), 1000),
        file_size: positive_size(o.get("fileSize")),
        mime: opt_string(o.get("mime"), 200),
        source,
        cookie_jar: parse_cookie_jar(o.get("cookieJar")),
    })
}

fn parse_media_item(v: &Value) -> Option<MediaItem> {
    let o = v.as_object()?;
    if !is_http_url(o.get("url")) {
        return None;
    }
    let kind = match o.get("kind").and_then(Value::as_str)? {
        "file" => MediaKind::File,
        "hls" => MediaKind::Hls,
        "dash" => MediaKind::Dash,
        _ => return None,
    };
    Some(MediaItem {
        url: url_of(o.get("url")),
        kind,
        content_type: opt_string(o.get("contentType"), 200),
        size: positive_size(o.get("size")),
        cookies: opt_string(o.get("cookies"), 64_000),
    })
}

pub fn parse_media_request(v: &Value) -> Result<MediaRequest, &'static str> {
    let o = v.as_object().ok_or("body")?;
    if !is_http_url(o.get("pageUrl")) {
        return Err("pageUrl");
    }
    let items = match o.get("items") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(parse_media_item)
            .take(MAX_MEDIA_ITEMS)
            .collect(),
        _ => Vec::new(),
    };
    let title = match o.get("title") {
        Some(Value::String(t)) => js_prefix(t, 300),
        _ => String::new(),
    };
    Ok(MediaRequest {
        page_url: url_of(o.get("pageUrl")),
        title,
        items,
        cookies: opt_string(o.get("cookies"), 64_000),
        cookie_jar: parse_cookie_jar(o.get("cookieJar")),
        referrer: opt_string(o.get("referrer"), 16_000),
        user_agent: opt_string(o.get("userAgent"), 1000),
    })
}

// ---------- server ----------

struct Shared {
    handlers: Arc<dyn BridgeHandlers>,
    port: u16,
}

fn is_firefox_origin(origin: &str) -> bool {
    FIREFOX_ORIGIN.is_match(origin)
}

fn cors_value(s: &str, fallback: &str) -> HeaderValue {
    HeaderValue::from_str(s)
        .or_else(|_| HeaderValue::from_str(fallback))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn json_response(status: StatusCode, cors: &HeaderValue, body: &impl Serialize) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"null".to_vec());
    let mut res = Response::new(Body::from(bytes));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(ACCESS_CONTROL_ALLOW_ORIGIN, cors.clone());
    h.insert(VARY, HeaderValue::from_static("Origin"));
    res
}

/// The body as text, or `None` when it is over the limit (the rest is still read and dropped, like
/// the TypeScript server, so the client sees the answer and not a reset).
async fn read_body(body: Body) -> Option<String> {
    let mut stream = body.into_data_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut size = 0usize;
    let mut too_big = false;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { break };
        size += chunk.len();
        if size > BODY_LIMIT {
            too_big = true;
            buf = Vec::new();
        } else if !too_big {
            buf.extend_from_slice(&chunk);
        }
    }
    (!too_big).then(|| String::from_utf8_lossy(&buf).into_owned())
}

/// A POST whose Content-Type says JSON.
fn is_json_body(req: &Request) -> bool {
    req.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("application/json"))
}

/// A panic's message, as a thrown error's in the TS.
fn panic_message(panic: &(dyn Any + Send)) -> String {
    match panic.downcast_ref::<&str>() {
        Some(text) => (*text).to_string(),
        None => panic
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_else(|| "internal error".to_string()),
    }
}

/// Who sent a request, as far as its Origin tells.
struct Caller {
    /// An Origin header is there, readable or not.
    has_origin: bool,
    /// It is the pinned extension's, or the Firefox build's.
    allowed: bool,
    cors: HeaderValue,
}

async fn handle(State(shared): State<Arc<Shared>>, req: Request) -> Response {
    let allowed_origin = shared.handlers.allowed_origin();
    let origin_header = req.headers().get(ORIGIN);
    let origin = origin_header.and_then(|v| v.to_str().ok());
    let allowed = origin.is_some_and(|o| o == allowed_origin || is_firefox_origin(o));
    let cors = match origin {
        Some(o) if allowed => cors_value(o, &allowed_origin),
        _ => cors_value(&allowed_origin, ""),
    };
    let caller = Caller {
        has_origin: origin_header.is_some(),
        allowed,
        cors: cors.clone(),
    };
    let answered = AssertUnwindSafe(route(&shared, &caller, req))
        .catch_unwind()
        .await;
    let failed = match answered {
        Ok(Ok(res)) => return res,
        Ok(Err(message)) => message,
        Err(panic) => panic_message(panic.as_ref()),
    };
    json_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        &cors,
        &json!({"error": failed}),
    )
}

/// The request's answer; an `Err` answers 500 with its text.
async fn route(shared: &Shared, caller: &Caller, req: Request) -> Result<Response, String> {
    let h = &shared.handlers;
    let cors = &caller.cors;
    let send = |status: StatusCode, body: Value| Ok(json_response(status, cors, &body));

    let host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let port = shared.port;
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return send(StatusCode::FORBIDDEN, json!({"error": "host"}));
    }
    let path = req.uri().path().to_string();
    if let Some(api) = h.api()
        && api::is_api_path(&path)
        && api::is_api_method(req.method(), &path)
    {
        // clients without a browser send no Origin; a website's Origin is refused even with the token
        if (caller.has_origin && !caller.allowed)
            || !api::has_token(req.headers().get(AUTHORIZATION), &api.token())
        {
            return send(StatusCode::FORBIDDEN, json!({"error": "token"}));
        }
        return api::handle_api(req, &path, api).await;
    }
    if !caller.allowed {
        return send(StatusCode::FORBIDDEN, json!({"error": "origin"}));
    }
    let method = req.method().clone();
    if method == Method::OPTIONS {
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        let headers = res.headers_mut();
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, cors.clone());
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type"),
        );
        headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        return Ok(res);
    }

    // Chrome omits Origin on GETs from an extension, so the extension uses POST; GET stays for tools.
    let readable = method == Method::GET || method == Method::POST;
    if readable && path == "/v1/ping" {
        return send(
            StatusCode::OK,
            json!({"app": APP_ID, "version": h.version()}),
        );
    }
    if readable && path == "/v1/config" {
        return Ok(json_response(StatusCode::OK, cors, &h.config()));
    }
    if method == Method::POST && (path == "/v1/downloads" || path == "/v1/media") {
        if !is_json_body(&req) {
            return send(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                json!({"error": "content-type"}),
            );
        }
        let Some(text) = read_body(req.into_body()).await else {
            return send(StatusCode::PAYLOAD_TOO_LARGE, json!({"error": "too large"}));
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return send(StatusCode::BAD_REQUEST, json!({"error": "json"}));
        };
        if path == "/v1/downloads" {
            return match parse_download_request(&value) {
                Err(field) => send(StatusCode::BAD_REQUEST, json!({"error": field})),
                Ok(parsed) => {
                    let result = h.on_download(parsed).await;
                    let status = match result {
                        DownloadResponse::Accepted => StatusCode::ACCEPTED,
                        DownloadResponse::Rejected { .. } => StatusCode::UNPROCESSABLE_ENTITY,
                    };
                    Ok(json_response(status, cors, &result))
                }
            };
        }
        return match parse_media_request(&value) {
            Err(field) => send(StatusCode::BAD_REQUEST, json!({"error": field})),
            Ok(parsed) => match h.on_media(parsed).await {
                Ok(()) => send(StatusCode::ACCEPTED, json!({"accepted": true})),
                Err(msg) => send(StatusCode::NOT_IMPLEMENTED, json!({"error": msg})),
            },
        };
    }
    send(StatusCode::NOT_FOUND, json!({"error": "not found"}))
}

/// How long to wait after a failed `accept()` before trying again.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Calls `accept` until `shutdown`, handing every connection to `serve`. A failed accept (e.g.
/// too many open files) waits `ACCEPT_RETRY_DELAY` instead of retrying at full CPU.
async fn accept_loop<C, F>(
    mut accept: impl FnMut() -> F,
    shutdown: &CancellationToken,
    mut serve: impl FnMut(C),
) where
    F: Future<Output = io::Result<C>>,
{
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            accepted = accept() => match accepted {
                Ok(conn) => serve(conn),
                Err(_) => tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(ACCEPT_RETRY_DELAY) => {}
                },
            },
        }
    }
}

/// The running bridge. Dropping it stops the server like `close()`.
pub struct BridgeServer {
    port: u16,
    shutdown: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl BridgeServer {
    /// Binds `127.0.0.1:port` (0 = any free port). A busy port returns the `io::Error`.
    pub async fn listen(handlers: Arc<dyn BridgeHandlers>, port: u16) -> Result<Self, io::Error> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let port = listener.local_addr()?.port();
        let app = Router::new()
            .fallback(handle)
            .with_state(Arc::new(Shared { handlers, port }));
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                let mut connections = JoinSet::new();
                accept_loop(
                    || listener.accept(),
                    &shutdown,
                    |(stream, _)| {
                        let service = TowerToHyperService::new(app.clone());
                        while connections.try_join_next().is_some() {}
                        connections.spawn(async move {
                            let _ = Builder::new(TokioExecutor::new())
                                .serve_connection(TokioIo::new(stream), service)
                                .await;
                        });
                    },
                )
                .await;
                // Dropping the set aborts every open connection.
                drop(connections);
            }
        });
        Ok(Self {
            port,
            shutdown,
            task: Some(task),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stops accepting and ends open connections. Safe to call twice.
    pub async fn close(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        }
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Instant;

    use super::*;

    /// A failing `accept()` (e.g. too many open files) must not be retried at full CPU.
    #[tokio::test]
    async fn a_failing_accept_waits_before_retrying() {
        let shutdown = CancellationToken::new();
        let calls = Cell::new(0u32);
        let started = Instant::now();
        accept_loop(
            || {
                calls.set(calls.get() + 1);
                // stops a spinning loop too, so a regression fails instead of hanging
                if started.elapsed() >= Duration::from_millis(350) || calls.get() >= 10_000 {
                    shutdown.cancel();
                }
                async { Err::<(), _>(io::Error::other("too many open files")) }
            },
            &shutdown,
            |()| {},
        )
        .await;
        assert!(calls.get() <= 6, "{} accept calls in 350 ms", calls.get());
    }
}
