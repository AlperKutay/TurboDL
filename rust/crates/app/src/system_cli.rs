//! The real registry, `WM_SETTINGCHANGE`, osascript and file system behind Settings' command line install (TS
//! `realCliDeps`). Only the binary declares this module, as only it builds the real power runner: tests (and the
//! library they link) can't make deps that reach the real PATH, and `main` makes them only for an installed app.

use std::io;
use std::path::Path;
use std::sync::Arc;

use turbodl_app::cli_install::{ADMIN_TIMEOUT, CliDeps, CliError, CliSystem, UserPath, run};
#[cfg(windows)]
use turbodl_app::cli_install::{RegKind, decode_user_path, encode_user_path};

struct SystemCli;

/// This machine's deps with the real system ([`CliDeps::of_this_machine`]).
pub fn deps(user_data_dir: &Path) -> CliDeps {
    CliDeps::of_this_machine(user_data_dir, Arc::new(SystemCli))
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
