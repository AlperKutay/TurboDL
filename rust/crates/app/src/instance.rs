//! A second launch brings the running copy's window forward (TS `requestSingleInstanceLock` and
//! its `second-instance` handler). The copy holding the data folder listens on a random port of
//! 127.0.0.1 and writes the port and a random secret to `<data dir>/instance.json`; a second copy
//! that finds the folder locked sends that secret back, and only that secret makes the running
//! copy call its `on_show`. Nothing else is said on that connection: whoever can't read the data
//! folder can't show the window, and nobody can do anything more with it.
//!
//! The listener is not the browser bridge: the bridge's port and rules stay as they are.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

/// The file in the data folder with the port and the secret.
pub const FILE_NAME: &str = "instance.json";

/// The answer to the right secret.
const SHOWN: &[u8] = b"shown\n";
/// How long either side waits for the other.
const WAIT: Duration = Duration::from_secs(2);
/// The longest line a client may send (the secret is 64 hex digits).
const MAX_LINE: u64 = 128;

/// The running copy's listener. Its thread lives as long as the process.
pub struct ShowServer {
    file: PathBuf,
    port: u16,
}

impl ShowServer {
    /// Listens, then writes the port and a new secret to the data folder (which this copy has
    /// locked). `on_show` runs on the listener's thread, once per right secret.
    pub fn start(data_dir: &Path, on_show: impl Fn() + Send + 'static) -> io::Result<ShowServer> {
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
                    // one at a time: a client that never writes holds it for `WAIT` at most
                    if let Ok(stream) = stream
                        && sent_secret(&stream, &token)
                    {
                        on_show();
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

/// Reads one line: is it the secret?
fn sent_secret(stream: &TcpStream, token: &str) -> bool {
    if stream.set_read_timeout(Some(WAIT)).is_err() || stream.set_write_timeout(Some(WAIT)).is_err()
    {
        return false;
    }
    let mut line = Vec::new();
    if BufReader::new(stream.take(MAX_LINE))
        .read_until(b'\n', &mut line)
        .is_err()
    {
        return false;
    }
    let sent = line.strip_suffix(b"\n").unwrap_or(&line);
    same(sent, token.as_bytes())
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Asks the copy that holds `data_dir` to show its window. False when no copy answers: no file,
/// a file left by a copy that died, or a wrong secret.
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
    let Ok(mut stream) = TcpStream::connect_timeout(&address, WAIT) else {
        return false;
    };
    if stream.set_read_timeout(Some(WAIT)).is_err()
        || stream.set_write_timeout(Some(WAIT)).is_err()
        || stream.write_all(format!("{token}\n").as_bytes()).is_err()
    {
        return false;
    }
    let mut reply = Vec::new();
    let _ = stream.take(SHOWN.len() as u64).read_to_end(&mut reply);
    reply == SHOWN
}
