//! Launch at login (`apps/desktop/test/autostart.test.ts`, plus the Windows Run value and the
//! macOS LaunchAgent Electron's `setLoginItemSettings` makes) under TurboDL's identity. Every
//! test writes to an injected place: a temp folder, or on Windows a temp key under
//! `HKCU\Software\TurboDL-rust-test-<uuid>`, deleted afterwards. The real Run key is never touched.

use std::path::{Path, PathBuf};

use turbodl_app::autostart::{
    Autostart, DESKTOP_FILE, LAUNCH_AGENT_LABEL, Launch, LaunchAtLogin, NAME, RUN_KEY, RUN_VALUE,
    Target, app_file, apply, desktop_entry, desktop_entry_file, desktop_exec_arg, launch_agent,
    launch_agent_file, run_command, system_target,
};

fn launch(exe: &str) -> Launch {
    Launch {
        exe: PathBuf::from(exe),
        args: vec!["--hidden".to_string()],
    }
}

#[test]
fn the_entries_carry_turbodls_identity() {
    assert_eq!(NAME, "TurboDL");
    assert_eq!(RUN_VALUE, "TurboDL");
    assert_eq!(RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
    assert_eq!(LAUNCH_AGENT_LABEL, "com.turbodl.app");
    assert_eq!(DESKTOP_FILE, "turbodl.desktop");
}

#[test]
fn the_launch_is_this_exe_started_hidden() {
    let l = Launch::current().unwrap();
    assert_eq!(l.exe, std::env::current_exe().unwrap());
    assert_eq!(l.args, ["--hidden"]);
}

#[test]
fn an_appimage_starts_from_its_file_not_its_mount() {
    // `appLocation`: the AppImage when the exe runs from its mount
    let exe = Path::new("/tmp/.mount_TurbXYZ/turbodl-app");
    assert_eq!(
        app_file(
            exe,
            Some("/home/a/TurboDL.AppImage"),
            Some("/tmp/.mount_TurbXYZ")
        ),
        if cfg!(target_os = "linux") {
            PathBuf::from("/home/a/TurboDL.AppImage")
        } else {
            exe.to_path_buf()
        }
    );
    assert_eq!(
        app_file(
            exe,
            Some("/home/a/TurboDL.AppImage"),
            Some("/tmp/.mount_Other")
        ),
        exe
    );
    assert_eq!(app_file(exe, None, Some("/tmp/.mount_TurbXYZ")), exe);
    assert_eq!(app_file(exe, Some("/home/a/T.AppImage"), None), exe);
}

#[test]
fn the_system_target_is_turbodls() {
    let target = system_target(Path::new("/home/a"), None);
    if cfg!(windows) {
        assert_eq!(
            target,
            Target::RunValue {
                key: RUN_KEY.to_string(),
                value: RUN_VALUE.to_string()
            }
        );
    } else if cfg!(target_os = "macos") {
        assert_eq!(
            target,
            Target::LaunchAgent(PathBuf::from(
                "/home/a/Library/LaunchAgents/com.turbodl.app.plist"
            ))
        );
    } else {
        assert_eq!(
            target,
            Target::DesktopEntry(
                Path::new("/home/a")
                    .join(".config")
                    .join("autostart")
                    .join("turbodl.desktop")
            )
        );
    }
}

#[test]
fn the_run_value_starts_the_exe_hidden() {
    assert_eq!(
        run_command(&launch(r"C:\Program Files\TurboDL\turbodl-app.exe")),
        r#""C:\Program Files\TurboDL\turbodl-app.exe" --hidden"#
    );
}

// --- autostart.test.ts ---

#[test]
fn quotes_exec_arguments_as_the_desktop_entry_spec_asks() {
    for (arg, text) in [
        ("/opt/TurboDL/turbodl-app", "/opt/TurboDL/turbodl-app"),
        ("--hidden", "--hidden"),
        (
            "/home/a/My Apps/TurboDL.AppImage",
            r#""/home/a/My Apps/TurboDL.AppImage""#,
        ),
        (
            "/home/a/O'Neil/T.AppImage",
            r#""/home/a/O'Neil/T.AppImage""#,
        ),
        ("/home/a/$HOME/T", r#""/home/a/\\$HOME/T""#),
        (r#"/home/a/say "hi"/T"#, r#""/home/a/say \\"hi\\"/T""#),
        ("/home/a/100%/T", r#""/home/a/100%%/T""#),
        (r"/home/a/back\slash/T", r#""/home/a/back\\\\slash/T""#),
    ] {
        assert_eq!(desktop_exec_arg(arg), text, "{arg}");
    }
}

#[test]
fn writes_an_entry_that_starts_turbodl_hidden_skipped_once_its_file_is_gone() {
    assert_eq!(
        desktop_entry(&launch("/home/a/My Apps/TurboDL.AppImage")),
        [
            "[Desktop Entry]",
            "Type=Application",
            "Name=TurboDL",
            "Comment=Starts TurboDL in the background",
            r#"Exec="/home/a/My Apps/TurboDL.AppImage" --hidden"#,
            "TryExec=/home/a/My Apps/TurboDL.AppImage",
            "Terminal=false",
            "X-GNOME-Autostart-enabled=true",
            "",
        ]
        .join("\n")
    );
}

#[test]
fn writes_rewrites_and_removes_the_entry() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir
        .path()
        .join("config")
        .join("autostart")
        .join(DESKTOP_FILE);
    let target = Target::DesktopEntry(file.clone());
    apply(&target, true, &launch("/opt/a")).unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        desktop_entry(&launch("/opt/a"))
    );
    apply(&target, true, &launch("/opt/b")).unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("Exec=/opt/b --hidden\n")
    );
    apply(&target, false, &launch("/opt/b")).unwrap();
    assert!(!file.exists());
    apply(&target, false, &launch("/opt/b")).unwrap();
}

#[test]
fn lives_in_xdg_config_home_autostart() {
    assert_eq!(
        desktop_entry_file(Some("/x".as_ref()), Path::new("/h")),
        Path::new("/x").join("autostart").join(DESKTOP_FILE)
    );
    // `env.XDG_CONFIG_HOME || …`: unset or empty
    for unset in [None, Some("".as_ref())] {
        assert_eq!(
            desktop_entry_file(unset, Path::new("/h")),
            Path::new("/h")
                .join(".config")
                .join("autostart")
                .join(DESKTOP_FILE)
        );
    }
}

// --- macOS LaunchAgent ---

#[test]
fn the_launch_agent_runs_the_exe_hidden_at_login() {
    assert_eq!(
        launch_agent_file(Path::new("/Users/a")),
        Path::new("/Users/a")
            .join("Library")
            .join("LaunchAgents")
            .join("com.turbodl.app.plist")
    );
    assert_eq!(
        launch_agent(&launch("/Applications/Tom & Jerry's <Apps>/TurboDL")),
        [
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
            r#"<plist version="1.0">"#,
            "<dict>",
            "  <key>Label</key>",
            "  <string>com.turbodl.app</string>",
            "  <key>ProgramArguments</key>",
            "  <array>",
            "    <string>/Applications/Tom &amp; Jerry&apos;s &lt;Apps&gt;/TurboDL</string>",
            "    <string>--hidden</string>",
            "  </array>",
            "  <key>RunAtLoad</key>",
            "  <true/>",
            "</dict>",
            "</plist>",
            "",
        ]
        .join("\n")
    );
}

#[test]
fn writes_and_removes_the_launch_agent() {
    let dir = tempfile::tempdir().unwrap();
    let file = launch_agent_file(dir.path());
    let target = Target::LaunchAgent(file.clone());
    apply(
        &target,
        true,
        &launch("/Applications/TurboDL.app/Contents/MacOS/TurboDL"),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        launch_agent(&launch("/Applications/TurboDL.app/Contents/MacOS/TurboDL"))
    );
    apply(&target, false, &launch("/x")).unwrap();
    assert!(!file.exists());
    apply(&target, false, &launch("/x")).unwrap();
}

#[test]
fn every_entry_is_refreshed_at_start() {
    // TS rewrites the Linux entry on every start (a moved AppImage); here every OS does, as the
    // exe moved at the switch from the Electron app (and an installer can move it again)
    let item = |target| Autostart {
        target,
        launch: launch("/a"),
    };
    assert!(item(Target::DesktopEntry(PathBuf::from("/x"))).refresh_at_start());
    assert!(item(Target::LaunchAgent(PathBuf::from("/x"))).refresh_at_start());
    assert!(
        item(Target::RunValue {
            key: "k".into(),
            value: "v".into()
        })
        .refresh_at_start()
    );
}

// --- Windows Run value, in a temp key ---

#[cfg(windows)]
mod registry {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    use super::*;

    /// `HKCU\Software\TurboDL-rust-test-<uuid>`, deleted when dropped (a failing test too).
    struct TempKey(String);

    impl TempKey {
        fn new() -> Self {
            TempKey(format!(
                r"Software\TurboDL-rust-test-{}",
                uuid::Uuid::new_v4()
            ))
        }

        fn value(&self, name: &str) -> std::io::Result<String> {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(&self.0)?
                .get_value(name)
        }

        fn exists(&self) -> bool {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(&self.0)
                .is_ok()
        }
    }

    impl Drop for TempKey {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    #[test]
    fn writes_rewrites_and_removes_the_run_value() {
        let key = TempKey::new();
        let target = Target::RunValue {
            key: key.0.clone(),
            value: RUN_VALUE.to_string(),
        };
        // switching it off where there is nothing creates nothing
        apply(&target, false, &launch(r"C:\a\turbodl-app.exe")).unwrap();
        assert!(!key.exists());
        apply(&target, true, &launch(r"C:\a\turbodl-app.exe")).unwrap();
        assert_eq!(
            key.value(RUN_VALUE).unwrap(),
            r#""C:\a\turbodl-app.exe" --hidden"#
        );
        apply(&target, true, &launch(r"D:\b c\turbodl-app.exe")).unwrap();
        assert_eq!(
            key.value(RUN_VALUE).unwrap(),
            r#""D:\b c\turbodl-app.exe" --hidden"#
        );
        apply(&target, false, &launch(r"D:\b c\turbodl-app.exe")).unwrap();
        assert_eq!(
            key.value(RUN_VALUE).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        apply(&target, false, &launch(r"D:\b c\turbodl-app.exe")).unwrap();
    }

    #[test]
    fn other_values_of_the_key_stay() {
        let key = TempKey::new();
        let (k, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&key.0)
            .unwrap();
        k.set_value(
            "electron.app.TurboDL",
            &r#""C:\electron\TurboDL.exe" --hidden"#,
        )
        .unwrap();
        let target = Target::RunValue {
            key: key.0.clone(),
            value: RUN_VALUE.to_string(),
        };
        apply(&target, true, &launch(r"C:\a\turbodl-app.exe")).unwrap();
        apply(&target, false, &launch(r"C:\a\turbodl-app.exe")).unwrap();
        assert_eq!(
            key.value("electron.app.TurboDL").unwrap(),
            r#""C:\electron\TurboDL.exe" --hidden"#
        );
    }

    #[test]
    fn the_item_applies_to_its_target() {
        let key = TempKey::new();
        let item = Autostart {
            target: Target::RunValue {
                key: key.0.clone(),
                value: RUN_VALUE.to_string(),
            },
            launch: launch(r"C:\a\turbodl-app.exe"),
        };
        item.apply(true).unwrap();
        assert_eq!(
            key.value(RUN_VALUE).unwrap(),
            r#""C:\a\turbodl-app.exe" --hidden"#
        );
        item.apply(false).unwrap();
        assert!(key.value(RUN_VALUE).is_err());
    }
}
