//! How `turbodl-app` starts and ends outside its window: its arguments ([`parse_args`]) and the signals that end
//! the process ([`Termination`]).
//!
//! A click on a toast of a closed app starts it with `-Embedding` (Windows COM activation), maybe with the toast's
//! own `turbodl-show:<file>` argument: TS took both as a start in the background (`isBackgroundLaunch`), and so does
//! this, so such a start never shows an error box (D7; revealing the file is not ported yet).
//!
//! SIGTERM (`systemctl stop`, a log-out) and SIGHUP (a closed terminal) on Unix end the app on its quit path (D8), as
//! the tray's Quit does: `main` asks the core to quit when one arrives. A run started with SIGHUP ignored (`nohup`)
//! keeps ignoring it.
//!
//! On Windows only a closed console or Ctrl+Break does, and only debug builds have a console: release builds are
//! GUI-subsystem programs, so the installed app (headless or not) never gets either. Windows gives about 5 s after a
//! console close before it ends the process, and a quit can take longer (the Telegram bot, commands and a settings
//! change each get a few seconds before `state.json` is written), so a slow quit after a console close can lose that
//! write. A Windows log-off or shutdown is not handled in any build (as in the Electron app, whose `before-quit` it
//! doesn't fire): Windows sends those console events only to processes that load no user32 (this one always does),
//! and a window gets them as `WM_QUERYENDSESSION`/`WM_ENDSESSION`, which winit doesn't pass on.

use std::io;

/// What `turbodl-app` was started with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    pub port: Option<u16>,
    pub hidden: bool,
    pub headless: bool,
}

/// What Windows adds when a toast's click starts the app (COM activation).
pub const EMBEDDING: &str = "-Embedding";
/// A toast's activation argument (TS `SHOW`): `turbodl-show:` and the file, URL-encoded.
pub const SHOW_PREFIX: &str = "turbodl-show:";

/// Whether this run is the installed app: a release build (`debug` false) that is not a test run (`TURBODL_USER_DATA`
/// naming a folder of its own). Only the installed app registers the native host, copies the command and lets
/// Settings put it on the PATH, writes the login item, runs the real power commands and takes the Electron app's
/// first-start defaults (TS: packaged, without `TURBODL_USER_DATA`); `main` asks nothing else.
pub fn installed_run(debug: bool, test_run: bool) -> bool {
    !debug && !test_run
}

/// The arguments, or what is wrong with them.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" => {
                let value = it.next().ok_or("--port needs a number")?;
                parsed.port = Some(value.parse().map_err(|_| format!("bad port: {value}"))?);
            }
            "--hidden" => parsed.hidden = true,
            "--headless" => parsed.headless = true,
            // a toast's activation: a start in the background
            EMBEDDING => parsed.hidden = true,
            show if show.starts_with(SHOW_PREFIX) => parsed.hidden = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(parsed)
}

/// Listens for the signals that end the process. Made with [`Termination::listen`] inside a tokio runtime, before
/// the app says it listens, so a signal sent from then on is never the default (a kill).
pub struct Termination {
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
    /// `None` when SIGHUP was ignored at start ([`hangup_ignored`]).
    #[cfg(unix)]
    hup: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    brk: tokio::signal::windows::CtrlBreak,
}

impl Termination {
    /// Takes over SIGTERM and SIGHUP (Unix; SIGHUP not when it was ignored at start), or the console's close and
    /// Ctrl+Break events (Windows). Must run inside a tokio runtime.
    pub fn listen() -> io::Result<Termination> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            // read before anything takes SIGHUP over
            let hup = if hangup_ignored() {
                None
            } else {
                Some(signal(SignalKind::hangup())?)
            };
            Ok(Termination {
                term: signal(SignalKind::terminate())?,
                hup,
            })
        }
        #[cfg(windows)]
        {
            use tokio::signal::windows;
            Ok(Termination {
                close: windows::ctrl_close()?,
                brk: windows::ctrl_break()?,
            })
        }
    }

    /// Completes when one of the signals arrives (one that came since [`Termination::listen`] counts).
    pub async fn recv(&mut self) {
        #[cfg(unix)]
        {
            let (term, hup) = (&mut self.term, &mut self.hup);
            let hangup = async {
                match hup {
                    Some(hup) => {
                        hup.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = term.recv() => {}
                () = hangup => {}
            }
        }
        #[cfg(windows)]
        {
            tokio::select! {
                _ = self.close.recv() => {}
                _ = self.brk.recv() => {}
            }
        }
    }
}

/// Whether SIGHUP is ignored now (as `nohup` starts a program): such a run is meant to outlive its terminal.
#[cfg(unix)]
pub fn hangup_ignored() -> bool {
    // SAFETY: with a null new action, sigaction only writes the current one into `old`, a valid zeroed struct.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut old) == 0
            && old.sa_sigaction == libc::SIG_IGN
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::hangup_ignored;

    /// Reads what the process inherited: ignored under `nohup`, not otherwise. Changes SIGHUP's disposition for a
    /// moment and puts it back (nothing in this test binary listens for SIGHUP).
    #[test]
    fn sees_an_ignored_hangup() {
        // SAFETY: plain sigaction calls with valid structs; the old disposition is restored before returning.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            let mut ignore: libc::sigaction = std::mem::zeroed();
            ignore.sa_sigaction = libc::SIG_IGN;
            assert_eq!(libc::sigaction(libc::SIGHUP, &ignore, &mut old), 0);
            let seen = hangup_ignored();
            let mut default: libc::sigaction = std::mem::zeroed();
            default.sa_sigaction = libc::SIG_DFL;
            assert_eq!(
                libc::sigaction(libc::SIGHUP, &default, std::ptr::null_mut()),
                0
            );
            let seen_default = hangup_ignored();
            assert_eq!(libc::sigaction(libc::SIGHUP, &old, std::ptr::null_mut()), 0);
            assert!(seen);
            assert!(!seen_default);
        }
    }
}
