//! Port of `apps/desktop/live/live.test.ts`: real sites, so nothing runs unless `TURBODL_LIVE=1`.
//!
//! `TURBODL_LIVE=1 cargo test -p turbodl-core --test live -- --nocapture --test-threads=1`
//!
//! yt-dlp and Deno are fetched into `TURBODL_TOOLS` (default: a folder in the temp directory, kept
//! between runs). ffmpeg comes from `TURBODL_FFMPEG`, else from next to the test binary or the
//! dev copies found walking up from it (`ffmpeg_path_within`; a worktree finds the main checkout's).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{Headers, HttpClient};
use turbodl_core::engine::task::TaskHandle;
use turbodl_core::media::resolve::{
    Resolver, ResolverDeps, StreamKind, create_resolver, stream_options,
};
use turbodl_core::media::stream_task::{StreamTask, StreamTaskOptions};
use turbodl_core::media::tools::{ToolManager, ToolOptions, ffmpeg_path_within};
use turbodl_core::media::ytdlp::{format_options_from_info, height_selector};
use turbodl_core::media::ytdlp_process::{MediaInfoOptions, fetch_media_info};
use turbodl_core::model::{DownloadRecord, DownloadStatus, MediaFormatOption};

fn live() -> bool {
    std::env::var("TURBODL_LIVE").is_ok_and(|v| v == "1")
}

fn ffmpeg() -> PathBuf {
    if let Ok(path) = std::env::var("TURBODL_FFMPEG") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap();
    ffmpeg_path_within(exe.parent().unwrap(), None).expect("no ffmpeg: set TURBODL_FFMPEG")
}

fn tools() -> ToolManager {
    let dir = std::env::var("TURBODL_TOOLS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("turbodl-rust-live-tools"));
    ToolManager::new(
        dir,
        HttpClient::new(),
        ToolOptions::for_host(Some(ffmpeg())),
    )
}

fn resolver(tools: &ToolManager) -> Resolver {
    let tools = tools.clone();
    create_resolver(ResolverDeps {
        client: HttpClient::new(),
        tools: Arc::new(move || {
            let tools = tools.clone();
            Box::pin(async move { tools.ensure().await })
        }),
        command: None,
    })
}

fn record(dir: &Path, name: &str, origin: serde_json::Value) -> DownloadRecord {
    serde_json::from_value(json!({
        "id": name, "kind": "stream", "url": "", "filename": format!("{name}.mp4"),
        "dir": dir.to_string_lossy(), "category": "video", "size": null, "received": 0,
        "status": "queued", "headers": {}, "resumable": true, "segments": [],
        "viaScheduler": false, "createdAt": 0,
        "stream": { "origin": origin, "output": "mp4", "tracks": [] }
    }))
    .unwrap()
}

/// Downloads with TurboDL's own engine and joins with ffmpeg; returns the finished file.
async fn download(tools: &ToolManager, dir: &Path, rec: DownloadRecord) -> PathBuf {
    let opts = StreamTaskOptions::new(
        HttpClient::new(),
        Arc::new(|| 8),
        Some(ffmpeg()),
        resolver(tools),
        Arc::new(|_| -> Arc<dyn TaskHandle> { panic!("unexpected fallback") }),
    );
    let started = std::time::Instant::now();
    let task = Arc::new(StreamTask::new(rec, opts));
    task.clone().start().await;
    let done = task.record();
    assert_eq!(done.status, DownloadStatus::Completed, "{:?}", done.error);
    assert!(done.error.is_none(), "{:?}", done.error);
    let file = dir.join(&done.filename);
    println!(
        "[live] {} finished in {:.1} s, {} bytes",
        done.filename,
        started.elapsed().as_secs_f64(),
        std::fs::metadata(&file).unwrap().len()
    );
    file
}

/// What `ffmpeg -i` says about the file's streams ("Video: h264", "Audio: aac").
fn streams(file: &Path) -> Vec<String> {
    let out = Command::new(ffmpeg())
        .args(["-hide_banner", "-i"])
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter_map(|l| l.split_once(" Stream #").map(|(_, rest)| rest))
        .filter_map(|rest| {
            let (_, tail) = rest.split_once(": ")?;
            let (kind, codec) = tail.split_once(": ")?;
            let codec = codec.split([' ', ',', '(']).next()?;
            matches!(kind, "Video" | "Audio").then(|| format!("{kind}: {codec}"))
        })
        .collect()
}

/// Decodes the whole file; fails on corrupt data.
fn assert_decodes(file: &Path) {
    let out = Command::new(ffmpeg())
        .args(["-hide_banner", "-v", "error", "-xerror", "-i"])
        .arg(file)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn lowest_video(options: &[MediaFormatOption]) -> &MediaFormatOption {
    options
        .iter()
        .rfind(|o| !o.audio_only)
        .expect("a video quality")
}

async fn public_stream(name: &str, kind: StreamKind, url: &str) {
    let tools = tools();
    let dir = tempfile::tempdir().unwrap();
    let options = stream_options(&HttpClient::new(), kind, url, &Headers::new())
        .await
        .unwrap();
    let low = lowest_video(&options);
    let origin = match kind {
        StreamKind::Hls => json!({ "type": "hls", "url": url, "variant": low.format_selector }),
        StreamKind::Dash => {
            json!({ "type": "dash", "url": url, "video": low.format_selector, "audio": null })
        }
    };
    let file = download(&tools, dir.path(), record(dir.path(), name, origin)).await;
    let found = streams(&file);
    for want in ["Video: h264", "Audio: aac"] {
        assert!(found.iter().any(|s| s == want), "{want} not in {found:?}");
    }
    assert_decodes(&file);
}

#[tokio::test(flavor = "multi_thread")]
async fn youtube_formats_and_download_through_ytdlp() {
    if !live() {
        return;
    }
    let tools = tools();
    let paths = tools.ensure().await.unwrap();
    let page = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
    let info = fetch_media_info(
        &paths,
        page,
        &Default::default(),
        &MediaInfoOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let (title, options) = format_options_from_info(&info);
    println!(
        "[live] {title}: {:?}",
        options.iter().map(|o| &o.label).collect::<Vec<_>>()
    );
    assert!(options.iter().any(|o| o.audio_only));
    assert!(options.iter().filter(|o| !o.audio_only).count() >= 2);

    let dir = tempfile::tempdir().unwrap();
    let origin =
        json!({ "type": "ytdlp", "pageUrl": page, "formatSelector": height_selector(360) });
    let file = download(&tools, dir.path(), record(dir.path(), "bbb", origin)).await;
    let found = streams(&file);
    assert!(found.iter().any(|s| s.starts_with("Video: ")), "{found:?}");
    assert!(found.iter().any(|s| s.starts_with("Audio: ")), "{found:?}");
    assert_decodes(&file);
}

#[tokio::test(flavor = "multi_thread")]
async fn mux_hls_ts_variants() {
    if live() {
        public_stream(
            "mux",
            StreamKind::Hls,
            "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8",
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn apple_fmp4_hls_with_separate_audio_and_byte_ranges() {
    if live() {
        public_stream(
            "apple",
            StreamKind::Hls,
            "https://devstreaming-cdn.apple.com/videos/streaming/examples/img_bipbop_adv_example_fmp4/master.m3u8",
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn akamai_dash_numbered_segment_template() {
    if live() {
        public_stream(
            "akamai",
            StreamKind::Dash,
            "https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd",
        )
        .await;
    }
}
