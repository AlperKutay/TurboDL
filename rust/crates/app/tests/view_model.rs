//! The window's view model: port of the `filters` cases of `apps/desktop/src/renderer/src/state.test.ts`
//! plus the text `DownloadTable.tsx` and `StatusBar.tsx` render from a `DownloadView`.

use std::collections::BTreeMap;

use turbodl_app::core::BridgeStatus;
use turbodl_app::ui::model::{
    Filter, StatusFilter, category_icon, filter_downloads, matches_filter, row_text,
    sidebar_counts, status_bar_text,
};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{Category, DownloadKind, DownloadRecord, DownloadStatus};

fn view(id: &str, patch: impl FnOnce(&mut DownloadView)) -> DownloadView {
    let mut v = DownloadView {
        record: DownloadRecord {
            id: id.into(),
            kind: DownloadKind::Http,
            url: format!("https://x/{id}"),
            page_url: None,
            filename: format!("{id}.zip"),
            dir: "/dl".into(),
            category: Category::Archives,
            size: Some(100),
            received: 0,
            status: DownloadStatus::Queued,
            error: None,
            headers: BTreeMap::new(),
            resumable: true,
            etag: None,
            last_modified: None,
            segments: Vec::new(),
            ytdlp: None,
            stream: None,
            via_scheduler: false,
            created_at: 1,
            completed_at: None,
        },
        speed: 0.0,
        eta: None,
        connections: 0,
        note: None,
    };
    patch(&mut v);
    v
}

fn list() -> Vec<DownloadView> {
    vec![
        view("a", |v| {
            v.record.status = DownloadStatus::Completed;
            v.record.category = Category::Video;
            v.record.created_at = 1;
        }),
        view("b", |v| {
            v.record.status = DownloadStatus::Downloading;
            v.record.created_at = 3;
        }),
        view("c", |v| {
            v.record.status = DownloadStatus::Scheduled;
            v.record.created_at = 2;
        }),
        view("d", |v| {
            v.record.status = DownloadStatus::Error;
            v.record.category = Category::Music;
            v.record.created_at = 4;
        }),
    ]
}

fn ids(list: &[DownloadView], filter: Filter) -> Vec<String> {
    filter_downloads(list, filter)
        .into_iter()
        .map(|d| d.record.id)
        .collect()
}

#[test]
fn filters_by_category_and_status_newest_first() {
    let list = list();
    assert_eq!(ids(&list, Filter::All), ["d", "b", "c", "a"]);
    assert_eq!(ids(&list, Filter::Category(Category::Video)), ["a"]);
    assert_eq!(ids(&list, Filter::Status(StatusFilter::Completed)), ["a"]);
    assert_eq!(ids(&list, Filter::Status(StatusFilter::Queue)), ["c"]);
    assert_eq!(
        ids(&list, Filter::Status(StatusFilter::Active)),
        ["d", "b", "c"]
    );
    assert!(matches_filter(&list[0], Filter::All));
}

#[test]
fn sidebar_counts_follow_the_filters() {
    let counts = sidebar_counts(&list());
    assert_eq!(counts.all, 4);
    assert_eq!(counts.category(Category::Video), 1);
    assert_eq!(counts.category(Category::Music), 1);
    assert_eq!(counts.category(Category::Archives), 2);
    assert_eq!(counts.category(Category::Images), 0);
    assert_eq!(counts.active, 3);
    assert_eq!(counts.completed, 1);
    assert_eq!(counts.queue, 1);
}

#[test]
fn category_icons_are_the_renderer_names() {
    let names: Vec<_> = Category::ALL.iter().map(|c| category_icon(*c)).collect();
    assert_eq!(
        names,
        ["video", "music", "app", "archive", "doc", "image", "file"]
    );
}

#[test]
fn row_of_a_downloading_file() {
    let v = view("a", |v| {
        v.record.status = DownloadStatus::Downloading;
        v.record.size = Some(2000);
        v.record.received = 500;
        v.speed = 2048.0;
        v.eta = Some(125.0);
    });
    let row = row_text(&v);
    assert_eq!(row.name, "a.zip");
    assert_eq!(row.size, "2.0 KB");
    assert_eq!(row.progress, 0.25);
    assert_eq!(row.status, "25%");
    assert_eq!(row.speed, "2.0 KB/s");
    assert_eq!(row.eta, "2 min 5 s");
}

#[test]
fn row_without_a_size_shows_received_bytes() {
    let v = view("a", |v| {
        v.record.status = DownloadStatus::Downloading;
        v.record.size = None;
        v.record.received = 1536;
    });
    let row = row_text(&v);
    assert_eq!(row.size, "—");
    assert_eq!(row.progress, 0.0);
    assert_eq!(row.status, "1.5 KB");
}

#[test]
fn row_status_labels() {
    let paused = view("a", |v| {
        v.record.status = DownloadStatus::Paused;
        v.record.received = 50;
    });
    assert_eq!(row_text(&paused).status, "Paused · 50%");
    assert_eq!(row_text(&paused).speed, "");
    assert_eq!(row_text(&paused).eta, "");

    let paused_unknown = view("a", |v| {
        v.record.status = DownloadStatus::Paused;
        v.record.size = None;
    });
    assert_eq!(row_text(&paused_unknown).status, "Paused");

    let done = view("a", |v| {
        v.record.status = DownloadStatus::Completed;
        v.record.received = 100;
    });
    assert_eq!(row_text(&done).status, "Completed");
    assert_eq!(row_text(&done).progress, 1.0);

    let done_unknown = view("a", |v| {
        v.record.status = DownloadStatus::Completed;
        v.record.size = None;
    });
    assert_eq!(row_text(&done_unknown).progress, 1.0);

    assert_eq!(row_text(&view("a", |_| {})).status, "Queued");
    assert_eq!(
        row_text(&view("a", |v| v.record.status = DownloadStatus::Error)).status,
        "Error"
    );
}

#[test]
fn row_note_wins_and_progress_is_capped() {
    let noted = view("a", |v| {
        v.record.status = DownloadStatus::Downloading;
        v.note = Some("Joining tracks".into());
    });
    assert_eq!(row_text(&noted).status, "Joining tracks");

    let over = view("a", |v| {
        v.record.status = DownloadStatus::Downloading;
        v.record.received = 250;
    });
    assert_eq!(row_text(&over).progress, 1.0);
}

#[test]
fn status_bar_text_counts_downloading_files() {
    let ok = BridgeStatus {
        ok: true,
        port: 47123,
        error: None,
    };
    let closed = BridgeStatus {
        ok: false,
        port: 47123,
        error: Some("in use".into()),
    };

    assert_eq!(
        status_bar_text(&[], &ok),
        (
            "Idle".to_string(),
            "Browser bridge: 127.0.0.1:47123".to_string()
        )
    );
    assert_eq!(status_bar_text(&list(), &closed).1, "Browser bridge closed");

    let two = vec![
        view("a", |v| {
            v.record.status = DownloadStatus::Downloading;
            v.speed = 1024.0;
        }),
        view("b", |v| {
            v.record.status = DownloadStatus::Downloading;
            v.speed = 1024.0;
        }),
        view("c", |_| {}),
    ];
    assert_eq!(status_bar_text(&two, &ok).0, "2 downloading · 2.0 KB/s");
}
