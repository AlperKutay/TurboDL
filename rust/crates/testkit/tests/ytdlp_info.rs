//! `fetch_media_info`, the process-tree kill and `create_resolver` against the fake yt-dlp
//! (ports of the `fetchMediaInfo` cases of `ytdlp-task.test.ts` and the `createResolver` cases of
//! `resolve.test.ts`). They live here because `CARGO_BIN_EXE_fake-ytdlp` only exists for this
//! crate's integration tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, HttpClient};
use turbodl_core::media::cookies::with_cookie_file;
use turbodl_core::media::resolve::{Resolved, ResolverDeps, create_resolver};
use turbodl_core::media::tools::ToolPaths;
use turbodl_core::media::ytdlp::build_info_args;
use turbodl_core::media::ytdlp_process::{
    MediaInfoOptions, ToolCommand, YtdlpCommand, fetch_media_info,
};
use turbodl_core::model::{BrowserCookie, DownloadRecord};
use turbodl_testkit::process::{process_alive, wait_until_gone};
use turbodl_testkit::{FileSpec, TestServer};

const FAKE: &str = env!("CARGO_BIN_EXE_fake-ytdlp");

fn tools() -> ToolPaths {
    ToolPaths {
        ytdlp: PathBuf::from("unused"),
        deno: None,
        ffmpeg: None,
    }
}

/// The fake, with `extra` control arguments before yt-dlp's.
fn command(extra: &[String]) -> YtdlpCommand {
    let extra = extra.to_vec();
    Arc::new(move |_paths: &ToolPaths| ToolCommand {
        file: PathBuf::from(FAKE),
        args: extra.clone(),
    })
}

fn options() -> MediaInfoOptions {
    MediaInfoOptions {
        command: Some(command(&[])),
        ..MediaInfoOptions::default()
    }
}

async fn info(url: &str, opts: &MediaInfoOptions) -> Result<Value, EngineError> {
    fetch_media_info(
        &tools(),
        url,
        &BTreeMap::new(),
        opts,
        &CancellationToken::new(),
    )
    .await
}

fn login_cookie(value: &str) -> BrowserCookie {
    BrowserCookie {
        domain: "video.example".into(),
        host_only: true,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: "session".into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }
}

#[tokio::test]
async fn fetches_media_info_as_json() {
    let info = info("https://video.example/info", &options())
        .await
        .unwrap();
    assert_eq!(info["title"], "Info");
}

#[tokio::test]
async fn passes_the_info_arguments_and_the_utf8_environment() {
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), "https://video.example/".to_string());
    headers.insert("Cookie".to_string(), "secret=1".to_string());
    let paths = ToolPaths {
        deno: Some(PathBuf::from("deno-here")),
        ..tools()
    };
    let opts = MediaInfoOptions {
        cookie_file: Some(PathBuf::from("jar.txt")),
        format_selector: Some("bv*[height<=720]+ba/b".into()),
        ..options()
    };
    let url = "https://video.example/args";
    let info = fetch_media_info(&paths, url, &headers, &opts, &CancellationToken::new())
        .await
        .unwrap();
    let expected = build_info_args(
        url,
        Some(Path::new("deno-here")),
        &headers,
        Some(Path::new("jar.txt")),
        Some("bv*[height<=720]+ba/b"),
    );
    assert_eq!(info["args"], json!(expected));
    assert!(
        expected.contains(&"Referer:https://video.example/".to_string())
            && !expected.iter().any(|a| a.contains("secret"))
    );
    assert_eq!(
        info["env"],
        json!({ "PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8" })
    );
}

#[tokio::test]
async fn reports_ytdlp_errors_unreadable_output_and_a_missing_program() {
    let err = info("https://video.example/error", &options())
        .await
        .unwrap_err();
    assert_eq!(
        err.describe(),
        "[generic] Unsupported URL: https://video.example/error"
    );
    let err = info("https://video.example/garbage", &options())
        .await
        .unwrap_err();
    assert_eq!(err.describe(), "Could not read yt-dlp's output.");
    let missing = MediaInfoOptions {
        command: Some(Arc::new(|_: &ToolPaths| ToolCommand {
            file: PathBuf::from("no-such-yt-dlp-program"),
            args: Vec::new(),
        })),
        ..MediaInfoOptions::default()
    };
    let err = info("https://video.example/info", &missing)
        .await
        .unwrap_err();
    assert_eq!(err.describe(), "yt-dlp failed.");
}

#[tokio::test]
async fn fetches_media_info_with_a_cookie_file_when_given_one() {
    let err = info("https://video.example/login", &options())
        .await
        .unwrap_err();
    assert!(err.describe().contains("Sign in to confirm your age"));
    let cookies = [login_cookie("ok")];
    let info = with_cookie_file(Some(&cookies), |cookie_file| async move {
        let opts = MediaInfoOptions {
            cookie_file,
            ..options()
        };
        info("https://video.example/login", &opts).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(info["title"], "Info");
}

#[tokio::test]
async fn a_timeout_kills_ytdlp_and_reports_its_last_line() {
    // long enough for a slow runner to start the fake and get its line out before the kill
    let opts = MediaInfoOptions {
        timeout: Some(Duration::from_secs(3)),
        ..options()
    };
    let started = Instant::now();
    let err = info("https://video.example/sleep", &opts)
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(err.describe(), "WARNING: still working");
}

/// Starts the fake in `tree` mode and returns (the run, [fake pid, grandchild pid]) once both run.
async fn start_tree(
    dir: &TempDir,
    opts: MediaInfoOptions,
    cancel: CancellationToken,
) -> (
    tokio::task::JoinHandle<Result<Value, EngineError>>,
    Vec<u32>,
) {
    let pids_file = dir.path().join("pids.txt");
    let opts = MediaInfoOptions {
        command: Some(command(&[format!("--fake-pids={}", pids_file.display())])),
        ..opts
    };
    let run = tokio::spawn(async move {
        fetch_media_info(
            &tools(),
            "https://video.example/tree",
            &BTreeMap::new(),
            &opts,
            &cancel,
        )
        .await
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let pids: Vec<u32> = loop {
        if let Ok(text) = std::fs::read_to_string(&pids_file) {
            break text
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect();
        }
        assert!(Instant::now() < deadline, "the fake never started its tree");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(pids.len(), 2);
    assert!(
        pids.iter().all(|p| process_alive(*p)),
        "the fake and its grandchild run before the kill"
    );
    (run, pids)
}

fn temp() -> TempDir {
    tempfile::Builder::new()
        .prefix("turbodl-ytdlp-")
        .tempdir()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_kills_the_whole_process_tree() {
    let dir = temp();
    let cancel = CancellationToken::new();
    let (run, pids) = start_tree(&dir, options(), cancel.clone()).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .expect("the run stops after a cancel")
        .unwrap();
    assert!(matches!(result, Err(EngineError::Aborted)));
    assert!(
        wait_until_gone(&pids, Duration::from_secs(10)),
        "yt-dlp and its child are gone"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timeout_kills_the_whole_process_tree() {
    let dir = temp();
    let opts = MediaInfoOptions {
        timeout: Some(Duration::from_secs(3)),
        ..options()
    };
    let (run, pids) = start_tree(&dir, opts, CancellationToken::new()).await;
    let result = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the run stops at its timeout")
        .unwrap();
    assert_eq!(result.unwrap_err().describe(), "yt-dlp failed.");
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_run_kills_the_whole_process_tree() {
    let dir = temp();
    let (run, pids) = start_tree(&dir, options(), CancellationToken::new()).await;
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}

fn stream_record(page_url: &str, format_selector: &str, dir: &Path) -> DownloadRecord {
    serde_json::from_value(json!({
        "id": "s1", "kind": "stream", "url": page_url, "filename": "Clip.mp4", "dir": dir.to_string_lossy(),
        "category": "video", "size": null, "received": 0, "status": "queued",
        "headers": { "Cookie": "secret=1", "Referer": page_url }, "resumable": true, "segments": [],
        "viaScheduler": false, "createdAt": 0,
        "stream": { "origin": { "type": "ytdlp", "pageUrl": page_url, "formatSelector": format_selector }, "output": "mp4", "tracks": [] }
    }))
    .unwrap()
}

fn resolver_deps() -> ResolverDeps {
    ResolverDeps {
        client: HttpClient::new(),
        tools: Arc::new(|| Box::pin(async { Ok(tools()) })),
        command: Some(command(&[])),
    }
}

#[tokio::test]
async fn resolver_asks_ytdlp_for_the_chosen_formats_and_never_hands_it_the_page_cookie() {
    let server = TestServer::start().await;
    let dir = temp();
    let page_info = json!({ "title": "Local", "requested_formats": [{ "format_id": "v1", "protocol": "https", "url": server.url("/yt/v.mp4"), "ext": "mp4", "vcodec": "avc1", "acodec": "none" }] });
    server.set_file(
        "/yt/page.info.json",
        FileSpec::new(page_info.to_string().into_bytes()),
    );
    let resolve = create_resolver(resolver_deps());
    let record = stream_record(&server.url("/yt/page"), "bv*[height<=720]+ba/b", dir.path());
    let r = resolve(&record, CancellationToken::new()).await.unwrap();
    let Resolved::Tracks(tracks) = r else {
        panic!("expected tracks")
    };
    assert_eq!(tracks[0].id, "v1");
    let requests = server.requests();
    let asked = requests
        .iter()
        .find(|q| q.path == "/yt/page.info.json")
        .expect("the fake asked for the page info");
    // encodeURIComponent("bv*[height<=720]+ba/b")
    assert_eq!(
        asked.url.split("f=").nth(1),
        Some("bv*%5Bheight%3C%3D720%5D%2Bba%2Fb")
    );
    server.close().await;
}

#[tokio::test]
async fn resolver_explains_a_login_wall_in_the_same_words_as_the_quality_list() {
    let dir = temp();
    let resolve = create_resolver(resolver_deps());
    let err = resolve(
        &stream_record("https://video.example/login", "b", dir.path()),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(err.describe().contains("in your browser while signed in"));
    // with stored cookies that don't work any more, the other hint
    let mut record = stream_record("https://video.example/login", "b", dir.path());
    if let Some(turbodl_core::model::StreamOrigin::Ytdlp { cookies, .. }) =
        record.stream.as_mut().map(|s| &mut s.origin)
    {
        *cookies = Some(vec![login_cookie("expired")]);
    }
    let err = resolve(&record, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.describe().contains("with your browser session either"));
    // and the right cookie gets through the login wall
    if let Some(turbodl_core::model::StreamOrigin::Ytdlp { cookies, .. }) =
        record.stream.as_mut().map(|s| &mut s.origin)
    {
        *cookies = Some(vec![login_cookie("ok")]);
    }
    // the fake's canned info has no addresses: yt-dlp downloads it itself
    let r = resolve(&record, CancellationToken::new()).await.unwrap();
    assert_eq!(r, Resolved::Fallback);
}

#[tokio::test(flavor = "multi_thread")]
async fn resolver_passes_a_cancel_through_without_a_login_hint() {
    let dir = temp();
    let resolve = create_resolver(resolver_deps());
    let cancel = CancellationToken::new();
    let record = stream_record("https://video.example/sleep", "b", dir.path());
    let run = tokio::spawn(resolve(&record, cancel.clone()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(EngineError::Aborted)));
}

#[tokio::test]
async fn resolver_needs_stream_information_and_working_tools() {
    let dir = temp();
    let resolve = create_resolver(resolver_deps());
    let mut record = stream_record("https://video.example/info", "b", dir.path());
    record.stream = None;
    let err = resolve(&record, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.describe(), "Stream information is missing.");
    let failing = create_resolver(ResolverDeps {
        tools: Arc::new(|| Box::pin(async { Err("Could not download yt-dlp.".to_string()) })),
        ..resolver_deps()
    });
    let err = failing(
        &stream_record("https://video.example/info", "b", dir.path()),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.describe(), "Could not download yt-dlp.");
}
