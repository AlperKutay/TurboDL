//! The Settings dialog's form without a window (`SettingsModal.tsx`): what it shows from the
//! settings, and the patch Save sends — only the fields whose value changed, parsed as the TSX
//! does (`Number(...)`, the extension list split on spaces, commas and semicolons, the minimum
//! size in KB). Clamping and extension checks are core's `normalize_settings`, as in TS.

use std::path::{Path, PathBuf};

use serde_json::json;
use turbodl_app::ui::settings::{SaveRequest, SettingsForm, version_note};
use turbodl_core::settings::Settings;

fn settings() -> Settings {
    Settings {
        base_dir: "C:/dl/TurboDL-rust".to_string(),
        capture_extensions: vec!["zip".into(), "rar".into(), "mp4".into()],
        min_capture_size: 1500,
        ..Settings::defaults(Path::new("C:/dl"))
    }
}

fn patch(form: &mut SettingsForm) -> serde_json::Value {
    match form.save() {
        SaveRequest::Patch(patch) => patch,
        other => panic!("no patch: {other:?}"),
    }
}

#[test]
fn shows_the_settings_as_the_tsx_does() {
    let s = settings();
    let form = SettingsForm::new(&s);
    assert_eq!(form.base_dir, "C:/dl/TurboDL-rust");
    assert_eq!(form.max_connections, s.max_connections.to_string());
    assert_eq!(form.max_concurrent, s.max_concurrent.to_string());
    assert_eq!(form.extensions, "zip rar mp4");
    // Math.round(1500 / 1024)
    assert_eq!(form.min_kb, "1");
    assert_eq!(form.bridge_port, "47123");
    assert_eq!(form.confirm_before_download, s.confirm_before_download);
    assert_eq!(form.notify_on_complete, s.notify_on_complete);
    assert_eq!(form.capture_enabled, s.capture_enabled);
    assert_eq!(form.watch_clipboard, s.watch_clipboard);
    assert_eq!(form.launch_at_login, s.launch_at_login);
    assert_eq!(form.close_to_tray, s.close_to_tray);
    assert_eq!(form.instagram_by_account, s.instagram_by_account);
    assert_eq!(
        SettingsForm::new(&Settings {
            min_capture_size: 1536,
            ..settings()
        })
        .min_kb,
        "2"
    );
}

#[test]
fn the_install_box_shows_one_answer_at_a_time() {
    use turbodl_app::ui::settings::EXTENSION_PAGES;
    assert_eq!(
        EXTENSION_PAGES,
        [
            ("chrome://extensions", "(Chrome, Brave, Vivaldi, Arc)"),
            ("edge://extensions", "(Edge)"),
            ("opera://extensions", "(Opera)"),
        ]
    );
    let mut form = SettingsForm::new(&settings());
    assert!(form.install_result().is_none());
    assert!(form.start_install());
    assert!(form.is_installing());
    assert!(!form.start_install(), "one install at a time");
    form.installed(Err("Extension files not found.".into()));
    assert!(!form.is_installing());
    assert_eq!(
        form.install_result(),
        Some(&Err("Extension files not found.".to_string()))
    );
    // a new answer replaces the last, and installing changes no setting
    assert!(form.start_install());
    form.installed(Ok(PathBuf::from("C:/Documents/TurboDL Extension")));
    assert_eq!(
        form.install_result(),
        Some(&Ok(PathBuf::from("C:/Documents/TurboDL Extension")))
    );
    assert_eq!(form.save(), SaveRequest::Unchanged);
}

#[test]
fn an_untouched_form_changes_nothing() {
    // not even the 1500-byte minimum the KB field rounds
    let mut form = SettingsForm::new(&settings());
    assert_eq!(form.save(), SaveRequest::Unchanged);
}

#[test]
fn only_changed_fields_go_in_the_patch() {
    let mut form = SettingsForm::new(&settings());
    form.launch_at_login = true;
    form.close_to_tray = false;
    form.max_concurrent = "5".into();
    assert_eq!(
        patch(&mut form),
        json!({ "launchAtLogin": true, "closeToTray": false, "maxConcurrent": 5.0 })
    );
}

#[test]
fn instagram_by_account_is_sent_alone_when_only_it_changed() {
    let s = Settings {
        instagram_by_account: true,
        ..settings()
    };
    let mut form = SettingsForm::new(&s);
    assert!(form.instagram_by_account);
    form.instagram_by_account = false;
    assert_eq!(patch(&mut form), json!({ "instagramByAccount": false }));
}

#[test]
fn a_field_set_back_to_its_value_is_unchanged() {
    let mut form = SettingsForm::new(&settings());
    form.watch_clipboard = !form.watch_clipboard;
    form.watch_clipboard = !form.watch_clipboard;
    form.bridge_port = "1".into();
    form.bridge_port = "47123".into();
    assert_eq!(form.save(), SaveRequest::Unchanged);
}

#[test]
fn every_field_maps_to_its_settings_key() {
    let s = settings();
    let mut form = SettingsForm::new(&s);
    form.base_dir = "D:/elsewhere".into();
    form.max_connections = "12".into();
    form.max_concurrent = "2".into();
    form.confirm_before_download = !s.confirm_before_download;
    form.notify_on_complete = !s.notify_on_complete;
    form.capture_enabled = !s.capture_enabled;
    form.watch_clipboard = !s.watch_clipboard;
    form.extensions = "zip, 7z;iso\n\tpdf".into();
    form.min_kb = "300".into();
    form.bridge_port = "47200".into();
    form.launch_at_login = !s.launch_at_login;
    form.close_to_tray = !s.close_to_tray;
    form.instagram_by_account = !s.instagram_by_account;
    assert_eq!(
        patch(&mut form),
        json!({
            "baseDir": "D:/elsewhere",
            "maxConnections": 12.0,
            "maxConcurrent": 2.0,
            "confirmBeforeDownload": !s.confirm_before_download,
            "notifyOnComplete": !s.notify_on_complete,
            "captureEnabled": !s.capture_enabled,
            "watchClipboard": !s.watch_clipboard,
            "captureExtensions": ["zip", "7z", "iso", "pdf"],
            "minCaptureSize": 307200.0,
            "bridgePort": 47200.0,
            "launchAtLogin": !s.launch_at_login,
            "closeToTray": !s.close_to_tray,
            "instagramByAccount": !s.instagram_by_account,
        })
    );
}

#[test]
fn the_extension_list_splits_like_the_tsx() {
    // extensions.split(/[\s,;]+/).filter(Boolean)
    let mut form = SettingsForm::new(&settings());
    form.extensions = " ,.ZIP;;rar\u{a0}mp3\u{feff}x ".into();
    assert_eq!(
        patch(&mut form)["captureExtensions"],
        json!([".ZIP", "rar", "mp3", "x"])
    );
    form = SettingsForm::new(&settings());
    form.extensions = "".into();
    assert_eq!(patch(&mut form)["captureExtensions"], json!([]));
}

#[test]
fn numbers_parse_like_the_tsx() {
    // Number(""): 0, clamped by core; a browser's number input reads "" for text it can't
    // parse, so does the form
    for (text, number) in [
        ("", 0.0),
        ("abc", 0.0),
        (" 7 ", 7.0),
        ("2.6", 2.6),
        ("-3", -3.0),
        ("99", 99.0),
    ] {
        let mut form = SettingsForm::new(&settings());
        form.max_connections = text.into();
        assert_eq!(
            patch(&mut form)["maxConnections"],
            json!(number),
            "{text:?}"
        );
    }
}

#[test]
fn the_minimum_size_is_kilobytes_never_below_zero() {
    // Math.max(0, Number(minKb) || 0) * 1024
    for (text, bytes) in [
        ("0", 0.0),
        ("", 0.0),
        ("x", 0.0),
        ("-5", 0.0),
        ("2", 2048.0),
        ("1.5", 1536.0),
    ] {
        let mut form = SettingsForm::new(&settings());
        form.min_kb = text.into();
        assert_eq!(patch(&mut form)["minCaptureSize"], json!(bytes), "{text:?}");
    }
}

#[test]
fn the_patch_merges_into_the_settings_as_core_clamps_it() {
    let s = settings();
    let mut form = SettingsForm::new(&s);
    form.max_connections = "40".into();
    form.bridge_port = "80".into();
    form.extensions = "ZIP .Rar toolongextension".into();
    let merged = turbodl_core::settings::merge_settings(&s, &patch(&mut form), &s);
    assert_eq!(merged.max_connections, 16);
    assert_eq!(merged.bridge_port, 1024);
    assert_eq!(merged.capture_extensions, ["zip", "rar"]);
}

#[test]
fn save_asks_once_and_finish_closes() {
    let mut form = SettingsForm::new(&settings());
    assert!(!form.is_saving());
    form.close_to_tray = false;
    assert!(matches!(form.save(), SaveRequest::Patch(_)));
    assert!(form.is_saving());
    assert_eq!(form.save(), SaveRequest::Busy);
    form.finish();
    assert!(!form.is_saving());
}

#[test]
fn browse_starts_in_the_folder_and_takes_the_pick() {
    let mut form = SettingsForm::new(&settings());
    assert_eq!(form.start_pick(), Some("C:/dl/TurboDL-rust".to_string()));
    assert!(form.is_picking());
    assert_eq!(form.start_pick(), None);
    form.picked(None);
    assert!(!form.is_picking());
    assert_eq!(form.base_dir, "C:/dl/TurboDL-rust");
    form.start_pick();
    form.picked(Some(PathBuf::from("D:/x")));
    assert_eq!(form.base_dir, PathBuf::from("D:/x").to_string_lossy());
    assert_eq!(
        patch(&mut form)["baseDir"],
        json!(PathBuf::from("D:/x").to_string_lossy())
    );
}

#[test]
fn the_footer_names_the_version() {
    assert_eq!(version_note("0.11.0"), "TurboDL 0.11.0");
}

// ---- Command line (TSX `<h3>Command line</h3>`) ----

use turbodl_app::cli_install::CliStatus;
use turbodl_app::ui::settings::{
    CLI_INSTALL, CLI_INSTALL_NOTE, CLI_REMOVE, CliView, LOCAL_BIN_NOTE, cli_installed_note,
};

fn cli(installed: bool, on_path: Option<bool>) -> CliStatus {
    CliStatus {
        supported: true,
        installed,
        location: "/home/a/.local/bin/turbodl".to_string(),
        on_path,
    }
}

#[test]
fn the_command_line_section_says_the_command_comes_after_the_switch() {
    let mut form = SettingsForm::new(&settings());
    // nothing until the status is read (TS `cli` null)
    assert_eq!(form.cli_view(), CliView::Reading);
    form.cli_read(CliStatus::default());
    // until cutover: the preview's archive has the command, the PATH install comes with the switch
    assert_eq!(
        form.cli_view(),
        CliView::Unsupported("Available after the switch from the Electron app.")
    );
    assert_eq!(form.cli_error(), "");
}

#[test]
fn the_command_line_section_offers_the_install_then_says_where_it_went() {
    assert_eq!(
        (CLI_INSTALL, CLI_INSTALL_NOTE, CLI_REMOVE),
        (
            "Install command line tool",
            "Adds the turbodl command to your PATH.",
            "Remove"
        )
    );
    let mut form = SettingsForm::new(&settings());
    form.cli_read(cli(false, Some(true)));
    assert_eq!(form.cli_view(), CliView::Install);
    form.cli_read(cli(true, None));
    assert_eq!(
        form.cli_view(),
        CliView::Installed {
            location: "/home/a/.local/bin/turbodl",
            path_note: false
        }
    );
    assert_eq!(
        cli_installed_note("C:\\x\\bin"),
        "The turbodl command is installed (C:\\x\\bin). Open a new terminal and run turbodl --help."
    );
    // Linux, with ~/.local/bin not on the PATH yet
    form.cli_read(cli(true, Some(false)));
    assert_eq!(
        form.cli_view(),
        CliView::Installed {
            location: "/home/a/.local/bin/turbodl",
            path_note: true
        }
    );
    assert_eq!(
        LOCAL_BIN_NOTE,
        "~/.local/bin isn't on your PATH yet. Log out and back in: most systems add it at login once it exists. If \
         turbodl still isn't found, add export PATH=\"$HOME/.local/bin:$PATH\" to ~/.profile."
    );
}

#[test]
fn a_command_line_change_runs_once_and_shows_its_error_with_the_new_status() {
    let mut form = SettingsForm::new(&settings());
    form.cli_read(cli(false, None));
    assert!(form.start_cli_change());
    assert!(form.is_cli_busy());
    assert!(!form.start_cli_change(), "one at a time");
    form.cli_changed(
        Err("Couldn't read your PATH; nothing was changed.".to_string()),
        cli(false, None),
    );
    assert!(!form.is_cli_busy());
    assert_eq!(
        form.cli_error(),
        "Couldn't read your PATH; nothing was changed."
    );
    assert_eq!(form.cli_view(), CliView::Install);
    // a change that worked clears the error and shows the new status
    assert!(form.start_cli_change());
    form.cli_changed(Ok(()), cli(true, None));
    assert_eq!(form.cli_error(), "");
    assert!(matches!(form.cli_view(), CliView::Installed { .. }));
}
