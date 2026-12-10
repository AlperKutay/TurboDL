//! Asks a server about a file with a one-byte range request (port of `engine/probe.ts`).

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use reqwest::header::{
    CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED,
};
use tokio_util::sync::CancellationToken;

use super::http::{EngineError, Headers, HttpClient};
use crate::filename::{filename_from_url, parse_content_disposition};

static UNSATISFIED_RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)bytes\s+\*/(\d+)").unwrap());
static PARTIAL_RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)bytes\s+\d+-\d+/(\d+|\*)").unwrap());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub final_url: String,
    pub size: Option<u64>,
    pub resumable: bool,
    pub filename: Option<String>,
    pub mime: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// Ask for byte 0 only: tells us the size, range support and the server-side name.
pub async fn probe(
    client: &HttpClient,
    url: &str,
    headers: &Headers,
    timeout: Duration,
) -> Result<ProbeResult, EngineError> {
    probe_cancellable(client, url, headers, timeout, &CancellationToken::new()).await
}

/// `probe`, abortable with `cancel`.
pub async fn probe_cancellable(
    client: &HttpClient,
    url: &str,
    headers: &Headers,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<ProbeResult, EngineError> {
    let res = tokio::time::timeout(
        timeout,
        client.get(url, headers, Some((0, Some(0))), cancel),
    )
    .await
    .map_err(|_| {
        EngineError::network("The server is not responding (timeout).", Some("ETIMEDOUT"))
    })??;

    // Node reads header bytes as latin1; `parse_content_disposition` repairs the UTF-8 mojibake that
    // produces, so decode byte-per-char instead of requiring ASCII.
    let header = |name| {
        res.headers().get(name).map(|v| {
            v.as_bytes()
                .iter()
                .map(|&b| char::from(b))
                .collect::<String>()
        })
    };
    let status = res.status().as_u16();
    let content_range = header(CONTENT_RANGE).unwrap_or_default();
    let mut size = None;
    let mut resumable = false;
    if status == 416 {
        let caps = UNSATISFIED_RANGE
            .captures(&content_range)
            .ok_or(EngineError::Http(416))?;
        size = caps[1].parse().ok();
    } else if status >= 400 {
        return Err(EngineError::Http(status));
    } else if status == 206 {
        if let Some(caps) = PARTIAL_RANGE.captures(&content_range)
            && &caps[1] != "*"
        {
            size = caps[1].parse().ok();
            resumable = size.is_some();
        }
    } else {
        size = header(CONTENT_LENGTH).and_then(|raw| raw.trim().parse().ok());
    }

    let mime = header(CONTENT_TYPE)
        .and_then(|v| v.split(';').next().map(|m| m.trim().to_string()))
        .filter(|m| !m.is_empty());
    let final_url = res.url().to_string();
    let filename = parse_content_disposition(header(CONTENT_DISPOSITION).as_deref())
        .or_else(|| filename_from_url(&final_url));
    Ok(ProbeResult {
        final_url,
        size,
        resumable,
        filename,
        mime,
        etag: header(ETAG),
        last_modified: header(LAST_MODIFIED),
    })
}
