//! Downloads one segment into the shared temp file (port of `engine/segment-worker.ts`).

use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use regex::Regex;
use reqwest::Response;
use reqwest::header::CONTENT_RANGE;
use tokio_util::sync::CancellationToken;

use super::http::{EngineError, Headers, HttpClient, TIMEOUT_MESSAGE};
use super::speed::SpeedMeter;
use crate::model::{DownloadRecord, Segment};

static RANGE_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)bytes\s+(\d+)-").unwrap());

/// Locks `mutex`, carrying on with the data if a holder panicked.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs blocking file work off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(_) => Err(io::Error::other("The file operation was cancelled.")),
    }
}

/// Writes all of `data` at byte `pos` of `file`. Positioned writes need no shared cursor, so
/// several workers can write into one file handle at once.
pub(crate) async fn write_at(file: Arc<File>, data: Bytes, pos: u64) -> io::Result<()> {
    blocking(move || write_all_at(&file, &data, pos)).await
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut pos: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, pos) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                pos += n as u64;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], pos: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, pos)
}

fn timeout_error() -> EngineError {
    EngineError::network(TIMEOUT_MESSAGE, Some("ETIMEDOUT"))
}

/// `fut`, failing with the timeout error when it takes longer than `idle`.
pub(crate) async fn with_idle<T>(
    idle: Duration,
    fut: impl Future<Output = Result<T, EngineError>>,
) -> Result<T, EngineError> {
    tokio::time::timeout(idle, fut)
        .await
        .unwrap_or_else(|_| Err(timeout_error()))
}

/// The next piece of `res`'s body; `None` at its end. Waits at most `idle` and stops on `cancel`.
pub(crate) async fn next_chunk(
    res: &mut Response,
    cancel: &CancellationToken,
    idle: Duration,
) -> Result<Option<Bytes>, EngineError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(EngineError::Aborted),
        next = tokio::time::timeout(idle, res.chunk()) => match next {
            Ok(chunk) => chunk.map_err(EngineError::from),
            Err(_) => Err(timeout_error()),
        },
    }
}

/// What every worker of one run shares.
pub(crate) struct WorkerContext {
    pub client: HttpClient,
    pub url: String,
    pub headers: Headers,
    pub file: Arc<File>,
    pub record: Arc<Mutex<DownloadRecord>>,
    pub meter: Arc<Mutex<SpeedMeter>>,
    pub cancel: CancellationToken,
    pub idle_timeout: Duration,
    /// Most bytes asked for in one request (YouTube slows down bigger ranges); `None` = the whole segment.
    pub chunk_size: Option<u64>,
}

fn find(segments: &mut [Segment], start: u64) -> Option<&mut Segment> {
    segments.iter_mut().find(|s| s.start == start)
}

/// Downloads the segment that starts at `start`. Respects its `end` shrinking while it runs
/// (dynamic split): the end is read under the record lock before every write.
pub(crate) struct SegmentWorker {
    start: u64,
    /// Bytes of the write in flight. Only changed under the record lock, so a split (which reads
    /// it under the same lock) never hands out bytes that are being written.
    reserved: Arc<AtomicU64>,
    ctx: Arc<WorkerContext>,
}

/// Next byte offset a worker will write, including a write in flight.
pub(crate) fn position(segment: &Segment, reserved: &AtomicU64) -> u64 {
    segment.start + segment.received + reserved.load(Ordering::SeqCst)
}

impl SegmentWorker {
    pub fn new(start: u64, reserved: Arc<AtomicU64>, ctx: Arc<WorkerContext>) -> Self {
        Self {
            start,
            reserved,
            ctx,
        }
    }

    pub async fn run(self) -> Result<(), EngineError> {
        loop {
            let (from, to) = {
                let mut rec = lock(&self.ctx.record);
                let Some(seg) = find(&mut rec.segments, self.start) else {
                    return Ok(());
                };
                let from = seg.start + seg.received;
                if from > seg.end {
                    return Ok(());
                }
                let to = match self.ctx.chunk_size {
                    Some(chunk) if chunk > 0 => seg.end.min(from + chunk - 1),
                    _ => seg.end,
                };
                (from, to)
            };
            self.fetch_range(from, to).await?;
        }
    }

    /// One request for `[from, to]`. The answer is read to its end so the socket goes back to the pool.
    async fn fetch_range(&self, from: u64, to: u64) -> Result<(), EngineError> {
        let ctx = &self.ctx;
        let mut res = with_idle(
            ctx.idle_timeout,
            ctx.client
                .get(&ctx.url, &ctx.headers, Some((from, Some(to))), &ctx.cancel),
        )
        .await?;
        let status = res.status().as_u16();
        if status >= 400 {
            return Err(EngineError::Http(status));
        }
        let range_start = res
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| RANGE_START.captures(v))
            .and_then(|caps| caps[1].parse::<u64>().ok());
        if status != 206 || range_start != Some(from) {
            return Err(EngineError::RangeNotSupported);
        }

        while let Some(chunk) = next_chunk(&mut res, &ctx.cancel, ctx.idle_timeout).await? {
            let (pos, len) = {
                let mut rec = lock(&ctx.record);
                let Some(seg) = find(&mut rec.segments, self.start) else {
                    break;
                };
                let pos = seg.start + seg.received;
                let last = seg.end.min(to);
                if pos > last {
                    break;
                }
                let len = (chunk.len() as u64).min(last - pos + 1);
                self.reserved.store(len, Ordering::SeqCst);
                (pos, len)
            };
            let written = write_at(ctx.file.clone(), chunk.slice(..len as usize), pos).await;
            {
                let mut rec = lock(&ctx.record);
                if written.is_ok() {
                    if let Some(seg) = find(&mut rec.segments, self.start) {
                        seg.received += len;
                    }
                    rec.received += len;
                }
                self.reserved.store(0, Ordering::SeqCst);
            }
            written?;
            lock(&ctx.meter).add(len);
        }

        let mut rec = lock(&ctx.record);
        let unfinished = find(&mut rec.segments, self.start)
            .is_some_and(|seg| seg.start + seg.received <= seg.end.min(to));
        if unfinished {
            if ctx.cancel.is_cancelled() {
                return Err(EngineError::Aborted);
            }
            return Err(EngineError::network(
                "The connection closed early.",
                Some("EPREMATURE"),
            ));
        }
        Ok(())
    }
}
