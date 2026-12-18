//! Where the app keeps its files.

use std::path::{Path, PathBuf};

/// `$TURBODL_USER_DATA` when set, else `<config dir>/TurboDL` (debug builds: `TurboDL-dev`; core's, shared with the
/// API's clients and the command line).
pub use turbodl_core::user_data::user_data_dir;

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

#[cfg(test)]
mod tests {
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
}
