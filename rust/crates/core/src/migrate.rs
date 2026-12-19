//! The file steps of adopting an Electron TurboDL's data folder in place: the Rust app reads Electron's `settings.json`,
//! `state.json`, `api.json`, ledgers and other stores as they are (same names, same shapes), so taking the folder over
//! is only this:
//!
//! - [`electron_data`]: Chromium's files at the top of the folder (Electron's `userData` is a Chromium profile) and no
//!   [`MARKER_FILE`] yet.
//! - [`back_up`]: the stores Electron last wrote, copied into [`BACKUP_DIR`] (small files) once, before the Rust app
//!   writes anything, so going back to the Electron app has them as it left them.
//! - [`move_secrets_aside`]: the Instagram session and the bot token sealed by Electron's safeStorage (Chromium's
//!   `v10`/`v11` blobs) can't be read here; they keep their bytes under another name (`*.electron.bin`), so a later
//!   Rust save never overwrites them and going back to the Electron app can use them again.
//! - [`remove_launchers`]: the Electron app's native host and command line launchers, which start the Electron exe
//!   (the Rust app writes its own manifests and `bin/turbodl` at every installed start).
//! - [`write_marker`]: done; later starts skip all of this.
//!
//! Every step can run again after a run that stopped half-way: nothing already backed up or moved aside is replaced.
//! The steps that reach outside the folder (whether an Electron copy runs on it, its login item) are the app's.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::json;

/// Written once the folder was adopted: `{ "from": "electron", "version", "at", "localStateModified" }` (epoch
/// ms; the last is `Local State`'s time then, see [`electron_data`]).
pub const MARKER_FILE: &str = "rust-migrated.json";
/// Where the Electron app's last stores are kept.
pub const BACKUP_DIR: &str = "electron-backup";
/// Chromium's own files at the top of Electron's `userData`: any of them says an Electron app used the folder.
const CHROMIUM_FILES: [&str; 3] = ["Local State", "Preferences", "Partitions"];
/// The stores copied into [`BACKUP_DIR`].
pub const BACKED_UP: [&str; 6] = [
    "settings.json",
    "state.json",
    "telegram-state.json",
    "instagram-profiles.json",
    "instagram-collections.json",
    "instagram-profile-list.json",
];
/// The sealed files, by the stem their copy aside is named after (`<stem>.electron.bin`).
const SEALED: [(&str, &str); 2] = [
    ("instagram-session.bin", "instagram-session"),
    ("telegram-token.bin", "telegram-token"),
];
/// The Electron app's launchers: the native host's (`native-host.ts`) and the command line's (`cli-install.ts`).
pub const LAUNCHERS: [&str; 5] = [
    "native-host/turbodl-host.bat",
    "native-host/turbodl-host.sh",
    "native-host/host.cjs",
    "bin/turbodl.cfg",
    "bin/turbodl.cjs",
];

/// The folder holds an Electron TurboDL's data not adopted yet: Chromium's files and no [`MARKER_FILE`], or a
/// `Local State` changed since the marker was written (the marker keeps its time: the Electron app ran on the folder
/// since, after a way back to it). A marker that doesn't say counts as adopted.
pub fn electron_data(dir: &Path) -> bool {
    if !CHROMIUM_FILES.iter().any(|name| dir.join(name).exists()) {
        return false;
    }
    let marker = dir.join(MARKER_FILE);
    if !marker.exists() {
        return true;
    }
    let seen = fs::read_to_string(&marker)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|marker| marker.get(LOCAL_STATE_KEY).cloned());
    match seen {
        Some(seen) => seen != json!(local_state_modified(dir)),
        None => false,
    }
}

/// The marker's record of `Local State`'s time (epoch ms; `null` when there was none).
const LOCAL_STATE_KEY: &str = "localStateModified";

/// When `Local State` was last written, epoch ms.
fn local_state_modified(dir: &Path) -> Option<i64> {
    fs::metadata(dir.join("Local State"))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_millis()).ok())
}

/// Keeps Electron's stores ([`BACKED_UP`], those that are there) in [`BACKUP_DIR`], once: the folder is made in full
/// under a temp name, then renamed, so it only ever holds what the Electron app left (a store the Rust app writes
/// later never gets in). Nothing happens when it is there already. Every file is tried; when any fails, nothing is
/// kept and the error names each failure (the caller stops before anything writes, and the next start tries again).
pub fn back_up(dir: &Path) -> io::Result<()> {
    let backup = dir.join(BACKUP_DIR);
    if backup.exists() {
        return Ok(());
    }
    let temp = dir.join(format!("{BACKUP_DIR}.tmp"));
    if temp.exists() {
        fs::remove_dir_all(&temp)?;
    }
    fs::create_dir_all(&temp)?;
    let failures: Vec<String> = BACKED_UP
        .iter()
        .filter(|name| dir.join(name).is_file())
        .filter_map(|name| {
            copy_durably(&dir.join(name), &temp.join(name))
                .err()
                .map(|err| format!("{name}: {err}"))
        })
        .collect();
    if !failures.is_empty() {
        let _ = fs::remove_dir_all(&temp);
        return Err(io::Error::other(failures.join("; ")));
    }
    sync_folder(&temp)?;
    fs::rename(&temp, &backup)?;
    sync_folder(dir)
}

/// Copies `from` and has the copy on the disk before returning: the backup is made once, and the Rust app rewrites
/// the stores right after, so a power loss must not leave it empty.
fn copy_durably(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    // opened to write: Windows flushes only a handle that may write
    fs::OpenOptions::new().write(true).open(to)?.sync_all()
}

/// Unix: a folder's entries (a new file's name, a rename) on the disk. Windows has no such call for folders; NTFS
/// journals them.
#[cfg(unix)]
fn sync_folder(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_folder(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Electron's safeStorage output: Chromium's version prefix, then the sealed bytes. The Rust app's files start with
/// a random nonce.
pub fn is_safe_storage_blob(bytes: &[u8]) -> bool {
    bytes.starts_with(b"v10") || bytes.starts_with(b"v11")
}

/// Which of the sealed files lie aside with nothing of the Rust app's in their place: the session and the token the
/// user has to give again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Aside {
    pub session: bool,
    pub token: bool,
}

/// Moves `instagram-session.bin` and `telegram-token.bin` to `<stem>.electron.bin` (or `<stem>.electron-<n>.bin` when
/// that is taken) when they are Electron's; a file of the Rust app's stays.
pub fn move_secrets_aside(dir: &Path) -> io::Result<Aside> {
    let mut aside = [false; 2];
    for (i, (file, stem)) in SEALED.iter().enumerate() {
        let file = dir.join(file);
        let electrons = match fs::read(&file) {
            Ok(bytes) => is_safe_storage_blob(&bytes),
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => return Err(err),
        };
        if electrons {
            fs::rename(&file, free_name(dir, stem))?;
        }
        aside[i] = !file.exists() && dir.join(format!("{stem}.electron.bin")).exists();
    }
    Ok(Aside {
        session: aside[0],
        token: aside[1],
    })
}

/// `<stem>.electron.bin`, or the first `<stem>.electron-<n>.bin` (from 2) not taken.
fn free_name(dir: &Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.electron.bin"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem}.electron-{n}.bin")))
        .find(|name| !name.exists())
        .unwrap_or(first)
}

/// Removes [`LAUNCHERS`]; one that isn't there is fine.
pub fn remove_launchers(dir: &Path) -> io::Result<()> {
    for launcher in LAUNCHERS {
        match fs::remove_file(dir.join(launcher)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    Ok(())
}

/// Writes [`MARKER_FILE`]: adopted by the app of `version` at `at` (epoch ms).
pub fn write_marker(dir: &Path, version: &str, at: i64) -> io::Result<()> {
    let text = serde_json::to_string_pretty(&json!({
        "from": "electron",
        "version": version,
        "at": at,
        LOCAL_STATE_KEY: local_state_modified(dir),
    }))
    .map_err(io::Error::other)?;
    let file = dir.join(MARKER_FILE);
    let mut temp = file.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    fs::write(&temp, text)?;
    fs::rename(&temp, &file)
}
