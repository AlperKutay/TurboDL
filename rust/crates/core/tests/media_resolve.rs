//! Port of `apps/desktop/test/media/resolve.test.ts` (the parts that need no yt-dlp; the
//! `createResolver` cases that run the fake yt-dlp live in the testkit crate), plus redirect, size
//! limit, DRM, truthiness and `create_resolver` dispatch checks.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::media::resolve::{
    DRM_MESSAGE, Resolved, ResolverDeps, STREAM_DRM_MESSAGE, StreamKind, TrackPlan, TrackSource,
    cookie_header_from_ytdlp, create_resolver, fetch_text, resolve_dash, resolve_hls,
    stream_options, tracks_from_ytdlp_info,
};
use turbodl_core::model::{DownloadRecord, TrackRole};
use turbodl_testkit::{FileSpec, TestServer};

const MASTER: &str = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud",NAME="Main",DEFAULT=YES,URI="a/index.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aud"
v360/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="aud"
v720/index.m3u8
"#;
const MEDIA: &str = "#EXTM3U\n#EXTINF:2,\ns0.ts\n#EXTINF:2,\ns1.ts\n#EXT-X-ENDLIST\n";
const LIVE: &str = "#EXTM3U\n#EXTINF:2,\ns0.ts\n";
const DRM_MEDIA: &str =
    "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:2,\ns.ts\n#EXT-X-ENDLIST\n";
const MPD: &str = r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
    <AdaptationSet contentType="video" mimeType="video/mp4"><SegmentTemplate duration="2" media="$RepresentationID$/$Number$.m4s" initialization="$RepresentationID$/init.mp4"/>
      <Representation id="v1" bandwidth="1000000" height="360"/><Representation id="v2" bandwidth="3000000" height="720"/></AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4"><SegmentTemplate duration="2" media="$RepresentationID$/$Number$.m4s" initialization="$RepresentationID$/init.mp4"/>
      <Representation id="a1" bandwidth="128000" codecs="mp4a.40.2"/></AdaptationSet></Period></MPD>"#;

fn serve(server: &TestServer, path: &str, text: &str) {
    server.set_file(path, FileSpec::new(text.as_bytes().to_vec()));
}

fn serve_hls(server: &TestServer) {
    serve(server, "/h/master.m3u8", MASTER);
    for p in [
        "/h/v360/index.m3u8",
        "/h/v720/index.m3u8",
        "/h/a/index.m3u8",
    ] {
        serve(server, p, MEDIA);
    }
}

fn headers(pairs: &[(&str, &str)]) -> Headers {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn none() -> CancellationToken {
    CancellationToken::new()
}

fn tracks(r: Resolved) -> Vec<TrackPlan> {
    match r {
        Resolved::Tracks(t) => t,
        Resolved::Fallback => panic!("expected tracks, got a fallback"),
    }
}

fn ids_roles(r: Resolved) -> Vec<(String, TrackRole)> {
    tracks(r).into_iter().map(|t| (t.id, t.role)).collect()
}

fn message(err: EngineError) -> String {
    err.describe()
}

async fn from_info(info: Value) -> Result<Resolved, EngineError> {
    tracks_from_ytdlp_info(&HttpClient::new(), &info, &none()).await
}

#[test]
fn cookie_header_keeps_pairs_and_drops_attributes() {
    assert_eq!(
        cookie_header_from_ytdlp(&json!(
            "GVCK=def; Domain=.googlevideo.com; Path=/; Secure; Expires=Thu, 01 Jan 2026 00:00:00 GMT; X=1; HttpOnly"
        ))
        .as_deref(),
        Some("GVCK=def; X=1")
    );
    assert_eq!(cookie_header_from_ytdlp(&Value::Null), None);
    assert_eq!(cookie_header_from_ytdlp(&json!("Domain=.x; Path=/")), None);
    assert_eq!(cookie_header_from_ytdlp(&json!(5)), None);
}

fn yt_video() -> Value {
    json!({ "format_id": "298", "protocol": "https", "url": "https://rr1.googlevideo.com/v?x=1", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "filesize": 150524867, "http_headers": { "User-Agent": "UA", "Accept": "*/*" }, "downloader_options": { "http_chunk_size": 10485760 }, "cookies": "GV=1; Domain=.googlevideo.com; Path=/" })
}

fn yt_audio() -> Value {
    json!({ "format_id": "140", "protocol": "https", "url": "https://rr1.googlevideo.com/a?x=1", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "filesize": 10271496, "http_headers": { "User-Agent": "UA" } })
}

fn with(base: Value, extra: Value) -> Value {
    let mut out = base.as_object().unwrap().clone();
    out.extend(extra.as_object().unwrap().clone());
    Value::Object(out)
}

#[tokio::test]
async fn ytdlp_requested_formats_become_file_tracks_with_chunking_and_scoped_cookies() {
    let r = from_info(json!({ "requested_formats": [yt_video(), yt_audio()] }))
        .await
        .unwrap();
    assert_eq!(
        r,
        Resolved::Tracks(vec![
            TrackPlan {
                id: "298".into(),
                role: TrackRole::Video,
                ext: "mp4".into(),
                headers: headers(&[("User-Agent", "UA"), ("Accept", "*/*"), ("Cookie", "GV=1")]),
                cookie_host: Some("rr1.googlevideo.com".into()),
                source: TrackSource::File {
                    url: "https://rr1.googlevideo.com/v?x=1".into(),
                    size: Some(150524867),
                    chunk_size: Some(10485760),
                },
            },
            TrackPlan {
                id: "140".into(),
                role: TrackRole::Audio,
                ext: "m4a".into(),
                headers: headers(&[("User-Agent", "UA")]),
                cookie_host: Some("rr1.googlevideo.com".into()),
                source: TrackSource::File {
                    url: "https://rr1.googlevideo.com/a?x=1".into(),
                    size: Some(10271496),
                    chunk_size: None,
                },
            },
        ])
    );
}

#[tokio::test]
async fn ytdlp_reads_a_single_chosen_format_from_the_top_level() {
    let r = from_info(with(yt_audio(), json!({ "title": "Song" })))
        .await
        .unwrap();
    let ids: Vec<String> = tracks(r).into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["140"]);
}

#[tokio::test]
async fn ytdlp_info_follows_js_defaults_for_ids_ext_and_sizes() {
    // String(format_id ?? index), ext || "mp4", positive(): floored, null unless > 0
    let r = from_info(json!({ "requested_formats": [
        { "protocol": "http", "url": "https://h.example/a", "ext": "", "filesize": 12.7, "downloader_options": { "http_chunk_size": 0 } },
        { "format_id": 22, "url": "https://h.example/b", "filesize": -1 },
    ] }))
    .await
    .unwrap();
    let t = tracks(r);
    assert_eq!(
        (t[0].id.as_str(), t[0].role.clone(), t[0].ext.as_str()),
        ("0", TrackRole::Av, "mp4")
    );
    assert_eq!(
        t[0].source,
        TrackSource::File {
            url: "https://h.example/a".into(),
            size: Some(12),
            chunk_size: None
        }
    );
    assert_eq!((t[1].id.as_str(), t[1].ext.as_str()), ("22", "mp4"));
    assert_eq!(
        t[1].source,
        TrackSource::File {
            url: "https://h.example/b".into(),
            size: None,
            chunk_size: None
        }
    );
}

#[tokio::test]
async fn ytdlp_m3u8_is_downloaded_by_turbodl_other_protocols_and_live_go_to_ytdlp() {
    let server = TestServer::start().await;
    serve(&server, "/f/index.m3u8", MEDIA);
    let hls = json!({ "format_id": "hls-720", "protocol": "m3u8_native", "url": server.url("/f/index.m3u8"), "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a" });
    let t = tracks(
        from_info(json!({ "requested_formats": [hls] }))
            .await
            .unwrap(),
    );
    assert_eq!(
        (t[0].id.as_str(), t[0].role.clone(), t[0].ext.as_str()),
        ("hls-720", TrackRole::Av, "ts")
    );
    assert!(matches!(t[0].source, TrackSource::Fragments(_)));
    assert_eq!(t[0].cookie_host.as_deref(), Some("127.0.0.1"));

    let dash_segments = with(yt_video(), json!({ "protocol": "http_dash_segments" }));
    assert_eq!(
        from_info(json!({ "requested_formats": [dash_segments] }))
            .await
            .unwrap(),
        Resolved::Fallback
    );
    assert_eq!(
        from_info(with(yt_video(), json!({ "is_live": true })))
            .await
            .unwrap(),
        Resolved::Fallback
    );
    // a live m3u8 format and a format without an address also go to yt-dlp
    serve(&server, "/f/live.m3u8", LIVE);
    let live = json!({ "protocol": "m3u8", "url": server.url("/f/live.m3u8") });
    assert_eq!(
        from_info(json!({ "requested_formats": [live] }))
            .await
            .unwrap(),
        Resolved::Fallback
    );
    assert_eq!(
        from_info(json!({ "requested_formats": [{ "format_id": "x" }] }))
            .await
            .unwrap(),
        Resolved::Fallback
    );
    server.close().await;
}

#[tokio::test]
async fn ytdlp_refuses_drm() {
    let err = from_info(with(yt_video(), json!({ "has_drm": true })))
        .await
        .unwrap_err();
    assert_eq!(message(err), DRM_MESSAGE);
    assert_eq!(
        DRM_MESSAGE,
        "This video is DRM-protected and cannot be downloaded."
    );
    // JS truthiness: yt-dlp may write "maybe" or 1, and `_has_drm` on a requested format
    for drm in [
        json!({ "has_drm": "maybe" }),
        json!({ "_has_drm": 1 }),
        json!({ "requested_formats": [with(yt_audio(), json!({ "_has_drm": true }))] }),
    ] {
        let err = from_info(with(yt_video(), drm)).await.unwrap_err();
        assert_eq!(message(err), DRM_MESSAGE);
    }
    // falsy values are not DRM
    let r = from_info(with(
        yt_video(),
        json!({ "has_drm": false, "_has_drm": 0, "is_live": "" }),
    ))
    .await
    .unwrap();
    assert!(matches!(r, Resolved::Tracks(_)));
}

#[tokio::test]
async fn ytdlp_refuses_a_drm_m3u8_format() {
    let server = TestServer::start().await;
    serve(&server, "/d/index.m3u8", DRM_MEDIA);
    let hls = json!({ "protocol": "m3u8_native", "url": server.url("/d/index.m3u8") });
    let err = from_info(json!({ "requested_formats": [hls] }))
        .await
        .unwrap_err();
    assert_eq!(message(err), DRM_MESSAGE);
    server.close().await;
}

#[tokio::test]
async fn hls_picks_the_chosen_variant_and_its_separate_audio() {
    let server = TestServer::start().await;
    serve_hls(&server);
    let r = resolve_hls(
        &HttpClient::new(),
        &server.url("/h/master.m3u8"),
        Some("640x360@900000"),
        &headers(&[("Cookie", "s=1")]),
        &none(),
    )
    .await
    .unwrap();
    let t = tracks(r);
    let summary: Vec<(&str, TrackRole, &str)> = t
        .iter()
        .map(|t| (t.id.as_str(), t.role.clone(), t.ext.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("v:640x360@900000", TrackRole::Video, "ts"),
            ("a:aud:Main", TrackRole::Audio, "ts"),
        ]
    );
    assert_eq!(t[0].cookie_host.as_deref(), Some("127.0.0.1"));
    assert_eq!(t[0].headers, headers(&[("Cookie", "s=1")]));
    let TrackSource::Fragments(plan) = &t[0].source else {
        panic!("expected fragments")
    };
    assert_eq!(plan.fragments[0].url, server.url("/h/v360/s0.ts"));
    server.close().await;
}

#[tokio::test]
async fn hls_takes_the_best_variant_without_a_key_and_only_audio_for_audio_only() {
    let server = TestServer::start().await;
    serve_hls(&server);
    let client = HttpClient::new();
    let url = server.url("/h/master.m3u8");
    let best = resolve_hls(&client, &url, None, &Headers::new(), &none())
        .await
        .unwrap();
    assert_eq!(tracks(best)[0].id, "v:1280x720@2500000");
    // an empty key is falsy in TS: the best variant too
    let empty = resolve_hls(&client, &url, Some(""), &Headers::new(), &none())
        .await
        .unwrap();
    assert_eq!(tracks(empty)[0].id, "v:1280x720@2500000");
    let audio = resolve_hls(&client, &url, Some("audio"), &Headers::new(), &none())
        .await
        .unwrap();
    assert_eq!(
        ids_roles(audio),
        [("a:aud:Main".to_string(), TrackRole::Audio)]
    );
    server.close().await;
}

#[tokio::test]
async fn hls_audio_only_without_separate_audio_takes_the_lowest_variant() {
    let server = TestServer::start().await;
    serve(
        &server,
        "/n/master.m3u8",
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360\nlo.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\nhi.m3u8\n",
    );
    serve(&server, "/n/lo.m3u8", MEDIA);
    let r = resolve_hls(
        &HttpClient::new(),
        &server.url("/n/master.m3u8"),
        Some("audio"),
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(
        ids_roles(r),
        [("v:640x360@900000".to_string(), TrackRole::Av)]
    );
    server.close().await;
}

#[tokio::test]
async fn hls_plain_media_playlist_is_one_track_and_live_goes_to_ytdlp() {
    let server = TestServer::start().await;
    serve(&server, "/m/index.m3u8", MEDIA);
    serve(&server, "/m/live.m3u8", LIVE);
    let client = HttpClient::new();
    let r = resolve_hls(
        &client,
        &server.url("/m/index.m3u8"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(ids_roles(r), [("media".to_string(), TrackRole::Av)]);
    let live = resolve_hls(
        &client,
        &server.url("/m/live.m3u8"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(live, Resolved::Fallback);
    server.close().await;
}

#[tokio::test]
async fn hls_says_when_the_quality_is_gone_and_refuses_drm() {
    let server = TestServer::start().await;
    serve_hls(&server);
    let client = HttpClient::new();
    let err = resolve_hls(
        &client,
        &server.url("/h/master.m3u8"),
        Some("1920x1080@5000000"),
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(message(err), "The selected quality is no longer available.");
    serve(&server, "/d/index.m3u8", DRM_MEDIA);
    let err = resolve_hls(
        &client,
        &server.url("/d/index.m3u8"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        message(err),
        "This stream is DRM-protected and cannot be downloaded."
    );
    assert_eq!(
        STREAM_DRM_MESSAGE,
        "This stream is DRM-protected and cannot be downloaded."
    );
    // a DRM variant playlist behind a master is refused too
    serve(&server, "/h/v720/index.m3u8", DRM_MEDIA);
    let err = resolve_hls(
        &client,
        &server.url("/h/master.m3u8"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(message(err), STREAM_DRM_MESSAGE);
    server.close().await;
}

#[tokio::test]
async fn hls_master_pointing_at_a_master_is_unsupported() {
    let server = TestServer::start().await;
    serve_hls(&server);
    serve(&server, "/h/v720/index.m3u8", MASTER);
    let err = resolve_hls(
        &HttpClient::new(),
        &server.url("/h/master.m3u8"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        message(err),
        "TurboDL cannot download this stream format itself; it is downloaded with yt-dlp."
    );
    server.close().await;
}

#[tokio::test]
async fn hls_relative_addresses_resolve_against_the_final_url_after_a_redirect() {
    let server = TestServer::start().await;
    serve(&server, "/real/index.m3u8", MEDIA);
    server.set_file(
        "/moved.m3u8",
        FileSpec {
            redirect_to: Some("/real/index.m3u8".into()),
            ..FileSpec::new(Vec::new())
        },
    );
    let loaded = fetch_text(
        &HttpClient::new(),
        &server.url("/moved.m3u8"),
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(loaded.url, server.url("/real/index.m3u8"));
    assert_eq!(loaded.text, MEDIA);
    let r = resolve_hls(
        &HttpClient::new(),
        &server.url("/moved.m3u8"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap();
    let TrackSource::Fragments(plan) = &tracks(r)[0].source else {
        panic!("expected fragments")
    };
    assert_eq!(plan.fragments[0].url, server.url("/real/s0.ts"));
    server.close().await;
}

#[tokio::test]
async fn fetch_text_refuses_a_huge_playlist_and_stops_on_cancel() {
    let server = TestServer::start().await;
    server.set_file("/big.m3u8", FileSpec::new(vec![b'#'; 20 * 1024 * 1024 + 1]));
    let client = HttpClient::new();
    let err = fetch_text(&client, &server.url("/big.m3u8"), &Headers::new(), &none())
        .await
        .unwrap_err();
    assert_eq!(message(err), "The playlist is too large.");
    serve(&server, "/ok.m3u8", MEDIA);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let err = fetch_text(
        &client,
        &server.url("/ok.m3u8"),
        &Headers::new(),
        &cancelled,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, EngineError::Aborted));
    server.close().await;
}

#[tokio::test]
async fn dash_joins_the_chosen_video_with_the_best_audio_or_audio_alone() {
    let server = TestServer::start().await;
    serve(&server, "/x.mpd", MPD);
    let client = HttpClient::new();
    let url = server.url("/x.mpd");
    let r = resolve_dash(&client, &url, Some("v2"), None, &Headers::new(), &none())
        .await
        .unwrap();
    let t = tracks(r);
    let summary: Vec<(&str, TrackRole, &str)> = t
        .iter()
        .map(|t| (t.id.as_str(), t.role.clone(), t.ext.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("v2", TrackRole::Video, "mp4"),
            ("a1", TrackRole::Audio, "m4a"),
        ]
    );
    let audio = resolve_dash(&client, &url, None, None, &Headers::new(), &none())
        .await
        .unwrap();
    let ids: Vec<String> = tracks(audio).into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["a1"]);
    let err = resolve_dash(&client, &url, Some("v9"), None, &Headers::new(), &none())
        .await
        .unwrap_err();
    assert_eq!(message(err), "The selected quality is no longer available.");
    let err = resolve_dash(
        &client,
        &url,
        Some("v1"),
        Some("a9"),
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(message(err), "The selected quality is no longer available.");
    server.close().await;
}

#[tokio::test]
async fn dash_file_tracks_scope_the_cookie_and_fragment_tracks_carry_the_cookie_host() {
    let server = TestServer::start().await;
    let mpd = r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
      <AdaptationSet mimeType="video/webm"><Representation id="v" bandwidth="1000" height="360"><BaseURL>https://cdn.example/v.webm</BaseURL></Representation></AdaptationSet>
      <AdaptationSet mimeType="audio/mp4"><SegmentTemplate duration="2" media="$Number$.m4s"/><Representation id="a" bandwidth="128000" codecs="mp4a.40.2"/></AdaptationSet>
    </Period></MPD>"#;
    serve(&server, "/c.mpd", mpd);
    let r = resolve_dash(
        &HttpClient::new(),
        &server.url("/c.mpd"),
        Some("v"),
        None,
        &headers(&[("Cookie", "s=1"), ("Referer", "https://site.example/")]),
        &none(),
    )
    .await
    .unwrap();
    let t = tracks(r);
    assert_eq!(t[0].ext, "webm");
    assert_eq!(t[0].cookie_host, None);
    assert_eq!(
        t[0].headers,
        headers(&[("Referer", "https://site.example/")])
    );
    assert_eq!(
        t[0].source,
        TrackSource::File {
            url: "https://cdn.example/v.webm".into(),
            size: None,
            chunk_size: None
        }
    );
    assert_eq!(t[1].cookie_host.as_deref(), Some("127.0.0.1"));
    assert_eq!(
        t[1].headers,
        headers(&[("Cookie", "s=1"), ("Referer", "https://site.example/")])
    );
    server.close().await;
}

#[tokio::test]
async fn dash_leaves_live_and_multi_period_manifests_to_ytdlp_and_refuses_drm() {
    let server = TestServer::start().await;
    serve(
        &server,
        "/live.mpd",
        r#"<MPD type="dynamic"><Period/></MPD>"#,
    );
    serve(
        &server,
        "/multi.mpd",
        r#"<MPD type="static"><Period/><Period/></MPD>"#,
    );
    serve(
        &server,
        "/p.mpd",
        r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period><AdaptationSet mimeType="video/mp4"><ContentProtection schemeIdUri="x"/><Representation id="v" bandwidth="1" height="360"/></AdaptationSet></Period></MPD>"#,
    );
    let client = HttpClient::new();
    for path in ["/live.mpd", "/multi.mpd"] {
        let r = resolve_dash(
            &client,
            &server.url(path),
            None,
            None,
            &Headers::new(),
            &none(),
        )
        .await
        .unwrap();
        assert_eq!(r, Resolved::Fallback);
    }
    let err = resolve_dash(
        &client,
        &server.url("/p.mpd"),
        Some("v"),
        None,
        &Headers::new(),
        &none(),
    )
    .await
    .unwrap_err();
    assert_eq!(message(err), STREAM_DRM_MESSAGE);
    server.close().await;
}

#[tokio::test]
async fn stream_options_list_qualities_and_explain_live_and_drm_streams() {
    let server = TestServer::start().await;
    serve_hls(&server);
    let client = HttpClient::new();
    let labels: Vec<String> = stream_options(
        &client,
        StreamKind::Hls,
        &server.url("/h/master.m3u8"),
        &Headers::new(),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|o| o.label)
    .collect();
    assert_eq!(
        labels,
        ["720p · 2.5 Mbps", "360p · 0.9 Mbps", "Audio only (MP3)"]
    );
    serve(&server, "/m/index.m3u8", MEDIA);
    let ids: Vec<String> = stream_options(
        &client,
        StreamKind::Hls,
        &server.url("/m/index.m3u8"),
        &Headers::new(),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|o| o.id)
    .collect();
    assert_eq!(ids, ["media", "audio"]);
    serve(&server, "/m/live.m3u8", LIVE);
    let err = stream_options(
        &client,
        StreamKind::Hls,
        &server.url("/m/live.m3u8"),
        &Headers::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        message(err),
        "This is a live stream; TurboDL records it with yt-dlp."
    );
    serve(&server, "/d/index.m3u8", DRM_MEDIA);
    let err = stream_options(
        &client,
        StreamKind::Hls,
        &server.url("/d/index.m3u8"),
        &Headers::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(message(err), STREAM_DRM_MESSAGE);
    serve(
        &server,
        "/p.mpd",
        r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period><AdaptationSet mimeType="video/mp4"><ContentProtection schemeIdUri="x"/><Representation id="v" bandwidth="1" height="360"/></AdaptationSet></Period></MPD>"#,
    );
    let err = stream_options(
        &client,
        StreamKind::Dash,
        &server.url("/p.mpd"),
        &Headers::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(message(err), STREAM_DRM_MESSAGE);
    let err = stream_options(
        &client,
        StreamKind::Hls,
        &server.url("/nope.m3u8"),
        &Headers::new(),
    )
    .await
    .unwrap_err();
    assert!(message(err).contains("404"));
    server.close().await;
}

#[tokio::test]
async fn stream_options_explain_dash_live_multi_period_and_empty_manifests() {
    let server = TestServer::start().await;
    serve(
        &server,
        "/live.mpd",
        r#"<MPD type="dynamic"><Period/></MPD>"#,
    );
    serve(
        &server,
        "/multi.mpd",
        r#"<MPD type="static"><Period/><Period/></MPD>"#,
    );
    serve(
        &server,
        "/empty.mpd",
        r#"<MPD type="static"><Period/></MPD>"#,
    );
    serve(&server, "/x.mpd", MPD);
    let client = HttpClient::new();
    let ask = |path: &str| {
        let url = server.url(path);
        let client = client.clone();
        async move { stream_options(&client, StreamKind::Dash, &url, &Headers::new()).await }
    };
    assert_eq!(
        message(ask("/live.mpd").await.unwrap_err()),
        "This is a live stream; TurboDL records it with yt-dlp."
    );
    assert_eq!(
        message(ask("/multi.mpd").await.unwrap_err()),
        "TurboDL cannot download this stream format itself; it is downloaded with yt-dlp."
    );
    assert_eq!(
        message(ask("/empty.mpd").await.unwrap_err()),
        "No downloadable video or audio was found in this stream."
    );
    assert!(!ask("/x.mpd").await.unwrap().is_empty());
    server.close().await;
}

/// A stream record with this origin and a Cookie header.
fn origin_record(origin: Value) -> DownloadRecord {
    serde_json::from_value(json!({
        "id": "s1", "kind": "stream", "url": "https://site.example/w", "filename": "Clip.mp4", "dir": "unused",
        "category": "video", "size": null, "received": 0, "status": "queued",
        "headers": { "Cookie": "s=1" }, "resumable": true, "segments": [],
        "viaScheduler": false, "createdAt": 0,
        "stream": { "origin": origin, "output": "mp4", "tracks": [] }
    }))
    .unwrap()
}

/// A resolver whose yt-dlp must never be needed.
fn resolver_without_tools() -> turbodl_core::media::resolve::Resolver {
    create_resolver(ResolverDeps {
        client: HttpClient::new(),
        tools: Arc::new(|| panic!("an HLS, DASH or unknown origin never asks for yt-dlp")),
        command: None,
    })
}

#[tokio::test]
async fn create_resolver_reads_an_hls_origin_with_the_records_headers() {
    let server = TestServer::start().await;
    serve_hls(&server);
    let resolve = resolver_without_tools();
    let record = origin_record(
        json!({ "type": "hls", "url": server.url("/h/master.m3u8"), "variant": "640x360@900000" }),
    );
    let t = tracks(resolve(&record, none()).await.unwrap());
    let ids: Vec<&str> = t.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["v:640x360@900000", "a:aud:Main"]);
    assert_eq!(t[0].headers, headers(&[("Cookie", "s=1")]));
    server.close().await;
}

#[tokio::test]
async fn create_resolver_passes_a_dash_origins_video_and_audio_ids_in_their_places() {
    let server = TestServer::start().await;
    serve(&server, "/x.mpd", MPD);
    let resolve = resolver_without_tools();
    let record = origin_record(
        json!({ "type": "dash", "url": server.url("/x.mpd"), "video": "v1", "audio": "a1" }),
    );
    // swapped ids would ask for a video "a1" and fail with "no longer available"
    let summary: Vec<(String, TrackRole)> = ids_roles(resolve(&record, none()).await.unwrap());
    assert_eq!(
        summary,
        [
            ("v1".to_string(), TrackRole::Video),
            ("a1".to_string(), TrackRole::Audio)
        ]
    );
    let audio_only = origin_record(
        json!({ "type": "dash", "url": server.url("/x.mpd"), "video": null, "audio": "a1" }),
    );
    let summary = ids_roles(resolve(&audio_only, none()).await.unwrap());
    assert_eq!(summary, [("a1".to_string(), TrackRole::Audio)]);
    server.close().await;
}

#[tokio::test]
async fn create_resolver_refuses_an_origin_it_does_not_know() {
    let resolve = resolver_without_tools();
    let record = origin_record(json!({ "type": "smil", "url": "https://site.example/x.smil" }));
    let err = resolve(&record, none()).await.unwrap_err();
    assert_eq!(message(err), "Stream information is missing.");
}
