//! The segmented HTTP download task (port of `engine/download-task.ts` and the `TaskHandle` of `task.ts`).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::http::{EngineError, Headers, HttpClient};
use super::probe::probe_cancellable;
use super::segments::{
    insert_segment, is_segment_done, plan_segments, segments_valid, split_largest, total_received,
};
use super::speed::{SpeedMeter, estimate_eta};
use super::worker::{
    SegmentWorker, WorkerContext, blocking, lock, next_chunk, position, with_idle, write_at,
};
use crate::consts::{MIN_SPLIT_REMAINING, TEMP_SUFFIX};
use crate::filename::unique_name;
use crate::model::{DownloadRecord, DownloadStatus};

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const NOTE_FOR: Duration = Duration::from_secs(5);
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);

/// A running unit of work for one download record.
pub trait TaskHandle: Send + Sync {
    /// A copy of the live record.
    fn record(&self) -> DownloadRecord;
    /// Bytes per second; 0 unless downloading.
    fn speed(&self) -> f64;
    /// Seconds left, when the size and a speed are known.
    fn eta(&self) -> Option<f64>;
    fn connections(&self) -> usize;
    /// A short notice for the user, shown for a few seconds.
    fn note(&self) -> Option<String>;
    fn pause(&self);
    /// Runs until completed, paused or failed. Never errors; sets the record's status.
    fn start(self: Arc<Self>) -> BoxFuture<'static, ()>;
}

#[derive(Clone)]
pub struct HttpTaskOptions {
    pub max_connections: Arc<dyn Fn() -> usize + Send + Sync>,
    pub idle_timeout: Duration,
    pub max_retries: u32,
    pub retry_base: Duration,
    /// Most bytes per request, see the segment worker; `None` = the whole segment.
    pub chunk_size: Option<u64>,
}

impl HttpTaskOptions {
    pub fn new(max_connections: Arc<dyn Fn() -> usize + Send + Sync>) -> Self {
        Self {
            max_connections,
            idle_timeout: Duration::from_secs(30),
            max_retries: 8,
            retry_base: Duration::from_secs(1),
            chunk_size: None,
        }
    }
}

fn is_fatal_io(err: &std::io::Error) -> bool {
    // ENOSPC (and the Windows disk-full codes) and EBADF (ERROR_INVALID_HANDLE on Windows).
    #[cfg(windows)]
    const FATAL_CODES: [i32; 3] = [39, 112, 6];
    #[cfg(not(windows))]
    const FATAL_CODES: [i32; 3] = [28, 28, 9];
    matches!(
        err.kind(),
        ErrorKind::StorageFull
            | ErrorKind::PermissionDenied
            | ErrorKind::ReadOnlyFilesystem
            | ErrorKind::NotADirectory
            | ErrorKind::AlreadyExists
            | ErrorKind::IsADirectory
    ) || err.raw_os_error().is_some_and(|c| FATAL_CODES.contains(&c))
}

/// Errors that retrying will not fix.
pub fn is_fatal(err: &EngineError) -> bool {
    match err {
        EngineError::RangeNotSupported => true,
        EngineError::Http(status) => *status < 500 && *status != 408 && *status != 429,
        EngineError::Io(io) => is_fatal_io(io),
        EngineError::Network { .. } | EngineError::Aborted | EngineError::Other(_) => false,
    }
}

/// What a server answers when it allows fewer connections per client than we opened.
pub fn is_limit_error(err: &EngineError) -> bool {
    matches!(
        err,
        EngineError::RangeNotSupported | EngineError::Http(403 | 429 | 503)
    )
}

/// `min(30 s, base * 2^(attempt - 1))`.
pub(crate) fn retry_wait(base: Duration, attempt: u32) -> Duration {
    2u32.checked_pow(attempt.saturating_sub(1))
        .and_then(|factor| base.checked_mul(factor))
        .map_or(MAX_RETRY_WAIT, |wait| wait.min(MAX_RETRY_WAIT))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn temp_path(rec: &DownloadRecord) -> PathBuf {
    PathBuf::from(&rec.dir).join(format!("{}{TEMP_SUFFIX}", rec.filename))
}

/// Both values set and different (TS `!!a && !!b && a !== b`).
fn differs(old: Option<&str>, new: Option<&str>) -> bool {
    matches!((old, new), (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() && a != b)
}

/// Creates (or empties) the file at `path` (fs `"w"`).
fn create_file(path: &PathBuf) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

/// The bookkeeping of one segmented run; only the coordinator loop touches it.
struct Run {
    ctx: Arc<WorkerContext>,
    /// Running workers by segment start, with the bytes of their write in flight.
    workers: HashMap<u64, Arc<AtomicU64>>,
    set: JoinSet<(u64, Result<(), EngineError>)>,
    failures: HashMap<u64, u32>,
    /// Segments waiting to be retried, by segment start.
    backoff: HashMap<u64, Instant>,
    /// Lowered when the server refuses extra connections; only for this run.
    cap: usize,
}

impl Run {
    fn launch(&mut self, start: u64) {
        let reserved = Arc::new(AtomicU64::new(0));
        self.workers.insert(start, reserved.clone());
        let worker = SegmentWorker::new(start, reserved, self.ctx.clone());
        self.set.spawn(async move { (start, worker.run().await) });
    }
}

pub struct HttpDownloadTask {
    record: Arc<Mutex<DownloadRecord>>,
    opts: HttpTaskOptions,
    client: HttpClient,
    meter: Arc<Mutex<SpeedMeter>>,
    flash: Mutex<Option<(String, std::time::Instant)>>,
    cancel: Mutex<Option<CancellationToken>>,
    pause_requested: AtomicBool,
    workers: AtomicUsize,
    single_active: AtomicBool,
}

impl HttpDownloadTask {
    pub fn new(record: DownloadRecord, opts: HttpTaskOptions, client: HttpClient) -> Self {
        Self {
            record: Arc::new(Mutex::new(record)),
            opts,
            client,
            meter: Arc::new(Mutex::new(SpeedMeter::default())),
            flash: Mutex::new(None),
            cancel: Mutex::new(None),
            pause_requested: AtomicBool::new(false),
            workers: AtomicUsize::new(0),
            single_active: AtomicBool::new(false),
        }
    }

    fn paused(&self) -> bool {
        self.pause_requested.load(Ordering::SeqCst)
    }

    async fn download(&self, cancel: &CancellationToken) -> Result<(), EngineError> {
        let (url, headers) = {
            let rec = lock(&self.record);
            let headers: Headers = rec
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (rec.url.clone(), headers)
        };
        let info = probe_cancellable(&self.client, &url, &headers, PROBE_TIMEOUT, cancel).await?;
        let (dir, size, resumable) = {
            let mut rec = lock(&self.record);
            let changed = !rec.segments.is_empty()
                && (info.size != rec.size
                    || differs(rec.etag.as_deref(), info.etag.as_deref())
                    || differs(rec.last_modified.as_deref(), info.last_modified.as_deref()));
            if changed || !info.resumable {
                rec.segments.clear();
                rec.received = 0;
            }
            rec.size = info.size;
            rec.resumable = info.resumable;
            rec.etag = info.etag;
            rec.last_modified = info.last_modified;
            (PathBuf::from(&rec.dir), rec.size, rec.resumable)
        };
        blocking(move || std::fs::create_dir_all(dir)).await?;

        match size {
            Some(size) if resumable && size > 0 => {
                let file = self.open_segmented_file(size).await?;
                match self
                    .run_segmented(file, cancel.child_token(), &url, &headers)
                    .await
                {
                    Ok(()) => {}
                    Err(EngineError::RangeNotSupported) if !self.paused() => {
                        {
                            let mut rec = lock(&self.record);
                            rec.resumable = false;
                            rec.segments.clear();
                            rec.received = 0;
                        }
                        let file = self.create_temp().await?;
                        self.run_single(file, cancel, &url, &headers).await?;
                    }
                    Err(err) => return Err(err),
                }
            }
            _ => {
                let file = self.create_temp().await?;
                self.run_single(file, cancel, &url, &headers).await?;
            }
        }

        if self.paused() {
            lock(&self.record).status = DownloadStatus::Paused;
            return Ok(());
        }
        self.finalize().await
    }

    async fn create_temp(&self) -> Result<File, EngineError> {
        let path = temp_path(&lock(&self.record));
        Ok(blocking(move || create_file(&path)).await?)
    }

    /// Reuses the temp file when the saved segments still describe it, else starts it over.
    async fn open_segmented_file(&self, size: u64) -> Result<File, EngineError> {
        let (reusable, path) = {
            let rec = lock(&self.record);
            let reusable = !rec.segments.is_empty() && segments_valid(&rec.segments, size);
            (reusable, temp_path(&rec))
        };
        if reusable {
            let p = path.clone();
            let reused = blocking(move || match std::fs::metadata(&p) {
                Ok(meta) if meta.is_file() && meta.len() == size => {
                    OpenOptions::new().read(true).write(true).open(&p).map(Some)
                }
                _ => Ok(None),
            })
            .await?;
            if let Some(file) = reused {
                return Ok(file);
            }
        }
        let connections = (self.opts.max_connections)().max(1);
        {
            let mut rec = lock(&self.record);
            rec.segments = plan_segments(size, connections);
            rec.received = 0;
        }
        Ok(blocking(move || {
            let file = create_file(&path)?;
            file.set_len(size)?;
            Ok(file)
        })
        .await?)
    }

    /// Downloads the record's segments with up to `max_connections` workers, splitting the largest
    /// active segment whenever a connection is free. `run` is cancelled by a pause (through its
    /// parent) or by a failure; either way every worker is waited for before this returns, so no
    /// write lands after it.
    async fn run_segmented(
        &self,
        file: File,
        run: CancellationToken,
        url: &str,
        headers: &Headers,
    ) -> Result<(), EngineError> {
        let ctx = Arc::new(WorkerContext {
            client: self.client.clone(),
            url: url.to_string(),
            headers: headers.clone(),
            file: Arc::new(file),
            record: self.record.clone(),
            meter: self.meter.clone(),
            cancel: run.clone(),
            idle_timeout: self.opts.idle_timeout,
            chunk_size: self.opts.chunk_size,
        });
        let mut state = Run {
            ctx,
            workers: HashMap::new(),
            set: JoinSet::new(),
            failures: HashMap::new(),
            backoff: HashMap::new(),
            cap: usize::MAX,
        };
        let mut failure: Option<EngineError> = None;
        let mut abort_seen = false;
        self.fill(&mut state);
        loop {
            if state.set.is_empty()
                && (run.is_cancelled() || state.backoff.is_empty() || self.all_done())
            {
                break;
            }
            let next_retry = state.backoff.values().min().copied();
            tokio::select! {
                Some(joined) = state.set.join_next() => {
                    let (start, result) = match joined {
                        Ok(done) => done,
                        Err(err) => std::panic::resume_unwind(err.into_panic()),
                    };
                    self.worker_done(&mut state, start, result, &run, &mut failure);
                }
                () = tokio::time::sleep_until(next_retry.unwrap_or_else(Instant::now)), if next_retry.is_some() => {
                    let now = Instant::now();
                    state.backoff.retain(|_, at| *at > now);
                    self.fill(&mut state);
                }
                () = run.cancelled(), if !abort_seen => {
                    abort_seen = true;
                    state.backoff.clear();
                }
            }
        }
        self.workers.store(0, Ordering::SeqCst);
        failure.map_or(Ok(()), Err)
    }

    fn all_done(&self) -> bool {
        lock(&self.record).segments.iter().all(is_segment_done)
    }

    fn worker_done(
        &self,
        state: &mut Run,
        start: u64,
        result: Result<(), EngineError>,
        run: &CancellationToken,
        failure: &mut Option<EngineError>,
    ) {
        state.workers.remove(&start);
        self.workers.store(state.workers.len(), Ordering::SeqCst);
        let err = match result {
            Ok(()) => {
                state.failures.remove(&start);
                self.fill(state);
                return;
            }
            Err(_) if run.is_cancelled() => return,
            Err(err) => err,
        };
        if is_limit_error(&err) && !state.workers.is_empty() {
            // the server caps connections per client: carry on with the ones that work
            state.cap = state.workers.len();
            *lock(&self.flash) = Some((
                format!("The server allows at most {} connections.", state.cap),
                std::time::Instant::now() + NOTE_FOR,
            ));
            self.fill(state);
            return;
        }
        let count = state.failures.entry(start).or_insert(0);
        *count += 1;
        if is_fatal(&err) || *count > self.opts.max_retries {
            *failure = Some(err);
            run.cancel();
            return;
        }
        let wait = retry_wait(self.opts.retry_base, *count);
        state.backoff.insert(start, Instant::now() + wait);
    }

    /// Launches idle segments up to the limit, then splits the largest active one while no
    /// retry is pending.
    fn fill(&self, state: &mut Run) {
        if state.ctx.cancel.is_cancelled() {
            return;
        }
        let max = (self.opts.max_connections)().min(state.cap).max(1);
        let mut rec = lock(&self.record);
        if rec.segments.iter().all(is_segment_done) {
            return;
        }
        let idle: Vec<u64> = rec
            .segments
            .iter()
            .filter(|s| {
                !is_segment_done(s)
                    && !state.workers.contains_key(&s.start)
                    && !state.backoff.contains_key(&s.start)
            })
            .map(|s| s.start)
            .collect();
        for start in idle {
            if state.workers.len() >= max {
                break;
            }
            state.launch(start);
        }
        while state.workers.len() < max && state.backoff.is_empty() {
            let idle = rec
                .segments
                .iter()
                .any(|s| !is_segment_done(s) && !state.workers.contains_key(&s.start));
            if idle {
                break;
            }
            // Positions are read under the record lock, which every worker holds while it
            // reserves or commits a write, so no byte being written is handed out.
            let positions: HashMap<u64, u64> = rec
                .segments
                .iter()
                .filter_map(|s| {
                    state
                        .workers
                        .get(&s.start)
                        .map(|r| (s.start, position(s, r)))
                })
                .collect();
            let active: Vec<u64> = rec
                .segments
                .iter()
                .map(|s| s.start)
                .filter(|start| positions.contains_key(start))
                .collect();
            let Some(right) = split_largest(
                &mut rec.segments,
                &active,
                |start| positions[&start],
                MIN_SPLIT_REMAINING,
            ) else {
                break;
            };
            let start = right.start;
            insert_segment(&mut rec.segments, right);
            state.launch(start);
        }
        self.workers.store(state.workers.len(), Ordering::SeqCst);
    }

    /// One connection, no ranges; retried from the start.
    async fn run_single(
        &self,
        file: File,
        cancel: &CancellationToken,
        url: &str,
        headers: &Headers,
    ) -> Result<(), EngineError> {
        let file = Arc::new(file);
        let mut attempt = 0u32;
        loop {
            lock(&self.record).received = 0;
            self.single_active.store(true, Ordering::SeqCst);
            let result = self.single_attempt(&file, cancel, url, headers).await;
            self.single_active.store(false, Ordering::SeqCst);
            let Err(err) = result else {
                return Ok(());
            };
            if cancel.is_cancelled() {
                return Err(err);
            }
            attempt += 1;
            if is_fatal(&err) || attempt > self.opts.max_retries {
                return Err(err);
            }
            tokio::select! {
                () = cancel.cancelled() => return Err(EngineError::Aborted),
                () = tokio::time::sleep(retry_wait(self.opts.retry_base, attempt)) => {}
            }
        }
    }

    async fn single_attempt(
        &self,
        file: &Arc<File>,
        cancel: &CancellationToken,
        url: &str,
        headers: &Headers,
    ) -> Result<(), EngineError> {
        let idle = self.opts.idle_timeout;
        let mut res = with_idle(idle, self.client.get(url, headers, None, cancel)).await?;
        let status = res.status().as_u16();
        if status >= 400 {
            return Err(EngineError::Http(status));
        }
        let mut pos = 0u64;
        while let Some(chunk) = next_chunk(&mut res, cancel, idle).await? {
            let len = chunk.len() as u64;
            write_at(file.clone(), chunk, pos).await?;
            pos += len;
            lock(&self.record).received = pos;
            lock(&self.meter).add(len);
        }
        if lock(&self.record).size.is_some_and(|size| pos < size) {
            return Err(EngineError::network(
                "The connection closed early.",
                Some("EPREMATURE"),
            ));
        }
        let f = file.clone();
        blocking(move || f.set_len(pos)).await?;
        lock(&self.record).size = Some(pos);
        Ok(())
    }

    async fn finalize(&self) -> Result<(), EngineError> {
        let (temp, dir, filename) = {
            let rec = lock(&self.record);
            if !rec.segments.is_empty()
                && rec
                    .size
                    .is_some_and(|size| total_received(&rec.segments) != size)
            {
                return Err(EngineError::network(
                    "The download is incomplete.",
                    Some("EINCOMPLETE"),
                ));
            }
            (
                temp_path(&rec),
                PathBuf::from(&rec.dir),
                rec.filename.clone(),
            )
        };
        let final_name = blocking(move || {
            let name = unique_name(&filename, |n| dir.join(n).exists());
            std::fs::rename(&temp, dir.join(&name))?;
            Ok(name)
        })
        .await?;
        let mut rec = lock(&self.record);
        rec.filename = final_name;
        rec.received = rec.size.unwrap_or(rec.received);
        rec.segments.clear();
        rec.status = DownloadStatus::Completed;
        rec.completed_at = Some(now_ms());
        Ok(())
    }
}

impl TaskHandle for HttpDownloadTask {
    fn record(&self) -> DownloadRecord {
        lock(&self.record).clone()
    }

    fn speed(&self) -> f64 {
        let downloading = lock(&self.record).status == DownloadStatus::Downloading;
        if downloading {
            lock(&self.meter).bytes_per_second()
        } else {
            0.0
        }
    }

    fn eta(&self) -> Option<f64> {
        let (size, received) = {
            let rec = lock(&self.record);
            (rec.size, rec.received)
        };
        estimate_eta(size.map(|s| s.saturating_sub(received)), self.speed())
    }

    fn connections(&self) -> usize {
        if self.single_active.load(Ordering::SeqCst) {
            1
        } else {
            self.workers.load(Ordering::SeqCst)
        }
    }

    fn note(&self) -> Option<String> {
        lock(&self.flash)
            .as_ref()
            .filter(|(_, until)| std::time::Instant::now() < *until)
            .map(|(text, _)| text.clone())
    }

    fn pause(&self) {
        self.pause_requested.store(true, Ordering::SeqCst);
        if let Some(cancel) = lock(&self.cancel).as_ref() {
            cancel.cancel();
        }
    }

    fn start(self: Arc<Self>) -> BoxFuture<'static, ()> {
        // Like the TS `start`, this part runs on the call: a pause right after it takes effect.
        self.pause_requested.store(false, Ordering::SeqCst);
        let cancel = CancellationToken::new();
        *lock(&self.cancel) = Some(cancel.clone());
        lock(&self.meter).reset();
        {
            let mut rec = lock(&self.record);
            rec.status = DownloadStatus::Downloading;
            rec.error = None;
        }
        Box::pin(async move {
            let result = self.download(&cancel).await;
            {
                let mut rec = lock(&self.record);
                if let Err(err) = result {
                    if self.paused() || matches!(err, EngineError::Aborted) {
                        rec.status = DownloadStatus::Paused;
                    } else {
                        rec.status = DownloadStatus::Error;
                        rec.error = Some(err.describe());
                    }
                }
                if !rec.segments.is_empty() {
                    rec.received = total_received(&rec.segments);
                }
            }
            self.workers.store(0, Ordering::SeqCst);
            self.single_active.store(false, Ordering::SeqCst);
            *lock(&self.cancel) = None;
        })
    }
}
