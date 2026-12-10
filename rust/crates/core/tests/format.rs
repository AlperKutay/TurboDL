//! Port of `packages/shared/src/format.test.ts`.

use turbodl_core::format::{
    format_bytes, format_eta, format_percent, format_size, format_speed, status_label,
};
use turbodl_core::model::DownloadStatus;

#[test]
fn bytes_use_binary_units() {
    assert_eq!(format_size(Some(0)), "0 B");
    assert_eq!(format_size(Some(1023)), "1023 B");
    assert_eq!(format_size(Some(1536)), "1.5 KB");
    assert_eq!(format_size(Some(1024 * 1024)), "1.0 MB");
    assert_eq!(format_size(Some(150 * 1024 * 1024)), "150 MB");
    assert_eq!(format_size(None), "—");
}

#[test]
fn bytes_round_ties_up_like_javascript() {
    assert_eq!(format_size(Some(1280)), "1.3 KB"); // 1.25
    assert_eq!(format_bytes(Some(100.5 * 1024.0)), "101 KB");
    assert_eq!(format_bytes(Some(0.5)), "1 B");
    assert_eq!(format_bytes(Some(f64::NAN)), "—");
    assert_eq!(format_bytes(Some(-1.0)), "—");
    assert_eq!(format_size(Some(1024u64.pow(4) * 2048)), "2048 TB");
}

#[test]
fn speed() {
    assert_eq!(format_speed(0.0), "—");
    assert_eq!(format_speed(2048.0), "2.0 KB/s");
}

#[test]
fn eta_durations() {
    assert_eq!(format_eta(Some(45.0)), "45 s");
    assert_eq!(format_eta(Some(125.0)), "2 min 5 s");
    assert_eq!(format_eta(Some(3700.0)), "1 h 1 min");
    assert_eq!(format_eta(Some(90000.0)), "1 d 1 h");
    assert_eq!(format_eta(Some(59.5)), "1 min 0 s");
    assert_eq!(format_eta(None), "—");
    assert_eq!(format_eta(Some(f64::INFINITY)), "—");
}

#[test]
fn percentages() {
    assert_eq!(format_percent(50, Some(200)), "25%");
    assert_eq!(format_percent(1, None), "—");
    assert_eq!(format_percent(1, Some(0)), "—");
}

#[test]
fn status_labels() {
    assert_eq!(status_label(DownloadStatus::Downloading), "Downloading");
    assert_eq!(status_label(DownloadStatus::Scheduled), "Scheduled");
}
