//! An Electron TurboDL 0.13.0 data folder, read as the Rust app finds it after the switch (`golden/electron-0.13.0`).
//! Its files were written by the TS app's own code run in Node (`JsonStore`, `ProfileIndex`, `LedgerStore`,
//! `DEFAULT_CAPTURE_EXTENSIONS`), or by the one line that writes them copied from the TS (the collections cache of
//! `saved-service.ts`, `api-file.ts`, `native-host.ts`, `cli-install.ts`), with the values the TS code builds; the
//! `.bin` files are shaped as safeStorage writes them (`v10`, then the sealed bytes). The bytes are kept as written
//! (`.gitattributes`: no line-ending conversion).
//!
//! Each store is read here with the Rust reader, and what the Rust writer makes of it is compared with the TS file:
//! as bytes where both write the same text, as JSON values where only the key order differs (a TS object gets a key
//! added later, the Rust struct has one order).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use turbodl_core::api::api_token;
use turbodl_core::instagram::collections_cache::CollectionsFile;
use turbodl_core::instagram::ledger::{BackupLedger, LedgerStore, PerKind};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_index::{ProfileEntry, ProfileIndex};
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ListWait, ProfileListRow, ProfileListView, profile_list_from_json,
};
use turbodl_core::instagram::saved::SavedCollection;
use turbodl_core::jobs::list_jobs::ProfileListFile;
use turbodl_core::model::{DownloadKind, DownloadRecord, DownloadStatus};
use turbodl_core::settings::{Settings, normalize_settings};
use turbodl_core::store::JsonStore;
use turbodl_core::telegram::state::{BotStateFile, ListMessage, OpenJob};

fn profile() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/electron-0.13.0")
}

fn text(name: &str) -> String {
    fs::read_to_string(profile().join(name)).unwrap()
}

fn json(name: &str) -> Value {
    serde_json::from_str(&text(name)).unwrap()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_profile_index_reads_with_what_the_ledgers_saved_and_is_written_back_byte_for_byte() {
    let ledgers = LedgerStore::new(profile().join("instagram-backups"));
    let index = ProfileIndex::new(profile().join("instagram-profiles.json"), ledgers);
    assert_eq!(
        index.list(),
        vec![
            ProfileEntry {
                id: "61234".into(),
                username: "second_one".into(),
                full_name: String::new(),
                picture: None,
                last_run: 1_797_200_000_000,
                saved: 0,
            },
            ProfileEntry {
                id: "51234".into(),
                username: "first.one".into(),
                full_name: "First One".into(),
                picture: Some("https://scontent.example.invalid/51234.jpg".into()),
                last_run: 1_797_100_000_000,
                // profile-51234 (3) + highlights-51234 (1)
                saved: 4,
            },
        ]
    );
    let dir = tempfile::tempdir().unwrap();
    let written = ProfileIndex::new(
        dir.path().join("instagram-profiles.json"),
        LedgerStore::new(dir.path().join("instagram-backups")),
    );
    let person =
        |id: &str, username: &str, full_name: &str, picture: Option<&str>| InstagramProfile {
            id: id.into(),
            username: username.into(),
            full_name: full_name.into(),
            is_private: false,
            following: false,
            picture: picture.map(String::from),
            post_count: None,
        };
    written.record(
        &person(
            "51234",
            "first.one",
            "First One",
            Some("https://scontent.example.invalid/51234.jpg"),
        ),
        1_797_100_000_000,
    );
    written.record(&person("61234", "second_one", "", None), 1_797_200_000_000);
    assert_eq!(
        fs::read_to_string(dir.path().join("instagram-profiles.json")).unwrap(),
        text("instagram-profiles.json")
    );
}

#[test]
fn the_ledgers_read_as_the_electron_app_left_them() {
    let ledgers = LedgerStore::new(profile().join("instagram-backups"));
    assert_eq!(
        ledgers.load("profile-51234"),
        BackupLedger {
            saved: strings(&[
                "3500000000000000001",
                "3500000000000000002_1",
                "3500000000000000002_2"
            ]),
            failed_posts: strings(&["3500000000000000003"]),
            sign_in_posts: vec![],
            done: PerKind {
                image: strings(&["3500000000000000001"]),
                video: strings(&["3500000000000000001", "3500000000000000002"]),
            },
            reached_end: PerKind {
                image: false,
                video: true,
            },
            unfinished: true,
        }
    );
    let all = ledgers.load("ALL_MEDIA_AUTO_COLLECTION");
    assert_eq!(all.sign_in_posts, strings(&["3400000000000000010"]));
    assert!(!all.unfinished);
}

#[test]
fn the_collections_cache_reads_and_is_written_back_byte_for_byte() {
    let read = CollectionsFile::new(profile().join("instagram-collections.json"))
        .read()
        .unwrap();
    let list = vec![
        SavedCollection {
            id: "ALL_MEDIA_AUTO_COLLECTION".into(),
            name: "All posts".into(),
            count: Some(128),
            cover: Some("https://scontent.example.invalid/all.jpg".into()),
            is_all: true,
        },
        SavedCollection {
            id: "17861234567890123".into(),
            name: "Travel".into(),
            count: Some(12),
            cover: None,
            is_all: false,
        },
        SavedCollection {
            id: "17861234567890456".into(),
            name: "Recipes".into(),
            count: None,
            cover: None,
            is_all: false,
        },
    ];
    assert_eq!(
        (read.username.as_str(), &read.list),
        ("owner.account", &list)
    );
    let dir = tempfile::tempdir().unwrap();
    let file = CollectionsFile::in_dir(dir.path());
    file.write("owner.account", &list).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("instagram-collections.json")).unwrap(),
        text("instagram-collections.json")
    );
}

#[test]
fn an_unfinished_profile_list_reads_whole_and_is_written_back_as_the_same_json() {
    let stored = ProfileListFile::new(&profile()).load().unwrap();
    let list = profile_list_from_json(&stored).unwrap();
    let row = |username: &str, state: ListRowState| ProfileListRow {
        username: username.into(),
        state,
        note: None,
        files: None,
        fetched: None,
    };
    assert_eq!(
        list,
        ProfileListView {
            name: "friends.txt".into(),
            rows: vec![
                ProfileListRow {
                    files: Some(3),
                    fetched: Some(2),
                    ..row("first.one", ListRowState::Done)
                },
                ProfileListRow {
                    note: Some("This profile is private.".into()),
                    ..row("private.one", ListRowState::Skipped)
                },
                row("third.one", ListRowState::Waiting),
                row("fourth.one", ListRowState::Waiting),
            ],
            index: 2,
            state: ListState::Waiting,
            next_at: Some(1_797_300_120_000),
            message: None,
            options: list.options,
            wait: ListWait { min: 1, max: 3 },
            progress: None,
        }
    );
    assert!(!list.options.tagged && list.options.posts && list.options.videos);
    // the TS added `nextAt` last; the Rust struct has it after `state`: the same object
    assert_eq!(
        serde_json::to_value(&list).unwrap(),
        json("instagram-profile-list.json")
    );
}

#[tokio::test]
async fn the_bots_state_reads_whole_and_is_written_back_as_the_same_json() {
    let file = profile().join("telegram-state.json");
    assert!(BotStateFile::from_json(&json("telegram-state.json")).is_some());
    let store: JsonStore<BotStateFile> = JsonStore::new(&file, Duration::from_millis(10));
    let state = store.load(BotStateFile::default);
    let job = |job_id: &str, message_id: i64, kind: &str, label: &str| OpenJob {
        job_id: job_id.into(),
        chat_id: 123_456_789,
        message_id,
        kind: kind.into(),
        label: label.into(),
        ended: false,
        started: false,
    };
    assert_eq!(
        state,
        BotStateFile {
            bot_id: Some(7_000_000_001),
            offset: 815_000_124,
            jobs: vec![
                OpenJob {
                    started: true,
                    ..job("job-1797", 501, "instagramProfile", "@first.one")
                },
                OpenJob {
                    started: true,
                    ended: true,
                    ..job("job-1798", 502, "file", "dataset.zip")
                },
                job(
                    "job-1799",
                    503,
                    "link",
                    "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
                ),
            ],
            list: Some(ListMessage {
                chat_id: 123_456_789,
                message_id: 490,
                active: true,
            }),
        }
    );
    // the TS wrote `started` before `ended` where it set them in that order: the same object
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        json("telegram-state.json")
    );
}

#[test]
fn the_settings_read_as_the_electron_app_kept_them() {
    let stored = json("settings.json");
    let defaults = Settings::defaults(Path::new("D:/elsewhere"));
    let settings = normalize_settings(&stored, &defaults);
    assert_eq!(serde_json::to_value(&settings).unwrap(), stored);
}

#[test]
fn every_download_row_reads_and_is_written_back_as_the_same_json() {
    let stored = json("state.json");
    assert_eq!(stored["version"], 1);
    let rows = stored["downloads"].as_array().unwrap();
    let records: Vec<DownloadRecord> = rows
        .iter()
        .map(|row| serde_json::from_value(row.clone()).unwrap())
        .collect();
    let kinds: Vec<(DownloadKind, DownloadStatus)> =
        records.iter().map(|r| (r.kind, r.status)).collect();
    assert_eq!(
        kinds,
        vec![
            (DownloadKind::Http, DownloadStatus::Completed),
            (DownloadKind::Http, DownloadStatus::Paused),
            (DownloadKind::Http, DownloadStatus::Scheduled),
            (DownloadKind::Ytdlp, DownloadStatus::Paused),
            (DownloadKind::Stream, DownloadStatus::Error),
            (DownloadKind::Stream, DownloadStatus::Paused),
            (DownloadKind::Stream, DownloadStatus::Completed),
        ]
    );
    for (record, row) in records.iter().zip(rows) {
        assert_eq!(&serde_json::to_value(record).unwrap(), row, "{}", record.id);
    }
}

#[test]
fn the_api_token_carries_over() {
    assert_eq!(
        api_token(&profile()).unwrap(),
        "5e1f0a9c3b7d2e4f6a8b0c1d3e5f7a9b2c4d6e8f0a1b3c5d7e9f1a2b4c6d8e0f"
    );
}
