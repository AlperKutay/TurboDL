//! The system's side of taking over an Electron TurboDL's data folder (`migrate::ElectronSystem`): the real process
//! lock and the real login items. Only this binary can build it, and `main` passes it to the installed app only.

use std::io;
use std::path::Path;

use turbodl_app::migrate::{ElectronSystem, electron};

/// `HKCU\<key>`: whether each Run value is on or off, as Task Manager's Startup page keeps it.
#[cfg(windows)]
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

pub struct SystemElectron;

impl ElectronSystem for SystemElectron {
    #[cfg(windows)]
    fn holds(&self, data_dir: &Path) -> bool {
        electron::lockfile_held(data_dir)
    }

    #[cfg(unix)]
    fn holds(&self, data_dir: &Path) -> bool {
        electron::host_name()
            .is_some_and(|host| electron::singleton_lock_held(data_dir, &host, electron::pid_alive))
    }

    /// Windows: the Run value that starts Electron's exe, by its data. macOS: the Electron app's login item can't be
    /// told apart yet (owner check), so it stays; Linux: its `turbodl.desktop` is the one the start rewrites.
    fn remove_login_items(&self) -> io::Result<Vec<String>> {
        #[cfg(windows)]
        {
            let exe = std::env::current_exe()?;
            let Some(own_dir) = exe.parent() else {
                return Ok(Vec::new());
            };
            electron::remove_electron_run_values(
                turbodl_app::autostart::RUN_KEY,
                STARTUP_APPROVED_KEY,
                own_dir,
            )
        }
        #[cfg(not(windows))]
        Ok(Vec::new())
    }
}
