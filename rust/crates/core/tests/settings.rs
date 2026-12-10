use std::path::Path;

use serde_json::{Value, json};
use turbodl_core::settings::{
    AfterAll, ListWait, SaveOptions, Settings, merge_settings, normalize_extensions,
    normalize_settings,
};

fn defaults() -> Settings {
    Settings::defaults(Path::new("/home/u/Downloads"))
}

fn norm(v: Value) -> Settings {
    normalize_settings(&v, &defaults())
}

#[test]
fn has_sensible_defaults() {
    let d = defaults();
    assert_eq!(
        d.base_dir,
        Path::new("/home/u/Downloads")
            .join("TurboDL")
            .to_string_lossy()
    );
    assert_eq!(
        (d.max_connections, d.max_concurrent, d.bridge_port),
        (8, 3, 47123)
    );
    assert!(d.confirm_before_download);
    assert!(!d.scheduler.enabled);
    assert_eq!(d.scheduler.start_time, "02:00");
    assert_eq!(d.scheduler.stop_time, None);
    assert_eq!(d.scheduler.after_all, AfterAll::None);
    assert!(d.capture_extensions.iter().any(|e| e == "zip"));
}

#[test]
fn clamps_numbers_and_rejects_bad_values() {
    let d = defaults();
    let s = norm(
        json!({"maxConnections": 99, "maxConcurrent": 0, "bridgePort": 80, "baseDir": "  ", "minCaptureSize": -5, "closeToTray": "yes"}),
    );
    assert_eq!(s.max_connections, 16);
    assert_eq!(s.max_concurrent, 1);
    assert_eq!(s.bridge_port, 1024);
    assert_eq!(s.base_dir, d.base_dir);
    assert_eq!(s.min_capture_size, 0);
    assert_eq!(s.close_to_tray, d.close_to_tray);
}

#[test]
fn rounds_and_falls_back_for_non_numbers() {
    let s = norm(json!({"maxConnections": 4.6, "maxConcurrent": "5", "bridgePort": 70000}));
    assert_eq!(s.max_connections, 5);
    assert_eq!(s.max_concurrent, 3);
    assert_eq!(s.bridge_port, 65535);
}

#[test]
fn watches_the_clipboard_unless_switched_off() {
    assert!(defaults().watch_clipboard);
    assert!(!norm(json!({"watchClipboard": false})).watch_clipboard);
    assert!(norm(json!({"watchClipboard": "no"})).watch_clipboard);
}

#[test]
fn puts_instagram_downloads_in_a_folder_per_account_unless_switched_off() {
    assert!(defaults().instagram_by_account);
    assert!(!norm(json!({"instagramByAccount": false})).instagram_by_account);
    assert!(norm(json!({"instagramByAccount": "no"})).instagram_by_account);
}

#[test]
fn saves_everything_of_a_profile_unless_told_otherwise() {
    let all = SaveOptions {
        posts: true,
        highlights: true,
        tagged: true,
        photos: true,
        videos: true,
    };
    assert_eq!(defaults().instagram_save, all);
    let s = norm(json!({"instagramSave": {"posts": "x", "videos": false}}));
    assert_eq!(
        s.instagram_save,
        SaveOptions {
            videos: false,
            ..all
        }
    );
}

#[test]
fn waits_two_to_five_minutes_unless_the_range_is_valid() {
    let dflt = ListWait { min: 2, max: 5 };
    assert_eq!(defaults().list_wait, dflt);
    assert_eq!(
        norm(json!({"listWait": {"min": 9, "max": 1}})).list_wait,
        dflt
    );
    assert_eq!(
        norm(json!({"listWait": {"min": 0, "max": 30}})).list_wait,
        ListWait { min: 0, max: 30 }
    );
    assert_eq!(
        norm(json!({"listWait": {"min": 0, "max": 1441}})).list_wait,
        dflt
    );
    assert_eq!(
        norm(json!({"listWait": {"min": 1.5, "max": 3}})).list_wait,
        dflt
    );
    assert_eq!(norm(json!({"listWait": "x"})).list_wait, dflt);
}

#[test]
fn validates_scheduler_times() {
    let s = norm(
        json!({"scheduler": {"enabled": true, "startTime": "25:00", "stopTime": "07:30", "afterAll": "explode"}}),
    );
    assert!(s.scheduler.enabled);
    assert_eq!(s.scheduler.start_time, "02:00");
    assert_eq!(s.scheduler.stop_time.as_deref(), Some("07:30"));
    assert_eq!(s.scheduler.after_all, AfterAll::None);
    let s = norm(
        json!({"scheduler": {"startTime": "23:59", "stopTime": null, "afterAll": "shutdown"}}),
    );
    assert_eq!(s.scheduler.start_time, "23:59");
    assert_eq!(s.scheduler.stop_time, None);
    assert_eq!(s.scheduler.after_all, AfterAll::Shutdown);
}

#[test]
fn normalizes_extension_lists() {
    let list = [
        json!(".ZIP"),
        json!("zip"),
        json!(" mp4 "),
        json!("bad ext!"),
        json!(5),
    ];
    assert_eq!(normalize_extensions(&list), vec!["zip", "mp4"]);
}

#[test]
fn merges_partial_patches_including_partial_scheduler_patches() {
    let d = defaults();
    let merged = merge_settings(
        &d,
        &json!({"maxConnections": 4, "scheduler": {"afterAll": "shutdown"}}),
        &d,
    );
    assert_eq!(merged.max_connections, 4);
    let mut expected = d.scheduler.clone();
    expected.after_all = AfterAll::Shutdown;
    assert_eq!(merged.scheduler, expected);

    let mut current = d.clone();
    current.scheduler.stop_time = Some("06:00".into());
    let cleared = merge_settings(&current, &json!({"scheduler": {"stopTime": null}}), &d);
    assert_eq!(cleared.scheduler.stop_time, None);
}

#[test]
fn telegram_defaults_to_off_with_no_chat() {
    let t = defaults().telegram;
    assert!(!t.enabled);
    assert_eq!(t.chat_id, None);
}

#[test]
fn telegram_normalises() {
    let d = defaults();
    assert_eq!(
        norm(json!({"telegram": {"enabled": "yes", "chatId": -5}})).telegram,
        d.telegram
    );
    let ok = norm(json!({"telegram": {"enabled": true, "chatId": 123456789}})).telegram;
    assert!(ok.enabled);
    assert_eq!(ok.chat_id, Some(123456789));
    for chat_id in [
        json!(1.5),
        json!("42"),
        json!(9007199254740992u64),
        json!(0),
    ] {
        assert_eq!(
            norm(json!({"telegram": {"enabled": true, "chatId": chat_id}}))
                .telegram
                .chat_id,
            None
        );
    }
}

#[test]
fn merge_settings_merges_telegram() {
    let d = defaults();
    let mut current = d.clone();
    current.telegram.enabled = true;
    current.telegram.chat_id = Some(7);
    let merged = merge_settings(&current, &json!({"telegram": {"enabled": false}}), &d);
    assert!(!merged.telegram.enabled);
    assert_eq!(merged.telegram.chat_id, Some(7));
}

#[test]
fn settings_keep_fields_this_build_does_not_use() {
    let d = defaults();
    let s = norm(json!({
        "instagramSave": {"posts": false, "highlights": true, "tagged": false, "photos": true, "videos": true},
        "telegram": {"enabled": true, "chatId": 42},
        "listWait": {"min": 1, "max": 9},
    }));
    let out = serde_json::to_value(&s).unwrap();
    assert_eq!(
        out["instagramSave"],
        json!({"posts": false, "highlights": true, "tagged": false, "photos": true, "videos": true})
    );
    assert_eq!(out["telegram"], json!({"enabled": true, "chatId": 42}));
    assert_eq!(out["listWait"], json!({"min": 1, "max": 9}));
    assert_eq!(out["baseDir"], json!(d.base_dir));
    assert_eq!(out["scheduler"]["stopTime"], Value::Null);
    let back: Settings = serde_json::from_value(out).unwrap();
    assert_eq!(back, s);
}
