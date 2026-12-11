//! Where the app keeps its files.

use std::path::{Path, PathBuf};

use turbodl_core::settings::Settings;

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

/// The ffmpeg next to the executable (debug builds: also the checkout's dev copies).
pub fn ffmpeg_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    turbodl_core::media::tools::ffmpeg_path(exe.parent()?, cfg!(debug_assertions))
}

/// Core's default settings, except that downloads go to `<Downloads>/TurboDL-rust`.
pub fn default_settings(downloads_dir: &Path) -> Settings {
    Settings {
        // until cutover: `<Downloads>/TurboDL` belongs to the installed Electron app, and two apps
        // writing the same `<name>.turbodl` temp files there would clobber each other
        base_dir: downloads_dir
            .join("TurboDL-rust")
            .to_string_lossy()
            .into_owned(),
        // until cutover: the installed Electron app watches the clipboard by default too, and
        // two apps would each open a confirmation window for every copied link
        watch_clipboard: false,
        ..Settings::defaults(downloads_dir)
    }
}

#[cfg(test)]
mod tests {
    use turbodl_core::settings::normalize_settings;

    use super::*;

    #[test]
    fn default_settings_download_to_their_own_folder() {
        let downloads = Path::new("dl");
        let defaults = default_settings(downloads);
        let expected = downloads
            .join("TurboDL-rust")
            .to_string_lossy()
            .into_owned();
        assert_eq!(defaults.base_dir, expected);
        // everything else is core's
        assert_eq!(
            Settings {
                base_dir: Settings::defaults(downloads).base_dir,
                watch_clipboard: Settings::defaults(downloads).watch_clipboard,
                ..defaults.clone()
            },
            Settings::defaults(downloads)
        );
        // a settings.json without `baseDir` gets it too
        let normalized = normalize_settings(&serde_json::json!({}), &defaults);
        assert_eq!(normalized.base_dir, expected);
        assert!(!normalized.watch_clipboard);
        // but the user can still turn it on
        let on = normalize_settings(&serde_json::json!({ "watchClipboard": true }), &defaults);
        assert!(on.watch_clipboard);
    }
}
