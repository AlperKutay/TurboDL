use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use turbodl_core::engine::http::HttpClient;
use turbodl_core::media::tools::{
    ToolManager, ToolOptions, deno_asset_name, ffmpeg_path, ytdlp_asset_name,
};
use turbodl_testkit::{FileSpec, TestServer};

const WEEK: Duration = Duration::from_secs(7 * 24 * 3600);

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn options(server: &TestServer, os: &str, arch: &str) -> ToolOptions {
    ToolOptions {
        ffmpeg_path: Some(PathBuf::from("/ffmpeg")),
        os: os.into(),
        arch: arch.into(),
        ytdlp_base_url: server.url("/yt"),
        deno_base_url: server.url("/deno"),
        run_update: None,
    }
}

fn manager(dir: &Path, opts: ToolOptions) -> ToolManager {
    ToolManager::new(dir.join("tools"), HttpClient::new(), opts)
}

#[test]
fn asset_names_per_platform() {
    assert_eq!(ytdlp_asset_name("windows"), "yt-dlp.exe");
    assert_eq!(ytdlp_asset_name("macos"), "yt-dlp_macos");
    assert_eq!(ytdlp_asset_name("linux"), "yt-dlp_linux");
    assert_eq!(ytdlp_asset_name("freebsd"), "yt-dlp");
    assert_eq!(
        deno_asset_name("windows", "x86_64").as_deref(),
        Some("deno-x86_64-pc-windows-msvc.zip")
    );
    assert_eq!(
        deno_asset_name("windows", "aarch64").as_deref(),
        Some("deno-x86_64-pc-windows-msvc.zip")
    );
    assert_eq!(
        deno_asset_name("macos", "aarch64").as_deref(),
        Some("deno-aarch64-apple-darwin.zip")
    );
    assert_eq!(
        deno_asset_name("macos", "x86_64").as_deref(),
        Some("deno-x86_64-apple-darwin.zip")
    );
    assert_eq!(
        deno_asset_name("linux", "x86_64").as_deref(),
        Some("deno-x86_64-unknown-linux-gnu.zip")
    );
    assert_eq!(deno_asset_name("linux", "riscv64"), None);
    assert_eq!(deno_asset_name("freebsd", "x86_64"), None);
}

#[tokio::test]
async fn downloads_ytdlp_and_unpacks_deno_once() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    server.set_file("/yt/yt-dlp_linux", FileSpec::new("ytdlp-binary"));
    let zip = make_zip(&[("deno", b"deno-binary")]);
    server.set_file(
        "/deno/deno-x86_64-unknown-linux-gnu.zip",
        FileSpec::new(zip),
    );
    let tm = manager(dir.path(), options(&server, "linux", "x86_64"));
    let statuses = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = statuses.clone();
    let paths = tm
        .ensure_with_status(Some(Arc::new(move |s: &str| {
            sink.lock().unwrap().push(s.to_string())
        })))
        .await
        .unwrap();
    assert_eq!(paths.ytdlp, tm.ytdlp_path());
    assert_eq!(paths.deno.as_deref(), Some(tm.deno_path().as_path()));
    assert_eq!(paths.ffmpeg, Some(PathBuf::from("/ffmpeg")));
    assert_eq!(fs::read(tm.ytdlp_path()).unwrap(), b"ytdlp-binary");
    assert_eq!(fs::read(tm.deno_path()).unwrap(), b"deno-binary");
    assert!(!dir.path().join("tools/yt-dlp.download").exists());
    assert!(
        !dir.path()
            .join("tools/deno-x86_64-unknown-linux-gnu.zip")
            .exists()
    );
    assert_eq!(
        *statuses.lock().unwrap(),
        [
            "Preparing video tools: downloading yt-dlp…",
            "Preparing video tools: downloading Deno…"
        ]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [tm.ytdlp_path(), tm.deno_path()] {
            assert_ne!(fs::metadata(p).unwrap().permissions().mode() & 0o111, 0);
        }
    }
    let before = server.requests().len();
    tm.ensure().await.unwrap();
    assert_eq!(server.requests().len(), before);
}

#[tokio::test]
async fn works_without_deno_when_its_download_fails() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    server.set_file("/yt/yt-dlp_macos", FileSpec::new("ytdlp-binary"));
    let tm = manager(dir.path(), options(&server, "macos", "aarch64"));
    let paths = tm.ensure().await.unwrap();
    assert_eq!(paths.deno, None);
    assert!(tm.ytdlp_path().exists());
}

#[tokio::test]
async fn deno_is_skipped_for_an_unknown_cpu_and_a_broken_zip() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    server.set_file("/yt/yt-dlp_linux", FileSpec::new("y"));
    let tm = manager(dir.path(), options(&server, "linux", "riscv64"));
    assert_eq!(tm.ensure().await.unwrap().deno, None);
    assert_eq!(server.requests().len(), 1);

    let dir2 = tempfile::tempdir().unwrap();
    server.set_file(
        "/deno/deno-x86_64-unknown-linux-gnu.zip",
        FileSpec::new("not a zip"),
    );
    let tm = manager(dir2.path(), options(&server, "linux", "x86_64"));
    assert_eq!(tm.ensure().await.unwrap().deno, None);
}

#[tokio::test]
async fn failure_messages_are_verbatim_and_a_failed_attempt_can_be_retried() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let tm = manager(dir.path(), options(&server, "linux", "x86_64"));
    let err = tm.ensure().await.unwrap_err();
    assert_eq!(
        err,
        "The server could not find the file (404). The link may have expired."
    );
    assert!(!tm.ytdlp_path().exists());
    assert!(!dir.path().join("tools/yt-dlp.download").exists());

    server.set_status("/yt/yt-dlp_linux", 500);
    assert_eq!(tm.ensure().await.unwrap_err(), "Server error (500).");

    server.set_file("/yt/yt-dlp_linux", FileSpec::new("now there"));
    assert!(tm.ensure().await.is_ok());
    assert_eq!(fs::read(tm.ytdlp_path()).unwrap(), b"now there");
}

#[tokio::test]
async fn unreachable_server_reports_the_engine_message() {
    let server = TestServer::start().await;
    let opts = options(&server, "linux", "x86_64");
    server.close().await;
    let dir = tempfile::tempdir().unwrap();
    let err = manager(dir.path(), opts).ensure().await.unwrap_err();
    assert_eq!(err, "The server refused the connection.");
}

#[tokio::test]
async fn concurrent_ensures_share_one_download() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    server.set_file("/yt/yt-dlp_linux", FileSpec::new("ytdlp-binary"));
    let tm = manager(dir.path(), options(&server, "linux", "x86_64"));
    let other = tm.clone();
    let (a, b, c) = tokio::join!(tm.ensure(), tm.ensure(), other.ensure());
    assert_eq!(a.unwrap(), b.unwrap());
    c.unwrap();
    let ytdlp_requests = server
        .requests()
        .iter()
        .filter(|r| r.path == "/yt/yt-dlp_linux")
        .count();
    assert_eq!(ytdlp_requests, 1);
}

#[tokio::test]
async fn updates_ytdlp_when_older_than_a_week() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let sink = updates.clone();
    let mut opts = options(&server, "linux", "x86_64");
    opts.run_update = Some(Arc::new(move |p: PathBuf| {
        sink.lock().unwrap().push(p);
        Box::pin(async {})
    }));
    let tm = manager(dir.path(), opts);
    // Nothing installed yet: no update.
    tm.update_if_stale(WEEK).await;
    assert!(updates.lock().unwrap().is_empty());

    fs::create_dir_all(tm.ytdlp_path().parent().unwrap()).unwrap();
    fs::write(tm.ytdlp_path(), "x").unwrap();
    tm.update_if_stale(WEEK).await;
    assert!(updates.lock().unwrap().is_empty());

    let old = SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    fs::File::options()
        .write(true)
        .open(tm.ytdlp_path())
        .unwrap()
        .set_modified(old)
        .unwrap();
    tm.update_if_stale(WEEK).await;
    assert_eq!(*updates.lock().unwrap(), [tm.ytdlp_path()]);
    let age = SystemTime::now()
        .duration_since(fs::metadata(tm.ytdlp_path()).unwrap().modified().unwrap())
        .unwrap();
    assert!(age < Duration::from_secs(60));
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    }
}

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "bin").unwrap();
}

#[test]
fn ffmpeg_next_to_the_executable_wins() {
    let dir = tempfile::tempdir().unwrap();
    let exe_dir = dir.path().join("app");
    touch(&exe_dir.join(exe_name()));
    touch(
        &dir.path()
            .join("apps/desktop/node_modules/ffmpeg-static")
            .join(exe_name()),
    );
    assert_eq!(ffmpeg_path(&exe_dir), Some(exe_dir.join(exe_name())));
}

#[test]
fn ffmpeg_dev_locations_are_found_by_walking_up() {
    let dir = tempfile::tempdir().unwrap();
    let exe_dir = dir.path().join("rust/target/debug");
    fs::create_dir_all(&exe_dir).unwrap();
    assert_eq!(ffmpeg_path(&exe_dir), None);

    let pnpm = dir
        .path()
        .join("apps/desktop/node_modules/ffmpeg-static")
        .join(exe_name());
    touch(&pnpm);
    assert_eq!(ffmpeg_path(&exe_dir), Some(pnpm));

    let hoisted_dir = tempfile::tempdir().unwrap();
    let hoisted_exe = hoisted_dir.path().join("a/b");
    fs::create_dir_all(&hoisted_exe).unwrap();
    let hoisted = hoisted_dir
        .path()
        .join("node_modules/ffmpeg-static")
        .join(exe_name());
    touch(&hoisted);
    assert_eq!(ffmpeg_path(&hoisted_exe), Some(hoisted));

    if cfg!(target_os = "linux") {
        let linux = dir.path().join("apps/desktop/build/ffmpeg-linux/ffmpeg");
        touch(&linux);
        assert_eq!(ffmpeg_path(&exe_dir), Some(linux));
    }
}

#[test]
fn ffmpeg_missing_everywhere_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(ffmpeg_path(dir.path()), None);
}
