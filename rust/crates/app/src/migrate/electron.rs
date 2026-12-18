//! The real checks behind [`ElectronSystem`](super::ElectronSystem), each on a path or key it is given (so tests use
//! temp files and test keys; `main` gives the real ones):
//!
//! - Is an Electron copy running on the folder? Chromium's process singleton: on Windows it holds `<data>\lockfile`
//!   open without letting others write it (and removes it on close); on macOS and Linux `<data>/SingletonLock` is a
//!   symlink to `<host>-<pid>`. Only looked at, never written or signalled.
//! - Electron's launch-at-login entry on Windows: an `HKCU\…\Run` value whose name is Electron's own, so it is found
//!   by what it starts (an exe named `TurboDL.exe` outside this app's folder), with its `StartupApproved\Run` twin.

use std::io;
use std::path::{Path, PathBuf};

/// The exe Electron's Run value starts.
const ELECTRON_EXE: &str = "TurboDL.exe";

/// Windows: Chromium's lock file in `data_dir` is open in a running copy (opening it to write is refused). A file a
/// killed copy left behind opens and counts as free. Opened, never written.
#[cfg(windows)]
pub fn lockfile_held(data_dir: &Path) -> bool {
    /// `ERROR_ACCESS_DENIED`: a lock file opened to be removed on close.
    const ACCESS_DENIED: i32 = 5;
    /// `ERROR_SHARING_VIOLATION`: open in a copy that lets nobody else write it.
    const SHARING_VIOLATION: i32 = 32;
    match std::fs::OpenOptions::new()
        .write(true)
        .open(data_dir.join("lockfile"))
    {
        Ok(_) => false,
        Err(err) => matches!(err.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION)),
    }
}

/// macOS and Linux: `data_dir`'s `SingletonLock` names `host` and a process `alive` says runs.
pub fn singleton_lock_held(data_dir: &Path, host: &str, alive: impl Fn(i32) -> bool) -> bool {
    let Ok(target) = std::fs::read_link(data_dir.join("SingletonLock")) else {
        return false;
    };
    let target = target.to_string_lossy();
    let Some((lock_host, pid)) = target.rsplit_once('-') else {
        return false;
    };
    lock_host == host && pid.parse::<i32>().is_ok_and(alive)
}

/// A process with this id runs (signal 0: nothing is sent). Only positive ids: 0 and negative ones name process
/// groups.
#[cfg(unix)]
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill with signal 0 only checks that the process exists and may be signalled
    let sent = unsafe { libc::kill(pid, 0) };
    sent == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// This machine's name, as Chromium writes it in `SingletonLock`.
#[cfg(unix)]
pub fn host_name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; the name is cut at its first NUL below
    let got = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if got != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// The program a Run value's command line starts: the quoted first part, or up to `.exe`, or the first word.
pub fn run_value_exe(data: &str) -> Option<PathBuf> {
    let data = data.trim_start();
    if let Some(quoted) = data.strip_prefix('"') {
        return quoted.find('"').map(|end| PathBuf::from(&quoted[..end]));
    }
    let lower = data.to_ascii_lowercase();
    let end = match lower.find(".exe") {
        Some(at)
            if lower[at + 4..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace) =>
        {
            at + 4
        }
        _ => data.find(char::is_whitespace).unwrap_or(data.len()),
    };
    let exe = data[..end].trim();
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

/// A folder as Windows compares it: case and separators aside.
fn folder_key(folder: &Path) -> String {
    folder
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// The names of the Run values (name, command line) that start an Electron `TurboDL.exe` outside `own_dir`.
pub fn electron_run_values(values: &[(String, String)], own_dir: &Path) -> Vec<String> {
    let own = folder_key(own_dir);
    values
        .iter()
        .filter(|(_, data)| {
            run_value_exe(data).is_some_and(|exe| {
                let named = exe
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(ELECTRON_EXE));
                let elsewhere = exe.parent().is_some_and(|dir| folder_key(dir) != own);
                named && elsewhere
            })
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Deletes Electron's values from `HKCU\<run_key>` (see [`electron_run_values`]) and their twins in
/// `HKCU\<approved_key>`; the names deleted. Keys that aren't there are fine, and none is created.
#[cfg(windows)]
pub fn remove_electron_run_values(
    run_key: &str,
    approved_key: &str,
    own_dir: &Path,
) -> io::Result<Vec<String>> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let run = match hkcu.open_subkey_with_flags(run_key, KEY_QUERY_VALUE | KEY_SET_VALUE) {
        Ok(run) => run,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    // string values only: a Run value of another type is nobody's command line here
    let values: Vec<(String, String)> = run
        .enum_values()
        .filter_map(Result::ok)
        .filter_map(|(name, _)| {
            let data: String = run.get_value(&name).ok()?;
            Some((name, data))
        })
        .collect();
    let names = electron_run_values(&values, own_dir);
    let approved = hkcu
        .open_subkey_with_flags(approved_key, KEY_SET_VALUE)
        .ok();
    for name in &names {
        run.delete_value(name)?;
        if let Some(approved) = &approved {
            match approved.delete_value(name) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
    }
    Ok(names)
}
