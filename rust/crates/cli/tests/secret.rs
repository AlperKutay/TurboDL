//! Reading a secret (port of `apps/desktop/test/cli/secret.test.ts`): the line editor, and the reader against a
//! stand-in terminal or pipe (the real console is never touched here).
//!
//! Beyond the TS: a character a read cuts in two, the end of input on a terminal, Ctrl+D, and a reader that fails.

use std::collections::VecDeque;
use std::io;

use turbodl_cli::secret::{
    SecretError, SecretInput, SecretStep, SystemInput, edit_secret, give_back_terminal, read_secret,
};

fn step(text: &str) -> SecretStep {
    SecretStep {
        text: text.into(),
        done: false,
        abort: false,
    }
}

fn done(text: &str) -> SecretStep {
    SecretStep {
        done: true,
        ..step(text)
    }
}

fn abort(text: &str) -> SecretStep {
    SecretStep {
        abort: true,
        ..step(text)
    }
}

#[test]
fn collects_characters_drops_one_on_backspace_ends_on_enter_aborts_on_ctrl_c() {
    assert_eq!(edit_secret("ab", "c"), step("abc"));
    assert_eq!(edit_secret("abc", "\u{7f}"), step("ab"));
    assert_eq!(edit_secret("", "\u{7f}"), step(""));
    assert_eq!(edit_secret("ab", "c\r"), done("abc"));
    // arrow keys and Delete are not characters of the secret
    assert_eq!(edit_secret("ab", "\u{1b}[A"), step("ab"));
    assert_eq!(
        edit_secret("ab", "c\u{1b}[3~d\u{1b}[1;5Ce\r"),
        done("abcde")
    );
    assert_eq!(edit_secret("ab", "\u{1b}OA"), step("ab"));
    assert_eq!(edit_secret("ab", "\u{3}"), abort("ab"));
}

#[test]
fn edits_beyond_the_ts_cases() {
    // backspace as ^H, a newline, Ctrl+D, other control characters dropped, letters past ASCII kept
    assert_eq!(edit_secret("ab", "\u{8}"), step("a"));
    assert_eq!(edit_secret("ab", "\n"), done("ab"));
    assert_eq!(edit_secret("ab", "\u{4}x"), done("ab"));
    assert_eq!(edit_secret("ab", "\t\u{1}é"), step("abé"));
    // an escape at the end, or before one character
    assert_eq!(edit_secret("ab", "\u{1b}"), step("ab"));
    assert_eq!(edit_secret("ab", "\u{1b}xc"), step("abc"));
}

/// A terminal (or a pipe) that sends what the test hands it, one chunk per read.
struct FakeInput {
    tty: bool,
    chunks: VecDeque<Vec<u8>>,
    raw: Vec<bool>,
    /// The read fails with this once the chunks ran out.
    fails: Option<io::ErrorKind>,
    /// Raw mode can't be set (a terminal that isn't a console, such as an MSYS pty).
    no_raw: bool,
}

impl FakeInput {
    fn new(tty: bool, chunks: &[&[u8]]) -> Self {
        Self {
            tty,
            chunks: chunks.iter().map(|c| c.to_vec()).collect(),
            raw: Vec::new(),
            fails: None,
            no_raw: false,
        }
    }
}

impl SecretInput for FakeInput {
    fn is_terminal(&self) -> bool {
        self.tty
    }

    fn set_raw(&mut self, raw: bool) -> io::Result<()> {
        if self.no_raw {
            return Err(io::Error::other("not a console"));
        }
        self.raw.push(raw);
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(mut chunk) = self.chunks.pop_front() else {
            return match self.fails {
                Some(kind) => Err(io::Error::from(kind)),
                None => Ok(0),
            };
        };
        let n = chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            self.chunks.push_front(chunk.split_off(n));
        }
        Ok(n)
    }
}

fn read(input: &mut FakeInput) -> (Result<String, SecretError>, String) {
    let mut stderr = Vec::new();
    let got = read_secret("Bot token: ", input, &mut stderr);
    (got, String::from_utf8(stderr).unwrap())
}

#[test]
fn asks_on_stderr_and_reads_a_typed_line_without_echoing_it() {
    let mut input = FakeInput::new(true, &[b"12", b"3x\x7f:abc\r"]);
    let (got, stderr) = read(&mut input);
    assert_eq!(got, Ok("123:abc".to_string()));
    assert_eq!(input.raw, [true, false]);
    assert_eq!(stderr, "Bot token: \n");
}

#[test]
fn rejects_with_interrupted_on_ctrl_c_and_gives_the_terminal_back() {
    let mut input = FakeInput::new(true, &[b"12\x03"]);
    let (got, _) = read(&mut input);
    assert_eq!(got, Err(SecretError::Interrupted));
    assert_eq!(input.raw, [true, false]);
}

#[test]
fn reads_piped_stdin_to_its_end_trimmed_and_prints_no_prompt() {
    let mut input = FakeInput::new(false, &[b"123:", b"abc\n"]);
    let (got, stderr) = read(&mut input);
    assert_eq!(got, Ok("123:abc".to_string()));
    assert_eq!(stderr, "");
    assert_eq!(input.raw, Vec::<bool>::new());
}

#[test]
fn keeps_a_character_a_read_cuts_in_two() {
    let e_acute = "é".as_bytes();
    let mut typed = FakeInput::new(true, &[b"a", &e_acute[..1], &e_acute[1..], b"\r"]);
    assert_eq!(read(&mut typed).0, Ok("aé".to_string()));
    let mut piped = FakeInput::new(false, &[&e_acute[..1], &e_acute[1..]]);
    assert_eq!(read(&mut piped).0, Ok("é".to_string()));
}

#[test]
fn a_terminal_that_ends_ends_the_line() {
    let mut input = FakeInput::new(true, &[b"123:abc"]);
    assert_eq!(read(&mut input).0, Ok("123:abc".to_string()));
    assert_eq!(input.raw, [true, false]);
}

#[test]
fn a_read_that_fails_gives_the_terminal_back_and_says_why() {
    let mut input = FakeInput::new(true, &[b"12"]);
    input.fails = Some(io::ErrorKind::BrokenPipe);
    let (got, stderr) = read(&mut input);
    assert!(matches!(got, Err(SecretError::Failed(_))), "{got:?}");
    assert_eq!(input.raw, [true, false]);
    assert_eq!(stderr, "Bot token: \n");
}

#[test]
fn a_terminal_that_cant_hide_what_is_typed_is_read_as_a_pipe() {
    // as Node reads one without `setRawMode`: to its end, no prompt
    let mut input = FakeInput::new(true, &[b"123:", b"abc\n"]);
    input.no_raw = true;
    let (got, stderr) = read(&mut input);
    assert_eq!(got, Ok("123:abc".to_string()));
    assert_eq!(stderr, "");
}

#[test]
fn once_the_command_gave_the_terminal_back_it_never_goes_raw_again() {
    // a Ctrl+C can end the command while its reader is still starting on its own thread: the process gives the
    // terminal back as it ends, and a reader that comes later can't take it raw (nothing here touches a real console:
    // no raw mode was taken, and the refusal comes before any console call)
    give_back_terminal();
    assert!(SystemInput::new().set_raw(true).is_err());
}
