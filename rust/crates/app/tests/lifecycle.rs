//! How `turbodl-app` reads its arguments (a toast's activation start is a background start) and listens for the
//! signals that end it. The signals themselves reach a spawned app in `tests/headless.rs`.

use turbodl_app::lifecycle::{Args, Termination, installed_run, parse_args};

fn parse(args: &[&str]) -> Result<Args, String> {
    parse_args(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
}

#[test]
fn reads_the_port_and_the_modes() {
    assert_eq!(parse(&[]), Ok(Args::default()));
    assert_eq!(
        parse(&["--port", "5000", "--hidden"]),
        Ok(Args {
            port: Some(5000),
            hidden: true,
            headless: false
        })
    );
    assert_eq!(
        parse(&["--headless"]),
        Ok(Args {
            headless: true,
            ..Args::default()
        })
    );
}

#[test]
fn refuses_what_it_does_not_know() {
    assert_eq!(parse(&["--port"]), Err("--port needs a number".to_string()));
    assert_eq!(parse(&["--port", "x"]), Err("bad port: x".to_string()));
    assert_eq!(
        parse(&["--show"]),
        Err("unknown argument: --show".to_string())
    );
    assert_eq!(
        parse(&["Embedding"]),
        Err("unknown argument: Embedding".to_string())
    );
}

/// TS `isBackgroundLaunch`: Windows starts the app of a clicked toast with `-Embedding` (COM activation), and a
/// toast's own argument (`turbodl-show:<file>`) may come along. Either is a start in the background: no window, no
/// error box, and a running copy is left as it is.
#[test]
fn a_toasts_activation_start_is_a_background_start() {
    let hidden = Args {
        hidden: true,
        ..Args::default()
    };
    assert_eq!(parse(&["-Embedding"]), Ok(hidden.clone()));
    assert_eq!(
        parse(&["turbodl-show:C%3A%5Cdl%5Ca.zip"]),
        Ok(hidden.clone())
    );
    assert_eq!(parse(&["-Embedding", "turbodl-show:"]), Ok(hidden.clone()));
    assert_eq!(
        parse(&["--port", "5", "-Embedding"]),
        Ok(Args {
            port: Some(5),
            ..hidden
        })
    );
}

/// The listeners are made at once (before the app says it listens), inside a runtime.
#[tokio::test]
async fn listens_for_the_ending_signals() {
    let termination = Termination::listen();
    assert!(termination.is_ok(), "{:?}", termination.err());
}

/// The one gate before anything outside the data folder (native host registration, the command's copy and PATH
/// install, the login item, the real power commands, the Electron app's first-start defaults): only a release build
/// that is not a test run (`TURBODL_USER_DATA` naming a folder of its own) is the installed app.
#[test]
fn only_a_release_build_that_is_no_test_run_is_the_installed_app() {
    assert!(installed_run(false, false));
    assert!(!installed_run(true, false));
    assert!(!installed_run(false, true));
    assert!(!installed_run(true, true));
}
