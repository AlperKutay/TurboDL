//! A file, page or stream link as a job (TS `jobs/web-job.ts`): one download, followed to its end. Its probe and its
//! yt-dlp or playlist read wait for a place among the web jobs' few ([`Gate`]); the place is let go before the
//! download is added.
//!
//! Unlike the TS, the probe and yt-dlp hear the job's cancel: a job cancelled while it reads stops reading at once.
//! It ends the same way (cancelled), only sooner. yt-dlp also hears the app's quit (a deliberate deviation: TS lets
//! it finish, or dies with the app): `media_info` then answers `Aborted`, and the job ends cancelled, reason
//! `stopped`, "TurboDL is quitting." (stopped by the app, not by its client). The TS `manager.add` can throw; the Rust one can't, so a folder
//! that can't be made fails the download, and the job with the download's error.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::follow_downloads::{FollowOutcome, follow_downloads};
use super::gate::Gate;
use super::job_record::{JobOutcome, JobRecord};
use super::model::{JobKind, JobReason};
use crate::categories::categorize;
use crate::consts::QUITTING;
use crate::engine::http::EngineError;
use crate::engine::probe::ProbeResult;
use crate::filename::{decode_uri_component, sanitize_filename, split_ext};
use crate::manager::{DownloadManager, Mode};
use crate::media::new_download::{
    PageDownloadInput, PickOptions, StreamDownloadInput, StreamKind, page_download, pick_format,
    stream_download,
};
use crate::media::resolve::StreamKind as PlaylistKind;
use crate::media::ytdlp::{format_options_from_info, login_hint, needs_login};
use crate::media::{MediaResponseInfo, classify_media};
use crate::model::{Category, DownloadKind, MediaFormatOption, MediaKind, NewDownload};

/// A link's probe (the app's: 15 s, no headers), called off with the job.
pub type WebProbe = Arc<
    dyn Fn(String, CancellationToken) -> BoxFuture<'static, Result<ProbeResult, EngineError>>
        + Send
        + Sync,
>;
/// yt-dlp's `-J` for a page (tools made ready first); fails with yt-dlp's message, or `Aborted` when the job's
/// cancel or the app's quit called it off.
pub type WebMediaInfo = Arc<
    dyn Fn(String, CancellationToken) -> BoxFuture<'static, Result<Value, EngineError>>
        + Send
        + Sync,
>;
/// An HLS or DASH address's qualities, read by TurboDL itself.
pub type WebStreamOptions = Arc<
    dyn Fn(PlaylistKind, String) -> BoxFuture<'static, Result<Vec<MediaFormatOption>, EngineError>>
        + Send
        + Sync,
>;

/// What a file, page or stream job needs from the app.
#[derive(Clone)]
pub struct WebJobDeps {
    pub manager: Arc<DownloadManager>,
    pub probe: WebProbe,
    pub media_info: WebMediaInfo,
    pub stream_options: WebStreamOptions,
    /// The folder of a category's downloads.
    pub category_dir: Arc<dyn Fn(Category) -> String + Send + Sync>,
    /// The places web jobs share for probing and asking yt-dlp or a stream's playlist; a job holds one until its
    /// download is made.
    pub slots: Gate,
}

fn fail(job: &JobRecord, reason: JobReason, error: &str) {
    job.end(JobOutcome::failed(reason, error));
}

/// A text the client gave, as JS reads it: an empty one is none.
fn given(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| !t.is_empty())
}

/// The download's own extension wins over the one in the name a client gave.
fn media_name(name: &str, download: &NewDownload) -> String {
    // a stream's name always ends in `.mp4` or `.mp3`
    let wanted = download
        .filename
        .rfind('.')
        .map_or("", |dot| &download.filename[dot..]);
    let safe = sanitize_filename(name);
    let (base, ext) = split_ext(&safe);
    if ext.to_lowercase() == wanted {
        return safe;
    }
    // only a media file's extension goes: "Episode 1.5 Final" has none
    let base = match categorize(&safe, None) {
        Category::Video | Category::Music => base,
        _ => &safe,
    };
    format!("{base}{wanted}")
}

/// A stream's title: its address's last path segment without its extension, else "video".
fn stream_title(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else {
        return "video".to_string();
    };
    let last = parsed
        .path()
        .split('/')
        .rfind(|s| !s.is_empty())
        .unwrap_or("");
    // a segment that doesn't decode stays as it is
    let decoded = decode_uri_component(last).unwrap_or_else(|| last.to_string());
    let (base, _) = split_ext(&decoded);
    if base.is_empty() {
        "video".to_string()
    } else {
        base.to_string()
    }
}

/// Turns a file, page or stream link into one download and follows it to its end.
pub async fn run_web_job(job: JobRecord, deps: WebJobDeps) {
    job.start();
    let Some(place) = deps.slots.take(job.cancel_token()).await else {
        // cancelled while it waited for a place
        return job.end(JobOutcome::cancelled());
    };
    let item = prepare(&job, &deps).await;
    drop(place);
    let Some(item) = item else {
        return;
    };
    let id = deps.manager.add(item, Mode::Now).id;
    match follow_downloads(&deps.manager, &[id], &job).await {
        FollowOutcome::Completed => job.end(JobOutcome::done()),
        FollowOutcome::Error(message) => fail(&job, JobReason::Error, &message),
        FollowOutcome::Stopped(message) => job.end(JobOutcome::stopped(message)),
        FollowOutcome::Cancelled => job.end(JobOutcome::cancelled()),
    }
}

/// The job's download, made from the link's probe and, for a page or a stream, its qualities; `None` once the job
/// has ended.
async fn prepare(job: &JobRecord, deps: &WebJobDeps) -> Option<NewDownload> {
    let request = job.request();
    let url = request.url.clone();
    let cancel = job.cancel_token();
    let cancelled = || {
        let called_off = cancel.is_cancelled();
        if called_off {
            job.end(JobOutcome::cancelled());
        }
        called_off
    };

    // cancelled the moment its place came
    if cancelled() {
        return None;
    }

    let info = match (deps.probe)(url.clone(), cancel.clone()).await {
        Ok(info) => info,
        Err(err) => {
            if cancelled() {
                return None;
            }
            match err {
                EngineError::Http(404 | 410) => fail(job, JobReason::NotFound, &err.to_string()),
                _ => fail(job, JobReason::Error, &err.to_string()),
            }
            return None;
        }
    };
    if cancelled() {
        return None;
    }

    let kind = classify_media(&MediaResponseInfo {
        url: url.clone(),
        content_type: info.mime.clone(),
        size: None,
    });
    let stream = match kind {
        Some(MediaKind::Hls) => Some((PlaylistKind::Hls, StreamKind::Hls)),
        Some(MediaKind::Dash) => Some((PlaylistKind::Dash, StreamKind::Dash)),
        _ => None,
    };
    if let Some((playlist, kind)) = stream {
        job.set_kind(JobKind::Media);
        let formats = match (deps.stream_options)(playlist, url.clone()).await {
            Ok(formats) => formats,
            Err(err) => {
                if !cancelled() {
                    fail(job, JobReason::Unsupported, &err.to_string());
                }
                return None;
            }
        };
        if cancelled() {
            return None;
        }
        let title = stream_title(&url);
        return pick_media(job, deps, &formats, |option, dir| {
            stream_download(StreamDownloadInput {
                url: url.clone(),
                page_url: url.clone(),
                kind,
                title,
                option,
                dir,
                headers: Default::default(),
            })
        });
    }
    if info.mime.as_deref() == Some("text/html") {
        job.set_kind(JobKind::Media);
        let page = match (deps.media_info)(url.clone(), cancel.clone()).await {
            Ok(page) => page,
            Err(err) => {
                if cancelled() {
                    return None;
                }
                // not the job's cancel: the app's quit
                if matches!(err, EngineError::Aborted) {
                    job.end(JobOutcome::stopped(QUITTING));
                    return None;
                }
                let reason = err.to_string();
                if needs_login(&reason) {
                    fail(job, JobReason::SignInRequired, &login_hint(&reason, false));
                } else {
                    fail(job, JobReason::Unsupported, &reason);
                }
                return None;
            }
        };
        if cancelled() {
            return None;
        }
        let (title, formats) = format_options_from_info(&page);
        return pick_media(job, deps, &formats, |option, dir| {
            page_download(PageDownloadInput {
                page_url: url.clone(),
                title,
                option,
                dir,
                headers: Default::default(),
                cookies: None,
            })
        });
    }
    let filename = sanitize_filename(
        given(&request.name)
            .or(info.filename.as_deref().filter(|f| !f.is_empty()))
            .unwrap_or("download"),
    );
    let category = categorize(&filename, info.mime.as_deref());
    Some(NewDownload {
        kind: DownloadKind::Http,
        url,
        page_url: None,
        dir: dir_for(job, deps, category),
        filename,
        category,
        size: info.size,
        resumable: info.resumable,
        headers: Default::default(),
        ytdlp: None,
        stream: None,
    })
}

/// The job's `dir`, else the category's folder.
fn dir_for(job: &JobRecord, deps: &WebJobDeps, category: Category) -> String {
    match given(&job.request().dir) {
        Some(dir) => dir.to_string(),
        None => (deps.category_dir)(category),
    }
}

/// The quality the job asked for, as a download named and placed as the job asks; `None` once the job has failed.
fn pick_media(
    job: &JobRecord,
    deps: &WebJobDeps,
    formats: &[MediaFormatOption],
    build: impl FnOnce(MediaFormatOption, String) -> NewDownload,
) -> Option<NewDownload> {
    let options = job.request().options.clone().unwrap_or_default();
    let audio = options.audio == Some(true);
    let pick = PickOptions {
        audio,
        max_height: options.max_height,
    };
    let Some(picked) = pick_format(formats, &pick) else {
        let error = if audio {
            "This video has no audio-only choice."
        } else {
            "No quality to download."
        };
        fail(job, JobReason::Unsupported, error);
        return None;
    };
    if let Some(warning) = &picked.warning {
        job.warn(warning);
    }
    let category = if picked.option.audio_only {
        Category::Music
    } else {
        Category::Video
    };
    let dir = dir_for(job, deps, category);
    let mut made = build(picked.option, dir);
    if let Some(name) = given(&job.request().name) {
        made.filename = media_name(name, &made);
    }
    Some(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_stream_by_its_addresss_last_segment() {
        assert_eq!(stream_title("https://cdn.test/live/master.m3u8"), "master");
        assert_eq!(stream_title("https://cdn.test/a/Caf%C3%A9.mpd"), "Café");
        assert_eq!(
            stream_title("https://cdn.test/a/100%25%zz.m3u8"),
            "100%25%zz"
        );
        assert_eq!(stream_title("https://cdn.test/a/b/"), "b");
        assert_eq!(stream_title("https://cdn.test/"), "video");
        assert_eq!(stream_title("https://cdn.test/.m3u8"), ".m3u8");
        assert_eq!(stream_title("not a url"), "video");
    }
}
