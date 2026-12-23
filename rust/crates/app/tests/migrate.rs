//! The first start over an Electron TurboDL's data folder (`turbodl_app::migrate`, run inside `AppCore::start` right
//! after the data folder's lock): the folder is read in place, the sealed files go aside with one note, the Electron
//! launchers and login item go, a marker is written, and a later start changes nothing. A start refuses while an
//! Electron copy holds the folder. The same start then points Electron's native host registration and command at
//! this app (what `main` does after the start, against a recording registry and a fake PATH).
//!
//! The data is a temp copy of `core/tests/golden/electron-0.13.0` (the Electron app's own files). Whatever reaches
//! outside the folder (is Electron running, its login item) is a fake here; the real checks are tested on temp files
//! and, on Windows, on a `HKCU\Software\TurboDL-rust-test-<uuid>` key the test makes and deletes. Never the real
//! folder, the real Run key or any running process.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use turbodl_app::cli_install::{
    COMMAND_FILE, CliDeps, CliError, CliSystem, RegKind, UserPath, cli_status, write_cli_command,
};
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartError, StartOptions};
use turbodl_app::migrate::electron::run_value_exe;
use turbodl_app::migrate::{ElectronSystem, STILL_RUNNING, update_note};
use turbodl_app::native_host::registration::{RegisterOptions, Registry, register_native_host};
use turbodl_core::instagram::profile_list::ListState;
use turbodl_core::launch::Platform;
use turbodl_core::migrate::{Aside, BACKED_UP, BACKUP_DIR, MARKER_FILE};

/// Stands in for the system: whether an Electron copy holds the folder, and its login item.
#[derive(Default)]
struct FakeElectron {
    running: AtomicBool,
    asked: Mutex<Vec<PathBuf>>,
    removals: AtomicUsize,
    /// How many of the next removals fail.
    failing_removals: AtomicUsize,
}

impl ElectronSystem for FakeElectron {
    fn holds(&self, data_dir: &Path) -> bool {
        self.asked.lock().unwrap().push(data_dir.to_path_buf());
        self.running.load(Ordering::SeqCst)
    }

    fn remove_login_items(&self) -> io::Result<Vec<String>> {
        self.removals.fetch_add(1, Ordering::SeqCst);
        let fail = self
            .failing_removals
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if fail {
            return Err(io::Error::other("the Run key is locked"));
        }
        Ok(vec!["com.turbodl.app".to_string()])
    }
}

fn electron_profile() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/golden/electron-0.13.0")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else if entry.file_name() != ".gitattributes" {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Every file under `dir` (relative path → bytes).
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &entry.path(), out);
            } else {
                let name = entry
                    .path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(name, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn read_json(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

/// A temp copy of the Electron profile whose downloads folder is inside the temp folder.
struct Profile {
    root: tempfile::TempDir,
    /// `settings.json` as the start should read it.
    settings: Value,
}

impl Profile {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("TurboDL");
        copy_tree(&electron_profile(), &data);
        let mut settings = read_json(&data.join("settings.json"));
        settings["baseDir"] = root
            .path()
            .join("Downloads")
            .join("TurboDL")
            .to_string_lossy()
            .into();
        fs::write(
            data.join("settings.json"),
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        Profile { root, settings }
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("TurboDL")
    }

    async fn start(
        &self,
        migration: Option<Arc<dyn ElectronSystem>>,
    ) -> Result<Arc<AppCore>, StartError> {
        AppCore::start(
            AppPaths {
                data_dir: self.data(),
                downloads_dir: self.root.path().join("Downloads"),
            },
            StartOptions {
                port: Some(0),
                opener: Arc::new(NoOpener),
                save_debounce: Duration::from_millis(10),
                documents_dir: Some(self.root.path().join("Documents")),
                extension_dir: Some(self.root.path().join("extension-src")),
                migration,
                ..StartOptions::default()
            },
        )
        .await
    }
}

const BOTH_NOTE: &str =
    "TurboDL was updated. Sign in to Instagram once more and enter the Telegram bot token again.";

#[test]
fn the_note_says_what_has_to_be_given_again() {
    assert_eq!(update_note(Aside::default()), None);
    assert_eq!(
        update_note(Aside {
            session: true,
            token: false
        })
        .as_deref(),
        Some("TurboDL was updated. Sign in to Instagram once more.")
    );
    assert_eq!(
        update_note(Aside {
            session: false,
            token: true
        })
        .as_deref(),
        Some("TurboDL was updated. Enter the Telegram bot token again.")
    );
    assert_eq!(
        update_note(Aside {
            session: true,
            token: true
        })
        .as_deref(),
        Some(BOTH_NOTE)
    );
    assert_eq!(
        STILL_RUNNING,
        "The old TurboDL is still running. Quit it (tray → Quit), then start TurboDL again."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_adopts_the_electron_folder_in_place() {
    let p = Profile::new();
    let before = tree(&p.data());
    let electron = Arc::new(FakeElectron::default());
    let core = p
        .start(Some(electron.clone()))
        .await
        .unwrap_or_else(|err| panic!("start: {err}"));
    let snap = core.snapshot();
    // settings and downloads as Electron kept them: nothing dropped
    assert_eq!(serde_json::to_value(&snap.settings).unwrap(), p.settings);
    let ids: Vec<String> = snap.downloads.iter().map(|d| d.record.id.clone()).collect();
    let rows = read_json(&p.data().join("state.json"))["downloads"]
        .as_array()
        .unwrap()
        .clone();
    let stored: Vec<String> = rows
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, stored);
    // the unfinished profile list is there, stopped as after any restart
    let list = snap.profile_list.expect("the list");
    assert_eq!(
        (list.name.as_str(), list.rows.len(), list.state),
        ("friends.txt", 4, ListState::Stopped)
    );
    // one note for what has to be given again
    assert_eq!(snap.instagram.session_note.as_deref(), Some(BOTH_NOTE));
    assert!(!snap.instagram.signed_in);
    core.shutdown().await.unwrap();
    drop(core);

    let after = tree(&p.data());
    // state.json written back by the Rust app holds the same rows, but for the cookies of what is completed
    let mut expected = rows;
    let mut forgotten = 0;
    for row in expected.iter_mut().filter(|r| r["status"] == "completed") {
        for (part, name) in [
            ("/headers", "Cookie"),
            ("/ytdlp", "cookies"),
            ("/stream/origin", "cookies"),
        ] {
            if let Some(Value::Object(part)) = row.pointer_mut(part) {
                forgotten += usize::from(part.remove(name).is_some());
            }
        }
    }
    assert!(
        forgotten > 0,
        "the profile has a completed row with cookies"
    );
    assert_eq!(
        read_json(&p.data().join("state.json"))["downloads"],
        Value::Array(expected)
    );
    // the sealed files aside, byte for byte
    assert!(!after.contains_key("instagram-session.bin"));
    assert!(!after.contains_key("telegram-token.bin"));
    assert_eq!(
        after["instagram-session.electron.bin"],
        before["instagram-session.bin"]
    );
    assert_eq!(
        after["telegram-token.electron.bin"],
        before["telegram-token.bin"]
    );
    // Electron's last stores kept as they were
    for name in BACKED_UP {
        assert_eq!(
            after[&format!("{BACKUP_DIR}/{name}")],
            before[name],
            "{name}"
        );
    }
    // its launchers gone, the rest of the folder kept (Chromium's files, the manifests the installed app rewrites)
    assert!(!after.contains_key("native-host/turbodl-host.bat"));
    assert!(!after.contains_key("bin/turbodl.cfg"));
    for kept in [
        "Local State",
        "Preferences",
        "Partitions/instagram/Preferences",
        "native-host/com.turbodl.host.json",
        "instagram-backups/profile-51234.json",
        "instagram-profiles.json",
        "instagram-collections.json",
        "telegram-state.json",
    ] {
        assert_eq!(after.get(kept), before.get(kept), "{kept}");
    }
    // the API's token carries over
    assert_eq!(
        read_json(&p.data().join("api.json"))["token"],
        "5e1f0a9c3b7d2e4f6a8b0c1d3e5f7a9b2c4d6e8f0a1b3c5d7e9f1a2b4c6d8e0f"
    );
    // its login item removed once, the folder checked once
    assert_eq!(electron.removals.load(Ordering::SeqCst), 1);
    assert_eq!(*electron.asked.lock().unwrap(), vec![p.data()]);
    let marker = read_json(&p.data().join(MARKER_FILE));
    assert_eq!(marker["from"], "electron");
    assert_eq!(marker["version"], env!("CARGO_PKG_VERSION"));
    assert!(marker["at"].as_i64().unwrap() > 1_700_000_000_000);
    assert!(!after.contains_key("state.json.bak"));
    assert!(!p.root.path().join("Downloads").exists());
}

/// Records the native host's registry writes (never the real registry).
#[derive(Default)]
struct RecordingRegistry(Mutex<Vec<(String, String)>>);

impl Registry for RecordingRegistry {
    fn set_default(&self, key: &str, value: &str) -> io::Result<()> {
        self.0
            .lock()
            .unwrap()
            .push((key.to_string(), value.to_string()));
        Ok(())
    }
}

/// The PATH entry and the links the Electron app made for `<data>/bin` (TS `installCli`); nothing is written.
struct ElectronsCli {
    data: String,
}

impl CliSystem for ElectronsCli {
    fn read_user_path(&self) -> Result<Option<UserPath>, String> {
        Ok(Some(UserPath {
            kind: RegKind::ExpandSz,
            value: format!(r"%USERPROFILE%\bin;{}\bin", self.data),
        }))
    }
    fn write_user_path(&self, _path: &UserPath) -> Result<(), CliError> {
        panic!("the status only reads")
    }
    fn broadcast(&self) -> Result<(), String> {
        panic!("the status only reads")
    }
    fn run_admin(&self, _command: &str) -> Result<(), CliError> {
        panic!("the status only reads")
    }
    fn link_target(&self, _file: &str) -> Option<String> {
        Some(format!("{}/bin/turbodl", self.data))
    }
    fn exists(&self, _file: &str) -> bool {
        true
    }
    fn symlink(&self, _target: &str, _file: &str) -> io::Result<()> {
        panic!("the status only reads")
    }
    fn unlink(&self, _file: &str) -> io::Result<()> {
        panic!("the status only reads")
    }
}

/// What `main` does after the start that adopted the folder (an installed app): the command copied into
/// `<data>/bin` over Electron's launcher, then the manifests rewritten to start this app. The browsers' keys and the
/// PATH entry or link Electron made name the same files, so they now reach the Rust app.
#[tokio::test(flavor = "multi_thread")]
async fn the_takeover_start_points_the_browsers_and_the_command_at_this_app() {
    let p = Profile::new();
    // Electron's launcher program (Windows: a C# exe reading turbodl.cfg; macOS/Linux: a shell script)
    let command = p.data().join("bin").join(COMMAND_FILE);
    fs::write(&command, "#!/bin/sh\nELECTRON_RUN_AS_NODE=1 exec ...\n").unwrap();
    // and the launchers a macOS or Linux Electron install keeps beside it (the fixture is a Windows profile)
    let unix_launchers = [
        "native-host/turbodl-host.sh",
        "native-host/host.cjs",
        "bin/turbodl.cjs",
    ];
    for launcher in unix_launchers {
        fs::write(p.data().join(launcher), "Electron's").unwrap();
    }
    let core = p
        .start(Some(Arc::new(FakeElectron::default())))
        .await
        .unwrap_or_else(|err| panic!("start: {err}"));
    // Electron's launchers are gone, its manifests still name them
    assert!(!p.data().join("native-host/turbodl-host.bat").exists());
    assert!(!p.data().join("bin/turbodl.cfg").exists());
    for launcher in unix_launchers {
        assert!(!p.data().join(launcher).exists(), "{launcher}");
    }

    let app_dir = p.root.path().join("Programs").join("TurboDL");
    fs::create_dir_all(&app_dir).unwrap();
    let source = app_dir.join(COMMAND_FILE);
    fs::write(&source, "the Rust turbodl").unwrap();
    let written = write_cli_command(&source, &p.data()).unwrap();
    assert_eq!(written.command, command);
    assert_eq!(fs::read(&command).unwrap(), b"the Rust turbodl");
    assert_eq!(
        fs::read_dir(p.data().join("bin")).unwrap().count(),
        1,
        "only the command is left in bin"
    );

    let host = app_dir.join("turbodl-app.exe");
    let registry = RecordingRegistry::default();
    let registered = register_native_host(&RegisterOptions {
        platform: Platform::Windows,
        user_data_dir: &p.data(),
        home_dir: p.root.path(),
        host: &host,
        xdg_config_home: None,
        registry_base: "TurboDL-rust-test-recording",
        registry: &registry,
        only: Some(&["Chrome", "Firefox"]),
    })
    .unwrap();
    let electron = electron_profile().join("native-host");
    for (written, name) in [
        (&registered.manifest_path, "com.turbodl.host.json"),
        (
            &registered.firefox_manifest_path,
            "firefox/com.turbodl.host.json",
        ),
    ] {
        // the file Electron's registry value names, now starting this app; nothing else in it changed
        assert_eq!(*written, p.data().join("native-host").join(name));
        let mut now = read_json(written);
        assert_eq!(now["path"], host.to_string_lossy().as_ref());
        let mut before = read_json(&electron.join(name));
        now["path"] = Value::Null;
        before["path"] = Value::Null;
        assert_eq!(now, before, "{name}");
    }
    let values: Vec<String> = registry
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.1.clone())
        .collect();
    assert_eq!(
        values,
        [
            registered.manifest_path.to_string_lossy(),
            registered.firefox_manifest_path.to_string_lossy()
        ]
    );

    // the PATH entry or link Electron made counts as the installed command
    let data = p.data().to_string_lossy().into_owned();
    for platform in [Platform::Windows, Platform::MacOs, Platform::Other] {
        let deps = CliDeps {
            platform,
            user_data_dir: data.clone(),
            supported: true,
            home_dir: "/home/a".to_string(),
            path_env: String::new(),
            system: Arc::new(ElectronsCli { data: data.clone() }),
        };
        assert!(cli_status(&deps).installed, "{platform:?}");
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_changes_nothing_of_the_migration_but_still_checks_for_electron() {
    let p = Profile::new();
    let electron = Arc::new(FakeElectron::default());
    let core = p.start(Some(electron.clone())).await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);
    let first = tree(&p.data());

    let core = p.start(Some(electron.clone())).await.unwrap();
    // nothing to tell any more: no sealed file of Electron's is in the way
    assert_eq!(core.snapshot().instagram.session_note, None);
    core.shutdown().await.unwrap();
    drop(core);
    let second = tree(&p.data());
    for (name, bytes) in &first {
        let migration =
            name == MARKER_FILE || name.starts_with(BACKUP_DIR) || name.ends_with(".electron.bin");
        if migration {
            assert_eq!(second.get(name), Some(bytes), "{name}");
        }
    }
    let new: Vec<&String> = second.keys().filter(|n| !first.contains_key(*n)).collect();
    assert!(new.is_empty(), "{new:?}");
    assert_eq!(electron.removals.load(Ordering::SeqCst), 1);

    // D10 on every start: an Electron copy on the adopted folder still refuses the start
    electron.running.store(true, Ordering::SeqCst);
    let refused = p.start(Some(electron.clone())).await;
    assert!(matches!(refused, Err(StartError::ElectronRunning)));
    assert_eq!(electron.asked.lock().unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_electron_copy_on_the_folder_refuses_the_start_and_leaves_its_files_alone() {
    let p = Profile::new();
    let before = tree(&p.data());
    let electron = Arc::new(FakeElectron::default());
    electron.running.store(true, Ordering::SeqCst);
    let Err(err) = p.start(Some(electron.clone())).await else {
        panic!("started while Electron holds the folder");
    };
    assert!(matches!(err, StartError::ElectronRunning));
    assert_eq!(err.to_string(), STILL_RUNNING);
    let mut after = tree(&p.data());
    // only the Rust app's own lock file came
    assert!(after.remove("turbodl.lock").is_some());
    assert_eq!(after, before);
    assert_eq!(electron.removals.load(Ordering::SeqCst), 0);

    // Electron quit: the next start adopts the folder (the refused one let go of the lock)
    electron.running.store(false, Ordering::SeqCst);
    let core = p.start(Some(electron.clone())).await.unwrap();
    core.shutdown().await.unwrap();
    assert!(p.data().join(MARKER_FILE).is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_electron_never_used_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("TurboDL");
    let electron = Arc::new(FakeElectron::default());
    let core = AppCore::start(
        AppPaths {
            data_dir: data.clone(),
            downloads_dir: root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            opener: Arc::new(NoOpener),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            migration: Some(electron.clone()),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(core.snapshot().instagram.session_note, None);
    core.shutdown().await.unwrap();
    assert!(!data.join(MARKER_FILE).exists());
    assert!(!data.join(BACKUP_DIR).exists());
    assert_eq!(electron.removals.load(Ordering::SeqCst), 0);
    assert_eq!(electron.asked.lock().unwrap().len(), 1);
}

/// Debug builds and test runs get no migration (`main` passes one only to the installed app): the folder is
/// read as it is and nothing of the migration happens.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_migration_the_electron_folder_is_not_adopted() {
    let p = Profile::new();
    let core = p.start(None).await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);
    let after = tree(&p.data());
    assert!(!after.contains_key(MARKER_FILE));
    assert!(after.contains_key("instagram-session.bin"));
    assert!(after.contains_key("telegram-token.bin"));
    assert!(after.contains_key("native-host/turbodl-host.bat"));
    assert!(!after.keys().any(|n| n.starts_with(BACKUP_DIR)));
}

/// A step that fails keeps the marker away: the next start runs the takeover again, and finishes it. The backup is
/// made once, before the Rust app writes anything, so Electron's copy stays Electron's.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_failed_is_run_again_until_the_takeover_is_complete() {
    let p = Profile::new();
    let before = tree(&p.data());
    let electron = Arc::new(FakeElectron::default());
    electron.failing_removals.store(1, Ordering::SeqCst);
    let core = p.start(Some(electron.clone())).await.unwrap();
    assert_eq!(
        core.snapshot().instagram.session_note.as_deref(),
        Some(BOTH_NOTE)
    );
    core.shutdown().await.unwrap();
    drop(core);
    let first = tree(&p.data());
    assert!(!first.contains_key(MARKER_FILE));
    for name in BACKED_UP {
        assert_eq!(
            first[&format!("{BACKUP_DIR}/{name}")],
            before[name],
            "{name}"
        );
    }
    // said where a console-less app can be read
    let log = String::from_utf8(first["crash.log"].clone()).unwrap();
    assert!(
        log.contains("removing its login item failed: the Run key is locked"),
        "{log}"
    );
    // the Rust app wrote its own state.json meanwhile
    assert_ne!(first["state.json"], before["state.json"]);

    let core = p.start(Some(electron.clone())).await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);
    let second = tree(&p.data());
    assert!(second.contains_key(MARKER_FILE));
    assert_eq!(electron.removals.load(Ordering::SeqCst), 2);
    for name in BACKED_UP {
        assert_eq!(
            second[&format!("{BACKUP_DIR}/{name}")],
            before[name],
            "{name}"
        );
    }
    let log = String::from_utf8(second["crash.log"].clone()).unwrap();
    assert!(
        log.contains("Removed the Electron app's login item com.turbodl.app."),
        "{log}"
    );
}

/// No copy of Electron's stores, no start: nothing of the folder is written before the backup is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_that_fails_stops_the_start_before_anything_is_written() {
    let p = Profile::new();
    let before = tree(&p.data());
    let Some(held) = Unreadable::make(&p.data().join("telegram-state.json")) else {
        return; // root reads everything: nothing to test here
    };
    let electron = Arc::new(FakeElectron::default());
    let Err(err) = p.start(Some(electron.clone())).await else {
        panic!("started without a backup");
    };
    assert!(matches!(err, StartError::Takeover(_)), "{err}");
    assert!(err.to_string().contains("telegram-state.json"), "{err}");
    drop(held);
    let mut after = tree(&p.data());
    assert!(after.remove("turbodl.lock").is_some());
    after.remove("crash.log");
    assert_eq!(after, before);
    assert_eq!(electron.removals.load(Ordering::SeqCst), 0);
    // readable again: the next start takes the folder over
    let core = p.start(Some(electron.clone())).await.unwrap();
    core.shutdown().await.unwrap();
    assert!(p.data().join(MARKER_FILE).is_file());
}

/// Keeps a file (Windows) or a file or folder (Unix) unreadable while it lives; readable again when dropped, a
/// failing test's too.
#[cfg(windows)]
struct Unreadable(#[allow(dead_code)] fs::File);

#[cfg(windows)]
impl Unreadable {
    /// Shared with nobody: another open fails with a sharing violation.
    fn make(file: &Path) -> Option<Unreadable> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options()
            .read(true)
            .share_mode(0)
            .open(file)
            .ok()
            .map(Unreadable)
    }
}

#[cfg(unix)]
struct Unreadable {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Unreadable {
    /// Mode 000; None when that doesn't keep anyone out (root).
    fn make(path: &Path) -> Option<Unreadable> {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        let guard = Unreadable {
            path: path.to_path_buf(),
            mode,
        };
        let readable = if path.is_dir() {
            fs::read_dir(path).is_ok()
        } else {
            fs::read(path).is_ok()
        };
        (!readable).then_some(guard)
    }
}

#[cfg(unix)]
impl Drop for Unreadable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
    }
}

// the real checks, on temp files and test keys only

#[test]
fn the_exe_a_run_value_starts() {
    let exe = |data: &str| run_value_exe(data).map(|p| p.to_string_lossy().into_owned());
    assert_eq!(
        exe(r#""C:\Users\o\AppData\Local\Programs\@turbodldesktop\TurboDL.exe" --hidden"#)
            .as_deref(),
        Some(r"C:\Users\o\AppData\Local\Programs\@turbodldesktop\TurboDL.exe")
    );
    assert_eq!(
        exe(r"C:\Program Files\TurboDL\TurboDL.exe --hidden").as_deref(),
        Some(r"C:\Program Files\TurboDL\TurboDL.exe")
    );
    assert_eq!(
        exe(r"C:\Tools\Thing.EXE").as_deref(),
        Some(r"C:\Tools\Thing.EXE")
    );
    assert_eq!(exe(r"C:\tool\run --flag").as_deref(), Some(r"C:\tool\run"));
    assert_eq!(exe(r#""unclosed"#), None);
    assert_eq!(exe("  "), None);
}

/// Windows only: Run values hold Windows paths, which a Unix `Path` doesn't split at `\`.
#[cfg(windows)]
#[test]
fn electrons_run_values_are_found_by_the_exe_they_start_whatever_their_name() {
    use turbodl_app::migrate::electron::electron_run_values;

    let own = Path::new(r"C:\Users\o\AppData\Local\Programs\TurboDL");
    let values = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter()
            .map(|(n, d)| (n.to_string(), d.to_string()))
            .collect()
    };
    let found = electron_run_values(
        &values(&[
            (
                "com.turbodl.app",
                r#""C:\Users\o\AppData\Local\Programs\@turbodldesktop\TurboDL.exe" --hidden"#,
            ),
            (
                "electron.app.TurboDL",
                r"C:\Users\o\AppData\Local\Programs\@turbodldesktop\turbodl.exe --hidden",
            ),
            // ours: this exe's folder, whatever the exe is called
            (
                "TurboDL",
                r#""C:\Users\o\AppData\Local\Programs\TurboDL\turbodl-app.exe" --hidden"#,
            ),
            (
                "Mine too",
                r#""c:\users\o\appdata\local\programs\turbodl\TurboDL.exe" --hidden"#,
            ),
            // other programs
            (
                "OneDrive",
                r#""C:\Program Files\Microsoft OneDrive\OneDrive.exe" /background"#,
            ),
            ("Downloader", r#""C:\Apps\TurboDLX.exe""#),
            ("Broken", r#""unclosed"#),
        ]),
        own,
    );
    assert_eq!(
        found,
        vec![
            "com.turbodl.app".to_string(),
            "electron.app.TurboDL".to_string()
        ]
    );
}

#[cfg(windows)]
mod windows {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    use super::*;
    use turbodl_app::migrate::electron::{lockfile_held, remove_electron_run_values};

    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_DELETE: u32 = 0x4;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

    #[test]
    fn a_lockfile_chromium_holds_open_marks_a_running_copy() {
        let dir = tempfile::tempdir().unwrap();
        let lockfile = dir.path().join("lockfile");
        assert!(!lockfile_held(dir.path()));
        {
            // Chromium's process singleton: written, readable by others, never writable by them
            let _held = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(FILE_SHARE_READ)
                .open(&lockfile)
                .unwrap();
            assert!(lockfile_held(dir.path()));
        }
        // a lockfile left behind by a copy that was killed holds nothing
        assert!(lockfile.is_file());
        assert!(!lockfile_held(dir.path()));
        fs::remove_file(&lockfile).unwrap();
        {
            // removed when the copy closes it
            let _held = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .access_mode(0x4000_0000 | 0x0001_0000)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(&lockfile)
                .unwrap();
            assert!(lockfile_held(dir.path()));
        }
        assert!(!lockfile.exists());
        assert!(!lockfile_held(dir.path()));
    }

    /// Refused for another reason than a sharing violation (here a read-only file; a scanner holding a closed lock
    /// file or an ACL alike): no copy runs.
    #[test]
    fn a_lockfile_refused_for_another_reason_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let lockfile = dir.path().join("lockfile");
        fs::write(&lockfile, b"").unwrap();
        let mut permissions = fs::metadata(&lockfile).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&lockfile, permissions.clone()).unwrap();
        assert_eq!(
            OpenOptions::new()
                .write(true)
                .open(&lockfile)
                .unwrap_err()
                .raw_os_error(),
            Some(5)
        );
        assert!(!lockfile_held(dir.path()));
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&lockfile, permissions).unwrap();
    }

    /// `HKCU\Software\TurboDL-rust-test-<uuid>`, deleted when dropped (a failing test too).
    struct TempKey(String);

    impl Drop for TempKey {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    #[test]
    fn electrons_run_value_and_its_startup_twin_go_and_the_rest_stays() {
        let key = TempKey(format!(
            r"Software\TurboDL-rust-test-{}",
            uuid::Uuid::new_v4()
        ));
        let run_key = format!(r"{}\Run", key.0);
        let approved_key = format!(r"{}\StartupApproved\Run", key.0);
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (run, _) = hkcu.create_subkey(&run_key).unwrap();
        run.set_value(
            "com.turbodl.app",
            &r#""C:\Old\@turbodldesktop\TurboDL.exe" --hidden"#,
        )
        .unwrap();
        run.set_value("TurboDL", &r#""C:\New\TurboDL\turbodl-app.exe" --hidden"#)
            .unwrap();
        run.set_value("Other", &r#""C:\Other\other.exe""#).unwrap();
        let (approved, _) = hkcu.create_subkey(&approved_key).unwrap();
        let twin = winreg::RegValue {
            bytes: vec![3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].into(),
            vtype: winreg::enums::RegType::REG_BINARY,
        };
        approved.set_raw_value("com.turbodl.app", &twin).unwrap();
        approved.set_raw_value("Other", &twin).unwrap();

        let removed =
            remove_electron_run_values(&run_key, &approved_key, Path::new(r"C:\New\TurboDL"))
                .unwrap();
        assert_eq!(removed, vec!["com.turbodl.app".to_string()]);
        let names = |k: &RegKey| -> Vec<String> {
            let mut names: Vec<String> = k.enum_values().map(|v| v.unwrap().0).collect();
            names.sort();
            names
        };
        assert_eq!(
            names(&run),
            vec!["Other".to_string(), "TurboDL".to_string()]
        );
        assert_eq!(names(&approved), vec!["Other".to_string()]);
        // again: nothing left of Electron's
        assert!(
            remove_electron_run_values(&run_key, &approved_key, Path::new(r"C:\New\TurboDL"))
                .unwrap()
                .is_empty()
        );
        // no keys at all: nothing to do
        drop(run);
        drop(approved);
        hkcu.delete_subkey_all(&key.0).unwrap();
        assert!(
            remove_electron_run_values(&run_key, &approved_key, Path::new(r"C:\New\TurboDL"))
                .unwrap()
                .is_empty()
        );
        assert!(hkcu.open_subkey(&key.0).is_err(), "the check created a key");
    }
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    use turbodl_app::migrate::electron::singleton_socket_answers;

    /// A running Chromium: `SingletonSocket` in the profile links to the socket its process listens on.
    #[test]
    fn a_singleton_socket_that_answers_marks_a_running_copy() {
        let dir = tempfile::tempdir().unwrap();
        let sockets = tempfile::tempdir().unwrap();
        assert!(!singleton_socket_answers(dir.path()));
        let socket = sockets.path().join("SingletonSocket");
        let listener = UnixListener::bind(&socket).unwrap();
        symlink(&socket, dir.path().join("SingletonSocket")).unwrap();
        // the lock as Chromium writes it, whatever the host it names
        symlink("another-host-1", dir.path().join("SingletonLock")).unwrap();
        assert!(singleton_socket_answers(dir.path()));
        // the copy is gone: its socket file stays, nothing listens
        drop(listener);
        assert!(!singleton_socket_answers(dir.path()));
    }

    /// A copy killed earlier leaves its lock naming a pid that may be anybody's by now: only a socket that answers
    /// counts.
    #[test]
    fn a_stale_lock_naming_a_live_process_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        symlink(
            format!("this-host-{}", std::process::id()),
            dir.path().join("SingletonLock"),
        )
        .unwrap();
        symlink(
            "/nonexistent/SingletonSocket",
            dir.path().join("SingletonSocket"),
        )
        .unwrap();
        assert!(!singleton_socket_answers(dir.path()));
    }

    /// A data folder whose `SingletonSocket` path is too long for a socket address (a long user name, a deep
    /// `XDG_CONFIG_HOME`): the link is read and its short target connected to, so it is free unless a copy answers.
    #[test]
    fn a_long_data_folder_counts_as_running_only_when_its_socket_answers() {
        let root = tempfile::tempdir().unwrap();
        let dir = long_folder(root.path());
        assert!(!singleton_socket_answers(&dir));
        let sockets = tempfile::tempdir().unwrap();
        let socket = sockets.path().join("SingletonSocket");
        let listener = UnixListener::bind(&socket).unwrap();
        symlink(&socket, dir.join("SingletonSocket")).unwrap();
        assert!(singleton_socket_answers(&dir));
        drop(listener);
        assert!(!singleton_socket_answers(&dir));
        assert!(!dir.join("crash.log").exists());
    }

    /// A link to a socket path no socket address holds: no copy can listen there.
    #[test]
    fn a_link_to_a_socket_path_no_address_holds_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let far = long_folder(dir.path()).join("SingletonSocket");
        std::fs::write(&far, b"").unwrap();
        symlink(&far, dir.path().join("SingletonSocket")).unwrap();
        assert!(!singleton_socket_answers(dir.path()));
    }

    /// A relative link is read from the data folder.
    #[test]
    fn a_relative_link_is_read_from_the_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let _listener = UnixListener::bind(dir.path().join("real-socket")).unwrap();
        symlink("real-socket", dir.path().join("SingletonSocket")).unwrap();
        assert!(singleton_socket_answers(dir.path()));
    }

    /// A folder under `root` whose `SingletonSocket` path is longer than a socket address holds (104 bytes on macOS,
    /// 108 on Linux).
    fn long_folder(root: &std::path::Path) -> std::path::PathBuf {
        let long = root.join("a-folder-name-long-enough-to-matter".repeat(4));
        std::fs::create_dir_all(&long).unwrap();
        assert!(long.join("SingletonSocket").as_os_str().len() > 110);
        long
    }

    /// A socket the app can't reach for another reason (no access, another mount namespace): it can't tell, so it
    /// counts as running, and says so in the crash log.
    #[test]
    fn a_socket_that_cant_be_reached_counts_as_running_and_is_logged() {
        let dir = tempfile::tempdir().unwrap();
        let sockets = tempfile::tempdir().unwrap();
        let locked = sockets.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let socket = locked.join("SingletonSocket");
        let _listener = UnixListener::bind(&socket).unwrap();
        symlink(&socket, dir.path().join("SingletonSocket")).unwrap();
        let Some(_closed) = super::Unreadable::make(&locked) else {
            return; // root reaches everything: nothing to test here
        };
        assert!(singleton_socket_answers(dir.path()));
        let log = std::fs::read_to_string(dir.path().join("crash.log")).unwrap();
        assert!(
            log.contains("Couldn't tell whether the old TurboDL runs"),
            "{log}"
        );
    }
}
