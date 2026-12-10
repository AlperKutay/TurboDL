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
