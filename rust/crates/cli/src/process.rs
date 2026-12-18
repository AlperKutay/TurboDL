//! The real process around [`run`] (TS `cli/index.ts`): its arguments, folder, streams, terminal and Ctrl+C, the
//! bot token read from stdin ([`crate::secret`]), the app's data folder (`user_data_dir`, the app's own rule: the preview's `TurboDL-rust` until the switch from the
//! Electron app), and the app started detached as the native host starts it; on a single-threaded runtime. The
//! `turbodl` binary is only a call to [`main`].
//!
//! Not ported: the TS skipped an AppImage launcher's `--no-sandbox` first argument; this command is its own program,
//! started by no AppImage launcher.

use std::io::IsTerminal;
use std::sync::Arc;

use futures_util::FutureExt;
use turbodl_core::launch::{Spawner, SystemSpawner, launch_env, system_env};
use turbodl_core::user_data::user_data_dir;

use crate::exit::EXIT;
use crate::run::{Cli, run};
use crate::seams::{Interrupts, ReadSecret, SystemClock};
use crate::secret::{SecretError, give_back_terminal, read_stdin_secret};

/// The app's version, which `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Runs this process's command line and returns its exit code.
pub fn main() -> i32 {
    // the app this may start must not hold the shell's pipes (Windows)
    #[cfg(windows)]
    turbodl_core::launch::keep_std_handles();
    // an argument that isn't Unicode is read with U+FFFD in place of what can't be read
    let argv = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let stderr = std::io::stderr();
    let tty = stderr.is_terminal();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("turbodl: {err}");
            return 1;
        }
    };
    let interrupts = Interrupts::default();
    // Ctrl+C goes to whoever follows something; with nobody (still looking for the app, or a command that only
    // asks) the command stops at once. One listener for the whole run, so no press falls between two.
    runtime.spawn({
        let interrupts = interrupts.clone();
        async move {
            let Ok(mut presses) = CtrlC::listen() else {
                return;
            };
            while presses.next().await {
                if !interrupts.press() {
                    std::process::exit(EXIT.interrupted);
                }
            }
        }
    });
    // the terminal is read on a thread of its own: it blocks until a line is typed (or stdin ends)
    let read_secret: Arc<ReadSecret> = Arc::new(|prompt: &str| {
        let prompt = prompt.to_string();
        async move {
            tokio::task::spawn_blocking(move || read_stdin_secret(&prompt))
                .await
                .unwrap_or_else(|err| Err(SecretError::Failed(err.to_string())))
        }
        .boxed()
    });
    let code = runtime.block_on(run(Cli {
        argv,
        cwd,
        stdout: Box::new(std::io::stdout()),
        stderr: Box::new(stderr),
        tty,
        columns: if tty { stderr_columns() } else { None },
        version: VERSION.to_string(),
        user_data: user_data_dir(),
        spawn: Box::new(|launch| SystemSpawner.spawn(launch, &launch_env(&system_env()))),
        clock: Arc::new(SystemClock::new()),
        interrupts,
        read_file: Box::new(|file| {
            std::fs::read(file).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        }),
        read_secret: Some(read_secret),
    }));
    // a stdin read a Ctrl+C gave up on may still block its thread: the command is over, so it isn't waited for; the
    // terminal it may have taken raw is given back first
    give_back_terminal();
    runtime.shutdown_background();
    code
}

/// Ctrl+C presses, from one listener kept for the whole run.
struct CtrlC {
    #[cfg(windows)]
    inner: tokio::signal::windows::CtrlC,
    #[cfg(unix)]
    inner: tokio::signal::unix::Signal,
}

impl CtrlC {
    fn listen() -> std::io::Result<Self> {
        #[cfg(windows)]
        let inner = tokio::signal::windows::ctrl_c()?;
        #[cfg(unix)]
        let inner = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        Ok(Self { inner })
    }

    /// The next press; false once no more can come.
    async fn next(&mut self) -> bool {
        self.inner.recv().await.is_some()
    }
}

/// The width of the terminal stderr writes to, when it says.
#[cfg(windows)]
fn stderr_columns() -> Option<usize> {
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_ERROR_HANDLE,
    };
    // SAFETY: a handle of this process's own, and a buffer the call fills in
    unsafe {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(GetStdHandle(STD_ERROR_HANDLE), &mut info) == 0 {
            return None;
        }
        let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
        usize::try_from(width).ok().filter(|w| *w > 0)
    }
}

/// The width of the terminal stderr writes to, when it says.
#[cfg(unix)]
fn stderr_columns() -> Option<usize> {
    // SAFETY: TIOCGWINSZ fills in the winsize it is handed, or fails
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut size) != 0 {
            return None;
        }
        Some(usize::from(size.ws_col)).filter(|w| *w > 0)
    }
}

#[cfg(not(any(windows, unix)))]
fn stderr_columns() -> Option<usize> {
    None
}
