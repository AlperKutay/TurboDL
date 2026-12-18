//! The app's data folder, which the app, its API clients and the command line all find the same way: the Electron
//! app's `userData`, `<config dir>/TurboDL` (`%APPDATA%\TurboDL`, `~/Library/Application Support/TurboDL`, and on
//! Linux `$XDG_CONFIG_HOME/TurboDL` or `~/.config/TurboDL`), read in place.
//!
//! Debug builds default to `<config dir>/TurboDL-dev` instead (D11): a `cargo run` (or a debug `turbodl` looking for
//! it) never takes the installed app's data, lock or migration.
//!
//! On Linux a *relative* `$XDG_CONFIG_HOME` is ignored (the `dirs` crate's rule: such a value is broken config), where
//! the Electron app and the Python client would take it as it is.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Overrides the data folder for the app and its clients (tests and side-by-side runs).
pub const USER_DATA_ENV: &str = "TURBODL_USER_DATA";
/// The installed app's folder name (the Electron app's `productName`).
pub const DATA_DIR_NAME: &str = "TurboDL";
/// Debug builds' folder name.
pub const DEV_DATA_DIR_NAME: &str = "TurboDL-dev";

/// The folder name of a release (`debug` false) or debug build.
pub const fn dir_name(debug: bool) -> &'static str {
    if debug {
        DEV_DATA_DIR_NAME
    } else {
        DATA_DIR_NAME
    }
}

/// Where the folder lives: the system's config dir (none on a system without one).
pub fn default_data_root() -> Option<PathBuf> {
    dirs::config_dir()
}

/// `$TURBODL_USER_DATA` when set, else `<config dir>/TurboDL` (debug builds: `TurboDL-dev`).
pub fn user_data_dir() -> PathBuf {
    user_data_dir_from(std::env::var_os(USER_DATA_ENV), default_data_root())
}

/// [`user_data_dir`] from the variable's value and the folder's root (the temp folder when there is none): an empty
/// variable counts as unset.
pub fn user_data_dir_from(var: Option<OsString>, root: Option<PathBuf>) -> PathBuf {
    match var {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => root
            .unwrap_or_else(std::env::temp_dir)
            .join(dir_name(cfg!(debug_assertions))),
    }
}

/// Whether `$TURBODL_USER_DATA` (`var`) names another folder than this build's default under `root`: a run with a
/// data folder of its own (tests, dev runs). Naming the default folder itself (a client that put the app's folder in
/// the variable, then started the app with it) is the normal app. Folders that exist are compared as the system
/// resolves them; otherwise as written (ignoring case on Windows, and a trailing separator).
pub fn other_user_data(var: Option<OsString>, root: Option<PathBuf>) -> bool {
    let Some(var) = var.filter(|var| !var.is_empty()) else {
        return false;
    };
    !same_folder(&PathBuf::from(var), &user_data_dir_from(None, root))
}

fn same_folder(a: &Path, b: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return a == b;
    }
    let written = |p: &Path| {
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
