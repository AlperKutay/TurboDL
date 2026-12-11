//! Fragment plans and the fragment downloader (TS `engine/fragments.ts`): the pieces of a stream
//! track are fetched in parallel, decrypted when AES-128 encrypted, and appended strictly in order.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use bytes::Bytes;
use reqwest::Url;
use reqwest::header::CONTENT_LENGTH;
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::http::{EngineError, Headers, HttpClient};
use super::task::retry_wait;
use super::worker::{blocking, lock, next_chunk, with_idle, write_at};
use crate::model::FragProgress;

const INVALID_KEY: &str = "The stream's encryption key is invalid.";
const DECRYPT_FAILED: &str = "Could not decrypt a stream segment.";

/// AES-128-CBC key of a fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentKey {
    pub url: String,
    /// `None`: the IV is the fragment's media sequence number.
    pub iv: Option<[u8; 16]>,
}

/// Inclusive byte range inside a fragment's URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub url: String,
    pub range: Option<ByteRange>,
    /// Absent for clear fragments.
    pub key: Option<FragmentKey>,
    /// Media sequence number (HLS).
    pub sequence: u64,
}

impl Fragment {
    pub fn new(url: String, sequence: u64) -> Self {
        Self {
            url,
            range: None,
            key: None,
            sequence,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FragmentPlan {
    pub init: Option<Fragment>,
    pub fragments: Vec<Fragment>,
}

pub struct FragmentRunOptions {
    pub client: HttpClient,
    /// The file the fragments are appended to.
    pub path: PathBuf,
    pub plan: FragmentPlan,
    /// Updated as fragments are appended; starts over when `count` does not match the plan.
    pub progress: Arc<Mutex<FragProgress>>,
    pub headers: Headers,
    /// The Cookie header only goes to this host (the playlist's).
    pub cookie_host: Option<String>,
    /// Pause or cancel: the run stops with `EngineError::Aborted`.
    pub cancel: CancellationToken,
    /// Fragments fetched at once (read before every launch).
    pub connections: Arc<dyn Fn() -> usize + Send + Sync>,
    /// Called with every piece of body received (keys and retried attempts included).
    pub on_bytes: Arc<dyn Fn(u64) + Send + Sync>,
    pub idle_timeout: Duration,
    pub max_retries: u32,
    pub retry_base: Duration,
}

impl FragmentRunOptions {
    /// Options with the TS defaults: no extra headers, 30 s idle timeout, 8 retries from 1 s.
    pub fn new(
        client: HttpClient,
        path: PathBuf,
        plan: FragmentPlan,
        progress: Arc<Mutex<FragProgress>>,
        cancel: CancellationToken,
        connections: Arc<dyn Fn() -> usize + Send + Sync>,
    ) -> Self {
        Self {
            client,
            path,
            plan,
            progress,
            headers: Headers::new(),
            cookie_host: None,
            cancel,
            connections,
            on_bytes: Arc::new(|_| {}),
            idle_timeout: Duration::from_secs(30),
            max_retries: 8,
            retry_base: Duration::from_secs(1),
        }
    }
}

/// The IV of a fragment without an explicit one: its sequence number, big-endian, in the last 8 bytes.
pub fn sequence_iv(sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

/// Headers for one request: the Cookie header stays on the host it came from.
pub fn headers_for(headers: &Headers, url: &str, cookie_host: Option<&str>) -> Headers {
    let Some(cookie_host) = cookie_host.filter(|h| !h.is_empty()) else {
        return headers.clone();
    };
    let is_cookie = |name: &String| name.eq_ignore_ascii_case("cookie");
    if !headers.keys().any(is_cookie) {
        return headers.clone();
    }
    // an invalid URL fails in the request itself
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    if host == cookie_host {
        return headers.clone();
    }
    headers
        .iter()
        .filter(|(name, _)| !is_cookie(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Errors worth another attempt (TS `retryable`).
fn retryable(err: &EngineError) -> bool {
    match err {
        EngineError::Aborted | EngineError::RangeNotSupported | EngineError::Other(_) => false,
        EngineError::Http(status) => *status >= 500 || *status == 408 || *status == 429,
        EngineError::Network { .. } | EngineError::Io(_) => true,
    }
}

/// Fetches and decrypts fragments; shared by every load of one run.
struct Loader {
    client: HttpClient,
    headers: Headers,
    cookie_host: Option<String>,
    /// Cancelled by the caller or when the run fails.
    cancel: CancellationToken,
    on_bytes: Arc<dyn Fn(u64) + Send + Sync>,
    idle_timeout: Duration,
    max_retries: u32,
    retry_base: Duration,
    /// One key per key URI, fetched once; a failed fetch is not kept.
    keys: Mutex<HashMap<String, Arc<OnceCell<[u8; 16]>>>>,
}

impl Loader {
    async fn fetch_body(
        &self,
        url: &str,
        headers: &Headers,
        range: Option<ByteRange>,
    ) -> Result<Vec<u8>, EngineError> {
        let mut res = with_idle(
            self.idle_timeout,
            self.client.get(
                url,
                headers,
                range.map(|r| (r.start, Some(r.end))),
                &self.cancel,
            ),
        )
        .await?;
        let status = res.status().as_u16();
        if status >= 400 {
            return Err(EngineError::Http(status));
        }
        if range.is_some() && status != 206 {
            return Err(EngineError::RangeNotSupported);
        }
        let expected = res
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let mut body = Vec::new();
        while let Some(chunk) = next_chunk(&mut res, &self.cancel, self.idle_timeout).await? {
            body.extend_from_slice(&chunk);
            (self.on_bytes)(chunk.len() as u64);
        }
        if expected.is_some_and(|e| (body.len() as u64) < e) {
            return Err(EngineError::network(
                "The connection closed early.",
                Some("EPREMATURE"),
            ));
        }
        Ok(body)
    }

    /// The body of `url`, retried with backoff on errors worth it.
    async fn get(&self, url: &str, range: Option<ByteRange>) -> Result<Vec<u8>, EngineError> {
        let headers = headers_for(&self.headers, url, self.cookie_host.as_deref());
        let mut attempt = 1u32;
        loop {
            let err = match self.fetch_body(url, &headers, range).await {
                Ok(body) => return Ok(body),
                Err(err) => err,
            };
            if self.cancel.is_cancelled() {
                return Err(EngineError::Aborted);
            }
            if !retryable(&err) || attempt > self.max_retries {
                return Err(err);
            }
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(EngineError::Aborted),
                () = tokio::time::sleep(retry_wait(self.retry_base, attempt)) => {}
            }
            attempt += 1;
        }
    }

    async fn key_for(&self, url: &str) -> Result<[u8; 16], EngineError> {
        let cell = lock(&self.keys).entry(url.to_string()).or_default().clone();
        let key = cell
            .get_or_try_init(|| async {
                let key = self.get(url, None).await?;
                <[u8; 16]>::try_from(key.as_slice())
                    .map_err(|_| EngineError::Other(INVALID_KEY.into()))
            })
            .await?;
        Ok(*key)
    }

    async fn load(&self, f: &Fragment) -> Result<Vec<u8>, EngineError> {
        let mut body = self.get(&f.url, f.range).await?;
        let Some(key) = &f.key else {
            return Ok(body);
        };
        let secret = self.key_for(&key.url).await?;
        let iv = key.iv.unwrap_or_else(|| sequence_iv(f.sequence));
        let clear = cbc::Decryptor::<Aes128>::new(&secret.into(), &iv.into())
            .decrypt_padded::<Pkcs7>(body.as_mut_slice())
            .map_err(|_| EngineError::Other(DECRYPT_FAILED.into()))?
            .len();
        body.truncate(clear);
        Ok(body)
    }
}

/// Opens the output: kept (`r+`) and cut to `bytes` when resuming, else created empty (`w`).
fn open_output(path: &Path, bytes: u64) -> std::io::Result<File> {
    let file = if bytes > 0 {
        OpenOptions::new().read(true).write(true).open(path)?
    } else {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?
    };
    file.set_len(bytes)?;
    Ok(file)
}

/// Downloads `plan` into one file: fragments run in parallel, are appended strictly in order,
/// and at most 2 × connections fragments are held in memory. `progress` always describes what
/// is on disk (the file may be longer after a failed write; a resume cuts it back).
pub async fn download_fragments(o: FragmentRunOptions) -> Result<(), EngineError> {
    let FragmentRunOptions {
        client,
        path,
        plan,
        progress,
        headers,
        cookie_host,
        cancel,
        connections,
        on_bytes,
        idle_timeout,
        max_retries,
        retry_base,
    } = o;
    let start_bytes = {
        let mut p = lock(&progress);
        if p.count != plan.fragments.len() as u64 {
            p.count = plan.fragments.len() as u64;
            p.init_done = false;
            p.done = 0;
            p.bytes = 0;
        }
        p.bytes
    };
    let inner = cancel.child_token();
    let loader = Arc::new(Loader {
        client,
        headers,
        cookie_host,
        cancel: inner.clone(),
        on_bytes,
        idle_timeout,
        max_retries,
        retry_base,
        keys: Mutex::new(HashMap::new()),
    });
    let file = Arc::new(blocking(move || open_output(&path, start_bytes)).await?);
    let result = run(&plan, &progress, &loader, &file, connections.as_ref()).await;
    inner.cancel();
    result
}

async fn run(
    plan: &FragmentPlan,
    progress: &Mutex<FragProgress>,
    loader: &Arc<Loader>,
    file: &Arc<File>,
    connections: &(dyn Fn() -> usize + Send + Sync),
) -> Result<(), EngineError> {
    let (mut pos, init_done, mut done) = {
        let p = lock(progress);
        (p.bytes, p.init_done, p.done)
    };
    if let Some(init) = &plan.init
        && !init_done
    {
        let data = loader.load(init).await?;
        let len = data.len() as u64;
        write_at(file.clone(), Bytes::from(data), pos).await?;
        pos += len;
        let mut p = lock(progress);
        p.init_done = true;
        p.bytes = pos;
    }

    let total = plan.fragments.len() as u64;
    let mut ready: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut next = done;
    let mut failure: Option<EngineError> = None;
    let mut loads: JoinSet<(u64, Result<Vec<u8>, EngineError>)> = JoinSet::new();
    loop {
        // Append what is ready, in order. A write is never cut short, so `progress` matches the file.
        while failure.is_none()
            && let Some(data) = ready.remove(&done)
        {
            let len = data.len() as u64;
            match write_at(file.clone(), Bytes::from(data), pos).await {
                Ok(()) => {
                    pos += len;
                    done += 1;
                    let mut p = lock(progress);
                    p.done = done;
                    p.bytes = pos;
                }
                Err(err) => {
                    failure = Some(err.into());
                    loader.cancel.cancel();
                }
            }
        }

        if failure.is_none() && loader.cancel.is_cancelled() {
            failure = Some(EngineError::Aborted);
        }
        if failure.is_none() {
            let width = connections().max(1) as u64;
            while (loads.len() as u64) < width && next < total && next < done + width * 2 {
                let index = next;
                next += 1;
                let loader = loader.clone();
                let fragment = plan.fragments[index as usize].clone();
                loads.spawn(async move { (index, loader.load(&fragment).await) });
            }
        }

        // Every index in [done, next) is loading or ready, so with nothing loading the
        // run is over: failed, or every fragment appended.
        let Some(joined) = loads.join_next().await else {
            return match failure {
                Some(err) => Err(err),
                None => {
                    debug_assert!(done >= total);
                    Ok(())
                }
            };
        };
        match joined {
            Ok((index, Ok(data))) => {
                ready.insert(index, data);
            }
            Ok((_, Err(err))) => {
                if failure.is_none() {
                    failure = Some(err);
                    loader.cancel.cancel();
                }
            }
            Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
            Err(_) => {
                failure.get_or_insert(EngineError::Aborted);
            }
        }
    }
}
