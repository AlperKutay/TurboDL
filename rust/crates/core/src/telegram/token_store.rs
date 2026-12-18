//! The bot token, apart from the settings (TS `telegram/token-store.ts`): sealed by the system's keyring when it can
//! (`telegram-token.bin`), otherwise in plain text readable only by the user (`telegram-token`, mode 0600 on Unix;
//! the user's profile folder on Windows). Only one of the two files exists at a time.
//!
//! Reading may wait on a keyring that never answers, so [`TokenStore::load`] reads on a blocking thread and gives up
//! after [`READ_TIMEOUT`]: the token then counts as unreadable, and the app's start never waits longer. Writing is
//! plain blocking code: the caller runs it off the async threads.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::instagram::session::Crypt;

/// How long reading the token may take before it counts as unreadable (a keyring that never answers).
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

const ENCRYPTED_FILE: &str = "telegram-token.bin";
const PLAIN_FILE: &str = "telegram-token";

/// What a token file held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedToken {
    Token(String),
    /// A file is there, but it is broken, empty, or the system couldn't decrypt it in time.
    Unreadable,
}

/// The token's two files in the data folder.
#[derive(Clone)]
pub struct TokenStore {
    dir: PathBuf,
    crypt: Arc<dyn Crypt>,
    timeout: Duration,
}

impl TokenStore {
    pub fn new(dir: impl Into<PathBuf>, crypt: Arc<dyn Crypt>) -> Self {
        Self {
            dir: dir.into(),
            crypt,
            timeout: READ_TIMEOUT,
        }
    }

    /// Another limit for a read than [`READ_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn encrypted_file(&self) -> PathBuf {
        self.dir.join(ENCRYPTED_FILE)
    }

    fn plain_file(&self) -> PathBuf {
        self.dir.join(PLAIN_FILE)
    }

    /// The saved token; unreadable when its file is broken or the system can't decrypt it in time; None when there
    /// is none. Runs the read on a blocking thread (inside a tokio runtime).
    pub async fn load(&self) -> Option<LoadedToken> {
        let (encrypted, plain, crypt) =
            (self.encrypted_file(), self.plain_file(), self.crypt.clone());
        let read =
            tokio::task::spawn_blocking(move || read_token(&encrypted, &plain, crypt.as_ref()));
        match tokio::time::timeout(self.timeout, read).await {
            Ok(Ok(Ok(token))) => token,
            // a read that failed, panicked or took too long (the thread is left to end on its own)
            _ => Some(LoadedToken::Unreadable),
        }
    }

    /// Writes the token (None: removes it); the file of the other kind goes. Blocking (it may ask the keyring).
    pub fn save(&self, token: Option<&str>) -> io::Result<()> {
        let (encrypted, plain) = (self.encrypted_file(), self.plain_file());
        let Some(token) = token else {
            remove(&encrypted)?;
            return remove(&plain);
        };
        fs::create_dir_all(&self.dir)?;
        if self.crypt.available() {
            write_atomic(&encrypted, &self.crypt.encrypt(token.as_bytes())?)?;
            remove(&plain)
        } else {
            write_atomic(&plain, token.as_bytes())?;
            remove(&encrypted)
        }
    }
}

fn read_token(
    encrypted: &Path,
    plain: &Path,
    crypt: &dyn Crypt,
) -> io::Result<Option<LoadedToken>> {
    if encrypted.exists() {
        let sealed = fs::read(encrypted)?;
        return Ok(Some(readable(crypt.decrypt(&sealed)?)));
    }
    if plain.exists() {
        return Ok(Some(readable(fs::read(plain)?)));
    }
    Ok(None)
}

/// The text, trimmed; empty or not UTF-8 is unreadable.
fn readable(bytes: Vec<u8>) -> LoadedToken {
    match String::from_utf8(bytes) {
        Ok(text) if !crate::instagram::json::js_trim(&text).is_empty() => {
            LoadedToken::Token(crate::instagram::json::js_trim(&text).to_string())
        }
        _ => LoadedToken::Unreadable,
    }
}

/// Removes `file`; one that isn't there is fine.
fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// tmp + rename, readable only by the user (the mode is set on the tmp file, which the rename keeps).
fn write_atomic(file: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    write_private(&tmp, data)?;
    fs::rename(&tmp, file)
}

#[cfg(unix)]
fn write_private(file: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)?;
    // a tmp file left from before keeps its old mode: the mode above is set only on creation
    fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    out.write_all(data)
}

#[cfg(not(unix))]
fn write_private(file: &Path, data: &[u8]) -> io::Result<()> {
    fs::write(file, data)
}
