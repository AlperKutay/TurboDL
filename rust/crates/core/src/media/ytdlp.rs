//! yt-dlp command lines and output parsing (TS `media/ytdlp.ts`).

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::js::finite_number;
use crate::model::MediaFormatOption;

pub const PROGRESS_PREFIX: &str = "TDLPROG";
pub const FILE_PREFIX: &str = "TDLFILE";
pub const DEFAULT_FORMAT: &str = "bv*+ba/b";
const AUDIO_FORMAT: &str = "ba/b";

#[derive(Debug, Clone)]
pub struct YtdlpArgsInput {
    pub url: String,
    pub output_dir: PathBuf,
    pub format_selector: String,
    pub audio_only: bool,
    pub headers: BTreeMap<String, String>,
    pub ffmpeg_path: Option<PathBuf>,
    pub deno_path: Option<PathBuf>,
    pub connections: u32,
    pub cookie_file: Option<PathBuf>,
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Cookies go through a domain-scoped cookie file: a Cookie header would reach every host yt-dlp
/// contacts.
fn header_args(headers: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (key, value) in headers {
        if !value.is_empty() && !key.eq_ignore_ascii_case("cookie") {
            out.push("--add-headers".to_string());
            out.push(format!("{key}:{value}"));
        }
    }
    out
}

fn cookie_args(cookie_file: Option<&Path>) -> Vec<String> {
    cookie_file
        .map(|f| vec!["--cookies".to_string(), path_arg(f)])
        .unwrap_or_default()
}

pub fn build_download_args(i: &YtdlpArgsInput) -> Vec<String> {
    let mut args: Vec<String> = [
        "--newline",
        "--no-colors",
        "--no-playlist",
        "--windows-filenames",
        "--no-mtime",
        "-N",
    ]
    .map(String::from)
    .into();
    args.push(i.connections.clamp(1, 16).to_string());
    args.push("--progress-template".into());
    args.push(format!(
        "download:{PROGRESS_PREFIX} %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s %(progress.eta)s"
    ));
    args.push("--print".into());
    args.push(format!("after_move:{FILE_PREFIX} %(filepath)s"));
    args.push("-o".into());
    args.push(path_arg(&i.output_dir.join("%(title).150B.%(ext)s")));
    args.push("-f".into());
    args.push(i.format_selector.clone());
    if i.audio_only {
        args.extend(["-x", "--audio-format", "mp3"].map(String::from));
    } else {
        args.extend(["--merge-output-format", "mp4"].map(String::from));
    }
    if let Some(ffmpeg) = &i.ffmpeg_path {
        args.push("--ffmpeg-location".into());
        args.push(path_arg(ffmpeg));
    }
    if let Some(deno) = &i.deno_path {
        args.push("--js-runtimes".into());
        args.push(format!("deno:{}", path_arg(deno)));
    }
    args.extend(cookie_args(i.cookie_file.as_deref()));
    args.extend(header_args(&i.headers));
    args.push("--".into());
    args.push(i.url.clone());
    args
}

pub fn build_info_args(
    url: &str,
    deno_path: Option<&Path>,
    headers: &BTreeMap<String, String>,
    cookie_file: Option<&Path>,
    format_selector: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = ["-J", "--no-playlist", "--no-warnings"]
        .map(String::from)
        .into();
    if let Some(selector) = format_selector.filter(|s| !s.is_empty()) {
        args.push("-f".into());
        args.push(selector.to_string());
    }
    if let Some(deno) = deno_path {
        args.push("--js-runtimes".into());
        args.push(format!("deno:{}", path_arg(deno)));
    }
    args.extend(cookie_args(cookie_file));
    args.extend(header_args(headers));
    args.push("--".into());
    args.push(url.to_string());
    args
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YtdlpProgress {
    pub downloaded: f64,
    pub total: Option<f64>,
    pub speed: Option<f64>,
    pub eta: Option<f64>,
}

fn num(value: Option<&str>) -> Option<f64> {
    value
        .filter(|v| !v.is_empty() && *v != "NA" && *v != "None")
        .and_then(finite_number)
}

pub fn parse_progress_line(line: &str) -> Option<YtdlpProgress> {
    let text = line.trim();
    if !text.starts_with(&format!("{PROGRESS_PREFIX} ")) {
        return None;
    }
    let mut parts = text.split_whitespace().skip(1);
    let downloaded = num(parts.next())?;
    let total = num(parts.next());
    let estimate = num(parts.next());
    let speed = num(parts.next());
    let eta = num(parts.next());
    Some(YtdlpProgress {
        downloaded,
        total: total.or(estimate),
        speed,
        eta,
    })
}

pub fn parse_file_line(line: &str) -> Option<String> {
    let text = line.trim_end_matches(['\r', '\n']);
    text.strip_prefix(FILE_PREFIX)
        .and_then(|rest| rest.strip_prefix(' '))
        .map(str::to_string)
}

pub fn last_error_line(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let picked = lines
        .iter()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .or_else(|| lines.last())
        .copied()
        .unwrap_or("yt-dlp failed.");
    match picked.strip_prefix("ERROR:") {
        Some(rest) => rest.trim_start().to_string(),
        None => picked.to_string(),
    }
}

static LOGIN_REQUIRED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)--cookies|sign in|log ?in|members|age[- ]restrict|confirm your age|private video",
    )
    .unwrap()
});

/// yt-dlp failed because the site wants a signed-in user (age gate, members only, bot check).
pub fn needs_login(message: &str) -> bool {
    LOGIN_REQUIRED.is_match(message)
}

pub fn login_hint(message: &str, tried_cookies: bool) -> String {
    if !tried_cookies {
        return "This video requires signing in (age limit, membership or bot check). Open the video in your browser while signed in and send it with the TurboDL button; your browser session will be used.".to_string();
    }
    format!(
        "It could not be opened with your browser session either. Make sure you are signed in to this site and, if needed, have completed age verification. (yt-dlp: {message})"
    )
}

pub fn height_selector(h: u32) -> String {
    format!("bv*[height<={h}][ext=mp4]+ba[ext=m4a]/bv*[height<={h}]+ba/b[height<={h}]/b")
}

/// The title and the qualities (each video height, tallest first, then audio) of yt-dlp's `-J`
/// output.
pub fn format_options_from_info(info: &Value) -> (String, Vec<MediaFormatOption>) {
    let title = info
        .get("title")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .unwrap_or("video")
        .to_string();
    let mut heights = BTreeSet::new();
    for f in info
        .get("formats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let height = f.get("height").and_then(Value::as_f64);
        let video = f.get("vcodec").and_then(Value::as_str) != Some("none");
        if let Some(h) = height.filter(|h| *h > 0.0 && video) {
            heights.insert(h as u32);
        }
    }
    let mut options: Vec<MediaFormatOption> = heights
        .into_iter()
        .rev()
        .map(|h| MediaFormatOption {
            id: format!("h{h}"),
            label: format!("{h}p{}", if h >= 2160 { " (4K)" } else { "" }),
            format_selector: height_selector(h),
            audio_only: false,
            height: Some(h),
        })
        .collect();
    if options.is_empty() {
        options.push(MediaFormatOption {
            id: "best".into(),
            label: "Best quality".into(),
            format_selector: DEFAULT_FORMAT.into(),
            audio_only: false,
            height: None,
        });
    }
    options.push(MediaFormatOption {
        id: "audio".into(),
        label: "Audio only (MP3)".into(),
        format_selector: AUDIO_FORMAT.into(),
        audio_only: true,
        height: None,
    });
    (title, options)
}
