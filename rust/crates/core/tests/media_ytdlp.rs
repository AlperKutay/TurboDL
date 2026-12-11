//! yt-dlp arguments and output parsing (TS `src/main/media/ytdlp.test.ts`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;
use turbodl_core::media::ytdlp::{
    YtdlpArgsInput, YtdlpProgress, build_download_args, build_info_args, format_options_from_info,
    height_selector, last_error_line, login_hint, needs_login, parse_file_line,
    parse_progress_line,
};

fn base() -> YtdlpArgsInput {
    YtdlpArgsInput {
        url: "https://www.youtube.com/watch?v=abc".into(),
        output_dir: PathBuf::from("/dl/Video"),
        format_selector: height_selector(720),
        audio_only: false,
        headers: BTreeMap::new(),
        ffmpeg_path: Some(PathBuf::from("/tools/ffmpeg")),
        deno_path: Some(PathBuf::from("/tools/deno")),
        connections: 8,
        cookie_file: None,
    }
}

fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let i = args.iter().position(|a| a == flag).unwrap();
    &args[i + 1]
}

fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn builds_a_video_download_command() {
    let input = base();
    let args = build_download_args(&input);
    assert_eq!(
        args[args.len() - 2..],
        ["--".to_string(), input.url.clone()]
    );
    assert!(args.contains(&"--newline".to_string()));
    assert!(args.contains(&"--no-playlist".to_string()));
    assert_eq!(after(&args, "-N"), "8");
    assert_eq!(after(&args, "-f"), height_selector(720));
    assert_eq!(
        after(&args, "-o"),
        Path::new("/dl/Video")
            .join("%(title).150B.%(ext)s")
            .to_string_lossy()
    );
    assert_eq!(after(&args, "--merge-output-format"), "mp4");
    assert_eq!(after(&args, "--ffmpeg-location"), "/tools/ffmpeg");
    assert_eq!(after(&args, "--js-runtimes"), "deno:/tools/deno");
    assert!(after(&args, "--progress-template").starts_with("download:TDLPROG "));
    assert_eq!(after(&args, "--print"), "after_move:TDLFILE %(filepath)s");
}

#[test]
fn extracts_mp3_for_audio_only_and_passes_headers_but_never_the_cookie_header() {
    let input = YtdlpArgsInput {
        audio_only: true,
        format_selector: "ba/b".into(),
        headers: headers(&[("Referer", "https://a/"), ("Cookie", "x=1")]),
        deno_path: None,
        ffmpeg_path: None,
        ..base()
    };
    let args = build_download_args(&input);
    let at = args.iter().position(|a| a == "-x").unwrap();
    assert_eq!(args[at..at + 3], ["-x", "--audio-format", "mp3"]);
    assert!(!args.contains(&"--merge-output-format".to_string()));
    assert!(!args.contains(&"--js-runtimes".to_string()));
    assert!(!args.contains(&"--ffmpeg-location".to_string()));
    let values: Vec<&String> = args
        .iter()
        .enumerate()
        .filter(|(i, _)| *i > 0 && args[i - 1] == "--add-headers")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(values, ["Referer:https://a/"]);
}

#[test]
fn passes_browser_cookies_as_a_cookie_file() {
    let input = YtdlpArgsInput {
        cookie_file: Some(PathBuf::from("/tmp/turbodl-ck-1/cookies.txt")),
        ..base()
    };
    let args = build_download_args(&input);
    assert_eq!(after(&args, "--cookies"), "/tmp/turbodl-ck-1/cookies.txt");
    let cookies_at = args.iter().position(|a| a == "--cookies").unwrap();
    let sep_at = args.iter().position(|a| a == "--").unwrap();
    assert!(cookies_at < sep_at);
    assert!(!build_download_args(&base()).contains(&"--cookies".to_string()));
}

#[test]
fn clamps_the_connection_count() {
    let big = YtdlpArgsInput {
        connections: 64,
        ..base()
    };
    assert_eq!(after(&build_download_args(&big), "-N"), "16");
    let zero = YtdlpArgsInput {
        connections: 0,
        ..base()
    };
    assert_eq!(after(&build_download_args(&zero), "-N"), "1");
}

#[test]
fn info_args_ask_for_json_without_downloading() {
    assert_eq!(
        build_info_args(
            "https://v.example/1",
            Some(Path::new("/tools/deno")),
            &headers(&[("Referer", "https://v.example/")]),
            None,
            None
        ),
        [
            "-J",
            "--no-playlist",
            "--no-warnings",
            "--js-runtimes",
            "deno:/tools/deno",
            "--add-headers",
            "Referer:https://v.example/",
            "--",
            "https://v.example/1",
        ]
    );
}

#[test]
fn info_args_add_the_cookie_file_and_leave_the_cookie_header_out() {
    assert_eq!(
        build_info_args(
            "https://v.example/1",
            None,
            &headers(&[("Cookie", "a=1")]),
            Some(Path::new("/tmp/c.txt")),
            None
        ),
        [
            "-J",
            "--no-playlist",
            "--no-warnings",
            "--cookies",
            "/tmp/c.txt",
            "--",
            "https://v.example/1"
        ]
    );
}

#[test]
fn info_args_ask_for_the_chosen_formats_when_a_selector_is_given() {
    let args = build_info_args(
        "https://v.example/w",
        None,
        &BTreeMap::new(),
        None,
        Some("bv*+ba/b"),
    );
    assert_eq!(
        args[..5],
        ["-J", "--no-playlist", "--no-warnings", "-f", "bv*+ba/b"]
    );
    assert!(
        !build_info_args("https://v.example/w", None, &BTreeMap::new(), None, None)
            .contains(&"-f".to_string())
    );
}

#[test]
fn parses_progress_lines() {
    assert_eq!(
        parse_progress_line("TDLPROG 1024 2048 NA 512.5 2"),
        Some(YtdlpProgress {
            downloaded: 1024.0,
            total: Some(2048.0),
            speed: Some(512.5),
            eta: Some(2.0)
        })
    );
    assert_eq!(
        parse_progress_line("TDLPROG 1024 NA 4096.0 NA NA"),
        Some(YtdlpProgress {
            downloaded: 1024.0,
            total: Some(4096.0),
            speed: None,
            eta: None
        })
    );
    assert_eq!(parse_progress_line("[download] Destination: x.mp4"), None);
    assert_eq!(parse_progress_line("TDLPROG NA NA NA NA NA"), None);
}

#[test]
fn parses_the_final_file_line_keeping_spaces() {
    assert_eq!(
        parse_file_line("TDLFILE C:\\dl\\Vidéo Zoë.mp4").as_deref(),
        Some("C:\\dl\\Vidéo Zoë.mp4")
    );
    assert_eq!(
        parse_file_line("TDLFILE /dl/a b.mp4\r\n").as_deref(),
        Some("/dl/a b.mp4")
    );
    assert_eq!(parse_file_line("something else"), None);
}

#[test]
fn extracts_the_last_error_line() {
    assert_eq!(
        last_error_line("WARNING: x\nERROR: [youtube] abc: Video unavailable\n"),
        "[youtube] abc: Video unavailable"
    );
    assert_eq!(last_error_line("just text\n"), "just text");
    assert_eq!(last_error_line(""), "yt-dlp failed.");
}

#[test]
fn format_options_offer_each_video_height_desc_and_audio() {
    let info = json!({
        "title": "Clip",
        "formats": [
            { "height": 360, "vcodec": "avc1", "acodec": "none" },
            { "height": 1080, "vcodec": "avc1", "acodec": "none" },
            { "height": 720, "vcodec": "vp9", "acodec": "none" },
            { "height": 720, "vcodec": "avc1", "acodec": "none" },
            { "vcodec": "none", "acodec": "mp4a" },
            { "height": 2160, "vcodec": "vp9", "acodec": "none" },
        ]
    });
    let (title, options) = format_options_from_info(&info);
    assert_eq!(title, "Clip");
    let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        ["2160p (4K)", "1080p", "720p", "360p", "Audio only (MP3)"]
    );
    let o = &options[1];
    assert_eq!(o.id, "h1080");
    assert_eq!(o.label, "1080p");
    assert_eq!(o.format_selector, height_selector(1080));
    assert!(!o.audio_only);
    assert_eq!(o.height, Some(1080));
    let last = options.last().unwrap();
    assert_eq!(last.id, "audio");
    assert_eq!(last.format_selector, "ba/b");
    assert!(last.audio_only);
}

#[test]
fn format_options_fall_back_to_best_quality_when_heights_are_unknown() {
    let (title, options) =
        format_options_from_info(&json!({ "formats": [{ "vcodec": "unknown" }] }));
    assert_eq!(title, "video");
    let ids: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["best", "audio"]);
    assert_eq!(options[0].label, "Best quality");
    assert_eq!(options[0].format_selector, "bv*+ba/b");
}

#[test]
fn format_options_survive_odd_input() {
    for info in [
        json!(null),
        json!("x"),
        json!({ "title": "  ", "formats": 3 }),
    ] {
        let (title, options) = format_options_from_info(&info);
        assert_eq!(title, "video");
        assert_eq!(options.len(), 2);
    }
}

#[test]
fn recognises_yt_dlps_sign_in_errors() {
    assert!(needs_login(
        "[youtube] abc: Sign in to confirm your age. This video may be inappropriate for some users. Use --cookies-from-browser or --cookies for the authentication."
    ));
    assert!(needs_login(
        "[youtube] abc: Sign in to confirm you’re not a bot. Use --cookies-from-browser or --cookies for the authentication."
    ));
    assert!(needs_login(
        "[youtube] abc: Private video. Sign in if you've been granted access to this video"
    ));
    assert!(!needs_login(
        "[generic] Unsupported URL: https://x.example/"
    ));
    assert!(!needs_login("HTTP Error 404: Not Found"));
}

#[test]
fn explains_what_to_do_depending_on_whether_the_browser_session_was_tried() {
    assert!(
        login_hint("Sign in to confirm your age", false)
            .contains("in your browser while signed in")
    );
    let tried = login_hint("Sign in to confirm your age", true);
    assert!(tried.contains("with your browser session either"));
    assert!(tried.contains("(yt-dlp: Sign in to confirm your age)"));
}
