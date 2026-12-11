//! Port of the "mux with the bundled ffmpeg" half of `apps/desktop/test/media/mux.test.ts`, run
//! against the fake ffmpeg, plus pause and drop killing ffmpeg's whole process tree.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::EngineError;
use turbodl_core::media::mux::{MuxInput, mux};
use turbodl_core::model::{StreamOutput, TrackRole};
use turbodl_testkit::fake_ffmpeg::read_join;
use turbodl_testkit::process::{process_alive, wait_until_gone};

const FFMPEG: &str = env!("CARGO_BIN_EXE_fake-ffmpeg");

fn ffmpeg() -> Option<&'static Path> {
    Some(Path::new(FFMPEG))
}

fn temp() -> TempDir {
    tempfile::Builder::new()
        .prefix("turbodl-mux-")
        .tempdir()
        .unwrap()
}

fn write(dir: &TempDir, name: &str, data: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, data).unwrap();
    path
}

fn input(path: &Path, role: TrackRole, ext: &str) -> MuxInput {
    MuxInput {
        path: path.to_path_buf(),
        role,
        ext: ext.into(),
    }
}

fn none() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn joins_video_and_audio_into_one_mp4() {
    let dir = temp();
    let v = write(&dir, "v.mp4", b"video bytes");
    let a = write(&dir, "a.m4a", b"audio bytes");
    let out = dir.path().join("joined.turbodl-mux");
    let ext = mux(
        ffmpeg(),
        &[
            input(&v, TrackRole::Video, "mp4"),
            input(&a, TrackRole::Audio, "m4a"),
        ],
        &out,
        &StreamOutput::Mp4,
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(ext, "mp4");
    let join = read_join(&out).unwrap();
    assert_eq!(join.format, "mp4");
    let parts: Vec<(&str, &[u8])> = join
        .inputs
        .iter()
        .map(|i| (i.maps.as_str(), i.data.as_slice()))
        .collect();
    assert_eq!(
        parts,
        [
            ("0:v:0", b"video bytes".as_slice()),
            ("1:a:0", b"audio bytes".as_slice())
        ]
    );
}

#[tokio::test]
async fn remuxes_a_ts_track_to_mp4() {
    let dir = temp();
    let ts = write(&dir, "joined.ts", b"transport stream");
    let out = dir.path().join("ts.turbodl-mux");
    let ext = mux(
        ffmpeg(),
        &[input(&ts, TrackRole::Av, "ts")],
        &out,
        &StreamOutput::Mp4,
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(ext, "mp4");
    let join = read_join(&out).unwrap();
    assert_eq!(join.format, "mp4");
    assert!(join.options.contains("-bsf:a aac_adtstoasc"));
    assert_eq!(join.inputs[0].maps, "0:v:0?,0:a:0?");
}

#[tokio::test]
async fn converts_audio_to_mp3() {
    let dir = temp();
    let a = write(&dir, "a2.m4a", b"audio bytes");
    let out = dir.path().join("song.turbodl-mux");
    let ext = mux(
        ffmpeg(),
        &[input(&a, TrackRole::Audio, "m4a")],
        &out,
        &StreamOutput::Mp3,
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(ext, "mp3");
    let join = read_join(&out).unwrap();
    assert_eq!(join.format, "mp3");
    assert!(join.options.contains("-c:a libmp3lame"));
}

#[tokio::test]
async fn falls_back_to_mkv_when_mp4_cannot_hold_the_audio() {
    let dir = temp();
    let v = write(&dir, "v3.mp4", b"video bytes");
    let wav = write(&dir, "adpcm.wav", b"FAKE:no-mp4");
    let out = dir.path().join("odd.turbodl-mux");
    let ext = mux(
        ffmpeg(),
        &[
            input(&v, TrackRole::Video, "mp4"),
            input(&wav, TrackRole::Audio, "wav"),
        ],
        &out,
        &StreamOutput::Mp4,
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(ext, "mkv");
    let join = read_join(&out).unwrap();
    assert_eq!(join.format, "matroska");
    assert_eq!(join.inputs.len(), 2);
}

#[tokio::test]
async fn explains_a_missing_ffmpeg_and_a_failed_join() {
    let dir = temp();
    let err = mux(
        None,
        &[],
        &dir.path().join("x"),
        &StreamOutput::Mp4,
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.describe(),
        "ffmpeg not found; could not join the video."
    );
    let bad = write(&dir, "bad.mp4", b"FAKE:fail");
    let err = mux(
        ffmpeg(),
        &[input(&bad, TrackRole::Audio, "mp4")],
        &dir.path().join("y"),
        &StreamOutput::Mp3,
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.describe(),
        format!(
            "Joining failed: {}: Invalid data found when processing input",
            bad.display()
        )
    );
    let silent = write(&dir, "silent.m4a", b"FAKE:silent-fail");
    let err = mux(
        ffmpeg(),
        &[input(&silent, TrackRole::Audio, "m4a")],
        &dir.path().join("z"),
        &StreamOutput::Mp3,
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.describe(), "Joining failed: ffmpeg exit code 1");
}

#[tokio::test]
async fn stops_ffmpeg_when_paused() {
    let dir = temp();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let x = write(&dir, "x.mp4", b"video");
    let err = mux(
        ffmpeg(),
        &[input(&x, TrackRole::Av, "mp4")],
        &dir.path().join("z"),
        &StreamOutput::Mp4,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, EngineError::Aborted));
    assert_eq!(err.describe(), "Cancelled.");
    assert!(!dir.path().join("z").exists());
}

/// Starts a join whose ffmpeg runs a grandchild; returns the run and [ffmpeg pid, grandchild pid].
async fn start_tree(
    dir: &TempDir,
    cancel: CancellationToken,
) -> (
    tokio::task::JoinHandle<Result<&'static str, EngineError>>,
    Vec<u32>,
) {
    let pids_file = dir.path().join("pids.txt");
    let input_path = write(
        dir,
        "tree.mp4",
        format!("FAKE:tree {}", pids_file.display()).as_bytes(),
    );
    let out = dir.path().join("tree.turbodl-mux");
    let run = tokio::spawn(async move {
        mux(
            ffmpeg(),
            &[input(&input_path, TrackRole::Av, "mp4")],
            &out,
            &StreamOutput::Mp4,
            &cancel,
        )
        .await
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let pids: Vec<u32> = loop {
        if let Ok(text) = std::fs::read_to_string(&pids_file) {
            break text
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect();
        }
        assert!(Instant::now() < deadline, "the fake never started its tree");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(pids.iter().all(|p| process_alive(*p)));
    (run, pids)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_during_the_join_kills_ffmpegs_whole_tree_and_tries_no_mkv() {
    let dir = temp();
    let cancel = CancellationToken::new();
    let (run, pids) = start_tree(&dir, cancel.clone()).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .expect("the join stops after a pause")
        .unwrap();
    assert!(matches!(result, Err(EngineError::Aborted)));
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
    // a second ffmpeg (the mkv attempt) would have written a second pids pair or an output
    assert!(!dir.path().join("tree.turbodl-mux").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_join_kills_ffmpegs_whole_tree() {
    let dir = temp();
    let (run, pids) = start_tree(&dir, CancellationToken::new()).await;
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert!(wait_until_gone(&pids, Duration::from_secs(10)));
}
