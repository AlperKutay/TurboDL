//! One photo or video from Instagram's CDN into a file (TS `fetch-media.ts`).

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::consts::TEMP_SUFFIX;
use crate::engine::http::{EngineError, Headers, HttpClient};

/// One photo or video from Instagram's CDN into `dest`: written under a temporary name and renamed once complete,
/// so a failed or stopped fetch leaves nothing behind. `progress` gets 0..=1 when the server says how large the
/// file is.
pub async fn fetch_media(
    client: &HttpClient,
    url: &str,
    dest: &Path,
    headers: &Headers,
    progress: Option<&(dyn Fn(f64) + Send + Sync)>,
    cancel: &CancellationToken,
) -> Result<(), EngineError> {
    let mut temp = dest.as_os_str().to_owned();
    temp.push(TEMP_SUFFIX);
    let temp = PathBuf::from(temp);
    let result = fetch_into(client, url, dest, &temp, headers, progress, cancel).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

async fn fetch_into(
    client: &HttpClient,
    url: &str,
    dest: &Path,
    temp: &Path,
    headers: &Headers,
    progress: Option<&(dyn Fn(f64) + Send + Sync)>,
    cancel: &CancellationToken,
) -> Result<(), EngineError> {
    let mut response = client.get(url, headers, None, cancel).await?;
    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        return Err(EngineError::Http(status));
    }
    let total = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .map_or(0, |n| n as u64);
    let mut file = tokio::fs::File::create(temp).await?;
    let mut received = 0u64;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(EngineError::Aborted),
            next = response.chunk() => next.map_err(EngineError::from)?,
        };
        let Some(chunk) = chunk else { break };
        received += chunk.len() as u64;
        file.write_all(&chunk).await?;
        if total > 0
            && let Some(progress) = progress
        {
            progress((received as f64 / total as f64).min(1.0));
        }
    }
    file.flush().await?;
    drop(file);
    if total > 0 && received != total {
        return Err(EngineError::network(
            "The connection closed before the file was complete.",
            None,
        ));
    }
    tokio::fs::rename(temp, dest).await?;
    if let Some(progress) = progress {
        progress(1.0);
    }
    Ok(())
}
