//! Reading a secret, the bot token (TS `cli/secret.ts`): on a terminal a prompt on stderr and a line typed without
//! echo (backspace edits it, Enter ends it, Ctrl+C aborts it); piped, all of stdin. The result is trimmed.
//!
//! The terminal is behind [`SecretInput`], so the reader is tested against a stand-in; [`SystemInput`] is this
//! process's stdin. In raw mode Ctrl+C arrives as a character (no signal), as with Node's `setRawMode`, and the mode
//! is given back however the read ends.

use std::io::{self, Write};

use turbodl_core::instagram::json::js_trim;

/// What the line editor made of some typed characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretStep {
    pub text: String,
    /// Enter (or Ctrl+D) ended the line.
    pub done: bool,
    /// Ctrl+C.
    pub abort: bool,
}

/// What the line editor does with typed characters (escape sequences are dropped); `done` ends the line, `abort` is
/// Ctrl+C.
pub fn edit_secret(text: &str, input: &str) -> SecretStep {
    let chars: Vec<char> = input.chars().collect();
    let mut out = text.to_string();
    let step = |text: String, done: bool, abort: bool| SecretStep { text, done, abort };
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\u{1b}' {
            // an arrow key, Delete and the like arrive as ESC [ ... letter (or ESC and one character): not part of
            // the secret
            if chars.get(i + 1) == Some(&'[') {
                i += 2;
                while i < chars.len() && !('@'..='~').contains(&chars[i]) {
                    i += 1;
                }
            } else {
                i += if chars.get(i + 1) == Some(&'O') { 2 } else { 1 };
            }
            i += 1;
            continue;
        }
        match ch {
            '\u{3}' => return step(out, false, true),
            '\r' | '\n' | '\u{4}' => return step(out, true, false),
            '\u{7f}' | '\u{8}' => {
                out.pop();
            }
            _ if ch >= ' ' => out.push(ch),
            _ => {}
        }
        i += 1;
    }
    step(out, false, false)
}

/// Where a secret is read from: a terminal or a pipe.
pub trait SecretInput {
    fn is_terminal(&self) -> bool;
    /// Raw mode on a terminal: no echo, no line editing, Ctrl+C as a character.
    fn set_raw(&mut self, raw: bool) -> io::Result<()>;
    /// What is there to read (on a terminal, as soon as a key is pressed); 0 at the end.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}

/// Why no secret was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// Ctrl+C while typing it.
    Interrupted,
    /// The terminal or the pipe failed.
    Failed(String),
}

impl From<io::Error> for SecretError {
    fn from(err: io::Error) -> Self {
        Self::Failed(err.to_string())
    }
}

/// UTF-8 text from bytes as they come: a character a read cut in two waits for its other part.
#[derive(Default)]
struct Utf8Chunks {
    pending: Vec<u8>,
}

impl Utf8Chunks {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut text = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(whole) => {
                    text.push_str(whole);
                    self.pending.clear();
                    return text;
                }
                Err(err) => {
                    let valid = err.valid_up_to();
                    text.push_str(std::str::from_utf8(&self.pending[..valid]).unwrap_or_default());
                    match err.error_len() {
                        // bytes that are no character at all
                        Some(bad) => {
                            text.push('\u{fffd}');
                            self.pending.drain(..valid + bad);
                        }
                        // the start of a character: its rest comes with the next read
                        None => {
                            self.pending.drain(..valid);
                            return text;
                        }
                    }
                }
            }
        }
    }

    /// What is left at the end: a cut character that never got its rest.
    fn finish(&mut self) -> String {
        let rest = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        rest
    }
}

/// Raw mode until dropped.
struct Raw<'a>(&'a mut dyn SecretInput);

impl Drop for Raw<'_> {
    fn drop(&mut self) {
        let _ = self.0.set_raw(false);
    }
}

/// Reads a secret: on a terminal it asks `prompt` on stderr and reads a line without echoing it, piped it reads
/// stdin to its end. Trimmed (JS `trim`).
pub fn read_secret(
    prompt: &str,
    input: &mut dyn SecretInput,
    stderr: &mut dyn Write,
) -> Result<String, SecretError> {
    let mut buf = [0u8; 1024];
    let mut chunks = Utf8Chunks::default();
    // a terminal that can't go raw (one that isn't a console) is read as a pipe, as Node reads one without
    // `setRawMode`
    if !input.is_terminal() || input.set_raw(true).is_err() {
        let mut text = String::new();
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                text.push_str(&chunks.finish());
                return Ok(js_trim(&text).to_string());
            }
            text.push_str(&chunks.push(&buf[..n]));
        }
    }
    let _ = stderr.write_all(prompt.as_bytes());
    let _ = stderr.flush();
    let typed = {
        // given back however the read ends
        let raw = Raw(input);
        let mut text = String::new();
        loop {
            let n = match raw.0.read(&mut buf) {
                Ok(n) => n,
                Err(err) => break Err(SecretError::from(err)),
            };
            if n == 0 {
                // the terminal is gone: what was typed is the line
                break Ok(text);
            }
            let step = edit_secret(&text, &chunks.push(&buf[..n]));
            text = step.text;
            if step.abort {
                break Err(SecretError::Interrupted);
            }
            if step.done {
                break Ok(text);
            }
        }
    };
    let _ = stderr.write_all(b"\n");
    let _ = stderr.flush();
    typed.map(|text| js_trim(&text).to_string())
}

/// This process's stdin.
pub struct SystemInput {
    #[cfg(windows)]
    saved: Option<u32>,
    #[cfg(unix)]
    saved: Option<libc::termios>,
}

impl SystemInput {
    pub fn new() -> Self {
        Self { saved: None }
    }
}

impl Default for SystemInput {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretInput for SystemInput {
    /// A console (Windows: one whose mode can be read; std's `IsTerminal` also says yes to an MSYS pty, which can't
    /// go raw and is read as a pipe, as Node does).
    #[cfg(windows)]
    fn is_terminal(&self) -> bool {
        use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE};
        let mut mode = 0;
        // SAFETY: this process's own input handle, and a mode the call fills in
        unsafe { GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut mode) != 0 }
    }

    #[cfg(not(windows))]
    fn is_terminal(&self) -> bool {
        std::io::IsTerminal::is_terminal(&io::stdin())
    }

    #[cfg(windows)]
    fn set_raw(&mut self, raw: bool) -> io::Result<()> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, GetConsoleMode,
            GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };
        // SAFETY: this process's own console input handle, and a mode the call fills in or is handed
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            if raw {
                let mut mode = 0;
                if GetConsoleMode(handle, &mut mode) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let plain =
                    mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT);
                if SetConsoleMode(handle, plain) == 0 {
                    return Err(io::Error::last_os_error());
                }
                self.saved = Some(mode);
            } else if let Some(mode) = self.saved.take()
                && SetConsoleMode(handle, mode) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn set_raw(&mut self, raw: bool) -> io::Result<()> {
        // SAFETY: stdin's own terminal settings, read into and set from a termios this owns
        unsafe {
            if raw {
                let mut saved: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // as Node's raw mode (libuv): no echo, no line editing, no signals, bytes as they are
                let mut plain = saved;
                plain.c_iflag &=
                    !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
                plain.c_cflag |= libc::CS8;
                plain.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
                plain.c_cc[libc::VMIN] = 1;
                plain.c_cc[libc::VTIME] = 0;
                if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &plain) != 0 {
                    return Err(io::Error::last_os_error());
                }
                self.saved = Some(saved);
            } else if let Some(saved) = self.saved.take()
                && libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &saved) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    fn set_raw(&mut self, _raw: bool) -> io::Result<()> {
        Err(io::Error::other("this terminal can't hide what is typed"))
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut io::stdin(), buf)
    }
}

/// Reads the secret from this process's stdin, asking on its stderr (blocking: run it off the runtime).
pub fn read_stdin_secret(prompt: &str) -> Result<String, SecretError> {
    read_secret(prompt, &mut SystemInput::new(), &mut io::stderr())
}
