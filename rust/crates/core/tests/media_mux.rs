//! The pure half of `apps/desktop/test/media/mux.test.ts` (`muxArgs`, `canSkipMux`); the joins
//! run the fake ffmpeg and live in the testkit crate.

use std::path::{Path, PathBuf};

use turbodl_core::media::mux::{MuxFormat, MuxInput, can_skip_mux, mux_args};
use turbodl_core::model::{StreamOutput, TrackRole};

fn input(path: &str, role: TrackRole, ext: &str) -> MuxInput {
    MuxInput {
        path: PathBuf::from(path),
        role,
        ext: ext.into(),
    }
}

#[test]
fn maps_a_video_and_an_audio_track_into_mp4_without_re_encoding() {
    let args = mux_args(
        &[
            input("v", TrackRole::Video, "mp4"),
            input("a", TrackRole::Audio, "m4a"),
        ],
        Path::new("out"),
        MuxFormat::Mp4,
    );
    assert_eq!(
        args,
        [
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
            "v",
            "-i",
            "a",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c",
            "copy",
            "-f",
            "mp4",
            "out"
        ]
    );
}

#[test]
fn fixes_aac_from_ts_for_mp4_and_keeps_optional_streams_of_a_muxed_track() {
    let ts = [input("s", TrackRole::Av, "ts")];
    let args = mux_args(&ts, Path::new("out"), MuxFormat::Mp4);
    assert!(args.contains(&"aac_adtstoasc".to_string()));
    assert!(args.join(" ").contains("-map 0:v:0? -map 0:a:0?"));
    let mkv = mux_args(&ts, Path::new("out"), MuxFormat::Matroska);
    assert!(!mkv.contains(&"aac_adtstoasc".to_string()));
}

#[test]
fn a_role_from_a_newer_build_is_mapped_like_a_muxed_track() {
    let args = mux_args(
        &[input("s", TrackRole::Other("subtitles".into()), "mp4")],
        Path::new("out"),
        MuxFormat::Mp4,
    );
    assert!(args.join(" ").contains("-map 0:v:0? -map 0:a:0?"));
}

#[test]
fn encodes_mp3_for_audio_only() {
    let args = mux_args(
        &[input("a", TrackRole::Audio, "m4a")],
        Path::new("out"),
        MuxFormat::Mp3,
    );
    assert_eq!(
        args[4..],
        [
            "-i",
            "a",
            "-vn",
            "-c:a",
            "libmp3lame",
            "-q:a",
            "2",
            "-f",
            "mp3",
            "out"
        ]
    );
}

#[test]
fn skips_ffmpeg_only_for_a_single_progressive_mp4_with_sound() {
    let av_mp4 = [input("x", TrackRole::Av, "mp4")];
    assert!(can_skip_mux(&av_mp4, &StreamOutput::Mp4, false));
    assert!(!can_skip_mux(&av_mp4, &StreamOutput::Mp4, true));
    assert!(!can_skip_mux(
        &[input("x", TrackRole::Av, "webm")],
        &StreamOutput::Mp4,
        false
    ));
    assert!(!can_skip_mux(
        &[input("x", TrackRole::Audio, "m4a")],
        &StreamOutput::Mp3,
        false
    ));
    assert!(!can_skip_mux(
        &av_mp4,
        &StreamOutput::Other("webm".into()),
        false
    ));
}
