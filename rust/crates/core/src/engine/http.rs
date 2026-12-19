//! HTTP requests for the engine (port of `engine/http.ts` plus `describeError` from `download-task.ts`).

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::io::ErrorKind;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode, Url};
use tokio_util::sync::CancellationToken;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

const MAX_REDIRECTS: usize = 10;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const TIMEOUT_MESSAGE: &str = "The server is not responding (timeout).";

/// Request headers by name, as the caller wants them sent.
pub type Headers = HashMap<String, String>;

pub fn http_error_message(status: u16) -> String {
    match status {
        401 => "The server requires authentication (401). The link may have expired.".into(),
        403 => "Access denied (403). The link may have expired.".into(),
        404 => "The server could not find the file (404). The link may have expired.".into(),
        410 => "The file is no longer on the server (410).".into(),
        416 => "The server could not serve the requested range (416).".into(),
        _ => format!("Server error ({status})."),
    }
}

#[derive(Debug)]
pub enum EngineError {
    /// The server answered with this status.
    Http(u16),
    /// The connection failed; `code` is the Node-style error code when it can be told.
    Network {
        message: String,
        code: Option<String>,
    },
    RangeNotSupported,
    Io(std::io::Error),
    /// Cancelled by the caller (pause or cancel).
    Aborted,
    /// Any other failure, shown as its message (a plain `Error` in the TS engine).
    Other(String),
}

impl EngineError {
    pub fn network(message: impl Into<String>, code: Option<&str>) -> Self {
        EngineError::Network {
            message: message.into(),
            code: code.map(str::to_string),
        }
    }

    /// The text shown to the user (`describeError` in the TS engine).
    pub fn describe(&self) -> String {
        match self {
            EngineError::Http(status) => http_error_message(*status),
            EngineError::Network { message, .. } => message.clone(),
            EngineError::RangeNotSupported => {
                "The server does not support segmented downloads.".into()
            }
            EngineError::Aborted => "Cancelled.".into(),
            EngineError::Other(message) => message.clone(),
            EngineError::Io(err) => describe_io(err),
        }
    }
}

fn describe_io(err: &std::io::Error) -> String {
    #[cfg(windows)]
    const DISK_FULL: [i32; 2] = [39, 112]; // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL
    #[cfg(not(windows))]
    const DISK_FULL: [i32; 2] = [28, 28]; // ENOSPC
    if err.raw_os_error().is_some_and(|c| DISK_FULL.contains(&c)) {
        return "Not enough disk space.".into();
    }
    match err.kind() {
        ErrorKind::StorageFull => "Not enough disk space.".into(),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            "No permission to write to the folder.".into()
        }
        ErrorKind::NotADirectory | ErrorKind::AlreadyExists => {
            "Could not create the download folder.".into()
        }
        _ => {
            let text = err.to_string();
            if text.is_empty() {
                "Unknown error.".into()
            } else {
                text
            }
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

impl StdError for EngineError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            EngineError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for EngineError {
    fn from(err: std::io::Error) -> Self {
        EngineError::Io(err)
    }
}

impl From<reqwest::Error> for EngineError {
    /// Maps onto the TS `wrapError` codes. reqwest does not expose the OS error code, so this goes by
    /// the underlying `io::ErrorKind` and message text: ENOTFOUND and EAI_AGAIN are indistinguishable
    /// (both come out as ENOTFOUND), as are ECONNRESET, EPIPE and an early EOF (all ECONNRESET).
    fn from(err: reqwest::Error) -> Self {
        let mut chain: Vec<&(dyn StdError + 'static)> = Vec::new();
        let mut current: Option<&(dyn StdError + 'static)> = Some(&err);
        while let Some(e) = current {
            chain.push(e);
            current = e.source();
        }
        let text = chain
            .iter()
            .map(|e| e.to_string().to_lowercase())
            .collect::<Vec<_>>()
            .join(" | ");
        let io_kind = chain
            .iter()
            .find_map(|e| e.downcast_ref::<std::io::Error>())
            .map(|e| e.kind());

        if err.is_timeout() || io_kind == Some(ErrorKind::TimedOut) {
            return Self::network(TIMEOUT_MESSAGE, Some("ETIMEDOUT"));
        }
        if text.contains("dns error")
            || text.contains("failed to lookup")
            || text.contains("no such host")
        {
            return Self::network(
                "Server not found. Check your internet connection.",
                Some("ENOTFOUND"),
            );
        }
        match io_kind {
            Some(ErrorKind::ConnectionRefused) => {
                return Self::network("The server refused the connection.", Some("ECONNREFUSED"));
            }
            Some(
                ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof,
            ) => return Self::network("The connection was lost.", Some("ECONNRESET")),
            _ => {}
        }
        if text.contains("connection closed")
            || text.contains("connection reset")
            || text.contains("channel closed")
        {
            return Self::network("The connection was lost.", Some("ECONNRESET"));
        }
        let detail = chain
            .last()
            .map(|e| e.to_string())
            .unwrap_or_else(|| err.to_string());
        Self::network(format!("Connection error: {detail}"), None)
    }
}

/// One shared connection pool for every download.
#[derive(Clone)]
pub struct HttpClient {
    client: Client,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient {
    pub fn new() -> Self {
        Self::with_idle_timeout(DEFAULT_IDLE_TIMEOUT)
    }

    /// `idle_timeout` bounds connecting and every wait for data, not the whole transfer.
    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        let client = crate::net::build_client(|| {
            Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .connect_timeout(idle_timeout)
                .read_timeout(idle_timeout)
                .pool_max_idle_per_host(256)
        })
        .expect("HTTP client configuration is valid");
        Self { client }
    }

    /// GET `url`, following up to ten redirects (the Cookie header is dropped when the host changes).
    /// `range` is an inclusive byte range; `None` as its end means "to the end". Any status is
    /// returned as a response; only transport problems are errors. Cancelling returns `Aborted`.
    /// Caller headers with an invalid name are skipped; a value is sent the way Node sends it (see
    /// `header_value`), and one Node refuses fails the request. The Cookie comparison mirrors JS
    /// `URL.host`: host plus non-default port, so http -> https on the same host keeps it.
    pub async fn get(
        &self,
        url: &str,
        headers: &Headers,
        range: Option<(u64, Option<u64>)>,
        cancel: &CancellationToken,
    ) -> Result<Response, EngineError> {
        let mut target = Url::parse(url)
            .map_err(|_| EngineError::network(format!("Invalid address: {url}"), None))?;
        let mut headers = headers.clone();
        let mut redirects_left = MAX_REDIRECTS;
        loop {
            if target.scheme() != "http" && target.scheme() != "https" {
                return Err(EngineError::network(
                    format!("Unsupported protocol: {}:", target.scheme()),
                    None,
                ));
            }
            if cancel.is_cancelled() {
                return Err(EngineError::Aborted);
            }
            let request = self
                .client
                .get(target.clone())
                .headers(build_headers(&headers, range)?);
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(EngineError::Aborted),
                sent = request.send() => sent.map_err(EngineError::from)?,
            };
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let redirect = matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            );
            let Some(location) = location.filter(|_| redirect) else {
                return Ok(response);
            };
            drop(response);
            if redirects_left == 0 {
                return Err(EngineError::network("Too many redirects.", None));
            }
            redirects_left -= 1;
            let next = target
                .join(&location)
                .map_err(|_| EngineError::network(format!("Invalid address: {location}"), None))?;
            if host_key(&next) != host_key(&target) {
                headers.retain(|name, _| !name.eq_ignore_ascii_case("cookie"));
            }
            target = next;
        }
    }
}

fn host_key(url: &Url) -> (Option<String>, Option<u16>) {
    (url.host_str().map(str::to_string), url.port())
}

/// A header value as Node's `http` sends it: every character up to U+00FF as one latin1 byte.
/// A value Node refuses (a character above U+00FF, a control character other than tab, DEL) is
/// Node's `Invalid character in header content` error.
fn header_value(name: &str, value: &str) -> Result<HeaderValue, EngineError> {
    let invalid = || {
        EngineError::network(
            format!("Invalid character in header content [\"{name}\"]"),
            None,
        )
    };
    let bytes = value
        .chars()
        .map(|c| match u32::from(c) {
            n @ (0x09 | 0x20..=0x7e | 0x80..=0xff) => Ok(n as u8),
            _ => Err(invalid()),
        })
        .collect::<Result<Vec<u8>, _>>()?;
    HeaderValue::from_bytes(&bytes).map_err(|_| invalid())
}

fn build_headers(
    extra: &Headers,
    range: Option<(u64, Option<u64>)>,
) -> Result<HeaderMap, EngineError> {
    let mut map = HeaderMap::new();
    map.insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_static(DEFAULT_USER_AGENT),
    );
    map.insert(reqwest::header::ACCEPT, HeaderValue::from_static("*/*"));
    for (name, value) in extra {
        if let Ok(header) = HeaderName::from_bytes(name.as_bytes()) {
            map.insert(header, header_value(name, value)?);
        }
    }
    map.insert(
        reqwest::header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    if let Some((start, end)) = range {
        let end = end.map(|e| e.to_string()).unwrap_or_default();
        if let Ok(value) = HeaderValue::from_str(&format!("bytes={start}-{end}")) {
            map.insert(reqwest::header::RANGE, value);
        }
    }
    Ok(map)
}
