//! Where the app keeps its files.

use std::path::PathBuf;

/// `$TURBODL_USER_DATA` when set, else `<data dir>/TurboDL-rust`. Never the installed Electron
/// app's `TurboDL` folder.
pub fn user_data_dir() -> PathBuf {
    match std::env::var_os("TURBODL_USER_DATA") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => dirs::data_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("TurboDL-rust"),
    }
}

/// The user's Downloads folder, falling back to the home folder.
pub fn downloads_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}
