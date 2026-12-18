//! Where the app keeps its files, and where it finds what its package ships.
//!
//! The package's layout: `turbodl-app`, the `turbodl` command and `ffmpeg` sit in one folder (a macOS app's
//! `Contents/MacOS`); the extension is `extension/` next to them, or `Contents/Resources/extension` in a macOS app
//! ([`extension_dir_in`]). The licence files ship beside them (macOS: in `Contents/Resources`); the app reads none of
//! them.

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

/// The first of these that holds a `manifest.json`:
/// - `<exe dir>/extension` (Windows and Linux packages ship it next to the executable);
/// - in a macOS app (the executable in `<name>.app/Contents/MacOS`), `Contents/Resources/extension`:
///   only code goes in `Contents/MacOS`, since codesign seals any other file there as code;
/// - with `allow_dev` (debug builds) and the executable in a checkout (a folder up from it holds
///   `pnpm-workspace.yaml`, and the walk goes no further), `apps/extension/dist` of that checkout.
///
/// Otherwise the package's own place anyway (`Resources/extension` in a macOS app, else next to
/// the executable): installing from it says the extension is missing.
pub fn extension_dir_in(exe_dir: &Path, allow_dev: bool) -> PathBuf {
    let has_manifest = |dir: &Path| dir.join("manifest.json").is_file();
    let beside = exe_dir.join("extension");
    let resources = mac_resources(exe_dir).map(|dir| dir.join("extension"));
    if has_manifest(&beside) {
        return beside;
    }
    let packaged = resources.unwrap_or(beside);
    if has_manifest(&packaged) || !allow_dev {
        return packaged;
    }
    exe_dir
        .ancestors()
        .find(|dir| dir.join("pnpm-workspace.yaml").is_file())
        .map(|root| root.join("apps/extension/dist"))
        .filter(|dist| has_manifest(dist))
        .unwrap_or(packaged)
}

/// `Contents/Resources` when `exe_dir` is a macOS app's `Contents/MacOS` (told by the layout, so
/// the rule is the same on every OS).
fn mac_resources(exe_dir: &Path) -> Option<PathBuf> {
    let contents = exe_dir.parent()?;
    let is_bundle = exe_dir.file_name()? == "MacOS" && contents.file_name()? == "Contents";
    is_bundle.then(|| contents.join("Resources"))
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
    fn a_macos_bundle_keeps_the_extension_in_its_resources() {
        let root = tempfile::tempdir().unwrap();
        let contents = root.path().join("TurboDL.app/Contents");
        let exe_dir = contents.join("MacOS");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let resources = contents.join("Resources/extension");
        // missing: the bundle's own place, so the install names where it should be
        for allow_dev in [false, true] {
            assert_eq!(extension_dir_in(&exe_dir, allow_dev), resources);
        }
        touch(&resources.join("manifest.json"));
        for allow_dev in [false, true] {
            assert_eq!(extension_dir_in(&exe_dir, allow_dev), resources);
        }
        // one next to the exe still wins
        touch(&exe_dir.join("extension/manifest.json"));
        assert_eq!(extension_dir_in(&exe_dir, false), exe_dir.join("extension"));
    }

    #[test]
    fn only_a_contents_macos_folder_is_a_bundle() {
        let root = tempfile::tempdir().unwrap();
        // a `MacOS` folder outside `Contents` is an ordinary folder
        let exe_dir = root.path().join("tools/MacOS");
        touch(&root.path().join("tools/Resources/extension/manifest.json"));
        assert_eq!(extension_dir_in(&exe_dir, false), exe_dir.join("extension"));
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
