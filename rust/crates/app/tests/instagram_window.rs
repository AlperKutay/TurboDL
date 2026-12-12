//! The Instagram picker window (`InstagramWindow.tsx`) run headless in the main window against a real `AppCore` and
//! the demo: an Instagram link opens it, it reads the page ("Reading Instagram…"), shows the items as tiles to click
//! (numbered) or hold (seen large), downloads them now or later, signs in when Instagram asks, says when no browser
//! could be opened, and cancels on Escape. Its pictures are fetched once each, with Instagram's Referer.

mod ig_shell;

use std::time::Duration;

use eframe::egui::Key;
use ig_shell::{Shell, has, has_text, nodes, numbered, top};
use turbodl_app::instagram::view::InstagramFindResult;
use turbodl_app::ui::instagram::PICK_HINT;
use turbodl_app::ui::instagram::picker::{CHECK_PAGE, NOTHING, READING, SIGNED_IN_ONLY};
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};

const POST: &str = "https://www.instagram.com/p/DEMO1/";
const STORY: &str = "https://www.instagram.com/stories/demo.person/";

/// Opens a picker for `url` the way Add URL does.
fn open(s: &mut Shell, url: &str) {
    let url = url.to_string();
    s.run(|core| async move { core.add_url(url).await })
        .unwrap();
}

fn items(s: &mut Shell) -> eframe::egui::FullOutput {
    s.until("the items", |out| numbered(out, "Item").len() == 3)
}

/// The items the picker `pending_id` shows (read already: no page is read again).
fn shown_items(s: &Shell, pending_id: &str) -> Vec<InstagramItem> {
    let id = pending_id.to_string();
    match s.run(|core| async move { core.find_instagram(&id).await }) {
        InstagramFindResult::Items { items } => items,
        other => panic!("no items: {other:?}"),
    }
}

/// The number drawn on each tile, by item ("Item 1" first): `None` for a tile not picked.
fn drawn_numbers(out: &eframe::egui::FullOutput) -> Vec<Option<String>> {
    numbered(out, "Item")
        .into_values()
        .map(|n| n.value.filter(|v| !v.is_empty()))
        .collect()
}

#[test]
fn an_instagram_link_opens_the_picker_which_reads_its_page_and_shows_its_items() {
    let mut s = Shell::start(false);
    s.ig.finder.gate.hold();
    open(&mut s, POST);
    let out = s.until("the picker reading", |out| has(out, READING));
    assert!(has(&out, "Instagram post"));
    assert!(has(&out, POST), "its page's address");
    assert!(top(&out, "Download all 0").disabled);
    assert!(top(&out, "Download later").disabled);
    s.ig.finder.gate.open();
    let out = items(&mut s);
    assert!(!has(&out, READING));
    assert!(has(&out, PICK_HINT));
    assert!(!top(&out, "Download all 3").disabled);
    // one window, however often it is drawn
    for _ in 0..3 {
        assert_eq!(nodes(&s.frame(vec![]), "Instagram post").len(), 1);
    }
}

#[test]
fn a_click_picks_numbered_and_a_hold_shows_it_large_without_picking() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    let out = items(&mut s);
    let tiles = numbered(&out, "Item");
    s.click(tiles[&3].rect.center());
    s.click(tiles[&1].rect.center());
    let out = s.frame(vec![]);
    let tiles = numbered(&out, "Item");
    assert_eq!(tiles[&1].toggled, Some(true));
    assert_eq!(tiles[&2].toggled, Some(false));
    assert_eq!(tiles[&3].toggled, Some(true));
    // numbered in pick order: the third first
    assert_eq!(
        drawn_numbers(&out),
        [Some("2".into()), None, Some("1".into())]
    );
    assert!(has(&out, "Download 2"));
    assert!(!s.large_shown());

    // held: shown large while held; let go within a click's time, so egui counts it as a click, which picks nothing
    let pictures = s.ig.pictures.clone();
    s.until("the tiles' pictures", |_| pictures.count() == 3);
    let held = s.hold(tiles[&2].rect.center());
    assert!(
        held < 0.8,
        "held {held} s: within egui's max_click_duration"
    );
    let out = s.frame(vec![]);
    assert!(!s.large_shown());
    assert_eq!(numbered(&out, "Item")[&2].toggled, Some(false));
    assert!(has(&out, "Download 2"));
    // the large picture was fetched for it (the tile's is its smaller version)
    s.until("the large picture asked for", |_| pictures.count() == 4);

    // clicked again: out of the picks, the other renumbered
    s.click(numbered(&out, "Item")[&3].rect.center());
    let out = s.frame(vec![]);
    assert_eq!(numbered(&out, "Item")[&3].toggled, Some(false));
    assert_eq!(drawn_numbers(&out), [Some("1".into()), None, None]);
    assert!(has(&out, "Download 1"));
}

#[test]
fn download_now_queues_the_picked_items_and_closes_the_picker() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    let out = items(&mut s);
    let items = shown_items(&s, &s.core.snapshot().pending[0]);
    s.click(numbered(&out, "Item")[&2].rect.center());
    let out = s.frame(vec![]);
    s.click_on(&out, "Download 1");
    s.until("the picker closed", |out| !has(out, "Instagram post"));
    let snapshot = s.core.snapshot();
    assert_eq!(snapshot.downloads.len(), 1, "the picked item only");
    assert_eq!(
        snapshot.downloads[0].record.url, items[1].url,
        "the second item"
    );
    assert!(snapshot.pending.is_empty());
}

#[test]
fn download_later_queues_them_all_when_none_is_picked() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    let out = items(&mut s);
    s.click_on(&out, "Download later");
    s.until("the picker closed", |out| !has(out, "Instagram post"));
    let downloads = s.core.snapshot().downloads;
    assert_eq!(downloads.len(), 3);
    assert!(
        downloads.iter().all(
            |d| d.record.status == turbodl_core::model::DownloadStatus::Queued
                || d.record.status == turbodl_core::model::DownloadStatus::Scheduled
                || d.record.status == turbodl_core::model::DownloadStatus::Paused
        ),
        "none started: {:?}",
        downloads
            .iter()
            .map(|d| d.record.status)
            .collect::<Vec<_>>()
    );
}

#[test]
fn escape_and_cancel_forget_the_request() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    items(&mut s);
    s.key(Key::Escape);
    s.until("the picker closed", |out| !has(out, "Instagram post"));
    assert!(s.core.snapshot().pending.is_empty());

    open(&mut s, POST);
    let out = items(&mut s);
    s.click_on(&out, "Cancel");
    s.until("the picker closed", |out| !has(out, "Instagram post"));
    assert!(s.core.snapshot().pending.is_empty());
    assert!(s.core.snapshot().downloads.is_empty());
}

#[test]
fn a_story_signed_out_asks_to_sign_in_and_reads_again_once_signed_in() {
    let mut s = Shell::start(true);
    open(&mut s, STORY);
    let out = s.until("the sign-in", |out| has(out, "Sign in to Instagram"));
    assert!(has(&out, "Instagram story"));
    assert!(has_text(&out, SIGNED_IN_ONLY));
    assert!(top(&out, "Download all 0").disabled);
    s.click_on(&out, "Sign in to Instagram");
    let out = items(&mut s);
    assert!(!has(&out, "Sign in to Instagram"));
    assert!(s.core.snapshot().instagram.signed_in);
}

#[test]
fn a_check_page_is_continued_on_instagram() {
    let mut s = Shell::start(false);
    *s.ig.finder.answer.lock().unwrap() = Some(FindOutcome::SignedOut {
        at: Some("https://www.instagram.com/challenge/".into()),
    });
    open(&mut s, POST);
    let out = s.until("the check page", |out| has(out, "Continue on Instagram"));
    assert!(has_text(&out, CHECK_PAGE));
    // the sign-in opens on the page Instagram asked to check
    s.click_on(&out, "Continue on Instagram");
    let sign_in = s.ig.sign_in.clone();
    s.until("the sign-in", |_| {
        !sign_in.opened_at.lock().unwrap().is_empty()
    });
    assert_eq!(
        *sign_in.opened_at.lock().unwrap(),
        [Some("https://www.instagram.com/challenge/".to_string())]
    );
}

#[test]
fn closing_the_window_forgets_the_request() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    items(&mut s);
    s.frame_with(vec![], true);
    s.until("the picker closed", |out| !has(out, "Instagram post"));
    assert!(s.core.snapshot().pending.is_empty());
    assert!(s.core.snapshot().downloads.is_empty());
}

#[test]
fn two_pickers_go_their_own_ways() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    open(&mut s, "https://www.instagram.com/p/DEMO2/");
    let out = s.until("two pickers", |out| nodes(out, "Download all 3").len() == 2);
    assert_eq!(nodes(&out, "Instagram post").len(), 2);
    assert_eq!(s.core.snapshot().pending.len(), 2);
    // the windows cascade: the later one, on top, is the lower one
    let later = nodes(&out, "Download all 3").pop().unwrap();
    s.click(later.rect.center());
    let out = s.until("one picker left", |out| {
        nodes(out, "Instagram post").len() == 1
    });
    assert_eq!(s.core.snapshot().pending.len(), 1);
    assert_eq!(s.core.snapshot().downloads.len(), 3);
    // the other one still answers
    s.click_on(&out, "Download all 3");
    s.until("no picker left", |out| !has(out, "Instagram post"));
    assert!(s.core.snapshot().pending.is_empty());
    assert_eq!(s.core.snapshot().downloads.len(), 6);
}

#[test]
fn a_page_that_shows_nothing_offers_to_read_it_again_or_sign_in_again() {
    let mut s = Shell::start(false);
    *s.ig.finder.answer.lock().unwrap() = Some(FindOutcome::Nothing);
    open(&mut s, POST);
    let out = s.until("nothing", |out| has_text(out, NOTHING));
    assert!(has(&out, "Try again"));
    assert!(has(&out, "Sign in again"));
    // Try again reads the page again
    let looked = s.ig.finder.looked.lock().unwrap().len();
    *s.ig.finder.answer.lock().unwrap() = None;
    s.click_on(&out, "Try again");
    items(&mut s);
    assert_eq!(s.ig.finder.looked.lock().unwrap().len(), looked + 1);
}

#[test]
fn a_sign_in_that_brings_no_session_or_cant_open_says_so() {
    let mut s = Shell::start(true);
    *s.ig.sign_in.answer.lock().unwrap() = Some(Ok(None));
    open(&mut s, STORY);
    let out = s.until("the sign-in", |out| has(out, "Sign in to Instagram"));
    s.click_on(&out, "Sign in to Instagram");
    let out = s.until("not signed in", |out| {
        has_text(out, "Not signed in to Instagram.")
    });
    assert!(
        !top(&out, "Sign in to Instagram").disabled,
        "free to try again"
    );
    *s.ig.sign_in.answer.lock().unwrap() = Some(Err(NO_BROWSER.into()));
    s.click_on(&out, "Sign in to Instagram");
    s.until("no browser", |out| has_text(out, NO_BROWSER));
    assert!(!s.core.snapshot().instagram.signed_in);
}

#[test]
fn says_when_no_browser_could_be_opened() {
    let mut s = Shell::start(false);
    *s.ig.finder.answer.lock().unwrap() = Some(FindOutcome::Failed(NO_BROWSER.into()));
    open(&mut s, POST);
    let out = s.until("the reason", |out| has_text(out, NO_BROWSER));
    assert!(has(&out, "Try again"));
    assert!(top(&out, "Download all 0").disabled);
}

#[test]
fn a_request_gone_says_so_and_closes() {
    let mut s = Shell::start(false);
    s.ig.finder.gate.hold();
    open(&mut s, POST);
    s.until("the picker reading", |out| has(out, READING));
    let id = s.core.snapshot().pending[0].clone();
    // the request goes away while the page is read: the read answers Gone
    s.core.cancel_pending(&id);
    s.ig.finder.gate.open();
    let out = s.until("gone", |out| has(out, "This request no longer exists."));
    s.click_on(&out, "Close");
    s.until("the picker closed", |out| {
        !has(out, "This request no longer exists.")
    });
}

#[test]
fn a_video_shows_its_length_and_its_cover() {
    let mut s = Shell::start(false);
    let video = InstagramItem {
        kind: InstagramMediaKind::Video,
        url: format!("{}/ig/9.mp4", ig_shell::BASE),
        width: None,
        height: None,
        duration: Some(75.4),
        thumbnail: Some(format!("{}/ig/9.png", ig_shell::BASE)),
        media_id: Some("v1".into()),
        shared: None,
        owner: None,
    };
    let silent = InstagramItem {
        duration: None,
        thumbnail: None,
        media_id: Some("v2".into()),
        ..video.clone()
    };
    *s.ig.finder.answer.lock().unwrap() = Some(FindOutcome::Items {
        items: vec![video, silent],
        details: None,
    });
    open(&mut s, POST);
    let out = s.until("the videos", |out| numbered(out, "Item").len() == 2);
    assert!(has_text(&out, "▶ 1:15"));
    assert!(has_text(&out, "▶ Video"));
    // the cover is asked for; a video without one stays blank (nothing asked for it)
    let pictures = s.ig.pictures.clone();
    s.until("the cover asked for", |_| !pictures.urls().is_empty());
    for _ in 0..5 {
        s.frame(vec![]);
    }
    assert_eq!(pictures.urls(), [format!("{}/ig/9.png", ig_shell::BASE)]);
}

#[test]
fn each_tile_asks_for_its_picture_once_with_instagrams_referer_and_the_agent() {
    let mut s = Shell::start(false);
    open(&mut s, POST);
    items(&mut s);
    let pictures = s.ig.pictures.clone();
    s.until("the three pictures asked for", |_| pictures.count() == 3);
    // a negative check: a few more frames (a short settle), and none is asked for again
    for _ in 0..10 {
        s.frame(vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = s.ig.pictures.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3, "once each: {asked:?}");
    // each tile's own picture: three different ones
    assert_eq!(s.ig.pictures.urls().len(), 3, "each tile: {asked:?}");
    for (_, headers) in &asked {
        assert_eq!(headers["Referer"], "https://www.instagram.com/");
        assert_eq!(headers["User-Agent"], "TestAgent/1");
        assert!(!headers.contains_key("Cookie"));
    }
}
