//! The dialogs' forms without a window: Add URL (`AddUrlModal.tsx` and `MainWindow.tsx`'s
//! `HTTP_LINK`, `clipboardUrl` and paste handler), Delete (`DeleteModal.tsx`), Refresh link
//! (`RefreshUrlModal.tsx`) and the confirmation window (`NewDownloadWindow.tsx`), plus the rule
//! that a pending confirmation (a download or a video page) gets one window however often its
//! id is reported.

use std::collections::BTreeMap;
use std::path::PathBuf;

use turbodl_app::pending::{DownloadDecision, PendingDownload};
use turbodl_app::ui::confirm_window::{ConfirmForm, ConfirmWindows, Contents};
use turbodl_app::ui::media_window;
use turbodl_app::ui::modals::add_url::{self, AddUrlForm, clipboard_url, is_http_link};
use turbodl_app::ui::modals::delete::DeleteForm;
use turbodl_app::ui::modals::refresh_url::RefreshForm;
use turbodl_core::manager::Mode;
use turbodl_core::model::{CaptureSource, Category, DownloadKind, NewDownload, PendingMedia};

#[test]
fn http_link_is_the_ts_rule() {
    // /^https?:\/\/\S+$/i
    for yes in [
        "http://a",
        "https://example.com/a.zip",
        "HTTPS://EXAMPLE.COM/A.ZIP",
        "https://a/b?c=d&e=%20",
    ] {
        assert!(is_http_link(yes), "{yes}");
    }
    for no in [
        "",
        "http://",
        "https://",
        "ftp://a/b",
        "example.com/a.zip",
        "https://a/b c",
        " https://a/b",
        "https://a/b\n",
        "https://a/\tb",
        "see https://a/b",
    ] {
        assert!(!is_http_link(no), "{no:?}");
    }
}

#[test]
fn the_clipboard_prefills_only_a_link() {
    assert_eq!(
        clipboard_url(Some("  https://a/b.zip \n")),
        "https://a/b.zip"
    );
    assert_eq!(clipboard_url(Some("hello world")), "");
    assert_eq!(clipboard_url(Some("https://a/b c")), "");
    assert_eq!(clipboard_url(Some("")), "");
    // nothing readable on the clipboard
    assert_eq!(clipboard_url(None), "");
}

#[test]
fn add_url_submits_once_and_shows_errors_inline() {
    let mut form = AddUrlForm::new(String::new(), false);
    assert!(!form.can_submit(), "empty");
    assert_eq!(form.submit(), None);
    form.url = "   ".into();
    assert!(!form.can_submit(), "blank");
    form.url = "https://a/b.zip".into();
    assert!(form.can_submit());
    assert_eq!(form.submit_label(), "Add");
    assert_eq!(form.auto_submit(), None, "not opened by a paste");

    assert_eq!(form.submit(), Some("https://a/b.zip".to_string()));
    assert!(form.is_busy());
    assert_eq!(form.submit_label(), "Checking…");
    assert!(!form.can_submit(), "busy");
    assert_eq!(form.submit(), None, "one check at a time");

    assert!(!form.finish(Err("Enter a valid http(s) address.".into())));
    assert_eq!(
        form.error.as_deref(),
        Some("Enter a valid http(s) address.")
    );
    assert!(!form.is_busy());
    assert_eq!(form.submit(), Some("https://a/b.zip".to_string()));
    assert_eq!(form.error, None, "a new try clears the error");
    assert!(form.finish(Ok(())), "closes when the link was taken");
}

#[test]
fn a_pasted_link_is_submitted_straight_away_once() {
    let mut form = AddUrlForm::new("https://a/b.zip".into(), true);
    assert_eq!(form.auto_submit(), Some("https://a/b.zip".to_string()));
    assert!(form.is_busy());
    assert_eq!(form.auto_submit(), None);
    // the window stays for errors
    assert!(!form.finish(Err("Server answered 404".into())));
    assert_eq!(form.error.as_deref(), Some("Server answered 404"));

    let mut empty = AddUrlForm::new(String::new(), true);
    assert_eq!(empty.auto_submit(), None);
}

/// `AddUrlModal.tsx`'s help line, with "⌘V" written "Cmd+V" (the fonts have no ⌘).
#[test]
fn add_url_says_a_video_page_opens_the_quality_window() {
    assert_eq!(
        add_url::HELP,
        "If you enter a video page (for example YouTube), the quality window opens. In the main \
         window, Ctrl+V (Cmd+V on Mac) adds the copied link directly."
    );
}

#[test]
fn delete_says_how_many_and_asks_once() {
    let mut form = DeleteForm::new(vec!["a".into(), "b".into()], false);
    assert_eq!(
        form.message(),
        "2 download(s) will be removed from the list."
    );
    assert!(!form.delete_files);
    form.delete_files = true;
    assert_eq!(
        form.confirm(),
        Some((vec!["a".to_string(), "b".to_string()], true))
    );
    assert_eq!(form.confirm(), None, "already deleting");

    let with_files = DeleteForm::new(vec!["a".into()], true);
    assert!(with_files.delete_files, "Delete with file ticks the box");
    assert_eq!(
        with_files.message(),
        "1 download(s) will be removed from the list."
    );
}

#[test]
fn refresh_needs_an_address_and_keeps_errors() {
    let mut form = RefreshForm::new("d1".into());
    assert!(!form.can_submit());
    let mut calls = Vec::new();
    assert!(!form.submit(|id, url| {
        calls.push((id.to_string(), url.to_string()));
        Ok(())
    }));
    assert!(calls.is_empty(), "nothing to send");

    form.url = "https://new/a.zip".into();
    assert!(!form.submit(|_, _| Err("This download's link cannot be changed right now.".into())));
    assert_eq!(
        form.error.as_deref(),
        Some("This download's link cannot be changed right now.")
    );
    assert!(form.submit(|id, url| {
        calls.push((id.to_string(), url.to_string()));
        Ok(())
    }));
    assert_eq!(calls, [("d1".to_string(), "https://new/a.zip".to_string())]);
}

fn pending(id: &str, size: Option<u64>, resumable: bool) -> PendingDownload {
    PendingDownload {
        pending_id: id.to_string(),
        source: CaptureSource::Manual,
        item: NewDownload {
            kind: DownloadKind::Http,
            url: "https://example.com/files/a.zip".into(),
            page_url: None,
            filename: "a.zip".into(),
            dir: "C:/dl/Archives".into(),
            category: Category::Archives,
            size,
            resumable,
            headers: BTreeMap::new(),
            ytdlp: None,
            stream: None,
        },
    }
}

#[test]
fn the_confirmation_form_starts_with_the_proposal() {
    let form = ConfirmForm::new(pending("p1", Some(3 * 1024 * 1024), true));
    assert_eq!(form.pending_id(), "p1");
    assert_eq!(form.filename, "a.zip");
    assert_eq!(form.dir, "C:/dl/Archives");
    assert_eq!(form.url(), "https://example.com/files/a.zip");
    assert_eq!(form.category(), Category::Archives);
    assert_eq!(
        form.facts(),
        [
            ("Size: ", "3.0 MB".to_string()),
            ("Category: ", "Archives".to_string()),
        ]
    );
    assert_eq!(form.resumable_text(), "Can be resumed");

    let unknown = ConfirmForm::new(pending("p2", None, false));
    assert_eq!(unknown.facts()[0], ("Size: ", "Unknown".to_string()));
    assert_eq!(unknown.resumable_text(), "Cannot be resumed");
}

#[test]
fn the_confirmation_sends_a_clean_name_and_refuses_a_blank_one() {
    let mut form = ConfirmForm::new(pending("p1", None, true));
    // TS disables both download buttons while the name is blank: nothing is sent
    form.filename = "   ".into();
    assert!(!form.can_submit());
    assert_eq!(form.decision(Mode::Now), None);

    form.filename = "  my:file?.zip ".into();
    form.dir = "D:/elsewhere".into();
    assert!(form.can_submit());
    assert_eq!(
        form.decision(Mode::Later),
        Some(DownloadDecision {
            filename: "my_file_.zip".into(),
            dir: "D:/elsewhere".into(),
            mode: Mode::Later,
        })
    );
    // an answer of the core is shown under the form; success closes the window
    assert!(!form.finish(Err("This download no longer exists.".into())));
    assert_eq!(
        form.error.as_deref(),
        Some("This download no longer exists.")
    );
    assert!(form.decision(Mode::Now).is_some());
    assert_eq!(form.error, None);
    assert!(form.finish(Ok(())));
}

#[test]
fn browse_asks_one_folder_at_a_time() {
    let mut form = ConfirmForm::new(pending("p1", None, true));
    assert_eq!(form.start_pick(), Some("C:/dl/Archives".to_string()));
    assert!(form.is_picking());
    assert_eq!(form.start_pick(), None, "a picker is open");
    form.picked(None);
    assert_eq!(form.dir, "C:/dl/Archives", "cancelled: unchanged");
    assert!(form.start_pick().is_some());
    form.picked(Some(PathBuf::from("E:/movies")));
    assert_eq!(form.dir, PathBuf::from("E:/movies").to_string_lossy());
    assert!(!form.is_picking());
}

#[test]
fn a_pending_download_gets_one_window() {
    let ctx = eframe::egui::Context::default();
    let mut windows = ConfirmWindows::default();
    // the snapshot, then PendingOpened, then a Resync list the same id
    assert!(windows.open(pending("p1", None, true)));
    assert!(!windows.open(pending("p1", None, true)));
    assert!(windows.open(pending("p2", None, true)));
    assert!(!windows.open(pending("p2", None, true)));
    assert_eq!(windows.ids(), ["p1", "p2"]);

    // closed (confirmed, cancelled or its window shut): dropped at the next prune
    windows.get("p1").unwrap().lock().unwrap().close();
    assert!(windows.is_open("p1"), "until pruned");
    assert!(windows.prune(&ctx));
    assert!(!windows.prune(&ctx), "nothing more to drop");
    assert_eq!(windows.ids(), ["p2"]);
}

fn media(id: &str) -> PendingMedia {
    PendingMedia {
        pending_id: id.to_string(),
        page_url: "https://video.example/w".into(),
        title: String::new(),
        items: Vec::new(),
        headers: BTreeMap::new(),
        default_dir: "C:/dl/Video".into(),
        cookie_jar: Vec::new(),
        use_login: false,
    }
}

/// A video page gets its own kind of window, once, beside the downloads' (`windows.ts`: titled
/// "Download video", 640×560).
#[test]
fn a_video_page_gets_one_download_video_window() {
    let mut windows = ConfirmWindows::default();
    assert!(windows.open(pending("p1", None, true)));
    assert!(windows.open_media(media("m1")));
    assert!(!windows.open_media(media("m1")), "reported again");
    assert!(
        !windows.open(pending("m1", None, true)),
        "an id has one window"
    );
    assert_eq!(windows.ids(), ["p1", "m1"]);
    let window = windows.get("m1").unwrap();
    let window = window.lock().unwrap();
    assert!(matches!(window.contents, Contents::Media(_)));
    assert_eq!(
        window.contents.title_and_size(),
        ("Download video", [640.0, 560.0])
    );
    let download = windows.get("p1").unwrap();
    assert_eq!(
        download.lock().unwrap().contents.title_and_size(),
        ("New download", [580.0, 420.0])
    );
}

/// Draws the window of `id` in `ctx` for a few frames, as its viewport would.
fn draw_window(ctx: &eframe::egui::Context, windows: &ConfirmWindows, id: &str) {
    let window = windows.get(id).unwrap();
    for _ in 0..3 {
        // the output's texture deltas must be taken (egui panics on a dropped one)
        ctx.run_ui(Default::default(), |ui| {
            match &mut window.lock().unwrap().contents {
                Contents::Download(form) => {
                    turbodl_app::ui::confirm_window::draw(ui, form);
                }
                Contents::Media(media) => {
                    media_window::draw(ui, &mut media.form);
                }
                Contents::Instagram(picker) => {
                    turbodl_app::ui::instagram::picker::draw(
                        ui,
                        &mut picker.form,
                        &Default::default(),
                    );
                }
            }
        })
        .textures_delta
        .clear();
    }
}

/// Which of the window's noted widget state is in `ctx`'s memory: text fields, panels, scroll
/// areas.
fn state_left(ctx: &eframe::egui::Context, ids: &[eframe::egui::Id]) -> usize {
    use eframe::egui::{PanelState, containers::scroll_area, widgets::text_edit::TextEditState};
    ids.iter()
        .filter(|id| {
            TextEditState::load(ctx, **id).is_some()
                || PanelState::load(ctx, **id).is_some()
                || ctx.data_mut(|d| d.get_persisted::<scroll_area::State>(**id).is_some())
        })
        .count()
}

#[test]
fn a_closed_windows_egui_state_is_freed_at_the_prune() {
    let ctx = eframe::egui::Context::default();
    turbodl_app::ui::theme::install(&ctx);
    ctx.set_fonts(turbodl_app::ui::fonts::bundled());
    let mut windows = ConfirmWindows::default();
    assert!(windows.open(pending("p1", None, true)));
    assert!(windows.open(pending("p2", None, true)));
    assert!(windows.open_media(media("m1")));
    for id in ["p1", "p2", "m1"] {
        draw_window(&ctx, &windows, id);
    }
    let owned = |id: &str| {
        windows
            .get(id)
            .unwrap()
            .lock()
            .unwrap()
            .contents
            .owned()
            .ids()
            .to_vec()
    };
    let (p1, p2, m1) = (owned("p1"), owned("p2"), owned("m1"));
    // the name, the folder and the button panel (a video window: the folder, the buttons and
    // the scroll area): the ids are the ones egui keeps state under
    assert_eq!((p1.len(), p2.len(), m1.len()), (3, 3, 3));
    assert!(p1.iter().all(|id| !p2.contains(id)), "ids are per window");
    assert_eq!(state_left(&ctx, &p1), 3);
    assert_eq!(state_left(&ctx, &p2), 3);
    assert_eq!(state_left(&ctx, &m1), 3);

    windows.get("p1").unwrap().lock().unwrap().close();
    windows.get("m1").unwrap().lock().unwrap().close();
    assert!(windows.prune(&ctx));
    assert_eq!(state_left(&ctx, &p1), 0, "closed: freed");
    assert_eq!(state_left(&ctx, &m1), 0, "closed: freed");
    assert_eq!(state_left(&ctx, &p2), 3, "open: kept");
}

#[test]
fn the_dialogs_text_has_its_glyphs_in_the_fonts() {
    let ctx = eframe::egui::Context::default();
    turbodl_app::ui::theme::install(&ctx);
    ctx.set_fonts(turbodl_app::ui::fonts::bundled());
    ctx.run_ui(Default::default(), |_| {})
        .textures_delta
        .clear();
    let font = eframe::egui::FontId::proportional(13.0);
    for text in [
        add_url::HELP,
        "Checking…",
        "https://…",
        "Browse…",
        "1 download(s) will be removed from the list.",
        media_window::INSPECTING,
        media_window::READING_QUALITIES,
        &media_window::short_url(&format!("https://h/{}", "x".repeat(60))),
    ] {
        let missing: String = text
            .chars()
            .filter(|c| !ctx.fonts_mut(|f| f.has_glyphs(&font, &c.to_string())))
            .collect();
        assert!(missing.is_empty(), "{text:?} lacks {missing:?}");
    }
}
