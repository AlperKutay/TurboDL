//! `api.json`, its token and how clients start the app: port of `apps/desktop/test/api-file.test.ts`, plus the
//! shared data folder.
//!
//! The TS "passes the app path when running unpackaged" case has no Rust counterpart (the app is its own exe, there
//! is no Electron to hand a path to); the headless launch (D5) takes its place.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Value, json};
use turbodl_core::api::{
    API_FILE, ApiFile, ApiFileWrite, ApiLaunch, api_token, held_code, write_api_file,
    write_api_file_with,
};
use turbodl_core::launch::{Platform, client_launch, launch_spec};
use turbodl_core::user_data::{
    DATA_DIR_NAME, DEV_DATA_DIR_NAME, default_data_root, dir_name, other_user_data,
    user_data_dir_from,
};

fn launch() -> ApiLaunch {
    ApiLaunch {
        file: "app".into(),
        args: vec!["--hidden".into()],
    }
}

fn options(dir: &Path, port: Option<u16>, error: Option<&str>) -> ApiFileWrite {
    ApiFileWrite {
        user_data_dir: dir.to_path_buf(),
        version: "0.0.1".into(),
        port,
        error: error.map(String::from),
        launch: launch(),
        token: None,
    }
}

fn write(dir: &Path, port: Option<u16>, error: Option<&str>) -> ApiFile {
    write_api_file(&options(dir, port, error)).unwrap()
}

fn read(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join(API_FILE)).unwrap()).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn is_token(token: &str) -> bool {
    Regex::new("^[0-9a-f]{64}$").unwrap().is_match(token)
}

/// An error as a rename fails with it: the system's code, as `fs` gives it (TS `fsError`).
fn os_error(code: i32) -> io::Error {
    io::Error::from_raw_os_error(code)
}

/// The codes this system reads as TS `EPERM` and `EBUSY`, and one that is neither (TS `EXDEV`).
fn eperm() -> i32 {
    if cfg!(windows) { 5 } else { 1 }
}
fn ebusy() -> i32 {
    if cfg!(windows) { 32 } else { 16 }
}
fn exdev() -> i32 {
    // ERROR_NOT_SAME_DEVICE; EXDEV
    if cfg!(windows) { 17 } else { 18 }
}

// ---- writeApiFile ----

#[test]
fn writes_the_api_version_app_version_port_launch_and_a_64_hex_token() {
    let dir = tempfile::tempdir().unwrap();
    let written = write(dir.path(), Some(47999), None);
    let parsed = read(dir.path());
    assert!(is_token(parsed["token"].as_str().unwrap()), "{parsed}");
    assert_eq!(
        parsed,
        json!({ "api": 1, "version": "0.0.1", "port": 47999, "token": parsed["token"], "launch": { "file": "app", "args": ["--hidden"] } })
    );
    assert_eq!(serde_json::to_value(&written).unwrap(), parsed);
}

#[test]
fn writes_the_file_as_json_stringify_with_two_spaces_does() {
    // pinned with node: JSON.stringify({api:1,version:"0.0.1",port:null,error:"Port…",token:"ab…",launch:{file:"app",args:["--hidden"]}}, null, 2)
    let dir = tempfile::tempdir().unwrap();
    let token = "ab".repeat(32);
    write_api_file(&ApiFileWrite {
        token: Some(token.clone()),
        launch: ApiLaunch {
            file: "C:\\Apps\\TurboDL ç.exe".into(),
            args: vec!["--hidden".into()],
        },
        ..options(
            dir.path(),
            None,
            Some("Port 47123 is used by another program. Choose another port in Settings."),
        )
    })
    .unwrap();
    let expected = format!(
        "{{\n  \"api\": 1,\n  \"version\": \"0.0.1\",\n  \"port\": null,\n  \"error\": \"Port 47123 is used by another program. Choose another port in Settings.\",\n  \"token\": \"{token}\",\n  \"launch\": {{\n    \"file\": \"C:\\\\Apps\\\\TurboDL ç.exe\",\n    \"args\": [\n      \"--hidden\"\n    ]\n  }}\n}}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(API_FILE)).unwrap(),
        expected
    );
    // no args: `[]`, as JS writes an empty array
    write_api_file(&ApiFileWrite {
        token: Some(token.clone()),
        launch: ApiLaunch {
            file: "app".into(),
            args: Vec::new(),
        },
        ..options(dir.path(), Some(1), None)
    })
    .unwrap();
    let text = std::fs::read_to_string(dir.path().join(API_FILE)).unwrap();
    assert!(text.ends_with("\"args\": []\n  }\n}"), "{text}");
}

#[test]
fn keeps_the_token_on_later_writes_and_takes_the_new_port() {
    let dir = tempfile::tempdir().unwrap();
    let first = write(dir.path(), Some(47999), None);
    let second = write(dir.path(), Some(48000), None);
    assert_eq!(second.token, first.token);
    assert_eq!(read(dir.path())["port"], 48000);
    assert_eq!(api_token(dir.path()).unwrap(), first.token);
}

#[test]
fn replaces_a_token_that_isnt_64_hex_characters_and_a_file_that_isnt_json() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(API_FILE);
    std::fs::write(&file, json!({ "token": "abc" }).to_string()).unwrap();
    assert!(is_token(&write(dir.path(), Some(1), None).token));
    std::fs::write(&file, "not json").unwrap();
    assert!(is_token(&write(dir.path(), Some(1), None).token));
    // upper-case hex and a number are not tokens either
    let upper = "AB".repeat(32);
    std::fs::write(&file, json!({ "token": upper }).to_string()).unwrap();
    assert_ne!(write(dir.path(), Some(1), None).token, upper);
    std::fs::write(&file, json!({ "token": 7 }).to_string()).unwrap();
    assert!(is_token(&write(dir.path(), Some(1), None).token));
}

#[test]
fn gives_the_token_the_file_holds_or_a_new_one_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let new = api_token(dir.path()).unwrap();
    assert!(is_token(&new));
    assert!(names(dir.path()).is_empty(), "nothing written");
    assert_ne!(api_token(dir.path()).unwrap(), new, "a new one each time");
    let kept = "0123456789abcdef".repeat(4);
    std::fs::write(
        dir.path().join(API_FILE),
        json!({ "token": kept }).to_string(),
    )
    .unwrap();
    assert_eq!(api_token(dir.path()).unwrap(), kept);
}

#[test]
fn writes_the_token_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), Some(1), None);
    let mine = "cd".repeat(32);
    let written = write_api_file(&ApiFileWrite {
        token: Some(mine.clone()),
        ..options(dir.path(), Some(2), None)
    })
    .unwrap();
    assert_eq!(written.token, mine);
    assert_eq!(read(dir.path())["token"], mine.as_str());
}

#[test]
fn writes_port_null_when_the_bridge_couldnt_listen() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(write(dir.path(), None, None).port, None);
    let parsed = read(dir.path());
    assert_eq!(parsed["port"], Value::Null);
    assert!(parsed.as_object().unwrap().contains_key("port"));
    assert!(!parsed.as_object().unwrap().contains_key("error"));
}

#[test]
fn writes_the_apps_own_message_with_port_null_and_none_while_the_port_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let taken = "Port 47123 is used by another program. Choose another port in Settings.";
    let written = write(dir.path(), None, Some(taken));
    assert_eq!(
        (written.port, written.error.as_deref()),
        (None, Some(taken))
    );
    assert_eq!(read(dir.path())["error"], taken);
    assert_eq!(read(dir.path())["port"], Value::Null);
    let open = write(dir.path(), Some(47123), Some(taken));
    assert_eq!(open.error, None);
    assert!(!read(dir.path()).as_object().unwrap().contains_key("error"));
    // an empty message is none (TS `o.error ?`)
    write(dir.path(), None, Some(""));
    assert!(!read(dir.path()).as_object().unwrap().contains_key("error"));
}

#[cfg(unix)]
#[test]
fn is_readable_by_the_user_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    write(dir.path(), Some(1), None);
    let mode = std::fs::metadata(dir.path().join(API_FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn tries_the_rename_again_50_ms_apart_while_a_client_holds_api_json() {
    let dir = tempfile::tempdir().unwrap();
    let mut waits = Vec::new();
    let codes = [eperm(), ebusy()];
    let mut tries = 0;
    let written = write_api_file_with(
        &options(dir.path(), Some(1), None),
        &mut |from, to| {
            let code = codes.get(tries).copied();
            tries += 1;
            match code {
                Some(code) => Err(os_error(code)),
                None => std::fs::rename(from, to),
            }
        },
        &mut |gap| waits.push(gap.as_millis()),
    )
    .unwrap();
    assert_eq!(tries, 3);
    assert_eq!(waits, [50, 50]);
    assert_eq!(read(dir.path()), serde_json::to_value(&written).unwrap());
    assert_eq!(names(dir.path()), [API_FILE]);
}

#[test]
fn gives_up_after_three_more_tries_or_at_once_on_another_error_leaving_no_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut waits = Vec::new();
    let failing = |code: i32, waits: &mut Vec<u128>| {
        let mut tries = 0;
        let err = write_api_file_with(
            &options(dir.path(), Some(1), None),
            &mut |_, _| {
                tries += 1;
                Err(os_error(code))
            },
            &mut |gap| waits.push(gap.as_millis()),
        )
        .unwrap_err();
        (err.raw_os_error(), tries)
    };
    assert_eq!(failing(ebusy(), &mut waits), (Some(ebusy()), 4));
    assert_eq!(waits, [50, 50, 50]);
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    assert_eq!(failing(exdev(), &mut waits), (Some(exdev()), 1));
    assert_eq!(waits.len(), 3);
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    // an error without a system code (no file system said it) isn't a held file either
    let mut tries = 0;
    write_api_file_with(
        &options(dir.path(), Some(1), None),
        &mut |_, _| {
            tries += 1;
            Err(io::Error::other("refused"))
        },
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(tries, 1);
    assert!(names(dir.path()).is_empty());
}

#[test]
fn writes_to_a_temporary_file_of_its_own_in_the_same_folder_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut from_name = String::new();
    write_api_file_with(
        &options(dir.path(), Some(1), None),
        &mut |from, to| {
            assert_eq!(from.parent(), Some(dir.path()));
            assert_eq!(to, dir.path().join(API_FILE));
            from_name = from.file_name().unwrap().to_string_lossy().into_owned();
            std::fs::rename(from, to)
        },
        &mut |_| {},
    )
    .unwrap();
    let pattern = format!(r"^api\.json\.{}\.[0-9a-f]{{8}}\.tmp$", std::process::id());
    assert!(
        Regex::new(&pattern).unwrap().is_match(&from_name),
        "{from_name}"
    );
}

#[test]
fn fails_without_a_folder_to_write_in_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let err = write_api_file(&ApiFileWrite {
        token: Some("ab".repeat(32)),
        ..options(&missing, Some(1), None)
    })
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert!(names(dir.path()).is_empty());
}

#[test]
fn reads_eperm_and_ebusy_as_node_does_on_each_system() {
    // libuv: ERROR_ACCESS_DENIED → EPERM, ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION → EBUSY
    for (code, held) in [
        (5, true),
        (32, true),
        (33, true),
        (2, false),
        (17, false),
        (183, false),
    ] {
        assert_eq!(held_code(code, true), held, "windows {code}");
    }
    // EPERM 1, EBUSY 16; EACCES 13, ENOENT 2, EXDEV 18 are not
    for (code, held) in [(1, true), (16, true), (13, false), (2, false), (18, false)] {
        assert_eq!(held_code(code, false), held, "unix {code}");
    }
}

// ---- clientLaunch ----

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn spec(file: &str, args: &[&str]) -> ApiLaunch {
    ApiLaunch {
        file: file.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
    }
}

#[test]
fn starts_a_packaged_windows_app_by_its_executable() {
    let exe = r"C:\Apps\TurboDL.exe";
    assert_eq!(
        client_launch(Platform::Windows, exe, &env(&[]), false),
        spec(exe, &["--hidden"])
    );
}

#[test]
fn opens_a_packaged_macos_app_by_its_bundle() {
    let exe = "/Applications/TurboDL.app/Contents/MacOS/TurboDL";
    assert_eq!(
        client_launch(Platform::MacOs, exe, &env(&[]), false),
        spec(
            "open",
            &[
                "-g",
                "-a",
                "/Applications/TurboDL.app",
                "--args",
                "--hidden"
            ]
        )
    );
}

#[test]
fn starts_a_packaged_appimage_by_its_file() {
    let appimage = env(&[
        ("APPIMAGE", "/home/a/Apps/TurboDL.AppImage"),
        ("APPDIR", "/tmp/.mount_TurboDabc"),
    ]);
    assert_eq!(
        client_launch(
            Platform::Other,
            "/tmp/.mount_TurboDabc/turbodl-app",
            &appimage,
            false
        ),
        spec("/home/a/Apps/TurboDL.AppImage", &["--hidden"])
    );
}

#[test]
fn starts_the_deb_by_its_executable() {
    assert_eq!(
        client_launch(
            Platform::Other,
            "/opt/TurboDL/turbodl-app",
            &env(&[]),
            false
        ),
        spec("/opt/TurboDL/turbodl-app", &["--hidden"])
    );
}

#[test]
fn starts_a_headless_app_headless_by_the_same_rules_and_never_with_a_port() {
    let exe = r"C:\Apps\turbodl-app.exe";
    assert_eq!(
        client_launch(Platform::Windows, exe, &env(&[]), true),
        spec(exe, &["--headless"])
    );
    assert_eq!(
        client_launch(
            Platform::MacOs,
            "/Applications/TurboDL.app/Contents/MacOS/turbodl-app",
            &env(&[]),
            true
        ),
        spec(
            "open",
            &[
                "-g",
                "-a",
                "/Applications/TurboDL.app",
                "--args",
                "--headless"
            ]
        )
    );
    let appimage = env(&[
        ("APPIMAGE", "/home/a/TurboDL.AppImage"),
        ("APPDIR", "/tmp/.mount_x"),
    ]);
    assert_eq!(
        client_launch(
            Platform::Other,
            "/tmp/.mount_x/turbodl-app",
            &appimage,
            true
        ),
        spec("/home/a/TurboDL.AppImage", &["--headless"])
    );
    assert_eq!(
        client_launch(Platform::Other, "/opt/t/turbodl-app", &env(&[]), true),
        spec("/opt/t/turbodl-app", &["--headless"])
    );
}

#[test]
fn the_hidden_client_launch_is_the_native_hosts_launch() {
    let appimage = env(&[("APPIMAGE", "/a/T.AppImage"), ("APPDIR", "/tmp/.mount_q")]);
    for (platform, exe, env) in [
        (Platform::Windows, r"D:\t\turbodl-app.exe", env(&[])),
        (Platform::MacOs, "/A/T.app/Contents/MacOS/t", env(&[])),
        (Platform::MacOs, "/usr/local/bin/turbodl-app", env(&[])),
        (Platform::Other, "/tmp/.mount_q/turbodl-app", appimage),
    ] {
        assert_eq!(
            client_launch(platform, exe, &env, false),
            launch_spec(platform, exe, &env)
        );
    }
}

// ---- the data folder ----

/// The Electron app's folder name for release builds; debug builds (`cargo run`, the tests' binaries) have their own
/// (D11), so a dev run never takes the installed app's data, lock or port settings.
#[test]
fn the_folder_is_turbodl_and_debug_builds_have_their_own() {
    assert_eq!(dir_name(false), "TurboDL");
    assert_eq!(dir_name(true), "TurboDL-dev");
    assert_eq!(DATA_DIR_NAME, "TurboDL");
    assert_eq!(DEV_DATA_DIR_NAME, "TurboDL-dev");
}

/// The config dir, as Electron's `userData` (`%APPDATA%`, `~/Library/Application Support`, and on Linux
/// `$XDG_CONFIG_HOME` or `~/.config`, which the Python client and the GE75 bot's mount expect).
#[test]
fn the_folder_lives_where_electron_keeps_its_user_data() {
    let root = default_data_root().expect("a config dir");
    #[cfg(windows)]
    assert_eq!(root, PathBuf::from(std::env::var_os("APPDATA").unwrap()));
    #[cfg(unix)]
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    #[cfg(target_os = "macos")]
    assert_eq!(root, home.join("Library").join("Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // GE75's bot mounts ~/.config/TurboDL; an absolute $XDG_CONFIG_HOME wins, a relative one is ignored
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute());
        assert_eq!(root, xdg.unwrap_or_else(|| home.join(".config")));
    }
}

#[test]
fn the_data_folder_is_turbodl_user_data_else_this_builds_own() {
    let name = dir_name(cfg!(debug_assertions));
    let base = PathBuf::from("base");
    assert_eq!(
        user_data_dir_from(Some(OsString::from("custom")), Some(base.clone())),
        PathBuf::from("custom")
    );
    assert_eq!(
        user_data_dir_from(None, Some(base.clone())),
        base.join(name)
    );
    // an empty variable is unset
    assert_eq!(
        user_data_dir_from(Some(OsString::new()), Some(base.clone())),
        base.join(name)
    );
    // no config dir on this system: the temp folder
    assert_eq!(
        user_data_dir_from(None, None),
        std::env::temp_dir().join(name)
    );
}

/// A client started the app with `TURBODL_USER_DATA` naming the app's own folder: that is the normal app, not a test
/// run with its own folder.
#[test]
fn only_a_turbodl_user_data_naming_another_folder_is_another_data_folder() {
    let name = dir_name(cfg!(debug_assertions));
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("data");
    std::fs::create_dir_all(base.join(name)).unwrap();
    let other = |var: Option<&std::ffi::OsStr>| {
        other_user_data(var.map(OsString::from), Some(base.clone()))
    };
    assert!(!other(None));
    assert!(!other(Some("".as_ref())));
    assert!(!other(Some(base.join(name).as_os_str())));
    // the same folder spelt otherwise
    assert!(!other(Some(base.join(".").join(name).as_os_str())));
    let mut slash = base.join(name).into_os_string();
    slash.push(std::path::MAIN_SEPARATOR_STR);
    assert!(!other(Some(&slash)));
    assert!(other(Some(root.path().join("t").as_os_str())));
    assert!(other(Some(base.as_os_str())));
    // not there yet: compared as written
    assert!(!other_user_data(
        Some(OsString::from(base.join("gone").join(name))),
        Some(base.join("gone"))
    ));
    assert!(other_user_data(
        Some(OsString::from(base.join("gone").join("x"))),
        Some(base.join("gone"))
    ));
    // Windows paths ignore case
    #[cfg(windows)]
    assert!(!other(Some(base.join(name.to_uppercase()).as_os_str())));
}

/// A debug build pointed at the installed app's folder is a run with a folder of its own (no keyring, no login item,
/// no native host or command install): only a release build is the installed app there.
#[test]
fn a_debug_build_on_the_installed_apps_folder_is_another_data_folder() {
    let root = tempfile::tempdir().unwrap();
    let release = root.path().join(DATA_DIR_NAME);
    std::fs::create_dir_all(&release).unwrap();
    assert_eq!(
        other_user_data(
            Some(release.into_os_string()),
            Some(root.path().to_path_buf())
        ),
        cfg!(debug_assertions)
    );
}

/// The app a client starts gets a session of its own (TS `detached: true`, Python `start_new_session`): it leaves the
/// shell's session and terminal behind.
#[cfg(target_os = "linux")]
#[test]
fn starts_the_app_in_a_session_of_its_own() {
    use turbodl_core::launch::{Spawner, SystemSpawner, system_env};
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("sid");
    let spec = ApiLaunch {
        file: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            format!(
                "echo $$ $(ps -o sid= -p $$) > '{}.tmp' && mv '{0}.tmp' '{0}'",
                out.display()
            ),
        ],
    };
    SystemSpawner.spawn(&spec, &system_env()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !out.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the child never wrote"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let text = std::fs::read_to_string(&out).unwrap();
    let ids: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(ids.len(), 2, "{text:?}");
    assert_eq!(ids[0], ids[1], "pid and session id");
}
