//! Taking over an Electron TurboDL's data folder on the first start (`AppCore::start` runs [`adopt`] right after
//! the data folder's lock, before anything reads the folder). The Rust app reads Electron's stores in place; what
//! changes is in `turbodl_core::migrate` (backup, sealed files aside, launchers, marker), plus what reaches outside
//! the folder, which goes through an [`ElectronSystem`]:
//!
//! 1. On every start: an Electron copy that holds the folder refuses the start ([`STILL_RUNNING`]): the two apps'
//!    locks don't see each other, and both would write `state.json` and `settings.json`.
//! 2. Only on a folder Electron used and not adopted yet: the backup, the sealed files moved aside, the launchers
//!    removed, Electron's login item removed, then the marker. A backup that fails stops the start before anything
//!    is written ([`Refusal::Backup`]). Any other step is logged when it fails (stderr and `crash.log`) and the marker
//!    waits for a start where all of them went through (each can run again).
//!
//! `main` passes the system's [`ElectronSystem`] only to the installed app; debug builds and test runs (and
//! `StartOptions::default`) adopt nothing.

use std::io;
use std::path::Path;

use turbodl_core::migrate::{self, Aside};

pub mod electron;

/// Why the start stops while an Electron copy holds the folder.
pub const STILL_RUNNING: &str =
    "The old TurboDL is still running. Quit it (tray → Quit), then start TurboDL again.";

/// What reaches outside the data folder (injected, so tests never look at real processes or the real login items).
pub trait ElectronSystem: Send + Sync {
    /// An Electron TurboDL runs on `data_dir` now (Chromium's process lock in it is held).
    fn holds(&self, data_dir: &Path) -> bool;

    /// Removes the Electron app's launch-at-login entry; the names removed, for the log. The app's own entry is
    /// written later in the same start (launch at login is refreshed at every start).
    fn remove_login_items(&self) -> io::Result<Vec<String>>;
}

/// Why the start can't go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// An Electron copy holds the folder.
    ElectronRunning,
    /// Electron's stores couldn't be kept in `electron-backup` (what failed): nothing was changed, and nothing may be
    /// written before they are.
    Backup(String),
}

/// The one note once the folder is taken over, by what has to be given again.
pub fn update_note(aside: Aside) -> Option<String> {
    let text = match (aside.session, aside.token) {
        (true, true) => {
            "TurboDL was updated. Sign in to Instagram once more and enter the Telegram bot token again."
        }
        (true, false) => "TurboDL was updated. Sign in to Instagram once more.",
        (false, true) => "TurboDL was updated. Enter the Telegram bot token again.",
        (false, false) => return None,
    };
    Some(text.to_string())
}

/// The steps above for `data_dir`, adopted by the app of `version` at `at` (epoch ms). The note to show when the
/// Instagram session or the bot token has to be given again.
pub fn adopt(
    data_dir: &Path,
    version: &str,
    system: &dyn ElectronSystem,
    at: i64,
) -> Result<Option<String>, Refusal> {
    if system.holds(data_dir) {
        return Err(Refusal::ElectronRunning);
    }
    if !migrate::electron_data(data_dir) {
        return Ok(None);
    }
    // first, and the start stops when it fails: the app writes its stores from here on
    if let Err(err) = migrate::back_up(data_dir) {
        log(
            data_dir,
            &format!(
                "Taking over the Electron app's data: keeping its files in electron-backup failed: {err}"
            ),
        );
        return Err(Refusal::Backup(err.to_string()));
    }
    let aside = migrate::move_secrets_aside(data_dir);
    let note = aside.as_ref().ok().and_then(|aside| update_note(*aside));
    let steps = [
        went(data_dir, "moving its sealed files aside", aside.map(|_| ())),
        went(
            data_dir,
            "removing its launchers",
            migrate::remove_launchers(data_dir),
        ),
        went(
            data_dir,
            "removing its login item",
            system.remove_login_items().map(|removed| {
                for name in removed {
                    log(
                        data_dir,
                        &format!("Removed the Electron app's login item {name}."),
                    );
                }
            }),
        ),
    ];
    if steps.iter().all(|went| *went) {
        went(
            data_dir,
            "writing the marker",
            migrate::write_marker(data_dir, version, at),
        );
    }
    if let Some(note) = &note {
        eprintln!("{note}");
    }
    Ok(note)
}

/// Whether a step went through; one that didn't is logged.
fn went(data_dir: &Path, what: &str, result: io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(err) => {
            log(
                data_dir,
                &format!("Taking over the Electron app's data: {what} failed: {err}"),
            );
            false
        }
    }
}

/// On stderr and in the crash log (the installed Windows app has no console).
fn log(data_dir: &Path, message: &str) {
    eprintln!("{message}");
    let _ = crate::crash::append_line(data_dir, message);
}
