//! How TurboDL is started in the background by something else: the native messaging host (TS `host.cjs`
//! `launchSpec`/`launchEnv`), and the API's clients through `api.json`'s `launch` (TS `api-file.ts` `clientLaunch`).
//! Shared by the app, its host mode and the command line, so all three start the app the same way.

use std::collections::BTreeMap;
use std::io;
use std::process::{Command, Stdio};

use crate::api::ApiLaunch;

/// The system the app runs on, as far as starting it differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    /// Linux and the other Unixes.
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

/// What to start, and with which arguments (`api.json`'s `launch` has the same shape).
pub type LaunchSpec = ApiLaunch;

/// TS `launchSpec`: how to start TurboDL from the host, in the tray (`--hidden`). Linux AppImage: its
/// `/tmp/.mount_*` folder goes away when the host exits, so the AppImage file starts. A macOS app bundle goes to
/// `open`, which hands it to launchd, so it outlives the browser and this host. Anything else starts `exe` directly.
pub fn launch_spec(platform: Platform, exe: &str, env: &BTreeMap<String, String>) -> LaunchSpec {
    spec_with(platform, exe, env, "--hidden")
}

/// TS `clientLaunch`, for `api.json`: the same rules as [`launch_spec`], with the mode the app itself runs in
/// (`--headless` for a headless run, else `--hidden`), never its port: a copy started this way takes the port from
/// its settings.
pub fn client_launch(
    platform: Platform,
    exe: &str,
    env: &BTreeMap<String, String>,
    headless: bool,
) -> ApiLaunch {
    let mode = if headless { "--headless" } else { "--hidden" };
    spec_with(platform, exe, env, mode)
}

fn spec_with(
    platform: Platform,
    exe: &str,
    env: &BTreeMap<String, String>,
    mode: &str,
) -> LaunchSpec {
    let var = |name: &str| env.get(name).filter(|value| !value.is_empty());
    if platform == Platform::Other
        && let (Some(appimage), Some(appdir)) = (var("APPIMAGE"), var("APPDIR"))
        && exe.starts_with(&format!("{appdir}/"))
    {
        return LaunchSpec {
            file: appimage.clone(),
            args: vec![mode.to_string()],
        };
    }
    if platform == Platform::MacOs
        && let Some(bundle) = app_bundle(exe)
    {
        return LaunchSpec {
            file: "open".to_string(),
            args: ["-g", "-a", bundle, "--args", mode]
                .map(String::from)
                .to_vec(),
        };
    }
    LaunchSpec {
        file: exe.to_string(),
        args: vec![mode.to_string()],
    }
}

/// The `….app` of `<bundle>.app/Contents/MacOS/<name>` (TS `/^(.*\.app)\/Contents\/MacOS\/[^/]+$/`).
fn app_bundle(exe: &str) -> Option<&str> {
    let (dir, name) = exe.rsplit_once('/')?;
    if name.is_empty() {
        return None;
    }
    let bundle = dir.strip_suffix("/Contents/MacOS")?;
    bundle.ends_with(".app").then_some(bundle)
}

/// The lists AppRun puts the AppImage's mount into, and the variables it adds itself.
const APPRUN_LISTS: [&str; 4] = [
    "PATH",
    "LD_LIBRARY_PATH",
    "XDG_DATA_DIRS",
    "GSETTINGS_SCHEMA_DIR",
];
const APPRUN_MARKERS: [&str; 4] = ["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

/// TS `launchEnv`: the environment for the TurboDL this process starts: a copy without `ELECTRON_RUN_AS_NODE`. With
/// `APPDIR` non-empty (this process runs from an AppImage), also without AppRun's markers and without every
/// `:`-separated entry of the AppRun lists that is `APPDIR` or under it (a list left empty is removed): the mount
/// goes away when this process exits, and another user could then create a folder there.
pub fn launch_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = env.clone();
    out.remove("ELECTRON_RUN_AS_NODE");
    let Some(dir) = env.get("APPDIR").filter(|dir| !dir.is_empty()) else {
        return out;
    };
    let under = format!("{dir}/");
    for name in APPRUN_LISTS {
        let Some(value) = out.get(name) else {
            continue;
        };
        let kept = value
            .split(':')
            .filter(|entry| entry != dir && !entry.starts_with(&under))
            .collect::<Vec<_>>()
            .join(":");
        if kept.is_empty() {
            out.remove(name);
        } else {
            out.insert(name.to_string(), kept);
        }
    }
    for name in APPRUN_MARKERS {
        out.remove(name);
    }
    out
}

/// Starts a program detached from this process (injected, so tests start nothing).
pub trait Spawner {
    /// Starts `spec` with exactly `env` (for the variables that are UTF-8; others are kept).
    fn spawn(&self, spec: &LaunchSpec, env: &BTreeMap<String, String>) -> io::Result<()>;
}

/// The real spawner: detached, no window, its stdio on the null device (the app must not hold on to the caller's
/// pipes), in a process group (Windows) or session (unix) of its own.
pub struct SystemSpawner;

impl Spawner for SystemSpawner {
    fn spawn(&self, spec: &LaunchSpec, env: &BTreeMap<String, String>) -> io::Result<()> {
        let mut command = Command::new(&spec.file);
        command
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let current = system_env();
        for name in current.keys() {
            if !env.contains_key(name) {
                command.env_remove(name);
            }
        }
        for (name, value) in env {
            if current.get(name) != Some(value) {
                command.env(name, value);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS,
            };
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }
        // a session of its own (TS `detached: true`, Python `start_new_session`): started from a shell, the app
        // leaves its session and controlling terminal
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: only `setsid`, which is async-signal-safe, runs between fork and exec
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // not waited for: it runs on after this process exits
        command.spawn().map(drop)
    }
}

/// For a process that starts the app on behalf of a reader of its output (the native host, the command line), once
/// at its start: Windows hands a child every inheritable handle, and this process's stdin, stdout and stderr are
/// such. As Node does at start-up, this clears their inherit flag, so the app started never holds the browser's or
/// the shell's pipes, and whoever reads this process's output to its end gets it when this process exits. (Not part
/// of [`SystemSpawner`]: a test or any other caller spawning must not change the handles of its own process.)
#[cfg(windows)]
pub fn keep_std_handles() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let handles = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if !handle.is_null() {
            // SAFETY: a handle of this process (or an invalid one, which only makes the call fail)
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// This process's environment, the variables that are UTF-8.
pub fn system_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}
