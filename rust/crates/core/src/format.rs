//! Text for sizes, speeds and times (port of `packages/shared/src/format.ts`). The output matches
//! the TypeScript functions character for character.

use crate::model::DownloadStatus;

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
const DASH: &str = "—";

/// JavaScript's `Number.prototype.toFixed` for non-negative values: ties of the exact binary value
/// round up (Rust's `{:.N}` rounds them to even).
pub(crate) fn to_fixed(value: f64, decimals: usize) -> String {
    let exact = format!("{value:.60}");
    let (whole, fraction) = exact.split_once('.').unwrap_or((&exact, ""));
    let tail = &fraction[decimals.min(fraction.len())..];
    let tie = tail.starts_with('5') && tail[1..].bytes().all(|b| b == b'0');
    if !tie {
        return format!("{value:.decimals$}");
    }
    // Exactly halfway: truncate, then add one unit in the last place.
    let scale = 10f64.powi(decimals as i32);
    let truncated = format!("{whole}.{}", &fraction[..decimals])
        .parse::<f64>()
        .unwrap_or(0.0);
    format!("{:.decimals$}", truncated + 1.0 / scale)
}

/// TS `formatBytes`: binary units, "—" for a missing size.
pub fn format_bytes(bytes: Option<f64>) -> String {
    let Some(bytes) = bytes.filter(|b| b.is_finite() && *b >= 0.0) else {
        return DASH.to_string();
    };
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let text = if unit == 0 {
        // JS `Math.round` rounds ties up.
        format!("{}", (value + 0.5).floor())
    } else {
        to_fixed(value, if value >= 100.0 { 0 } else { 1 })
    };
    format!("{text} {}", UNITS[unit])
}

/// `format_bytes` for a whole number of bytes.
pub fn format_size(bytes: Option<u64>) -> String {
    format_bytes(bytes.map(|b| b as f64))
}

/// TS `formatSpeed`.
pub fn format_speed(bytes_per_second: f64) -> String {
    if bytes_per_second > 0.0 {
        format!("{}/s", format_bytes(Some(bytes_per_second)))
    } else {
        DASH.to_string()
    }
}

/// TS `formatDuration`, the "time left" text.
pub fn format_eta(seconds: Option<f64>) -> String {
    let Some(seconds) = seconds.filter(|s| s.is_finite() && *s >= 0.0) else {
        return DASH.to_string();
    };
    let s = (seconds + 0.5).floor() as u64;
    if s < 60 {
        return format!("{s} s");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m} min {} s", s % 60);
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h} h {} min", m % 60);
    }
    format!("{} d {} h", h / 24, h % 24)
}

/// TS `formatPercent`: whole percent, "—" without a known size.
pub fn format_percent(received: u64, size: Option<u64>) -> String {
    match size {
        Some(size) if size > 0 => format!("{}%", (received as f64 / size as f64 * 100.0).floor()),
        _ => DASH.to_string(),
    }
}

/// TS `STATUS_LABELS`.
pub fn status_label(status: DownloadStatus) -> &'static str {
    match status {
        DownloadStatus::Queued => "Queued",
        DownloadStatus::Scheduled => "Scheduled",
        DownloadStatus::Downloading => "Downloading",
        DownloadStatus::Paused => "Paused",
        DownloadStatus::Completed => "Completed",
        DownloadStatus::Error => "Error",
    }
}
