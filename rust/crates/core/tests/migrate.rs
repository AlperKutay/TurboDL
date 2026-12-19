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

/// The marker keeps the time `Local State` had when the folder was taken over: a `Local State` changed since is an
/// Electron app run on the folder since (a way back to 0.13.0 and up again), and the folder is taken over again. Only
/// a change counts, not "later than": a clock behind never makes every start a takeover.
#[test]
fn an_electron_run_since_the_marker_is_taken_over_again() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "Local State", b"{}");
    let touch = |ms: u64| {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
        fs::File::options()
            .write(true)
            .open(dir.path().join("Local State"))
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    touch(1_797_300_000_000);
    // taken over "before" Local State's time (a clock behind): still adopted
    write_marker(dir.path(), "0.14.0", 1_700_000_000_000).unwrap();
    let marker: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(MARKER_FILE)).unwrap()).unwrap();
    assert_eq!(marker["localStateModified"], 1_797_300_000_000_i64);
    assert!(!electron_data(dir.path()));
    touch(1_797_300_060_000);
    assert!(electron_data(dir.path()));
    touch(1_797_300_000_000);
    assert!(!electron_data(dir.path()));
    // a Local State that came since (only Preferences before)
    fs::remove_file(dir.path().join("Local State")).unwrap();
    put(dir.path(), "Preferences", b"{}");
    write_marker(dir.path(), "0.14.0", 1_797_400_000_000).unwrap();
    assert!(!electron_data(dir.path()));
    put(dir.path(), "Local State", b"{}");
    assert!(electron_data(dir.path()));
    // a marker that says nothing of it counts as adopted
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
fn a_store_the_rust_app_wrote_after_the_backup_is_never_taken_for_electrons() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "state.json", b"electron");
    back_up(dir.path()).unwrap();
    // Electron had no profile list; the Rust app made one, then a later run backs up again
    put(dir.path(), "instagram-profile-list.json", b"rust");
    back_up(dir.path()).unwrap();
    assert!(
        !dir.path()
            .join(BACKUP_DIR)
            .join("instagram-profile-list.json")
            .exists()
    );
}

#[test]
fn a_backup_that_fails_leaves_no_backup_and_says_which_files() {
    let dir = tempfile::tempdir().unwrap();
    for name in BACKED_UP {
        put(dir.path(), name, b"electron");
    }
    let Some(_held) = unreadable(&dir.path().join("state.json")) else {
        return; // root reads everything: nothing to test here
    };
    let err = back_up(dir.path()).unwrap_err();
    assert!(err.to_string().contains("state.json"), "{err}");
    assert!(!dir.path().join(BACKUP_DIR).exists());
    let left: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(BACKUP_DIR))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_backup_cut_short_before_is_made_again_in_full() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "state.json", b"electron");
    put(dir.path(), "electron-backup.tmp/settings.json", b"half");
    back_up(dir.path()).unwrap();
    let backup = dir.path().join(BACKUP_DIR);
    assert_eq!(fs::read(backup.join("state.json")).unwrap(), b"electron");
    assert!(!backup.join("settings.json").exists());
    assert!(!dir.path().join("electron-backup.tmp").exists());
}

/// Keeps `file` unreadable while it lives; restores it when dropped (a failing test too).
#[cfg(windows)]
struct Unreadable(#[allow(dead_code)] fs::File);

#[cfg(windows)]
fn unreadable(file: &Path) -> Option<Unreadable> {
    use std::os::windows::fs::OpenOptionsExt;
    // shared with nobody: another open fails with a sharing violation
    fs::File::options()
        .read(true)
        .share_mode(0)
        .open(file)
        .ok()
        .map(Unreadable)
}

#[cfg(unix)]
struct Unreadable(std::path::PathBuf);

#[cfg(unix)]
impl Drop for Unreadable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
    }
}

/// None when the file can't be made unreadable (Unix root reads everything).
#[cfg(unix)]
fn unreadable(file: &Path) -> Option<Unreadable> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
    let guard = Unreadable(file.to_path_buf());
    fs::read(file).is_err().then_some(guard)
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
        json!({ "from": "electron", "version": "0.14.0", "at": 1_797_400_000_000_i64, "localStateModified": null })
    );
    let names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![MARKER_FILE.to_string()]);
}
