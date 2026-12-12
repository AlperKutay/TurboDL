//! Instagram → Saved (`SavedView.tsx`, `PostGrid.tsx`, `SavedBackup.tsx`) and the sidebar's Instagram block
//! (`Sidebar.tsx`) run headless in the main window against a real `AppCore` and the demo: the account, All and its
//! collections, a grid that loads page by page as it scrolls (its pictures only while on screen, a few at a time),
//! picks in order opened in the picker with Next, a hold that shows a post large, the backup's dialog and panel,
//! sign-in and sign-out, and what Instagram or the browser refused.

mod ig_shell;

use std::time::{Duration, Instant};

use eframe::egui::{FullOutput, pos2};
use ig_shell::{Shell, has, has_text, numbered, top};
use turbodl_app::ui::instagram::pictures::MAX_IN_FLIGHT;
use turbodl_app::ui::instagram::saved_view::{MEMORY_ONLY, SIGN_IN_PROMPT};
use turbodl_core::instagram::driver::NO_BROWSER;

/// Shows Saved from the sidebar and waits for its grid's first posts.
fn saved(s: &mut Shell) -> FullOutput {
    let out = s.frame(vec![]);
    s.click_on(&out, "Saved");
    s.until("Saved's posts", |out| !numbered(out, "Post").is_empty())
}

/// What Saved's feed was asked for (not the account's name).
fn feed_asks(s: &Shell) -> Vec<String> {
    s.feed
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter(|u| !u.contains("web_form_data"))
        .cloned()
        .collect()
}

#[test]
fn the_sidebar_shows_instagram_and_saved_opens_with_the_account_its_collections_and_its_grid() {
    let mut s = Shell::start(false);
    let out = s.frame(vec![]);
    assert!(has(&out, "INSTAGRAM") || has_text(&out, "INSTAGRAM"));
    assert_eq!(top(&out, "All downloads").toggled, Some(true));
    assert_eq!(top(&out, "Saved").toggled, Some(false));
    assert!(has(&out, "Profiles"));
    let out = saved(&mut s);
    assert_eq!(top(&out, "Saved").toggled, Some(true));
    assert_eq!(top(&out, "All downloads").toggled, Some(false));
    let out = s.until("the account", |out| has(out, "Signed in as @demo.user"));
    assert!(has(&out, "Sign out"));
    let out = s.until("the collections", |out| has(out, "Trips"));
    assert_eq!(top(&out, "All posts").toggled, Some(true));
    assert_eq!(top(&out, "Trips").toggled, Some(false));
    // All's two pages: the end of the grid is on screen, so the second page follows the first
    let out = s.until("All's six posts", |out| numbered(out, "Post").len() == 6);
    assert!(has_text(&out, "Click to pick · hold to see it large"));
    assert!(top(&out, "Next (0)").disabled);
    // the first post is a carousel of two
    assert!(has_text(&out, "2 items"));
    // the demo keeps the session in memory only
    assert!(has_text(&out, MEMORY_ONLY));
    // a filter goes back to the downloads
    s.click_on(&out, "All downloads");
    let out = s.frame(vec![]);
    assert_eq!(top(&out, "All downloads").toggled, Some(true));
    assert!(numbered(&out, "Post").is_empty());
}

#[test]
fn a_collection_shows_its_own_posts_and_backs_up_through_the_dialog_and_the_panel() {
    let mut s = Shell::start(false);
    saved(&mut s);
    let out = s.until("the collections", |out| has(out, "Trips"));
    assert!(!has(&out, "Back up this collection"), "not for All");
    s.click_on(&out, "Trips");
    let out = s.until("Trips' posts", |out| {
        numbered(out, "Post").len() == 3 && has(out, "Back up this collection")
    });
    assert_eq!(top(&out, "Trips").toggled, Some(true));
    s.click_on(&out, "Back up this collection");
    let out = s.until("the dialog", |out| has(out, "Back up Trips"));
    assert!(has_text(&out, "3 posts"));
    assert!(has_text(&out, "Instagram › Saved › Trips"));
    // the first post is saved, the second waits
    s.ig.cdn.gate.hold();
    s.ig.cdn.free.store(1, std::sync::atomic::Ordering::SeqCst);
    s.click_on(&out, "Start backup");
    let out = s.until("the panel running", |out| {
        has_text(out, "Backing up…") && has_text(out, "Done 1 ·")
    });
    assert!(!has(&out, "Back up Trips"), "the dialog closed");
    assert!(has(&out, "Stop"));
    assert!(!has(&out, "Back up this collection"), "not while one runs");
    s.click_on(&out, "Stop");
    let out = s.until("the panel stopped", |out| has_text(out, "Backup stopped"));
    assert!(has(&out, "Continue"));
    // an earlier backup that stopped before the end is continued
    let out = s.until("Continue backup", |out| has(out, "Continue backup"));
    s.ig.cdn.gate.open();
    s.click_on(&out, "Continue");
    s.until("the panel finished", |out| has_text(out, "Backup finished"));
}

#[test]
fn picks_in_order_and_next_opens_them_in_the_picker() {
    let mut s = Shell::start(false);
    saved(&mut s);
    let out = s.until("All's six posts", |out| numbered(out, "Post").len() == 6);
    let posts = numbered(&out, "Post");
    s.click(posts[&4].rect.center());
    s.click(posts[&2].rect.center());
    let out = s.frame(vec![]);
    let posts = numbered(&out, "Post");
    assert_eq!(posts[&4].toggled, Some(true));
    assert_eq!(posts[&2].toggled, Some(true));
    assert_eq!(posts[&1].toggled, Some(false));
    s.click_on(&out, "Next (2)");
    let out = s.until("the picker", |out| has(out, "Instagram saved posts"));
    // the picked posts' items, in pick order, nothing picked in the picker yet
    assert_eq!(numbered(&out, "Item").len(), 2);
    assert!(has(&out, "Download all 2"));
    let out = s.until("the picks cleared", |out| has(out, "Next (0)"));
    assert!(top(&out, "Next (0)").disabled);
}

#[test]
fn a_hold_shows_a_post_large_without_picking_it() {
    let mut s = Shell::start(false);
    saved(&mut s);
    let out = s.until("All's six posts", |out| numbered(out, "Post").len() == 6);
    let pictures = s.ig.pictures.clone();
    // the demo's six posts show three pictures between them
    s.until("the tiles' pictures", |_| pictures.urls().len() == 3);
    let before = pictures.count();
    let at = numbered(&out, "Post")[&3].rect.center();
    s.press(at);
    s.until("the large picture", |out| has(out, "Large picture"));
    s.until("the large picture asked for", |_| {
        pictures.count() == before + 1
    });
    s.release(at);
    let out = s.frame(vec![]);
    assert!(!has(&out, "Large picture"));
    assert_eq!(numbered(&out, "Post")[&3].toggled, Some(false));
    assert!(has(&out, "Next (0)"));
}

#[test]
fn the_grid_asks_for_the_next_page_only_when_its_end_comes_into_view_and_its_pictures_only_on_screen()
 {
    let mut s = Shell::start(false);
    *s.feed.big.lock().unwrap() = Some((60, 12));
    s.ig.pictures.gate.hold();
    saved(&mut s);
    let out = s.until("the first page", |out| numbered(out, "Post").len() >= 8);
    for _ in 0..10 {
        s.frame(vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        feed_asks(&s).len(),
        1,
        "one page while its end is out of view"
    );
    // pictures: a few at a time, only for tiles on screen
    assert!(
        s.ig.pictures.count() <= MAX_IN_FLIGHT,
        "{} asked at once",
        s.ig.pictures.count()
    );
    s.ig.pictures.gate.open();
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.ig.pictures.urls().len() < 8 {
        assert!(Instant::now() < deadline, "the pictures on screen");
        s.frame(vec![]);
        std::thread::sleep(Duration::from_millis(10));
    }
    let shown = s.ig.pictures.urls().len();
    assert!(shown < 60, "only what is on screen: {shown}");
    // scrolled to the end: the next page
    let grid = numbered(&out, "Post")[&1].rect.center();
    for _ in 0..4 {
        s.scroll(grid, -2000.0);
    }
    s.until("the second page", |out| {
        numbered(out, "Post").contains_key(&20)
    });
    assert!(feed_asks(&s).len() >= 2);
    let asked: Vec<String> = feed_asks(&s);
    assert!(asked[1].contains("max_id=1"), "{asked:?}");
    let _ = pos2(0.0, 0.0);
}

#[test]
fn signed_out_saved_offers_sign_in_then_shows_the_account() {
    let mut s = Shell::start(true);
    let out = s.frame(vec![]);
    s.click_on(&out, "Saved");
    let out = s.until("the prompt", |out| has_text(out, SIGN_IN_PROMPT));
    s.click_on(&out, "Sign in to Instagram");
    let out = s.until("the account", |out| has(out, "Signed in as @demo.user"));
    assert!(!has_text(&out, SIGN_IN_PROMPT));
    s.until("the posts", |out| numbered(out, "Post").len() == 6);
}

#[test]
fn a_sign_in_that_brings_no_session_or_cant_open_says_so() {
    let mut s = Shell::start(true);
    *s.ig.sign_in.answer.lock().unwrap() = Some(Ok(None));
    let out = s.frame(vec![]);
    s.click_on(&out, "Saved");
    let out = s.until("the prompt", |out| has_text(out, SIGN_IN_PROMPT));
    s.click_on(&out, "Sign in to Instagram");
    let out = s.until("not signed in", |out| {
        has_text(out, "Not signed in to Instagram.")
    });
    *s.ig.sign_in.answer.lock().unwrap() = Some(Err(NO_BROWSER.into()));
    s.click_on(&out, "Sign in to Instagram");
    s.until("no browser", |out| has_text(out, NO_BROWSER));
}

#[test]
fn the_grid_says_when_instagram_signed_turbodl_out() {
    let mut s = Shell::start(false);
    *s.feed.status.lock().unwrap() = Some(401);
    let out = s.frame(vec![]);
    s.click_on(&out, "Saved");
    let out = s.until("signed out", |out| {
        has_text(out, "Instagram signed TurboDL out.")
    });
    assert!(has(&out, "Sign in again"));
}

#[test]
fn signing_out_shows_the_prompt_again() {
    let mut s = Shell::start(false);
    saved(&mut s);
    let out = s.until("the account", |out| has(out, "Sign out"));
    s.click_on(&out, "Sign out");
    s.until("the prompt", |out| has_text(out, SIGN_IN_PROMPT));
    assert!(!s.core.snapshot().instagram.signed_in);
}

#[test]
fn a_saved_page_that_cant_open_says_why_and_keeps_the_list() {
    let mut s = Shell::start(false);
    *s.ig.collections.fails.lock().unwrap() = Some(NO_BROWSER.into());
    saved(&mut s);
    let out = s.until("the reason", |out| has_text(out, NO_BROWSER));
    assert!(has(&out, "All posts"));
}

#[test]
fn instagram_pushing_back_stops_the_grid_until_asked_again() {
    let mut s = Shell::start(false);
    *s.feed.status.lock().unwrap() = Some(429);
    let out = s.frame(vec![]);
    s.click_on(&out, "Saved");
    let out = s.until("the slow down", |out| {
        has_text(
            out,
            "Instagram asked TurboDL to slow down. Try again later.",
        )
    });
    let asked = feed_asks(&s).len();
    for _ in 0..5 {
        s.frame(vec![]);
    }
    assert_eq!(feed_asks(&s).len(), asked, "not asked again by itself");
    assert!(has(&out, "Try again"));
    // asked again, the core holds Instagram's requests for a while (its pace): still slowed down
    s.click_on(&out, "Try again");
    s.until("the slow down again", |out| {
        has_text(out, "Instagram asked TurboDL to slow down.")
    });
}

#[test]
fn a_failed_page_says_why_and_retries() {
    let mut s = Shell::start(false);
    *s.feed.status.lock().unwrap() = Some(500);
    let out = s.frame(vec![]);
    s.click_on(&out, "Saved");
    let out = s.until("the failure", |out| has(out, "Retry"));
    *s.feed.status.lock().unwrap() = None;
    s.click_on(&out, "Retry");
    s.until("the posts", |out| numbered(out, "Post").len() == 6);
}

#[test]
fn a_saved_link_shows_saved_and_its_request_is_taken() {
    let mut s = Shell::start(false);
    s.frame(vec![]);
    s.run(|core| async move {
        core.add_url("https://www.instagram.com/demo.user/saved/".into())
            .await
    })
    .unwrap();
    let out = s.until("Saved", |out| has(out, "Signed in as @demo.user"));
    assert_eq!(top(&out, "Saved").toggled, Some(true));
    assert_eq!(s.core.snapshot().open_request, None);
}
