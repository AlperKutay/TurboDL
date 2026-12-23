//! A JSON file written atomically (tmp + rename) with debounced saves.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;

/// Looks at a file that can't be read (another program may hold it for a moment), and the wait between them.
const READ_TRIES: u32 = 6;
const READ_WAIT: Duration = Duration::from_millis(100);

struct State<T> {
    pending: Option<T>,
    timer: Option<JoinHandle<()>>,
    /// Bumped whenever a timer is armed, so a stale timer never clears a newer one.
    generation: u64,
    /// The file is there but couldn't be read or copied: a write keeps a copy of it first.
    unsaved_original: bool,
}

struct Inner<T> {
    file: PathBuf,
    debounce: Duration,
    state: Mutex<State<T>>,
}

pub struct JsonStore<T: Serialize + DeserializeOwned + Send + 'static> {
    inner: Arc<Inner<T>>,
}

impl<T: Serialize + DeserializeOwned + Send + 'static> Inner<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes the pending value (if any), keeping it pending when the write fails.
    fn write_pending(&self, state: &mut State<T>) -> io::Result<()> {
        let Some(data) = state.pending.take() else {
            return Ok(());
        };
        let kept = if state.unsaved_original {
            keep_copy(&self.file)
        } else {
            Ok(())
        };
        if kept.is_ok() {
            state.unsaved_original = false;
        }
        match kept.and_then(|()| self.write(&data)) {
            Ok(()) => Ok(()),
            Err(e) => {
                state.pending = Some(data);
                Err(e)
            }
        }
    }

    fn write(&self, data: &T) -> io::Result<()> {
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp = self.file.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let json = serde_json::to_string_pretty(data).map_err(io::Error::other)?;
        write_private(&tmp, json.as_bytes())?;
        fs::rename(&tmp, &self.file)
    }
}

/// Reads the file, waiting a little for one another program holds.
fn read_patiently(file: &Path) -> io::Result<String> {
    let mut tries = 1;
    loop {
        match fs::read_to_string(file) {
            Err(e)
                if tries < READ_TRIES
                    && !matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                    ) =>
            {
                tries += 1;
                std::thread::sleep(READ_WAIT);
            }
            done => return done,
        }
    }
}

/// Copies `file` to `<file>.bak`; one that can't be copied (no right to read it) is moved there. A file that is gone
/// needs no copy.
fn keep_copy(file: &Path) -> io::Result<()> {
    let mut bak = file.to_path_buf().into_os_string();
    bak.push(".bak");
    let bak = PathBuf::from(bak);
    match fs::copy(file, &bak)
        .map(|_| ())
        .or_else(|_| fs::rename(file, &bak))
    {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Writes a file only the user can read (where the system knows file modes): `state.json` holds cookies.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // the mode above is for a new file: one left behind keeps its own
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(bytes)
}

impl<T: Serialize + DeserializeOwned + Send + 'static> JsonStore<T> {
    pub fn new(file: impl Into<PathBuf>, debounce: Duration) -> Self {
        JsonStore {
            inner: Arc::new(Inner {
                file: file.into(),
                debounce,
                state: Mutex::new(State {
                    pending: None,
                    timer: None,
                    generation: 0,
                    unsaved_original: false,
                }),
            }),
        }
    }

    /// The file this store writes.
    pub fn path(&self) -> &Path {
        &self.inner.file
    }

    /// The stored value; the fallback when the file is missing. A corrupt or unreadable file is copied to
    /// `<file>.bak` first, or else before the next write.
    pub fn load(&self, fallback: impl FnOnce() -> T) -> T {
        let file = &self.inner.file;
        let problem = match read_patiently(file) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(value) => return value,
                Err(e) => io::Error::from(e),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => return fallback(),
            Err(e) => e,
        };
        eprintln!("{} couldn't be read: {problem}", file.display());
        if keep_copy(file).is_err() {
            self.inner.lock().unsaved_original = true;
        }
        fallback()
    }

    /// Remembers `data` and writes it after the debounce; the last value wins. Must run inside a tokio runtime.
    pub fn save(&self, data: T) {
        let mut state = self.inner.lock();
        state.pending = Some(data);
        if state.timer.is_some() {
            return;
        }
        state.generation += 1;
        let generation = state.generation;
        let inner = Arc::clone(&self.inner);
        state.timer = Some(tokio::spawn(async move {
            tokio::time::sleep(inner.debounce).await;
            let mut state = inner.lock();
            if state.generation == generation {
                state.timer = None;
            }
            // a failed background write stays pending for the next save or flush
            let _ = inner.write_pending(&mut state);
        }));
    }

    /// Writes a pending value now (callable synchronously, e.g. at shutdown).
    pub fn flush(&self) -> io::Result<()> {
        let mut state = self.inner.lock();
        if let Some(timer) = state.timer.take() {
            timer.abort();
        }
        self.inner.write_pending(&mut state)
    }

    /// Deletes the file; a save still pending is dropped then (kept when the file couldn't be deleted).
    pub fn remove(&self) -> io::Result<()> {
        let mut state = self.inner.lock();
        match fs::remove_file(&self.inner.file) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(timer) = state.timer.take() {
            timer.abort();
        }
        state.pending = None;
        Ok(())
    }
}
