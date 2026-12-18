//! A whole command line run (port of `apps/desktop/test/cli/main.test.ts`): what needs no app here.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use turbodl_cli::args::help;
use turbodl_cli::run::{Cli, run};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Sink {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn cli(argv: &[&str]) -> Ran {
    let (stdout, stderr) = (Sink::default(), Sink::default());
    let code = run(Cli {
        argv: argv.iter().map(|a| a.to_string()).collect(),
        cwd: std::env::temp_dir().join("turbodl-cli-cwd"),
        stdout: Box::new(stdout.clone()),
        stderr: Box::new(stderr.clone()),
        tty: false,
        columns: None,
        version: "9.9.9".into(),
    })
    .await;
    Ran {
        code,
        stdout: stdout.text(),
        stderr: stderr.text(),
    }
}

#[tokio::test]
async fn prints_help_and_the_version_without_turbodl() {
    let version = cli(&["--version"]).await;
    assert_eq!(version.code, 0);
    assert_eq!(version.stdout, "turbodl 9.9.9\n");

    for argv in [&["help"][..], &[], &["-h"], &["list", "--help"]] {
        let help_run = cli(argv).await;
        assert_eq!(help_run.code, 0);
        assert_eq!(help_run.stdout, help());
        assert_eq!(help_run.stderr, "");
    }
}

#[tokio::test]
async fn answers_a_usage_error_with_code_2() {
    let usage = cli(&["get"]).await;
    assert_eq!(usage.code, 2);
    assert_eq!(
        usage.stderr,
        "turbodl: get needs at least one link\nRun turbodl --help.\n"
    );
    assert_eq!(usage.stdout, "");
}

#[tokio::test]
async fn answers_a_usage_error_with_a_json_line_too_with_json() {
    let usage = cli(&["get", "--json"]).await;
    assert_eq!(usage.code, 2);
    assert_eq!(
        usage.stdout,
        "{\"type\":\"error\",\"message\":\"get needs at least one link\"}\n"
    );
    assert_eq!(
        usage.stderr,
        "turbodl: get needs at least one link\nRun turbodl --help.\n"
    );
}

#[tokio::test]
async fn says_there_is_no_telegram_bot_yet_without_turbodl() {
    let status = cli(&["telegram", "status"]).await;
    assert_eq!(status.code, 1);
    assert_eq!(status.stdout, "");
    assert_eq!(
        status.stderr,
        "turbodl: This TurboDL has no Telegram bot yet.\n"
    );

    let json = cli(&["telegram", "pair", "--json"]).await;
    assert_eq!(json.code, 1);
    assert_eq!(
        json.stdout,
        "{\"type\":\"error\",\"message\":\"This TurboDL has no Telegram bot yet.\"}\n"
    );
}
