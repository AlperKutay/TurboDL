//! The "Download video" window's state without a window (`MediaWindow.tsx`): what is chosen when
//! it opens and when qualities come, which probes run, the texts and the buttons.

use std::collections::BTreeMap;
use std::path::PathBuf;

use turbodl_app::ui::media_window::{MediaForm, Probe, Qualities, short_url, stream_error_text};
use turbodl_core::model::{
    DecisionMode, FormatsResult, MediaChoice, MediaDecision, MediaFormatOption, MediaItem,
    MediaKind, PendingMedia,
};

fn item(url: &str, kind: MediaKind, size: Option<u64>) -> MediaItem {
    MediaItem {
        url: url.into(),
        kind,
        content_type: None,
        size,
        cookies: None,
    }
}

fn pending(title: &str, items: Vec<MediaItem>) -> PendingMedia {
    PendingMedia {
        pending_id: "m1".into(),
        page_url: "https://video.example/watch?v=1".into(),
        title: title.into(),
        items,
        headers: BTreeMap::new(),
        default_dir: "C:/dl/Video".into(),
        cookie_jar: Vec::new(),
        use_login: false,
    }
}

fn option(id: &str) -> MediaFormatOption {
    MediaFormatOption {
        id: id.into(),
        label: format!("{id} label"),
        format_selector: id.into(),
        audio_only: false,
        height: None,
    }
}

fn ok(title: &str, ids: &[&str], used_login: bool) -> FormatsResult {
    FormatsResult::Ok {
        title: title.into(),
        options: ids.iter().map(|id| option(id)).collect(),
        used_login,
    }
}

fn err(error: &str) -> FormatsResult {
    FormatsResult::Err {
        error: error.into(),
    }
}

fn hls() -> MediaItem {
    item("https://cdn.example/master.m3u8", MediaKind::Hls, None)
}

fn file() -> MediaItem {
    item(
        "https://cdn.example/clip.mp4",
        MediaKind::File,
        Some(3 * 1024 * 1024),
    )
}

#[test]
fn a_page_without_media_asks_for_its_qualities_at_once() {
    let mut form = MediaForm::new(pending("Clip", Vec::new()));
    assert_eq!(form.take_probes(), [Probe::Formats]);
    assert_eq!(form.take_probes(), [], "once");
    assert_eq!(form.formats(), Some(&Qualities::Loading));
    assert_eq!(form.choice(), None);
    assert!(!form.can_submit(), "nothing to download yet");
    assert!(form.can_cancel());
    assert_eq!(form.dir, "C:/dl/Video");

    form.formats_answer(ok("Real title", &["h1080", "h720", "audio"], true));
    assert_eq!(
        form.choice(),
        Some(&MediaChoice::Format {
            option: option("h1080")
        }),
        "the best quality"
    );
    assert!(form.is_format_chosen("h1080"));
    assert!(form.can_submit());
    assert_eq!(form.title(), "Real title");
    assert!(matches!(
        form.formats(),
        Some(Qualities::Done {
            used_login: true,
            ..
        })
    ));
    form.pick_format(option("audio"));
    assert!(form.is_format_chosen("audio"));
    assert!(!form.is_format_chosen("h1080"));
}

#[test]
fn failed_page_qualities_show_the_error_and_can_be_tried_again() {
    let mut form = MediaForm::new(pending("", Vec::new()));
    form.take_probes();
    form.formats_answer(err(
        "[generic] Unsupported URL: https://video.example/watch?v=1",
    ));
    assert_eq!(
        form.formats(),
        Some(&Qualities::Error(
            "[generic] Unsupported URL: https://video.example/watch?v=1".into()
        ))
    );
    assert_eq!(form.choice(), None);
    assert_eq!(form.title(), "Download video", "no title at all");
    form.load_formats();
    assert_eq!(form.formats(), Some(&Qualities::Loading));
    assert_eq!(form.take_probes(), [Probe::Formats]);
    // no options: nothing to choose
    form.formats_answer(ok("T", &[], false));
    assert_eq!(form.choice(), None);
    assert!(!form.can_submit());
}

#[test]
fn the_first_item_is_chosen_and_a_stream_reads_its_qualities() {
    let mut form = MediaForm::new(pending("Page", vec![hls(), file()]));
    assert_eq!(form.take_probes(), [Probe::Stream(0)]);
    assert_eq!(
        form.formats(),
        None,
        "the page's qualities wait for a click"
    );
    assert_eq!(form.stream(0), Some(&Qualities::Loading));
    assert_eq!(
        form.choice(),
        Some(&MediaChoice::Item {
            index: 0,
            option: None
        })
    );
    assert!(
        form.can_submit(),
        "a stream without a quality goes to yt-dlp"
    );
    assert_eq!(form.title(), "Page");

    form.stream_answer(0, ok("Page", &["v1", "v2"], false));
    assert!(form.is_quality_chosen(0, "v1"), "its best quality");
    form.pick_quality(0, option("v2"));
    assert!(form.is_quality_chosen(0, "v2"));
    assert!(form.is_item_chosen(0));

    // the page's qualities come later: the item stays chosen
    form.load_formats();
    form.formats_answer(ok("Yt title", &["h720"], false));
    assert!(form.is_quality_chosen(0, "v2"));
    assert_eq!(form.title(), "Yt title");
}

#[test]
fn a_file_item_reads_nothing_and_shows_its_size_and_short_address() {
    let mut form = MediaForm::new(pending("Page", vec![file(), hls()]));
    assert_eq!(form.take_probes(), []);
    assert!(form.is_item_chosen(0));
    assert_eq!(
        form.item_texts(0),
        (
            "Video file (mp4)".to_string(),
            "3.0 MB".to_string(),
            "cdn.example/clip.mp4".to_string()
        )
    );
    assert_eq!(
        form.item_texts(1),
        (
            "HLS stream".to_string(),
            String::new(),
            "cdn.example/master.m3u8".to_string()
        )
    );
    // choosing the stream reads its qualities, once
    form.pick_item(1);
    assert_eq!(form.take_probes(), [Probe::Stream(1)]);
    form.pick_item(0);
    form.pick_item(1);
    assert_eq!(form.take_probes(), [], "already being read");
    assert_eq!(
        form.choice(),
        Some(&MediaChoice::Item {
            index: 1,
            option: None
        })
    );
}

#[test]
fn a_streams_qualities_are_preselected_only_if_it_is_still_chosen_without_one() {
    let mut form = MediaForm::new(pending("Page", vec![hls(), file()]));
    form.pick_item(1);
    form.stream_answer(0, ok("Page", &["v1"], false));
    assert!(form.is_item_chosen(1), "the user moved on");
    // coming back takes the best quality read before
    form.pick_item(0);
    assert!(form.is_quality_chosen(0, "v1"));
    assert_eq!(
        form.take_probes(),
        [Probe::Stream(0)],
        "only the first read"
    );
}

#[test]
fn a_stream_without_qualities_says_ytdlp_takes_it() {
    let mut form = MediaForm::new(pending("Page", vec![hls()]));
    form.stream_answer(0, err("Server answered 404."));
    assert_eq!(
        form.stream(0),
        Some(&Qualities::Error("Server answered 404.".into()))
    );
    assert_eq!(
        stream_error_text("Server answered 404."),
        "Server answered 404. If this item stays selected, it is downloaded with yt-dlp."
    );
    assert_eq!(
        form.choice(),
        Some(&MediaChoice::Item {
            index: 0,
            option: None
        })
    );
    // an error is not read again
    form.pick_item(0);
    assert_eq!(
        form.take_probes(),
        [Probe::Stream(0)],
        "only the opening read"
    );
}

#[test]
fn short_url_is_host_and_a_cut_path() {
    assert_eq!(
        short_url("https://cdn.example:8443/a/b.m3u8?token=1"),
        "cdn.example/a/b.m3u8"
    );
    let long = format!("/{}", "x".repeat(60));
    assert_eq!(
        short_url(&format!("https://h.example{long}")),
        format!("h.example{}…", &long[..45])
    );
    let exact = format!("/{}", "y".repeat(47));
    assert_eq!(
        short_url(&format!("https://h.example{exact}")),
        format!("h.example{exact}")
    );
    assert_eq!(short_url("not a url"), "not a url");
}

#[test]
fn download_sends_the_choice_once_and_keeps_errors() {
    let mut form = MediaForm::new(pending("Page", vec![file()]));
    form.dir = "D:/movies".into();
    assert_eq!(
        form.submit(DecisionMode::Later),
        Some((
            MediaChoice::Item {
                index: 0,
                option: None
            },
            MediaDecision {
                dir: "D:/movies".into(),
                mode: DecisionMode::Later,
            }
        ))
    );
    assert!(form.is_busy());
    assert!(!form.can_submit());
    assert!(!form.can_cancel(), "Cancel waits for the answer");
    assert_eq!(form.submit(DecisionMode::Now), None, "one at a time");

    assert!(!form.finish(Err("This request no longer exists.".into())));
    assert_eq!(
        form.error.as_deref(),
        Some("This request no longer exists.")
    );
    assert!(form.can_submit());
    assert!(form.submit(DecisionMode::Now).is_some());
    assert_eq!(form.error, None, "a new try clears the error");
    assert!(form.finish(Ok(())));
}

#[test]
fn browse_asks_one_folder_at_a_time() {
    let mut form = MediaForm::new(pending("Page", Vec::new()));
    assert_eq!(form.start_pick(), Some("C:/dl/Video".to_string()));
    assert_eq!(form.start_pick(), None);
    form.picked(None);
    assert_eq!(form.dir, "C:/dl/Video");
    assert!(form.start_pick().is_some());
    form.picked(Some(PathBuf::from("E:/clips")));
    assert_eq!(form.dir, PathBuf::from("E:/clips").to_string_lossy());
    assert!(!form.is_picking());
}

/// The window drawn at its size (640×560): a quality never wraps inside its box
/// (`.choices.compact` wraps whole boxes to the next row), and every box stays inside the window.
#[test]
fn qualities_wrap_as_whole_boxes() {
    use eframe::egui::{self, Pos2, RawInput, Rect, Vec2, pos2};
    use turbodl_app::ui::{fonts, icons, media_window, theme};

    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.set_fonts(fonts::bundled());
    icons::install(&ctx);
    ctx.enable_accesskit();
    let labels = [
        "1080p60 · 5.0 Mbps",
        "720p · 2.8 Mbps",
        "480p · 1.2 Mbps",
        "360p · 0.8 Mbps",
        "Audio only (MP3)",
    ];
    let mut form = MediaForm::new(pending("Page", vec![hls()]));
    form.stream_answer(
        0,
        FormatsResult::Ok {
            title: "Page".into(),
            options: labels
                .iter()
                .map(|label| MediaFormatOption {
                    label: label.to_string(),
                    ..option(label)
                })
                .collect(),
            used_login: false,
        },
    );
    let mut output = None;
    for _ in 0..3 {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 560.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            media_window::draw(ui, &mut form);
        });
        out.textures_delta.clear();
        output = Some(out);
    }
    let update = output.unwrap().platform_output.accesskit_update.unwrap();
    let rect_of = |label: &str| {
        let b = update
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .and_then(|(_, n)| n.bounds())
            .unwrap_or_else(|| panic!("no {label}"));
        Rect::from_min_max(
            pos2(b.x0 as f32, b.y0 as f32),
            pos2(b.x1 as f32, b.y1 as f32),
        )
    };
    let height = rect_of(labels[0]).height();
    for label in labels {
        let rect = rect_of(label);
        assert!(
            (rect.height() - height).abs() < 0.5,
            "{label} is {} high, the first {height}",
            rect.height()
        );
        assert!(rect.max.x <= 620.5, "{label} ends at {}", rect.max.x);
    }
}
