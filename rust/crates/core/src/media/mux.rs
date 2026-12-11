//! Joining a video's downloaded tracks with ffmpeg (TS `media/mux.ts`): stream copy into mp4
//! (mkv when mp4 can't hold the codecs), or mp3 for audio only.

use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::process::{DRAIN_WAIT, join_reader, read_tail, spawn_tool};
use crate::engine::http::EngineError;
use crate::model::{StreamOutput, TrackRole};

/// Bytes of ffmpeg's stderr kept for the error message.
const STDERR_TAIL: usize = 4000;
const NO_FFMPEG: &str = "ffmpeg not found; could not join the video.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxInput {
    pub path: PathBuf,
    pub role: TrackRole,
    /// Extension of the downloaded track ("mp4", "m4a", "webm", "ts").
    pub ext: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxFormat {
    Mp4,
    Matroska,
    Mp3,
}

impl MuxFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            MuxFormat::Mp4 => "mp4",
            MuxFormat::Matroska => "matroska",
            MuxFormat::Mp3 => "mp3",
        }
    }
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn mux_args(inputs: &[MuxInput], output: &Path, format: MuxFormat) -> Vec<String> {
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y"]
        .map(String::from)
        .to_vec();
    for input in inputs {
        args.push("-i".into());
        args.push(path_arg(&input.path));
    }
    if format == MuxFormat::Mp3 {
        args.extend(["-vn", "-c:a", "libmp3lame", "-q:a", "2"].map(String::from));
    } else {
        for (n, input) in inputs.iter().enumerate() {
            match input.role {
                TrackRole::Video => args.extend(["-map".into(), format!("{n}:v:0")]),
                TrackRole::Audio => args.extend(["-map".into(), format!("{n}:a:0")]),
                _ => args.extend([
                    "-map".into(),
                    format!("{n}:v:0?"),
                    "-map".into(),
                    format!("{n}:a:0?"),
                ]),
            }
        }
        args.extend(["-c", "copy"].map(String::from));
        if format == MuxFormat::Mp4 && inputs.iter().any(|i| i.ext == "ts") {
            args.extend(["-bsf:a", "aac_adtstoasc"].map(String::from));
        }
    }
    args.extend(["-f".into(), format.as_str().into(), path_arg(output)]);
    args
}

/// A single progressive mp4 with sound and picture is already the final file.
pub fn can_skip_mux(inputs: &[MuxInput], target: &StreamOutput, from_fragments: bool) -> bool {
    *target == StreamOutput::Mp4
        && !from_fragments
        && inputs.len() == 1
        && inputs[0].role == TrackRole::Av
        && inputs[0].ext == "mp4"
}

/// Runs ffmpeg to its end. Cancelling kills its whole process tree and returns `Aborted`, as does
/// dropping the future.
pub async fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[String],
    cancel: &CancellationToken,
) -> Result<(), EngineError> {
    if cancel.is_cancelled() {
        return Err(EngineError::Aborted);
    }
    let mut proc = spawn_tool(ffmpeg, args, &[], None)?;
    let stdout = proc.child.stdout.take();
    let stderr = tokio::spawn(read_tail(proc.child.stderr.take(), STDERR_TAIL));
    let stdout = tokio::spawn(read_tail(stdout, 0));
    let exited = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        status = proc.child.wait() => Some(status),
    };
    // also after a normal exit: whatever ffmpeg left running goes with it
    proc.kill_tree();
    let Some(status) = exited else {
        stdout.abort();
        stderr.abort();
        let _ = tokio::time::timeout(DRAIN_WAIT, proc.child.wait()).await;
        return Err(EngineError::Aborted);
    };
    let status = status?;
    let stderr = join_reader(stderr).await;
    join_reader(stdout).await;
    if cancel.is_cancelled() {
        return Err(EngineError::Aborted);
    }
    if status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&stderr);
    let line = text.trim().split('\n').next_back().unwrap_or("");
    let line = line.strip_suffix('\r').unwrap_or(line);
    let code = status
        .code()
        .map_or_else(|| "null".to_string(), |c| c.to_string());
    Err(EngineError::Other(format!(
        "Joining failed: {}",
        if line.is_empty() {
            format!("ffmpeg exit code {code}")
        } else {
            line.to_string()
        }
    )))
}

/// Writes the joined file to `output` and returns its extension ("mp4", "mkv" or "mp3"); mkv
/// when mp4 cannot hold the codecs. Any target but mp3 is joined as mp4, as in the TS.
pub async fn mux(
    ffmpeg: Option<&Path>,
    inputs: &[MuxInput],
    output: &Path,
    target: &StreamOutput,
    cancel: &CancellationToken,
) -> Result<&'static str, EngineError> {
    let Some(ffmpeg) = ffmpeg else {
        return Err(EngineError::Other(NO_FFMPEG.into()));
    };
    if *target == StreamOutput::Mp3 {
        run_ffmpeg(ffmpeg, &mux_args(inputs, output, MuxFormat::Mp3), cancel).await?;
        return Ok("mp3");
    }
    match run_ffmpeg(ffmpeg, &mux_args(inputs, output, MuxFormat::Mp4), cancel).await {
        Ok(()) => Ok("mp4"),
        Err(err) if cancel.is_cancelled() => Err(err),
        Err(_) => {
            run_ffmpeg(
                ffmpeg,
                &mux_args(inputs, output, MuxFormat::Matroska),
                cancel,
            )
            .await?;
            Ok("mkv")
        }
    }
}
