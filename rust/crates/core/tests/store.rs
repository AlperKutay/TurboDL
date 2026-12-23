use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use turbodl_core::store::JsonStore;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Doc {
    n: u32,
}

fn read(file: &Path) -> Doc {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

#[tokio::test]
async fn returns_the_fallback_when_the_file_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let store = JsonStore::<Doc>::new(dir.path().join("s.json"), Duration::from_millis(300));
    assert_eq!(store.load(|| Doc { n: 1 }), Doc { n: 1 });
}

#[tokio::test(start_paused = true)]
async fn debounces_saves_and_flushes_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("nested").join("s.json");
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(50));
    store.save(Doc { n: 1 });
    store.save(Doc { n: 2 });
    assert!(!file.exists());
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(read(&file), Doc { n: 2 });
    store.save(Doc { n: 3 });
    store.flush().unwrap();
    assert_eq!(read(&file), Doc { n: 3 });
    assert!(!dir.path().join("nested").join("s.json.tmp").exists());
    // pretty JSON, 2-space indent
    assert!(fs::read_to_string(&file).unwrap().contains("\n  \"n\": 3"));
}

#[tokio::test(start_paused = true)]
async fn deletes_its_file_dropping_a_save_still_pending() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(50));
    store.save(Doc { n: 1 });
    store.flush().unwrap();
    store.save(Doc { n: 2 });
    store.remove().unwrap();
    assert!(!file.exists());
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!file.exists());
    // without a file, nothing happens
    store.remove().unwrap();
    store.flush().unwrap();
    assert!(!file.exists());
}

#[tokio::test(start_paused = true)]
async fn keeps_a_save_still_pending_when_its_file_cannot_be_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    fs::create_dir_all(file.join("inside")).unwrap();
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(50));
    store.save(Doc { n: 2 });
    assert!(store.remove().is_err());
    fs::remove_dir_all(&file).unwrap();
    store.flush().unwrap();
    assert_eq!(read(&file), Doc { n: 2 });
}

#[tokio::test]
async fn backs_up_a_corrupt_file_and_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    fs::write(&file, "{ not json").unwrap();
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(300));
    assert_eq!(store.load(|| Doc { n: 0 }), Doc { n: 0 });
    assert_eq!(
        fs::read_to_string(dir.path().join("s.json.bak")).unwrap(),
        "{ not json"
    );
}

#[tokio::test]
async fn loads_what_was_saved() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(300));
    store.save(Doc { n: 7 });
    store.flush().unwrap();
    assert_eq!(store.load(|| Doc { n: 0 }), Doc { n: 7 });
}

/// The stores hold cookies (`state.json`) and what else is the user's: nobody else on the machine reads them, a file
/// an earlier version wrote (or its leftover temp file) included.
#[cfg(unix)]
#[tokio::test]
async fn its_file_is_readable_by_the_user_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    for old in [&file, &dir.path().join("s.json.tmp")] {
        fs::write(old, "{}").unwrap();
        fs::set_permissions(old, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(50));
    store.save(Doc { n: 1 });
    store.flush().unwrap();
    assert_eq!(read(&file), Doc { n: 1 });
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn backs_up_a_file_that_is_not_text_and_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    fs::write(&file, b"{\"n\": 5, \"x\": \"\xff\xfe\"}").unwrap();
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(300));
    assert_eq!(store.load(|| Doc { n: 0 }), Doc { n: 0 });
    assert_eq!(
        fs::read(dir.path().join("s.json.bak")).unwrap(),
        b"{\"n\": 5, \"x\": \"\xff\xfe\"}"
    );
}

/// Another program (a virus scanner, a backup) holding the file for a moment.
#[cfg(windows)]
#[tokio::test]
async fn waits_for_a_file_another_program_holds_for_a_moment() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    fs::write(&file, "{\"n\": 5}").unwrap();
    let held = hold(&file);
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        drop(held);
    });
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_millis(300));
    assert_eq!(store.load(|| Doc { n: 0 }), Doc { n: 5 });
    release.join().unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn does_not_save_over_a_file_it_could_not_read_before_keeping_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.json");
    let bak = dir.path().join("s.json.bak");
    fs::write(&file, "{\"n\": 5}").unwrap();
    let held = hold(&file);
    let store = JsonStore::<Doc>::new(file.clone(), Duration::from_secs(60));
    assert_eq!(store.load(|| Doc { n: 0 }), Doc { n: 0 });
    drop(held);
    assert!(!bak.exists());
    store.save(Doc { n: 1 });
    store.flush().unwrap();
    assert_eq!(read(&bak), Doc { n: 5 });
    assert_eq!(read(&file), Doc { n: 1 });
}

/// Opens `file` so that nobody else can.
#[cfg(windows)]
fn hold(file: &std::path::Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(file)
        .unwrap()
}
