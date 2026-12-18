//! The built `turbodl` binary: a console program whose output and exit code reach the shell. What needs no running
//! app is run here, always with a temporary `TURBODL_USER_DATA`; the commands that talk to an app are in the CLI
//! crate's tests against a stub API.

use std::process::{Command, Output};
#[cfg(windows)]
use std::time::{Duration, Instant};

fn turbodl(args: &[&str]) -> Output {
    let data = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_turbodl"))
        .args(args)
        // never the owner's own data folder
        .env("TURBODL_USER_DATA", data.path())
        .output()
        .expect("run turbodl")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn prints_its_version() {
    let out = turbodl(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        text(&out.stdout),
        format!("turbodl {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(text(&out.stderr), "");
}

#[test]
fn prints_the_help_with_no_command() {
    let out = turbodl(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), turbodl_cli::args::help());
}

#[test]
fn answers_a_usage_mistake_with_code_2_on_stderr() {
    let out = turbodl(&["get"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "turbodl: get needs at least one link\nRun turbodl --help.\n"
    );
}

#[test]
fn answers_a_telegram_usage_mistake_with_code_2_without_the_app() {
    let out = turbodl(&["telegram", "chat", "abc", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stdout),
        "{\"type\":\"error\",\"message\":\"telegram chat needs a chat id (a whole number)\"}\n"
    );
    assert_eq!(
        text(&out.stderr),
        "turbodl: telegram chat needs a chat id (a whole number)\nRun turbodl --help.\n"
    );
}

#[test]
fn looks_for_the_app_in_turbodl_user_data_and_says_when_it_was_never_opened() {
    // an empty data folder: no api.json, so nothing is started
    let out = turbodl(&["list"]);
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "turbodl: TurboDL hasn't been opened on this computer yet. Open it once, then try again.\n"
    );
}

#[test]
fn says_turbodl_is_not_installed_any_more_when_the_program_api_json_starts_is_gone() {
    let data = tempfile::tempdir().unwrap();
    let gone = data.path().join("gone").join("turbodl-app.exe");
    let api = serde_json::json!({
        "api": 1,
        "version": "1",
        "port": null,
        "token": "tok",
        "launch": {"file": gone.to_string_lossy(), "args": ["--hidden"]},
    });
    std::fs::write(data.path().join("api.json"), api.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_turbodl"))
        .arg("list")
        .env("TURBODL_USER_DATA", data.path())
        .output()
        .expect("run turbodl");
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(
        text(&out.stderr),
        "turbodl: TurboDL is not installed any more.\n"
    );
}

#[test]
fn takes_arguments_with_shell_characters_and_non_ascii_letters_intact() {
    // passed straight to the program (no shell): what arrives is what was sent
    let link = "https://x.example/?a=1&b=2%25^ç";
    let out = turbodl(&["status", link, "extra"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stderr),
        "turbodl: status needs one job id\nRun turbodl --help.\n"
    );
    let out = turbodl(&["frob-ç&%"]);
    assert_eq!(
        text(&out.stderr),
        "turbodl: unknown command \"frob-ç&%\"\nRun turbodl --help.\n"
    );
}

/// The app the command starts must not keep the command's stdout and stderr (Windows hands a child every inheritable
/// handle): whoever reads the command's output to its end (`$id = turbodl add …`, a script's capture) gets it when
/// the command exits, not when the app quits. The stand-in "app" is `ping`, which runs about 10 s; its port never
/// opens, so the command gives up after its 5 s grace.
#[cfg(windows)]
#[test]
fn the_app_it_starts_does_not_hold_its_output() {
    let data = tempfile::tempdir().unwrap();
    let api = serde_json::json!({
        "api": 1,
        "version": "1",
        "port": null,
        "token": "tok",
        "launch": {"file": "ping", "args": ["-n", "11", "127.0.0.1"]},
    });
    std::fs::write(data.path().join("api.json"), api.to_string()).unwrap();
    let started = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_turbodl"))
        .arg("list")
        .env("TURBODL_USER_DATA", data.path())
        .output()
        .expect("run turbodl");
    let took = started.elapsed();
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(
        text(&out.stderr),
        "turbodl: TurboDL couldn't open its local port. Pick another port in TurboDL's Settings.\n"
    );
    assert!(
        took < Duration::from_secs(8),
        "the output stayed open for {took:?}"
    );
}
