//! The Instagram files kept in the user data folder: ledgers, the profile index and the collections cache (TS
//! `ledger.test.ts`, `profile-index.test.ts`, and the cache of `saved-service.ts`). They are the Electron app's
//! files, so the tests read what it writes and write what it reads.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use turbodl_core::instagram::collections_cache::{COLLECTIONS_FILE, CollectionsFile};
use turbodl_core::instagram::ledger::{
    BackupLedger, LedgerStore, PerKind, allows_early_stop, item_id, post_done, wanted_items,
};
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_index::{ProfileEntry, ProfileIndex};
use turbodl_core::instagram::saved::{SavedCollection, SavedPost};

const BOTH: [InstagramMediaKind; 2] = [InstagramMediaKind::Image, InstagramMediaKind::Video];
const IMAGE: [InstagramMediaKind; 1] = [InstagramMediaKind::Image];
const VIDEO: [InstagramMediaKind; 1] = [InstagramMediaKind::Video];

fn ledger_with(f: impl FnOnce(&mut BackupLedger)) -> BackupLedger {
    let mut ledger = BackupLedger::default();
    f(&mut ledger);
    ledger
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn store(root: &Path) -> LedgerStore {
    LedgerStore::new(root.join("instagram-backups"))
}

fn write_ledger(root: &Path, name: &str, text: &str) {
    let folder = root.join("instagram-backups");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(name), text).unwrap();
}

fn media(kind: InstagramMediaKind, url: &str, id: Option<&str>) -> InstagramItem {
    InstagramItem {
        kind,
        url: url.to_string(),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: id.map(str::to_string),
        shared: None,
        owner: None,
    }
}

fn post(id: &str, items: Vec<InstagramItem>) -> SavedPost {
    SavedPost {
        id: id.to_string(),
        code: None,
        cover: None,
        items,
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

fn done_sets(image: &[&str], video: &[&str]) -> PerKind<HashSet<String>> {
    PerKind {
        image: image.iter().map(|s| (*s).to_string()).collect(),
        video: video.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn set(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|s| (*s).to_string()).collect()
}

// LedgerStore

#[test]
fn keeps_what_a_backup_saved_between_runs() {
    let dir = tempfile::tempdir().unwrap();
    let ledgers = store(dir.path());
    let ledger = BackupLedger {
        saved: strings(&["11", "12"]),
        failed_posts: strings(&["2"]),
        sign_in_posts: strings(&["3"]),
        done: PerKind {
            image: strings(&["1", "4"]),
            video: strings(&["1"]),
        },
        reached_end: PerKind {
            image: true,
            video: false,
        },
        unfinished: true,
    };
    ledgers.save("102", &ledger).unwrap();
    assert_eq!(ledgers.load("102"), ledger);
}

#[test]
fn writes_the_electron_apps_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let ledgers = store(dir.path());
    let ledger = BackupLedger {
        saved: strings(&["11", "12"]),
        failed_posts: strings(&["2"]),
        sign_in_posts: strings(&["3"]),
        done: PerKind {
            image: strings(&["1", "4"]),
            video: strings(&["1"]),
        },
        reached_end: PerKind {
            image: true,
            video: false,
        },
        unfinished: true,
    };
    ledgers.save("profile-51", &ledger).unwrap();
    let file = dir.path().join("instagram-backups").join("profile-51.json");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        r#"{"saved":["11","12"],"failedPosts":["2"],"signInPosts":["3"],"done":{"image":["1","4"],"video":["1"]},"reachedEnd":{"image":true,"video":false},"unfinished":true}"#
    );
    // the temp file of the atomic write is gone
    assert!(!file.with_extension("json.tmp").exists());
    assert_eq!(
        fs::read_dir(dir.path().join("instagram-backups"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn reads_a_ledger_the_electron_app_wrote() {
    let dir = tempfile::tempdir().unwrap();
    write_ledger(
        dir.path(),
        "highlights-77.json",
        r#"{"saved":["3412345678901234567","3412345678901234568"],"failedPosts":[],"signInPosts":["9"],"done":{"image":["3412345678901234567"],"video":[]},"reachedEnd":{"image":true,"video":true},"unfinished":false}"#,
    );
    let ledger = store(dir.path()).load("highlights-77");
    assert_eq!(
        ledger.saved,
        strings(&["3412345678901234567", "3412345678901234568"])
    );
    assert_eq!(ledger.sign_in_posts, strings(&["9"]));
    assert_eq!(ledger.done.image, strings(&["3412345678901234567"]));
    assert_eq!(
        (
            ledger.reached_end.image,
            ledger.reached_end.video,
            ledger.unfinished
        ),
        (true, true, false)
    );
}

#[test]
fn starts_empty_when_there_is_no_ledger_yet_or_it_cant_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let ledgers = store(dir.path());
    assert_eq!(ledgers.load("103"), BackupLedger::default());
    write_ledger(dir.path(), "104.json", "{not json");
    assert_eq!(ledgers.load("104"), BackupLedger::default());
    write_ledger(dir.path(), "108.json", "null");
    assert_eq!(ledgers.load("108"), BackupLedger::default());
}

#[test]
fn reads_a_ledger_written_before_posts_were_remembered_by_their_id() {
    let dir = tempfile::tempdir().unwrap();
    write_ledger(
        dir.path(),
        "105.json",
        r#"{"saved":["11"],"failedPosts":["2"],"reachedEnd":true}"#,
    );
    assert_eq!(
        store(dir.path()).load("105"),
        BackupLedger {
            saved: strings(&["11"]),
            failed_posts: strings(&["2"]),
            sign_in_posts: vec![],
            done: PerKind::default(),
            reached_end: PerKind {
                image: true,
                video: true
            },
            unfinished: false,
        }
    );
}

#[test]
fn reads_a_ledger_written_before_kinds_were_kept_its_marks_count_for_photos_and_videos() {
    let dir = tempfile::tempdir().unwrap();
    let ledgers = store(dir.path());
    write_ledger(
        dir.path(),
        "106.json",
        r#"{"saved":["11"],"donePosts":["p1"],"reachedEnd":true,"failedPosts":[],"signInPosts":[]}"#,
    );
    let ledger = ledgers.load("106");
    assert_eq!(
        ledger,
        BackupLedger {
            saved: strings(&["11"]),
            failed_posts: vec![],
            sign_in_posts: vec![],
            done: PerKind {
                image: strings(&["p1"]),
                video: strings(&["p1"])
            },
            reached_end: PerKind {
                image: true,
                video: true
            },
            unfinished: false,
        }
    );
    // one that never reached the end reached it for neither kind
    write_ledger(
        dir.path(),
        "106.json",
        r#"{"saved":["11"],"donePosts":["p1"],"reachedEnd":false,"failedPosts":[],"signInPosts":[]}"#,
    );
    assert_eq!(
        ledgers.load("106").reached_end,
        PerKind {
            image: false,
            video: false
        }
    );
    // written back, it has only the new shape
    ledgers.save("106", &ledger).unwrap();
    let text = fs::read_to_string(dir.path().join("instagram-backups").join("106.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "done",
            "failedPosts",
            "reachedEnd",
            "saved",
            "signInPosts",
            "unfinished"
        ]
    );
}

#[test]
fn reads_a_ledger_written_before_it_said_whether_its_last_run_was_left_unfinished() {
    let dir = tempfile::tempdir().unwrap();
    let ledgers = store(dir.path());
    let old =
        r#""saved":["11"],"failedPosts":[],"signInPosts":[],"done":{"image":["p1"],"video":[]}"#;
    let load = |tail: &str| {
        write_ledger(dir.path(), "107.json", &format!("{{{old},{tail}}}"));
        ledgers.load("107").unfinished
    };
    assert!(load(r#""reachedEnd":{"image":true,"video":false}"#));
    assert!(!load(r#""reachedEnd":{"image":true,"video":true}"#));
    // a ledger that says so keeps what it says
    assert!(!load(
        r#""reachedEnd":{"image":true,"video":false},"unfinished":false"#
    ));
    // one from before kinds were kept, likewise
    write_ledger(
        dir.path(),
        "107.json",
        r#"{"saved":["11"],"donePosts":["p1"],"reachedEnd":false,"failedPosts":[],"signInPosts":[]}"#,
    );
    assert!(ledgers.load("107").unfinished);
}

#[test]
fn leaves_out_what_isnt_a_string_and_takes_a_missing_field_as_empty() {
    let dir = tempfile::tempdir().unwrap();
    write_ledger(
        dir.path(),
        "109.json",
        r#"{"saved":["1",2,null,"3"],"failedPosts":"x","done":{"image":[5,"a"]},"reachedEnd":{"image":"yes"}}"#,
    );
    let ledger = store(dir.path()).load("109");
    assert_eq!(ledger.saved, strings(&["1", "3"]));
    assert!(ledger.failed_posts.is_empty() && ledger.sign_in_posts.is_empty());
    assert_eq!(
        (ledger.done.image, ledger.done.video),
        (strings(&["a"]), vec![])
    );
    assert_eq!(
        (
            ledger.reached_end.image,
            ledger.reached_end.video,
            ledger.unfinished
        ),
        (false, false, true)
    );
}

#[test]
fn names_the_file_safely_whatever_the_id_holds() {
    let dir = tempfile::tempdir().unwrap();
    let ledgers = store(dir.path());
    ledgers
        .save("a/b:c", &ledger_with(|l| l.saved = strings(&["1"])))
        .unwrap();
    let folder = dir.path().join("instagram-backups");
    assert!(folder.join("a_b_c.json").exists());
    ledgers.remove("a/b:c").unwrap();
    assert!(ledgers.load("a/b:c").saved.is_empty());
    // removing what isn't there is fine
    ledgers.remove("a/b:c").unwrap();
    // one underscore for each UTF-16 unit, as the Electron app names it
    ledgers.save("x😀y.é", &BackupLedger::default()).unwrap();
    assert!(folder.join("x__y__.json").exists());
    ledgers
        .save("profile-51_ok", &BackupLedger::default())
        .unwrap();
    assert!(folder.join("profile-51_ok.json").exists());
}

// the ledger's rules

#[test]
fn stops_early_only_after_a_complete_pass_that_left_nothing_failed() {
    let end = PerKind {
        image: true,
        video: true,
    };
    let ended = ledger_with(|l| l.reached_end = end.clone());
    assert!(allows_early_stop(&ended, &BOTH));
    assert!(!allows_early_stop(&BackupLedger::default(), &BOTH));
    assert!(!allows_early_stop(
        &ledger_with(|l| {
            l.failed_posts = strings(&["1"]);
            l.reached_end = end.clone();
        }),
        &BOTH
    ));
    // a post only signed-in visitors see isn't a failure
    assert!(allows_early_stop(
        &ledger_with(|l| {
            l.sign_in_posts = strings(&["1"]);
            l.reached_end = end.clone();
        }),
        &BOTH
    ));
    // the last run stopped before the listing's end: what is below its last page isn't known
    assert!(!allows_early_stop(
        &ledger_with(|l| {
            l.reached_end = end.clone();
            l.unfinished = true;
        }),
        &BOTH
    ));
}

#[test]
fn stops_early_for_the_kinds_asked_only_after_a_complete_pass_with_each_of_them() {
    let photos = ledger_with(|l| {
        l.reached_end = PerKind {
            image: true,
            video: false,
        }
    });
    assert!(allows_early_stop(&photos, &IMAGE));
    assert!(!allows_early_stop(&photos, &VIDEO));
    assert!(!allows_early_stop(&photos, &BOTH));
}

#[test]
fn counts_a_post_done_when_every_one_of_its_items_is_saved() {
    let two = post(
        "1",
        vec![
            media(InstagramMediaKind::Image, "https://x/1.jpg", Some("11")),
            media(InstagramMediaKind::Video, "https://x/2.mp4", Some("12")),
        ],
    );
    let none = done_sets(&[], &[]);
    assert!(!post_done(&two, &BOTH, &none, &set(&["11"])));
    assert!(post_done(&two, &BOTH, &none, &set(&["11", "12"])));
    // a single photo without an id of its own is saved under the post's
    let single = post(
        "5",
        vec![media(InstagramMediaKind::Image, "https://x/5.jpg", None)],
    );
    assert!(post_done(&single, &BOTH, &none, &set(&["5"])));
    assert_eq!(item_id(&single, &single.items[0]), "5");
    assert_eq!(item_id(&two, &two.items[0]), "11");
}

#[test]
fn counts_a_post_done_by_its_id_before_its_items_are_read() {
    let mut cover = post("9", vec![]);
    cover.code = Some("C9".to_string());
    cover.unread = Some(true);
    assert!(post_done(
        &cover,
        &BOTH,
        &done_sets(&["9"], &["9"]),
        &set(&[])
    ));
    assert!(!post_done(
        &cover,
        &BOTH,
        &done_sets(&["8"], &["8"]),
        &set(&[])
    ));
    // nothing to save is never done by its items
    assert!(!post_done(
        &cover,
        &BOTH,
        &done_sets(&[], &[]),
        &set(&["9"])
    ));
}

#[test]
fn keeps_only_the_items_of_the_kinds_asked() {
    let photo = media(InstagramMediaKind::Image, "https://x/1.jpg", Some("11"));
    let clip = media(InstagramMediaKind::Video, "https://x/2.mp4", Some("12"));
    let p = post("1", vec![photo.clone(), clip.clone()]);
    assert_eq!(wanted_items(&p, &IMAGE), vec![&photo]);
    assert_eq!(wanted_items(&p, &VIDEO), vec![&clip]);
    assert_eq!(wanted_items(&p, &BOTH), vec![&photo, &clip]);
}

#[test]
fn counts_a_post_done_for_the_kinds_asked_by_its_id_for_each_of_them_or_by_their_items() {
    let p = post(
        "1",
        vec![
            media(InstagramMediaKind::Image, "https://x/1.jpg", Some("11")),
            media(InstagramMediaKind::Video, "https://x/2.mp4", Some("12")),
        ],
    );
    // done for photos only: a run asking for videos too isn't done with it
    let photos_done = done_sets(&["1"], &[]);
    assert!(post_done(&p, &IMAGE, &photos_done, &set(&[])));
    assert!(!post_done(&p, &BOTH, &photos_done, &set(&[])));
    assert!(!post_done(&p, &VIDEO, &photos_done, &set(&[])));
    // the photo saved is all a photos-only run needs
    let none = done_sets(&[], &[]);
    assert!(post_done(&p, &IMAGE, &none, &set(&["11"])));
    assert!(!post_done(&p, &VIDEO, &none, &set(&["11"])));
    // none of the kinds asked: nothing to save, done
    let reel = post(
        "2",
        vec![media(InstagramMediaKind::Video, "https://x/2.mp4", None)],
    );
    assert!(post_done(&reel, &IMAGE, &none, &set(&[])));
    // a post with no items at all still never is
    assert!(!post_done(&post("3", vec![]), &IMAGE, &none, &set(&[])));
}

#[test]
fn asks_nothing_of_a_run_with_no_kinds() {
    assert!(!post_done(
        &post("3", vec![]),
        &[],
        &done_sets(&["3"], &["3"]),
        &set(&[])
    ));
    assert!(!allows_early_stop(
        &ledger_with(|l| l.reached_end = PerKind {
            image: true,
            video: true
        }),
        &[]
    ));
}

// ProfileIndex

fn person(id: &str, username: &str) -> InstagramProfile {
    InstagramProfile {
        id: id.to_string(),
        username: username.to_string(),
        full_name: format!("Name {username}"),
        is_private: false,
        following: true,
        picture: Some(format!("https://cdn.example/{id}.jpg")),
        post_count: Some(9),
    }
}

fn ended(saved: &[&str]) -> BackupLedger {
    BackupLedger {
        saved: strings(saved),
        reached_end: PerKind {
            image: true,
            video: true,
        },
        ..BackupLedger::default()
    }
}

fn index(root: &Path) -> (LedgerStore, ProfileIndex) {
    let ledgers = store(root);
    (
        ledgers.clone(),
        ProfileIndex::new(root.join("instagram-profiles.json"), ledgers),
    )
}

#[test]
fn lists_backed_up_profiles_newest_run_first_with_what_their_backups_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (ledgers, index) = index(dir.path());
    index.record(&person("51", "first.one"), 1000);
    index.record(&person("52", "second.one"), 2000);
    ledgers.save("profile-51", &ended(&["a", "b"])).unwrap();
    ledgers.save("highlights-51", &ended(&["c"])).unwrap();
    ledgers.save("tagged-51", &ended(&["d"])).unwrap();
    assert_eq!(
        index.list(),
        vec![
            ProfileEntry {
                id: "52".to_string(),
                username: "second.one".to_string(),
                full_name: "Name second.one".to_string(),
                picture: Some("https://cdn.example/52.jpg".to_string()),
                last_run: 2000,
                saved: 0
            },
            ProfileEntry {
                id: "51".to_string(),
                username: "first.one".to_string(),
                full_name: "Name first.one".to_string(),
                picture: Some("https://cdn.example/51.jpg".to_string()),
                last_run: 1000,
                saved: 4
            },
        ]
    );
}

#[test]
fn keeps_one_entry_per_account_with_its_latest_name_and_run() {
    let dir = tempfile::tempdir().unwrap();
    let (_, index) = index(dir.path());
    index.record(&person("51", "old.name"), 1000);
    index.record(&person("51", "new.name"), 3000);
    let listed: Vec<(String, i64)> = index
        .list()
        .into_iter()
        .map(|e| (e.username, e.last_run))
        .collect();
    assert_eq!(listed, vec![("new.name".to_string(), 3000)]);
}

#[test]
fn forgets_a_profile_and_what_its_backups_saved_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let (ledgers, index) = index(dir.path());
    index.record(&person("51", "first.one"), 1000);
    index.record(&person("52", "second.one"), 2000);
    ledgers.save("profile-51", &ended(&["a"])).unwrap();
    ledgers.save("highlights-51", &ended(&["c"])).unwrap();
    ledgers.save("tagged-51", &ended(&["d"])).unwrap();
    ledgers.save("profile-52", &ended(&["z"])).unwrap();
    index.remove("51").unwrap();
    assert_eq!(
        index
            .list()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["52"]
    );
    let saved = |id| ledgers.load(id).saved;
    assert_eq!(
        [
            saved("profile-51"),
            saved("highlights-51"),
            saved("tagged-51"),
            saved("profile-52")
        ],
        [vec![], vec![], vec![], strings(&["z"])]
    );
}

#[test]
fn reads_the_electron_apps_file_and_leaves_out_rows_that_arent_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let (_, index) = index(dir.path());
    fs::write(
        dir.path().join("instagram-profiles.json"),
        r#"[{"id":"7","username":"kept","fullName":"Kept One","lastRun":1790000000000},null,5,{"id":8,"username":"numeric id","lastRun":1},{"id":"9","username":"no time"},{"id":"10","username":"bare","lastRun":5,"picture":"https://p/10.jpg"}]"#,
    )
    .unwrap();
    let listed: Vec<(String, i64, Option<String>)> = index
        .list()
        .into_iter()
        .map(|e| (e.id, e.last_run, e.picture))
        .collect();
    assert_eq!(
        listed,
        vec![
            ("7".to_string(), 1_790_000_000_000, None),
            ("10".to_string(), 5, Some("https://p/10.jpg".to_string()))
        ]
    );
    // not a list, or not JSON: no profiles
    fs::write(dir.path().join("instagram-profiles.json"), r#"{"id":"7"}"#).unwrap();
    assert!(index.list().is_empty());
    fs::write(dir.path().join("instagram-profiles.json"), "{oops").unwrap();
    assert!(index.list().is_empty());
}

#[test]
fn writes_the_electron_apps_shape_for_the_index_file() {
    let dir = tempfile::tempdir().unwrap();
    let (_, index) = index(dir.path());
    index.record(&person("51", "first.one"), 1000);
    let mut bare = person("52", "second.one");
    bare.picture = None;
    index.record(&bare, 2000);
    assert_eq!(
        fs::read_to_string(dir.path().join("instagram-profiles.json")).unwrap(),
        r#"[{"id":"51","username":"first.one","fullName":"Name first.one","picture":"https://cdn.example/51.jpg","lastRun":1000},{"id":"52","username":"second.one","fullName":"Name second.one","lastRun":2000}]"#
    );
}

// the collections cache

fn collection(id: &str, name: &str, count: Option<i64>, is_all: bool) -> SavedCollection {
    SavedCollection {
        id: id.to_string(),
        name: name.to_string(),
        count,
        cover: None,
        is_all,
    }
}

#[test]
fn keeps_the_collections_between_runs_in_the_electron_apps_shape() {
    let dir = tempfile::tempdir().unwrap();
    let file = CollectionsFile::in_dir(dir.path());
    assert_eq!(file.read(), None);
    let list = vec![
        collection("ALL_MEDIA_AUTO_COLLECTION", "All posts", Some(40), true),
        collection("1789", "Travel", None, false),
    ];
    file.write("sample.user", &list).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join(COLLECTIONS_FILE)).unwrap(),
        r#"{"username":"sample.user","list":[{"id":"ALL_MEDIA_AUTO_COLLECTION","name":"All posts","count":40,"isAll":true},{"id":"1789","name":"Travel","isAll":false}]}"#
    );
    let read = file.read().unwrap();
    assert_eq!((read.username.as_str(), read.list), ("sample.user", list));
}

#[test]
fn reads_what_the_electron_app_wrote_and_empties_the_file_when_signing_out() {
    let dir = tempfile::tempdir().unwrap();
    let file = CollectionsFile::in_dir(dir.path());
    fs::write(
        dir.path().join(COLLECTIONS_FILE),
        r#"{"username":"u","list":[{"id":"1","name":"A","count":3,"cover":"https://c/1.jpg","isAll":false},{"nope":true}]}"#,
    )
    .unwrap();
    let read = file.read().unwrap();
    assert_eq!(read.username, "u");
    assert_eq!(
        read.list,
        vec![SavedCollection {
            id: "1".to_string(),
            name: "A".to_string(),
            count: Some(3),
            cover: Some("https://c/1.jpg".to_string()),
            is_all: false
        }]
    );
    file.clear().unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join(COLLECTIONS_FILE)).unwrap(),
        "{}"
    );
    assert_eq!(file.read(), None);
    // no username or no list is no cache
    fs::write(dir.path().join(COLLECTIONS_FILE), r#"{"username":"u"}"#).unwrap();
    assert_eq!(file.read(), None);
    fs::write(dir.path().join(COLLECTIONS_FILE), "{oops").unwrap();
    assert_eq!(file.read(), None);
}
