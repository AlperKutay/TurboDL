use turbodl_core::media::{MediaResponseInfo, add_media_item, classify_media, describe_media};
use turbodl_core::model::{MediaItem, MediaKind};

fn info(url: &str, content_type: Option<&str>, size: Option<u64>) -> MediaResponseInfo {
    MediaResponseInfo {
        url: url.into(),
        content_type: content_type.map(Into::into),
        size,
    }
}

fn item(url: &str, kind: MediaKind, content_type: Option<&str>) -> MediaItem {
    MediaItem {
        url: url.into(),
        kind,
        content_type: content_type.map(Into::into),
        size: None,
        cookies: None,
    }
}

#[test]
fn detects_hls_and_dash_by_type_or_extension() {
    let hls = Some(MediaKind::Hls);
    assert_eq!(
        classify_media(&info("https://cdn.x/a/master.m3u8", None, None)),
        hls
    );
    assert_eq!(
        classify_media(&info(
            "https://cdn.x/a/play",
            Some("application/vnd.apple.mpegurl"),
            None
        )),
        hls
    );
    assert_eq!(
        classify_media(&info(
            "https://cdn.x/a/play",
            Some("application/x-mpegURL; charset=utf-8"),
            None
        )),
        hls
    );
    assert_eq!(
        classify_media(&info("https://cdn.x/a/manifest.mpd", None, None)),
        Some(MediaKind::Dash)
    );
    assert_eq!(
        classify_media(&info(
            "https://cdn.x/a/m",
            Some("application/dash+xml"),
            None
        )),
        Some(MediaKind::Dash)
    );
}

#[test]
fn detects_large_direct_media_files() {
    let file = Some(MediaKind::File);
    assert_eq!(
        classify_media(&info(
            "https://x.com/v.mp4",
            Some("video/mp4"),
            Some(5_000_000)
        )),
        file
    );
    assert_eq!(
        classify_media(&info("https://x.com/stream", Some("audio/mpeg"), None)),
        file
    );
}

#[test]
fn ignores_small_files_segments_and_googlevideo() {
    for i in [
        info("https://x.com/v.mp4", Some("video/mp4"), Some(1000)),
        info(
            "https://x.com/seg-1.ts",
            Some("video/mp2t"),
            Some(2_000_000),
        ),
        info("https://x.com/seg", Some("video/mp2t"), Some(2_000_000)),
        info("https://x.com/chunk.m4s", None, Some(2_000_000)),
        info(
            "https://rr1.googlevideo.com/videoplayback",
            Some("video/mp4"),
            Some(9_000_000),
        ),
        info("https://x.com/page", Some("text/html"), None),
        info("not a url", None, None),
        info("ftp://x.com/v.mp4", Some("video/mp4"), None),
    ] {
        assert_eq!(classify_media(&i), None, "{}", i.url);
    }
}

#[test]
fn add_media_item_deduplicates_moving_to_the_end() {
    let it = |n: u32| item(&format!("https://x.com/{n}.mp4"), MediaKind::File, None);
    let list = add_media_item(add_media_item(vec![it(1), it(2)], it(1), 30), it(3), 30);
    let urls: Vec<_> = list.iter().map(|m| m.url.clone()).collect();
    assert_eq!(urls, [it(2).url, it(1).url, it(3).url]);
}

#[test]
fn add_media_item_keeps_only_the_newest() {
    let it = |n: u32| item(&format!("https://x.com/{n}.mp4"), MediaKind::File, None);
    let mut list = Vec::new();
    for i in 0..5 {
        list = add_media_item(list, it(i), 3);
    }
    let urls: Vec<_> = list.iter().map(|m| m.url.clone()).collect();
    assert_eq!(urls, [it(2).url, it(3).url, it(4).url]);
}

#[test]
fn describes_kinds() {
    assert_eq!(
        describe_media(&item("https://x/a.m3u8", MediaKind::Hls, None)),
        "HLS stream"
    );
    assert_eq!(
        describe_media(&item("https://x/a.mpd", MediaKind::Dash, None)),
        "DASH stream"
    );
    assert_eq!(
        describe_media(&item("https://x/a.webm", MediaKind::File, None)),
        "Video file (webm)"
    );
    assert_eq!(
        describe_media(&item("https://x/a", MediaKind::File, Some("audio/mpeg"))),
        "Audio file (mp3)"
    );
    assert_eq!(
        describe_media(&item("https://x/a", MediaKind::File, None)),
        "Video file"
    );
}
