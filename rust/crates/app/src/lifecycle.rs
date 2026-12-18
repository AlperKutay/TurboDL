//! How `turbodl-app` starts and ends outside its window: its arguments ([`parse_args`]) and the signals that end
//! the process ([`Termination`]).
//!
//! A click on a toast of a closed app starts it with `-Embedding` (Windows COM activation), maybe with the toast's
//! own `turbodl-show:<file>` argument: TS took both as a start in the background (`isBackgroundLaunch`), and so does
//! this, so such a start never shows an error box (D7; revealing the file is not ported yet).
//!
//! SIGTERM (`systemctl stop`, a log-out) and SIGHUP (a closed terminal) on Unix, and a closed console or Ctrl+Break
//! on Windows (a console run: the installed app has no console) end the app on its quit path (D8), as the tray's Quit
//! does: `main` asks the core to quit when one arrives. Not covered: a Windows log-off or shutdown. Windows sends
//! those console events only to processes that load no user32 (this one always does), and a window gets them as
//! `WM_QUERYENDSESSION`/`WM_ENDSESSION`, which winit doesn't pass on; until then such a quit is not graceful.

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
    #[cfg(unix)]
    hup: tokio::signal::unix::Signal,
    #[cfg(windows)]
    close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    brk: tokio::signal::windows::CtrlBreak,
}

impl Termination {
    /// Takes over SIGTERM and SIGHUP (Unix), or the console's close and Ctrl+Break events (Windows). Must run
    /// inside a tokio runtime.
    pub fn listen() -> io::Result<Termination> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Termination {
                term: signal(SignalKind::terminate())?,
                hup: signal(SignalKind::hangup())?,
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
            tokio::select! {
                _ = self.term.recv() => {}
                _ = self.hup.recv() => {}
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
