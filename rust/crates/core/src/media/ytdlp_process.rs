//! Running yt-dlp (TS `ytdlp-task.ts`: `YTDLP_ENV`, `YtdlpCommand`, `fetchMediaInfo`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::process::spawn_tool;
use super::tools::ToolPaths;
use super::ytdlp::{build_info_args, last_error_line};
use crate::engine::http::EngineError;

/// yt-dlp is Python: force UTF-8 so non-ASCII file names survive a legacy code page console.
pub const YTDLP_ENV: [(&str, &str); 2] = [("PYTHONUTF8", "1"), ("PYTHONIOENCODING", "utf-8")];

/// How long `fetch_media_info` lets yt-dlp run.
pub const INFO_TIMEOUT: Duration = Duration::from_secs(180);
/// Most bytes kept from yt-dlp's stdout or stderr (Node's `maxBuffer`); more is a failure.
const MAX_OUTPUT: usize = 64 * 1024 * 1024;
/// How long the output is still read once the process is gone.
const DRAIN_WAIT: Duration = Duration::from_secs(5);
const UNREADABLE: &str = "Could not read yt-dlp's output.";

/// The program and leading arguments that stand for yt-dlp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCommand {
    pub file: PathBuf,
    pub args: Vec<String>,
}

/// Picks the yt-dlp command from the tool paths (tests put a fake in its place).
pub type YtdlpCommand = Arc<dyn Fn(&ToolPaths) -> ToolCommand + Send + Sync>;

/// `command`'s answer, or the downloaded yt-dlp itself.
pub fn ytdlp_command(command: Option<&YtdlpCommand>, paths: &ToolPaths) -> ToolCommand {
    match command {
        Some(command) => command(paths),
        None => ToolCommand {
            file: paths.ytdlp.clone(),
            args: Vec::new(),
        },
    }
}

#[derive(Clone, Default)]
pub struct MediaInfoOptions {
    pub command: Option<YtdlpCommand>,
    pub cookie_file: Option<PathBuf>,
    /// `-f`: makes yt-dlp report `requested_formats` with their addresses.
    pub format_selector: Option<String>,
    /// `None`: `INFO_TIMEOUT`.
    pub timeout: Option<Duration>,
}

/// What came out of one stream, and whether it went past `MAX_OUTPUT`.
#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    overflow: bool,
}

async fn read_capped(reader: Option<impl AsyncRead + Unpin>) -> Captured {
    let mut out = Captured::default();
    let Some(mut reader) = reader else {
        return out;
    };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return out,
            Ok(n) => {
                if out.bytes.len() + n > MAX_OUTPUT {
                    out.overflow = true;
                    return out;
                }
                out.bytes.extend_from_slice(&buf[..n]);
            }
        }
    }
}

/// The reader's output, or nothing when it doesn't finish within `DRAIN_WAIT` (then it is
/// stopped: a grandchild that holds the pipe open must not keep it reading).
async fn collect(task: JoinHandle<Captured>) -> Captured {
    let abort = task.abort_handle();
    match tokio::time::timeout(DRAIN_WAIT, task).await {
        Ok(Ok(captured)) => captured,
        Ok(Err(_)) => Captured::default(),
        Err(_) => {
            abort.abort();
            Captured::default()
        }
    }
}

enum End {
    Cancelled,
    TimedOut,
    Exited(std::io::Result<ExitStatus>),
}

/// `yt-dlp -J` for `url`: the parsed JSON. A failure is yt-dlp's last error line (also on a
/// timeout, like the TS `execFile`); cancelling kills yt-dlp's whole tree and returns `Aborted`.
pub async fn fetch_media_info(
    paths: &ToolPaths,
    url: &str,
    headers: &BTreeMap<String, String>,
    opts: &MediaInfoOptions,
    cancel: &CancellationToken,
) -> Result<Value, EngineError> {
    let cmd = ytdlp_command(opts.command.as_ref(), paths);
    let mut args = cmd.args;
    args.extend(build_info_args(
        url,
        paths.deno.as_deref(),
        headers,
        opts.cookie_file.as_deref(),
        opts.format_selector.as_deref(),
    ));
    if cancel.is_cancelled() {
        return Err(EngineError::Aborted);
    }
    let failed =
        |stderr: &[u8]| EngineError::Other(last_error_line(&String::from_utf8_lossy(stderr)));
    let mut proc = spawn_tool(&cmd.file, &args, &YTDLP_ENV, None).map_err(|_| failed(&[]))?;
    let stdout = tokio::spawn(read_capped(proc.child.stdout.take()));
    let stderr = tokio::spawn(read_capped(proc.child.stderr.take()));
    let end = tokio::select! {
        biased;
        () = cancel.cancelled() => End::Cancelled,
        () = tokio::time::sleep(opts.timeout.unwrap_or(INFO_TIMEOUT)) => End::TimedOut,
        status = proc.child.wait() => End::Exited(status),
    };
    // Also after a normal exit: whatever yt-dlp left running goes with it.
    proc.kill_tree();
    let status = match end {
        End::Cancelled => {
            stdout.abort();
            stderr.abort();
            let _ = tokio::time::timeout(DRAIN_WAIT, proc.child.wait()).await;
            return Err(EngineError::Aborted);
        }
        End::TimedOut => {
            stdout.abort();
            let _ = tokio::time::timeout(DRAIN_WAIT, proc.child.wait()).await;
            return Err(failed(&collect(stderr).await.bytes));
        }
        End::Exited(status) => status,
    };
    let out = collect(stdout).await;
    let err = collect(stderr).await;
    if !status.is_ok_and(|s| s.success()) || out.overflow || err.overflow {
        return Err(failed(&err.bytes));
    }
    serde_json::from_str(&String::from_utf8_lossy(&out.bytes))
        .map_err(|_| EngineError::Other(UNREADABLE.into()))
}
