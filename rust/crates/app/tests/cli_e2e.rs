//! The built `turbodl` and the unchanged Python client (`clients/python`) against the built `turbodl-app`: a port of
//! `apps/desktop/e2e/cli.spec.ts` and `e2e/python-client.spec.ts` (map D10). The app runs `--headless --port 0` with
//! a temp `TURBODL_USER_DATA` and the demo Instagram served by the test server; it is never the owner's app, data
//! folder or port 47123.
//!
//! - "starts TurboDL when it is closed": the data folder's `settings.json` names a free `bridgePort`, so the app the
//!   command starts through `api.json`'s `launch` (`turbodl-app --headless`, map D5) never binds 47123. That app is
//!   stopped by the process id in its `turbodl.pid`, once that id is alive, isn't the first app's, and its API
//!   answers with the folder's token.
//! - "shows the Command line section in Settings" is `tests/settings_form.rs` and `tests/window_flows.rs` (the note),
//!   and the `<data dir>/bin` check below (a test run copies nothing).
//! - The Python cases run `python -I -B -X utf8` (no `PYTHONPATH`, no site packages, no script folder on the path, no
//!   `.pyc` files): the client's folder is handed to the script, which puts it on `sys.path`. They are skipped,
//!   with a note on stderr, when no Python 3.9+ is found (`scripts/python-lookup.cjs`' rules). One case runs the
//!   client the GE75 bot pins (v0.8.0, kept in `tests/fixtures/turbodl-client-0.8.0`) instead of the repo's.
//!
//! The TS specs ran on Windows only (Playwright drove the Electron window); these run wherever the binaries build.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;
use turbodl_core::settings::Settings;
use turbodl_testkit::process::{process_alive, wait_until_gone};
use turbodl_testkit::{FileSpec, TestServer};

/// The output of one command.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().filter(|l| !l.is_empty()).collect()
}

fn random_bytes(n: usize) -> Vec<u8> {
    (0..n).map(|_| fastrand::u8(..)).collect()
}

/// A temp profile: the data folder (`user`, with `settings.json`) and the download folder (`dl`).
struct Profile {
    root: tempfile::TempDir,
    bridge_port: u16,
    /// Holds `bridge_port` until an app is to take it ([`Profile::release_bridge_port`]): no other test's server or
    /// app gets it meanwhile.
    reserved: std::cell::RefCell<Option<std::net::TcpListener>>,
}

impl Profile {
    fn new() -> Profile {
        let root = tempfile::tempdir().unwrap();
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bridge_port = reserved.local_addr().unwrap().port();
        let profile = Profile {
            root,
            bridge_port,
            reserved: std::cell::RefCell::new(Some(reserved)),
        };
        std::fs::create_dir_all(profile.data()).unwrap();
        // the whole settings, written from the type: a misspelt key can't fall back to port 47123
        let settings = Settings {
            base_dir: profile.base_dir().to_string_lossy().into_owned(),
            bridge_port,
            confirm_before_download: false,
            ..Settings::defaults(&profile.root.path().join("Downloads"))
        };
        std::fs::write(
            profile.data().join("settings.json"),
            serde_json::to_string(&settings).unwrap(),
        )
        .unwrap();
        profile
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("user")
    }

    /// Lets an app the command starts bind the settings' port.
    fn release_bridge_port(&self) {
        self.reserved.borrow_mut().take();
    }

    fn base_dir(&self) -> PathBuf {
        self.root.path().join("dl")
    }

    fn api_file(&self) -> Option<Value> {
        let text = std::fs::read_to_string(self.data().join("api.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn api_port(&self) -> Option<u64> {
        self.api_file()?["port"].as_u64()
    }
}

/// The test server with the demo's pictures (`<base>/ig/<n>.png`).
async fn demo_server() -> TestServer {
    let server = TestServer::start().await;
    for n in 0..3 {
        server.set_file(
            &format!("/ig/{n}.png"),
            FileSpec {
                content_type: Some("image/png".to_string()),
                ..FileSpec::new(random_bytes(3000))
            },
        );
    }
    server
}

fn demo_base(server: &TestServer) -> String {
    server.url("").trim_end_matches('/').to_string()
}

/// The environment every child gets: the profile's data folder, the demo Instagram, and `extra`.
fn child_env(
    command: &mut Command,
    profile: &Profile,
    server: &TestServer,
    extra: &[(&str, &str)],
) {
    command
        .env("TURBODL_USER_DATA", profile.data())
        .env("TURBODL_INSTAGRAM_DEMO_BASE", demo_base(server))
        .env_remove("TURBODL_INSTAGRAM_DEMO_SIGNED_OUT");
    for (name, value) in extra {
        command.env(name, value);
    }
}

/// The app, `--headless --port 0`, killed when dropped.
struct App {
    child: Child,
}

impl App {
    fn start(profile: &Profile, server: &TestServer, extra: &[(&str, &str)]) -> App {
        let mut command = Command::new(env!("CARGO_BIN_EXE_turbodl-app"));
        command
            .args(["--headless", "--port", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        child_env(&mut command, profile, server, extra);
        // killed on drop from here on, whatever fails below
        let mut app = App {
            child: command.spawn().expect("spawn turbodl-app"),
        };
        let stdout = app.child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let port: u64 = loop {
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(line) => {
                    if let Some(port) = line.strip_prefix("listening on 127.0.0.1:") {
                        break port.trim().parse().unwrap();
                    }
                }
                Err(err) => panic!("the app never said its port: {err}"),
            }
        };
        // api.json is written before the line (the command finds the app through it)
        assert_eq!(profile.api_port(), Some(port));
        app
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs a program to its end (at most `limit`, then it is killed and the test fails) and collects its output.
fn run_to_end(command: Command, limit: Duration) -> Ran {
    try_run_to_end(command, limit).unwrap_or_else(|err| panic!("{err}"))
}

/// [`run_to_end`], with a program that can't start, or still runs after `limit` (then killed), as an error.
fn try_run_to_end(mut command: Command, limit: Duration) -> std::io::Result<Ran> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let read = |mut pipe: Box<dyn Read + Send>| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        rx
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "still running after {limit:?}: {:?}",
                    stderr.recv_timeout(Duration::from_secs(1))
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // a program the command started must not hold its pipes (cli_bin's handle check): they close with it
    let text = |rx: mpsc::Receiver<String>| {
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the output closes with the command")
    };
    Ok(Ran {
        code: status.code(),
        stdout: text(stdout),
        stderr: text(stderr),
    })
}

fn turbodl_command(
    profile: &Profile,
    server: &TestServer,
    extra: &[(&str, &str)],
    args: &[&str],
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_turbodl"));
    command.args(args);
    child_env(&mut command, profile, server, extra);
    command
}

/// `turbodl <args>` against the profile, on a blocking thread (the test server runs on this test's runtime).
async fn turbodl(profile: &Profile, server: &TestServer, args: &[&str]) -> Ran {
    turbodl_with(profile, server, &[], args).await
}

async fn turbodl_with(
    profile: &Profile,
    server: &TestServer,
    extra: &[(&str, &str)],
    args: &[&str],
) -> Ran {
    let command = turbodl_command(profile, server, extra, args);
    tokio::task::spawn_blocking(move || run_to_end(command, Duration::from_secs(90)))
        .await
        .unwrap()
}

fn read_dir_sorted(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("{}: {err}", dir.display()))
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn pngs(dir: &Path) -> Vec<String> {
    read_dir_sorted(dir)
        .into_iter()
        .filter(|f| f.ends_with(".png"))
        .collect()
}

fn octet(data: Vec<u8>) -> FileSpec {
    FileSpec {
        content_type: Some("application/octet-stream".to_string()),
        ..FileSpec::new(data)
    }
}

// ---- e2e/cli.spec.ts ----

#[tokio::test(flavor = "multi_thread")]
async fn gets_a_file_and_prints_its_path() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    let data = random_bytes(200_000);
    server.set_file("/files/cli.bin", octet(data.clone()));
    let r = turbodl(&profile, &server, &["get", &server.url("/files/cli.bin")]).await;
    assert_eq!(r.code, Some(0), "{r:?}");
    let printed = lines(&r.stdout);
    assert_eq!(printed.len(), 1, "{r:?}");
    assert_eq!(std::fs::read(printed[0]).unwrap(), data);
    // no `bin` folder: `TURBODL_USER_DATA` makes this a test run, which never copies the command (only an installed
    // app does)
    assert!(!profile.data().join("bin").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn passes_a_link_with_amp_percent_caret_spaces_and_non_ascii_characters_through_intact() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    let data = random_bytes(30_000);
    server.set_file("/files/a%20b%26c%2541.bin", octet(data.clone()));
    let link = format!("{}?q=a&b=%41^é", server.url("/files/a%20b%26c%2541.bin"));
    let r = turbodl(&profile, &server, &["get", &link]).await;
    assert_eq!(r.code, Some(0), "{r:?}");
    let printed = lines(&r.stdout);
    assert_eq!(printed.len(), 1, "{r:?}");
    assert_eq!(std::fs::read(printed[0]).unwrap(), data);
    assert!(
        server
            .requests()
            .iter()
            .any(|q| q.url.contains("b=%41") && q.url.contains("%C3%A9")),
        "{:?}",
        server.requests().iter().map(|q| &q.url).collect::<Vec<_>>()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_json_lines_with_json() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    server.set_file("/files/j.bin", octet(random_bytes(50_000)));
    let r = turbodl(
        &profile,
        &server,
        &["get", "--json", &server.url("/files/j.bin")],
    )
    .await;
    assert_eq!(r.code, Some(0), "{r:?}");
    let events: Vec<Value> = lines(&r.stdout)
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let end = events.iter().find(|e| e["type"] == "end").expect("an end");
    assert_eq!(end["job"]["state"], "done");
    let files = end["job"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert!(Path::new(files[0].as_str().unwrap()).exists());
    assert!(events.iter().all(|e| e["jobId"].is_string()), "{events:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn backs_up_a_demo_profile_and_its_highlights() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    let r = turbodl(
        &profile,
        &server,
        &[
            "get",
            "https://www.instagram.com/demo.person/",
            "--highlights",
        ],
    )
    .await;
    assert_eq!(r.code, Some(0), "{r:?}");
    let root = profile.base_dir().join("Instagram").join("demo.person");
    assert_eq!(pngs(&root).len(), 6, "{:?}", read_dir_sorted(&root));
    assert_eq!(read_dir_sorted(&root.join("Highlights")).len(), 4);
    for printed in lines(&r.stdout) {
        assert!(Path::new(printed).exists(), "{printed}");
    }
    assert!(lines(&r.stdout).len() >= 10, "{r:?}");
}

/// demo.public's posts other than DP5, which Instagram shows only to signed-in visitors: two photos each.
fn readable() -> Vec<String> {
    ["DP1", "DP2", "DP3", "DP4", "DP6", "DP7"]
        .iter()
        .flat_map(|code| [format!("{code}-1.png"), format!("{code}-2.png")])
        .collect()
}

const SIGN_IN_ONLY_WARNING: &str =
    "warning: 1 post is shown only to signed-in visitors; sign in to save them.";

#[tokio::test(flavor = "multi_thread")]
async fn backs_up_a_profile_seen_signed_out_exiting_3_only_for_its_post_shown_to_signed_in_visitors()
 {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    let r = turbodl(
        &profile,
        &server,
        &["get", "https://www.instagram.com/demo.public/"],
    )
    .await;
    assert_eq!(r.code, Some(3), "{r:?}");
    assert!(r.stderr.contains(SIGN_IN_ONLY_WARNING), "{r:?}");
    assert_eq!(
        read_dir_sorted(&profile.base_dir().join("Instagram").join("demo.public")),
        readable()
    );
}

const SIGNED_OUT: (&str, &str) = ("TURBODL_INSTAGRAM_DEMO_SIGNED_OUT", "1");

#[tokio::test(flavor = "multi_thread")]
async fn backs_up_a_profile_and_its_highlights_without_signing_in() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[SIGNED_OUT]);
    let status = turbodl(&profile, &server, &["instagram", "status"]).await;
    assert!(status.stdout.contains("signedIn: false"), "{status:?}");
    let r = turbodl(
        &profile,
        &server,
        &[
            "get",
            "https://www.instagram.com/demo.public/",
            "--highlights",
        ],
    )
    .await;
    assert_eq!(r.code, Some(3), "{r:?}");
    assert!(r.stderr.contains(SIGN_IN_ONLY_WARNING), "{r:?}");
    let root = profile.base_dir().join("Instagram").join("demo.public");
    assert_eq!(pngs(&root), readable());
    // the second highlight comes from the tray's next page
    assert_eq!(
        read_dir_sorted(&root.join("Highlights")),
        [
            "h17900000000000005-1.png",
            "h17900000000000005-2.png",
            "h17900000000000006-1.png",
            "h17900000000000006-2.png"
        ]
    );
    for printed in lines(&r.stdout) {
        assert!(Path::new(printed).exists(), "{printed}");
    }
    assert_eq!(lines(&r.stdout).len(), 16, "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn backs_up_a_profile_seen_signed_out_that_hides_no_post_from_signed_out_visitors_exiting_0()
{
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[SIGNED_OUT]);
    let r = turbodl(
        &profile,
        &server,
        &["get", "--json", "https://www.instagram.com/demo.open/"],
    )
    .await;
    assert_eq!(r.code, Some(0), "{r:?}");
    let events: Vec<Value> = lines(&r.stdout)
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let end = events.iter().find(|e| e["type"] == "end").expect("an end");
    assert_eq!(end["job"]["state"], "done");
    assert!(end["job"].get("limited").is_none(), "{end}");
    // its progress says how it reads them
    assert!(events.iter().any(|e| e["type"] == "progress"
        && e["progress"]["note"] == "Signed out: reading each post from its own page"));
    let expected: Vec<String> = ["DO1", "DO2", "DO3"]
        .iter()
        .flat_map(|code| [format!("{code}-1.png"), format!("{code}-2.png")])
        .collect();
    assert_eq!(
        read_dir_sorted(&profile.base_dir().join("Instagram").join("demo.open")),
        expected
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ends_a_followed_job_with_6_when_another_command_cancels_it() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    server.set_file(
        "/files/slow.bin",
        FileSpec {
            throttle_bytes_per_sec: Some(20_000),
            ..octet(random_bytes(4 * 1024 * 1024))
        },
    );
    let added = turbodl(&profile, &server, &["add", &server.url("/files/slow.bin")]).await;
    assert_eq!(added.code, Some(0), "{added:?}");
    let id = lines(&added.stdout)[0].to_string();
    assert!(!id.is_empty());
    let wait = turbodl_command(&profile, &server, &[], &["wait", &id]);
    let waiting = tokio::task::spawn_blocking(move || run_to_end(wait, Duration::from_secs(90)));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !server
        .requests()
        .iter()
        .any(|q| q.path == "/files/slow.bin")
    {
        assert!(Instant::now() < deadline, "the download never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let cancelled = turbodl(&profile, &server, &["cancel", &id]).await;
    assert_eq!(cancelled.code, Some(0), "{cancelled:?}");
    let r = waiting.await.unwrap();
    assert_eq!(r.code, Some(6), "{r:?}");
    assert!(r.stderr.contains("cancelled"), "{r:?}");
}

/// Stops the app a command started, by its `turbodl.pid`: only a live process that isn't `first` and whose API
/// answers with this folder's token (a killed copy leaves its pid file behind). Dropped without [`Started::stop`]
/// (a test that failed first), it still kills a live process the folder's pid file names that isn't `first`.
struct Started<'a> {
    profile: &'a Profile,
    first: u32,
    stopped: std::cell::Cell<bool>,
}

fn kill_tree(pid: u32) {
    let mut kill = if cfg!(windows) {
        let mut kill = Command::new("taskkill");
        kill.args(["/PID", &pid.to_string(), "/T", "/F"]);
        kill
    } else {
        let mut kill = Command::new("kill");
        kill.args(["-KILL", &pid.to_string()]);
        kill
    };
    let _ = kill.stdout(Stdio::null()).stderr(Stdio::null()).status();
}

impl Started<'_> {
    /// The live process the folder's pid file names, unless it is the first app.
    fn live_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.profile.data().join("turbodl.pid"))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .filter(|pid| *pid != self.first && process_alive(*pid))
    }

    /// The pid of the app the command started, once it is up.
    async fn pid(&self) -> Option<u32> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let pid = self.live_pid();
            if pid.is_some() || Instant::now() >= deadline {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether the app on the folder's port answers `/v1/info` with the folder's token.
    async fn answers(&self) -> bool {
        let Some(api) = self.profile.api_file() else {
            return false;
        };
        let (Some(port), Some(token)) = (api["port"].as_u64(), api["token"].as_str()) else {
            return false;
        };
        let res = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .get(format!("http://127.0.0.1:{port}/v1/info"))
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await;
        res.is_ok_and(|res| res.status() == reqwest::StatusCode::OK)
    }

    async fn stop(&self) {
        let pid = self
            .pid()
            .await
            .expect("the app the command started names itself in turbodl.pid");
        assert!(self.answers().await, "pid {pid} is not the folder's app");
        kill_tree(pid);
        self.stopped.set(true);
        assert!(
            wait_until_gone(&[pid], Duration::from_secs(10)),
            "pid {pid} still runs"
        );
    }
}

impl Drop for Started<'_> {
    fn drop(&mut self) {
        if !self.stopped.get()
            && let Some(pid) = self.live_pid()
        {
            kill_tree(pid);
            wait_until_gone(&[pid], Duration::from_secs(10));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_turbodl_when_it_is_closed() {
    let server = demo_server().await;
    server.set_file("/files/boot.bin", octet(random_bytes(20_000)));
    // the seeded port is free only from its release to the started app's bind: once more with another if something
    // else took it in that instant
    for attempt in 0..2 {
        let profile = Profile::new();
        let mut app = App::start(&profile, &server, &[]);
        let first = app.pid();
        // closed: api.json still names the port nobody listens on any more
        app.stop();
        let started = Started {
            profile: &profile,
            first,
            stopped: Default::default(),
        };
        profile.release_bridge_port();
        let r = turbodl(&profile, &server, &["get", &server.url("/files/boot.bin")]).await;
        if attempt == 0 && r.code == Some(5) && r.stderr.contains("is used by another program") {
            // `started`'s drop stops the app that couldn't bind
            continue;
        }
        let port = profile.api_port();
        started.stop().await;
        assert_eq!(r.code, Some(0), "{r:?}");
        assert!(Path::new(lines(&r.stdout)[0]).exists(), "{r:?}");
        // the app it started took the port of its settings, never 47123
        assert_eq!(port, Some(u64::from(profile.bridge_port)));
        return;
    }
    unreachable!("the second attempt returns");
}

// ---- e2e/python-client.spec.ts ----

/// TS `findPython`: the first of python3, python, py -3 whose `--version` runs and says 3.9 or newer (Windows'
/// python3 Store alias exits 9009 without running Python, so it is ruled out by running it).
fn find_python() -> Option<(String, Vec<String>)> {
    let candidates: [(&str, &[&str]); 3] = [("python3", &[]), ("python", &[]), ("py", &["-3"])];
    for (cmd, args) in candidates {
        let mut command = Command::new(cmd);
        command.args(args).arg("--version");
        let Ok(out) = try_run_to_end(command, Duration::from_secs(15)) else {
            continue;
        };
        if out.code != Some(0) {
            continue;
        }
        let text = format!("{}{}", out.stdout, out.stderr);
        let version = text.split_once("Python ").map(|(_, v)| {
            v.split('.')
                .map_while(|n| n.trim().parse::<u32>().ok())
                .collect::<Vec<_>>()
        });
        if let Some([major, minor, ..]) = version.as_deref()
            && (*major > 3 || (*major == 3 && *minor >= 9))
        {
            return Some((
                cmd.to_string(),
                args.iter().map(|a| a.to_string()).collect(),
            ));
        }
    }
    None
}

fn python_client_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../clients/python")
        .canonicalize()
        .expect("clients/python")
}

/// The client the GE75 bot installs, pinned to the v0.8.0 tag (`tests/fixtures/turbodl-client-0.8.0/README.md`).
fn pinned_client_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/turbodl-client-0.8.0")
        .canonicalize()
        .expect("tests/fixtures/turbodl-client-0.8.0")
}

/// Runs a Python script that imports `turbodl_client` from the repo, against the profile; `None` without Python.
async fn run_python(profile: &Profile, server: &TestServer, source: &str) -> Option<Ran> {
    run_python_with(profile, server, source, python_client_dir()).await
}

/// [`run_python`] with the `turbodl_client` of `client` (its parent folder, the script's `sys.argv[1]`); the
/// profile's data folder is `sys.argv[2]`.
async fn run_python_with(
    profile: &Profile,
    server: &TestServer,
    source: &str,
    client: PathBuf,
) -> Option<Ran> {
    let Some((cmd, args)) = find_python() else {
        eprintln!("skipped: Python 3.9+ not found");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script.py");
    std::fs::write(
        &script,
        format!("import sys\nsys.path.insert(0, sys.argv[1])\n{source}"),
    )
    .unwrap();
    let mut command = Command::new(cmd);
    command
        .args(args)
        .args(["-I", "-B", "-X", "utf8"])
        .arg(&script)
        .arg(client)
        .arg(profile.data())
        .current_dir(dir.path());
    child_env(&mut command, profile, server, &[]);
    let ran = tokio::task::spawn_blocking(move || run_to_end(command, Duration::from_secs(90)))
        .await
        .unwrap();
    drop(dir);
    Some(ran)
}

#[tokio::test(flavor = "multi_thread")]
async fn python_gets_a_file_and_returns_its_path() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    let data = random_bytes(200_000);
    server.set_file("/files/py.bin", octet(data.clone()));
    let source = format!(
        "from turbodl_client import TurboDL\njob = TurboDL().get({})\nprint(job.files[0])\n",
        serde_json::to_string(&server.url("/files/py.bin")).unwrap()
    );
    let Some(r) = run_python(&profile, &server, &source).await else {
        return;
    };
    assert_eq!(r.code, Some(0), "{r:?}");
    let printed = lines(&r.stdout);
    assert_eq!(printed.len(), 1, "{r:?}");
    assert_eq!(std::fs::read(printed[0]).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread")]
async fn python_raises_sign_in_required_for_a_post_shown_only_to_signed_in_visitors_with_every_readable_post_saved()
 {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[]);
    let source = [
        "import os",
        "from turbodl_client import TurboDL, SignInRequired",
        "try:",
        "    TurboDL().get(\"https://www.instagram.com/demo.public/\")",
        "except SignInRequired as e:",
        "    print(\"SIGNIN\", \",\".join(sorted(os.path.basename(f) for f in e.job.files)))",
        "    print(\"WHY\", e)",
        "",
    ]
    .join("\n");
    let Some(r) = run_python(&profile, &server, &source).await else {
        return;
    };
    assert_eq!(r.code, Some(0), "{r:?}");
    let signin = r
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("SIGNIN "))
        .unwrap_or_else(|| panic!("{r:?}"));
    // every post but DP5, two photos each
    assert_eq!(signin.trim().split(',').collect::<Vec<_>>(), readable());
    assert!(
        r.stdout
            .contains("WHY 1 post is shown only to signed-in visitors; sign in to save them."),
        "{r:?}"
    );
}

/// The GE75 bot's use: `posts()` of a profile, with codes it has seen as `known`, read to the end. The demo's post
/// pages carry no time, so the list is kept to 2 posts (3 unread ones in a row end it, TS `UNREADABLE_RUN`).
#[tokio::test(flavor = "multi_thread")]
async fn python_lists_a_profiles_posts_as_the_bot_does() {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, &[SIGNED_OUT]);
    let source = [
        "from turbodl_client import TurboDL",
        "posts = TurboDL().posts(\"https://www.instagram.com/demo.open/\", limit=2, known=[\"DO1\"])",
        "for p in posts:",
        "    print(\"POST\", p.code, p.known, len(p.items), \",\".join(i.kind for i in p.items))",
        "print(\"FAILED\", posts.job.failed_items)",
        "print(\"STATE\", posts.job.state)",
        "",
    ]
    .join("\n");
    let Some(r) = run_python(&profile, &server, &source).await else {
        return;
    };
    assert_eq!(r.code, Some(0), "{r:?}");
    let printed = lines(&r.stdout);
    assert_eq!(
        printed,
        [
            "POST DO1 True 0 ",
            "POST DO2 False 2 image,image",
            "FAILED 0",
            "STATE done"
        ],
        "{r:?}"
    );
    // a list downloads nothing
    assert!(!profile.base_dir().join("Instagram").exists());
}

/// The GE75 bot's client as it is installed there (pinned to v0.8.0), used as the bot uses it
/// (`yolobot/detection/sources/instagram_turbodl.py`): a client that never starts the app, its `features` check, a
/// profile's posts with `since`, `limit` and `known`, and a post link's single post, read then closed. Signed in, and
/// signed out as the GE75 app is right after the update (the sign-in is asked again).
#[tokio::test(flavor = "multi_thread")]
async fn the_pinned_0_8_0_python_client_lists_posts_as_the_ge75_bot_does() {
    pinned_client_lists_posts(&[]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pinned_0_8_0_python_client_lists_posts_signed_out_as_the_ge75_bot_does() {
    pinned_client_lists_posts(&[SIGNED_OUT]).await;
}

async fn pinned_client_lists_posts(extra: &[(&str, &str)]) {
    let server = demo_server().await;
    let profile = Profile::new();
    let _app = App::start(&profile, &server, extra);
    let source = [
        "import sys",
        "from datetime import datetime",
        "import turbodl_client",
        "from turbodl_client import TurboDL",
        "print(\"CLIENT\", turbodl_client.__version__)",
        "client = TurboDL(user_data=sys.argv[2], start=False)",
        "print(\"FEATURE\", \"posts\" in (client.info().get(\"features\") or []))",
        "posts = client.posts(\"https://www.instagram.com/demo.open/\", since=datetime(2020, 1, 1), limit=2,",
        "                     known=[\"DO1\"])",
        "for p in posts:",
        "    print(\"POST\", p.code, p.known, p.sign_in_only, p.taken_at, len(p.items),",
        "          \",\".join(i.kind for i in p.items), all(i.url for i in p.items))",
        "print(\"FAILED\", posts.job.failed_items)",
        "print(\"STATE\", posts.job.state)",
        "one = client.posts(\"https://www.instagram.com/p/DO3/\")",
        "post = next(one, None)",
        "print(\"ONE\", post.code, post.owner, len(post.items))",
        "one.close()",
        "",
    ]
    .join("\n");
    let Some(r) = run_python_with(&profile, &server, &source, pinned_client_dir()).await else {
        return;
    };
    assert_eq!(r.code, Some(0), "{r:?}");
    assert_eq!(
        lines(&r.stdout),
        [
            "CLIENT 0.2.0",
            "FEATURE True",
            "POST DO1 True False None 0  True",
            "POST DO2 False False None 2 image,image True",
            "FAILED 0",
            "STATE done",
            "ONE DO3 demo.open 2",
        ],
        "{r:?}"
    );
    // a list downloads nothing
    assert!(!profile.base_dir().join("Instagram").exists());
}
