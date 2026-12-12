//! Where the installed Chrome or Edge is. Only the program is used: every run gets a fresh temporary profile, never
//! the user's own.

use std::path::{Path, PathBuf};

/// Neither browser is installed: core's text, which the profile service tells apart from other open failures.
pub use turbodl_core::instagram::driver::NO_BROWSER;

/// The places Chrome and Edge install to on this system, Chrome first.
fn candidates() -> Vec<PathBuf> {
    let mut found = Vec::new();
    #[cfg(windows)]
    {
        let roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        for program in [
            r"Google\Chrome\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
        ] {
            found.extend(roots.iter().map(|root| root.join(program)));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let apps = [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Chromium.app/Contents/MacOS/Chromium",
        ];
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join("Applications"));
        }
        for app in apps {
            found.extend(roots.iter().map(|root| root.join(app)));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let names = [
            "google-chrome",
            "google-chrome-stable",
            "microsoft-edge",
            "microsoft-edge-stable",
            "chromium",
            "chromium-browser",
        ];
        let path = std::env::var_os("PATH").unwrap_or_default();
        for name in names {
            found.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
        }
    }
    found
}

fn usable(path: &Path) -> bool {
    path.is_file()
}

/// Whether `path` is a snap package's browser, or leads to one: Ubuntu's `chromium` and `chromium-browser` are
/// snaps (snapd's launcher, or a short script that runs one), whose confinement likely keeps them out of the
/// hidden folder in the home folder where TurboDL makes the browser profiles.
fn is_snap(path: &Path) -> bool {
    let real = std::fs::canonicalize(path).ok();
    snap_path(path, real.as_deref()) || runs_a_snap(real.as_deref().unwrap_or(path))
}

/// A path into `/snap` as given or once resolved, or one that resolves to snapd's own launcher (`/snap/bin/<name>`
/// is a link to `/usr/bin/snap`, which runs the snap of that name).
fn snap_path(given: &Path, resolved: Option<&Path>) -> bool {
    given.starts_with("/snap")
        || resolved
            .is_some_and(|r| r.starts_with("/snap") || r.file_name() == Some("snap".as_ref()))
}

/// A short script (not the browser itself, which is many megabytes) that runs something under `/snap/`.
fn runs_a_snap(file: &Path) -> bool {
    let small = std::fs::metadata(file).is_ok_and(|m| m.len() < 64 * 1024);
    small
        && std::fs::read(file).is_ok_and(|bytes| {
            bytes.starts_with(b"#!") && String::from_utf8_lossy(&bytes).contains("/snap/")
        })
}

/// The first usable candidate that isn't a snap; a snap only when nothing else is there (it may still work).
fn pick(
    candidates: Vec<PathBuf>,
    usable: impl Fn(&Path) -> bool,
    is_snap: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let usable: Vec<PathBuf> = candidates.into_iter().filter(|p| usable(p)).collect();
    usable
        .iter()
        .find(|p| !is_snap(p))
        .or(usable.first())
        .cloned()
}

/// The installed Chrome or Edge, Chrome first; a snap Chromium last.
pub fn find_browser() -> Option<PathBuf> {
    pick(candidates(), usable, is_snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_candidate_is_chrome_or_edge_or_chromium() {
        let candidates = candidates();
        assert!(!candidates.is_empty());
        for c in candidates {
            let name = c.to_string_lossy().to_lowercase();
            assert!(
                ["chrome", "edge", "chromium"]
                    .iter()
                    .any(|b| name.contains(b)),
                "{name}"
            );
        }
    }

    #[test]
    fn a_snap_chromium_is_taken_only_when_nothing_else_is_there() {
        let snap = |p: &Path| p.starts_with("/snap");
        let all = |_: &Path| true;
        let both = vec![
            PathBuf::from("/snap/bin/chromium"),
            PathBuf::from("/usr/bin/google-chrome"),
        ];
        assert_eq!(
            pick(both.clone(), all, snap),
            Some(PathBuf::from("/usr/bin/google-chrome"))
        );
        assert_eq!(
            pick(both, |p: &Path| p.starts_with("/snap"), snap),
            Some(PathBuf::from("/snap/bin/chromium"))
        );
        assert_eq!(pick(Vec::new(), all, snap), None);
    }

    #[test]
    fn a_script_that_runs_a_snap_is_a_snap() {
        let dir = tempfile::tempdir().unwrap();
        let wrapper = dir.path().join("chromium-browser");
        std::fs::write(&wrapper, "#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n").unwrap();
        assert!(is_snap(&wrapper));
        let other = dir.path().join("google-chrome");
        std::fs::write(&other, "#!/bin/sh\nexec /opt/google/chrome/chrome \"$@\"\n").unwrap();
        assert!(!is_snap(&other));
    }

    #[test]
    fn snapds_launcher_and_paths_into_snap_are_snaps() {
        let p = Path::new;
        // `/snap/bin/chromium` is a link to snapd's `/usr/bin/snap`
        assert!(snap_path(p("/snap/bin/chromium"), Some(p("/usr/bin/snap"))));
        assert!(snap_path(p("/usr/bin/chromium"), Some(p("/usr/bin/snap"))));
        assert!(snap_path(
            p("/usr/bin/chromium"),
            Some(p("/snap/chromium/current/usr/lib/chromium-browser/chrome"))
        ));
        assert!(snap_path(p("/snap/bin/chromium"), None));
        assert!(!snap_path(
            p("/usr/bin/google-chrome"),
            Some(p("/opt/google/chrome/google-chrome"))
        ));
        assert!(!snap_path(p("/usr/bin/chromium"), None));
    }

    #[cfg(windows)]
    #[test]
    fn windows_always_has_edge() {
        // Edge ships with Windows: a browser is found whenever Edge is there (a machine without it skips)
        let edge = candidates()
            .into_iter()
            .find(|c| c.ends_with("msedge.exe") && c.is_file());
        if edge.is_none() {
            eprintln!("skipped: Edge isn't installed here");
            return;
        }
        assert!(find_browser().is_some());
    }
}
