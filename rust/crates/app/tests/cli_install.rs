//! Putting `turbodl` on the PATH: a port of `apps/desktop/test/cli-install.test.ts` against fakes. Nothing here
//! reads or writes the real registry, the real PATH, `/usr/local/bin` or `~/.local/bin`: every system call goes
//! through a [`CliSystem`] fake, and the command copy goes to temp folders.
//!
//! The TS launcher cases (`turbodl.cfg`, the macOS/Linux shell script and the AppImage copy, its exit 5 when the
//! app is gone) have no counterpart: the Rust command is a standalone binary, copied as it is (map D4); "TurboDL is
//! not installed any more." is the command's own answer (`tests/cli_bin.rs`). `parseUserPath`'s PowerShell base64
//! is replaced by [`decode_user_path`] on the registry's raw value.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use turbodl_app::cli_install::{
    self, COMMAND_FILE, CliDeps, CliError, CliStatus, CliSystem, RegKind, UserPath, cli_status,
    decode_user_path, encode_user_path, install_cli, remove_cli, run, with_entry, without_entry,
    write_cli_command,
};
use turbodl_core::launch::Platform;

// ---- write_cli_command (TS writeCliLauncher) ----

#[test]
fn copies_the_command_into_the_bin_folder_of_the_data_folder() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src-turbodl");
    std::fs::write(&source, "EXE-1").unwrap();
    let data = dir.path().join("data");
    let written = write_cli_command(&source, &data).unwrap();
    assert_eq!(written.bin_dir, data.join("bin"));
    assert_eq!(written.command, data.join("bin").join(COMMAND_FILE));
    assert_eq!(
        COMMAND_FILE,
        if cfg!(windows) {
            "turbodl.exe"
        } else {
            "turbodl"
        }
    );
    assert_eq!(std::fs::read_to_string(&written.command).unwrap(), "EXE-1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&written.command)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }
}

#[test]
fn copies_the_command_only_when_it_changed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src-turbodl");
    std::fs::write(&source, "EXE-1").unwrap();
    let data = dir.path().join("data");
    let command = write_cli_command(&source, &data).unwrap().command;
    // an unchanged command is left alone: mark it old and see that the time stays
    let old = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&command)
        .unwrap()
        .set_modified(old)
        .unwrap();
    write_cli_command(&source, &data).unwrap();
    let kept = std::fs::metadata(&command).unwrap().modified().unwrap();
    let drift = kept.duration_since(old).unwrap_or_else(|e| e.duration());
    assert!(drift < Duration::from_secs(2), "rewritten: {drift:?}");
    std::fs::write(&source, "EXE-2").unwrap();
    write_cli_command(&source, &data).unwrap();
    assert_eq!(std::fs::read_to_string(&command).unwrap(), "EXE-2");
}

#[test]
fn reports_a_command_that_cannot_be_copied_when_there_is_no_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let err = write_cli_command(&dir.path().join("missing"), &dir.path().join("data")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

/// A running `turbodl.exe` keeps its file locked: the old copy stays (TS: EBUSY/EPERM with one there).
#[cfg(windows)]
#[test]
fn keeps_working_when_the_old_command_cannot_be_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src.exe");
    std::fs::write(&source, "EXE-1").unwrap();
    let bin = dir.path().join("data").join("bin");
    // a copy onto a folder fails with access denied, as onto a running exe
    std::fs::create_dir_all(bin.join(COMMAND_FILE)).unwrap();
    let written = write_cli_command(&source, &dir.path().join("data")).unwrap();
    assert!(written.command.is_dir());
}

/// A running `turbodl` can be replaced: writing into it fails with "text file busy" on the kernels that still refuse
/// it, so the new copy is renamed over it, and nothing is left beside it. (`/bin/sleep` and `/bin/echo` are at the
/// same path on Linux and macOS.)
#[cfg(unix)]
#[test]
fn replaces_a_running_command() {
    /// Kills the running copy however the test ends.
    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let source = dir.path().join("src-turbodl");
    std::fs::copy("/bin/sleep", &source).unwrap();
    let command = write_cli_command(&source, &data).unwrap().command;
    let running = Running(
        std::process::Command::new(&command)
            .arg("30")
            .spawn()
            .unwrap(),
    );
    std::fs::copy("/bin/echo", &source).unwrap();
    let replaced = write_cli_command(&source, &data);
    drop(running);
    replaced.unwrap();
    assert_eq!(
        std::fs::read(&command).unwrap(),
        std::fs::read("/bin/echo").unwrap()
    );
    assert_eq!(read_dir_names(&data.join("bin")), [COMMAND_FILE]);
}

#[cfg(unix)]
fn read_dir_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

// ---- with_entry / without_entry ----

const WIN_BIN: &str = r"C:\Users\x\AppData\Roaming\TurboDL\bin";

#[test]
fn appends_to_an_empty_path() {
    assert_eq!(with_entry("", WIN_BIN), WIN_BIN);
}

#[test]
fn ignores_a_trailing_semicolon() {
    assert_eq!(
        with_entry(r"C:\a;C:\b;", WIN_BIN),
        format!(r"C:\a;C:\b;{WIN_BIN}")
    );
}

#[test]
fn keeps_an_entry_that_is_already_there_in_another_case_or_with_a_trailing_backslash() {
    let upper = format!(r"C:\a;{}", WIN_BIN.to_uppercase());
    assert_eq!(with_entry(&upper, WIN_BIN), upper);
    let slash = format!(r"C:\a;{WIN_BIN}\");
    assert_eq!(with_entry(&slash, WIN_BIN), slash);
}

#[test]
fn keeps_var_entries_and_the_order_of_the_others() {
    assert_eq!(
        with_entry(r"%USERPROFILE%\bin;C:\z;C:\a", WIN_BIN),
        format!(r"%USERPROFILE%\bin;C:\z;C:\a;{WIN_BIN}")
    );
}

#[test]
fn removes_only_our_entry_in_any_spelling() {
    assert_eq!(
        without_entry(
            &format!(
                r"%USERPROFILE%\bin;{WIN_BIN};C:\a;{}\",
                WIN_BIN.to_lowercase()
            ),
            WIN_BIN
        ),
        r"%USERPROFILE%\bin;C:\a"
    );
    assert_eq!(without_entry(WIN_BIN, WIN_BIN), "");
}

// ---- decode_user_path (TS parseUserPath, on the registry's raw value) ----

const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_BINARY: u32 = 3;

fn utf16(text: &str, nul: bool) -> Vec<u8> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    if nul {
        units.push(0);
    }
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

fn path_of(kind: RegKind, value: &str) -> UserPath {
    UserPath {
        kind,
        value: value.to_string(),
    }
}

#[test]
fn reads_an_expandable_value_with_non_ascii_characters_and_spaces() {
    let value = r"%USERPROFILE%\çğıİşö;C:\Program Files\x";
    assert_eq!(
        decode_user_path(REG_EXPAND_SZ, &utf16(value, true)),
        Some(path_of(RegKind::ExpandSz, value))
    );
}

#[test]
fn reads_a_plain_string_with_or_without_its_nul() {
    for nul in [true, false] {
        assert_eq!(
            decode_user_path(REG_SZ, &utf16(r"C:\a;C:\b", nul)),
            Some(path_of(RegKind::Sz, r"C:\a;C:\b"))
        );
    }
}

#[test]
fn reads_an_empty_value() {
    assert_eq!(
        decode_user_path(REG_SZ, &utf16("", true)),
        Some(path_of(RegKind::Sz, ""))
    );
    assert_eq!(
        decode_user_path(REG_SZ, &[]),
        Some(path_of(RegKind::Sz, ""))
    );
}

#[test]
fn answers_none_for_anything_else() {
    // another type, half a character, a lone surrogate: never written back as something else
    assert_eq!(decode_user_path(REG_BINARY, &utf16("x", true)), None);
    assert_eq!(decode_user_path(REG_SZ, &[0x41, 0x00, 0x42]), None);
    assert_eq!(decode_user_path(REG_SZ, &[0x00, 0xd8, 0x41, 0x00]), None);
}

#[test]
fn writes_the_value_back_as_utf16_with_its_nul_and_type() {
    let value = r"%USERPROFILE%\çğ;C:\a";
    let (kind, bytes) = encode_user_path(&path_of(RegKind::ExpandSz, value));
    assert_eq!((kind, bytes.clone()), (REG_EXPAND_SZ, utf16(value, true)));
    assert_eq!(
        decode_user_path(kind, &bytes),
        Some(path_of(RegKind::ExpandSz, value))
    );
    assert_eq!(encode_user_path(&path_of(RegKind::Sz, "")).0, REG_SZ);
}

// ---- the fake system (TS `fake()`) ----

type Answer = Box<dyn Fn() -> Result<(), CliError> + Send + Sync>;

struct Fake {
    path: Mutex<Option<UserPath>>,
    /// The read fails with this (TS: PowerShell rejects or prints garbage).
    unreadable: bool,
    writes: Mutex<Vec<UserPath>>,
    events: Mutex<Vec<&'static str>>,
    write_answer: Option<Answer>,
    broadcast_fails: bool,
    admin: Mutex<Vec<String>>,
    admin_answer: Option<Answer>,
    link_target: Option<String>,
    exists: bool,
    links: Mutex<Vec<(String, String)>>,
    unlinks: Mutex<Vec<String>>,
    symlink_error: Option<String>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            path: Mutex::new(Some(path_of(
                RegKind::ExpandSz,
                r"%USERPROFILE%\bin;C:\Tools",
            ))),
            unreadable: false,
            writes: Mutex::default(),
            events: Mutex::default(),
            write_answer: None,
            broadcast_fails: false,
            admin: Mutex::default(),
            admin_answer: None,
            link_target: None,
            exists: false,
            links: Mutex::default(),
            unlinks: Mutex::default(),
            symlink_error: None,
        }
    }
}

impl CliSystem for Fake {
    fn read_user_path(&self) -> Result<Option<UserPath>, String> {
        if self.unreadable {
            return Err("boom".to_string());
        }
        Ok(self.path.lock().unwrap().clone())
    }

    fn write_user_path(&self, path: &UserPath) -> Result<(), CliError> {
        if let Some(answer) = &self.write_answer {
            answer()?;
        }
        self.writes.lock().unwrap().push(path.clone());
        *self.path.lock().unwrap() = Some(path.clone());
        self.events.lock().unwrap().push("add");
        Ok(())
    }

    fn broadcast(&self) -> Result<(), String> {
        if self.broadcast_fails {
            return Err("no broadcast".to_string());
        }
        self.events.lock().unwrap().push("broadcast");
        Ok(())
    }

    fn run_admin(&self, command: &str) -> Result<(), CliError> {
        if let Some(answer) = &self.admin_answer {
            answer()?;
        }
        self.admin.lock().unwrap().push(command.to_string());
        Ok(())
    }

    fn link_target(&self, _file: &str) -> Option<String> {
        self.link_target.clone()
    }

    fn exists(&self, _file: &str) -> bool {
        self.exists
    }

    fn symlink(&self, target: &str, file: &str) -> std::io::Result<()> {
        if let Some(message) = &self.symlink_error {
            return Err(std::io::Error::other(message.clone()));
        }
        self.links
            .lock()
            .unwrap()
            .push((target.to_string(), file.to_string()));
        Ok(())
    }

    fn unlink(&self, file: &str) -> std::io::Result<()> {
        self.unlinks.lock().unwrap().push(file.to_string());
        Ok(())
    }
}

impl Fake {
    fn writes(&self) -> Vec<UserPath> {
        self.writes.lock().unwrap().clone()
    }
    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
    fn value(&self) -> Option<UserPath> {
        self.path.lock().unwrap().clone()
    }
    fn admin(&self) -> Vec<String> {
        self.admin.lock().unwrap().clone()
    }
    fn links(&self) -> Vec<(String, String)> {
        self.links.lock().unwrap().clone()
    }
    fn unlinks(&self) -> Vec<String> {
        self.unlinks.lock().unwrap().clone()
    }
}

fn deps(platform: Platform, user_data_dir: &str, fake: &Arc<Fake>) -> CliDeps {
    CliDeps {
        platform,
        user_data_dir: user_data_dir.to_string(),
        supported: true,
        home_dir: "/home/a".to_string(),
        path_env: String::new(),
        system: fake.clone(),
    }
}

const WIN_DATA: &str = r"C:\Users\x\AppData\Roaming\TurboDL";

fn windows(fake: Fake) -> (CliDeps, Arc<Fake>) {
    let fake = Arc::new(fake);
    (deps(Platform::Windows, WIN_DATA, &fake), fake)
}

fn ok() -> Result<(), String> {
    Ok(())
}

// ---- Windows PATH ----

#[test]
fn adds_the_folder_to_the_user_path_once_keeping_its_type_and_unexpanded_entries_then_tells_running_programs()
 {
    let (d, f) = windows(Fake::default());
    assert_eq!(install_cli(&d), ok());
    assert_eq!(
        f.writes(),
        [path_of(
            RegKind::ExpandSz,
            &format!(r"%USERPROFILE%\bin;C:\Tools;{WIN_BIN}")
        )]
    );
    assert_eq!(f.events(), ["add", "broadcast"]);
    assert_eq!(install_cli(&d), ok());
    assert_eq!(f.writes().len(), 1);
}

#[test]
fn keeps_reg_sz_as_reg_sz() {
    let (d, f) = windows(Fake {
        path: Mutex::new(Some(path_of(RegKind::Sz, r"C:\a"))),
        ..Fake::default()
    });
    install_cli(&d).unwrap();
    assert_eq!(f.value().unwrap().kind, RegKind::Sz);
}

#[test]
fn creates_the_path_value_as_reg_expand_sz_when_there_is_none() {
    let (d, f) = windows(Fake {
        path: Mutex::new(None),
        ..Fake::default()
    });
    assert_eq!(install_cli(&d), ok());
    assert_eq!(f.writes(), [path_of(RegKind::ExpandSz, WIN_BIN)]);
}

#[test]
fn removes_only_its_own_entry() {
    let (d, f) = windows(Fake {
        path: Mutex::new(Some(path_of(
            RegKind::ExpandSz,
            &format!(r"%USERPROFILE%\bin;{WIN_BIN};C:\Tools"),
        ))),
        ..Fake::default()
    });
    assert_eq!(remove_cli(&d), ok());
    assert_eq!(
        f.value(),
        Some(path_of(RegKind::ExpandSz, r"%USERPROFILE%\bin;C:\Tools"))
    );
    assert_eq!(f.events(), ["add", "broadcast"]);
}

#[test]
fn reports_installed_from_the_path() {
    let status = |fake: Fake| cli_status(&windows(fake).0);
    let not = CliStatus {
        supported: true,
        installed: false,
        location: WIN_BIN.to_string(),
        on_path: None,
    };
    assert_eq!(status(Fake::default()), not);
    assert_eq!(
        status(Fake {
            path: Mutex::new(Some(path_of(RegKind::Sz, &format!(r"C:\a;{WIN_BIN}\")))),
            ..Fake::default()
        }),
        CliStatus {
            installed: true,
            ..not.clone()
        }
    );
    assert_eq!(
        status(Fake {
            path: Mutex::new(None),
            ..Fake::default()
        }),
        not
    );
}

// ---- an unreadable PATH ----

const UNREADABLE: &str = "Couldn't read your PATH; nothing was changed.";

#[test]
fn writes_nothing_when_the_read_fails() {
    let (d, f) = windows(Fake {
        unreadable: true,
        ..Fake::default()
    });
    assert_eq!(install_cli(&d), Err(UNREADABLE.to_string()));
    assert_eq!(remove_cli(&d), Err(UNREADABLE.to_string()));
    assert!(f.writes().is_empty());
    assert!(f.events().is_empty());
    assert_eq!(
        cli_status(&d),
        CliStatus {
            supported: true,
            installed: false,
            location: WIN_BIN.to_string(),
            on_path: None,
        }
    );
}

#[test]
fn keeps_non_ascii_entries_as_they_were_read() {
    let (d, f) = windows(Fake {
        path: Mutex::new(Some(path_of(
            RegKind::ExpandSz,
            r"%USERPROFILE%\çğıİşö;C:\plain",
        ))),
        ..Fake::default()
    });
    install_cli(&d).unwrap();
    assert_eq!(
        f.value().unwrap().value,
        format!(r"%USERPROFILE%\çğıİşö;C:\plain;{WIN_BIN}")
    );
}

#[test]
fn removing_with_no_entry_of_ours_changes_nothing_even_with_empty_segments() {
    let (d, f) = windows(Fake {
        path: Mutex::new(Some(path_of(RegKind::Sz, r"C:\a;;C:\b;"))),
        ..Fake::default()
    });
    assert_eq!(remove_cli(&d), ok());
    assert!(f.writes().is_empty());
    assert!(f.events().is_empty());
}

#[test]
fn answers_ok_when_only_the_broadcast_fails_the_path_did_change() {
    let (d, f) = windows(Fake {
        broadcast_fails: true,
        ..Fake::default()
    });
    assert_eq!(install_cli(&d), ok());
    assert_eq!(f.writes().len(), 1);
}

#[test]
fn shows_the_first_line_of_a_write_that_really_fails_not_the_path() {
    let (d, _) = windows(Fake {
        write_answer: Some(Box::new(|| {
            Err(CliError::Failed {
                stderr: "\r\nAccess is denied. (os error 5)\r\nmore".to_string(),
                message: "write".to_string(),
            })
        })),
        ..Fake::default()
    });
    assert_eq!(
        install_cli(&d),
        Err("Access is denied. (os error 5)".to_string())
    );
    let (d, _) = windows(Fake {
        write_answer: Some(Box::new(|| {
            Err(CliError::Failed {
                stderr: String::new(),
                message: "write".to_string(),
            })
        })),
        ..Fake::default()
    });
    assert_eq!(
        install_cli(&d),
        Err("Couldn't change your PATH.".to_string())
    );
}

#[test]
fn answers_a_command_that_takes_too_long() {
    let (d, _) = windows(Fake {
        write_answer: Some(Box::new(|| Err(CliError::TimedOut))),
        ..Fake::default()
    });
    assert_eq!(install_cli(&d), Err("Timed out.".to_string()));
}

// ---- run (TS `run`): a real, harmless command ----

#[test]
fn run_gives_the_real_stderr_of_a_command_that_fails() {
    // the built command with no link: exit 2, its usage line first on stderr
    let err = run(
        Path::new(env!("CARGO_BIN_EXE_turbodl")),
        &["get"],
        Duration::from_secs(30),
    )
    .unwrap_err();
    match err {
        CliError::Failed { stderr, .. } => assert_eq!(
            stderr,
            "turbodl: get needs at least one link\nRun turbodl --help.\n"
        ),
        other => panic!("{other:?}"),
    }
    let (d, _) = windows(Fake {
        write_answer: Some(Box::new(|| {
            run(
                Path::new(env!("CARGO_BIN_EXE_turbodl")),
                &["get"],
                Duration::from_secs(30),
            )
            .map(drop)
        })),
        ..Fake::default()
    });
    assert_eq!(
        install_cli(&d),
        Err("turbodl: get needs at least one link".to_string())
    );
}

#[test]
fn run_answers_what_it_printed() {
    let out = run(
        Path::new(env!("CARGO_BIN_EXE_turbodl")),
        &["--version"],
        Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(out, format!("turbodl {}\n", env!("CARGO_PKG_VERSION")));
}

#[test]
fn run_stops_a_command_that_takes_too_long() {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("ping", &["-n", "11", "127.0.0.1"])
    } else {
        ("sleep", &["10"])
    };
    let started = std::time::Instant::now();
    let err = run(Path::new(program), args, Duration::from_millis(300)).unwrap_err();
    assert!(matches!(err, CliError::TimedOut), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

// ---- macOS link ----

const MAC_DATA: &str = "/Users/x/Library/Application Support/TurboDL";
const MAC_OURS: &str = "/Users/x/Library/Application Support/TurboDL/bin/turbodl";
const MAC_LINK: &str = "/usr/local/bin/turbodl";

fn mac(fake: Fake) -> (CliDeps, Arc<Fake>) {
    let fake = Arc::new(fake);
    (deps(Platform::MacOs, MAC_DATA, &fake), fake)
}

fn mac_link(target: Option<&str>) -> (CliDeps, Arc<Fake>) {
    mac(Fake {
        link_target: target.map(str::to_string),
        ..Fake::default()
    })
}

#[test]
fn links_usr_local_bin_turbodl_behind_the_administrator_prompt_on_macos() {
    let (d, f) = mac_link(None);
    assert_eq!(install_cli(&d), ok());
    assert_eq!(
        f.admin(),
        [format!(
            "mkdir -p /usr/local/bin && ln -sf '{MAC_OURS}' /usr/local/bin/turbodl"
        )]
    );
    let status = |target| cli_status(&mac_link(target).0);
    assert_eq!(
        status(None),
        CliStatus {
            supported: true,
            installed: false,
            location: MAC_LINK.to_string(),
            on_path: None,
        }
    );
    assert_eq!(
        status(Some(MAC_OURS)),
        CliStatus {
            supported: true,
            installed: true,
            location: MAC_LINK.to_string(),
            on_path: None,
        }
    );
    let (d, g) = mac_link(Some(MAC_OURS));
    assert_eq!(remove_cli(&d), ok());
    assert_eq!(g.admin(), ["rm -f /usr/local/bin/turbodl"]);
}

#[test]
fn quotes_a_data_folder_with_a_quote_for_the_shell() {
    let fake = Arc::new(Fake::default());
    let d = deps(Platform::MacOs, "/Users/O'Neil/TurboDL", &fake);
    install_cli(&d).unwrap();
    assert_eq!(
        fake.admin(),
        [
            r"mkdir -p /usr/local/bin && ln -sf '/Users/O'\''Neil/TurboDL/bin/turbodl' /usr/local/bin/turbodl"
        ]
    );
}

#[test]
fn refuses_to_install_over_a_turbodl_that_is_not_ours() {
    let not_ours = Err("/usr/local/bin/turbodl belongs to another program.".to_string());
    let (other, of) = mac_link(Some("/opt/homebrew/bin/turbodl"));
    assert_eq!(install_cli(&other), not_ours);
    let (file, ff) = mac(Fake {
        exists: true,
        ..Fake::default()
    });
    assert_eq!(install_cli(&file), not_ours);
    assert!(of.admin().is_empty());
    assert!(ff.admin().is_empty());
    // our own link is simply relinked
    let (again, af) = mac_link(Some(MAC_OURS));
    assert_eq!(install_cli(&again), ok());
    assert_eq!(af.admin().len(), 1);
}

#[test]
fn refuses_to_remove_a_turbodl_that_points_elsewhere() {
    let (d, f) = mac_link(Some("/opt/homebrew/bin/turbodl"));
    assert_eq!(
        remove_cli(&d),
        Err("/usr/local/bin/turbodl belongs to another program.".to_string())
    );
    assert!(f.admin().is_empty());
}

#[test]
fn answers_a_cancelled_prompt() {
    let (d, _) = mac(Fake {
        admin_answer: Some(Box::new(|| {
            Err(CliError::Failed {
                stderr: "0:75: execution error: User canceled. (-128)\n".to_string(),
                message: "Command failed".to_string(),
            })
        })),
        ..Fake::default()
    });
    assert_eq!(install_cli(&d), Err("Cancelled.".to_string()));
}

#[test]
fn answers_the_first_line_of_a_prompt_that_fails_otherwise() {
    let failing = |stderr: &str| {
        let stderr = stderr.to_string();
        mac(Fake {
            admin_answer: Some(Box::new(move || {
                Err(CliError::Failed {
                    stderr: stderr.clone(),
                    message: "Command failed".to_string(),
                })
            })),
            ..Fake::default()
        })
        .0
    };
    assert_eq!(
        install_cli(&failing(
            "\nln: /usr/local/bin/turbodl: Read-only file system\nmore"
        )),
        Err("ln: /usr/local/bin/turbodl: Read-only file system".to_string())
    );
    assert_eq!(
        install_cli(&failing("")),
        Err("Couldn't change /usr/local/bin/turbodl.".to_string())
    );
    let (d, _) = mac(Fake {
        admin_answer: Some(Box::new(|| Err(CliError::TimedOut))),
        ..Fake::default()
    });
    assert_eq!(install_cli(&d), Err("Timed out.".to_string()));
}

// ---- Linux link ----

const LINUX_DATA: &str = "/home/a/.config/TurboDL";
const LINUX_OURS: &str = "/home/a/.config/TurboDL/bin/turbodl";
const LINUX_LINK: &str = "/home/a/.local/bin/turbodl";
const LINUX_NOT_OURS: &str = "~/.local/bin/turbodl belongs to another program.";

fn linux(fake: Fake, path_env: &str) -> (CliDeps, Arc<Fake>) {
    let fake = Arc::new(fake);
    let mut d = deps(Platform::Other, LINUX_DATA, &fake);
    d.path_env = path_env.to_string();
    (d, fake)
}

fn linux_link(target: Option<&str>, path_env: &str) -> (CliDeps, Arc<Fake>) {
    linux(
        Fake {
            link_target: target.map(str::to_string),
            ..Fake::default()
        },
        path_env,
    )
}

#[test]
fn links_local_bin_turbodl_to_the_command_without_a_password() {
    let (d, f) = linux(Fake::default(), "");
    assert_eq!(install_cli(&d), ok());
    assert_eq!(
        f.links(),
        [(LINUX_OURS.to_string(), LINUX_LINK.to_string())]
    );
    assert!(f.admin().is_empty());
}

#[test]
fn reports_installed_and_whether_local_bin_is_on_the_path() {
    assert_eq!(
        cli_status(&linux_link(Some(LINUX_OURS), "/usr/bin:/bin").0),
        CliStatus {
            supported: true,
            installed: true,
            location: LINUX_LINK.to_string(),
            on_path: Some(false),
        }
    );
    let on = cli_status(&linux_link(Some(LINUX_OURS), "/home/a/.local/bin/:/usr/bin").0);
    assert_eq!((on.installed, on.on_path), (true, Some(true)));
    let not = cli_status(&linux(Fake::default(), "").0);
    assert_eq!((not.installed, not.location.as_str()), (false, LINUX_LINK));
}

#[test]
fn refuses_to_install_over_or_remove_a_turbodl_that_is_not_ours() {
    let error = Err(LINUX_NOT_OURS.to_string());
    let (other, of) = linux_link(Some("/usr/local/bin/other"), "");
    let (file, ff) = linux(
        Fake {
            exists: true,
            ..Fake::default()
        },
        "",
    );
    assert_eq!(install_cli(&other), error);
    assert_eq!(install_cli(&file), error);
    assert_eq!(remove_cli(&other), error);
    assert!(of.links().is_empty());
    assert!(ff.links().is_empty());
    assert!(of.unlinks().is_empty());
}

#[test]
fn removes_only_its_own_link() {
    let (mine, mf) = linux_link(Some(LINUX_OURS), "");
    assert_eq!(remove_cli(&mine), ok());
    assert_eq!(mf.unlinks(), [LINUX_LINK]);
    let (none, nf) = linux(Fake::default(), "");
    assert_eq!(remove_cli(&none), ok());
    assert!(nf.unlinks().is_empty());
}

#[test]
fn answers_a_link_it_cant_make() {
    let (d, _) = linux(
        Fake {
            symlink_error: Some(
                "EACCES: permission denied, symlink 'x' -> 'y'\nsecond line".to_string(),
            ),
            ..Fake::default()
        },
        "",
    );
    assert_eq!(
        install_cli(&d),
        Err("EACCES: permission denied, symlink 'x' -> 'y'".to_string())
    );
}

// ---- outside the installed app ----

#[test]
fn answers_available_in_the_installed_app() {
    let fake = Arc::new(Fake::default());
    let mut d = deps(Platform::Windows, WIN_DATA, &fake);
    d.supported = false;
    assert_eq!(
        cli_status(&d),
        CliStatus {
            supported: false,
            installed: false,
            location: String::new(),
            on_path: None,
        }
    );
    let unavailable = Err("Available in the installed app.".to_string());
    assert_eq!(install_cli(&d), unavailable);
    assert_eq!(remove_cli(&d), unavailable);
    assert!(fake.writes().is_empty());
    assert!(fake.events().is_empty());
}

// ---- the system's deps ----

/// This machine's deps (what `main` gives an installed app, there with the real system, which only the binary can
/// build): supported, this OS, the data folder, `$HOME` and `$PATH`, and every call through the given system.
#[test]
fn this_machines_deps_are_supported_and_call_the_given_system() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let d = CliDeps::of_this_machine(dir.path(), fake.clone());
    assert!(d.supported);
    assert_eq!(d.platform, Platform::current());
    assert_eq!(d.user_data_dir, dir.path().to_string_lossy());
    assert_eq!(d.path_env, std::env::var("PATH").unwrap_or_default());
    assert_eq!(
        d.home_dir,
        dirs::home_dir()
            .map(|home| home.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    assert_eq!(install_cli(&d), Ok(()));
    assert!(
        !fake.events().is_empty() || !fake.links().is_empty() || !fake.admin().is_empty(),
        "the install went to the fake"
    );
}

#[test]
fn says_the_command_comes_with_the_installed_app() {
    assert_eq!(cli_install::UNAVAILABLE, "Available in the installed app.");
}

// ---- AppCore: what Settings asks ----

async fn core_with(
    cli_install: Option<CliDeps>,
) -> (tempfile::TempDir, Arc<turbodl_app::core::AppCore>) {
    use turbodl_app::core::{AppCore, AppPaths, StartOptions};
    let root = tempfile::tempdir().unwrap();
    let core = AppCore::start(
        AppPaths {
            data_dir: root.path().join("user"),
            downloads_dir: root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            cli_install,
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    (root, core)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_without_the_systems_deps_says_the_installed_app_has_it_and_touches_nothing() {
    let (_root, core) = core_with(None).await;
    assert_eq!(
        core.cli_status().await,
        CliStatus {
            supported: false,
            installed: false,
            location: String::new(),
            on_path: None,
        }
    );
    let unavailable = "Available in the installed app.".to_string();
    assert_eq!(core.change_cli(true).await.0, Err(unavailable.clone()));
    assert_eq!(core.change_cli(false).await.0, Err(unavailable));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_installs_and_removes_through_the_system_it_was_given() {
    let fake = Arc::new(Fake::default());
    let (_root, core) = core_with(Some(deps(Platform::Windows, WIN_DATA, &fake))).await;
    assert!(!core.cli_status().await.installed);
    let (result, status) = core.change_cli(true).await;
    assert_eq!(result, ok());
    assert!(status.installed);
    assert_eq!(fake.events(), ["add", "broadcast"]);
    let (result, status) = core.change_cli(false).await;
    assert_eq!(result, ok());
    assert!(!status.installed);
    assert_eq!(
        fake.value(),
        Some(path_of(RegKind::ExpandSz, r"%USERPROFILE%\bin;C:\Tools"))
    );
    core.shutdown().await.unwrap();
}
