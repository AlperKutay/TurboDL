//! Quality labels and the two fixed choices of a stream (TS `media/quality.ts`).

use crate::format::to_fixed;
use crate::model::MediaFormatOption;

/// The "audio only" choice of a stream; converted to mp3 after download.
pub fn audio_only() -> MediaFormatOption {
    MediaFormatOption {
        id: "audio".into(),
        label: "Audio only (MP3)".into(),
        format_selector: "audio".into(),
        audio_only: true,
        height: None,
    }
}

/// The only quality of a media playlist that has no variants.
pub fn single_option() -> MediaFormatOption {
    MediaFormatOption {
        id: "media".into(),
        label: "Stream quality".into(),
        format_selector: "media".into(),
        audio_only: false,
        height: None,
    }
}

pub fn mbps(bandwidth: f64) -> String {
    format!("{} Mbps", to_fixed(bandwidth / 1e6, 1))
}

pub fn quality_label(height: Option<u32>, frame_rate: Option<f64>, bandwidth: f64) -> String {
    let Some(height) = height else {
        return mbps(bandwidth);
    };
    let fps = match frame_rate {
        Some(rate) if rate > 30.0 => format!("{}", (rate + 0.5).floor() as i64),
        _ => String::new(),
    };
    format!("{height}p{fps} · {}", mbps(bandwidth))
}
