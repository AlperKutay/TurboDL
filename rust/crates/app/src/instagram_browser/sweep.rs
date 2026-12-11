//! What a killed or crashed TurboDL left of its browsers: temporary profiles (their cookie databases are as good as
//! plain text with `--password-store=basic`) and, on macOS (no Job Object, no parent-death signal), the browsers
//! themselves. Cleared once at start, off the UI thread; no browser is started before that is done.
//!
//! A process counts as one of ours only when its executable is Chrome's, Edge's or Chromium's (or Edge's
//! `identity_helper.exe`) and one of its arguments is exactly `--user-data-dir=<profile>`. TurboDL itself and every
//! process it started are never killed: only an orphan (left by an earlier, killed TurboDL) is. The listing is the
//! same shape everywhere (`pid ppid command line`): `ps -ww` on Linux and macOS, CIM on Windows.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use tokio::sync::watch;

use super::launch::PROFILE_PREFIX;

/// One process as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    pid: u32,
    ppid: u32,
    command: String,
}

/// Every process: `pid ppid command line` per line; `None` when they can't be listed.
fn listing() -> Option<String> {
    #[cfg(windows)]
    let listed = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                // UTF-8 out: a profile under a user folder with non-ASCII letters must read as it is
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) $($_.CommandLine)\" }",
            ])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
    };
    #[cfg(unix)]
    let listed = std::process::Command::new("ps")
        .args(["-ww", "-eo", "pid=,ppid=,args="])
        // a UTF-8 locale: in the C locale `ps` prints every non-ASCII letter of a path as `?`
        .env(
            "LC_ALL",
            if cfg!(target_os = "macos") {
                "en_US.UTF-8"
            } else {
                "C.UTF-8"
            },
        )
        .output();
    let listed = listed.ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&listed.stdout).into_owned())
}

fn parse_listing(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.trim_start().splitn(2, char::is_whitespace);
            let pid = parts.next()?.parse().ok()?;
            let rest = parts.next()?.trim_start();
            let (ppid, command) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            Some(Process {
                pid,
                ppid: ppid.parse().ok()?,
                command: command.trim().to_string(),
            })
        })
        .collect()
}

/// The executable's file name, lower case: the quoted first part, or everything before the first ` -` argument (a
/// path with spaces, as `ps` joins them).
fn executable(command: &str) -> String {
    let path = match command.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next().unwrap_or(""),
        None => command.split(" -").next().unwrap_or(""),
    };
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.trim().to_lowercase()
}

/// Chrome, Edge or Chromium (their helpers included), or Edge's identity helper.
fn is_browser(command: &str) -> bool {
    let name = executable(command);
    [
        "chrome",
        "chromium",
        "msedge",
        "microsoft edge",
        "microsoft-edge",
    ]
    .iter()
    .any(|b| name.contains(b))
        || name == "identity_helper.exe"
}

const DATA_DIR: &str = "--user-data-dir=";

/// The `--user-data-dir=` values on a command line, each a whole argument: `--user-data-dir=<path>` (up to the next
/// ` --` argument or the end, as `ps` joins arguments), `--user-data-dir="<path>"` or `"--user-data-dir=<path>"`
/// (Windows quoting).
fn data_dirs(command: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = command[from..].find(DATA_DIR).map(|i| i + from) {
        from = at + DATA_DIR.len();
        let before = command[..at].chars().next_back();
        if !matches!(before, None | Some(' ' | '\t' | '"')) {
            continue;
        }
        let rest = &command[from..];
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next().unwrap_or("")
        } else if before == Some('"') {
            rest.split('"').next().unwrap_or("")
        } else {
            rest.split(" --").next().unwrap_or("").trim_end()
        };
        found.push(value);
    }
    found
}

/// The same folder (Windows: letter case and separators aside; anywhere: a trailing separator aside).
fn same_dir(value: &str, dir: &Path) -> bool {
    let dir = dir.to_string_lossy();
    let trim = |s: &str| s.trim_end_matches(['/', '\\']).to_string();
    if cfg!(windows) {
        let norm = |s: &str| trim(s).replace('/', "\\").to_lowercase();
        norm(value) == norm(&dir)
    } else {
        trim(value) == trim(&dir)
    }
}

/// A browser running with `dir` as its profile.
fn runs_from(process: &Process, dir: &Path) -> bool {
    is_browser(&process.command)
        && data_dirs(&process.command)
            .iter()
            .any(|value| same_dir(value, dir))
}

/// `root` and every process it started, however deep.
// orphans are killed on Unix only; the logic is tested everywhere
#[cfg_attr(not(unix), allow(dead_code))]
fn family(root: u32, processes: &[Process]) -> HashSet<u32> {
    let mut family = HashSet::from([root]);
    loop {
        let before = family.len();
        for p in processes {
            if family.contains(&p.ppid) && p.pid != p.ppid {
                family.insert(p.pid);
            }
        }
        if family.len() == before {
            return family;
        }
    }
}

/// The browsers an earlier, killed TurboDL left running from one of `stale`: neither `me` nor any process it
/// started.
#[cfg_attr(not(unix), allow(dead_code))]
fn orphans(processes: &[Process], stale: &[PathBuf], me: u32) -> Vec<u32> {
    let ours = family(me, processes);
    processes
        .iter()
        .filter(|p| !ours.contains(&p.pid))
        .filter(|p| stale.iter().any(|dir| runs_from(p, dir)))
        .map(|p| p.pid)
        .collect()
}

/// The folders among `stale` a browser still runs from.
fn in_use<'a>(processes: &[Process], stale: &'a [PathBuf]) -> Vec<&'a PathBuf> {
    stale
        .iter()
        .filter(|dir| processes.iter().any(|p| runs_from(p, dir)))
        .collect()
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
/// folders there as it starts are looked at. On Unix a browser an earlier, killed TurboDL left running from one of
/// them is killed first (never this TurboDL or anything it started). A folder a browser still runs from, or that
/// can't be deleted, is kept; without a process list nothing goes on Unix (it would delete a folder in use) and on
/// Windows only what can be deleted (a running browser keeps its files locked).
pub fn sweep_profiles(root: &Path) -> usize {
    let stale = profile_folders(root);
    if stale.is_empty() {
        return 0;
    }
    let Some(text) = listing() else {
        if cfg!(unix) {
            return 0;
        }
        return stale
            .iter()
            .filter(|dir| std::fs::remove_dir_all(dir).is_ok())
            .count();
    };
    #[allow(unused_mut)]
    let mut processes = parse_listing(&text);
    #[cfg(unix)]
    {
        let orphans = orphans(&processes, &stale, std::process::id());
        for pid in &orphans {
            if let Ok(pid) = i32::try_from(*pid) {
                // SAFETY: sends a signal to a browser left running from one of our stale profiles.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        if !orphans.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let Some(text) = listing() else { return 0 };
            processes = parse_listing(&text);
        }
    }
    let busy = in_use(&processes, &stale);
    stale
        .iter()
        .filter(|dir| !busy.contains(dir))
        .filter(|dir| std::fs::remove_dir_all(dir).is_ok())
        .count()
}

/// Holds browser starts back while a sweep runs.
pub(crate) struct Gate {
    free: watch::Sender<bool>,
}

/// Opens the gate again when dropped, however the sweep ended.
pub(crate) struct Held(watch::Sender<bool>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

impl Gate {
    pub(crate) fn new() -> Self {
        Self {
            free: watch::Sender::new(true),
        }
    }

    /// Closed until the returned guard is dropped.
    pub(crate) fn hold(&self) -> Held {
        self.free.send_replace(false);
        Held(self.free.clone())
    }

    /// Done once no sweep holds the gate.
    pub(crate) async fn passed(&self) {
        let mut free = self.free.subscribe();
        let _ = free.wait_for(|free| *free).await;
    }
}

/// The process's gate: every browser start waits for it.
pub(crate) static START_SWEEP: LazyLock<Gate> = LazyLock::new(Gate::new);

/// The start sweep: holds every browser start back from now until the returned work (run it on a blocking thread)
/// has swept `root`.
pub fn sweep_at_start(root: PathBuf) -> impl FnOnce() -> usize + Send + 'static {
    let held = START_SWEEP.hold();
    move || {
        let _held = held;
        sweep_profiles(&root)
    }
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
    fn a_listing_reads_as_pid_parent_and_command_line() {
        let listed = parse_listing(
            "  101     1 /opt/google/chrome/chrome --user-data-dir=/d/p --no-first-run\n\
             102 101 /opt/google/chrome/chrome --type=zygote\n\
             garbage\n\
             4 0\n",
        );
        assert_eq!(
            listed,
            [
                Process {
                    pid: 101,
                    ppid: 1,
                    command: "/opt/google/chrome/chrome --user-data-dir=/d/p --no-first-run".into()
                },
                Process {
                    pid: 102,
                    ppid: 101,
                    command: "/opt/google/chrome/chrome --type=zygote".into()
                },
                Process {
                    pid: 4,
                    ppid: 0,
                    command: String::new()
                },
            ]
        );
    }

    #[test]
    fn the_profile_argument_is_read_whole_however_it_is_quoted() {
        assert_eq!(
            data_dirs("chrome --user-data-dir=/d/p --headless=new"),
            ["/d/p"]
        );
        assert_eq!(
            data_dirs(
                "/A/Google Chrome --user-data-dir=/Users/a/Library/Application Support/TurboDL-rust/browser-profiles/turbodl-browser-x --no-first-run"
            ),
            [
                "/Users/a/Library/Application Support/TurboDL-rust/browser-profiles/turbodl-browser-x"
            ]
        );
        assert_eq!(
            data_dirs(
                r#""C:\E\msedge.exe" --type=utility --user-data-dir="C:\U\ü ş\turbodl-browser-x" --skip"#
            ),
            [r"C:\U\ü ş\turbodl-browser-x"]
        );
        assert_eq!(
            data_dirs(
                r#""C:\E\msedge.exe" "--user-data-dir=C:\U\a b\turbodl-browser-x" --no-first-run"#
            ),
            [r"C:\U\a b\turbodl-browser-x"]
        );
        // part of another argument is not the profile
        assert!(data_dirs("vim --cmd=x--user-data-dir=/d/p").is_empty());
    }

    #[test]
    fn only_browsers_count() {
        assert!(is_browser("/opt/google/chrome/chrome --type=renderer"));
        assert!(is_browser("/usr/lib/chromium/chromium --user-data-dir=/d"));
        assert!(is_browser(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --user-data-dir=/d"
        ));
        assert!(is_browser(
            "/Applications/Microsoft Edge.app/Contents/Frameworks/Microsoft Edge Helper (Renderer).app/Contents/MacOS/Microsoft Edge Helper (Renderer) --type=renderer"
        ));
        assert!(is_browser(
            r#""C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" --type=gpu"#
        ));
        assert!(is_browser(
            r#""C:\P\Edge\Application\158.0\identity_helper.exe" --type=utility"#
        ));
        assert!(!is_browser(
            "vim /d/browser-profiles/turbodl-browser-x/Default/Cookies"
        ));
        assert!(!is_browser("bash -c rm -rf --user-data-dir=/d"));
    }

    fn line(pid: u32, ppid: u32, command: &str) -> String {
        format!("{pid} {ppid} {command}\n")
    }

    #[test]
    fn only_a_real_orphan_is_killed_and_every_live_profile_is_kept() {
        let root = Path::new("/data/browser-profiles");
        let left = root.join("turbodl-browser-left");
        let mine = root.join("turbodl-browser-mine");
        let near = root.join("turbodl-browser-lef");
        let me = 500;
        let listing = [
            line(1, 0, "/sbin/init"),
            line(me, 1, "/usr/bin/turbodl-app"),
            // this TurboDL's own browser and its helper
            line(
                510,
                me,
                &format!(
                    "/opt/google/chrome/chrome --user-data-dir={} --no-first-run",
                    mine.display()
                ),
            ),
            line(
                511,
                510,
                &format!(
                    "/opt/google/chrome/chrome --type=renderer --user-data-dir={}",
                    mine.display()
                ),
            ),
            // an editor naming a profile
            line(
                600,
                1,
                &format!(
                    "vim {}/Default/Cookies --user-data-dir={}",
                    left.display(),
                    left.display()
                ),
            ),
            // a browser on a folder whose name only starts like a stale one
            line(
                700,
                1,
                &format!(
                    "/opt/google/chrome/chrome --user-data-dir={}d --no-first-run",
                    left.display()
                ),
            ),
            // the orphan: reparented to init
            line(
                800,
                1,
                &format!(
                    "/opt/google/chrome/chrome --user-data-dir={} --no-first-run",
                    left.display()
                ),
            ),
            line(
                801,
                800,
                &format!(
                    "/opt/google/chrome/chrome --type=zygote --user-data-dir={}",
                    left.display()
                ),
            ),
        ]
        .concat();
        let processes = parse_listing(&listing);
        let stale = vec![left.clone(), mine.clone(), near.clone()];
        assert_eq!(orphans(&processes, &stale, me), [800, 801]);
        let busy = in_use(&processes, &stale);
        assert_eq!(busy, [&left, &mine]);
    }

    #[test]
    fn windows_paths_match_whatever_their_case_and_separators() {
        if cfg!(windows) {
            assert!(same_dir(
                r"c:\users\ü\TURBODL-browser-x\",
                Path::new(r"C:\Users\Ü\turbodl-browser-x")
            ));
            assert!(same_dir(
                "C:/Users/a/turbodl-browser-x",
                Path::new(r"C:\Users\a\turbodl-browser-x")
            ));
        }
        assert!(!same_dir(
            "/d/turbodl-browser-xy",
            Path::new("/d/turbodl-browser-x")
        ));
        assert!(same_dir(
            "/d/turbodl-browser-x/",
            Path::new("/d/turbodl-browser-x")
        ));
    }

    #[test]
    fn the_listing_keeps_non_ascii_command_lines_as_they_are() {
        // a process whose command line holds a path with a space and non-ASCII letters, as a profile under a user's
        // own folder would
        let marker = "--user-data-dir=/tmp/Çalışma ü ş 中/turbodl-browser-ğ";
        #[cfg(windows)]
        let mut child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd")
                .raw_arg(format!("/c ping -n 20 127.0.0.1 >nul & rem {marker}"))
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        #[cfg(unix)]
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 20", "sh", marker])
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut found = None;
        while found.is_none() && std::time::Instant::now() < deadline {
            found = parse_listing(&listing().unwrap())
                .into_iter()
                .find(|p| p.pid == child.id());
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        let found = found.expect("the process is listed");
        assert!(found.command.contains(marker), "{}", found.command);
        assert_eq!(found.ppid, std::process::id());
    }

    #[tokio::test]
    async fn starts_wait_while_a_sweep_holds_the_gate() {
        let gate = Gate::new();
        // nothing holds it: passes at once
        gate.passed().await;
        let held = gate.hold();
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(100), gate.passed()).await;
        assert!(waited.is_err());
        drop(held);
        tokio::time::timeout(std::time::Duration::from_secs(1), gate.passed())
            .await
            .unwrap();
    }
}
