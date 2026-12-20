//! A download done by yt-dlp's own downloader (TS `YtdlpTask` of `media/ytdlp-task.ts`): its
//! progress lines drive the record, its file line names the result, and a pause kills its whole
//! process tree.

use std::path::Path;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio_util::sync::CancellationToken;

use super::cookies::with_cookie_file;
use super::process::{DRAIN_WAIT, join_reader, read_tail, spawn_tool};
use super::tools::{StatusFn, ToolPaths};
use super::ytdlp::{
    DEFAULT_FORMAT, YtdlpArgsInput, build_download_args, last_error_line, login_hint, needs_login,
    parse_file_line, parse_progress_line,
};
use super::ytdlp_process::{YTDLP_ENV, YtdlpCommand, ytdlp_command};
use crate::engine::http::EngineError;
use crate::engine::task::TaskHandle;
use crate::engine::worker::lock;
use crate::model::{DownloadRecord, DownloadStatus};

/// Bytes of yt-dlp's stderr kept for the error message.
const STDERR_TAIL: usize = 8000;
/// yt-dlp ended well but named no file and none is there: a page with nothing to download (a
/// site's home page is a feed, often an empty one). Not in the TS, which completed such a
/// download with nothing on disk.
pub const NOTHING_DOWNLOADED: &str = "No downloadable video or audio was found on this page.";

/// Makes sure yt-dlp is there; reports what it is doing ("Preparing video tools: …").
pub type ToolsWithStatus =
    Arc<dyn Fn(StatusFn) -> BoxFuture<'static, Result<ToolPaths, String>> + Send + Sync>;

#[derive(Clone)]
pub struct YtdlpTaskOptions {
    pub tools: ToolsWithStatus,
    pub connections: Arc<dyn Fn() -> usize + Send + Sync>,
    /// `None`: the downloaded yt-dlp itself (tests put a fake in its place).
    pub command: Option<YtdlpCommand>,
}

/// Speed and time left as yt-dlp last reported them.
#[derive(Default)]
struct Live {
    speed: f64,
    eta: Option<f64>,
}

/// How yt-dlp ended; `None` from `run` when it was killed by a pause.
struct RunResult {
    status: ExitStatus,
    stderr: String,
    file_path: Option<String>,
}

pub struct YtdlpTask {
    record: Arc<Mutex<DownloadRecord>>,
    opts: YtdlpTaskOptions,
    note: Arc<Mutex<Option<String>>>,
    live: Arc<Mutex<Live>>,
    /// yt-dlp is running (one connection as far as the list is concerned).
    running: AtomicBool,
    pause_requested: AtomicBool,
    cancel: Mutex<Option<CancellationToken>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Marks the download done with the size of its file.
fn complete(rec: &mut DownloadRecord) {
    match std::fs::metadata(Path::new(&rec.dir).join(&rec.filename)) {
        Ok(meta) => {
            rec.size = Some(meta.len());
            rec.received = meta.len();
        }
        Err(_) => rec.size = Some(rec.received),
    }
    rec.status = DownloadStatus::Completed;
    rec.completed_at = Some(now_ms());
}

/// Reads yt-dlp's stdout: progress lines update the record and `live` (parts downloaded one
/// after the other add up), the file line is returned.
async fn read_progress(
    stdout: Option<impl AsyncRead + Unpin>,
    record: Arc<Mutex<DownloadRecord>>,
    live: Arc<Mutex<Live>>,
) -> Option<String> {
    let mut file_path = None;
    let stdout = stdout?;
    let mut reader = BufReader::new(stdout);
    let mut finished_parts = 0f64;
    let mut last_downloaded = 0f64;
    let mut last_total = 0f64;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader.read_until(b'\n', &mut raw).await {
            Ok(0) | Err(_) => return file_path,
            Ok(_) => {}
        }
        // UTF-8 (PYTHONUTF8); anything else must not end the reading
        let line = String::from_utf8_lossy(&raw);
        if let Some(p) = parse_progress_line(&line) {
            if p.downloaded < last_downloaded {
                finished_parts += if last_total != 0.0 {
                    last_total
                } else {
                    last_downloaded
                };
            }
            last_downloaded = p.downloaded;
            last_total = p.total.unwrap_or(0.0);
            {
                let mut rec = lock(&record);
                rec.received = (finished_parts + p.downloaded).max(0.0) as u64;
                rec.size = p.total.map(|t| (finished_parts + t).max(0.0) as u64);
            }
            let mut live = lock(&live);
            live.speed = p.speed.unwrap_or(0.0);
            live.eta = p.eta;
            continue;
        }
        if let Some(f) = parse_file_line(&line) {
            file_path = Some(f);
        }
    }
}

impl YtdlpTask {
    pub fn new(record: DownloadRecord, opts: YtdlpTaskOptions) -> Self {
        Self {
            record: Arc::new(Mutex::new(record)),
            opts,
            note: Arc::new(Mutex::new(None)),
            live: Arc::new(Mutex::new(Live::default())),
            running: AtomicBool::new(false),
            pause_requested: AtomicBool::new(false),
            cancel: Mutex::new(None),
        }
    }

    fn paused(&self) -> bool {
        self.pause_requested.load(Ordering::SeqCst)
    }

    fn set_status(&self, status: DownloadStatus) {
        lock(&self.record).status = status;
    }

    /// Sets the record's end state; an `Err` is a failure message (shown unless paused).
    async fn download(&self, cancel: &CancellationToken) -> Result<(), String> {
        let on_status: StatusFn = {
            let note = self.note.clone();
            Arc::new(move |message: &str| *lock(&note) = Some(message.to_string()))
        };
        // Waited for even when paused meanwhile (as in the TS): the tools download is shared,
        // and dropping its only waiter would leave it half done until the next caller.
        let paths = (self.opts.tools)(on_status).await;
        *lock(&self.note) = None;
        let paths = paths?;
        if self.paused() {
            self.set_status(DownloadStatus::Paused);
            return Ok(());
        }
        let rec = lock(&self.record).clone();
        tokio::fs::create_dir_all(&rec.dir)
            .await
            .map_err(|e| EngineError::from(e).describe())?;
        let ytdlp = rec.ytdlp.clone();
        let cookies = ytdlp.as_ref().and_then(|y| y.cookies.clone());
        let result = with_cookie_file(cookies.as_deref(), |cookie_file| async {
            let args = build_download_args(&YtdlpArgsInput {
                url: rec.url.clone(),
                output_dir: rec.dir.clone().into(),
                format_selector: ytdlp
                    .as_ref()
                    .map_or(DEFAULT_FORMAT.to_string(), |y| y.format_selector.clone()),
                audio_only: ytdlp.as_ref().is_some_and(|y| y.audio_only),
                headers: rec.headers.clone(),
                ffmpeg_path: paths.ffmpeg.clone(),
                deno_path: paths.deno.clone(),
                connections: (self.opts.connections)() as u32,
                cookie_file,
            });
            let cmd = ytdlp_command(self.opts.command.as_ref(), &paths);
            let mut all = cmd.args;
            all.extend(args);
            self.run(&cmd.file, &all, cancel).await
        })
        .await
        .map_err(|e| e.to_string())??;
        let result = match result {
            Some(result) if !self.paused() => result,
            _ => {
                self.set_status(DownloadStatus::Paused);
                return Ok(());
            }
        };
        let mut rec = lock(&self.record);
        if !result.status.success() {
            let reason = last_error_line(&result.stderr);
            let tried_cookies = cookies.is_some_and(|c| !c.is_empty());
            rec.status = DownloadStatus::Error;
            rec.error = Some(if needs_login(&reason) {
                login_hint(&reason, tried_cookies)
            } else {
                reason
            });
            return Ok(());
        }
        match result.file_path {
            Some(file_path) => {
                let path = Path::new(&file_path);
                if let Some(name) = path.file_name() {
                    rec.filename = name.to_string_lossy().into_owned();
                }
                rec.dir = match path.parent() {
                    Some(dir) if !dir.as_os_str().is_empty() => dir.to_string_lossy().into_owned(),
                    _ => ".".to_string(),
                };
            }
            None if !Path::new(&rec.dir).join(&rec.filename).exists() => {
                rec.status = DownloadStatus::Error;
                rec.error = Some(NOTHING_DOWNLOADED.to_string());
                return Ok(());
            }
            None => {}
        }
        complete(&mut rec);
        Ok(())
    }

    /// Runs yt-dlp to its end; `Ok(None)` when a pause killed it (with its whole tree).
    async fn run(
        &self,
        file: &Path,
        args: &[String],
        cancel: &CancellationToken,
    ) -> Result<Option<RunResult>, String> {
        let mut proc = spawn_tool(file, args, &YTDLP_ENV, None).map_err(|e| e.to_string())?;
        self.running.store(true, Ordering::SeqCst);
        let stdout = tokio::spawn(read_progress(
            proc.child.stdout.take(),
            self.record.clone(),
            self.live.clone(),
        ));
        let stderr = tokio::spawn(read_tail(proc.child.stderr.take(), STDERR_TAIL));
        let exited = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            status = proc.child.wait() => Some(status),
        };
        // also after a normal exit: whatever yt-dlp left running goes with it
        proc.kill_tree();
        self.running.store(false, Ordering::SeqCst);
        let Some(status) = exited else {
            stdout.abort();
            stderr.abort();
            let _ = tokio::time::timeout(DRAIN_WAIT, proc.child.wait()).await;
            return Ok(None);
        };
        let status = status.map_err(|e| e.to_string())?;
        // the file line comes last: read stdout to its end
        let file_path = join_reader(stdout).await;
        let stderr = join_reader(stderr).await;
        Ok(Some(RunResult {
            status,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            file_path,
        }))
    }
}

impl TaskHandle for YtdlpTask {
    fn record(&self) -> DownloadRecord {
        lock(&self.record).clone()
    }

    fn speed(&self) -> f64 {
        lock(&self.live).speed
    }

    fn eta(&self) -> Option<f64> {
        lock(&self.live).eta
    }

    fn connections(&self) -> usize {
        usize::from(self.running.load(Ordering::SeqCst))
    }

    fn note(&self) -> Option<String> {
        lock(&self.note).clone()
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
        {
            let mut rec = lock(&self.record);
            rec.status = DownloadStatus::Downloading;
            rec.error = None;
        }
        Box::pin(async move {
            if let Err(message) = self.download(&cancel).await {
                let mut rec = lock(&self.record);
                if self.paused() {
                    rec.status = DownloadStatus::Paused;
                } else {
                    rec.status = DownloadStatus::Error;
                    rec.error = Some(message);
                }
            }
            self.running.store(false, Ordering::SeqCst);
            *lock(&self.live) = Live::default();
            *lock(&self.note) = None;
            *lock(&self.cancel) = None;
        })
    }
}
