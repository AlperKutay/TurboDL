//! The real process around [`run`] (TS `cli/index.ts`): its arguments, folder, streams and terminal, on a
//! single-threaded runtime. The `turbodl` binary is only a call to [`main`].

use std::io::IsTerminal;

use crate::run::{Cli, run};

/// The app's version, which `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Runs this process's command line and returns its exit code.
pub fn main() -> i32 {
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
    runtime.block_on(run(Cli {
        argv,
        cwd,
        stdout: Box::new(std::io::stdout()),
        stderr: Box::new(stderr),
        tty,
        columns: if tty { stderr_columns() } else { None },
        version: VERSION.to_string(),
    }))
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
