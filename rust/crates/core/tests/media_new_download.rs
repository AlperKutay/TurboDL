//! Choosing a quality and building the download record (TS `test/media/new-download.test.ts`).

use std::collections::BTreeMap;

use turbodl_core::media::new_download::{
    PageDownloadInput, PickOptions, StreamDownloadInput, StreamKind, page_download, pick_format,
    stream_download,
};
use turbodl_core::media::quality::{audio_only, single_option};
use turbodl_core::model::{
    BrowserCookie, Category, DownloadKind, MediaFormatOption, StreamOrigin, StreamOutput,
};

fn opt(height: u32) -> MediaFormatOption {
    MediaFormatOption {
        id: format!("h{height}"),
        label: format!("{height}p"),
        format_selector: format!("sel{height}"),
        audio_only: false,
        height: Some(height),
    }
}

fn ladder() -> Vec<MediaFormatOption> {
    vec![opt(1080), opt(720), opt(480), audio_only()]
}

fn max(height: u32) -> PickOptions {
    PickOptions {
        max_height: Some(height),
        ..Default::default()
    }
}

#[test]
fn takes_the_best_quality_by_default() {
    assert_eq!(
        pick_format(&ladder(), &PickOptions::default())
            .unwrap()
            .option
            .id,
        "h1080"
    );
}

#[test]
fn takes_the_highest_quality_not_above_max_height() {
    let picked = pick_format(&ladder(), &max(720)).unwrap();
    assert_eq!(picked.option, ladder()[1]);
    assert_eq!(picked.warning, None);
}

#[test]
fn takes_the_lowest_one_with_a_warning_when_none_is_low_enough() {
    let picked = pick_format(&ladder(), &max(360)).unwrap();
    assert_eq!(picked.option, ladder()[2]);
    assert_eq!(
        picked.warning.as_deref(),
        Some("No quality at or below 360p; taking 480p.")
    );
}

#[test]
fn takes_the_audio_option_for_audio() {
    let audio = PickOptions {
        audio: true,
        ..Default::default()
    };
    assert_eq!(pick_format(&ladder(), &audio).unwrap().option, audio_only());
    assert!(pick_format(&[opt(720)], &audio).is_none());
}

#[test]
fn is_none_when_there_is_only_audio() {
    assert!(pick_format(&[audio_only()], &PickOptions::default()).is_none());
}

#[test]
fn takes_a_heightless_option_by_default() {
    assert_eq!(
        pick_format(&[single_option()], &PickOptions::default())
            .unwrap()
            .option,
        single_option()
    );
}

#[test]
fn a_heightless_ladder_ignores_max_height() {
    assert_eq!(
        pick_format(&[single_option()], &max(360)).unwrap().option,
        single_option()
    );
}

fn headers() -> BTreeMap<String, String> {
    BTreeMap::from([("Referer".to_string(), "https://v.example/".to_string())])
}

#[test]
fn a_page_download_goes_through_yt_dlps_addresses() {
    let cookie = BrowserCookie {
        domain: "v.example".into(),
        host_only: true,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: "a".into(),
        value: "1".into(),
        http_only: None,
        same_site: None,
    };
    let d = page_download(PageDownloadInput {
        page_url: "https://v.example/watch?v=1".into(),
        title: "My: clip?".into(),
        option: opt(720),
        dir: "/dl/Video".into(),
        headers: headers(),
        cookies: Some(vec![cookie.clone()]),
    });
    assert_eq!(d.kind, DownloadKind::Stream);
    assert_eq!(d.url, "https://v.example/watch?v=1");
    assert_eq!(d.page_url.as_deref(), Some("https://v.example/watch?v=1"));
    assert_eq!(d.filename, "My_ clip_.mp4");
    assert_eq!(d.category, Category::Video);
    assert_eq!(d.size, None);
    assert!(d.resumable);
    assert_eq!(d.headers, headers());
    let stream = d.stream.unwrap();
    assert_eq!(stream.output, StreamOutput::Mp4);
    assert!(stream.tracks.is_empty());
    match stream.origin {
        StreamOrigin::Ytdlp {
            page_url,
            format_selector,
            cookies,
            ..
        } => {
            assert_eq!(page_url, "https://v.example/watch?v=1");
            assert_eq!(format_selector, "sel720");
            assert_eq!(cookies, Some(vec![cookie]));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_page_download_for_audio_is_mp3_in_music_and_an_empty_title_becomes_video() {
    let d = page_download(PageDownloadInput {
        page_url: "https://v.example/w".into(),
        title: "".into(),
        option: audio_only(),
        dir: "/dl".into(),
        headers: BTreeMap::new(),
        cookies: None,
    });
    assert_eq!(d.filename, "video.mp3");
    assert_eq!(d.category, Category::Music);
    let stream = d.stream.unwrap();
    assert_eq!(stream.output, StreamOutput::Mp3);
    let StreamOrigin::Ytdlp { cookies, .. } = stream.origin else {
        panic!("ytdlp origin")
    };
    assert_eq!(cookies, None);
}

fn stream_input(kind: StreamKind, option: MediaFormatOption) -> StreamDownloadInput {
    StreamDownloadInput {
        url: "https://cdn.example/a.m3u8".into(),
        page_url: "https://v.example/page".into(),
        kind,
        title: "Clip".into(),
        option,
        dir: "/dl".into(),
        headers: headers(),
    }
}

#[test]
fn an_hls_download_remembers_the_variant_or_none_for_a_plain_playlist() {
    let d = stream_download(stream_input(StreamKind::Hls, opt(720)));
    assert_eq!(d.kind, DownloadKind::Stream);
    assert_eq!(d.url, "https://cdn.example/a.m3u8");
    assert_eq!(d.page_url.as_deref(), Some("https://v.example/page"));
    assert_eq!(d.filename, "Clip.mp4");
    let StreamOrigin::Hls { url, variant, .. } = d.stream.unwrap().origin else {
        panic!("hls origin")
    };
    assert_eq!(url, "https://cdn.example/a.m3u8");
    assert_eq!(variant.as_deref(), Some("sel720"));

    let plain = stream_download(stream_input(StreamKind::Hls, single_option()));
    let StreamOrigin::Hls { variant, .. } = plain.stream.unwrap().origin else {
        panic!("hls origin")
    };
    assert_eq!(variant, None);
}

#[test]
fn a_dash_download_remembers_the_video_representation_or_none_for_audio() {
    let d = stream_download(stream_input(StreamKind::Dash, opt(720)));
    let StreamOrigin::Dash { video, audio, .. } = d.stream.unwrap().origin else {
        panic!("dash origin")
    };
    assert_eq!(video.as_deref(), Some("sel720"));
    assert_eq!(audio, None);

    let a = stream_download(stream_input(StreamKind::Dash, audio_only()));
    assert_eq!(a.filename, "Clip.mp3");
    assert_eq!(a.category, Category::Music);
    let stream = a.stream.unwrap();
    assert_eq!(stream.output, StreamOutput::Mp3);
    let StreamOrigin::Dash { video, .. } = stream.origin else {
        panic!("dash origin")
    };
    assert_eq!(video, None);
}
