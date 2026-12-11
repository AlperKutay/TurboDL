//! What the window shows, without any UI: filters and counts (TS `state.ts`), category icons
//! (`ui.ts`) and the text of a table row and the status bar (`DownloadTable.tsx`, `StatusBar.tsx`).

use std::collections::HashMap;

use chrono::{DateTime, Local, TimeZone};
use turbodl_core::format::{format_eta, format_percent, format_size, format_speed, status_label};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{Category, DownloadKind, DownloadStatus, Segment};

use crate::core::BridgeStatus;

/// How a captured media item reads in the video window ("HLS stream", ...): core's text, so the
/// UI modules don't reach into the media engine.
pub use turbodl_core::media::describe_media;

/// The sidebar's status filters (TS `Filter` with `kind: "status"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    /// Everything not completed.
    Active,
    Completed,
    /// Queued or scheduled.
    Queue,
}

/// Which downloads the table lists (TS `Filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Category(Category),
    Status(StatusFilter),
}

/// TS `matchesFilter`.
pub fn matches_filter(d: &DownloadView, filter: Filter) -> bool {
    let status = d.record.status;
    match filter {
        Filter::All => true,
        Filter::Category(category) => d.record.category == category,
        Filter::Status(StatusFilter::Completed) => status == DownloadStatus::Completed,
        Filter::Status(StatusFilter::Queue) => {
            matches!(status, DownloadStatus::Queued | DownloadStatus::Scheduled)
        }
        Filter::Status(StatusFilter::Active) => status != DownloadStatus::Completed,
    }
}

/// TS `filterDownloads`: the matching downloads, newest first.
pub fn filter_downloads(list: &[DownloadView], filter: Filter) -> Vec<DownloadView> {
    let mut found: Vec<DownloadView> = list
        .iter()
        .filter(|d| matches_filter(d, filter))
        .cloned()
        .collect();
    found.sort_by_key(|d| std::cmp::Reverse(d.record.created_at));
    found
}

/// The numbers beside the sidebar's items.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub all: usize,
    pub categories: HashMap<Category, usize>,
    pub active: usize,
    pub completed: usize,
    pub queue: usize,
}

impl Counts {
    pub fn category(&self, category: Category) -> usize {
        self.categories.get(&category).copied().unwrap_or(0)
    }
}

/// How many downloads each sidebar item lists.
pub fn sidebar_counts(list: &[DownloadView]) -> Counts {
    let count = |filter| list.iter().filter(|d| matches_filter(d, filter)).count();
    Counts {
        all: list.len(),
        categories: Category::ALL
            .iter()
            .map(|c| (*c, count(Filter::Category(*c))))
            .collect(),
        active: count(Filter::Status(StatusFilter::Active)),
        completed: count(Filter::Status(StatusFilter::Completed)),
        queue: count(Filter::Status(StatusFilter::Queue)),
    }
}

/// TS `CATEGORY_ICONS`: the name of the renderer's `IconName` a category uses.
pub fn category_icon(category: Category) -> &'static str {
    match category {
        Category::Video => "video",
        Category::Music => "music",
        Category::Programs => "app",
        Category::Archives => "archive",
        Category::Documents => "doc",
        Category::Images => "image",
        Category::Other => "file",
    }
}

/// The cells of one table row.
#[derive(Debug, Clone, PartialEq)]
pub struct RowText {
    pub name: String,
    pub size: String,
    /// 0.0 to 1.0, the width of the progress fill.
    pub progress: f32,
    /// The progress bar's label.
    pub status: String,
    pub speed: String,
    pub eta: String,
    /// The "Added" cell, local time.
    pub date: String,
    /// The progress bar's tooltip: the error, else the label.
    pub status_tooltip: String,
    /// The file name's tooltip.
    pub name_tooltip: String,
}

/// TS `formatDate` in a given zone: en-GB "dd/mm/yyyy, hh:mm".
pub fn format_date_in<Tz: TimeZone>(ts_ms: i64, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match DateTime::from_timestamp_millis(ts_ms) {
        Some(utc) => utc
            .with_timezone(zone)
            .format("%d/%m/%Y, %H:%M")
            .to_string(),
        None => "Invalid Date".to_string(),
    }
}

/// TS `formatDate`: local time.
pub fn format_date(ts_ms: i64) -> String {
    format_date_in(ts_ms, &Local)
}

/// What `DownloadTable.tsx` renders for a download.
pub fn row_text(d: &DownloadView) -> RowText {
    let r = &d.record;
    let progress = match r.size {
        Some(size) if size > 0 => (r.received as f64 / size as f64).min(1.0) as f32,
        _ if r.status == DownloadStatus::Completed => 1.0,
        _ => 0.0,
    };
    let known_size = r.size.filter(|s| *s > 0);
    let status = if let Some(note) = d.note.as_ref().filter(|n| !n.is_empty()) {
        note.clone()
    } else {
        match (r.status, known_size) {
            (DownloadStatus::Downloading, Some(_)) => format_percent(r.received, r.size),
            (DownloadStatus::Downloading, None) => format_size(Some(r.received)),
            (DownloadStatus::Paused, Some(_)) => format!(
                "{} · {}",
                status_label(DownloadStatus::Paused),
                format_percent(r.received, r.size)
            ),
            (status, _) => status_label(status).to_string(),
        }
    };
    let status_tooltip = r
        .error
        .clone()
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| status.clone());
    let downloading = r.status == DownloadStatus::Downloading;
    RowText {
        name: r.filename.clone(),
        size: format_size(r.size),
        progress,
        status,
        speed: if downloading {
            format_speed(d.speed)
        } else {
            String::new()
        },
        eta: if downloading {
            format_eta(d.eta)
        } else {
            String::new()
        },
        date: format_date(r.created_at),
        status_tooltip,
        name_tooltip: r.filename.clone(),
    }
}

/// One filled stretch of the details panel's segment bar, as fractions of its width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentFill {
    pub left: f32,
    pub width: f32,
}

/// The texts of the details panel (`DetailsPanel.tsx`).
#[derive(Debug, Clone, PartialEq)]
pub struct DetailsText {
    pub filename: String,
    /// The badge.
    pub status: &'static str,
    /// "Downloaded" row: "received / size".
    pub downloaded: String,
    pub connection: String,
    pub error: Option<String>,
    pub segments: Vec<SegmentFill>,
}

/// TS `connectionText`.
fn connection_text(d: &DownloadView) -> String {
    if d.record.kind == DownloadKind::Ytdlp {
        "via yt-dlp".to_string()
    } else if d.record.status == DownloadStatus::Downloading {
        format!("{} connections", d.connections)
    } else if d.record.resumable {
        "Can be resumed".to_string()
    } else {
        "Cannot be resumed".to_string()
    }
}

/// What `DetailsPanel.tsx` renders for a download.
pub fn details_text(d: &DownloadView) -> DetailsText {
    let r = &d.record;
    let segments = match r.size.filter(|s| *s > 0) {
        None => vec![SegmentFill {
            left: 0.0,
            width: if r.status == DownloadStatus::Completed {
                1.0
            } else {
                0.0
            },
        }],
        Some(size) => {
            let whole = [Segment {
                start: 0,
                end: size - 1,
                received: r.received,
            }];
            let list = if r.segments.is_empty() {
                &whole[..]
            } else {
                &r.segments[..]
            };
            list.iter()
                .map(|s| SegmentFill {
                    left: (s.start as f64 / size as f64) as f32,
                    width: (s.received.min(s.end.saturating_sub(s.start) + 1) as f64 / size as f64)
                        as f32,
                })
                .collect()
        }
    };
    DetailsText {
        filename: r.filename.clone(),
        status: status_label(r.status),
        downloaded: format!(
            "{} / {}",
            format_size(Some(r.received)),
            format_size(r.size)
        ),
        connection: connection_text(d),
        error: r.error.clone().filter(|e| !e.is_empty()),
        segments,
    }
}

/// What `StatusBar.tsx` renders: the downloads' summary and the bridge's state.
pub fn status_bar_text(list: &[DownloadView], bridge: &BridgeStatus) -> (String, String) {
    let active: Vec<&DownloadView> = list
        .iter()
        .filter(|d| d.record.status == DownloadStatus::Downloading)
        .collect();
    let speed: f64 = active.iter().map(|d| d.speed).sum();
    let left = if active.is_empty() {
        "Idle".to_string()
    } else {
        format!("{} downloading · {}", active.len(), format_speed(speed))
    };
    let right = if bridge.ok {
        format!("Browser bridge: 127.0.0.1:{}", bridge.port)
    } else {
        "Browser bridge closed".to_string()
    };
    (left, right)
}
