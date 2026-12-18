//! Putting the `turbodl` command on the PATH: a port of `apps/desktop/src/main/cli-install.ts`.
//!
//! - [`write_cli_command`] copies the `turbodl` binary from next to `turbodl-app` into `<data dir>/bin` (only when
//!   its bytes differ; a locked old copy is kept), so the PATH entry or link stays put when the app's folder moves.
//!   TS wrote a launcher (`turbodl.exe` + `turbodl.cfg`, or a shell script) that ran the Electron exe in Node mode;
//!   the Rust command is a program of its own, so the copy is the command itself.
//! - [`install_cli`], [`remove_cli`] and [`cli_status`]: Windows adds `<data dir>\bin` to the user PATH
//!   (`HKCU\Environment\Path`, read and written raw with its type kept and `%VAR%` entries unexpanded, then
//!   `WM_SETTINGCHANGE`); macOS links `/usr/local/bin/turbodl` behind the administrator prompt; Linux links
//!   `~/.local/bin/turbodl`. Everything outside this process goes through [`CliSystem`], so tests use a fake.
//!
//! Until cutover (map D3) [`INSTALL_CLI_COMMAND`] is false: the preview never copies the command or touches the
//! PATH, and Settings says the command comes after the switch from the Electron app ([`unsupported_note`]). The
//! command ships in the preview's archive and runs from its folder.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use turbodl_core::launch::Platform;

/// Off until cutover: a `turbodl` on the PATH would shadow the Electron app's command (and PyPI's unrelated
/// `turbodl`). `main` copies the command and Settings installs it only when this is on.
pub const INSTALL_CLI_COMMAND: bool = false; // until cutover

/// The command's file name, in the app's folder and in `<data dir>/bin`.
pub const COMMAND_FILE: &str = if cfg!(windows) {
    "turbodl.exe"
} else {
    "turbodl"
};

const LINK: &str = "/usr/local/bin/turbodl";
const UNAVAILABLE: &str = "Available in the installed app.";
const GATED: &str = "Available after the switch from the Electron app.";
const UNREADABLE: &str = "Couldn't read your PATH; nothing was changed.";
const NOT_OURS: &str = "~/.local/bin/turbodl belongs to another program.";
const TIMED_OUT: &str = "Timed out.";

/// How long a command may run (TS `TIMEOUT_MS`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// osascript waits for a person typing a password.
pub const ADMIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// What Settings says when the command can't be installed from this app: after the switch while
/// [`INSTALL_CLI_COMMAND`] is off, else "Available in the installed app." (debug builds and test runs).
pub fn unsupported_note() -> &'static str {
    if INSTALL_CLI_COMMAND {
        UNAVAILABLE
    } else {
        GATED
    }
}

/// Where [`write_cli_command`] put the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCommand {
    pub bin_dir: PathBuf,
    pub command: PathBuf,
}

/// TS `writeCliLauncher`: `<user_data_dir>/bin/turbodl(.exe)`, a copy of `source`, written only when its bytes
/// differ. Windows: a copy refused while an old one is there (a running `turbodl.exe` keeps its file locked: what
/// Node reads as `EBUSY`/`EPERM`) keeps the old one. macOS and Linux: the copy goes to a temp file in the folder,
/// made executable, then renamed over the command, which works while the old one runs (writing into a running
/// program fails with `ETXTBSY`).
pub fn write_cli_command(source: &Path, user_data_dir: &Path) -> io::Result<CliCommand> {
    let bin_dir = user_data_dir.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let command = bin_dir.join(COMMAND_FILE);
    let wanted = std::fs::read(source)?;
    let current = std::fs::read(&command).ok();
    if current.as_deref() != Some(wanted.as_slice()) {
        replace_command(source, &command)?;
    }
    Ok(CliCommand { bin_dir, command })
}

#[cfg(windows)]
fn replace_command(source: &Path, command: &Path) -> io::Result<()> {
    match std::fs::copy(source, command) {
        Ok(_) => Ok(()),
        Err(err) => {
            let held = err
                .raw_os_error()
                .is_some_and(|code| turbodl_core::api::file::held_code(code, true));
            if held && command.exists() {
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(unix)]
fn replace_command(source: &Path, command: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = command.with_file_name(format!(".{COMMAND_FILE}.{}.tmp", std::process::id()));
    let written = std::fs::copy(source, &temp)
        .and_then(|_| std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|()| std::fs::rename(&temp, command));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// The type of the user PATH value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegKind {
    /// `REG_SZ`.
    Sz,
    /// `REG_EXPAND_SZ`.
    ExpandSz,
}

const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;

/// The user PATH as the registry holds it: unexpanded, with its type (TS `UserPath`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPath {
    pub kind: RegKind,
    pub value: String,
}

/// The registry's raw value (its type and bytes) as a PATH; `None` when it isn't a readable string (another type,
/// an odd byte count, invalid UTF-16): such a value is never rewritten. Trailing NULs end the text.
pub fn decode_user_path(vtype: u32, bytes: &[u8]) -> Option<UserPath> {
    let kind = match vtype {
        REG_SZ => RegKind::Sz,
        REG_EXPAND_SZ => RegKind::ExpandSz,
        _ => return None,
    };
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let mut units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    let value = String::from_utf16(&units).ok()?;
    Some(UserPath { kind, value })
}

/// A PATH as the registry's raw value: its type and UTF-16LE bytes with the closing NUL.
pub fn encode_user_path(path: &UserPath) -> (u32, Vec<u8>) {
    let vtype = match path.kind {
        RegKind::Sz => REG_SZ,
        RegKind::ExpandSz => REG_EXPAND_SZ,
    };
    let bytes = path
        .value
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    (vtype, bytes)
}

/// Why a system command failed (TS: the error of `run`, with its stderr and `timedOut`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    TimedOut,
    Failed { stderr: String, message: String },
}

impl From<io::Error> for CliError {
    fn from(err: io::Error) -> Self {
        CliError::Failed {
            stderr: String::new(),
            message: err.to_string(),
        }
    }
}

/// Everything the PATH install touches outside this process (TS `CliInstallDeps`' functions), so tests can fake it.
pub trait CliSystem: Send + Sync {
    /// Windows: the user PATH, unexpanded, with its type; `Ok(None)` when there is no value; `Err` when it can't be
    /// read (never treated as empty).
    fn read_user_path(&self) -> Result<Option<UserPath>, String>;
    /// Windows: writes the user PATH with this type.
    fn write_user_path(&self, path: &UserPath) -> Result<(), CliError>;
    /// Windows: tells running programs the environment changed.
    fn broadcast(&self) -> Result<(), String>;
    /// macOS: a shell command behind the administrator prompt.
    fn run_admin(&self, command: &str) -> Result<(), CliError>;
    /// readlink; `None` when not a link.
    fn link_target(&self, file: &str) -> Option<String>;
    /// Whether anything (file, link, folder) is at this path.
    fn exists(&self, file: &str) -> bool;
    /// Linux: makes `file` a symbolic link to `target`, creating its folder.
    fn symlink(&self, target: &str, file: &str) -> io::Result<()>;
    /// Linux: removes `file`.
    fn unlink(&self, file: &str) -> io::Result<()>;
}

/// What the install works with (TS `CliInstallDeps`' values plus the system).
#[derive(Clone)]
pub struct CliDeps {
    pub platform: Platform,
    /// The data folder, spelled for `platform` (`\` on Windows).
    pub user_data_dir: String,
    /// TS `app.isPackaged`: an installed app (and not a test run).
    pub supported: bool,
    /// Linux: `~/.local/bin` lives here.
    pub home_dir: String,
    /// Linux: the PATH this app was started with.
    pub path_env: String,
    pub system: Arc<dyn CliSystem>,
}

/// TS `CliStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliStatus {
    pub supported: bool,
    pub installed: bool,
    /// TS `where`: the PATH folder (Windows) or the link.
    pub location: String,
    /// Linux: whether `~/.local/bin` is on the PATH.
    pub on_path: Option<bool>,
}

/// `<data dir>` + `bin`, with the platform's separator.
fn bin_dir_of(d: &CliDeps) -> String {
    let sep = if d.platform == Platform::Windows {
        '\\'
    } else {
        '/'
    };
    let base = d
        .user_data_dir
        .trim_end_matches(|c| c == sep || (sep == '\\' && c == '/'));
    format!("{base}{sep}bin")
}

/// macOS and Linux: the command the link points at.
fn our_command(d: &CliDeps) -> String {
    format!("{}/turbodl", bin_dir_of(d))
}

fn linux_bin(d: &CliDeps) -> String {
    format!("{}/.local/bin", d.home_dir.trim_end_matches('/'))
}

fn linux_link(d: &CliDeps) -> String {
    format!("{}/turbodl", linux_bin(d))
}

fn on_linux_path(d: &CliDeps) -> bool {
    let bin = linux_bin(d);
    d.path_env
        .split(':')
        .any(|e| e.trim_end_matches('/') == bin)
}

/// TS `shQuote`.
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn same_entry(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

fn entries(value: &str) -> impl Iterator<Item = &str> {
    value.split(';').filter(|e| !e.trim().is_empty())
}

fn has_entry(value: &str, entry: &str) -> bool {
    entries(value).any(|e| same_entry(e, entry))
}

/// The PATH with `entry` appended once (compared ignoring case and a trailing backslash).
pub fn with_entry(value: &str, entry: &str) -> String {
    if has_entry(value, entry) {
        return value.to_string();
    }
    entries(value)
        .chain(std::iter::once(entry))
        .collect::<Vec<_>>()
        .join(";")
}

/// The PATH without `entry` (any spelling of it).
pub fn without_entry(value: &str, entry: &str) -> String {
    entries(value)
        .filter(|e| !same_entry(e, entry))
        .collect::<Vec<_>>()
        .join(";")
}

/// JS `text.slice(0, n)` in UTF-16 units (a pair is never split).
fn cut_utf16(text: &str, n: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= n
        })
        .collect()
}

/// The first line that isn't blank, as it is.
fn first_line(text: &str) -> Option<&str> {
    text.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .find(|l| !l.trim().is_empty())
}

/// TS `failure`: what a failed command means for the person.
fn failure(err: CliError, platform: Platform) -> String {
    let (stderr, message) = match err {
        CliError::TimedOut if platform != Platform::Other => return TIMED_OUT.to_string(),
        CliError::TimedOut => (String::new(), TIMED_OUT.to_string()),
        CliError::Failed { stderr, message } => (stderr, message),
    };
    match platform {
        Platform::Other => {
            let line = message.split('\n').next().unwrap_or("");
            cut_utf16(line.strip_suffix('\r').unwrap_or(line), 200)
        }
        Platform::MacOs => {
            let all = format!("{stderr}{message}").to_lowercase();
            if all.contains("-128") || all.contains("user cancel") {
                return "Cancelled.".to_string();
            }
            first_line(&stderr).map_or_else(|| format!("Couldn't change {LINK}."), str::to_string)
        }
        Platform::Windows => first_line(&stderr).map_or_else(
            || "Couldn't change your PATH.".to_string(),
            |l| cut_utf16(l, 200),
        ),
    }
}

/// The user PATH; `None` inside when there is no value; `Err` when it could not be read.
fn read_path(d: &CliDeps) -> Result<Option<UserPath>, ()> {
    d.system.read_user_path().map_err(drop)
}

/// TS `editPath`: rewrites the user PATH with `edit` and tells running programs; nothing is written when `edit`
/// changes nothing, `only` says no, or the read failed.
fn edit_path(
    d: &CliDeps,
    edit: fn(&str, &str) -> String,
    only: Option<fn(&str, &str) -> bool>,
) -> Result<Result<(), String>, CliError> {
    let Ok(found) = read_path(d) else {
        return Ok(Err(UNREADABLE.to_string()));
    };
    let before = found.as_ref().map_or("", |p| p.value.as_str());
    let bin_dir = bin_dir_of(d);
    if only.is_some_and(|only| !only(before, &bin_dir)) {
        return Ok(Ok(()));
    }
    let after = edit(before, &bin_dir);
    if after == before {
        return Ok(Ok(()));
    }
    let kind = found.as_ref().map_or(RegKind::ExpandSz, |p| p.kind);
    d.system.write_user_path(&UserPath { kind, value: after })?;
    if let Err(err) = d.system.broadcast() {
        // the PATH did change; running programs just pick it up later
        eprintln!("Couldn't tell running programs about the PATH change: {err}");
    }
    Ok(Ok(()))
}

/// TS `cliStatus`: whether `turbodl` is on the PATH (Windows) or linked (macOS, Linux).
pub fn cli_status(d: &CliDeps) -> CliStatus {
    if !d.supported {
        return CliStatus::default();
    }
    match d.platform {
        Platform::Windows => {
            let bin_dir = bin_dir_of(d);
            let installed = matches!(read_path(d), Ok(Some(p)) if has_entry(&p.value, &bin_dir));
            CliStatus {
                supported: true,
                installed,
                location: bin_dir,
                on_path: None,
            }
        }
        Platform::Other => {
            let link = linux_link(d);
            CliStatus {
                supported: true,
                installed: d.system.link_target(&link) == Some(our_command(d)),
                location: link,
                on_path: Some(on_linux_path(d)),
            }
        }
        Platform::MacOs => CliStatus {
            supported: true,
            installed: d.system.link_target(LINK) == Some(our_command(d)),
            location: LINK.to_string(),
            on_path: None,
        },
    }
}

/// TS `installCli`: puts the command's folder on the user PATH (Windows) or links it (macOS, Linux).
pub fn install_cli(d: &CliDeps) -> Result<(), String> {
    if !d.supported {
        return Err(UNAVAILABLE.to_string());
    }
    let ours = our_command(d);
    let done = match d.platform {
        Platform::Windows => edit_path(d, with_entry, None),
        Platform::Other => {
            let link = linux_link(d);
            let current = d.system.link_target(&link);
            if current.as_deref() == Some(ours.as_str()) {
                Ok(Ok(()))
            } else if current.is_some() || d.system.exists(&link) {
                Ok(Err(NOT_OURS.to_string()))
            } else {
                d.system
                    .symlink(&ours, &link)
                    .map(Ok)
                    .map_err(CliError::from)
            }
        }
        Platform::MacOs => {
            let existing = d.system.link_target(LINK);
            if existing.as_deref() != Some(ours.as_str())
                && (existing.is_some() || d.system.exists(LINK))
            {
                Ok(Err(format!("{LINK} belongs to another program.")))
            } else {
                d.system
                    .run_admin(&format!(
                        "mkdir -p /usr/local/bin && ln -sf {} {LINK}",
                        sh_quote(&ours)
                    ))
                    .map(Ok)
            }
        }
    };
    done.unwrap_or_else(|err| Err(failure(err, d.platform)))
}

/// TS `removeCli`: takes our PATH entry (Windows) or our link (macOS, Linux) away again.
pub fn remove_cli(d: &CliDeps) -> Result<(), String> {
    if !d.supported {
        return Err(UNAVAILABLE.to_string());
    }
    let ours = our_command(d);
    let done = match d.platform {
        Platform::Windows => edit_path(d, without_entry, Some(has_entry)),
        Platform::Other => {
            let link = linux_link(d);
            match d.system.link_target(&link) {
                None => Ok(Ok(())),
                Some(target) if target != ours => Ok(Err(NOT_OURS.to_string())),
                Some(_) => d.system.unlink(&link).map(Ok).map_err(CliError::from),
            }
        }
        Platform::MacOs => match d.system.link_target(LINK) {
            None => Ok(Ok(())),
            Some(target) if target != ours => {
                Ok(Err(format!("{LINK} belongs to another program.")))
            }
            Some(_) => d.system.run_admin(&format!("rm -f {LINK}")).map(Ok),
        },
    };
    done.unwrap_or_else(|err| Err(failure(err, d.platform)))
}

/// TS `run`: runs a program without a window and answers its stdout; a failure carries its real stderr, and one
/// still running after `timeout` is killed ([`CliError::TimedOut`]).
pub fn run(file: &Path, args: &[&str], timeout: Duration) -> Result<String, CliError> {
    let mut command = Command::new(file);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let read = |pipe: Option<Box<dyn io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            // the readers end with the pipes; a grandchild holding one must not hold this caller
            return Err(CliError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if status.success() {
        Ok(stdout)
    } else {
        Err(CliError::Failed {
            message: format!("Command failed: {} {}", file.display(), args.join(" ")),
            stderr,
        })
    }
}

/// The real registry, `WM_SETTINGCHANGE`, osascript and file system (TS `realCliDeps`). Only [`SystemCli::deps`]
/// makes one, and its deps say "not supported" while [`INSTALL_CLI_COMMAND`] is off: nothing reaches the system
/// before cutover, whoever builds them.
pub struct SystemCli(());

impl SystemCli {
    /// The deps for this machine: the data folder, `$HOME`, `$PATH`; supported when `supported` says so (an
    /// installed app) and [`INSTALL_CLI_COMMAND`] is on.
    pub fn deps(user_data_dir: &Path, supported: bool) -> CliDeps {
        CliDeps {
            platform: Platform::current(),
            user_data_dir: user_data_dir.to_string_lossy().into_owned(),
            supported: supported && INSTALL_CLI_COMMAND,
            home_dir: dirs::home_dir()
                .map(|home| home.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path_env: std::env::var("PATH").unwrap_or_default(),
            system: Arc::new(SystemCli(())),
        }
    }
}

#[cfg(windows)]
fn environment_key(flags: u32) -> io::Result<winreg::RegKey> {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey_with_flags("Environment", flags)
}

impl CliSystem for SystemCli {
    #[cfg(windows)]
    fn read_user_path(&self) -> Result<Option<UserPath>, String> {
        let key = environment_key(winreg::enums::KEY_READ).map_err(|err| err.to_string())?;
        match key.get_raw_value("Path") {
            Ok(value) => decode_user_path(value.vtype as u32, &value.bytes)
                .map(Some)
                .ok_or_else(|| "not a text value".to_string()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    #[cfg(not(windows))]
    fn read_user_path(&self) -> Result<Option<UserPath>, String> {
        Err("Windows only".to_string())
    }

    #[cfg(windows)]
    fn write_user_path(&self, path: &UserPath) -> Result<(), CliError> {
        use winreg::enums::RegType;
        let (_, bytes) = encode_user_path(path);
        let vtype = match path.kind {
            RegKind::Sz => RegType::REG_SZ,
            RegKind::ExpandSz => RegType::REG_EXPAND_SZ,
        };
        let failed = |err: io::Error| CliError::Failed {
            stderr: err.to_string(),
            message: err.to_string(),
        };
        let key = environment_key(winreg::enums::KEY_SET_VALUE).map_err(failed)?;
        key.set_raw_value(
            "Path",
            &winreg::RegValue {
                bytes: bytes.into(),
                vtype,
            },
        )
        .map_err(failed)
    }

    #[cfg(not(windows))]
    fn write_user_path(&self, _path: &UserPath) -> Result<(), CliError> {
        Err(io::Error::from(io::ErrorKind::Unsupported).into())
    }

    #[cfg(windows)]
    fn broadcast(&self) -> Result<(), String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        };
        let area: Vec<u16> = "Environment\0".encode_utf16().collect();
        let mut result = 0usize;
        // SAFETY: `area` is a NUL-terminated UTF-16 string that outlives the call; `result` is a valid out pointer.
        let sent = unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                area.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                5000,
                &mut result,
            )
        };
        if sent == 0 {
            Err(io::Error::last_os_error().to_string())
        } else {
            Ok(())
        }
    }

    #[cfg(not(windows))]
    fn broadcast(&self) -> Result<(), String> {
        Ok(())
    }

    fn run_admin(&self, command: &str) -> Result<(), CliError> {
        let quoted = command.replace('\\', r"\\").replace('"', "\\\"");
        let script = format!("do shell script \"{quoted}\" with administrator privileges");
        run(Path::new("osascript"), &["-e", &script], ADMIN_TIMEOUT).map(drop)
    }

    fn link_target(&self, file: &str) -> Option<String> {
        std::fs::read_link(file)
            .ok()
            .map(|target| target.to_string_lossy().into_owned())
    }

    fn exists(&self, file: &str) -> bool {
        std::fs::symlink_metadata(file).is_ok()
    }

    #[cfg(unix)]
    fn symlink(&self, target: &str, file: &str) -> io::Result<()> {
        if let Some(parent) = Path::new(file).parent() {
            std::fs::create_dir_all(parent)?;
        }
        // installing again over our own link: symlink won't overwrite
        match std::fs::remove_file(file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        std::os::unix::fs::symlink(target, file)
    }

    #[cfg(not(unix))]
    fn symlink(&self, _target: &str, _file: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn unlink(&self, file: &str) -> io::Result<()> {
        std::fs::remove_file(file)
    }
}
