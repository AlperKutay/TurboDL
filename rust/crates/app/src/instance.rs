//! A second launch brings the running copy's window forward (TS `requestSingleInstanceLock` and
//! its `second-instance` handler). The copy holding the data folder listens on a random port of
//! 127.0.0.1 and writes the port and a random secret to `<data dir>/instance.json`; a second copy
//! that finds the folder locked sends that secret back, and only that secret makes the running
//! copy call its `on_show`. Nothing else is said on that connection: whoever can't read the data
//! folder can't show the window, and nobody can do anything more with it.
//!
//! The listener is not the browser bridge: the bridge's port and rules stay as they are.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The file in the data folder with the port and the secret.
pub const FILE_NAME: &str = "instance.json";

/// The answer to the right secret.
const SHOWN: &[u8] = b"shown\n";
/// How long the listener gives a client for its whole line; clients are served one at a time.
const LINE_DEADLINE: Duration = Duration::from_secs(2);
/// How long a second launch waits to connect, and then for the answer: long enough for a couple
/// of clients the listener serves first.
const CONNECT_WAIT: Duration = Duration::from_secs(2);
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// The pause after a failed accept (e.g. out of file handles), so it can't spin.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// The longest line a client may send (the secret is 64 hex digits).
const MAX_LINE: usize = 128;

/// The running copy's listener. Its thread lives as long as the process.
pub struct ShowServer {
    file: PathBuf,
    port: u16,
}

impl ShowServer {
    /// Listens, then writes the port and a new secret to the data folder (which this copy has
    /// locked). `on_show` runs on the listener's thread, once per right secret, and says whether
    /// it reached the window: only then does the second launch hear `shown` (otherwise it says
    /// TurboDL is already running).
    pub fn start(
        data_dir: &Path,
        on_show: impl Fn() -> bool + Send + 'static,
    ) -> io::Result<ShowServer> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let token = new_token()?;
        let file = data_dir.join(FILE_NAME);
        let temp = data_dir.join(format!("{FILE_NAME}.tmp"));
        write_private(
            &temp,
            json!({ "port": port, "token": token })
                .to_string()
                .as_bytes(),
        )?;
        std::fs::rename(&temp, &file)?;
        std::thread::Builder::new()
            .name("show-server".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let stream = match stream {
                        Ok(stream) => stream,
                        Err(_) => {
                            // e.g. out of file handles: don't spin on it
                            std::thread::sleep(ACCEPT_PAUSE);
                            continue;
                        }
                    };
                    // one at a time: a client holds it for `LINE_DEADLINE` at most
                    if sent_secret(&stream, &token) && on_show() {
                        let _ = (&stream).write_all(SHOWN);
                    }
                }
            })?;
        Ok(ShowServer { file, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Removes the file at quit, while this copy still holds the data folder (after that it may
    /// be the next copy's).
    pub fn remove_file(&self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

/// The file a headless run (`--headless`) keeps its process id in, as decimal text, so whoever
/// started it (a test, a script, a command-line client that started it through `api.json`) can
/// stop it: a headless copy has no window or tray to quit from. Never part of `api.json`.
pub const PID_FILE: &str = "turbodl.pid";

/// Writes this process's id to the data folder (which this copy has locked), whole or not at all.
pub fn write_pid_file(data_dir: &Path) -> io::Result<()> {
    let temp = data_dir.join(format!("{PID_FILE}.tmp"));
    write_private(&temp, std::process::id().to_string().as_bytes())?;
    std::fs::rename(&temp, data_dir.join(PID_FILE))
}

/// Removes the pid file at quit, while this copy still holds the data folder.
pub fn remove_pid_file(data_dir: &Path) {
    let _ = std::fs::remove_file(data_dir.join(PID_FILE));
}

/// Writes a file only its owner can read on Unix (on Windows the data folder's ACL, the user's
/// profile, already does that).
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // the mode only applies to a new file
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

/// 32 random bytes as hex.
fn new_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| io::Error::other(err.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Reads one line within `LINE_DEADLINE` (however slowly it trickles in): is it the secret?
fn sent_secret(mut stream: &TcpStream, token: &str) -> bool {
    let deadline = Instant::now() + LINE_DEADLINE;
    if stream.set_write_timeout(Some(LINE_DEADLINE)).is_err() {
        return false;
    }
    let mut line = Vec::new();
    let mut buf = [0u8; MAX_LINE];
    while !line.contains(&b'\n') && line.len() < MAX_LINE {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return false;
        }
        match stream.read(&mut buf[..MAX_LINE - line.len()]) {
            Ok(0) => break,
            Ok(n) => line.extend_from_slice(&buf[..n]),
            Err(_) => return false,
        }
    }
    let line = match line.iter().position(|&b| b == b'\n') {
        Some(end) => &line[..end],
        None => &line[..],
    };
    same(line, token.as_bytes())
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Asks the copy that holds `data_dir` to show its window. False when no copy answers: no file,
/// a file left by a copy that died, a wrong secret, or a window it couldn't reach.
pub fn ask_to_show(data_dir: &Path) -> bool {
    let Ok(text) = std::fs::read(data_dir.join(FILE_NAME)) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&text) else {
        return false;
    };
    let (Some(port), Some(token)) = (
        value["port"].as_u64().and_then(|p| u16::try_from(p).ok()),
        value["token"].as_str(),
    ) else {
        return false;
    };
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, CONNECT_WAIT) else {
        return false;
    };
    if stream.set_read_timeout(Some(ANSWER_WAIT)).is_err()
        || stream.set_write_timeout(Some(CONNECT_WAIT)).is_err()
        || stream.write_all(format!("{token}\n").as_bytes()).is_err()
    {
        return false;
    }
    let mut reply = Vec::new();
    let _ = stream.take(SHOWN.len() as u64).read_to_end(&mut reply);
    reply == SHOWN
}
