//! Finding and starting the app (port of `apps/desktop/test/cli/discover.test.ts`).
//!
//! Not ported here: the `userDataDir` cases (the command takes core's `user_data_dir`, the app's own rule, tested in
//! `core/tests/api_file.rs`; the preview's folder is `TurboDL-rust`, D3) and "spawnDetached" (the binary starts the
//! app with core's `SystemSpawner` and `launch_env`, tested in core and the app). Beyond the TS: the launch's
//! program gone ("TurboDL is not installed any more.", map D4) and the hand-read of `api.json`.

mod common;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use common::FakeClock;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use turbodl_cli::discover::{
    CONNECT_TIMEOUT_MS, ConnectDeps, Connection, NOT_INSTALLED, connect, read_api_file,
};
use turbodl_cli::seams::{Clock, Spawn};
use turbodl_core::api::ApiLaunch;

fn launch() -> ApiLaunch {
    ApiLaunch {
        file: "turbodl".into(),
        args: vec!["--hidden".into()],
    }
}

/// Writes api.json: the TS fixture's fields, `patch` over them.
fn write(dir: &Path, patch: Value) {
    let mut file =
        json!({"api": 1, "version": "1", "port": 5000, "token": "tok", "launch": launch()});
    for (k, v) in patch.as_object().unwrap() {
        file[k] = v.clone();
    }
    std::fs::write(dir.join("api.json"), file.to_string()).unwrap();
}

fn conn(port: u16, token: &str) -> Connection {
    Connection {
        port,
        token: token.into(),
    }
}

type PingFn = Box<dyn Fn(Connection) -> BoxFuture<'static, bool> + Send + Sync>;

fn answers(yes: bool) -> PingFn {
    Box::new(move |_| async move { yes }.boxed())
}

fn spawn_none() -> Box<Spawn> {
    Box::new(|_| Ok(()))
}

async fn connect_with(
    dir: &Path,
    spawn: &Spawn,
    ping: &PingFn,
    clock: &dyn Clock,
) -> Result<Connection, String> {
    connect(ConnectDeps {
        dir,
        spawn,
        ping,
        clock,
        timeout_ms: CONNECT_TIMEOUT_MS,
    })
    .await
}

// --- readApiFile ---

#[test]
fn returns_none_for_a_missing_or_broken_file() {
    let dir = tempfile::tempdir().unwrap();
    assert!(read_api_file(dir.path()).is_none());
    std::fs::write(dir.path().join("api.json"), "{nope").unwrap();
    assert!(read_api_file(dir.path()).is_none());
}

#[test]
fn returns_a_valid_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({"port": 4242}));
    let file = read_api_file(dir.path()).unwrap();
    assert_eq!(file.port, Some(4242));
    assert_eq!(file.token, "tok");
    assert_eq!(file.launch, launch());
    assert_eq!(file.error, None);
}

#[test]
fn reads_api_json_by_hand_as_the_ts_checks_it() {
    let dir = tempfile::tempdir().unwrap();
    // a null port with the app's message
    write(dir.path(), json!({"port": null, "error": "taken"}));
    let file = read_api_file(dir.path()).unwrap();
    assert_eq!((file.port, file.error.as_deref()), (None, Some("taken")));
    // what isn't the app's file: no token text, no launch, a launch that can't start anything, a port no socket has
    for patch in [
        json!({"token": 5}),
        json!({"launch": null}),
        json!({"launch": {"file": "x"}}),
        json!({"launch": {"file": "x", "args": [1]}}),
        json!({"port": "5000"}),
        json!({"port": 70000}),
        json!({"port": 1.5}),
    ] {
        write(dir.path(), patch.clone());
        assert!(read_api_file(dir.path()).is_none(), "{patch}");
    }
    std::fs::write(dir.path().join("api.json"), "[]").unwrap();
    assert!(read_api_file(dir.path()).is_none());
    // fields it doesn't know are fine
    write(dir.path(), json!({"extra": true, "api": 2}));
    assert!(read_api_file(dir.path()).is_some());
}

// --- connect ---

#[tokio::test]
async fn answers_at_once_when_the_app_is_running() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({}));
    let spawned = Arc::new(AtomicU32::new(0));
    let counter = spawned.clone();
    let spawn: Box<Spawn> = Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let r = connect_with(dir.path(), &spawn, &answers(true), &*FakeClock::new(None)).await;
    assert_eq!(r, Ok(conn(5000, "tok")));
    assert_eq!(spawned.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn starts_the_app_once_and_waits_until_it_answers() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({}));
    let spawned = Arc::new(Mutex::new(vec![]));
    let seen = spawned.clone();
    let spawn: Box<Spawn> = Box::new(move |l| {
        seen.lock().unwrap().push(l.clone());
        Ok(())
    });
    let pings = Arc::new(AtomicU32::new(0));
    let counter = pings.clone();
    let ping: PingFn = Box::new(move |_| {
        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
        async move { n >= 3 }.boxed()
    });
    let r = connect_with(dir.path(), &spawn, &ping, &*FakeClock::new(None)).await;
    assert_eq!(r, Ok(conn(5000, "tok")));
    assert_eq!(*spawned.lock().unwrap(), [launch()]);
    assert_eq!(pings.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn follows_a_port_that_changes_after_the_start() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({}));
    let at = dir.path().to_path_buf();
    let spawn: Box<Spawn> = Box::new(move |_| {
        write(&at, json!({"port": 6000, "token": "new"}));
        Ok(())
    });
    let ping: PingFn = Box::new(|c| async move { c.port == 6000 }.boxed());
    let r = connect_with(dir.path(), &spawn, &ping, &*FakeClock::new(None)).await;
    assert_eq!(r, Ok(conn(6000, "new")));
}

#[tokio::test]
async fn gives_up_after_30_seconds() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({}));
    let clock = FakeClock::new(None);
    let r = connect_with(dir.path(), &*spawn_none(), &answers(false), &*clock).await;
    assert_eq!(r, Err("TurboDL didn't start within 30 seconds.".into()));
    // 30 s, not a poll more
    assert_eq!(clock.now(), 30_000);
    assert_eq!(clock.sleeps(), vec![250; 120]);
}

#[tokio::test]
async fn uses_the_apps_own_message_while_the_port_stays_null() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        json!({"port": null, "error": "Port 47123 is used by another program. Choose another port in Settings."}),
    );
    let r = connect_with(
        dir.path(),
        &*spawn_none(),
        &answers(true),
        &*FakeClock::new(None),
    )
    .await;
    assert_eq!(
        r,
        Err("Port 47123 is used by another program. Choose another port in Settings.".into())
    );
}

#[tokio::test]
async fn answers_a_taken_port_after_the_5_s_grace_not_the_full_wait() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({"port": null, "error": "taken"}));
    let clock = FakeClock::new(None);
    let spawned = Arc::new(AtomicU32::new(0));
    let counter = spawned.clone();
    let spawn: Box<Spawn> = Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let r = connect_with(dir.path(), &spawn, &answers(true), &*clock).await;
    assert_eq!(r, Err("taken".into()));
    assert_eq!(spawned.load(Ordering::SeqCst), 1);
    assert!(clock.now() >= 5000);
    assert!(clock.now() < 6000);
}

#[tokio::test]
async fn connects_when_the_port_appears_within_the_grace() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({"port": null}));
    // the file names the port once 3 s have passed (12 waits of 250 ms)
    let at = dir.path().to_path_buf();
    let waits = Arc::new(AtomicU32::new(0));
    let clock = FakeClock::new(Some(Arc::new(move || {
        if waits.fetch_add(1, Ordering::SeqCst) + 1 == 12 {
            write(&at, json!({"port": 7000}));
        }
        async {}.boxed()
    })));
    let r = connect_with(dir.path(), &*spawn_none(), &answers(true), &*clock).await;
    assert_eq!(r, Ok(conn(7000, "tok")));
    assert_eq!(clock.now(), 3000);
}

#[tokio::test]
async fn falls_back_to_the_fixed_port_message_without_an_app_message() {
    let dir = tempfile::tempdir().unwrap();
    for patch in [json!({"port": null}), json!({"port": null, "error": ""})] {
        write(dir.path(), patch);
        let r = connect_with(
            dir.path(),
            &*spawn_none(),
            &answers(true),
            &*FakeClock::new(None),
        )
        .await;
        assert_eq!(
            r,
            Err(
                "TurboDL couldn't open its local port. Pick another port in TurboDL's Settings."
                    .into()
            )
        );
    }
}

#[tokio::test]
async fn tells_a_first_time_user_to_open_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let r = connect_with(
        dir.path(),
        &*spawn_none(),
        &answers(true),
        &*FakeClock::new(None),
    )
    .await;
    assert_eq!(
        r,
        Err(
            "TurboDL hasn't been opened on this computer yet. Open it once, then try again.".into()
        )
    );
}

#[tokio::test]
async fn says_turbodl_is_not_installed_any_more_when_its_program_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({}));
    let clock = FakeClock::new(None);
    let spawn: Box<Spawn> = Box::new(|_| Err(io::Error::from(io::ErrorKind::NotFound)));
    let r = connect_with(dir.path(), &spawn, &answers(false), &*clock).await;
    assert_eq!(r, Err(NOT_INSTALLED.into()));
    assert_eq!(NOT_INSTALLED, "TurboDL is not installed any more.");
    // no wait for an app that can't start
    assert_eq!(clock.now(), 0);
}

#[tokio::test]
async fn keeps_waiting_after_a_start_that_failed_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({}));
    let clock = FakeClock::new(None);
    let spawn: Box<Spawn> = Box::new(|_| Err(io::Error::from(io::ErrorKind::PermissionDenied)));
    let r = connect_with(dir.path(), &spawn, &answers(false), &*clock).await;
    assert_eq!(r, Err("TurboDL didn't start within 30 seconds.".into()));
}

#[tokio::test]
async fn keeps_the_last_good_file_while_it_is_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), json!({"port": null, "error": "taken"}));
    let at = dir.path().to_path_buf();
    let spawn: Box<Spawn> = Box::new(move |_| {
        std::fs::write(at.join("api.json"), "{half").unwrap();
        Ok(())
    });
    let r = connect_with(dir.path(), &spawn, &answers(true), &*FakeClock::new(None)).await;
    assert_eq!(r, Err("taken".into()));
}
