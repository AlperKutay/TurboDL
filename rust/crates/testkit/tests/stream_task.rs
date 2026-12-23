//! Port of `apps/desktop/test/media/stream-task.test.ts` against the test server, the fake
//! ffmpeg and the fake yt-dlp, plus: AES-128 HLS and DASH through the real resolver, pause and
//! resume of fragment tracks (finished fragments and tracks are not fetched again, a changed id
//! or a shortened file starts over), DRM refused before anything is written, and ffmpeg's and
//! yt-dlp's whole process trees dying on pause.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeEncrypt, KeyIvInit};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::engine::task::TaskHandle;
use turbodl_core::media::resolve::{
    DRM_MESSAGE, Resolved, Resolver, ResolverDeps, STREAM_DRM_MESSAGE, TrackPlan, TrackSource,
    create_resolver, resolve_hls,
};
use turbodl_core::media::stream_task::{
    REFUSED_WAITS, StreamTask, StreamTaskOptions, stream_temp_files, track_file_name,
};
use turbodl_core::media::tools::{StatusFn, ToolPaths};
use turbodl_core::media::ytdlp_process::{ToolCommand, YtdlpCommand};
use turbodl_core::media::ytdlp_task::{YtdlpTask, YtdlpTaskOptions};
use turbodl_core::model::{DownloadKind, DownloadRecord, DownloadStatus, TrackRole};
use turbodl_testkit::fake_ffmpeg::{FakeJoin, read_join};
use turbodl_testkit::process::{process_alive, wait_until_gone};
use turbodl_testkit::{FileSpec, TestServer};

const FFMPEG: &str = env!("CARGO_BIN_EXE_fake-ffmpeg");
const YTDLP: &str = env!("CARGO_BIN_EXE_fake-ytdlp");
const KIB: usize = 1024;

/// Deterministic pseudo-random bytes (xorshift64*), different per `seed`.
fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        out.extend_from_slice(&state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out.truncate(len);
    out
}

/// AES-128-CBC with PKCS#7 padding.
fn encrypt(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let mut buf = vec![0u8; (data.len() / 16 + 1) * 16];
    buf[..data.len()].copy_from_slice(data);
    let len = cbc::Encryptor::<Aes128>::new(key.into(), iv.into())
        .encrypt_padded::<Pkcs7>(&mut buf, data.len())
        .unwrap()
        .len();
    buf.truncate(len);
    buf
}

struct Env {
    server: TestServer,
    root: TempDir,
    video: Vec<u8>,
    audio: Vec<u8>,
}

impl Env {
    async fn new() -> Self {
        let server = TestServer::start().await;
        let video = random_bytes(300 * KIB, 1);
        let audio = random_bytes(100 * KIB, 2);
        server.set_file("/v.mp4", FileSpec::new(video.clone()));
        server.set_file("/a.m4a", FileSpec::new(audio.clone()));
        Env {
            server,
            root: tempfile::Builder::new()
                .prefix("turbodl-stream-")
                .tempdir()
                .unwrap(),
            video,
            audio,
        }
    }

    /// The download folder (created by the task).
    fn dir(&self) -> PathBuf {
        self.root.path().join("dl")
    }

    fn listing(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir())
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn joined(&self, name: &str) -> FakeJoin {
        read_join(&self.dir().join(name)).expect("a file the fake ffmpeg wrote")
    }

    fn record(&self, origin: Value, output: &str) -> DownloadRecord {
        let filename = if output == "mp3" {
            "Clip.mp3"
        } else {
            "Clip.mp4"
        };
        serde_json::from_value(json!({
            "id": "s1", "kind": "stream", "url": "https://video.example/w", "filename": filename,
            "dir": self.dir().to_string_lossy(), "category": "video", "size": null, "received": 0,
            "status": "queued", "headers": {}, "resumable": true, "segments": [],
            "viaScheduler": false, "createdAt": 0,
            "stream": { "origin": origin, "output": output, "tracks": [] }
        }))
        .unwrap()
    }

    fn page_record(&self) -> DownloadRecord {
        self.record(
            json!({ "type": "ytdlp", "pageUrl": "https://video.example/w", "formatSelector": "bv*+ba/b" }),
            "mp4",
        )
    }

    fn file_track(
        &self,
        id: &str,
        role: TrackRole,
        path: &str,
        ext: &str,
        size: Option<u64>,
        chunk_size: Option<u64>,
    ) -> TrackPlan {
        let mut headers = Headers::new();
        headers.insert("User-Agent".into(), "UA-test".into());
        TrackPlan {
            id: id.into(),
            role,
            ext: ext.into(),
            headers,
            cookie_host: None,
            source: TrackSource::File {
                url: self.server.url(path),
                size,
                chunk_size,
            },
        }
    }

    fn two_tracks(&self, chunk: Option<u64>) -> Resolved {
        Resolved::Tracks(vec![
            self.file_track(
                "v1",
                TrackRole::Video,
                "/v.mp4",
                "mp4",
                Some(self.video.len() as u64),
                chunk,
            ),
            self.file_track(
                "a1",
                TrackRole::Audio,
                "/a.m4a",
                "m4a",
                Some(self.audio.len() as u64),
                None,
            ),
        ])
    }

    /// Requests for `path` other than the `bytes=0-0` probe, by the start of their range.
    fn range_starts(&self, path: &str) -> Vec<u64> {
        self.server
            .requests()
            .iter()
            .filter(|r| r.path == path)
            .filter_map(|r| r.range.clone())
            .filter(|r| r != "bytes=0-0")
            .map(|r| {
                r.trim_start_matches("bytes=")
                    .split('-')
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect()
    }

    fn hits(&self, path: &str) -> usize {
        self.server
            .requests()
            .iter()
            .filter(|r| r.path == path)
            .count()
    }

    /// `count` segments of `size` bytes at `<prefix>/seg<i>.ts` with their media playlist; the
    /// segments' bytes per second when `throttle`.
    fn serve_media(
        &self,
        prefix: &str,
        count: usize,
        size: usize,
        seed: u64,
        throttle: Option<u64>,
    ) -> Vec<Vec<u8>> {
        let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
        let mut segments = Vec::new();
        for i in 0..count {
            let data = random_bytes(size, seed * 100 + i as u64);
            self.server.set_file(
                &format!("{prefix}/seg{i}.ts"),
                FileSpec {
                    throttle_bytes_per_sec: throttle,
                    content_type: Some("video/mp2t".into()),
                    ..FileSpec::new(data.clone())
                },
            );
            playlist.push_str(&format!("#EXTINF:0.5,\nseg{i}.ts\n"));
            segments.push(data);
        }
        playlist.push_str("#EXT-X-ENDLIST\n");
        self.serve_text(&format!("{prefix}/index.m3u8"), &playlist);
        segments
    }

    fn serve_text(&self, path: &str, text: &str) {
        self.server
            .set_file(path, FileSpec::new(text.as_bytes().to_vec()));
    }

    /// A master playlist at `<prefix>/master.m3u8` with one 320x240 video variant and a
    /// separate audio playlist.
    fn serve_master(&self, prefix: &str) {
        self.serve_text(
            &format!("{prefix}/master.m3u8"),
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"ses\",DEFAULT=YES,URI=\"a/index.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=320x240,AUDIO=\"aud\"\nv/index.m3u8\n",
        );
    }

    fn hls_record(&self, prefix: &str) -> DownloadRecord {
        self.record(
            json!({ "type": "hls", "url": self.server.url(&format!("{prefix}/master.m3u8")), "variant": "320x240@700000" }),
            "mp4",
        )
    }

    async fn close(self) {
        self.server.close().await;
    }
}

/// A resolver that always answers `resolved`.
fn fixed(resolved: Resolved) -> Resolver {
    Arc::new(move |_: &DownloadRecord, _: CancellationToken| {
        let resolved = resolved.clone();
        Box::pin(async move { Ok(resolved) })
    })
}

/// The real resolver; HLS and DASH origins need no yt-dlp.
fn real_resolver(command: Option<YtdlpCommand>) -> Resolver {
    create_resolver(ResolverDeps {
        client: HttpClient::new(),
        tools: Arc::new(|| {
            Box::pin(async {
                Ok(ToolPaths {
                    ytdlp: PathBuf::from("unused"),
                    deno: None,
                    ffmpeg: None,
                })
            })
        }),
        command,
    })
}

fn options(resolve: Resolver) -> StreamTaskOptions {
    StreamTaskOptions {
        retry_base: Duration::from_millis(10),
        idle_timeout: Duration::from_secs(5),
        refused_waits: vec![Duration::from_millis(10); 5],
        ..StreamTaskOptions::new(
            HttpClient::new(),
            Arc::new(|| 4),
            Some(PathBuf::from(FFMPEG)),
            resolve,
            Arc::new(|_| panic!("no fallback expected")),
        )
    }
}

fn one_connection(opts: StreamTaskOptions) -> StreamTaskOptions {
    StreamTaskOptions {
        connections: Arc::new(|| 1),
        ..opts
    }
}

async fn run(rec: DownloadRecord, opts: StreamTaskOptions) -> DownloadRecord {
    let task = Arc::new(StreamTask::new(rec, opts));
    task.clone().start().await;
    task.record()
}

/// What `state.json` would give back.
fn round_trip(rec: &DownloadRecord) -> DownloadRecord {
    serde_json::from_str(&serde_json::to_string(rec).unwrap()).unwrap()
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Starts `task`, waits until `ready` says so, pauses it and waits for the run to end.
async fn pause_when(
    task: &Arc<StreamTask>,
    what: &str,
    mut ready: impl FnMut(&DownloadRecord) -> bool,
) -> DownloadRecord {
    let running = tokio::spawn(task.clone().start());
    wait_for(what, || ready(&task.record())).await;
    task.pause();
    tokio::time::timeout(Duration::from_secs(15), running)
        .await
        .expect("the run stops after a pause")
        .unwrap();
    task.record()
}

fn frag_done(rec: &DownloadRecord, track: usize) -> u64 {
    rec.stream
        .as_ref()
        .and_then(|s| s.tracks.get(track))
        .and_then(|t| t.frag.as_ref())
        .map_or(0, |f| f.done)
}

fn parts(join: &FakeJoin) -> Vec<(&str, &[u8])> {
    join.inputs
        .iter()
        .map(|i| (i.maps.as_str(), i.data.as_slice()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_a_video_and_an_audio_track_and_joins_them_into_one_mp4() {
    let env = Env::new().await;
    let rec = run(
        env.page_record(),
        options(fixed(env.two_tracks(Some(16 * KIB as u64)))),
    )
    .await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(rec.filename, "Clip.mp4");
    let join = env.joined("Clip.mp4");
    assert_eq!(join.format, "mp4");
    assert_eq!(
        parts(&join),
        [
            ("0:v:0", env.video.as_slice()),
            ("1:a:0", env.audio.as_slice())
        ]
    );
    assert_eq!(env.listing(), ["Clip.mp4"]);
    assert!(rec.stream.as_ref().unwrap().tracks.is_empty());
    let size = std::fs::metadata(env.dir().join("Clip.mp4")).unwrap().len();
    assert_eq!((rec.size, rec.received), (Some(size), size));
    assert!(env.range_starts("/v.mp4").len() > 1, "requests of 16 KiB");
    let first = env
        .server
        .requests()
        .into_iter()
        .find(|r| r.path == "/v.mp4")
        .unwrap();
    assert_eq!(first.header("user-agent"), Some("UA-test"));
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_hls_through_the_real_resolver_video_and_separate_audio_playlists_remuxed_to_mp4()
{
    let env = Env::new().await;
    env.serve_master("/hls");
    let video = env.serve_media("/hls/v", 4, 20 * KIB, 1, None);
    let audio = env.serve_media("/hls/a", 3, 8 * KIB, 2, None);
    let rec = run(env.hls_record("/hls"), options(real_resolver(None))).await;
    assert_eq!(
        (rec.status, rec.error.as_deref()),
        (DownloadStatus::Completed, None)
    );
    let join = env.joined("Clip.mp4");
    assert_eq!(join.format, "mp4");
    assert!(join.options.contains("-bsf:a aac_adtstoasc"));
    assert_eq!(
        parts(&join),
        [
            ("0:v:0", video.concat().as_slice()),
            ("1:a:0", audio.concat().as_slice())
        ]
    );
    assert_eq!(env.listing(), ["Clip.mp4"]);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decrypts_aes_128_hls_with_explicit_and_sequence_ivs() {
    let env = Env::new().await;
    let key: [u8; 16] = random_bytes(16, 77).try_into().unwrap();
    env.server
        .set_file("/enc/key.bin", FileSpec::new(key.to_vec()));
    let explicit: [u8; 16] = random_bytes(16, 78).try_into().unwrap();
    let hex: String = explicit.iter().map(|b| format!("{b:02x}")).collect();
    let plain: Vec<Vec<u8>> = (0..4)
        .map(|i| random_bytes(5000 + i, 90 + i as u64))
        .collect();
    let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:7\n");
    playlist.push_str(&format!(
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x{hex}\n"
    ));
    for (i, data) in plain.iter().enumerate() {
        if i == 2 {
            // from here the IV is the sequence number
            playlist.push_str("#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n");
        }
        let mut seq_iv = [0u8; 16];
        seq_iv[8..].copy_from_slice(&(7 + i as u64).to_be_bytes());
        let iv = if i < 2 { explicit } else { seq_iv };
        env.server.set_file(
            &format!("/enc/s{i}.ts"),
            FileSpec::new(encrypt(data, &key, &iv)),
        );
        playlist.push_str(&format!("#EXTINF:0.5,\ns{i}.ts\n"));
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    env.serve_text("/enc/index.m3u8", &playlist);
    let rec = env.record(
        json!({ "type": "hls", "url": env.server.url("/enc/index.m3u8"), "variant": null }),
        "mp4",
    );
    let rec = run(rec, options(real_resolver(None))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(join.inputs.len(), 1);
    assert_eq!(join.inputs[0].data, plain.concat());
    assert_eq!(env.hits("/enc/key.bin"), 1, "the key is fetched once");
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_dash_segments_through_the_real_resolver() {
    let env = Env::new().await;
    env.serve_text(
        "/d/x.mpd",
        r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
    <AdaptationSet contentType="video" mimeType="video/mp4"><SegmentTemplate duration="2" media="$RepresentationID$/$Number$.m4s" initialization="$RepresentationID$/init.mp4"/>
      <Representation id="v1" bandwidth="1000000" height="360"/></AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4"><SegmentTemplate duration="2" media="$RepresentationID$/$Number$.m4s" initialization="$RepresentationID$/init.mp4"/>
      <Representation id="a1" bandwidth="128000" codecs="mp4a.40.2"/></AdaptationSet></Period></MPD>"#,
    );
    let mut expected = Vec::new();
    for (rep, seed) in [("v1", 10u64), ("a1", 20)] {
        let mut track = Vec::new();
        for (n, name) in ["init.mp4", "1.m4s", "2.m4s"].iter().enumerate() {
            let data = random_bytes(3000, seed + n as u64);
            env.server
                .set_file(&format!("/d/{rep}/{name}"), FileSpec::new(data.clone()));
            track.extend(data);
        }
        expected.push(track);
    }
    let rec = env.record(
        json!({ "type": "dash", "url": env.server.url("/d/x.mpd"), "video": "v1", "audio": null }),
        "mp4",
    );
    let rec = run(rec, options(real_resolver(None))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(
        parts(&join),
        [
            ("0:v:0", expected[0].as_slice()),
            ("1:a:0", expected[1].as_slice())
        ]
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn converts_audio_only_to_mp3() {
    let env = Env::new().await;
    let rec = env.record(
        json!({ "type": "ytdlp", "pageUrl": "https://video.example/w", "formatSelector": "ba/b" }),
        "mp3",
    );
    let tracks = Resolved::Tracks(vec![env.file_track(
        "a1",
        TrackRole::Audio,
        "/a.m4a",
        "m4a",
        Some(env.audio.len() as u64),
        None,
    )]);
    let rec = run(rec, options(fixed(tracks))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(rec.filename, "Clip.mp3");
    let join = env.joined("Clip.mp3");
    assert_eq!(join.format, "mp3");
    assert_eq!(join.inputs[0].data, env.audio);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_a_single_progressive_mp4_as_it_is_without_ffmpeg() {
    let env = Env::new().await;
    let tracks = Resolved::Tracks(vec![env.file_track(
        "18",
        TrackRole::Av,
        "/v.mp4",
        "mp4",
        Some(env.video.len() as u64),
        None,
    )]);
    let opts = StreamTaskOptions {
        ffmpeg_path: None,
        ..options(fixed(tracks))
    };
    let rec = run(env.page_record(), opts).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(rec.size, Some(env.video.len() as u64));
    assert_eq!(
        std::fs::read(env.dir().join("Clip.mp4")).unwrap(),
        env.video
    );
    assert_eq!(env.listing(), ["Clip.mp4"]);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_a_paused_track_with_the_fresh_address_of_the_same_format() {
    let env = Env::new().await;
    env.server.set_file(
        "/slow-v.mp4",
        FileSpec {
            throttle_bytes_per_sec: Some(128 * KIB as u64),
            ..FileSpec::new(env.video.clone())
        },
    );
    env.server
        .set_file("/fresh-v.mp4", FileSpec::new(env.video.clone()));
    let size = |n: usize| Some(n as u64);
    let first = Resolved::Tracks(vec![
        env.file_track(
            "v1",
            TrackRole::Video,
            "/slow-v.mp4",
            "mp4",
            size(env.video.len()),
            None,
        ),
        env.file_track(
            "a1",
            TrackRole::Audio,
            "/a.m4a",
            "m4a",
            size(env.audio.len()),
            None,
        ),
    ]);
    let task = Arc::new(StreamTask::new(
        env.page_record(),
        one_connection(options(fixed(first))),
    ));
    let paused = pause_when(&task, "160 KiB of the video", |rec| {
        rec.stream
            .as_ref()
            .unwrap()
            .tracks
            .first()
            .and_then(|t| t.file.as_ref())
            .map_or(0, |f| f.received)
            >= 160 * KIB as u64
    })
    .await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    let partial = paused.stream.as_ref().unwrap().tracks[0]
        .file
        .as_ref()
        .unwrap()
        .received;
    assert!(partial > 0);
    assert_eq!(paused.received, partial);

    let fresh = Resolved::Tracks(vec![
        env.file_track(
            "v1",
            TrackRole::Video,
            "/fresh-v.mp4",
            "mp4",
            size(env.video.len()),
            None,
        ),
        env.file_track(
            "a1",
            TrackRole::Audio,
            "/a.m4a",
            "m4a",
            size(env.audio.len()),
            None,
        ),
    ]);
    let rec = run(round_trip(&paused), options(fixed(fresh))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(
        parts(&join),
        [
            ("0:v:0", env.video.as_slice()),
            ("1:a:0", env.audio.as_slice())
        ]
    );
    let starts = env.range_starts("/fresh-v.mp4");
    assert!(
        *starts.iter().min().unwrap() >= partial - 64 * KIB as u64,
        "{starts:?} from {partial}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starts_the_tracks_over_when_the_resolved_formats_changed() {
    let env = Env::new().await;
    env.server.set_file(
        "/slow-v.mp4",
        FileSpec {
            throttle_bytes_per_sec: Some(20 * KIB as u64),
            ..FileSpec::new(random_bytes(300 * KIB, 9))
        },
    );
    let only = Resolved::Tracks(vec![env.file_track(
        "v0",
        TrackRole::Video,
        "/slow-v.mp4",
        "mp4",
        Some(300 * KIB as u64),
        None,
    )]);
    let task = Arc::new(StreamTask::new(
        env.page_record(),
        one_connection(options(fixed(only))),
    ));
    let paused = pause_when(&task, "some of the video", |rec| {
        rec.stream
            .as_ref()
            .unwrap()
            .tracks
            .first()
            .and_then(|t| t.file.as_ref())
            .map_or(0, |f| f.received)
            > 0
    })
    .await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    let rec = run(round_trip(&paused), options(fixed(env.two_tracks(None)))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(
        parts(&join),
        [
            ("0:v:0", env.video.as_slice()),
            ("1:a:0", env.audio.as_slice())
        ]
    );
    assert_eq!(env.listing(), ["Clip.mp4"]);
    env.close().await;
}

/// HLS with 4 fast video segments and 6 slow audio segments (a quarter second each).
async fn slow_audio_hls(env: &Env) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    env.serve_master("/hls");
    let video = env.serve_media("/hls/v", 4, 8 * KIB, 1, None);
    let audio = env.serve_media("/hls/a", 6, 32 * KIB, 2, Some(64 * KIB as u64));
    (video, audio)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_fragment_track_resumes_without_fetching_finished_fragments_or_tracks_again() {
    let env = Env::new().await;
    let (video, audio) = slow_audio_hls(&env).await;
    let task = Arc::new(StreamTask::new(
        env.hls_record("/hls"),
        one_connection(options(real_resolver(None))),
    ));
    let paused = pause_when(&task, "2 audio fragments", |rec| frag_done(rec, 1) >= 2).await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    let tracks = &paused.stream.as_ref().unwrap().tracks;
    assert!(tracks[0].done, "the video track is finished");
    let kept = tracks[1].frag.clone().unwrap();
    assert!(kept.done >= 2 && kept.done < 6, "{kept:?}");
    let on_disk = std::fs::metadata(env.dir().join(track_file_name("Clip.mp4", 1)))
        .unwrap()
        .len();
    assert!(on_disk >= kept.bytes);
    assert_eq!(
        paused.received,
        tracks[0].frag.as_ref().unwrap().bytes + kept.bytes
    );

    let rec = run(
        round_trip(&paused),
        one_connection(options(real_resolver(None))),
    )
    .await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(
        parts(&join),
        [
            ("0:v:0", video.concat().as_slice()),
            ("1:a:0", audio.concat().as_slice())
        ]
    );
    for i in 0..4 {
        assert_eq!(env.hits(&format!("/hls/v/seg{i}.ts")), 1, "video seg{i}");
    }
    for i in 0..kept.done {
        assert_eq!(env.hits(&format!("/hls/a/seg{i}.ts")), 1, "audio seg{i}");
    }
    assert_eq!(env.listing(), ["Clip.mp4"]);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fragment_track_starts_over_when_its_file_is_shorter_than_recorded() {
    let env = Env::new().await;
    let (video, audio) = slow_audio_hls(&env).await;
    let task = Arc::new(StreamTask::new(
        env.hls_record("/hls"),
        one_connection(options(real_resolver(None))),
    ));
    let paused = pause_when(&task, "2 audio fragments", |rec| frag_done(rec, 1) >= 2).await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    std::fs::write(env.dir().join(track_file_name("Clip.mp4", 1)), b"").unwrap();
    let rec = run(
        round_trip(&paused),
        one_connection(options(real_resolver(None))),
    )
    .await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(join.inputs[0].data, video.concat());
    assert_eq!(join.inputs[1].data, audio.concat());
    assert_eq!(
        env.hits("/hls/a/seg0.ts"),
        2,
        "fetched again from the start"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_playlist_id_starts_the_fragment_tracks_over() {
    let env = Env::new().await;
    slow_audio_hls(&env).await;
    let task = Arc::new(StreamTask::new(
        env.hls_record("/hls"),
        one_connection(options(real_resolver(None))),
    ));
    let paused = pause_when(&task, "2 audio fragments", |rec| frag_done(rec, 1) >= 2).await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    // the stream changed: one muxed media playlist, a different id
    let other = env.serve_media("/plain", 3, 4 * KIB, 5, None);
    let mut restored = round_trip(&paused);
    restored.stream.as_mut().unwrap().origin = serde_json::from_value(
        json!({ "type": "hls", "url": env.server.url("/plain/index.m3u8"), "variant": null }),
    )
    .unwrap();
    let rec = run(restored, options(real_resolver(None))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    let join = env.joined("Clip.mp4");
    assert_eq!(join.inputs.len(), 1);
    assert_eq!(join.inputs[0].data, other.concat());
    assert_eq!(
        env.listing(),
        ["Clip.mp4"],
        "the old tracks' files are gone"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_while_joining_kills_ffmpegs_tree_and_the_resume_only_joins_again() {
    let env = Env::new().await;
    let pids_file = env.root.path().join("pids.txt");
    env.server.set_file(
        "/tree.m4a",
        FileSpec::new(format!("FAKE:tree {}", pids_file.display()).into_bytes()),
    );
    let tracks = |audio: &str| {
        Resolved::Tracks(vec![
            env.file_track("v1", TrackRole::Video, "/v.mp4", "mp4", None, None),
            env.file_track("a1", TrackRole::Audio, audio, "m4a", None, None),
        ])
    };
    let task = Arc::new(StreamTask::new(
        env.page_record(),
        options(fixed(tracks("/tree.m4a"))),
    ));
    let running = tokio::spawn(task.clone().start());
    wait_for("ffmpeg's tree", || pids_file.exists()).await;
    assert_eq!(task.note().as_deref(), Some("Joining…"));
    let pids: Vec<u32> = std::fs::read_to_string(&pids_file)
        .unwrap()
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert!(pids.iter().all(|p| process_alive(*p)));
    task.pause();
    tokio::time::timeout(Duration::from_secs(15), running)
        .await
        .expect("the run stops after a pause")
        .unwrap();
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
    let paused = task.record();
    assert_eq!(paused.status, DownloadStatus::Paused);
    assert!(
        paused
            .stream
            .as_ref()
            .unwrap()
            .tracks
            .iter()
            .all(|t| t.done)
    );

    // the same tracks are kept: joining again needs no download (the address now fails)
    let requests = env.server.requests().len();
    let mut restored = round_trip(&paused);
    std::fs::write(
        env.dir().join(track_file_name("Clip.mp4", 1)),
        env.audio.clone(),
    )
    .unwrap();
    restored.status = DownloadStatus::Queued;
    let rec = run(restored, options(fixed(tracks("/missing.m4a")))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(
        env.server.requests().len(),
        requests,
        "nothing fetched again"
    );
    assert_eq!(env.joined("Clip.mp4").inputs[1].data, env.audio);
    env.close().await;
}

/// A fallback task that pretends yt-dlp downloaded the stream.
struct FakeFallback {
    record: Mutex<DownloadRecord>,
}

impl TaskHandle for FakeFallback {
    fn record(&self) -> DownloadRecord {
        self.record.lock().unwrap().clone()
    }
    fn speed(&self) -> f64 {
        0.0
    }
    fn eta(&self) -> Option<f64> {
        None
    }
    fn connections(&self) -> usize {
        1
    }
    fn note(&self) -> Option<String> {
        None
    }
    fn pause(&self) {}
    fn start(self: Arc<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let mut r = self.record.lock().unwrap();
            r.received = 50;
            r.size = Some(50);
            r.filename = "Live stream.mp4".into();
            r.status = DownloadStatus::Completed;
            r.completed_at = Some(1);
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hands_streams_turbodl_does_not_handle_to_ytdlps_own_downloader() {
    let env = Env::new().await;
    let rec = env.record(
        json!({ "type": "ytdlp", "pageUrl": "https://video.example/live", "formatSelector": "best",
                "cookies": [{ "domain": "video.example", "hostOnly": true, "path": "/", "secure": true, "expires": 0, "name": "s", "value": "1" }] }),
        "mp4",
    );
    let handed: Arc<Mutex<Option<DownloadRecord>>> = Arc::default();
    let opts = StreamTaskOptions {
        fallback: Arc::new({
            let handed = handed.clone();
            move |r: DownloadRecord| {
                *handed.lock().unwrap() = Some(r.clone());
                Arc::new(FakeFallback {
                    record: Mutex::new(r),
                }) as Arc<dyn TaskHandle>
            }
        }),
        ..options(fixed(Resolved::Fallback))
    };
    let rec = run(rec, opts).await;
    let handed = handed.lock().unwrap().clone().unwrap();
    assert_eq!(handed.kind, DownloadKind::Ytdlp);
    assert_eq!(handed.url, "https://video.example/live");
    assert!(handed.stream.is_none());
    let y = handed.ytdlp.unwrap();
    assert_eq!((y.format_selector.as_str(), y.audio_only), ("best", false));
    assert_eq!(y.cookies.unwrap()[0].name, "s");
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(rec.filename, "Live stream.mp4");
    assert_eq!((rec.size, rec.received), (Some(50), 50));
    assert_eq!(rec.kind, DownloadKind::Stream);
    env.close().await;
}

fn ytdlp_fallback(
    extra: Vec<String>,
) -> Arc<dyn Fn(DownloadRecord) -> Arc<dyn TaskHandle> + Send + Sync> {
    let command: YtdlpCommand = Arc::new(move |_: &ToolPaths| ToolCommand {
        file: PathBuf::from(YTDLP),
        args: extra.clone(),
    });
    let opts = YtdlpTaskOptions {
        tools: Arc::new(|_: StatusFn| {
            Box::pin(async {
                Ok(ToolPaths {
                    ytdlp: PathBuf::from("unused"),
                    deno: None,
                    ffmpeg: None,
                })
            })
        }),
        connections: Arc::new(|| 4),
        command: Some(command),
    };
    Arc::new(move |r| Arc::new(YtdlpTask::new(r, opts.clone())) as Arc<dyn TaskHandle>)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ytdlp_fallback_downloads_a_hls_stream_and_its_pause_kills_ytdlps_tree() {
    let env = Env::new().await;
    // a live playlist: TurboDL leaves it to yt-dlp
    env.serve_text("/ok", "#EXTM3U\n#EXTINF:2,\ns0.ts\n");
    let rec = env.record(
        json!({ "type": "hls", "url": env.server.url("/ok"), "variant": null }),
        "mp4",
    );
    let opts = StreamTaskOptions {
        fallback: ytdlp_fallback(Vec::new()),
        ..options(real_resolver(None))
    };
    let done = run(rec, opts).await;
    assert_eq!(done.status, DownloadStatus::Completed, "{:?}", done.error);
    assert_eq!(done.filename, "Vidéo Zoë.mp4");
    assert_eq!((done.size, done.received), (Some(1500), 1500));
    assert_eq!(done.kind, DownloadKind::Stream);

    env.serve_text("/tree", "#EXTM3U\n#EXTINF:2,\ns0.ts\n");
    let pids_file = env.root.path().join("pids.txt");
    let rec = env.record(
        json!({ "type": "hls", "url": env.server.url("/tree"), "variant": null }),
        "mp4",
    );
    let opts = StreamTaskOptions {
        fallback: ytdlp_fallback(vec![format!("--fake-pids={}", pids_file.display())]),
        ..options(real_resolver(None))
    };
    let task = Arc::new(StreamTask::new(rec, opts));
    let running = tokio::spawn(task.clone().start());
    wait_for("yt-dlp's tree", || pids_file.exists()).await;
    let pids: Vec<u32> = std::fs::read_to_string(&pids_file)
        .unwrap()
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(task.connections(), 1, "the delegate's numbers show");
    task.pause();
    tokio::time::timeout(Duration::from_secs(15), running)
        .await
        .expect("the run stops after a pause")
        .unwrap();
    assert_eq!(task.record().status, DownloadStatus::Paused);
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_with_nothing_to_download_fails_instead_of_completing_empty() {
    let env = Env::new().await;
    // what yt-dlp says about a site's home page: a feed, no formats
    let info =
        json!({ "_type": "playlist", "id": "recommended", "title": "recommended", "entries": [] });
    env.server.set_file(
        "/empty.info.json",
        FileSpec::new(info.to_string().into_bytes()),
    );
    let command: YtdlpCommand = Arc::new(|_: &ToolPaths| ToolCommand {
        file: PathBuf::from(YTDLP),
        args: Vec::new(),
    });
    let mut rec = env.record(
        json!({ "type": "ytdlp", "pageUrl": env.server.url("/empty"), "formatSelector": "bv*+ba/b" }),
        "mp4",
    );
    rec.filename = "recommended.mp4".into();
    let opts = StreamTaskOptions {
        fallback: ytdlp_fallback(Vec::new()),
        ..options(real_resolver(Some(command)))
    };
    let rec = run(rec, opts).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(
        rec.error.as_deref(),
        Some("No downloadable video or audio was found on this page.")
    );
    assert_eq!(rec.completed_at, None);
    assert!(!env.dir().join("recommended.mp4").exists());
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reports_drm_and_other_resolver_errors() {
    let env = Env::new().await;
    let refuse: Resolver = Arc::new(|_: &DownloadRecord, _: CancellationToken| {
        Box::pin(async { Err(EngineError::Other(DRM_MESSAGE.into())) })
    });
    let rec = run(env.page_record(), options(refuse)).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(
        rec.error.as_deref(),
        Some("This video is DRM-protected and cannot be downloaded.")
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drm_streams_and_videos_are_refused_before_anything_is_written() {
    let env = Env::new().await;
    env.serve_text(
        "/drm/index.m3u8",
        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:2,\ns.ts\n#EXT-X-ENDLIST\n",
    );
    let rec = env.record(
        json!({ "type": "hls", "url": env.server.url("/drm/index.m3u8"), "variant": null }),
        "mp4",
    );
    let rec = run(rec, options(real_resolver(None))).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(rec.error.as_deref(), Some(STREAM_DRM_MESSAGE));
    assert!(!env.dir().exists(), "not even the folder is made");

    // a page whose chosen format yt-dlp marks as DRM
    let info = json!({ "title": "Locked", "requested_formats": [
        { "format_id": "v1", "protocol": "https", "url": env.server.url("/v.mp4"), "ext": "mp4", "vcodec": "avc1", "acodec": "none", "has_drm": true }
    ] });
    env.server.set_file(
        "/yt/locked.info.json",
        FileSpec::new(info.to_string().into_bytes()),
    );
    let command: YtdlpCommand = Arc::new(|_: &ToolPaths| ToolCommand {
        file: PathBuf::from(YTDLP),
        args: Vec::new(),
    });
    let rec = env.record(
        json!({ "type": "ytdlp", "pageUrl": env.server.url("/yt/locked"), "formatSelector": "bv*+ba/b" }),
        "mp4",
    );
    let rec = run(rec, options(real_resolver(Some(command)))).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(rec.error.as_deref(), Some(DRM_MESSAGE));
    assert!(!env.dir().exists());
    assert_eq!(env.hits("/v.mp4"), 0, "no byte of the video was asked for");
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fails_with_the_servers_message_when_a_track_is_gone() {
    let env = Env::new().await;
    env.server.set_status("/missing.mp4", 404);
    let tracks = Resolved::Tracks(vec![env.file_track(
        "v1",
        TrackRole::Video,
        "/missing.mp4",
        "mp4",
        None,
        None,
    )]);
    let rec = run(env.page_record(), options(fixed(tracks))).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert!(rec.error.unwrap().contains("404"));
    env.close().await;
}

/// A resolver that answers `answers[n]` on its n-th call (the last one from then on) and
/// counts its calls.
fn counting(answers: Vec<Resolved>) -> (Resolver, Arc<Mutex<usize>>) {
    let calls: Arc<Mutex<usize>> = Arc::default();
    let resolver: Resolver = Arc::new({
        let calls = calls.clone();
        move |_: &DownloadRecord, _: CancellationToken| {
            let n = {
                let mut calls = calls.lock().unwrap();
                *calls += 1;
                *calls - 1
            };
            let resolved = answers[n.min(answers.len() - 1)].clone();
            Box::pin(async move { Ok(resolved) })
        }
    });
    (resolver, calls)
}

/// The video at `video` and the audio (same format ids every time) at `audio`.
fn tracks_at(env: &Env, video: &str, audio: &str) -> Resolved {
    Resolved::Tracks(vec![
        env.file_track(
            "v1",
            TrackRole::Video,
            video,
            "mp4",
            Some(env.video.len() as u64),
            None,
        ),
        env.file_track(
            "a1",
            TrackRole::Audio,
            audio,
            "m4a",
            Some(env.audio.len() as u64),
            Some(16 * KIB as u64),
        ),
    ])
}

/// `data` at `path`, refused with 403 for the first `count` requests.
fn refused_first(env: &Env, path: &str, data: &[u8], count: usize) {
    env.server.set_file(
        path,
        FileSpec {
            refuse_first: Some((count, 403)),
            ..FileSpec::new(data.to_vec())
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_track_refused_with_403_is_fetched_again_from_the_same_address() {
    let env = Env::new().await;
    // YouTube refuses a freshly issued address for a few seconds, then serves it
    refused_first(&env, "/late-a.m4a", &env.audio, 3);
    env.server
        .set_file("/second-v.mp4", FileSpec::new(env.video.clone()));
    env.server
        .set_file("/second-a.m4a", FileSpec::new(env.audio.clone()));
    let (resolver, calls) = counting(vec![
        tracks_at(&env, "/v.mp4", "/late-a.m4a"),
        tracks_at(&env, "/second-v.mp4", "/second-a.m4a"),
    ]);
    let rec = run(env.page_record(), options(resolver)).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(*calls.lock().unwrap(), 1, "not resolved again");
    assert!(
        env.hits("/late-a.m4a") > 3,
        "the same address is tried again"
    );
    assert_eq!(env.hits("/second-a.m4a"), 0);
    assert_eq!(env.hits("/second-v.mp4"), 0);
    assert_eq!(
        parts(&env.joined("Clip.mp4")),
        [
            ("0:v:0", env.video.as_slice()),
            ("1:a:0", env.audio.as_slice())
        ]
    );
    assert_eq!(env.listing(), ["Clip.mp4"]);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resolves_again_once_the_same_address_was_refused_through_every_wait() {
    let env = Env::new().await;
    env.server.set_status("/expired-a.m4a", 403);
    env.server
        .set_file("/second-v.mp4", FileSpec::new(env.video.clone()));
    // the second resolve moves both tracks: the finished video must not be fetched again
    let (resolver, calls) = counting(vec![
        tracks_at(&env, "/v.mp4", "/expired-a.m4a"),
        tracks_at(&env, "/second-v.mp4", "/a.m4a"),
    ]);
    let opts = options(resolver);
    let tries = opts.refused_waits.len() + 1;
    let rec = run(env.page_record(), opts).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(*calls.lock().unwrap(), 2, "resolved once more");
    assert_eq!(
        env.hits("/expired-a.m4a"),
        tries,
        "the first try and one per wait, before resolving again"
    );
    assert_eq!(
        parts(&env.joined("Clip.mp4")),
        [
            ("0:v:0", env.video.as_slice()),
            ("1:a:0", env.audio.as_slice())
        ]
    );
    assert_eq!(env.hits("/second-v.mp4"), 0, "the finished video is kept");
    assert_eq!(env.listing(), ["Clip.mp4"]);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_track_still_refused_with_403_fails_after_one_more_resolve_and_its_waits() {
    let env = Env::new().await;
    env.server.set_status("/expired-a.m4a", 403);
    env.server
        .set_file("/second-v.mp4", FileSpec::new(env.video.clone()));
    let (resolver, calls) = counting(vec![
        tracks_at(&env, "/v.mp4", "/expired-a.m4a"),
        tracks_at(&env, "/second-v.mp4", "/expired-a.m4a"),
    ]);
    let opts = options(resolver);
    let tries = opts.refused_waits.len() + 1;
    let rec = run(env.page_record(), opts).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(
        rec.error.as_deref(),
        Some("Access denied (403). The link may have expired.")
    );
    assert_eq!(*calls.lock().unwrap(), 2, "the first resolve and one more");
    assert_eq!(env.hits("/expired-a.m4a"), 2 * tries);
    let tracks = &rec.stream.as_ref().unwrap().tracks;
    assert!(tracks[0].done, "the finished video stays done");
    assert!(!tracks[1].done);
    assert_eq!(env.hits("/second-v.mp4"), 0, "the video was fetched once");
    assert!(rec.resumable);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fragment_refused_with_403_is_fetched_again_from_the_same_address() {
    let env = Env::new().await;
    let segments = env.serve_media("/h1", 4, 8 * KIB, 3, None);
    refused_first(&env, "/h1/seg2.ts", &segments[2], 2);
    env.serve_media("/h2", 4, 8 * KIB, 3, None);
    let client = HttpClient::new();
    let cancel = CancellationToken::new();
    let mut plans = Vec::new();
    for prefix in ["/h1", "/h2"] {
        let url = env.server.url(&format!("{prefix}/index.m3u8"));
        plans.push(
            resolve_hls(&client, &url, None, &Headers::new(), &cancel)
                .await
                .unwrap(),
        );
    }
    let (resolver, calls) = counting(plans);
    let rec = run(env.page_record(), one_connection(options(resolver))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(*calls.lock().unwrap(), 1, "not resolved again");
    assert_eq!(env.joined("Clip.mp4").inputs[0].data, segments.concat());
    for (i, hits) in [(0, 1), (1, 1), (2, 3), (3, 1)] {
        assert_eq!(env.hits(&format!("/h1/seg{i}.ts")), hits, "seg{i}");
    }
    for i in 0..4 {
        assert_eq!(env.hits(&format!("/h2/seg{i}.ts")), 0, "seg{i}");
    }
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fragment_still_refused_is_fetched_again_without_the_finished_fragments() {
    let env = Env::new().await;
    let segments = env.serve_media("/h1", 4, 8 * KIB, 3, None);
    env.serve_media("/h2", 4, 8 * KIB, 3, None);
    env.server.set_status("/h1/seg2.ts", 403);
    let client = HttpClient::new();
    let cancel = CancellationToken::new();
    let mut plans = Vec::new();
    for prefix in ["/h1", "/h2"] {
        let url = env.server.url(&format!("{prefix}/index.m3u8"));
        plans.push(
            resolve_hls(&client, &url, None, &Headers::new(), &cancel)
                .await
                .unwrap(),
        );
    }
    let (resolver, calls) = counting(plans);
    let opts = one_connection(options(resolver));
    let tries = opts.refused_waits.len() + 1;
    let rec = run(env.page_record(), opts).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(*calls.lock().unwrap(), 2);
    assert_eq!(env.hits("/h1/seg2.ts"), tries);
    assert_eq!(env.joined("Clip.mp4").inputs[0].data, segments.concat());
    for (i, hits) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
        assert_eq!(env.hits(&format!("/h2/seg{i}.ts")), hits, "seg{i}");
    }
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_while_waiting_to_try_a_refused_track_again_stops_at_once() {
    let env = Env::new().await;
    env.server.set_status("/expired-a.m4a", 403);
    let (resolver, calls) = counting(vec![tracks_at(&env, "/v.mp4", "/expired-a.m4a")]);
    let opts = StreamTaskOptions {
        refused_waits: vec![Duration::from_secs(60)],
        ..options(resolver)
    };
    let task = Arc::new(StreamTask::new(env.page_record(), opts));
    let paused = pause_when(&task, "the refused audio", |rec| {
        rec.stream.as_ref().unwrap().tracks.get(1).is_some_and(|t| {
            t.file
                .as_ref()
                .is_some_and(|f| f.status == DownloadStatus::Error)
        }) && task.note().as_deref() == Some("Refused by the server, trying again…")
    })
    .await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    assert_eq!(paused.error, None);
    assert_eq!(*calls.lock().unwrap(), 1, "not resolved again");
    assert_eq!(env.hits("/expired-a.m4a"), 1, "not tried again");
    env.close().await;
}

#[test]
fn waits_one_two_three_five_then_eight_seconds_before_trying_a_refused_track_again() {
    let opts = StreamTaskOptions::new(
        HttpClient::new(),
        Arc::new(|| 1),
        None,
        fixed(Resolved::Fallback),
        Arc::new(|_| panic!("no fallback expected")),
    );
    let secs = [1, 2, 3, 5, 8].map(Duration::from_secs);
    assert_eq!(opts.refused_waits, secs);
    assert_eq!(REFUSED_WAITS, secs);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_track_errors_are_not_tried_again() {
    let env = Env::new().await;
    env.server.set_status("/missing.m4a", 404);
    let (resolver, calls) = counting(vec![tracks_at(&env, "/v.mp4", "/missing.m4a")]);
    let rec = run(env.page_record(), options(resolver)).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert!(rec.error.unwrap().contains("404"));
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(env.hits("/missing.m4a"), 1);
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shows_what_it_is_doing_and_a_pause_while_resolving_writes_nothing() {
    let env = Env::new().await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let resolved = env.two_tracks(None);
    let gated: Resolver = Arc::new({
        let gate = gate.clone();
        move |_: &DownloadRecord, _: CancellationToken| {
            let (gate, resolved) = (gate.clone(), resolved.clone());
            Box::pin(async move {
                gate.notified().await;
                Ok(resolved)
            })
        }
    });
    let task = Arc::new(StreamTask::new(env.page_record(), options(gated.clone())));
    let running = tokio::spawn(task.clone().start());
    wait_for("the resolve note", || task.note().is_some()).await;
    assert_eq!(task.note().as_deref(), Some("Getting video addresses…"));
    gate.notify_one();
    running.await.unwrap();
    assert_eq!(task.record().status, DownloadStatus::Completed);
    assert_eq!(task.note(), None);

    // a resolver that honours the cancel: a pause ends it
    std::fs::remove_dir_all(env.dir()).unwrap();
    let waits: Resolver = Arc::new(|_: &DownloadRecord, cancel: CancellationToken| {
        Box::pin(async move {
            cancel.cancelled().await;
            Err(EngineError::Aborted)
        })
    });
    let task = Arc::new(StreamTask::new(env.page_record(), options(waits)));
    let paused = pause_when(&task, "the resolve note", |_| true).await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    assert!(!env.dir().exists());
    env.close().await;
}

#[tokio::test]
async fn lists_every_temp_file_of_a_stream_download() {
    let env = Env::new().await;
    let mut rec = env.page_record();
    let mut inner = rec.clone();
    inner.id = "t0".into();
    inner.kind = DownloadKind::Http;
    inner.filename = track_file_name("Clip.mp4", 0);
    inner.stream = None;
    rec.stream.as_mut().unwrap().tracks = serde_json::from_value(json!([
        { "id": "v", "role": "video", "ext": "mp4", "done": false, "file": inner },
        { "id": "a", "role": "audio", "ext": "ts", "done": false, "frag": { "count": 3, "initDone": false, "done": 1, "bytes": 10 } }
    ]))
    .unwrap();
    let mut names: Vec<String> = stream_temp_files(&rec)
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut expected = [
        "Clip.mp4.turbodl-mux",
        "Clip.mp4.turbodl-t0",
        "Clip.mp4.turbodl-t0.turbodl",
        "Clip.mp4.turbodl-t1",
        "Clip.mp4.turbodl-t1.turbodl",
    ];
    expected.sort();
    assert_eq!(names, expected);
    assert!(
        stream_temp_files(&rec)
            .iter()
            .all(|f| f.parent() == Some(Path::new(&rec.dir)))
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decrypts_an_encrypted_init_section() {
    let env = Env::new().await;
    let key: [u8; 16] = random_bytes(16, 77).try_into().unwrap();
    let mut iv = [0u8; 16];
    iv[15] = 9;
    let (init, media) = (random_bytes(700, 1), random_bytes(5000, 2));
    for (path, data) in [
        ("/enc/key.bin", key.to_vec()),
        ("/enc/init.mp4", encrypt(&init, &key, &iv)),
        ("/enc/s0.m4s", encrypt(&media, &key, &iv)),
    ] {
        env.server.set_file(path, FileSpec::new(data));
    }
    env.serve_text(
        "/enc/index.m3u8",
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x9\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\ns0.m4s\n#EXT-X-ENDLIST\n",
    );
    let rec = env.record(
        json!({ "type": "hls", "url": env.server.url("/enc/index.m3u8"), "variant": null }),
        "mp4",
    );
    let rec = run(rec, options(real_resolver(None))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(
        env.joined("Clip.mp4").inputs[0].data,
        [init, media].concat()
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hands_ytdlp_the_cookies_of_a_stream_it_takes_over() {
    let env = Env::new().await;
    for (origin, header) in [
        (
            json!({ "type": "hls", "url": "https://cdn.example/live.m3u8", "variant": null }),
            Some("cookie"),
        ),
        (
            json!({ "type": "dash", "url": "https://cdn.example/live.mpd", "video": null, "audio": null }),
            Some("Cookie"),
        ),
        (
            json!({ "type": "hls", "url": "https://cdn.example/live.m3u8", "variant": null }),
            None,
        ),
    ] {
        let mut rec = env.record(origin, "mp4");
        if let Some(header) = header {
            rec.headers.insert(header.into(), "s=1; t=2".into());
        }
        let handed: Arc<Mutex<Option<DownloadRecord>>> = Arc::default();
        let opts = StreamTaskOptions {
            fallback: Arc::new({
                let handed = handed.clone();
                move |r: DownloadRecord| {
                    *handed.lock().unwrap() = Some(r.clone());
                    Arc::new(FakeFallback {
                        record: Mutex::new(r),
                    }) as Arc<dyn TaskHandle>
                }
            }),
            ..options(fixed(Resolved::Fallback))
        };
        run(rec, opts).await;
        let handed = handed.lock().unwrap().clone().unwrap();
        let cookies: Option<Vec<(String, String, String)>> =
            handed.ytdlp.unwrap().cookies.map(|list| {
                list.into_iter()
                    .map(|c| (c.domain, c.name, c.value))
                    .collect()
            });
        let cookie = |name: &str, value: &str| {
            (
                "cdn.example".to_string(),
                name.to_string(),
                value.to_string(),
            )
        };
        assert_eq!(
            cookies,
            header.map(|_| vec![cookie("s", "1"), cookie("t", "2")])
        );
    }
    env.close().await;
}

/// Pauses in the second track, its first one done; then that one's temp file is gone, or cut short.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetches_a_finished_track_again_when_its_temp_file_is_gone_or_short() {
    for cut in [None, Some(1000u64)] {
        let env = Env::new().await;
        env.server.set_file(
            "/a.m4a",
            FileSpec {
                throttle_bytes_per_sec: Some(64 * KIB as u64),
                ..FileSpec::new(env.audio.clone())
            },
        );
        let task = Arc::new(StreamTask::new(
            env.page_record(),
            one_connection(options(fixed(env.two_tracks(None)))),
        ));
        let paused = pause_when(&task, "the audio", |rec| {
            let tracks = &rec.stream.as_ref().unwrap().tracks;
            tracks.first().is_some_and(|t| t.done)
                && tracks[1].file.as_ref().is_some_and(|f| f.received > 0)
        })
        .await;
        assert_eq!(paused.status, DownloadStatus::Paused);
        let first = env.dir().join(track_file_name("Clip.mp4", 0));
        match cut {
            None => std::fs::remove_file(&first).unwrap(),
            Some(len) => std::fs::OpenOptions::new()
                .write(true)
                .open(&first)
                .unwrap()
                .set_len(len)
                .unwrap(),
        }
        env.server
            .set_file("/a.m4a", FileSpec::new(env.audio.clone()));
        let rec = run(round_trip(&paused), options(fixed(env.two_tracks(None)))).await;
        assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
        assert_eq!(
            parts(&env.joined("Clip.mp4")),
            [
                ("0:v:0", env.video.as_slice()),
                ("1:a:0", env.audio.as_slice())
            ]
        );
        assert_eq!(env.listing(), ["Clip.mp4"]);
        env.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetches_a_finished_fragment_track_again_when_its_temp_file_is_gone() {
    let env = Env::new().await;
    env.serve_master("/hls");
    let video = env.serve_media("/hls/v", 2, 20 * KIB, 1, None);
    env.serve_media("/hls/a", 6, 16 * KIB, 2, Some(32 * KIB as u64));
    let task = Arc::new(StreamTask::new(
        env.hls_record("/hls"),
        one_connection(options(real_resolver(None))),
    ));
    let paused = pause_when(&task, "an audio fragment", |rec| frag_done(rec, 1) >= 1).await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    std::fs::remove_file(env.dir().join(track_file_name("Clip.mp4", 0))).unwrap();
    let audio = env.serve_media("/hls/a", 6, 16 * KIB, 2, None);
    let rec = run(round_trip(&paused), options(real_resolver(None))).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(
        parts(&env.joined("Clip.mp4")),
        [
            ("0:v:0", video.concat().as_slice()),
            ("1:a:0", audio.concat().as_slice())
        ]
    );
    env.close().await;
}

/// A virus scanner or a player may hold a track's temp file when the video is ready.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_track_file_that_cannot_be_deleted_does_not_fail_the_finished_video() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let env = Env::new().await;
    env.server.set_file(
        "/a.m4a",
        FileSpec {
            throttle_bytes_per_sec: Some(64 * KIB as u64),
            ..FileSpec::new(env.audio.clone())
        },
    );
    let task = Arc::new(StreamTask::new(
        env.page_record(),
        one_connection(options(fixed(env.two_tracks(None)))),
    ));
    let running = tokio::spawn(task.clone().start());
    wait_for("the video track", || {
        let rec = task.record();
        let tracks = &rec.stream.as_ref().unwrap().tracks;
        tracks.first().is_some_and(|t| t.done)
    })
    .await;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(env.dir().join(track_file_name("Clip.mp4", 0)))
        .unwrap();
    running.await.unwrap();
    let rec = task.record();
    assert_eq!(rec.status, DownloadStatus::Completed, "{:?}", rec.error);
    assert_eq!(rec.filename, "Clip.mp4");
    env.joined("Clip.mp4");
    // the other track's file is gone all the same
    assert_eq!(env.listing(), ["Clip.mp4", "Clip.mp4.turbodl-t0"]);
    drop(held);
    env.close().await;
}
