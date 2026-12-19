//! Launch at login: a port of `apps/desktop/src/main/autostart.ts` (the Linux autostart entry)
//! plus what Electron's `app.setLoginItemSettings({ openAtLogin, args: ["--hidden"] })` does on
//! Windows (a Run value) and macOS (here a LaunchAgent), under TurboDL's identity. The Linux entry
//! is the Electron app's own file (`turbodl.desktop`), rewritten in place.
//!
//! Where the entry goes is a [`Target`], so tests write to a temp key or folder. The texts and
//! the file targets build on every platform; only the Run value needs Windows.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// The autostart entry's `Name` (and the tray's tooltip).
pub const NAME: &str = "TurboDL";
/// `HKCU\<RUN_KEY>`: what Windows starts at login.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The Run value's name. Electron's own value (its name is Electron's) is left to the migration, which finds it by
/// its data.
pub const RUN_VALUE: &str = "TurboDL";
/// The LaunchAgent's label (and file name, with `.plist`): the app's bundle id.
pub const LAUNCH_AGENT_LABEL: &str = "com.turbodl.app";
/// The autostart entry's file name (TS `turbodl.desktop`).
pub const DESKTOP_FILE: &str = "turbodl.desktop";
/// What the app is started with at login: the window stays in the tray.
pub const HIDDEN: &str = "--hidden";

/// The program the entry starts (TS `ApiLaunch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub exe: PathBuf,
    pub args: Vec<String>,
}

impl Launch {
    /// This program (an AppImage's file rather than its mount), started hidden.
    pub fn current() -> io::Result<Launch> {
        let exe = std::env::current_exe()?;
        let var = |name| std::env::var(name).ok();
        Ok(Launch {
            exe: app_file(&exe, var("APPIMAGE").as_deref(), var("APPDIR").as_deref()),
            args: vec![HIDDEN.to_string()],
        })
    }
}

/// TS `appLocation`: on Linux, the AppImage file when `exe` runs from its mount (`APPDIR`, which
/// changes on every start); otherwise `exe`.
pub fn app_file(exe: &Path, appimage: Option<&str>, appdir: Option<&str>) -> PathBuf {
    if cfg!(target_os = "linux")
        && let (Some(appimage), Some(appdir)) = (appimage, appdir)
        && !appimage.is_empty()
        && !appdir.is_empty()
        && exe.to_string_lossy().starts_with(&format!("{appdir}/"))
    {
        return PathBuf::from(appimage);
    }
    exe.to_path_buf()
}

/// Where the entry goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Windows: the string value `value` of `HKCU\<key>`.
    RunValue { key: String, value: String },
    /// macOS: a LaunchAgent plist.
    LaunchAgent(PathBuf),
    /// Linux: an XDG autostart entry.
    DesktopEntry(PathBuf),
}

/// This system's place for the entry. `xdg_config_home` is `$XDG_CONFIG_HOME`.
pub fn system_target(home: &Path, xdg_config_home: Option<&OsStr>) -> Target {
    if cfg!(windows) {
        Target::RunValue {
            key: RUN_KEY.to_string(),
            value: RUN_VALUE.to_string(),
        }
    } else if cfg!(target_os = "macos") {
        Target::LaunchAgent(launch_agent_file(home))
    } else {
        Target::DesktopEntry(desktop_entry_file(xdg_config_home, home))
    }
}

/// `~/Library/LaunchAgents/com.turbodl.app.plist`.
pub fn launch_agent_file(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist"))
}

/// TS `autostartFile`: `<$XDG_CONFIG_HOME or ~/.config>/autostart/turbodl.desktop`.
pub fn desktop_entry_file(xdg_config_home: Option<&OsStr>, home: &Path) -> PathBuf {
    let config = match xdg_config_home {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.join(".config"),
    };
    config.join("autostart").join(DESKTOP_FILE)
}

/// The Run value's command line: the exe quoted, then its arguments (quoted when they have a
/// space), as Electron writes it.
pub fn run_command(launch: &Launch) -> String {
    let mut parts = vec![format!("\"{}\"", launch.exe.display())];
    for arg in &launch.args {
        if arg.contains(' ') {
            parts.push(format!("\"{arg}\""));
        } else {
            parts.push(arg.clone());
        }
    }
    parts.join(" ")
}

/// TS `desktopExecArg`: one Exec argument, per the Desktop Entry spec.
pub fn desktop_exec_arg(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./+,:@=".contains(c));
    if plain {
        return arg.to_string();
    }
    // the Exec quoting escapes \ " ` $ with a backslash, and the string value's own escaping
    // doubles every backslash
    let mut quoted = String::with_capacity(arg.len() + 2);
    for c in arg.chars() {
        if matches!(c, '\\' | '"' | '`' | '$') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    let quoted = quoted.replace('\\', "\\\\").replace('%', "%%");
    format!("\"{quoted}\"")
}

/// TS `autostartEntry`.
pub fn desktop_entry(launch: &Launch) -> String {
    let file = launch.exe.to_string_lossy();
    let exec: Vec<String> = std::iter::once(file.as_ref())
        .chain(launch.args.iter().map(String::as_str))
        .map(desktop_exec_arg)
        .collect();
    [
        "[Desktop Entry]".to_string(),
        "Type=Application".to_string(),
        format!("Name={NAME}"),
        "Comment=Starts TurboDL in the background".to_string(),
        format!("Exec={}", exec.join(" ")),
        // the session skips the entry once the file is gone (a removed .deb, a deleted
        // AppImage); a plain path, not Exec-quoted
        format!("TryExec={file}"),
        "Terminal=false".to_string(),
        "X-GNOME-Autostart-enabled=true".to_string(),
    ]
    .join("\n")
        + "\n"
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The LaunchAgent: runs the program once at login.
pub fn launch_agent(launch: &Launch) -> String {
    let mut lines = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_string(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#.to_string(),
        r#"<plist version="1.0">"#.to_string(),
        "<dict>".to_string(),
        "  <key>Label</key>".to_string(),
        format!("  <string>{LAUNCH_AGENT_LABEL}</string>"),
        "  <key>ProgramArguments</key>".to_string(),
        "  <array>".to_string(),
    ];
    let file = launch.exe.to_string_lossy();
    for arg in std::iter::once(file.as_ref()).chain(launch.args.iter().map(String::as_str)) {
        lines.push(format!("    <string>{}</string>", xml_escape(arg)));
    }
    lines.extend(
        [
            "  </array>",
            "  <key>RunAtLoad</key>",
            "  <true/>",
            "</dict>",
            "</plist>",
        ]
        .map(String::from),
    );
    lines.join("\n") + "\n"
}

/// TS `applyAutostart`: writes the entry when `enabled` (creating its folder or key), removes it
/// otherwise; idempotent. Nothing else in the key or folder changes.
pub fn apply(target: &Target, enabled: bool, launch: &Launch) -> io::Result<()> {
    match target {
        Target::RunValue { key, value } => apply_run_value(key, value, enabled, launch),
        Target::LaunchAgent(file) => apply_file(file, enabled.then(|| launch_agent(launch))),
        Target::DesktopEntry(file) => apply_file(file, enabled.then(|| desktop_entry(launch))),
    }
}

fn apply_file(file: &Path, content: Option<String>) -> io::Result<()> {
    match content {
        Some(content) => {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(file, content)
        }
        None => match std::fs::remove_file(file) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    }
}

#[cfg(windows)]
fn apply_run_value(key: &str, value: &str, enabled: bool, launch: &Launch) -> io::Result<()> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let gone = |err: io::Error| {
        if err.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(err)
        }
    };
    if enabled {
        let (run, _) = hkcu.create_subkey(key)?;
        run.set_value(value, &run_command(launch))
    } else {
        match hkcu.open_subkey_with_flags(key, KEY_SET_VALUE) {
            Ok(run) => run.delete_value(value).or_else(gone),
            Err(err) => gone(err),
        }
    }
}

#[cfg(not(windows))]
fn apply_run_value(_key: &str, _value: &str, _enabled: bool, _launch: &Launch) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the Run key is Windows only",
    ))
}

/// Turns launch at login on or off (injected into `AppCore`, so tests never touch the system).
pub trait LaunchAtLogin: Send + Sync {
    fn apply(&self, enabled: bool) -> io::Result<()>;

    /// Whether the entry is written again at every start, as TS does on Linux (a moved AppImage
    /// rewrites it).
    fn refresh_at_start(&self) -> bool {
        false
    }
}

/// The entry at `target` for `launch`.
#[derive(Debug, Clone)]
pub struct Autostart {
    pub target: Target,
    pub launch: Launch,
}

impl Autostart {
    /// This program, at this system's place for the entry.
    pub fn system() -> io::Result<Autostart> {
        let home = dirs::home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        Ok(Autostart {
            target: system_target(&home, xdg.as_deref()),
            launch: Launch::current()?,
        })
    }
}

impl LaunchAtLogin for Autostart {
    fn apply(&self, enabled: bool) -> io::Result<()> {
        apply(&self.target, enabled, &self.launch)
    }

    /// On every OS: the exe moved at the switch from the Electron app (and an AppImage or an
    /// installer can move it again), so the entry follows it at each start.
    fn refresh_at_start(&self) -> bool {
        true
    }
}
