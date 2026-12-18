//! Runs the built `turbodl-app` binary (`--headless`: no window) against a temp data dir and the
//! test HTTP server.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::model::{Category, DownloadKind, DownloadRecord, DownloadStatus, StateFile};
use turbodl_testkit::{FileSpec, TestServer};

struct App {
    child: Child,
    port: Option<u16>,
    stderr: mpsc::Receiver<String>,
    seen: std::cell::RefCell<String>,
}

impl App {
    fn start(data: &Path, port: u16) -> App {
        App::start_by(Command::new(env!("CARGO_BIN_EXE_turbodl-app")), data, port)
    }

    /// `command` (the app, or a program that runs it) with the app's arguments.
    fn start_by(mut command: Command, data: &Path, port: u16) -> App {
        let mut child = command
            .args(["--headless", "--port", &port.to_string()])
            .env("TURBODL_USER_DATA", data)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn turbodl-app");
        let stdout = child.stdout.take().unwrap();
        let (out_tx, out_rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = out_tx.send(line);
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let (err_tx, err_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            let mut buf = [0u8; 512];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                let _ = err_tx.send(text.clone());
            }
        });
        // the listening line, when the bridge binds
        let mut app = App {
            child,
            port: None,
            stderr: err_rx,
            seen: Default::default(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(line) = out_rx.recv_timeout(Duration::from_millis(100))
                && let Some(p) = line.strip_prefix("listening on 127.0.0.1:")
            {
                app.port = Some(p.trim().parse().expect("port"));
                break;
            }
            if app.stderr_text().contains("Bridge failed") {
                break;
            }
        }
        app
    }

    fn stderr_text(&self) -> String {
        if let Some(text) = self.stderr.try_iter().last() {
            *self.seen.borrow_mut() = text;
        }
        self.seen.borrow().clone()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// How a copy of the app that is expected to stop on its own ended.
struct Exited {
    /// Still running after 10 s (then killed); `code` is meaningless then.
    timed_out: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_to_exit(data: &Path, port: u16) -> Exited {
    let mut child = Command::new(env!("CARGO_BIN_EXE_turbodl-app"))
        .args(["--headless", "--port", &port.to_string()])
        .env("TURBODL_USER_DATA", data)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn turbodl-app");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().unwrap();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    Exited {
        timed_out,
        code: status.code(),
        stdout,
        stderr,
    }
}

fn data_dir_with_settings(base_dir: &Path, extra: &str) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    let settings = format!(
        r#"{{"baseDir": {}{extra}}}"#,
        serde_json::to_string(&base_dir.to_string_lossy()).unwrap()
    );
    std::fs::write(data.path().join("settings.json"), settings).unwrap();
    data
}

fn sha(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

async fn post_download(port: u16, body: serde_json::Value) -> (u16, serde_json::Value) {
    let res = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://127.0.0.1:{port}/v1/downloads"))
        .header("Origin", EXTENSION_ORIGIN)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (
        status,
        serde_json::from_slice(&res.bytes().await.unwrap()).unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn headless_download_via_bridge() {
    let server = TestServer::start().await;
    let payload: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    server.set_file("/blob.bin", FileSpec::new(payload.clone()));
    let base = tempfile::tempdir().unwrap();
    // the headless app has no confirmation window to answer
    let data = data_dir_with_settings(base.path(), r#", "confirmBeforeDownload": false"#);
    let app = App::start(data.path(), 0);
    let port = app.port.expect("the app prints its port");

    let (status, body) = post_download(
        port,
        serde_json::json!({"url": server.url("/blob.bin"), "source": "intercept"}),
    )
    .await;
    assert_eq!((status, body), (202, serde_json::json!({"accepted": true})));

    let file = base.path().join("Other").join("blob.bin");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !file.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sha(&std::fs::read(&file).expect("file")), sha(&payload));

    // killed (a child can't be sent Ctrl-C portably): the periodic persist wrote state.json
    let state = data.path().join("state.json");
    let mut statuses = Vec::new();
    while Instant::now() < deadline {
        statuses = read_statuses(&state);
        if statuses == ["completed"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(app);
    assert_eq!(statuses, ["completed"]);
    server.close().await;
}

fn read_statuses(state: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(state) else {
        return Vec::new();
    };
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    json["downloads"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| d["status"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// D8: `systemctl stop` (SIGTERM) and a closed terminal (SIGHUP) end a headless run on the quit path, as Ctrl-C
/// does: a download in flight is saved as queued (a kill would leave the periodic save's "downloading"), the pid file
/// goes and the exit code is 0 (a kill by the signal has none).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_and_sighup_quit_on_the_quit_path() {
    for signal in ["TERM", "HUP"] {
        let server = TestServer::start().await;
        server.set_file(
            "/slow.bin",
            FileSpec {
                throttle_bytes_per_sec: Some(100_000),
                ..FileSpec::new(vec![7u8; 5_000_000])
            },
        );
        let base = tempfile::tempdir().unwrap();
        let data = data_dir_with_settings(base.path(), r#", "confirmBeforeDownload": false"#);
        let mut app = App::start(data.path(), 0);
        let port = app.port.expect("the app prints its port");
        let (status, _) = post_download(
            port,
            serde_json::json!({"url": server.url("/slow.bin"), "source": "intercept"}),
        )
        .await;
        assert_eq!(status, 202);
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.bytes_sent() < 1000 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(server.bytes_sent() >= 1000, "the download never started");

        let sent = Command::new("kill")
            .args(["-s", signal, &app.child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let deadline = Instant::now() + Duration::from_secs(15);
        let exit = loop {
            if let Some(exit) = app.child.try_wait().unwrap() {
                break exit;
            }
            assert!(Instant::now() < deadline, "SIG{signal}: still running");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(exit.code(), Some(0), "SIG{signal}: {}", app.stderr_text());
        assert!(
            !data.path().join(turbodl_app::instance::PID_FILE).exists(),
            "SIG{signal}: the pid file stayed"
        );
        assert_eq!(
            read_statuses(&data.path().join("state.json")),
            ["queued"],
            "SIG{signal}"
        );
        server.close().await;
    }
}

/// `nohup turbodl-app --headless &`: a hangup the app was started ignoring stays ignored (only SIGTERM ends it).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_hangup_ignored_at_start_stays_ignored() {
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    let mut command = Command::new("nohup");
    command
        .arg(env!("CARGO_BIN_EXE_turbodl-app"))
        .stdin(Stdio::null());
    let mut app = App::start_by(command, data.path(), 0);
    assert!(app.port.is_some(), "{}", app.stderr_text());
    // nohup runs the app in its own process
    let pid = app.child.id().to_string();
    let kill = |signal: &str| {
        let sent = Command::new("kill")
            .args(["-s", signal, &pid])
            .status()
            .unwrap();
        assert!(sent.success());
    };
    kill("HUP");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        app.child.try_wait().unwrap().is_none(),
        "SIGHUP ended an app started under nohup"
    );
    kill("TERM");
    let deadline = Instant::now() + Duration::from_secs(15);
    let exit = loop {
        if let Some(exit) = app.child.try_wait().unwrap() {
            break exit;
        }
        assert!(Instant::now() < deadline, "SIGTERM: still running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(exit.code(), Some(0), "{}", app.stderr_text());
}

/// A test run (`TURBODL_USER_DATA` naming a folder of its own) reaches nothing outside its data folder: no browser
/// manifests (`native-host/`), no copied command (`bin/`), no login item. On Unix the login item and the browsers'
/// folders live under `$HOME`/`$XDG_CONFIG_HOME`, so a temp home catches a slip there, with launch at login on; on
/// Windows they would be the real registry, so there it stays off and the gate itself is pinned in
/// `tests/lifecycle.rs`. CI's `cargo test --release` runs this against the release binary too. A folder an Electron
/// app used is not taken over either (no marker, its sealed files where they were): only the installed app does that.
#[test]
fn a_test_run_reaches_nothing_outside_its_data_folder() {
    let base = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let extra = if cfg!(unix) {
        r#", "launchAtLogin": true"#
    } else {
        ""
    };
    let data = data_dir_with_settings(base.path(), extra);
    std::fs::write(data.path().join("Local State"), "{}").unwrap();
    std::fs::write(data.path().join("instagram-session.bin"), b"v10sealed").unwrap();
    std::fs::write(data.path().join("telegram-token.bin"), b"v10sealed").unwrap();
    #[allow(unused_mut)]
    let mut command = Command::new(env!("CARGO_BIN_EXE_turbodl-app"));
    #[cfg(unix)]
    command
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"));
    // every start-up step (login item, native host, command copy) runs before the listening line
    let app = App::start_by(command, data.path(), 0);
    assert!(app.port.is_some(), "{}", app.stderr_text());
    for name in [
        "native-host",
        "bin",
        "rust-migrated.json",
        "electron-backup",
    ] {
        assert!(!data.path().join(name).exists(), "{name} written");
    }
    for sealed in ["instagram-session.bin", "telegram-token.bin"] {
        assert_eq!(
            std::fs::read(data.path().join(sealed)).unwrap(),
            b"v10sealed",
            "{sealed}"
        );
    }
    let mut found = Vec::new();
    let mut dirs = vec![home.path().to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && [
                    "turbodl.desktop",
                    "com.turbodl.app.plist",
                    "com.turbodl.host.json",
                ]
                .contains(&name)
            {
                found.push(path);
            }
        }
    }
    assert!(
        found.is_empty(),
        "written outside the data folder: {found:?}"
    );
    drop(app);
}

#[tokio::test(flavor = "multi_thread")]
async fn busy_port_reports_bridge_error() {
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    let mut app = App::start(data.path(), port);
    assert_eq!(app.port, None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(app.child.try_wait().unwrap().is_none(), "still running");
    let err = app.stderr_text();
    assert!(err.contains("Bridge failed"), "stderr: {err}");
}

/// A system without a CA store (a bare Linux without `ca-certificates`; here an empty `SSL_CERT_FILE` and
/// `SSL_CERT_DIR`, which take the system's place): the app starts on TurboDL's own roots and says so, and the
/// command still reaches it, quietly.
#[cfg(target_os = "linux")]
#[test]
fn starts_and_answers_the_command_without_a_ca_store() {
    let certs = tempfile::tempdir().unwrap();
    let empty = certs.path().join("none.pem");
    std::fs::write(&empty, "").unwrap();
    let no_store = |command: &mut Command| {
        command
            .env("SSL_CERT_FILE", &empty)
            .env("SSL_CERT_DIR", certs.path());
    };
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    let mut app_command = Command::new(env!("CARGO_BIN_EXE_turbodl-app"));
    no_store(&mut app_command);
    let mut app = App::start_by(app_command, data.path(), 0);
    assert!(app.port.is_some(), "stderr: {}", app.stderr_text());
    std::thread::sleep(Duration::from_millis(300));
    assert!(app.child.try_wait().unwrap().is_none(), "still running");
    assert!(
        app.stderr_text()
            .contains(turbodl_core::net::NO_SYSTEM_CERTIFICATES),
        "stderr: {}",
        app.stderr_text()
    );

    let mut cli = Command::new(env!("CARGO_BIN_EXE_turbodl"));
    no_store(&mut cli);
    let out = cli
        .args(["list", "--json"])
        .env("TURBODL_USER_DATA", data.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // no jobs: one JSON line per job, so none
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "");
    // it speaks plain HTTP to the app: no note about HTTPS roots on every command
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains(turbodl_core::net::NO_SYSTEM_CERTIFICATES),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_second_copy_on_the_same_data_folder_exits() {
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    let mut first = App::start(data.path(), 0);
    assert!(first.port.is_some(), "the first copy starts");

    let second = run_to_exit(data.path(), 0);
    assert!(!second.timed_out, "the second copy kept running");
    assert_eq!(second.code, Some(1));
    assert!(
        second
            .stderr
            .contains("TurboDL is already running with this data folder."),
        "stderr: {}",
        second.stderr
    );
    assert!(!second.stdout.contains("listening on"));
    assert!(
        first.child.try_wait().unwrap().is_none(),
        "the first copy still runs"
    );

    // the lock goes with the process
    drop(first);
    let third = App::start(data.path(), 0);
    assert!(
        third.port.is_some(),
        "a new copy starts after the first ended"
    );
}

/// D5: `api.json` tells clients to start a headless copy headless (never with its `--port`), and a headless run
/// writes its process id (over a stale one), outside `api.json`, so whoever started it can stop it; a second copy that
/// exits leaves both.
#[test]
fn a_headless_run_asks_clients_to_start_it_headless_and_says_its_process_id() {
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    // a killed copy's left behind: replaced
    std::fs::write(
        data.path().join(turbodl_app::instance::PID_FILE),
        "4294967295",
    )
    .unwrap();
    let first = App::start(data.path(), 0);
    let port = first.port.expect("the app prints its port");
    let api: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(data.path().join("api.json")).unwrap())
            .unwrap();
    assert_eq!(api["port"], port);
    assert_eq!(api["launch"]["args"], serde_json::json!(["--headless"]));
    let file = Path::new(api["launch"]["file"].as_str().unwrap());
    assert_eq!(
        file.canonicalize().unwrap(),
        Path::new(env!("CARGO_BIN_EXE_turbodl-app"))
            .canonicalize()
            .unwrap()
    );
    assert!(!api.as_object().unwrap().contains_key("pid"));
    let pid_file = data.path().join(turbodl_app::instance::PID_FILE);
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert_eq!(pid, first.child.id().to_string());

    let second = run_to_exit(data.path(), 0);
    assert_eq!(second.code, Some(1));
    assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), pid);
    let again: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(data.path().join("api.json")).unwrap())
            .unwrap();
    assert_eq!(again, api, "the running copy's file stays");
}

/// A state.json that can't be read nor copied aside must not be replaced by the next save.
#[test]
fn an_unreadable_state_file_stops_the_app() {
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    let state = data.path().join("state.json");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("inside.txt"), "kept").unwrap();

    let run = run_to_exit(data.path(), 0);
    assert!(!run.timed_out, "the app kept running");
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr.contains("State file problem: "),
        "stderr: {}",
        run.stderr
    );
    assert!(!run.stdout.contains("listening on"), "the bridge started");
    assert!(state.is_dir());
    assert_eq!(
        std::fs::read_to_string(state.join("inside.txt")).unwrap(),
        "kept"
    );
}

/// A video record (from a state.json the Electron app wrote) must not be fetched as a plain file.
#[tokio::test(flavor = "multi_thread")]
async fn video_records_run_on_the_video_engine_without_fetching_the_page() {
    let server = TestServer::start().await;
    server.set_file(
        "/watch",
        FileSpec {
            content_type: Some("text/html".into()),
            ..FileSpec::new(b"<html>a video page</html>".to_vec())
        },
    );
    server.set_file(
        "/drm.m3u8",
        FileSpec::new(
            b"#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:2,\ns.ts\n#EXT-X-ENDLIST\n"
                .to_vec(),
        ),
    );
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    // tools already there (unusable placeholders): nothing is downloaded from GitHub
    let exe = if cfg!(windows) { ".exe" } else { "" };
    let tools = data.path().join("tools");
    std::fs::create_dir_all(tools.join("deno")).unwrap();
    std::fs::write(tools.join(format!("yt-dlp{exe}")), b"").unwrap();
    std::fs::write(tools.join("deno").join(format!("deno{exe}")), b"").unwrap();
    let record = |id: &str, kind: DownloadKind, stream: Option<serde_json::Value>| {
        let mut record = DownloadRecord {
            id: id.into(),
            kind,
            url: server.url("/watch"),
            page_url: Some(server.url("/watch")),
            filename: format!("{id}.mp4"),
            dir: base.path().to_string_lossy().into_owned(),
            category: Category::Video,
            size: None,
            received: 0,
            status: DownloadStatus::Queued,
            error: None,
            headers: Default::default(),
            resumable: false,
            etag: None,
            last_modified: None,
            segments: Vec::new(),
            ytdlp: None,
            stream: None,
            via_scheduler: false,
            created_at: 1,
            completed_at: None,
            extra: Default::default(),
        };
        if kind == DownloadKind::Ytdlp {
            record.ytdlp = Some(turbodl_core::model::YtdlpOptions {
                format_selector: "best".into(),
                audio_only: false,
                cookies: None,
                extra: Default::default(),
            });
        }
        record.stream = stream.map(|s| serde_json::from_value(s).unwrap());
        record
    };
    let downloads = vec![
        record("v1", DownloadKind::Ytdlp, None),
        record("v2", DownloadKind::Stream, None),
        record(
            "v3",
            DownloadKind::Stream,
            Some(serde_json::json!({
                "origin": { "type": "hls", "url": server.url("/drm.m3u8"), "variant": null },
                "output": "mp4", "tracks": []
            })),
        ),
    ];
    let state = data.path().join("state.json");
    std::fs::write(
        &state,
        serde_json::to_string(&StateFile {
            downloads,
            ..StateFile::default()
        })
        .unwrap(),
    )
    .unwrap();

    let app = App::start(data.path(), 0);
    assert!(app.port.is_some(), "the app starts");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut records = Vec::new();
    while Instant::now() < deadline {
        // the app replaces state.json by rename, so a read can miss it for a moment
        let text = std::fs::read_to_string(&state).unwrap_or_default();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        records = json["downloads"].as_array().cloned().unwrap_or_default();
        if records.len() == 3
            && records
                .iter()
                .all(|r| r["status"] != "queued" && r["status"] != "downloading")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(app);
    assert_eq!(records.len(), 3);
    let by_id = |id: &str| records.iter().find(|r| r["id"] == id).unwrap().clone();
    // yt-dlp's downloader ran (the placeholder can't start), not a plain file download
    let ytdlp = by_id("v1");
    assert_eq!(ytdlp["status"], "error", "{ytdlp}");
    let message = ytdlp["error"].as_str().unwrap_or_default();
    assert!(
        !message.is_empty() && message != "Video downloads are not supported in this build yet.",
        "{message}"
    );
    assert_eq!(by_id("v2")["error"], "Stream information is missing.");
    assert_eq!(
        by_id("v3")["error"],
        "This stream is DRM-protected and cannot be downloaded."
    );
    assert!(
        server.requests().iter().all(|r| r.path != "/watch"),
        "the page was not fetched as a file"
    );
    assert_eq!(
        std::fs::read_dir(base.path()).unwrap().count(),
        0,
        "no file"
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_instagram_pages_it_doesnt_read_html_and_probe_errors() {
    let server = TestServer::start().await;
    server.set_file(
        "/page",
        FileSpec {
            content_type: Some("text/html".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    server.set_status("/gone", 404);
    let base = tempfile::tempdir().unwrap();
    let data = data_dir_with_settings(base.path(), "");
    let app = App::start(data.path(), 0);
    let port = app.port.unwrap();
    let reason = |body: serde_json::Value| async move {
        let (_, v) = post_download(port, body).await;
        assert_eq!(v["accepted"], false);
        v["reason"].as_str().unwrap().to_string()
    };
    assert_eq!(
        reason(serde_json::json!({"url": "https://www.instagram.com/explore/"})).await,
        "TurboDL opens Instagram posts, reels, stories and highlights."
    );
    // a post opens the Instagram picker (no page is read until it asks)
    let (_, v) = post_download(
        port,
        serde_json::json!({"url": "https://www.instagram.com/p/abc/"}),
    )
    .await;
    assert_eq!(v["accepted"], true);
    // an intercepted download that is a page stays with the browser (a manual link opens the
    // video window instead: tests/media.rs)
    assert_eq!(
        reason(serde_json::json!({"url": server.url("/page"), "source": "intercept"})).await,
        "This address returns a web page instead of a file."
    );
    assert_eq!(
        reason(serde_json::json!({"url": server.url("/gone")})).await,
        "The server could not find the file (404). The link may have expired."
    );
    server.close().await;
}
