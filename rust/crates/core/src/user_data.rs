//! The app's data folder, which the app, its API clients and the command line all find the same way: the one place
//! the switch from the Electron app changes (preview: `<data dir>/TurboDL-rust`; after it, the Electron app's
//! `TurboDL` folder, on Linux under the config dir as Electron keeps it).

use std::ffi::OsString;
use std::path::PathBuf;

/// Overrides the data folder for the app and its clients (tests and side-by-side runs).
pub const USER_DATA_ENV: &str = "TURBODL_USER_DATA";
/// The preview's own folder name: never the installed Electron app's `TurboDL`.
pub const DATA_DIR_NAME: &str = "TurboDL-rust";

/// `$TURBODL_USER_DATA` when set, else `<data dir>/TurboDL-rust`.
pub fn user_data_dir() -> PathBuf {
    user_data_dir_from(std::env::var_os(USER_DATA_ENV), dirs::data_dir())
}

/// [`user_data_dir`] from the variable's value and the system's data dir (the temp folder when it has none): an
/// empty variable counts as unset.
pub fn user_data_dir_from(var: Option<OsString>, data_dir: Option<PathBuf>) -> PathBuf {
    match var {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => data_dir
            .unwrap_or_else(std::env::temp_dir)
            .join(DATA_DIR_NAME),
    }
}

/// Whether `$TURBODL_USER_DATA` (`var`) names another folder than the default `<data dir>/TurboDL-rust`: a run with a
/// data folder of its own (tests, dev runs). Naming the default folder itself (a client that put the preview's folder
/// in the variable, then started the app with it) is the normal app. Folders that exist are compared as the system
/// resolves them; otherwise as written (ignoring case on Windows, and a trailing separator).
pub fn other_user_data(var: Option<OsString>, data_dir: Option<PathBuf>) -> bool {
    let Some(var) = var.filter(|var| !var.is_empty()) else {
        return false;
    };
    !same_folder(&PathBuf::from(var), &user_data_dir_from(None, data_dir))
}

fn same_folder(a: &std::path::Path, b: &std::path::Path) -> bool {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return a == b;
    }
    let written = |p: &std::path::Path| {
        let text = p.to_string_lossy().into_owned();
        if cfg!(windows) {
            text.replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase()
        } else {
            text.trim_end_matches('/').to_string()
        }
    };
    written(a) == written(b)
}
