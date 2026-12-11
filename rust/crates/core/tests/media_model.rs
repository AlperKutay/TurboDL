//! The video part of the model: every shape the Electron app writes round-trips to an equal
//! `serde_json::Value`, with fields this build does not know kept.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use turbodl_core::model::{
    DownloadRecord, FormatsResult, MediaChoice, MediaDecision, PendingMedia, StateFile,
    StreamOrigin, StreamOutput, TrackRole,
};

fn round_trip<T: Serialize + DeserializeOwned>(input: Value) -> T {
    let parsed: T = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), input);
    parsed
}

// Fractional so JSON 0 vs 0.0 (the cookie's f64) does not matter.
fn cookie() -> Value {
    json!({
        "domain": ".example.com", "hostOnly": false, "path": "/", "secure": true,
        "expires": 1893456000.5, "name": "sid", "value": "abc",
        "httpOnly": true, "sameSite": "no_restriction"
    })
}

fn record(extra: Value) -> Value {
    let mut base = json!({
        "id": "r1", "kind": "stream", "url": "https://e.com/m.m3u8", "filename": "v.mp4",
        "dir": "D:\\Videos", "category": "video", "size": null, "received": 0,
        "status": "downloading", "headers": {}, "resumable": false, "segments": [],
        "viaScheduler": false, "createdAt": 1760000000000i64
    });
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base
}

#[test]
fn ytdlp_record_with_cookies_and_unknown_fields() {
    let input = record(json!({
        "kind": "ytdlp",
        "ytdlp": {
            "formatSelector": "bv*[height<=1080]+ba/b", "audioOnly": false,
            "cookies": [cookie()], "futureOption": {"a": [1, 2]}
        }
    }));
    let rec: DownloadRecord = round_trip(input);
    let y = rec.ytdlp.unwrap();
    assert_eq!(y.format_selector, "bv*[height<=1080]+ba/b");
    assert_eq!(y.cookies.unwrap().len(), 1);
    assert!(y.extra.contains_key("futureOption"));
}

#[test]
fn ytdlp_record_without_cookies() {
    let rec: DownloadRecord = round_trip(record(json!({
        "kind": "ytdlp", "ytdlp": {"formatSelector": "ba", "audioOnly": true}
    })));
    assert!(rec.ytdlp.unwrap().cookies.is_none());
}

#[test]
fn stream_origins_round_trip() {
    for origin in [
        json!({"type": "ytdlp", "pageUrl": "https://y.com/watch?v=1", "formatSelector": "b",
                   "cookies": [cookie()], "newer": true}),
        json!({"type": "ytdlp", "pageUrl": "https://y.com/watch?v=1", "formatSelector": "b"}),
        json!({"type": "hls", "url": "https://e.com/a.m3u8", "variant": "720"}),
        json!({"type": "hls", "url": "https://e.com/a.m3u8", "variant": null}),
        json!({"type": "hls", "url": "https://e.com/a.m3u8", "variant": "audio", "x": 1}),
        json!({"type": "dash", "url": "https://e.com/a.mpd", "video": "v1", "audio": "a1"}),
        json!({"type": "dash", "url": "https://e.com/a.mpd", "video": null, "audio": null}),
    ] {
        let parsed: StreamOrigin = round_trip(origin);
        assert!(!matches!(parsed, StreamOrigin::Other(_)));
    }
}

#[test]
fn unknown_origin_type_is_kept_not_fatal() {
    let origin = json!({"type": "rtmp", "url": "rtmp://e.com/live", "key": [1, 2]});
    let parsed: StreamOrigin = round_trip(origin.clone());
    assert_eq!(parsed, StreamOrigin::Other(origin));
    // a known type with unusable fields is kept too
    let broken = json!({"type": "hls", "variant": 3});
    let parsed: StreamOrigin = round_trip(broken.clone());
    assert_eq!(parsed, StreamOrigin::Other(broken));
}

#[test]
fn record_with_unknown_origin_still_loads_in_state_file() {
    let state = json!({"version": 1, "downloads": [record(json!({
        "stream": {"origin": {"type": "mss", "u": 1}, "output": "mp4", "tracks": []}
    }))]});
    let parsed: StateFile = round_trip(state);
    assert_eq!(parsed.downloads.len(), 1);
}

#[test]
fn stream_record_with_every_track_shape() {
    let file_track_record = record(json!({
        "id": "inner", "kind": "http", "url": "https://e.com/v.mp4", "filename": "v.f137.mp4",
        "size": 2000, "received": 1000, "status": "paused", "resumable": true, "etag": "\"x\"",
        "segments": [{"start": 0, "end": 999, "received": 1000}, {"start": 1000, "end": 1999, "received": 0}]
    }));
    let input = record(json!({
        "stream": {
            "origin": {"type": "ytdlp", "pageUrl": "https://y.com/w", "formatSelector": "b"},
            "output": "mp4",
            "tracks": [
                {"id": "137", "role": "video", "ext": "mp4", "done": false, "file": file_track_record,
                 "trackFuture": 1},
                {"id": "140", "role": "audio", "ext": "m4a", "done": true},
                {"id": "720", "role": "av", "ext": "ts", "done": false,
                 "frag": {"count": 200, "initDone": true, "done": 17, "bytes": 123456, "extra": "kept"}}
            ],
            "streamFuture": "kept"
        }
    }));
    let rec: DownloadRecord = round_trip(input);
    let stream = rec.stream.unwrap();
    assert_eq!(stream.tracks.len(), 3);
    assert_eq!(stream.tracks[0].role, TrackRole::Video);
    let inner = stream.tracks[0].file.as_ref().unwrap();
    assert_eq!(inner.received, 1000);
    assert_eq!(inner.segments.len(), 2);
    assert_eq!(stream.tracks[2].frag.as_ref().unwrap().done, 17);
    assert!(stream.extra.contains_key("streamFuture"));
    assert!(stream.tracks[0].extra.contains_key("trackFuture"));
}

#[test]
fn unknown_output_and_role_survive() {
    let input = record(json!({
        "stream": {
            "origin": {"type": "hls", "url": "u", "variant": null},
            "output": "mkv",
            "tracks": [{"id": "s1", "role": "subtitle", "ext": "vtt", "done": true,
                        "file": record(json!({"id": "inner"}))}]
        }
    }));
    let rec: DownloadRecord = round_trip(input);
    let stream = rec.stream.unwrap();
    assert_eq!(stream.output, StreamOutput::Other("mkv".into()));
    assert_eq!(stream.tracks[0].role, TrackRole::Other("subtitle".into()));
}

#[test]
fn missing_tracks_default_to_empty() {
    let rec: DownloadRecord = serde_json::from_value(record(json!({
        "stream": {"origin": {"type": "hls", "url": "u", "variant": null}, "output": "mp4"}
    })))
    .unwrap();
    assert!(rec.stream.unwrap().tracks.is_empty());
}

#[test]
fn mp3_output() {
    round_trip::<DownloadRecord>(record(json!({
        "stream": {"origin": {"type": "dash", "url": "u", "video": null, "audio": "a"},
                   "output": "mp3", "tracks": []}
    })));
}

fn option() -> Value {
    json!({"id": "720", "label": "720p", "formatSelector": "b[height<=720]", "audioOnly": false,
           "height": 720})
}

#[test]
fn media_choices_decisions_and_results() {
    round_trip::<MediaChoice>(json!({"kind": "item", "index": 2}));
    round_trip::<MediaChoice>(json!({"kind": "item", "index": 0, "option": option()}));
    round_trip::<MediaChoice>(json!({"kind": "format", "option": option()}));
    round_trip::<MediaDecision>(json!({"dir": "D:\\V", "mode": "now"}));
    round_trip::<MediaDecision>(json!({"dir": "D:\\V", "mode": "later"}));
    round_trip::<FormatsResult>(json!({
        "ok": true, "title": "T",
        "options": [option(), {"id": "audio", "label": "Audio", "formatSelector": "ba", "audioOnly": true}],
        "usedLogin": false
    }));
    let err: FormatsResult = round_trip(json!({"ok": false, "error": "Sign in required"}));
    assert_eq!(
        err,
        FormatsResult::Err {
            error: "Sign in required".into()
        }
    );
}

#[test]
fn pending_media_round_trips() {
    round_trip::<PendingMedia>(json!({
        "pendingId": "p1", "pageUrl": "https://y.com/w", "title": "Clip",
        "items": [{"url": "https://e.com/a.m3u8", "kind": "hls", "contentType": "x", "size": 5}],
        "headers": {"Referer": "https://y.com/"}, "defaultDir": "D:\\V",
        "cookieJar": [cookie()], "useLogin": true
    }));
}

#[test]
fn fractional_ytdlp_estimates_load_floored_and_save_as_integers() {
    // yt-dlp's `total_bytes_estimate` is a float; the Electron app stores it as is
    let input = record(json!({
        "kind": "ytdlp", "size": 123456789.5, "received": 1000.25,
        "ytdlp": {"formatSelector": "b", "audioOnly": false}
    }));
    let rec: DownloadRecord = serde_json::from_value(input).unwrap();
    assert_eq!(rec.size, Some(123456789));
    assert_eq!(rec.received, 1000);
    let out = serde_json::to_value(&rec).unwrap();
    assert_eq!(out["size"], json!(123456789));
    assert_eq!(out["received"], json!(1000));
}

#[test]
fn odd_numbers_in_records_are_read_leniently() {
    let rec: DownloadRecord = serde_json::from_value(record(json!({
        "size": -5, "received": null,
        "segments": [{"start": 0.0, "end": 99.9, "received": 50.5}],
        "stream": {"origin": {"type": "hls", "url": "u", "variant": null}, "output": "mp4",
                   "tracks": [{"id": "1", "role": "av", "ext": "ts", "done": false,
                               "frag": {"count": 10.0, "initDone": true, "done": 2.0, "bytes": 2048.75}},
                              {"id": "2", "role": "audio", "ext": "m4a", "done": false,
                               "file": record(json!({"size": 7.5, "received": 3.5}))}]}
    })))
    .unwrap();
    assert_eq!(rec.size, None);
    assert_eq!(rec.received, 0);
    let seg = rec.segments[0];
    assert_eq!((seg.start, seg.end, seg.received), (0, 99, 50));
    let stream = rec.stream.unwrap();
    let frag = stream.tracks[0].frag.as_ref().unwrap();
    assert_eq!((frag.count, frag.done, frag.bytes), (10, 2, 2048));
    let inner = stream.tracks[1].file.as_ref().unwrap();
    assert_eq!((inner.size, inner.received), (Some(7), 3));
    // a size that is missing altogether still reads as unknown
    let mut bare = record(json!({}));
    bare.as_object_mut().unwrap().remove("size");
    let rec: DownloadRecord = serde_json::from_value(bare).unwrap();
    assert_eq!(rec.size, None);
}

#[test]
fn unknown_top_level_record_fields_round_trip() {
    let input = record(json!({
        "futureField": {"a": [1, 2]}, "maxConnections": 4,
        "stream": {"origin": {"type": "hls", "url": "u", "variant": null}, "output": "mp4",
                   "tracks": [{"id": "1", "role": "video", "ext": "mp4", "done": false,
                               "file": record(json!({"id": "inner", "innerFuture": true}))}]}
    }));
    let rec: DownloadRecord = round_trip(input);
    assert!(rec.extra.contains_key("futureField"));
    assert!(rec.extra.contains_key("maxConnections"));
    let inner = rec.stream.unwrap().tracks[0].file.clone().unwrap();
    assert!(inner.extra.contains_key("innerFuture"));
}
