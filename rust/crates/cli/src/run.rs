//! One `turbodl` command line, run (TS `cli/main.ts` `run`): what the process hands it, and the exit code it ends
//! with. It never panics on the app's answers and never exits the process itself.

use std::io::Write;
use std::path::PathBuf;

use crate::args::{Command, help, parse_args};
use crate::exit::EXIT;
use crate::output::{Output, OutputOptions};

/// What the command needs from the process it runs in.
pub struct Cli {
    pub argv: Vec<String>,
    /// The folder relative paths are read against.
    pub cwd: PathBuf,
    pub stdout: Box<dyn Write + Send>,
    pub stderr: Box<dyn Write + Send>,
    /// stderr is a terminal.
    pub tty: bool,
    /// The terminal's width, when it says.
    pub columns: Option<usize>,
    /// Printed by `--version`.
    pub version: String,
}

/// The postponed Telegram bot's answer to every `telegram` command (D6).
pub const NO_TELEGRAM: &str = "This TurboDL has no Telegram bot yet.";
const NOT_YET: &str = "This command isn't in this build yet.";

/// Runs one command line and gives its exit code.
pub async fn run(io: Cli) -> i32 {
    let cmd = parse_args(&io.argv, &io.cwd);
    let json = match &cmd {
        Ok(cmd) => cmd.json(),
        // a usage mistake is told as JSON too when the line asked for JSON
        Err(_) => io.argv.iter().any(|a| a == "--json"),
    };
    let out = Output::new(
        OutputOptions {
            json,
            tty: io.tty,
            columns: io.columns,
        },
        io.stdout,
        io.stderr,
    );
    let code = match cmd {
        Err(message) => {
            out.error(&message);
            out.write_stderr("Run turbodl --help.\n");
            EXIT.usage
        }
        Ok(Command::Help) => {
            out.write_stdout(&help());
            EXIT.ok
        }
        Ok(Command::Version) => {
            out.write_stdout(&format!("turbodl {}\n", io.version));
            EXIT.ok
        }
        Ok(Command::Telegram { .. }) => {
            out.error(NO_TELEGRAM);
            EXIT.failed
        }
        Ok(_) => {
            out.error(NOT_YET);
            EXIT.failed
        }
    };
    out.close();
    code
}
