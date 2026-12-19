//! What the downloads table is drawn from: the row store (`UiState`), the listed rows and their
//! texts, what a double-click does (`MainWindow.tsx` `open`) and the context menu's items
//! (`ContextMenu.tsx`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use turbodl_app::core::{BridgeStatus, CoreEvent, Snapshot};
use turbodl_app::ui::context_menu::{self, MenuAction, MenuLine};
use turbodl_app::ui::model::{Filter, StatusFilter, filter_downloads, row_text};
use turbodl_app::ui::state::UiState;
use turbodl_app::ui::table::{OpenAction, TableRows, open_action};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{Category, DownloadKind, DownloadRecord, DownloadStatus};
use turbodl_core::settings::Settings;
use turbodl_core::telegram::types::{TelegramState, TelegramStatus};

fn view(id: &str, status: DownloadStatus, created_at: i64) -> DownloadView {
    DownloadView {
        record: DownloadRecord {
            id: id.into(),
            kind: DownloadKind::Http,
            url: format!("https://example.com/{id}.zip"),
            page_url: None,
            filename: format!("{id}.zip"),
            dir: "/dl".into(),
            category: Category::Archives,
            size: Some(1_000_000),
            received: 250_000,
            status,
            error: None,
            headers: BTreeMap::new(),
            resumable: true,
            etag: None,
            last_modified: None,
            segments: Vec::new(),
            ytdlp: None,
            stream: None,
            via_scheduler: false,
            created_at,
            completed_at: None,
            extra: Default::default(),
        },
        speed: 123_456.0,
        eta: Some(42.0),
        connections: 4,
        note: None,
    }
}

fn snapshot(downloads: Vec<DownloadView>) -> Snapshot {
    Snapshot {
        downloads,
        settings: Settings::defaults(Path::new("/dl")),
        bridge: BridgeStatus {
            ok: true,
            port: 47123,
            error: None,
        },
        version: "0.1.0".into(),
        pending: Vec::new(),
        countdown: None,
        instagram: Default::default(),
        open_request: None,
        instagram_backup: None,
        screen_backup: None,
        profile_list: None,
        telegram: TelegramStatus {
            state: TelegramState::Off,
            token_set: false,
            bot: None,
            chat_id: None,
            enabled: false,
            pairing: None,
            paired_at: None,
            error: None,
        },
    }
}

const STATUSES: [DownloadStatus; 6] = [
    DownloadStatus::Queued,
    DownloadStatus::Scheduled,
    DownloadStatus::Downloading,
    DownloadStatus::Paused,
    DownloadStatus::Completed,
    DownloadStatus::Error,
];

/// `n` downloads of every status in turn, oldest first, in every category.
fn many(n: usize) -> Vec<DownloadView> {
    (0..n)
        .map(|i| {
            let mut v = view(
                &format!("d{i}"),
                STATUSES[i % STATUSES.len()],
                i as i64 * 1000,
            );
            v.record.category = Category::ALL[i % Category::ALL.len()];
            if v.record.status == DownloadStatus::Error {
                v.record.error = Some("Server answered 503.".into());
            }
            v
        })
        .collect()
}

fn ids(rows: &TableRows) -> Vec<&str> {
    rows.rows().iter().map(|r| r.id.as_str()).collect()
}

#[test]
fn rows_are_the_filtered_downloads_newest_first_with_their_texts() {
    let list = many(30);
    for filter in [
        Filter::All,
        Filter::Category(Category::Video),
        Filter::Status(StatusFilter::Active),
        Filter::Status(StatusFilter::Completed),
        Filter::Status(StatusFilter::Queue),
    ] {
        let rows = TableRows::build(&list, filter);
        let want = filter_downloads(&list, filter);
        assert_eq!(
            ids(&rows),
            want.iter()
                .map(|d| d.record.id.as_str())
                .collect::<Vec<_>>(),
            "{filter:?}"
        );
        for (row, d) in rows.rows().iter().zip(&want) {
            assert_eq!(row.text, row_text(d));
            assert_eq!(row.status, d.record.status);
            assert_eq!(row.category, d.record.category);
            assert_eq!(
                &list[row.index].record.id, &d.record.id,
                "index into the list"
            );
        }
        assert_eq!(rows.len(), want.len());
    }
}

#[test]
fn rows_with_the_same_date_keep_the_list_order() {
    let list = vec![
        view("a", DownloadStatus::Queued, 5),
        view("b", DownloadStatus::Queued, 5),
        view("c", DownloadStatus::Queued, 9),
    ];
    assert_eq!(ids(&TableRows::build(&list, Filter::All)), ["c", "a", "b"]);
}

#[test]
fn rows_know_which_ids_they_list() {
    let list = many(12);
    let rows = TableRows::build(&list, Filter::Status(StatusFilter::Completed));
    assert_eq!(ids(&rows), ["d10", "d4"]);
    assert!(rows.contains("d4"));
    assert!(!rows.contains("d5"));
    assert_eq!(rows.position("d4"), Some(1));
    assert_eq!(rows.position("d0"), None);
    assert!(TableRows::default().is_empty());
}

/// Review Focus 5: 500 downloads updating at 2 Hz. The window rebuilds its rows (filter, sort and
/// every row's texts) once per state change, never per frame; this bounds that rebuild.
///
/// The threshold is 4 ms in a release build (`cargo test --release --test table_model`): the
/// macOS Intel runner took 2.1 ms at best, and a rebuild that grew with the square of the rows
/// would take far longer. A debug build (`cargo test`) is several times slower, so it is held to
/// 25 ms there. Best of 20 runs, so a busy machine doesn't fail it.
#[test]
fn building_500_rows_stays_under_4ms() {
    let list = many(500);
    let limit = if cfg!(debug_assertions) {
        Duration::from_millis(25)
    } else {
        Duration::from_millis(4)
    };
    let best = (0..20)
        .map(|_| {
            let started = Instant::now();
            let rows = TableRows::build(&list, Filter::All);
            let took = started.elapsed();
            assert_eq!(rows.len(), 500);
            took
        })
        .min()
        .unwrap();
    assert!(
        best < limit,
        "building 500 rows took {best:?} (limit {limit:?})"
    );
}

#[test]
fn the_row_store_finds_downloads_by_id_after_every_change() {
    let mut state = UiState::new(snapshot(vec![
        view("a", DownloadStatus::Queued, 1),
        view("b", DownloadStatus::Queued, 2),
    ]));
    let start = state.revision();
    assert_eq!(
        state.get("b").unwrap().record.status,
        DownloadStatus::Queued
    );

    state.apply(CoreEvent::Downloads(vec![
        view("b", DownloadStatus::Downloading, 2),
        view("c", DownloadStatus::Queued, 3),
    ]));
    assert!(state.revision() > start);
    assert_eq!(
        state.get("b").unwrap().record.status,
        DownloadStatus::Downloading
    );
    assert_eq!(state.get("c").unwrap().record.id, "c");

    let before = state.revision();
    state.apply(CoreEvent::Removed(vec!["a".into()]));
    assert!(state.revision() > before);
    assert!(state.get("a").is_none());
    assert_eq!(state.get("c").unwrap().record.id, "c", "index rebuilt");
    state.apply(CoreEvent::Completed(Box::new(view(
        "c",
        DownloadStatus::Completed,
        3,
    ))));
    assert_eq!(
        state.get("c").unwrap().record.status,
        DownloadStatus::Completed
    );
    assert_eq!(state.downloads().len(), 2);

    state.apply(CoreEvent::Resync(Box::new(snapshot(vec![view(
        "z",
        DownloadStatus::Paused,
        1,
    )]))));
    assert!(state.get("b").is_none());
    assert_eq!(state.get("z").unwrap().record.id, "z");

    // settings and the bridge don't touch the rows
    let before = state.revision();
    let settings = state.settings.clone();
    state.apply(CoreEvent::Settings(settings));
    assert_eq!(state.revision(), before);
}

#[test]
fn a_double_click_opens_a_finished_file_or_resumes_a_stopped_download() {
    assert_eq!(
        open_action(DownloadStatus::Completed),
        Some(OpenAction::OpenFile)
    );
    assert_eq!(
        open_action(DownloadStatus::Paused),
        Some(OpenAction::Resume)
    );
    assert_eq!(open_action(DownloadStatus::Error), Some(OpenAction::Resume));
    for status in [
        DownloadStatus::Queued,
        DownloadStatus::Scheduled,
        DownloadStatus::Downloading,
    ] {
        assert_eq!(open_action(status), None, "{status:?}");
    }
}

/// The menu's labels top to bottom, `—` for the line.
fn menu(status: DownloadStatus, kind: DownloadKind) -> Vec<&'static str> {
    let mut d = view("m", status, 1);
    d.record.kind = kind;
    context_menu::items(&d)
        .into_iter()
        .map(|line| match line {
            MenuLine::Item(item) => item.label,
            MenuLine::Separator => "—",
        })
        .collect()
}

#[test]
fn the_context_menu_has_the_items_of_context_menu_tsx_for_each_status() {
    use DownloadKind::{Http, Ytdlp};
    use DownloadStatus::*;
    let tail = ["Copy link", "—", "Remove from list", "Delete with file"];
    let with = |head: &[&'static str], extra: &[&'static str]| {
        let mut all = head.to_vec();
        all.push(tail[0]);
        all.extend_from_slice(extra);
        all.extend_from_slice(&tail[1..]);
        all
    };
    assert_eq!(
        menu(Completed, Http),
        with(&["Open", "Show in folder"], &[])
    );
    assert_eq!(
        menu(Downloading, Http),
        with(&["Open folder", "Pause"], &[])
    );
    assert_eq!(menu(Queued, Http), with(&["Open folder", "Pause"], &[]));
    assert_eq!(
        menu(Scheduled, Http),
        with(&["Open folder", "Start now"], &[])
    );
    assert_eq!(
        menu(Paused, Http),
        with(&["Open folder", "Resume"], &["Refresh link…"])
    );
    assert_eq!(
        menu(Error, Http),
        with(&["Open folder", "Resume"], &["Refresh link…"])
    );
    // only an http download's link can be refreshed
    assert_eq!(menu(Error, Ytdlp), with(&["Open folder", "Resume"], &[]));
}

#[test]
fn context_menu_items_say_what_they_do() {
    let mut d = view("m", DownloadStatus::Paused, 1);
    let actions = |d: &DownloadView| -> Vec<(MenuAction, bool)> {
        context_menu::items(d)
            .into_iter()
            .filter_map(|line| match line {
                MenuLine::Item(item) => Some((item.action, item.danger)),
                MenuLine::Separator => None,
            })
            .collect()
    };
    assert_eq!(
        actions(&d),
        [
            (MenuAction::ShowInFolder, false),
            (MenuAction::Resume, false),
            (MenuAction::CopyLink, false),
            (MenuAction::RefreshLink, false),
            (MenuAction::Remove, false),
            (MenuAction::DeleteWithFile, true),
        ]
    );
    d.record.status = DownloadStatus::Completed;
    assert_eq!(actions(&d)[0], (MenuAction::Open, false));
    assert_eq!(actions(&d)[1], (MenuAction::ShowInFolder, false));
    d.record.status = DownloadStatus::Queued;
    assert_eq!(actions(&d)[1], (MenuAction::Pause, false));
}
