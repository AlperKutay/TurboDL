//! What a killed or crashed TurboDL left of its browsers: temporary profiles (their cookie databases are as good as
//! plain text with `--password-store=basic`) and, on macOS (no Job Object, no parent-death signal), the browsers
//! themselves. Cleared once at start, off the UI thread; no browser is started before that is done.
//!
//! A process counts as one of ours only when its executable is Chrome's, Edge's or Chromium's (or Edge's
//! `identity_helper.exe`) and one of its arguments is exactly `--user-data-dir=<profile>`. TurboDL itself and every
//! process it started are never killed. The listing has one shape everywhere (`pid ppid executable<TAB>command
//! line`): `ps -ww` on Linux and macOS, CIM on Windows. Without a listing (it failed or took longer than
//! `LIST_TIMEOUT`) nothing is deleted.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::launch::PROFILE_PREFIX;

/// How long listing the processes may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);

/// One process as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    pid: u32,
    ppid: u32,
    /// Its executable (a file name or a path).
    executable: String,
    command: String,
}

/// What `command` prints, or `None` when it fails or takes longer than `limit` (then it is killed).
fn output_within(mut command: Command, limit: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reading = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reading.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&out).into_owned())
}

#[cfg(unix)]
fn ps(args: &[&str]) -> Command {
    let mut command = Command::new("ps");
    command
        .args(args)
        // a UTF-8 locale: in the C locale `ps` prints every non-ASCII letter of a path as `?`
        .env(
            "LC_ALL",
            if cfg!(target_os = "macos") {
                "en_US.UTF-8"
            } else {
                "C.UTF-8"
            },
        );
    command
}

/// Every process (or only `pid`): `pid ppid executable<TAB>command line` per line; `None` when they can't be listed.
fn listing(pid: Option<u32>) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let filter = pid.map_or(String::new(), |pid| format!(" -Filter \"ProcessId={pid}\""));
        let mut command = Command::new("powershell");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                // UTF-8 out: a profile under a user folder with non-ASCII letters must read as it is
                &format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_Process{filter} | ForEach-Object {{ \"$($_.ProcessId) $($_.ParentProcessId) $($_.Name)`t$($_.CommandLine)\" }}"),
            ])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        output_within(command, LIST_TIMEOUT)
    }
    #[cfg(unix)]
    {
        // the executable apart (`comm`, the last column, may hold spaces on macOS), joined by pid
        let (args, comm) = match pid {
            Some(pid) => {
                let pid = pid.to_string();
                (
                    output_within(
                        ps(&["-ww", "-o", "pid=,ppid=,args=", "-p", &pid]),
                        LIST_TIMEOUT,
                    )?,
                    output_within(ps(&["-ww", "-o", "pid=,comm=", "-p", &pid]), LIST_TIMEOUT)?,
                )
            }
            None => (
                output_within(ps(&["-ww", "-eo", "pid=,ppid=,args="]), LIST_TIMEOUT)?,
                output_within(ps(&["-ww", "-eo", "pid=,comm="]), LIST_TIMEOUT)?,
            ),
        };
        Some(join_ps(&args, &comm))
    }
}

/// `pid ppid args` and `pid comm` lines into `pid ppid comm<TAB>args` lines.
#[cfg_attr(not(unix), allow(dead_code))]
fn join_ps(args: &str, comm: &str) -> String {
    let names: std::collections::HashMap<&str, &str> = comm
        .lines()
        .filter_map(|l| l.trim_start().split_once(char::is_whitespace))
        .map(|(pid, name)| (pid, name.trim()))
        .collect();
    args.lines()
        .filter_map(|l| {
            let (pid, rest) = l.trim_start().split_once(char::is_whitespace)?;
            let (ppid, command) = rest
                .trim_start()
                .split_once(char::is_whitespace)
                .unwrap_or((rest.trim(), ""));
            Some(format!(
                "{pid} {ppid} {}\t{}\n",
                names.get(pid)?,
                command.trim()
            ))
        })
        .collect()
}

fn parse_listing(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (ppid, rest) = rest.trim_start().split_once(char::is_whitespace)?;
            let (executable, command) = rest.split_once('\t').unwrap_or((rest, ""));
            Some(Process {
                pid: pid.parse().ok()?,
                ppid: ppid.parse().ok()?,
                executable: executable.trim().to_string(),
                command: command.trim().to_string(),
            })
        })
        .collect()
}

/// Chrome, Edge or Chromium (their helpers included), or Edge's identity helper, by the executable's file name.
fn is_browser(executable: &str) -> bool {
    let name = executable
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(executable)
        .trim()
        .to_lowercase();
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
    is_browser(&process.executable)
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

/// The browsers running from one of `stale` that are neither `me` nor any process `me` started, however deep: what
/// an earlier, killed TurboDL left (re-parented to init or a subreaper).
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

/// Kills `pid` if it is still a browser running from one of `stale` (the pid isn't reused by something else
/// meanwhile).
#[cfg(unix)]
fn kill_if_still(pid: u32, stale: &[PathBuf], list: &dyn Fn(Option<u32>) -> Option<String>) {
    let Some(now) = list(Some(pid)) else {
        return;
    };
    let still = parse_listing(&now)
        .iter()
        .any(|p| p.pid == pid && stale.iter().any(|dir| runs_from(p, dir)));
    if let (true, Ok(pid)) = (still, i32::try_from(pid)) {
        // SAFETY: sends a signal to a browser left running from one of our stale profiles, checked just before.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Removes the temporary browser profiles under `root` left by an earlier run, and returns how many went. Only the
/// folders there as it starts are looked at. On Unix a browser running from one of them that is neither this
/// TurboDL nor anything it started is killed first. A folder a browser still runs from, or that can't be deleted,
/// is kept. Without a process list (it failed or took too long) nothing goes, on any system.
pub fn sweep_profiles(root: &Path) -> usize {
    sweep_with(root, &listing)
}

/// Every process, or `None` when `list` gives no listing or one that lacks this very process (cut short or
/// garbled: it can't be trusted to show every browser either).
fn every_process(list: &dyn Fn(Option<u32>) -> Option<String>) -> Option<Vec<Process>> {
    let processes = parse_listing(&list(None)?);
    let me = std::process::id();
    processes.iter().any(|p| p.pid == me).then_some(processes)
}

/// `sweep_profiles` with `list` listing the processes (every one, or only the given pid).
fn sweep_with(root: &Path, list: &dyn Fn(Option<u32>) -> Option<String>) -> usize {
    let stale = profile_folders(root);
    if stale.is_empty() {
        return 0;
    }
    let Some(processes) = every_process(list) else {
        return 0;
    };
    #[allow(unused_mut)]
    let mut processes = processes;
    #[cfg(unix)]
    {
        let orphans = orphans(&processes, &stale, std::process::id());
        for pid in &orphans {
            kill_if_still(*pid, &stale, list);
        }
        if !orphans.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
            let Some(again) = every_process(list) else {
                return 0;
            };
            processes = again;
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

/// The start sweep: holds every browser start back from now (call it before anything can start a browser) until
/// the returned work, run on a blocking thread, has swept `root`. The gate opens again however that work ends (also
/// when it is dropped unrun).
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
    fn without_a_process_list_nothing_goes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("turbodl-browser-aaa").join("Default")).unwrap();
        assert_eq!(sweep_with(root.path(), &|_| None), 0);
        assert!(
            root.path()
                .join("turbodl-browser-aaa")
                .join("Default")
                .is_dir()
        );
    }

    #[test]
    fn a_listing_without_this_process_counts_as_none() {
        let root = tempfile::tempdir().unwrap();
        let left = root.path().join("turbodl-browser-aaa");
        std::fs::create_dir_all(left.join("Default")).unwrap();
        // cut short: other processes, but not this one
        let cut = |_: Option<u32>| Some("1 0 init\t/sbin/init\n2 1 bash\tbash\n".to_string());
        assert_eq!(sweep_with(root.path(), &cut), 0);
        assert!(left.join("Default").is_dir());
        // whole: this process is there, and no browser runs from the folder
        let me = std::process::id();
        let whole = move |_: Option<u32>| {
            Some(format!(
                "1 0 init\t/sbin/init\n{me} 1 turbodl-app\tturbodl-app\n"
            ))
        };
        assert_eq!(sweep_with(root.path(), &whole), 1);
        assert!(!left.exists());
    }

    #[test]
    fn a_listing_that_takes_too_long_is_none_and_its_process_is_killed() {
        #[cfg(windows)]
        let command = {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            c
        };
        // `exec`: one process, so killing it leaves nothing behind
        #[cfg(unix)]
        let command = {
            let mut c = Command::new("sh");
            c.args(["-c", "exec sleep 30"]);
            c
        };
        let started = Instant::now();
        assert_eq!(output_within(command, Duration::from_millis(500)), None);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_missing_root_is_nothing_to_sweep() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(sweep_profiles(&root.path().join("browser-profiles")), 0);
    }

    #[test]
    fn a_listing_reads_as_pid_parent_executable_and_command_line() {
        let listed = parse_listing(
            "  101     1 chrome\t/opt/google/chrome/chrome --user-data-dir=/d/p --no-first-run\n\
             102 101 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome\t--type=zygote\n\
             garbage\n\
             4 0 kthreadd\t\n",
        );
        let process = |pid, ppid, executable: &str, command: &str| Process {
            pid,
            ppid,
            executable: executable.into(),
            command: command.into(),
        };
        assert_eq!(
            listed,
            [
                process(
                    101,
                    1,
                    "chrome",
                    "/opt/google/chrome/chrome --user-data-dir=/d/p --no-first-run"
                ),
                process(
                    102,
                    101,
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                    "--type=zygote"
                ),
                process(4, 0, "kthreadd", ""),
            ]
        );
    }

    #[test]
    fn ps_columns_join_by_pid_with_the_executable_apart() {
        let args = "  10     1 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --user-data-dir=/d\n   11 10 vim /d/x\n";
        let comm = "10 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome\n11 vim\n";
        assert_eq!(
            join_ps(args, comm),
            "10 1 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome\t/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --user-data-dir=/d\n11 10 vim\tvim /d/x\n"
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
    fn only_browsers_count_by_their_executable() {
        assert!(is_browser("chrome"));
        assert!(is_browser("/opt/google/chrome/chrome"));
        assert!(is_browser("/usr/lib/chromium/chromium"));
        assert!(is_browser(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        ));
        assert!(is_browser(
            "/Applications/Microsoft Edge.app/Contents/Frameworks/Microsoft Edge Helper (Renderer).app/Contents/MacOS/Microsoft Edge Helper (Renderer)"
        ));
        assert!(is_browser("msedge.exe"));
        assert!(is_browser("identity_helper.exe"));
        assert!(!is_browser("vim"));
        assert!(!is_browser("bash"));
        assert!(!is_browser("/usr/bin/python3"));
    }

    fn line(pid: u32, ppid: u32, executable: &str, command: &str) -> String {
        format!("{pid} {ppid} {executable}\t{command}\n")
    }

    #[test]
    fn only_a_real_orphan_is_killed_and_every_live_profile_is_kept() {
        let root = Path::new("/data/browser-profiles");
        let left = root.join("turbodl-browser-left");
        let mine = root.join("turbodl-browser-mine");
        let near = root.join("turbodl-browser-lef");
        let me = 500;
        let chrome = "/opt/google/chrome/chrome";
        let listing = [
            line(1, 0, "init", "/sbin/init"),
            line(me, 1, "turbodl-app", "/usr/bin/turbodl-app"),
            // this TurboDL's own browser and its helper
            line(
                510,
                me,
                "chrome",
                &format!("{chrome} --user-data-dir={} --no-first-run", mine.display()),
            ),
            line(
                511,
                510,
                "chrome",
                &format!(
                    "{chrome} --type=renderer --user-data-dir={}",
                    mine.display()
                ),
            ),
            // an editor naming a profile, even with the argument
            line(
                600,
                1,
                "vim",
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
                "chrome",
                &format!(
                    "{chrome} --user-data-dir={}d --no-first-run",
                    left.display()
                ),
            ),
            // the orphan: re-parented to init, with its helper
            line(
                800,
                1,
                "chrome",
                &format!("{chrome} --user-data-dir={} --no-first-run", left.display()),
            ),
            line(
                801,
                800,
                "chrome",
                &format!("{chrome} --type=zygote --user-data-dir={}", left.display()),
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
        // own folder would; the process itself (no child of its own) is what is listed and killed
        let marker = "--user-data-dir=/tmp/Çalışma ü ş 中/turbodl-browser-ğ";
        #[cfg(windows)]
        let mut child = {
            use std::os::windows::process::CommandExt;
            Command::new("powershell")
                .raw_arg(format!(
                    "-NoProfile -Command \"Start-Sleep -Seconds 20 # {marker}\""
                ))
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        // `; :` keeps the shell from exec'ing `sleep` in its place (bash as sh does), so the marker stays listed; its
        // own process group, so `sleep` goes with it
        #[cfg(unix)]
        let mut child = {
            use std::os::unix::process::CommandExt;
            Command::new("sh")
                .args(["-c", "sleep 20; :", "sh", marker])
                .process_group(0)
                .spawn()
                .unwrap()
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut found = None;
        while found.is_none() && Instant::now() < deadline {
            found = parse_listing(&listing(None).unwrap())
                .into_iter()
                .find(|p| p.pid == child.id());
            std::thread::sleep(Duration::from_millis(100));
        }
        let one = listing(Some(child.id())).map(|l| parse_listing(&l));
        #[cfg(unix)]
        // SAFETY: signals the test's own child process group
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL)
        };
        let _ = child.kill();
        let _ = child.wait();
        let found = found.expect("the process is listed");
        assert!(found.command.contains(marker), "{}", found.command);
        assert_eq!(found.ppid, std::process::id());
        // listed alone too (the check before a kill)
        assert_eq!(one.unwrap(), [found]);
    }

    #[tokio::test]
    async fn starts_wait_while_a_sweep_holds_the_gate() {
        let gate = Gate::new();
        // nothing holds it: passes at once
        gate.passed().await;
        let held = gate.hold();
        let waited = tokio::time::timeout(Duration::from_millis(100), gate.passed()).await;
        assert!(waited.is_err());
        drop(held);
        tokio::time::timeout(Duration::from_secs(1), gate.passed())
            .await
            .unwrap();
    }
}
