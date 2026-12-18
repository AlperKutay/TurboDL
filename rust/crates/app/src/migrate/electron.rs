//! The real checks behind [`ElectronSystem`](super::ElectronSystem), each on a path or key it is given (so tests use
//! temp files and test keys; `main` gives the real ones):
//!
//! - Is an Electron copy running on the folder? Chromium's process singleton: on Windows it holds `<data>\lockfile`
//!   open without letting others write it (and removes it on close); on macOS and Linux the running process listens
//!   on the socket `<data>/SingletonSocket` links to. Only looked at or connected to, never written.
//! - Electron's launch-at-login entry on Windows: an `HKCU\…\Run` value whose name is Electron's own, so it is found
//!   by what it starts (an exe named `TurboDL.exe` outside this app's folder), with its `StartupApproved\Run` twin.

use std::path::{Path, PathBuf};

/// The exe Electron's Run value starts.
const ELECTRON_EXE: &str = "TurboDL.exe";

/// Windows: Chromium's lock file in `data_dir` is open in a running copy (opening it to write is refused with a
/// sharing violation). A file a killed copy left behind opens and counts as free, and so does one refused for another
/// reason (a scanner still holding a closed lock file, an attribute, an ACL): only a sharing violation is a copy that
/// runs. Opened, never written.
#[cfg(windows)]
pub fn lockfile_held(data_dir: &Path) -> bool {
    /// `ERROR_SHARING_VIOLATION`: open in a copy that lets nobody else write it.
    const SHARING_VIOLATION: i32 = 32;
    std::fs::OpenOptions::new()
        .write(true)
        .open(data_dir.join("lockfile"))
        .is_err_and(|err| err.raw_os_error() == Some(SHARING_VIOLATION))
}

/// macOS and Linux: a Chromium copy answers on `data_dir`'s `SingletonSocket` (a link to the socket its running
/// process listens on). A copy killed earlier leaves the link and its lock behind, but nothing answers; and the lock's
/// host name and pid say nothing sure (a host renamed by the network, a pid handed to another process since).
/// Connecting only: nothing is sent, and the copy drops the connection when no message comes.
#[cfg(unix)]
pub fn singleton_socket_answers(data_dir: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(data_dir.join("SingletonSocket")).is_ok()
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
) -> std::io::Result<Vec<String>> {
    use std::io;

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
