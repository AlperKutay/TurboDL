//! The file steps of adopting an Electron TurboDL's data folder in place (`turbodl_core::migrate`): what counts as
//! Electron's data, the backup, the sealed files moved aside, the launchers removed and the marker. Never over a
//! file already there: a run that stopped half-way is run again in full.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use turbodl_core::migrate::{
    Aside, BACKED_UP, BACKUP_DIR, LAUNCHERS, MARKER_FILE, back_up, electron_data,
    is_safe_storage_blob, move_secrets_aside, remove_launchers, write_marker,
};

fn put(dir: &Path, name: &str, bytes: &[u8]) {
    let file = dir.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

#[test]
fn electrons_data_is_a_chromium_file_at_the_top_without_the_marker() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!electron_data(dir.path()));
    // TurboDL's own files alone are no Electron folder (a fresh Rust install writes them too)
    put(dir.path(), "settings.json", b"{}");
    put(dir.path(), "state.json", b"{}");
    assert!(!electron_data(dir.path()));
    for chromium in ["Local State", "Preferences"] {
        put(dir.path(), chromium, b"{}");
        assert!(electron_data(dir.path()), "{chromium}");
        fs::remove_file(dir.path().join(chromium)).unwrap();
    }
    fs::create_dir(dir.path().join("Partitions")).unwrap();
    assert!(electron_data(dir.path()));
    put(dir.path(), MARKER_FILE, b"{}");
    assert!(!electron_data(dir.path()));
}

#[test]
fn the_backup_copies_what_electron_last_wrote_and_never_over_an_earlier_copy() {
    let dir = tempfile::tempdir().unwrap();
    for name in BACKED_UP {
        put(dir.path(), name, format!("electron {name}").as_bytes());
    }
    put(dir.path(), "api.json", b"{}");
    back_up(dir.path()).unwrap();
    let backup = dir.path().join(BACKUP_DIR);
    let mut kept: Vec<String> = fs::read_dir(&backup)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    kept.sort();
    let mut expected: Vec<String> = BACKED_UP.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(kept, expected);
    for name in BACKED_UP {
        assert_eq!(
            fs::read_to_string(backup.join(name)).unwrap(),
            format!("electron {name}")
        );
        // the originals stay where the app reads them
        assert!(dir.path().join(name).is_file());
    }
    // a run stopped before its marker runs again: the Rust app's files since then never replace Electron's copy
    put(dir.path(), "settings.json", b"rust");
    back_up(dir.path()).unwrap();
    assert_eq!(
        fs::read_to_string(backup.join("settings.json")).unwrap(),
        "electron settings.json"
    );
}

#[test]
fn a_backup_of_a_folder_missing_some_files_copies_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "state.json", b"{}");
    back_up(dir.path()).unwrap();
    assert!(dir.path().join(BACKUP_DIR).join("state.json").is_file());
    assert!(!dir.path().join(BACKUP_DIR).join("settings.json").exists());
}

#[test]
fn safe_storage_blobs_start_with_chromiums_version_prefix() {
    assert!(is_safe_storage_blob(b"v10\x01\x02"));
    assert!(is_safe_storage_blob(b"v11\x01\x02"));
    assert!(!is_safe_storage_blob(b"v12\x01"));
    assert!(!is_safe_storage_blob(b"v1"));
    assert!(!is_safe_storage_blob(b""));
    assert!(!is_safe_storage_blob(b"\x9a\x10\x77nonce"));
}

#[test]
fn the_sealed_files_go_aside_untouched_and_are_told() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "instagram-session.bin", b"v10session");
    put(dir.path(), "telegram-token.bin", b"v11token");
    // the plain token file (Linux without a keyring) is read as it is
    put(dir.path(), "telegram-token", b"123:abc");
    let aside = move_secrets_aside(dir.path()).unwrap();
    assert_eq!(
        aside,
        Aside {
            session: true,
            token: true
        }
    );
    assert!(!dir.path().join("instagram-session.bin").exists());
    assert!(!dir.path().join("telegram-token.bin").exists());
    assert_eq!(
        fs::read(dir.path().join("instagram-session.electron.bin")).unwrap(),
        b"v10session"
    );
    assert_eq!(
        fs::read(dir.path().join("telegram-token.electron.bin")).unwrap(),
        b"v11token"
    );
    assert_eq!(
        fs::read(dir.path().join("telegram-token")).unwrap(),
        b"123:abc"
    );
    // again (a run stopped before its marker): nothing to move, and what lies aside is told again
    assert_eq!(move_secrets_aside(dir.path()).unwrap(), aside);
}

#[test]
fn a_sealed_file_that_isnt_electrons_stays() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "instagram-session.bin", b"\x9a\x10\x77rust");
    assert_eq!(move_secrets_aside(dir.path()).unwrap(), Aside::default());
    assert_eq!(
        fs::read(dir.path().join("instagram-session.bin")).unwrap(),
        b"\x9a\x10\x77rust"
    );
    assert!(!dir.path().join("instagram-session.electron.bin").exists());
}

#[test]
fn a_file_already_aside_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "instagram-session.electron.bin", b"v10first");
    put(dir.path(), "instagram-session.electron-2.bin", b"v10second");
    put(dir.path(), "instagram-session.bin", b"v10third");
    let aside = move_secrets_aside(dir.path()).unwrap();
    assert!(aside.session && !aside.token);
    assert_eq!(
        fs::read(dir.path().join("instagram-session.electron.bin")).unwrap(),
        b"v10first"
    );
    assert_eq!(
        fs::read(dir.path().join("instagram-session.electron-2.bin")).unwrap(),
        b"v10second"
    );
    assert_eq!(
        fs::read(dir.path().join("instagram-session.electron-3.bin")).unwrap(),
        b"v10third"
    );
    assert!(!dir.path().join("instagram-session.bin").exists());
}

#[test]
fn a_session_signed_in_again_since_is_no_longer_told() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "instagram-session.electron.bin", b"v10old");
    put(dir.path(), "instagram-session.bin", b"\x9a\x10rust");
    assert_eq!(move_secrets_aside(dir.path()).unwrap(), Aside::default());
}

#[test]
fn electrons_launchers_go_and_the_rest_of_their_folders_stays() {
    let dir = tempfile::tempdir().unwrap();
    for launcher in LAUNCHERS {
        put(dir.path(), launcher, b"electron");
    }
    put(dir.path(), "native-host/com.turbodl.host.json", b"{}");
    put(
        dir.path(),
        "native-host/firefox/com.turbodl.host.json",
        b"{}",
    );
    put(dir.path(), "bin/turbodl.exe", b"MZ");
    remove_launchers(dir.path()).unwrap();
    for launcher in LAUNCHERS {
        assert!(!dir.path().join(launcher).exists(), "{launcher}");
    }
    for kept in [
        "native-host/com.turbodl.host.json",
        "native-host/firefox/com.turbodl.host.json",
        "bin/turbodl.exe",
    ] {
        assert!(dir.path().join(kept).is_file(), "{kept}");
    }
    // none there: nothing to do
    remove_launchers(dir.path()).unwrap();
}

#[test]
fn the_marker_says_where_the_folder_came_from() {
    let dir = tempfile::tempdir().unwrap();
    write_marker(dir.path(), "0.14.0", 1_797_400_000_000).unwrap();
    let marker: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(MARKER_FILE)).unwrap()).unwrap();
    assert_eq!(
        marker,
        json!({ "from": "electron", "version": "0.14.0", "at": 1_797_400_000_000_i64 })
    );
    let names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![MARKER_FILE.to_string()]);
}
