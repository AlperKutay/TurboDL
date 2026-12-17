//! `api.json` (TS `api-file.ts`): how command-line and script clients find the app, prove themselves to it and
//! start it. The app writes it at every bind of its bridge, whether the port opened or not; clients poll it while
//! the app starts, so it is never seen half-written: it is written to a temporary file of its own, readable by the
//! user only, then renamed over the old one.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use super::{API_FILE, API_VERSION, ApiFile, ApiLaunch};

static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[0-9a-f]{64}$").expect("token regex"));
/// More tries of the rename while a client reading api.json holds it (Windows), and the time between them.
const RENAME_RETRIES: u32 = 3;
const RENAME_GAP: Duration = Duration::from_millis(50);

/// `n` random bytes as lowercase hex.
fn random_hex(n: usize) -> io::Result<String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).map_err(|err| io::Error::other(err.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The token the file holds, when it is 64 lowercase hex characters.
fn existing_token(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let token = json.get("token")?.as_str()?;
    TOKEN.is_match(token).then(|| token.to_string())
}

/// The token `<user_data_dir>/api.json` holds, or a new one (32 random bytes as hex) when it holds none; the file is
/// not written.
pub fn api_token(user_data_dir: &Path) -> io::Result<String> {
    match existing_token(&user_data_dir.join(API_FILE)) {
        Some(token) => Ok(token),
        None => random_hex(32),
    }
}

/// What [`write_api_file`] writes.
#[derive(Debug, Clone)]
pub struct ApiFileWrite {
    pub user_data_dir: PathBuf,
    pub version: String,
    /// None while the bridge couldn't listen.
    pub port: Option<u16>,
    /// The app's own message, written only with a null port.
    pub error: Option<String>,
    pub launch: ApiLaunch,
    /// The token to write; the file's own (or a new one) when None.
    pub token: Option<String>,
}

/// Writes `api.json`, keeping an existing token unless one is given, and returns what it wrote.
pub fn write_api_file(o: &ApiFileWrite) -> io::Result<ApiFile> {
    write_api_file_with(
        o,
        &mut |from, to| std::fs::rename(from, to),
        &mut std::thread::sleep,
    )
}

/// [`write_api_file`] with the file system's rename and the clock's wait given (tests stand in for them). A rename
/// refused because a reader holds the file is tried again up to 3 times, 50 ms apart; the temporary file is removed
/// whenever the write fails.
pub fn write_api_file_with(
    o: &ApiFileWrite,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
    wait: &mut dyn FnMut(Duration),
) -> io::Result<ApiFile> {
    let file = o.user_data_dir.join(API_FILE);
    let token = match &o.token {
        Some(token) => token.clone(),
        None => api_token(&o.user_data_dir)?,
    };
    let data = ApiFile {
        api: API_VERSION,
        version: o.version.clone(),
        port: o.port,
        error: o
            .error
            .clone()
            .filter(|error| o.port.is_none() && !error.is_empty()),
        token,
        launch: o.launch.clone(),
    };
    let text = serde_json::to_string_pretty(&data).map_err(io::Error::other)?;
    // a name of its own per write
    let temp = o.user_data_dir.join(format!(
        "{API_FILE}.{}.{}.tmp",
        std::process::id(),
        random_hex(4)?
    ));
    let written = write_private(&temp, text.as_bytes()).and_then(|()| {
        let mut retry = 0;
        loop {
            match rename(&temp, &file) {
                Ok(()) => return Ok(()),
                Err(err) if retry < RENAME_RETRIES && held_by_a_reader(&err) => {
                    retry += 1;
                    wait(RENAME_GAP);
                }
                Err(err) => return Err(err),
            }
        }
    });
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    Ok(data)
}

/// A new file readable by the user only (where the system knows file modes) from the moment it exists.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

/// TS `EPERM`/`EBUSY`: what a rename fails with while a reader holds the file.
fn held_by_a_reader(err: &io::Error) -> bool {
    err.raw_os_error()
        .is_some_and(|code| held_code(code, cfg!(windows)))
}

/// The system error codes Node reads as `EPERM` or `EBUSY`: on Windows `ERROR_ACCESS_DENIED` (5),
/// `ERROR_SHARING_VIOLATION` (32) and `ERROR_LOCK_VIOLATION` (33) (libuv's mapping); elsewhere `EPERM` (1) and
/// `EBUSY` (16), the same numbers on Linux and macOS. `EACCES` is not among them.
pub fn held_code(code: i32, windows: bool) -> bool {
    if windows {
        matches!(code, 5 | 32 | 33)
    } else {
        matches!(code, 1 | 16)
    }
}
