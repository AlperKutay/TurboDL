use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use turbodl_core::engine::http::HttpClient;
use turbodl_core::media::tools::{
    ToolManager, ToolOptions, deno_asset_name, extract_zip, ffmpeg_path, ffmpeg_path_within,
    ytdlp_asset_name,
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
            .join("node_modules/ffmpeg-static")
            .join(exe_name()),
    );
    assert_eq!(
        ffmpeg_path_within(&exe_dir, Some(dir.path())),
        Some(exe_dir.join(exe_name()))
    );
}

#[test]
fn ffmpeg_dev_locations_are_found_by_walking_up() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let exe_dir = root.join("rust/target/debug");
    fs::create_dir_all(&exe_dir).unwrap();
    assert_eq!(ffmpeg_path_within(&exe_dir, Some(root)), None);

    // the Electron app's copy is not looked at: the checkout's root devDependency is the one
    touch(
        &root
            .join("apps/desktop/node_modules/ffmpeg-static")
            .join(exe_name()),
    );
    assert_eq!(ffmpeg_path_within(&exe_dir, Some(root)), None);

    let at_root = root.join("node_modules/ffmpeg-static").join(exe_name());
    touch(&at_root);
    assert_eq!(ffmpeg_path_within(&exe_dir, Some(root)), Some(at_root));

    // the nearest level wins
    let nearer = root
        .join("rust/node_modules/ffmpeg-static")
        .join(exe_name());
    touch(&nearer);
    assert_eq!(ffmpeg_path_within(&exe_dir, Some(root)), Some(nearer));
}

#[test]
fn ffmpeg_walk_stops_at_the_given_root() {
    let dir = tempfile::tempdir().unwrap();
    let exe_dir = dir.path().join("a/b/c");
    fs::create_dir_all(&exe_dir).unwrap();
    touch(
        &dir.path()
            .join("node_modules/ffmpeg-static")
            .join(exe_name()),
    );
    assert_eq!(
        ffmpeg_path_within(&exe_dir, Some(&dir.path().join("a/b"))),
        None
    );
}

/// `<tmp>/outer/node_modules/...` (outside the checkout), `<tmp>/outer/checkout` holding
/// `pnpm-workspace.yaml`, and the executable in `checkout/rust/target/debug`.
fn checkout_layout(dir: &Path) -> (PathBuf, PathBuf) {
    let checkout = dir.join("outer/checkout");
    touch(&checkout.join("pnpm-workspace.yaml"));
    let exe_dir = checkout.join("rust/target/debug");
    fs::create_dir_all(&exe_dir).unwrap();
    touch(
        &dir.join("outer/node_modules/ffmpeg-static")
            .join(exe_name()),
    );
    (checkout, exe_dir)
}

#[test]
fn release_builds_only_use_the_ffmpeg_next_to_the_executable() {
    let dir = tempfile::tempdir().unwrap();
    let (checkout, exe_dir) = checkout_layout(dir.path());
    touch(&checkout.join("node_modules/ffmpeg-static").join(exe_name()));
    assert_eq!(ffmpeg_path(&exe_dir, false), None);
    touch(&exe_dir.join(exe_name()));
    assert_eq!(ffmpeg_path(&exe_dir, false), Some(exe_dir.join(exe_name())));
}

#[test]
fn dev_builds_walk_up_to_the_checkout_root_only() {
    let dir = tempfile::tempdir().unwrap();
    let (checkout, exe_dir) = checkout_layout(dir.path());
    // the copy above the checkout is never taken
    assert_eq!(ffmpeg_path(&exe_dir, true), None);
    let dev = checkout.join("node_modules/ffmpeg-static").join(exe_name());
    touch(&dev);
    assert_eq!(ffmpeg_path(&exe_dir, true), Some(dev));
    // the bundled one still wins
    touch(&exe_dir.join(exe_name()));
    assert_eq!(ffmpeg_path(&exe_dir, true), Some(exe_dir.join(exe_name())));
}

#[test]
fn dev_builds_outside_a_checkout_do_not_walk_up() {
    let dir = tempfile::tempdir().unwrap();
    let exe_dir = dir.path().join("a/b");
    fs::create_dir_all(&exe_dir).unwrap();
    touch(
        &dir.path()
            .join("a/node_modules/ffmpeg-static")
            .join(exe_name()),
    );
    assert_eq!(ffmpeg_path(&exe_dir, true), None);
}

#[cfg(target_os = "linux")]
#[test]
fn ffmpeg_linux_build_beats_ffmpeg_static_at_any_level() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let exe_dir = root.join("a/b");
    fs::create_dir_all(&exe_dir).unwrap();
    touch(&exe_dir.join("node_modules/ffmpeg-static/ffmpeg"));
    // the Electron app's fetched copy is not looked at
    touch(&root.join("apps/desktop/build/ffmpeg-linux/ffmpeg"));
    assert_eq!(
        ffmpeg_path_within(&exe_dir, Some(root)),
        Some(exe_dir.join("node_modules/ffmpeg-static/ffmpeg"))
    );
    // scripts/fetch-ffmpeg.mjs puts BtbN's build in the checkout's build/ffmpeg-linux
    let linux = root.join("build/ffmpeg-linux/ffmpeg");
    touch(&linux);
    assert_eq!(ffmpeg_path_within(&exe_dir, Some(root)), Some(linux));
}

/// A stored zip with two entries; the second one's data is corrupted after the first is written.
fn corrupt_second_entry_zip() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("deno", options).unwrap();
    writer.write_all(b"deno-binary").unwrap();
    writer.start_file("zzz", options).unwrap();
    writer.write_all(b"second-entry-data").unwrap();
    let mut bytes = writer.finish().unwrap().into_inner();
    let at = bytes
        .windows(17)
        .position(|w| w == b"second-entry-data")
        .unwrap();
    bytes[at] ^= 0xff;
    bytes
}

#[tokio::test]
async fn a_bad_deno_archive_leaves_no_partial_tool_and_is_retried() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("corrupt entry", corrupt_second_entry_zip()),
        ("truncated", {
            let zip = make_zip(&[("deno", &[7u8; 4096])]);
            zip[..zip.len() / 2].to_vec()
        }),
    ];
    for (label, bad) in cases {
        let server = TestServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        server.set_file("/yt/yt-dlp_linux", FileSpec::new("y"));
        server.set_file(
            "/deno/deno-x86_64-unknown-linux-gnu.zip",
            FileSpec::new(bad),
        );
        let tm = manager(dir.path(), options(&server, "linux", "x86_64"));
        assert_eq!(tm.ensure().await.unwrap().deno, None, "{label}");
        let tools = dir.path().join("tools");
        assert!(!tm.deno_path().exists(), "{label}");
        assert!(!tools.join("deno").exists(), "{label}");
        assert!(!tools.join("deno.staging").exists(), "{label}");
        assert!(
            !tools.join("deno-x86_64-unknown-linux-gnu.zip").exists(),
            "{label}"
        );
        // A second ensure still reports no Deno (and tries again) instead of trusting a partial file.
        assert_eq!(tm.ensure().await.unwrap().deno, None, "{label}");
        let zips = server
            .requests()
            .iter()
            .filter(|r| r.path.ends_with(".zip"))
            .count();
        assert_eq!(zips, 2, "{label}");

        // Once the server has a good archive, the retry installs it.
        let good = make_zip(&[("deno", b"deno-binary")]);
        server.set_file(
            "/deno/deno-x86_64-unknown-linux-gnu.zip",
            FileSpec::new(good),
        );
        assert_eq!(
            tm.ensure().await.unwrap().deno.as_deref(),
            Some(tm.deno_path().as_path()),
            "{label}"
        );
        assert_eq!(fs::read(tm.deno_path()).unwrap(), b"deno-binary");
    }
}

#[tokio::test]
async fn a_zip_with_an_escaping_entry_installs_nothing_and_writes_nothing_outside() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    server.set_file("/yt/yt-dlp_linux", FileSpec::new("y"));
    let zip = make_zip(&[("deno", b"deno-binary"), ("../evil", b"evil")]);
    server.set_file(
        "/deno/deno-x86_64-unknown-linux-gnu.zip",
        FileSpec::new(zip.clone()),
    );
    let tm = manager(dir.path(), options(&server, "linux", "x86_64"));
    assert_eq!(tm.ensure().await.unwrap().deno, None);
    let tools = dir.path().join("tools");
    let mut left: Vec<_> = fs::read_dir(&tools)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["yt-dlp"]);
    assert!(!dir.path().join("evil").exists());

    let archive = dir.path().join("evil.zip");
    fs::write(&archive, zip).unwrap();
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    assert_eq!(
        extract_zip(&archive, &out).unwrap_err(),
        "Unsafe path in the archive: ../evil"
    );
    assert!(!dir.path().join("evil").exists());
    assert!(!out.join("deno").exists());
}
