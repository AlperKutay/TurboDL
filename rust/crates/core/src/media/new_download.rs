//! Quality choice and the download record of a video (TS `media/new-download.ts`).

use std::collections::BTreeMap;

use serde_json::Map;

use crate::filename::sanitize_filename;
use crate::model::{
    BrowserCookie, Category, DownloadKind, MediaFormatOption, NewDownload, StreamInfo,
    StreamOrigin, StreamOutput,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct PickOptions {
    pub audio: bool,
    pub max_height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PickedFormat {
    pub option: MediaFormatOption,
    pub warning: Option<String>,
}

/// The quality a job takes: MP3 with `audio`, the highest not above `max_height`, else the best.
pub fn pick_format(options: &[MediaFormatOption], o: &PickOptions) -> Option<PickedFormat> {
    let picked = |option: &MediaFormatOption, warning| PickedFormat {
        option: option.clone(),
        warning,
    };
    if o.audio {
        return options
            .iter()
            .find(|x| x.audio_only)
            .map(|x| picked(x, None));
    }
    let video: Vec<&MediaFormatOption> = options.iter().filter(|x| !x.audio_only).collect();
    let first = video.first()?;
    let tall: Vec<&MediaFormatOption> = video
        .iter()
        .copied()
        .filter(|x| x.height.is_some())
        .collect();
    let (Some(max), false) = (o.max_height, tall.is_empty()) else {
        return Some(picked(first, None));
    };
    if let Some(fits) = tall.iter().find(|x| x.height.is_some_and(|h| h <= max)) {
        return Some(picked(fits, None));
    }
    let lowest = tall[tall.len() - 1];
    Some(picked(
        lowest,
        Some(format!(
            "No quality at or below {max}p; taking {}.",
            lowest.label
        )),
    ))
}

fn stream_record(
    url: String,
    page_url: String,
    title: &str,
    audio: bool,
    dir: String,
    headers: BTreeMap<String, String>,
    origin: StreamOrigin,
) -> NewDownload {
    let title = if title.is_empty() { "video" } else { title };
    NewDownload {
        kind: DownloadKind::Stream,
        url,
        page_url: Some(page_url),
        filename: format!(
            "{}.{}",
            sanitize_filename(title),
            if audio { "mp3" } else { "mp4" }
        ),
        dir,
        category: if audio {
            Category::Music
        } else {
            Category::Video
        },
        size: None,
        resumable: true,
        headers,
        ytdlp: None,
        stream: Some(StreamInfo {
            origin,
            output: if audio {
                StreamOutput::Mp3
            } else {
                StreamOutput::Mp4
            },
            tracks: Vec::new(),
            extra: Map::new(),
        }),
    }
}

#[derive(Debug, Clone)]
pub struct PageDownloadInput {
    pub page_url: String,
    pub title: String,
    pub option: MediaFormatOption,
    pub dir: String,
    pub headers: BTreeMap<String, String>,
    pub cookies: Option<Vec<BrowserCookie>>,
}

/// A page's chosen quality, fetched through yt-dlp's addresses (the media dialog's "format"
/// choice).
pub fn page_download(o: PageDownloadInput) -> NewDownload {
    let origin = StreamOrigin::Ytdlp {
        page_url: o.page_url.clone(),
        format_selector: o.option.format_selector.clone(),
        cookies: o.cookies,
        extra: Map::new(),
    };
    stream_record(
        o.page_url.clone(),
        o.page_url,
        &o.title,
        o.option.audio_only,
        o.dir,
        o.headers,
        origin,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Hls,
    Dash,
}

#[derive(Debug, Clone)]
pub struct StreamDownloadInput {
    pub url: String,
    pub page_url: String,
    pub kind: StreamKind,
    pub title: String,
    pub option: MediaFormatOption,
    pub dir: String,
    pub headers: BTreeMap<String, String>,
}

/// An HLS or DASH address's chosen quality, read by TurboDL itself.
pub fn stream_download(o: StreamDownloadInput) -> NewDownload {
    let audio = o.option.audio_only;
    let origin = match o.kind {
        StreamKind::Hls => StreamOrigin::Hls {
            url: o.url.clone(),
            variant: (o.option.id != "media").then(|| o.option.format_selector.clone()),
            extra: Map::new(),
        },
        StreamKind::Dash => StreamOrigin::Dash {
            url: o.url.clone(),
            video: (!audio).then(|| o.option.format_selector.clone()),
            audio: None,
            extra: Map::new(),
        },
    };
    stream_record(o.url, o.page_url, &o.title, audio, o.dir, o.headers, origin)
}
