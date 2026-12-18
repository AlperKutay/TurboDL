//! Taking over an Electron TurboDL's data folder on the first start (`AppCore::start` runs [`adopt`] right after
//! the data folder's lock, before anything reads the folder). The Rust app reads Electron's stores in place; what
//! changes is in `turbodl_core::migrate` (backup, sealed files aside, launchers, marker), plus what reaches outside
//! the folder, which goes through an [`ElectronSystem`]:
//!
//! 1. On every start: an Electron copy that holds the folder refuses the start ([`STILL_RUNNING`]): the two apps'
//!    locks don't see each other, and both would write `state.json` and `settings.json`.
//! 2. Only on a folder Electron used and not adopted yet: the backup, the sealed files moved aside, the launchers
//!    removed, Electron's login item removed, then the marker. Each step is logged when it fails and the marker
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

/// An Electron copy holds the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElectronRunning;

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
) -> Result<Option<String>, ElectronRunning> {
    if system.holds(data_dir) {
        return Err(ElectronRunning);
    }
    if !migrate::electron_data(data_dir) {
        return Ok(None);
    }
    let backed_up = went(
        "keeping its files in electron-backup",
        migrate::back_up(data_dir),
    );
    let aside = migrate::move_secrets_aside(data_dir);
    let note = aside.as_ref().ok().and_then(|aside| update_note(*aside));
    let steps = [
        backed_up,
        went("moving its sealed files aside", aside.map(|_| ())),
        went(
            "removing its launchers",
            migrate::remove_launchers(data_dir),
        ),
        went(
            "removing its login item",
            system.remove_login_items().map(|removed| {
                for name in removed {
                    eprintln!("Removed the Electron app's login item {name}.");
                }
            }),
        ),
    ];
    if steps.iter().all(|went| *went) {
        went(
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
fn went(what: &str, result: io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(err) => {
            eprintln!("Taking over the Electron app's data: {what} failed: {err}");
            false
        }
    }
}
