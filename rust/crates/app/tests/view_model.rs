//! The window's view model: port of the `filters` cases of `apps/desktop/src/renderer/src/state.test.ts`
//! plus the text `DownloadTable.tsx` and `StatusBar.tsx` render from a `DownloadView`.

use std::collections::BTreeMap;

use chrono::FixedOffset;
use turbodl_app::core::BridgeStatus;
use turbodl_app::ui::model::{
    Filter, SegmentFill, StatusFilter, category_icon, details_text, filter_downloads,
    format_date_in, matches_filter, row_text, sidebar_counts, status_bar_text,
};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{Category, DownloadKind, DownloadRecord, DownloadStatus, Segment};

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
            extra: Default::default(),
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

#[test]
fn date_is_en_gb_in_the_given_zone() {
    // 2026-03-05 14:07:09 UTC
    let ts = 1_772_719_629_000;
    assert_eq!(
        format_date_in(ts, &FixedOffset::east_opt(0).unwrap()),
        "05/03/2026, 14:07"
    );
    assert_eq!(
        format_date_in(ts, &FixedOffset::east_opt(3 * 3600).unwrap()),
        "05/03/2026, 17:07"
    );
    assert_eq!(
        format_date_in(ts, &FixedOffset::west_opt(15 * 3600).unwrap()),
        "04/03/2026, 23:07"
    );
}

#[test]
fn row_has_date_and_tooltips() {
    let v = view("a", |v| {
        v.record.status = DownloadStatus::Error;
        v.record.error = Some("HTTP 500".into());
    });
    let row = row_text(&v);
    assert!(row.date.contains('/') && row.date.contains(", "));
    assert_eq!(row.status_tooltip, "HTTP 500");
    assert_eq!(row.name_tooltip, "a.zip");
    let plain = view("a", |v| v.record.status = DownloadStatus::Paused);
    assert_eq!(row_text(&plain).status_tooltip, "Paused · 0%");
    let noted = view("a", |v| v.note = Some("Joining".into()));
    assert_eq!(row_text(&noted).status_tooltip, "Joining");
}

#[test]
fn row_edge_cases() {
    let empty_note = view("a", |v| {
        v.record.status = DownloadStatus::Paused;
        v.note = Some(String::new());
    });
    assert_eq!(row_text(&empty_note).status, "Paused · 0%");

    let zero = view("a", |v| {
        v.record.status = DownloadStatus::Downloading;
        v.record.size = Some(0);
        v.record.received = 2048;
    });
    let row = row_text(&zero);
    assert_eq!(row.status, "2.0 KB");
    assert_eq!(row.progress, 0.0);

    let over = view("a", |v| {
        v.record.status = DownloadStatus::Downloading;
        v.record.received = 250;
    });
    assert_eq!(row_text(&over).status, "250%");
}

#[test]
fn details_header_downloaded_and_error() {
    let v = view("a", |v| {
        v.record.status = DownloadStatus::Error;
        v.record.size = Some(2048);
        v.record.received = 1024;
        v.record.error = Some("boom".into());
    });
    let t = details_text(&v);
    assert_eq!(t.filename, "a.zip");
    assert_eq!(t.status, "Error");
    assert_eq!(t.downloaded, "1.0 KB / 2.0 KB");
    assert_eq!(t.error.as_deref(), Some("boom"));
    let none = details_text(&view("a", |v| v.record.error = Some(String::new())));
    assert_eq!(none.error, None);
    assert_eq!(
        details_text(&view("a", |v| v.record.size = None)).downloaded,
        "0 B / —"
    );
}

#[test]
fn details_connection_text() {
    let conn = |f: fn(&mut DownloadView)| details_text(&view("a", f)).connection;
    assert_eq!(conn(|v| v.record.kind = DownloadKind::Ytdlp), "via yt-dlp");
    assert_eq!(
        conn(|v| {
            v.record.kind = DownloadKind::Ytdlp;
            v.record.status = DownloadStatus::Downloading;
        }),
        "via yt-dlp"
    );
    assert_eq!(
        conn(|v| {
            v.record.status = DownloadStatus::Downloading;
            v.connections = 8;
        }),
        "8 connections"
    );
    assert_eq!(conn(|v| v.record.resumable = true), "Can be resumed");
    assert_eq!(conn(|v| v.record.resumable = false), "Cannot be resumed");
}

#[test]
fn details_segment_bar() {
    // unknown size
    let unknown = details_text(&view("a", |v| v.record.size = None));
    assert_eq!(
        unknown.segments,
        [SegmentFill {
            left: 0.0,
            width: 0.0
        }]
    );
    let done = details_text(&view("a", |v| {
        v.record.size = None;
        v.record.status = DownloadStatus::Completed;
    }));
    assert_eq!(
        done.segments,
        [SegmentFill {
            left: 0.0,
            width: 1.0
        }]
    );

    // no segments: one stretch of what was received
    let single = details_text(&view("a", |v| v.record.received = 40));
    assert_eq!(
        single.segments,
        [SegmentFill {
            left: 0.0,
            width: 0.4
        }]
    );

    // several segments; received is capped at the segment's length
    let many = details_text(&view("a", |v| {
        v.record.segments = vec![
            Segment {
                start: 0,
                end: 49,
                received: 50,
            },
            Segment {
                start: 50,
                end: 99,
                received: 25,
            },
            Segment {
                start: 100,
                end: 109,
                received: 99,
            },
        ];
    }));
    assert_eq!(
        many.segments,
        [
            SegmentFill {
                left: 0.0,
                width: 0.5
            },
            SegmentFill {
                left: 0.5,
                width: 0.25
            },
            SegmentFill {
                left: 1.0,
                width: 0.1
            },
        ]
    );
}
