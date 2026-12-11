//! The native messaging host mode (`apps/desktop/test/native-host/host.test.ts`): framing, the
//! answers, how TurboDL is started (with a recording spawner: no real process), and the built
//! binary answering a ping without its window, lock or data folder.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use turbodl_app::native_host::{
    Decoded, EXTENSION_ARG_PREFIX, FIREFOX_EXTENSION_ID, IDLE, LaunchSpec, Launcher, MAX_MESSAGE,
    Spawner, decode, encode, is_browser_launch, launch_env, launch_spec, serve,
};
use turbodl_app::power::Platform;

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

// ---- framing ----

#[test]
fn round_trips_a_length_prefixed_json_message() {
    let frame = encode(&json!({ "type": "ping", "text": "żółć" }));
    let length = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
    assert_eq!(length, frame.len() - 4);
    assert_eq!(
        decode(&frame),
        Decoded::Message(json!({ "type": "ping", "text": "żółć" }))
    );
}

#[test]
fn encodes_the_answers_as_json_stringify_does() {
    // key order as written, no spaces
    assert_eq!(&encode(&json!({ "ok": true }))[4..], br#"{"ok":true}"#);
    let unknown = turbodl_app::native_host::failure("unknown");
    assert_eq!(&encode(&unknown)[4..], br#"{"ok":false,"error":"unknown"}"#);
}

#[test]
fn waits_for_the_rest_of_a_split_message_and_rejects_oversized_or_broken_ones() {
    let frame = encode(&json!({ "type": "launch" }));
    assert_eq!(decode(&frame[..3]), Decoded::Pending);
    assert_eq!(decode(&frame[..frame.len() - 1]), Decoded::Pending);
    let big = (2 * 1024 * 1024u32).to_le_bytes();
    assert_eq!(decode(&big), Decoded::Error("too large"));
    // the cap itself is allowed
    assert_eq!(MAX_MESSAGE, 1024 * 1024);
    assert_eq!(
        decode(&(MAX_MESSAGE as u32).to_le_bytes()),
        Decoded::Pending
    );
    let mut broken = vec![3, 0, 0, 0];
    broken.extend_from_slice(b"{x}");
    assert_eq!(decode(&broken), Decoded::Error("json"));
}

// ---- telling a browser start from a normal one ----

#[test]
fn recognises_a_start_by_chromium_or_firefox() {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(EXTENSION_ARG_PREFIX, "chrome-extension://");
    assert_eq!(FIREFOX_EXTENSION_ID, "turbodl@turbodl.app");
    // Chrome, Edge, Brave… (with the parent window on Windows)
    assert!(is_browser_launch(&args(&[
        "chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea/",
        "--parent-window=0"
    ])));
    assert!(is_browser_launch(&args(&[
        "chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea/"
    ])));
    // Firefox: the manifest's path and the add-on id
    assert!(is_browser_launch(&args(&[
        r"C:\Users\a\AppData\Roaming\TurboDL-rust\native-host\firefox\com.turbodl.host.json",
        "turbodl@turbodl.app"
    ])));
    assert!(!is_browser_launch(&args(&[])));
    // only the argument a browser puts in that place counts
    assert!(!is_browser_launch(&args(&["https://example.com/"])));
    assert!(!is_browser_launch(&args(&["-Embedding"])));
    assert!(!is_browser_launch(&args(&[
        "--x=chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea/"
    ])));
    assert!(!is_browser_launch(&args(&[
        "--port",
        "chrome-extension://x"
    ])));
    assert!(!is_browser_launch(&args(&["turbodl@turbodl.app"])));
    assert!(!is_browser_launch(&args(&["a.json", "other@id"])));
    assert!(!is_browser_launch(&args(&["--hidden"])));
    assert!(!is_browser_launch(&args(&["--headless", "--port", "0"])));
}

// ---- launchSpec ----

#[test]
fn starts_the_windows_executable_in_the_background() {
    let exe = r"C:\Users\a\AppData\Local\Programs\TurboDL\TurboDL.exe";
    assert_eq!(
        launch_spec(Platform::Windows, exe, &env(&[])),
        LaunchSpec {
            file: exe.to_string(),
            args: vec!["--hidden".to_string()]
        }
    );
}

#[test]
fn hands_a_macos_app_bundle_to_open_so_the_app_is_not_a_child_of_the_browser() {
    assert_eq!(
        launch_spec(
            Platform::MacOs,
            "/Applications/Turbo DL.app/Contents/MacOS/TurboDL",
            &env(&[])
        ),
        LaunchSpec {
            file: "open".to_string(),
            args: [
                "-g",
                "-a",
                "/Applications/Turbo DL.app",
                "--args",
                "--hidden"
            ]
            .map(String::from)
            .to_vec()
        }
    );
    // a bare binary outside a bundle starts directly
    assert_eq!(
        launch_spec(Platform::MacOs, "/usr/local/bin/turbodl-app", &env(&[])),
        LaunchSpec {
            file: "/usr/local/bin/turbodl-app".to_string(),
            args: vec!["--hidden".to_string()]
        }
    );
}

#[test]
fn starts_the_appimage_file_since_its_mount_goes_away_when_this_host_exits() {
    let appimage = env(&[
        ("APPIMAGE", "/home/a/T.AppImage"),
        ("APPDIR", "/tmp/.mount_x"),
    ]);
    assert_eq!(
        launch_spec(Platform::Other, "/tmp/.mount_x/turbodl-app", &appimage),
        LaunchSpec {
            file: "/home/a/T.AppImage".to_string(),
            args: vec!["--hidden".to_string()]
        }
    );
    // only on Linux, and only for an exe under the mount
    assert_eq!(
        launch_spec(Platform::Other, "/tmp/.mount_xy/turbodl-app", &appimage).file,
        "/tmp/.mount_xy/turbodl-app"
    );
    assert_eq!(
        launch_spec(Platform::MacOs, "/tmp/.mount_x/turbodl-app", &appimage).file,
        "/tmp/.mount_x/turbodl-app"
    );
}

#[test]
fn starts_the_deb_executable_directly() {
    assert_eq!(
        launch_spec(Platform::Other, "/opt/TurboDL/turbodl-app", &env(&[])),
        LaunchSpec {
            file: "/opt/TurboDL/turbodl-app".to_string(),
            args: vec!["--hidden".to_string()]
        }
    );
}

// ---- launchEnv (the same cases as host.test.ts) ----

fn app_run() -> BTreeMap<String, String> {
    env(&[
        ("APPDIR", "/tmp/.mount_x"),
        ("APPIMAGE", "/home/a/T.AppImage"),
        ("ARGV0", "./T.AppImage"),
        ("OWD", "/home/a"),
        ("PATH", "/tmp/.mount_x:/tmp/.mount_x/usr/sbin:/usr/bin"),
        (
            "LD_LIBRARY_PATH",
            "/tmp/.mount_x/usr/lib:/tmp/.mount_x/usr/lib/x86_64-linux-gnu",
        ),
        ("XDG_DATA_DIRS", "/tmp/.mount_x/usr/share/:/usr/share"),
        (
            "GSETTINGS_SCHEMA_DIR",
            "/tmp/.mount_x/usr/share/glib-2.0/schemas:/usr/share/glib-2.0/schemas",
        ),
        ("ELECTRON_RUN_AS_NODE", "1"),
        ("HOME", "/home/a"),
    ])
}

#[test]
fn leaves_out_an_appimage_mount_which_goes_away_when_this_host_exits() {
    assert_eq!(
        launch_env(&app_run()),
        env(&[
            ("PATH", "/usr/bin"),
            ("XDG_DATA_DIRS", "/usr/share"),
            ("GSETTINGS_SCHEMA_DIR", "/usr/share/glib-2.0/schemas"),
            ("HOME", "/home/a"),
        ])
    );
}

#[test]
fn keeps_a_folder_that_only_shares_the_mounts_prefix() {
    let out = launch_env(&env(&[
        ("APPDIR", "/tmp/.mount_x"),
        ("PATH", "/tmp/.mount_xy/bin:/tmp/.mount_x/usr/bin:/usr/bin"),
    ]));
    assert_eq!(out["PATH"], "/tmp/.mount_xy/bin:/usr/bin");
}

#[test]
fn only_drops_electron_run_as_node_without_an_appimage() {
    let plain = env(&[
        ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin"),
        ("LD_LIBRARY_PATH", "/opt/lib"),
        ("APPIMAGE", "/home/a/T.AppImage"),
        ("OWD", "/home/a"),
        ("HOME", "/home/a"),
    ]);
    let mut with_node = plain.clone();
    with_node.insert("ELECTRON_RUN_AS_NODE".into(), "1".into());
    assert_eq!(launch_env(&with_node), plain);
    let mut empty_dir = plain.clone();
    empty_dir.insert("APPDIR".into(), String::new());
    assert_eq!(launch_env(&empty_dir), empty_dir);
}

// ---- the session: answers, idle exit, EOF ----

/// What the spawner was asked to start, and with which environment.
type Spawned = (LaunchSpec, BTreeMap<String, String>);

#[derive(Default, Clone)]
struct RecordingSpawner {
    calls: Arc<Mutex<Vec<Spawned>>>,
    fail: Option<&'static str>,
}

impl Spawner for RecordingSpawner {
    fn spawn(&self, spec: &LaunchSpec, env: &BTreeMap<String, String>) -> io::Result<()> {
        self.calls.lock().unwrap().push((spec.clone(), env.clone()));
        match self.fail {
            Some(message) => Err(io::Error::other(message)),
            None => Ok(()),
        }
    }
}

fn launcher(spawner: &RecordingSpawner, platform: Platform, exe: &str) -> Launcher {
    Launcher {
        platform,
        exe: exe.to_string(),
        env: app_run(),
        spawner: Box::new(spawner.clone()),
    }
}

/// Hands out `chunks` one read at a time, then EOF.
struct Chunks(Vec<Vec<u8>>);

impl Read for Chunks {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return Ok(0);
        }
        let chunk = self.0.remove(0);
        assert!(chunk.len() <= buf.len());
        buf[..chunk.len()].copy_from_slice(&chunk);
        Ok(chunk.len())
    }
}

/// A browser that never writes nor closes the pipe.
struct Silent;

impl Read for Silent {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        std::thread::sleep(Duration::from_secs(60));
        Ok(0)
    }
}

fn talk(input: impl Read + Send + 'static, launcher: &Launcher) -> Vec<u8> {
    let mut out = Vec::new();
    serve(input, &mut out, Duration::from_secs(5), launcher).unwrap();
    out
}

fn answer(out: &[u8]) -> Value {
    match decode(out) {
        Decoded::Message(message) => {
            assert_eq!(out.len(), 4 + serde_json::to_vec(&message).unwrap().len());
            message
        }
        other => panic!("no answer: {other:?} in {out:?}"),
    }
}

/// Fails its first read as a signal interrupts it, then hands out the message.
struct InterruptedOnce {
    interrupted: bool,
    chunks: Chunks,
}

impl Read for InterruptedOnce {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !std::mem::replace(&mut self.interrupted, true) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.chunks.read(buf)
    }
}

#[test]
fn an_interrupted_read_is_retried_not_taken_for_the_end_of_input() {
    let spawner = RecordingSpawner::default();
    let out = talk(
        InterruptedOnce {
            interrupted: false,
            chunks: Chunks(vec![encode(&json!({ "type": "ping" }))]),
        },
        &launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe"),
    );
    assert_eq!(&out[4..], br#"{"ok":true}"#);
}

#[test]
fn answers_a_ping_and_starts_nothing() {
    let spawner = RecordingSpawner::default();
    let out = talk(
        Chunks(vec![encode(&json!({ "type": "ping" }))]),
        &launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe"),
    );
    assert_eq!(&out[4..], br#"{"ok":true}"#);
    assert!(spawner.calls.lock().unwrap().is_empty());
}

#[test]
fn reads_a_message_split_over_several_reads() {
    let frame = encode(&json!({ "type": "ping" }));
    let chunks = vec![
        frame[..2].to_vec(),
        frame[2..6].to_vec(),
        frame[6..].to_vec(),
    ];
    let spawner = RecordingSpawner::default();
    let out = talk(
        Chunks(chunks),
        &launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe"),
    );
    assert_eq!(answer(&out), json!({ "ok": true }));
}

#[test]
fn answers_only_the_first_of_two_messages_in_one_read() {
    let mut both = encode(&json!({ "type": "ping" }));
    both.extend(encode(&json!({ "type": "launch" })));
    let spawner = RecordingSpawner::default();
    let out = talk(
        Chunks(vec![both]),
        &launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe"),
    );
    assert_eq!(&out[4..], br#"{"ok":true}"#);
    assert!(spawner.calls.lock().unwrap().is_empty());
}

#[test]
fn refuses_unknown_messages() {
    let spawner = RecordingSpawner::default();
    let l = launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe");
    for message in [
        json!({ "type": "delete-everything" }),
        json!({}),
        json!({ "type": 1 }),
        json!([{ "type": "ping" }]),
        json!(3),
        json!(null),
        json!("ping"),
    ] {
        let out = talk(Chunks(vec![encode(&message)]), &l);
        assert_eq!(&out[4..], br#"{"ok":false,"error":"unknown"}"#, "{message}");
    }
    assert!(spawner.calls.lock().unwrap().is_empty());
}

#[test]
fn answers_a_broken_or_oversized_message_with_its_error() {
    let spawner = RecordingSpawner::default();
    let l = launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe");
    let mut broken = vec![3, 0, 0, 0];
    broken.extend_from_slice(b"{x}");
    assert_eq!(
        &talk(Chunks(vec![broken]), &l)[4..],
        br#"{"ok":false,"error":"json"}"#
    );
    // decided from the length alone: the body never comes
    let big = ((MAX_MESSAGE + 1) as u32).to_le_bytes().to_vec();
    assert_eq!(
        &talk(Chunks(vec![big]), &l)[4..],
        br#"{"ok":false,"error":"too large"}"#
    );
}

#[test]
fn exits_without_an_answer_when_the_browser_closes_the_pipe_first() {
    let spawner = RecordingSpawner::default();
    let l = launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe");
    assert!(talk(Chunks(vec![]), &l).is_empty());
    let frame = encode(&json!({ "type": "ping" }));
    assert!(talk(Chunks(vec![frame[..5].to_vec()]), &l).is_empty());
}

#[test]
fn exits_after_the_idle_time_without_a_message() {
    assert_eq!(IDLE, Duration::from_secs(5));
    let spawner = RecordingSpawner::default();
    let l = launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe");
    let mut out = Vec::new();
    let started = Instant::now();
    serve(Silent, &mut out, Duration::from_millis(200), &l).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(out.is_empty());
}

#[test]
fn launch_starts_turbodl_hidden_without_the_appimage_mount() {
    let spawner = RecordingSpawner::default();
    let out = talk(
        Chunks(vec![encode(&json!({ "type": "launch" }))]),
        &launcher(&spawner, Platform::Other, "/tmp/.mount_x/turbodl-app"),
    );
    assert_eq!(&out[4..], br#"{"ok":true}"#);
    let calls = spawner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    // the spec reads the AppImage variables that the environment leaves out
    assert_eq!(
        calls[0].0,
        LaunchSpec {
            file: "/home/a/T.AppImage".to_string(),
            args: vec!["--hidden".to_string()]
        }
    );
    assert_eq!(calls[0].1, launch_env(&app_run()));
}

#[test]
fn launch_says_why_turbodl_could_not_start() {
    let spawner = RecordingSpawner {
        fail: Some("spawn failed"),
        ..Default::default()
    };
    let out = talk(
        Chunks(vec![encode(&json!({ "type": "launch" }))]),
        &launcher(&spawner, Platform::Windows, r"C:\T\turbodl-app.exe"),
    );
    assert_eq!(&out[4..], br#"{"ok":false,"error":"spawn failed"}"#);
}

// ---- the real spawner lets go of the browser's pipes ----

/// Set in the stand-in host below: it starts a program that runs ~5 s, then exits.
#[cfg(windows)]
const STAND_IN_HOST: &str = "TURBODL_TEST_STAND_IN_HOST";

/// The stand-in host's part: runs only in the re-started test binary.
#[cfg(windows)]
#[test]
fn stand_in_host_starts_a_slow_program() {
    if std::env::var_os(STAND_IN_HOST).is_none() {
        return;
    }
    let spec = LaunchSpec {
        file: "ping".to_string(),
        args: ["-n", "6", "127.0.0.1"].map(String::from).to_vec(),
    };
    let env: BTreeMap<String, String> = std::env::vars().collect();
    // what `run_native_host` does first (the spawner leaves the handles alone)
    turbodl_app::native_host::keep_std_handles();
    turbodl_app::native_host::SystemSpawner
        .spawn(&spec, &env)
        .unwrap();
}

/// The program the host starts must not keep the browser's stdout pipe (Windows hands a child
/// every inheritable handle): the pipe ends when the host exits, not when that program does.
#[cfg(windows)]
#[test]
fn the_started_app_does_not_hold_the_hosts_stdout() {
    let started = Instant::now();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "stand_in_host_starts_a_slow_program",
            "--test-threads=1",
        ])
        .env(STAND_IN_HOST, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    assert!(child.wait().unwrap().success());
    assert!(
        String::from_utf8_lossy(&out).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the pipe stayed open for {:?}",
        started.elapsed()
    );
}

// ---- the built binary ----

/// The built `turbodl-app`, started as Chrome starts a native host, with a temp data folder.
fn run_host(data: &Path, input: Vec<u8>) -> (Vec<u8>, String, Option<i32>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_turbodl-app"))
        .args([
            "chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea/",
            "--parent-window=0",
        ])
        .env("TURBODL_USER_DATA", data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn turbodl-app");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Write;
        let _ = stdin.write_all(&input);
        // the pipe stays open, as the browser keeps it: the host must exit on its own
        std::thread::sleep(Duration::from_secs(20));
        drop(stdin);
    });
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err);
        let _ = tx.send((out, err));
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the host did not exit by itself");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (out, err) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    (out, err, status.code())
}

#[test]
fn the_built_app_answers_a_ping_as_a_native_host_without_its_window_or_lock() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    let (out, err, code) = run_host(&data, encode(&json!({ "type": "ping" })));
    assert_eq!(out, encode(&json!({ "ok": true })), "stderr: {err}");
    assert_eq!(out.len(), 15);
    assert_eq!(code, Some(0));
    // no lock, no state or settings: the app itself never started
    assert!(!data.exists(), "the data folder was made");
}

#[test]
fn the_built_app_exits_by_itself_when_the_browser_sends_nothing() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    let started = Instant::now();
    let (out, err, code) = run_host(&data, Vec::new());
    assert!(out.is_empty(), "stdout: {out:?}, stderr: {err}");
    assert_eq!(code, Some(0));
    assert!(started.elapsed() >= IDLE - Duration::from_millis(500));
    assert!(!data.exists(), "the data folder was made");
}
