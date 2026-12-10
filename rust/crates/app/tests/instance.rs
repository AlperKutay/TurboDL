//! A second launch brings the running copy's window forward (TS `requestSingleInstanceLock` and
//! `second-instance`), through a local listener that answers only the secret written in the data
//! folder.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use turbodl_app::instance::{self, ShowServer};

fn counting(dir: &Path) -> (ShowServer, Arc<AtomicUsize>) {
    let shown = Arc::new(AtomicUsize::new(0));
    let server = ShowServer::start(dir, {
        let shown = shown.clone();
        move || {
            shown.fetch_add(1, Ordering::SeqCst);
            true
        }
    })
    .unwrap();
    (server, shown)
}

/// A window that isn't there (yet, or any more) is not "shown": no answer, so the second launch
/// says TurboDL is already running instead of exiting quietly.
#[test]
fn no_answer_when_the_window_was_not_reached() {
    let dir = tempfile::tempdir().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let _server = ShowServer::start(dir.path(), {
        let asked = asked.clone();
        move || {
            asked.fetch_add(1, Ordering::SeqCst);
            false
        }
    })
    .unwrap();
    assert!(!instance::ask_to_show(dir.path()));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

/// A client that never finishes its line (silent, or one byte at a time) holds the listener for
/// a bounded time; the next one is still served.
#[test]
fn a_slow_client_cannot_hold_the_listener() {
    let dir = tempfile::tempdir().unwrap();
    let (server, shown) = counting(dir.path());
    let port = server.port();
    let silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let trickle = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        // 20 s of one byte every 200 ms unless the server hangs up
        for _ in 0..100 {
            if stream.write_all(b"a").is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    let started = std::time::Instant::now();
    assert!(instance::ask_to_show(dir.path()));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(6),
        "served after {:?}",
        started.elapsed()
    );
    assert_eq!(shown.load(Ordering::SeqCst), 1);
    drop(silent);
    trickle.join().unwrap();
}

fn file(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(instance::FILE_NAME)).unwrap()).unwrap()
}

#[test]
fn a_second_launch_shows_the_running_window() {
    let dir = tempfile::tempdir().unwrap();
    let (server, shown) = counting(dir.path());
    let written = file(dir.path());
    assert_eq!(written["port"], server.port());
    assert_eq!(
        written["token"].as_str().map(str::len),
        Some(64),
        "a 256-bit secret"
    );

    assert!(instance::ask_to_show(dir.path()));
    assert_eq!(shown.load(Ordering::SeqCst), 1);
    assert!(instance::ask_to_show(dir.path()));
    assert_eq!(shown.load(Ordering::SeqCst), 2);

    // another copy's server writes its own secret
    let other = tempfile::tempdir().unwrap();
    let (_other, _) = counting(other.path());
    assert_ne!(file(other.path())["token"], written["token"]);
}

#[test]
fn only_the_secret_opens_it() {
    let dir = tempfile::tempdir().unwrap();
    let (server, shown) = counting(dir.path());
    let token = file(dir.path())["token"].as_str().unwrap().to_string();

    // a wrong secret, the right one with a byte off, garbage and an endless line: no answer
    let mut wrong = token.clone().into_bytes();
    wrong[10] ^= 1;
    for attempt in [
        b"0000\n".to_vec(),
        [wrong, b"\n".to_vec()].concat(),
        vec![0xFF; 10],
        vec![b'a'; 100_000],
    ] {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        let _ = stream.write_all(&attempt);
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        assert!(answer.is_empty(), "answered {answer:?}");
    }
    let wrong_file = tempfile::tempdir().unwrap();
    std::fs::write(
        wrong_file.path().join(instance::FILE_NAME),
        json!({ "port": server.port(), "token": "f".repeat(64) }).to_string(),
    )
    .unwrap();
    assert!(!instance::ask_to_show(wrong_file.path()));
    assert_eq!(shown.load(Ordering::SeqCst), 0);

    // still serving
    assert!(instance::ask_to_show(dir.path()));
    assert_eq!(shown.load(Ordering::SeqCst), 1);
}

#[test]
fn no_running_copy_to_ask() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!instance::ask_to_show(dir.path()), "no file");

    // a file left by a copy that died: nobody listens on its port any more
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = gone.local_addr().unwrap().port();
    drop(gone);
    std::fs::write(
        dir.path().join(instance::FILE_NAME),
        json!({ "port": port, "token": "a".repeat(64) }).to_string(),
    )
    .unwrap();
    assert!(!instance::ask_to_show(dir.path()));

    std::fs::write(dir.path().join(instance::FILE_NAME), "not json").unwrap();
    assert!(!instance::ask_to_show(dir.path()));
}

#[test]
fn the_file_goes_at_quit() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _) = counting(dir.path());
    assert!(dir.path().join(instance::FILE_NAME).exists());
    server.remove_file();
    assert!(!dir.path().join(instance::FILE_NAME).exists());
    assert!(!instance::ask_to_show(dir.path()));
}
