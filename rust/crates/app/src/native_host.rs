//! The native messaging host: a port of `apps/desktop/resources/native-host/host.cjs` as a mode
//! of `turbodl-app` itself. A browser starts the host when the extension asks for it (Chrome,
//! Edge, Brave… pass `chrome-extension://<id>/`, plus `--parent-window=<n>` on Windows; Firefox
//! passes the manifest's path and the add-on id). `main` checks [`is_browser_launch`] before
//! anything else: this mode never takes the instance lock, never opens a window and never touches
//! the data folder. It answers exactly one message and exits: `ping` → `{"ok":true}`, `launch` →
//! starts `turbodl-app --hidden` in the background, anything else → `{"ok":false,"error":"unknown"}`.
//! Without a message in [`IDLE`] (or when the browser closes the pipe first) it exits silently.
//!
//! The messages are a 4-byte little-endian length and that many bytes of UTF-8 JSON, on stdin and
//! stdout. Stdout carries only the answer's frame.
//!
//! [`registration`] writes the manifests that point the browsers at this exe; `main` keeps it off
//! until cutover (the installed Electron TurboDL owns `com.turbodl.host` until then).

pub mod registration;

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use turbodl_core::launch::system_env;
pub use turbodl_core::launch::{LaunchSpec, Spawner, SystemSpawner, launch_env, launch_spec};

use crate::power::Platform;

/// The largest message the host reads (TS `MAX_MESSAGE`).
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// How long the host waits for its message (TS `IDLE_MS`).
pub const IDLE: Duration = Duration::from_secs(5);
/// What a Chromium browser's first argument starts with.
pub const EXTENSION_ARG_PREFIX: &str = "chrome-extension://";
/// The Firefox add-on's id: Firefox passes it as the second argument.
pub const FIREFOX_EXTENSION_ID: &str = "turbodl@turbodl.app";

/// Whether a browser started this process as its native messaging host: Chromium puts the
/// extension's origin first; Firefox puts the manifest's path first and the add-on id second.
/// Anywhere else the same text is an ordinary argument.
pub fn is_browser_launch(args: &[String]) -> bool {
    args.first()
        .is_some_and(|arg| arg.starts_with(EXTENSION_ARG_PREFIX))
        || args.get(1).map(String::as_str) == Some(FIREFOX_EXTENSION_ID)
}

/// A frame: the JSON's length as a little-endian `u32`, then the JSON (as `JSON.stringify`
/// writes it: no spaces, keys in their order).
pub fn encode<T: Serialize + ?Sized>(message: &T) -> Vec<u8> {
    let body = serde_json::to_vec(message).expect("a message is JSON");
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend(body);
    frame
}

/// What the bytes read so far hold.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// Not a whole frame yet.
    Pending,
    Message(Value),
    /// `"too large"` or `"json"`, as TS answers them.
    Error(&'static str),
}

/// The first frame in `buf` (TS `decode`). A length over [`MAX_MESSAGE`] is refused before its
/// body comes.
pub fn decode(buf: &[u8]) -> Decoded {
    let Some(head) = buf.get(..4) else {
        return Decoded::Pending;
    };
    let length = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if length > MAX_MESSAGE {
        return Decoded::Error("too large");
    }
    let Some(body) = buf.get(4..4 + length) else {
        return Decoded::Pending;
    };
    match serde_json::from_slice(body) {
        Ok(message) => Decoded::Message(message),
        Err(_) => Decoded::Error("json"),
    }
}

/// The host's answer: `{"ok":true}` or `{"ok":false,"error":…}`. A struct, so `ok` comes first
/// (serde_json's own maps sort their keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answer {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `{"ok":false,"error":<error>}`.
pub fn failure(error: &str) -> Answer {
    Answer {
        ok: false,
        error: Some(error.to_string()),
    }
}

fn success() -> Answer {
    Answer {
        ok: true,
        error: None,
    }
}

/// Host mode only (`run_native_host`, once at its start): Windows hands a child every inheritable
/// handle, and the browser's pipes are ours as such. As Node does at start-up, this clears the
/// inherit flag of this process's stdin, stdout and stderr, so the app the host starts never
/// holds them. (Not part of [`SystemSpawner`]: a test or any other caller spawning must not
/// change the handles of its own process.)
#[cfg(windows)]
pub fn keep_std_handles() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let handles = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if !handle.is_null() {
            // SAFETY: a handle of this process (or an invalid one, which only makes the call fail)
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// What `launch` needs: where TurboDL is and how to start it.
pub struct Launcher {
    pub platform: Platform,
    /// This exe.
    pub exe: String,
    /// The host's environment.
    pub env: BTreeMap<String, String>,
    pub spawner: Box<dyn Spawner>,
}

impl Launcher {
    /// This exe on this system, with the real spawner.
    pub fn system() -> Launcher {
        Launcher {
            platform: Platform::current(),
            exe: std::env::current_exe()
                .map(|exe| exe.to_string_lossy().into_owned())
                .unwrap_or_default(),
            env: system_env(),
            spawner: Box::new(SystemSpawner),
        }
    }

    /// TS `launch`: `{"ok":true}` once TurboDL has started, else why not.
    fn launch(&self) -> Answer {
        // the spec reads the AppImage variables that launch_env removes
        let spec = launch_spec(self.platform, &self.exe, &self.env);
        match self.spawner.spawn(&spec, &launch_env(&self.env)) {
            Ok(()) => success(),
            Err(err) => failure(&err.to_string()),
        }
    }

    /// TS `handle`.
    fn handle(&self, message: &Value) -> Answer {
        match message.get("type").and_then(Value::as_str) {
            Some("ping") => success(),
            Some("launch") => self.launch(),
            _ => failure("unknown"),
        }
    }
}

/// TS `main`: reads one message from `input` and writes its answer to `output`. Returns without
/// an answer when `input` ends first or no whole message comes within `idle`. Only the first
/// message counts. `input` is read on its own thread (a pipe read can't time out), which is left
/// behind if it is still blocked: the process exits after this.
pub fn serve<R, W>(input: R, mut output: W, idle: Duration, launcher: &Launcher) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = input;
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            match input.read(&mut chunk) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(chunk[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let deadline = Instant::now() + idle;
    let mut buf = Vec::new();
    let answer = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(chunk) = rx.recv_timeout(left) else {
            // idle, or the browser closed the pipe
            return Ok(());
        };
        buf.extend(chunk);
        match decode(&buf) {
            Decoded::Pending => {}
            Decoded::Message(message) => break launcher.handle(&message),
            Decoded::Error(error) => break failure(error),
        }
    };
    output.write_all(&encode(&answer))?;
    output.flush()
}
