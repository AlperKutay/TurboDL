//! What a killed or crashed TurboDL left of its browsers: temporary profiles (their cookie databases are as good as
//! plain text with `--password-store=basic`) and, on macOS (no Job Object, no parent-death signal), the browsers
//! themselves. Cleared once at start, off the UI thread.

use std::path::{Path, PathBuf};

use super::launch::PROFILE_PREFIX;

/// The command lines of the processes that may be one of our browsers (`pid command line` per entry); `None` when
/// they can't be listed.
fn browser_processes() -> Option<Vec<(u32, String)>> {
    #[cfg(windows)]
    let listed = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_Process -Filter \"Name='chrome.exe' or Name='msedge.exe' or Name='identity_helper.exe'\" | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }",
            ])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
    };
    #[cfg(unix)]
    let listed = std::process::Command::new("ps")
        .args(["-eo", "pid=,args="])
        .output();
    let listed = listed.ok().filter(|o| o.status.success())?;
    Some(
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter_map(|line| {
                let (pid, command) = line.trim_start().split_once(' ')?;
                Some((pid.parse().ok()?, command.to_string()))
            })
            .collect(),
    )
}

/// Whether a command line names this profile folder.
fn uses(command: &str, profile: &Path) -> bool {
    let profile = profile.to_string_lossy();
    if cfg!(windows) {
        command.to_lowercase().contains(&profile.to_lowercase())
    } else {
        command.contains(profile.as_ref())
    }
}

/// The profile folders under `root` (`turbodl-browser-*`).
fn profile_folders(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(PROFILE_PREFIX))
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// Removes the temporary browser profiles under `root` left by an earlier run, and returns how many went. Only the
/// folders there as it starts are looked at (a browser started meanwhile is left alone). On Unix a browser still
/// running from one of them was orphaned by a killed TurboDL and is killed first; elsewhere (and when the processes
/// can't be listed on Unix) a folder still in use is kept: a browser runs from it, or it can't be deleted.
pub fn sweep_profiles(root: &Path) -> usize {
    let stale = profile_folders(root);
    if stale.is_empty() {
        return 0;
    }
    let Some(mut running) = browser_processes() else {
        // Unix can delete a folder a browser still uses: nothing goes without the process list
        if cfg!(unix) {
            return 0;
        }
        return stale
            .iter()
            .filter(|dir| std::fs::remove_dir_all(dir).is_ok())
            .count();
    };
    #[cfg(unix)]
    {
        let orphans: Vec<u32> = running
            .iter()
            .filter(|(_, command)| stale.iter().any(|dir| uses(command, dir)))
            .map(|(pid, _)| *pid)
            .collect();
        for pid in &orphans {
            if let Ok(pid) = i32::try_from(*pid) {
                // SAFETY: sends a signal to a process that runs from one of our stale profiles.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        if !orphans.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            running = browser_processes().unwrap_or_default();
        }
    }
    running.retain(|(_, command)| stale.iter().any(|dir| uses(command, dir)));
    stale
        .iter()
        .filter(|dir| !running.iter().any(|(_, command)| uses(command, dir)))
        .filter(|dir| std::fs::remove_dir_all(dir).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_profiles_go_and_nothing_else_does() {
        let root = tempfile::tempdir().unwrap();
        for name in ["turbodl-browser-aaa", "turbodl-browser-bbb"] {
            let dir = root.path().join(name).join("Default");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("Cookies"), b"sessionid").unwrap();
        }
        std::fs::create_dir_all(root.path().join("something-else")).unwrap();
        std::fs::write(root.path().join("turbodl-browser-file"), b"not a folder").unwrap();
        assert_eq!(sweep_profiles(root.path()), 2);
        let mut left: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["something-else", "turbodl-browser-file"]);
        assert_eq!(sweep_profiles(root.path()), 0);
    }

    #[test]
    fn a_missing_root_is_nothing_to_sweep() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(sweep_profiles(&root.path().join("browser-profiles")), 0);
    }

    #[test]
    fn a_command_line_uses_the_profile_it_names() {
        let profile = Path::new("/data/browser-profiles/turbodl-browser-abc");
        assert!(uses(
            "chrome --user-data-dir=/data/browser-profiles/turbodl-browser-abc --headless=new",
            profile
        ));
        assert!(!uses(
            "chrome --user-data-dir=/data/browser-profiles/turbodl-browser-xyz",
            profile
        ));
    }
}
