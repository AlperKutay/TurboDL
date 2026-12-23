//! A video downloaded by TurboDL's own engine (TS `media/stream-task.ts`): the origin is resolved
//! on every start, each track is fetched as one file (the segmented HTTP engine) or as fragments,
//! and the tracks are joined with ffmpeg. What TurboDL can't fetch itself goes to yt-dlp's own
//! downloader; DRM is refused by the resolver before anything is written.
//!
//! In the TS the tracks' inner records are shared objects; here the inner HTTP task and the
//! fragment downloader own theirs, and their live state is copied into the record's track list
//! every 250 ms, when the record is read, and when a track ends.
//!
//! Unlike the TS, a track the server refuses (403) does not end the download at once: YouTube
//! refuses a freshly issued `https` format address for about the first 2 s, then serves it, and
//! the track starts within milliseconds of the resolve. The same address is tried again after
//! 1 s, 2 s, 3 s, 5 s and 8 s (each track has its own waits); resolving again right away would
//! only get another brand-new address, refused the same way. Only when the same address was
//! refused through every wait are the addresses resolved once more (as a Resume does) and the
//! waits start over; after that it fails with the same "Access denied (403)…" text. Finished
//! tracks and fragments are kept throughout, and a pause during a wait stops at once.
//!
//! There is no fixed wait before a fresh address's first request: the refusal window is measured
//! from when yt-dlp issued the address, is server-side and varies, and the first retries already
//! cover it, so a host-specific delay would only slow down every address that is served at once.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use serde_json::Map;
use tokio_util::sync::CancellationToken;

use super::cookies::cookies_from_header;
use super::mux::{MuxInput, can_skip_mux, mux};
use super::resolve::{Resolved, Resolver, TrackPlan, TrackSource};
use super::ytdlp::DEFAULT_FORMAT;
use crate::consts::TEMP_SUFFIX;
use crate::engine::fragments::{FragmentPlan, FragmentRunOptions, download_fragments};
use crate::engine::http::{EngineError, HttpClient, http_error_message};
use crate::engine::speed::{SpeedMeter, estimate_eta};
use crate::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use crate::engine::worker::lock;
use crate::filename::{split_ext, unique_name};
use crate::model::{
    DownloadKind, DownloadRecord, DownloadStatus, FragProgress, StreamOrigin, StreamOutput,
    StreamTrackState, YtdlpOptions,
};

pub const MUX_SUFFIX: &str = ".turbodl-mux";
const RESOLVING: &str = "Getting video addresses…";
const JOINING: &str = "Joining…";
const RETRYING: &str = "Refused by the server, trying again…";
const MISSING: &str = "Stream information is missing.";
const INCOMPLETE: &str = "The download could not be completed.";
const TICK: Duration = Duration::from_millis(250);
/// The waits before fetching a track the server refused (403) again from the same address.
pub const REFUSED_WAITS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
    Duration::from_secs(5),
    Duration::from_secs(8),
];

/// Looks at a joined track's file that can't be deleted, and the wait between them.
const CLEAN_UP_TRIES: u32 = 5;
const CLEAN_UP_WAIT: Duration = Duration::from_millis(200);

pub fn track_file_name(filename: &str, index: usize) -> String {
    format!("{filename}.turbodl-t{index}")
}

/// Where a track's finished file is.
fn track_path(record: &DownloadRecord, index: usize, track: &StreamTrackState) -> PathBuf {
    Path::new(&record.dir).join(match &track.file {
        Some(file) => file.filename.clone(),
        None => track_file_name(&record.filename, index),
    })
}

/// Every temp file an unfinished stream download may have left (removed with "delete files").
pub fn stream_temp_files(record: &DownloadRecord) -> Vec<PathBuf> {
    let dir = Path::new(&record.dir);
    let mut files = Vec::new();
    for (i, track) in record
        .stream
        .iter()
        .flat_map(|s| s.tracks.iter())
        .enumerate()
    {
        let own = track_file_name(&record.filename, i);
        let mut names = vec![own.clone()];
        if let Some(file) = &track.file
            && file.filename != own
        {
            names.push(file.filename.clone());
        }
        for name in names {
            files.push(dir.join(&name));
            files.push(dir.join(format!("{name}{TEMP_SUFFIX}")));
        }
    }
    files.push(dir.join(format!("{}{MUX_SUFFIX}", record.filename)));
    files
}

/// yt-dlp's own downloader, for streams TurboDL does not handle (live, unusual protocols).
pub type FallbackFn = Arc<dyn Fn(DownloadRecord) -> Arc<dyn TaskHandle> + Send + Sync>;

#[derive(Clone)]
pub struct StreamTaskOptions {
    pub client: HttpClient,
    pub connections: Arc<dyn Fn() -> usize + Send + Sync>,
    /// `None`: tracks can't be joined (a single progressive mp4 still works).
    pub ffmpeg_path: Option<PathBuf>,
    pub resolve: Resolver,
    pub fallback: FallbackFn,
    pub idle_timeout: Duration,
    pub retry_base: Duration,
    /// How long to wait before each new try of a track the server refused (403), from the same
    /// address; one entry per extra try. When they are used up, the addresses are resolved once
    /// more and the waits start over.
    pub refused_waits: Vec<Duration>,
}

impl StreamTaskOptions {
    /// Options with the engine's defaults: 30 s idle timeout, retries from 1 s, a refused track
    /// tried again after `REFUSED_WAITS`.
    pub fn new(
        client: HttpClient,
        connections: Arc<dyn Fn() -> usize + Send + Sync>,
        ffmpeg_path: Option<PathBuf>,
        resolve: Resolver,
        fallback: FallbackFn,
    ) -> Self {
        Self {
            client,
            connections,
            ffmpeg_path,
            resolve,
            fallback,
            idle_timeout: Duration::from_secs(30),
            retry_base: Duration::from_secs(1),
            refused_waits: REFUSED_WAITS.to_vec(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Resolve,
    Download,
    /// Waiting to try a refused track again.
    Retry,
    Mux,
}

/// Downloads a video's tracks with TurboDL's own engine, then joins them with ffmpeg.
pub struct StreamTask {
    record: Mutex<DownloadRecord>,
    opts: StreamTaskOptions,
    stage: Mutex<Option<Stage>>,
    /// The file track being fetched: its index and inner HTTP download.
    sub: Mutex<Option<(usize, Arc<HttpDownloadTask>)>>,
    /// The fragment track being fetched: its index and live progress.
    frag: Mutex<Option<(usize, Arc<Mutex<FragProgress>>)>>,
    /// yt-dlp's downloader doing the whole download.
    delegate: Mutex<Option<Arc<dyn TaskHandle>>>,
    meter: Arc<Mutex<SpeedMeter>>,
    pause_requested: AtomicBool,
    /// Set while a run is going.
    cancel: Mutex<Option<CancellationToken>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Deletes `path`; a file already gone is fine (fs `rm` with `force`).
async fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(err) if err.kind() != ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// The record's size and received bytes from its tracks; a fragment track that has not finished
/// is estimated from its fragments so far.
fn update_totals(rec: &mut DownloadRecord) {
    let Some(stream) = &rec.stream else { return };
    if stream.tracks.is_empty() {
        return;
    }
    let (mut size, mut known, mut received) = (0u64, true, 0u64);
    for t in &stream.tracks {
        if let Some(file) = &t.file {
            received += file.received;
            match file.size {
                Some(s) => size += s,
                None => known = false,
            }
        } else if let Some(frag) = &t.frag {
            received += frag.bytes;
            if t.done {
                size += frag.bytes;
            } else if frag.done > 0 && frag.count > 0 {
                size += ((frag.bytes as f64 / frag.done as f64) * frag.count as f64).round() as u64;
            } else {
                known = false;
            }
        } else {
            known = false;
        }
    }
    rec.received = received;
    rec.size = known.then_some(size);
}

fn track_mut(rec: &mut DownloadRecord, index: usize) -> Option<&mut StreamTrackState> {
    rec.stream.as_mut().and_then(|s| s.tracks.get_mut(index))
}

/// The record yt-dlp's downloader works on in place of a stream record.
fn shadow_of(rec: &DownloadRecord) -> DownloadRecord {
    let info = rec.stream.as_ref();
    let audio_only = info.is_some_and(|s| s.output == StreamOutput::Mp3);
    let (url, format_selector, cookies) = match info.map(|s| &s.origin) {
        Some(StreamOrigin::Ytdlp {
            page_url,
            format_selector,
            cookies,
            ..
        }) => (page_url.clone(), format_selector.clone(), cookies.clone()),
        Some(StreamOrigin::Hls { url, .. } | StreamOrigin::Dash { url, .. }) => {
            // yt-dlp is given no Cookie header, which would reach every host: a cookie list for the stream's own
            let header = rec
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("cookie"));
            let cookies = cookies_from_header(header.map(|(_, value)| value.as_str()), url);
            (
                url.clone(),
                DEFAULT_FORMAT.to_string(),
                (!cookies.is_empty()).then_some(cookies),
            )
        }
        // the resolver refuses these before a fallback
        Some(StreamOrigin::Other(_)) | None => (rec.url.clone(), DEFAULT_FORMAT.to_string(), None),
    };
    DownloadRecord {
        kind: DownloadKind::Ytdlp,
        stream: None,
        segments: Vec::new(),
        received: 0,
        size: None,
        url,
        ytdlp: Some(YtdlpOptions {
            format_selector,
            audio_only,
            cookies,
            extra: Map::new(),
        }),
        ..rec.clone()
    }
}

impl StreamTask {
    pub fn new(record: DownloadRecord, opts: StreamTaskOptions) -> Self {
        Self {
            record: Mutex::new(record),
            opts,
            stage: Mutex::new(None),
            sub: Mutex::new(None),
            frag: Mutex::new(None),
            delegate: Mutex::new(None),
            meter: Arc::new(Mutex::new(SpeedMeter::default())),
            pause_requested: AtomicBool::new(false),
            cancel: Mutex::new(None),
        }
    }

    fn paused(&self) -> bool {
        self.pause_requested.load(Ordering::SeqCst)
    }

    fn set_stage(&self, stage: Option<Stage>) {
        *lock(&self.stage) = stage;
    }

    /// Copies the running track's live state into the record and adds up the totals; while
    /// yt-dlp's downloader runs, mirrors its bytes instead.
    ///
    /// The slot locks are held until the record is written: a track's (or the fallback's) final
    /// state is written under the same lock, so a snapshot taken before it can't land after it.
    /// Lock order everywhere: cancel, delegate, sub, frag, then the inner task's, then the record.
    fn refresh(&self) {
        {
            let delegate = lock(&self.delegate);
            if let Some(task) = delegate.as_ref() {
                let shadow = task.record();
                let mut rec = lock(&self.record);
                rec.received = shadow.received;
                rec.size = shadow.size;
                return;
            }
        }
        let sub_slot = lock(&self.sub);
        let frag_slot = lock(&self.frag);
        let sub = sub_slot.as_ref().map(|(i, t)| (*i, t.record()));
        let frag = frag_slot.as_ref().map(|(i, p)| (*i, lock(p).clone()));
        let mut rec = lock(&self.record);
        if let Some((i, file)) = sub
            && let Some(track) = track_mut(&mut rec, i)
        {
            track.file = Some(Box::new(file));
        }
        if let Some((i, progress)) = frag
            && let Some(track) = track_mut(&mut rec, i)
        {
            track.frag = Some(progress);
        }
        update_totals(&mut rec);
    }

    async fn run(&self, cancel: &CancellationToken) -> Result<(), EngineError> {
        let mut resolved_again = false;
        let plans = loop {
            self.set_stage(Some(Stage::Resolve));
            let snapshot = lock(&self.record).clone();
            let resolved = (self.opts.resolve)(&snapshot, cancel.clone()).await?;
            if self.paused() {
                return Err(EngineError::Aborted);
            }
            let plans = match resolved {
                Resolved::Fallback => {
                    self.set_stage(None);
                    return self.run_fallback().await;
                }
                Resolved::Tracks(plans) => plans,
            };
            self.sync_tracks(&plans).await;
            self.set_stage(Some(Stage::Download));
            let dir = PathBuf::from(&lock(&self.record).dir);
            tokio::fs::create_dir_all(&dir).await?;
            match self.run_tracks(&plans, cancel).await {
                Ok(()) => break plans,
                // the same address was refused through every wait (expired, say): resolve once
                // more (as a Resume does) and fetch what is left
                Err(EngineError::Http(403)) if !self.paused() && !resolved_again => {
                    resolved_again = true;
                }
                Err(err) => return Err(err),
            }
        };
        if self.paused() {
            return Err(EngineError::Aborted);
        }
        self.set_stage(Some(Stage::Mux));
        let from_fragments = plans
            .iter()
            .any(|p| matches!(p.source, TrackSource::Fragments(_)));
        self.finish(from_fragments, cancel).await
    }

    /// Fetches the tracks not done yet, one after the other; a track the server refuses (403) is
    /// tried again from the same address after each of `refused_waits`.
    async fn run_tracks(
        &self,
        plans: &[TrackPlan],
        cancel: &CancellationToken,
    ) -> Result<(), EngineError> {
        for (i, plan) in plans.iter().enumerate() {
            if self.paused() {
                return Err(EngineError::Aborted);
            }
            let done = track_mut(&mut lock(&self.record), i).is_none_or(|t| t.done);
            if done {
                continue;
            }
            let mut waits = self.opts.refused_waits.iter();
            loop {
                let result = match &plan.source {
                    TrackSource::File {
                        url, chunk_size, ..
                    } => self.run_file_track(i, plan, url, *chunk_size).await,
                    TrackSource::Fragments(fragments) => {
                        self.run_fragment_track(i, plan, fragments, cancel).await
                    }
                };
                match result {
                    Ok(()) => break,
                    Err(EngineError::Http(403)) if !self.paused() => {
                        let Some(wait) = waits.next() else {
                            return Err(EngineError::Http(403));
                        };
                        self.set_stage(Some(Stage::Retry));
                        tokio::select! {
                            () = tokio::time::sleep(*wait) => {}
                            () = cancel.cancelled() => return Err(EngineError::Aborted),
                        }
                        if self.paused() {
                            return Err(EngineError::Aborted);
                        }
                        self.set_stage(Some(Stage::Download));
                    }
                    Err(err) => return Err(err),
                }
            }
            if let Some(track) = track_mut(&mut lock(&self.record), i) {
                track.done = true;
            }
        }
        Ok(())
    }

    /// Keeps the saved tracks when the resolved ones are the same formats (ids and kinds);
    /// otherwise what was downloaded belongs to something else and starts over.
    async fn sync_tracks(&self, plans: &[TrackPlan]) {
        let stale = {
            let rec = lock(&self.record);
            let tracks = rec.stream.as_ref().map_or(&[][..], |s| &s.tracks[..]);
            let same = tracks.len() == plans.len()
                && plans.iter().zip(tracks).all(|(p, t)| {
                    t.id == p.id
                        && match p.source {
                            TrackSource::File { .. } => t.frag.is_none(),
                            TrackSource::Fragments(_) => t.file.is_none(),
                        }
                });
            (!same).then(|| stream_temp_files(&rec))
        };
        if let Some(files) = stale {
            for file in files {
                let _ = tokio::fs::remove_file(file).await;
            }
            if let Some(stream) = lock(&self.record).stream.as_mut() {
                stream.tracks = plans
                    .iter()
                    .map(|p| StreamTrackState {
                        id: p.id.clone(),
                        role: p.role.clone(),
                        ext: p.ext.clone(),
                        done: false,
                        file: None,
                        frag: None,
                        extra: Map::new(),
                    })
                    .collect();
            }
        }
        self.drop_lost_tracks().await;
        let mut rec = lock(&self.record);
        let parent = rec.clone();
        for (i, plan) in plans.iter().enumerate() {
            let Some(state) = track_mut(&mut rec, i) else {
                continue;
            };
            state.role = plan.role.clone();
            state.ext = plan.ext.clone();
            if let TrackSource::File { url, size, .. } = &plan.source
                && state.file.is_none()
            {
                state.file = Some(Box::new(DownloadRecord {
                    id: format!("{}-t{i}", parent.id),
                    kind: DownloadKind::Http,
                    url: url.clone(),
                    page_url: None,
                    filename: track_file_name(&parent.filename, i),
                    dir: parent.dir.clone(),
                    category: parent.category,
                    size: *size,
                    received: 0,
                    status: DownloadStatus::Queued,
                    error: None,
                    headers: Default::default(),
                    resumable: false,
                    etag: None,
                    last_modified: None,
                    segments: Vec::new(),
                    ytdlp: None,
                    stream: None,
                    via_scheduler: false,
                    created_at: now_ms(),
                    completed_at: None,
                    extra: Map::new(),
                }));
            }
        }
        update_totals(&mut rec);
    }

    /// Starts over a finished track whose file is gone or cut short: joining would fail at every Resume.
    async fn drop_lost_tracks(&self) {
        let finished: Vec<(usize, PathBuf, u64)> = {
            let rec = lock(&self.record);
            let tracks = rec.stream.as_ref().map_or(&[][..], |s| &s.tracks[..]);
            tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.done)
                .map(|(i, t)| {
                    let bytes = match (&t.file, &t.frag) {
                        (Some(file), _) => file.received,
                        (None, Some(frag)) => frag.bytes,
                        (None, None) => 0,
                    };
                    (i, track_path(&rec, i, t), bytes)
                })
                .collect()
        };
        for (i, path, bytes) in finished {
            if tokio::fs::metadata(&path)
                .await
                .is_ok_and(|m| m.len() >= bytes)
            {
                continue;
            }
            let _ = tokio::fs::remove_file(&path).await;
            if let Some(track) = track_mut(&mut lock(&self.record), i) {
                track.done = false;
                track.file = None;
                track.frag = None;
            }
        }
    }

    async fn run_file_track(
        &self,
        index: usize,
        plan: &TrackPlan,
        url: &str,
        chunk_size: Option<u64>,
    ) -> Result<(), EngineError> {
        let (saved, name, dir) = {
            let mut rec = lock(&self.record);
            let name = track_file_name(&rec.filename, index);
            let dir = rec.dir.clone();
            (
                track_mut(&mut rec, index).and_then(|t| t.file.clone()),
                name,
                dir,
            )
        };
        let Some(mut sub) = saved.map(|b| *b) else {
            return Ok(());
        };
        let dir = PathBuf::from(dir);
        if sub.status == DownloadStatus::Completed && dir.join(&sub.filename).exists() {
            return Ok(());
        }
        // fresh addresses on every start: YouTube links expire after a few hours
        sub.url = url.to_string();
        sub.headers = plan
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        sub.dir = dir.to_string_lossy().into_owned();
        sub.filename = name.clone();
        remove_if_there(&dir.join(&name)).await?;
        let task = Arc::new(HttpDownloadTask::new(
            sub,
            HttpTaskOptions {
                idle_timeout: self.opts.idle_timeout,
                retry_base: self.opts.retry_base,
                chunk_size,
                ..HttpTaskOptions::new(self.opts.connections.clone())
            },
            self.opts.client.clone(),
        ));
        // Started under the lock `pause` reaches it through: a pause can't fall in between.
        let run = {
            let mut slot = lock(&self.sub);
            if self.paused() {
                return Err(EngineError::Aborted);
            }
            *slot = Some((index, task.clone()));
            task.clone().start()
        };
        run.await;
        let done = {
            // under the slot lock: no earlier `refresh` snapshot can overwrite it
            let mut slot = lock(&self.sub);
            let done = task.record();
            if let Some(track) = track_mut(&mut lock(&self.record), index) {
                track.file = Some(Box::new(done.clone()));
            }
            *slot = None;
            done
        };
        if self.paused() || done.status == DownloadStatus::Paused {
            return Err(EngineError::Aborted);
        }
        if done.status != DownloadStatus::Completed {
            let error = done.error.unwrap_or_else(|| INCOMPLETE.to_string());
            // the inner task keeps only the text; a refusal is told apart for `run_tracks`' retry
            return Err(if error == http_error_message(403) {
                EngineError::Http(403)
            } else {
                EngineError::Other(error)
            });
        }
        Ok(())
    }

    async fn run_fragment_track(
        &self,
        index: usize,
        plan: &TrackPlan,
        fragments: &FragmentPlan,
        cancel: &CancellationToken,
    ) -> Result<(), EngineError> {
        let (file, mut progress) = {
            let mut rec = lock(&self.record);
            let file = Path::new(&rec.dir).join(track_file_name(&rec.filename, index));
            let saved = track_mut(&mut rec, index).and_then(|t| t.frag.clone());
            let progress = saved.unwrap_or_else(|| FragProgress {
                count: fragments.fragments.len() as u64,
                init_done: false,
                done: 0,
                bytes: 0,
                extra: Map::new(),
            });
            (file, progress)
        };
        // a file shorter than what was saved (deleted, replaced): start the track over
        let on_disk = tokio::fs::metadata(&file)
            .await
            .map_or(-1, |m| i128::from(m.len()));
        if on_disk < i128::from(progress.bytes) {
            progress.init_done = false;
            progress.done = 0;
            progress.bytes = 0;
        }
        if let Some(track) = track_mut(&mut lock(&self.record), index) {
            track.frag = Some(progress.clone());
        }
        let live = Arc::new(Mutex::new(progress));
        *lock(&self.frag) = Some((index, live.clone()));
        let meter = self.meter.clone();
        let result = download_fragments(FragmentRunOptions {
            headers: plan.headers.clone(),
            cookie_host: plan.cookie_host.clone(),
            on_bytes: Arc::new(move |n| lock(&meter).add(n)),
            idle_timeout: self.opts.idle_timeout,
            retry_base: self.opts.retry_base,
            ..FragmentRunOptions::new(
                self.opts.client.clone(),
                file,
                fragments.clone(),
                live.clone(),
                cancel.clone(),
                self.opts.connections.clone(),
            )
        })
        .await;
        {
            // under the slot lock: no earlier `refresh` snapshot can overwrite it
            let mut slot = lock(&self.frag);
            let progress = lock(&live).clone();
            if let Some(track) = track_mut(&mut lock(&self.record), index) {
                track.frag = Some(progress);
            }
            *slot = None;
        }
        result
    }

    async fn finish(
        &self,
        from_fragments: bool,
        cancel: &CancellationToken,
    ) -> Result<(), EngineError> {
        let (dir, filename, output, inputs) = {
            let rec = lock(&self.record);
            let dir = PathBuf::from(&rec.dir);
            let info = rec.stream.as_ref();
            let inputs: Vec<MuxInput> = info
                .map(|s| &s.tracks[..])
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(i, t)| MuxInput {
                    path: track_path(&rec, i, t),
                    role: t.role.clone(),
                    ext: t.ext.clone(),
                })
                .collect();
            let output = info.map_or(StreamOutput::Mp4, |s| s.output.clone());
            (dir, rec.filename.clone(), output, inputs)
        };
        let (produced, ext) = if can_skip_mux(&inputs, &output, from_fragments) {
            (inputs[0].path.clone(), inputs[0].ext.clone())
        } else {
            let produced = dir.join(format!("{filename}{MUX_SUFFIX}"));
            let ext = mux(
                self.opts.ffmpeg_path.as_deref(),
                &inputs,
                &produced,
                &output,
                cancel,
            )
            .await?;
            (produced, ext.to_string())
        };
        let (base, _) = split_ext(&filename);
        let final_name = unique_name(&format!("{base}.{ext}"), |n| dir.join(n).exists());
        tokio::fs::rename(&produced, dir.join(&final_name)).await?;
        for input in &inputs {
            if input.path != produced {
                self.clean_up(&input.path).await;
            }
        }
        let size = tokio::fs::metadata(dir.join(&final_name)).await?.len();
        let mut rec = lock(&self.record);
        rec.filename = final_name;
        rec.size = Some(size);
        rec.received = size;
        if let Some(stream) = rec.stream.as_mut() {
            stream.tracks.clear();
        }
        rec.status = DownloadStatus::Completed;
        rec.completed_at = Some(now_ms());
        Ok(())
    }

    /// Deletes a joined track's file. The video is ready: a file another program holds (a virus scanner, for a moment)
    /// is tried again, then left.
    async fn clean_up(&self, path: &Path) {
        let mut tries = 1;
        while let Err(err) = remove_if_there(path).await {
            if tries == CLEAN_UP_TRIES {
                eprintln!("{} couldn't be deleted: {err}", path.display());
                return;
            }
            tries += 1;
            tokio::time::sleep(CLEAN_UP_WAIT).await;
        }
    }

    async fn run_fallback(&self) -> Result<(), EngineError> {
        let shadow = shadow_of(&lock(&self.record));
        let task = (self.opts.fallback)(shadow);
        // Started under the lock `pause` reaches it through: a pause can't fall in between.
        let run = {
            let mut slot = lock(&self.delegate);
            if self.paused() {
                return Err(EngineError::Aborted);
            }
            *slot = Some(task.clone());
            task.clone().start()
        };
        run.await;
        // Under the slot lock: no earlier `refresh` snapshot can overwrite it. The delegate
        // stays in its slot until the run ends, so later refreshes mirror its final numbers
        // instead of adding up tracks from an earlier start.
        let _slot = lock(&self.delegate);
        let shadow = task.record();
        let mut rec = lock(&self.record);
        rec.status = shadow.status;
        rec.error = shadow.error;
        rec.received = shadow.received;
        rec.size = shadow.size;
        if shadow.status == DownloadStatus::Completed {
            rec.filename = shadow.filename;
            rec.dir = shadow.dir;
            rec.completed_at = shadow.completed_at;
            if let Some(stream) = rec.stream.as_mut() {
                stream.tracks.clear();
            }
        }
        Ok(())
    }
}

impl TaskHandle for StreamTask {
    fn record(&self) -> DownloadRecord {
        // Refreshed under the cancel lock: a run that ends meanwhile clears `cancel` before its
        // slots, so this refresh never adds up tracks over the fallback's final numbers.
        let running = lock(&self.cancel);
        if running.is_some() {
            self.refresh();
        }
        drop(running);
        lock(&self.record).clone()
    }

    fn speed(&self) -> f64 {
        if let Some(delegate) = lock(&self.delegate).as_ref() {
            return delegate.speed();
        }
        if let Some((_, sub)) = lock(&self.sub).as_ref() {
            return sub.speed();
        }
        if lock(&self.frag).is_some() {
            return lock(&self.meter).bytes_per_second();
        }
        0.0
    }

    fn eta(&self) -> Option<f64> {
        if let Some(delegate) = lock(&self.delegate).as_ref() {
            return delegate.eta();
        }
        let (size, received) = {
            let rec = lock(&self.record);
            (rec.size, rec.received)
        };
        estimate_eta(size.map(|s| s.saturating_sub(received)), self.speed())
    }

    fn connections(&self) -> usize {
        if let Some(delegate) = lock(&self.delegate).as_ref() {
            return delegate.connections();
        }
        if let Some((_, sub)) = lock(&self.sub).as_ref() {
            return sub.connections();
        }
        if lock(&self.frag).is_some() {
            return (self.opts.connections)().max(1);
        }
        0
    }

    fn note(&self) -> Option<String> {
        if let Some(delegate) = lock(&self.delegate).as_ref() {
            return delegate.note();
        }
        match *lock(&self.stage) {
            Some(Stage::Resolve) => return Some(RESOLVING.to_string()),
            Some(Stage::Retry) => return Some(RETRYING.to_string()),
            Some(Stage::Mux) => return Some(JOINING.to_string()),
            _ => {}
        }
        lock(&self.sub).as_ref().and_then(|(_, sub)| sub.note())
    }

    fn pause(&self) {
        self.pause_requested.store(true, Ordering::SeqCst);
        if let Some(delegate) = lock(&self.delegate).as_ref() {
            delegate.pause();
        }
        if let Some((_, sub)) = lock(&self.sub).as_ref() {
            sub.pause();
        }
        if let Some(cancel) = lock(&self.cancel).as_ref() {
            cancel.cancel();
        }
    }

    fn start(self: Arc<Self>) -> BoxFuture<'static, ()> {
        // Like the TS `start`, this part runs on the call: a pause right after it takes effect.
        {
            let mut rec = lock(&self.record);
            rec.status = DownloadStatus::Downloading;
            rec.error = None;
            if rec.stream.is_none() {
                rec.status = DownloadStatus::Error;
                rec.error = Some(MISSING.to_string());
                return Box::pin(std::future::ready(()));
            }
        }
        self.pause_requested.store(false, Ordering::SeqCst);
        let cancel = CancellationToken::new();
        *lock(&self.cancel) = Some(cancel.clone());
        lock(&self.meter).reset();
        Box::pin(async move {
            let result = {
                let work = self.run(&cancel);
                tokio::pin!(work);
                let mut tick = tokio::time::interval(TICK);
                loop {
                    tokio::select! {
                        result = &mut work => break result,
                        _ = tick.tick() => self.refresh(),
                    }
                }
            };
            if let Err(err) = result {
                let mut rec = lock(&self.record);
                if self.paused() || matches!(err, EngineError::Aborted) {
                    rec.status = DownloadStatus::Paused;
                } else {
                    rec.status = DownloadStatus::Error;
                    rec.error = Some(err.describe());
                }
            }
            let completed = lock(&self.record).status == DownloadStatus::Completed;
            if !completed {
                self.refresh();
            }
            // `cancel` first: from now on `record` refreshes nothing, so clearing the slots
            // below can't let it overwrite the final numbers with an earlier start's tracks
            *lock(&self.cancel) = None;
            self.set_stage(None);
            *lock(&self.sub) = None;
            *lock(&self.delegate) = None;
            *lock(&self.frag) = None;
        })
    }
}
