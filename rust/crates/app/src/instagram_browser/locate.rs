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

/// The installed Chrome or Edge, Chrome first.
pub fn find_browser() -> Option<PathBuf> {
    candidates().into_iter().find(|p| usable(p))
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
