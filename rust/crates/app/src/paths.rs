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

/// The user's Documents folder, falling back to the home folder.
pub fn documents_dir() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The extension's files to install: see [`extension_dir_in`], for this executable.
pub fn extension_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    extension_dir_in(&exe_dir, cfg!(debug_assertions))
}

/// `<exe dir>/extension` when it holds a `manifest.json` (the release archive ships it there).
/// With `allow_dev` (debug builds) and the executable in a checkout (a folder up from it holds
/// `pnpm-workspace.yaml`, and the walk goes no further), `apps/extension/dist` of that checkout
/// when it holds one. Otherwise the folder next to the executable anyway: installing from it
/// says the extension is missing.
pub fn extension_dir_in(exe_dir: &Path, allow_dev: bool) -> PathBuf {
    let bundled = exe_dir.join("extension");
    if bundled.join("manifest.json").is_file() || !allow_dev {
        return bundled;
    }
    exe_dir
        .ancestors()
        .find(|dir| dir.join("pnpm-workspace.yaml").is_file())
        .map(|root| root.join("apps/extension/dist"))
        .filter(|dist| dist.join("manifest.json").is_file())
        .unwrap_or(bundled)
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

    fn touch(file: &Path) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}").unwrap();
    }

    #[test]
    fn the_extension_next_to_the_executable_wins() {
        let root = tempfile::tempdir().unwrap();
        let exe_dir = root.path().join("rust/target/debug");
        touch(&root.path().join("pnpm-workspace.yaml"));
        touch(&root.path().join("apps/extension/dist/manifest.json"));
        touch(&exe_dir.join("extension/manifest.json"));
        for allow_dev in [false, true] {
            assert_eq!(
                extension_dir_in(&exe_dir, allow_dev),
                exe_dir.join("extension")
            );
        }
    }

    #[test]
    fn debug_builds_find_the_checkouts_dist_and_release_builds_do_not() {
        let root = tempfile::tempdir().unwrap();
        let exe_dir = root.path().join("rust/target/debug");
        touch(&root.path().join("pnpm-workspace.yaml"));
        touch(&root.path().join("apps/extension/dist/manifest.json"));
        assert_eq!(
            extension_dir_in(&exe_dir, true),
            root.path().join("apps/extension/dist")
        );
        // a release build looks only next to itself; the install then reports it missing
        assert_eq!(extension_dir_in(&exe_dir, false), exe_dir.join("extension"));
        // a dist without a manifest is not an extension
        std::fs::remove_file(root.path().join("apps/extension/dist/manifest.json")).unwrap();
        assert_eq!(extension_dir_in(&exe_dir, true), exe_dir.join("extension"));
    }

    #[test]
    fn the_walk_stops_at_the_checkout_root() {
        // a dist above the checkout root is never looked at
        let outer = tempfile::tempdir().unwrap();
        touch(&outer.path().join("apps/extension/dist/manifest.json"));
        let checkout = outer.path().join("inner");
        touch(&checkout.join("pnpm-workspace.yaml"));
        let exe_dir = checkout.join("rust/target/debug");
        assert_eq!(extension_dir_in(&exe_dir, true), exe_dir.join("extension"));
    }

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
