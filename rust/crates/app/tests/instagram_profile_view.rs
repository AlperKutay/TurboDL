//! A profile's screen (`ProfileView.tsx`, `SaveOptions.tsx`, the profile's side of `PostGrid.tsx` and
//! `SavedBackup.tsx`) run headless in the main window against a real `AppCore` and the demo: a profile link opens it,
//! its header, its Posts and Highlights each with their own picks, the highlights read one at a time before their
//! picker opens, the backups' dialogs with what they save, the limited banner seen signed out, and what Instagram or
//! the browser refused.

mod ig_shell;

use std::time::{Duration, Instant};

use eframe::egui::FullOutput;
use ig_shell::{Refusal, Shell, has, has_text, nodes, numbered, top};
use turbodl_app::instagram::view::InstagramFindResult;
use turbodl_app::ui::instagram::save_options::SIGNED_OUT_PACE;
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::settings::SaveOptions;

const READING: &str = "Reading Instagram…";
const NO_PART: &str = "Pick at least one of posts, highlights and tagged posts.";
const NO_KIND: &str = "Pick photos, videos or both.";

/// Sends a profile's link to the app, as the browser or Add URL does.
fn send_link(s: &mut Shell, username: &str) {
    s.frame(vec![]);
    let link = format!("https://www.instagram.com/{username}/");
    s.run(|core| async move { core.add_url(link).await })
        .unwrap();
}

/// Opens `username`'s screen through its link and waits for its header.
fn open(s: &mut Shell, username: &str) -> FullOutput {
    send_link(s, username);
    s.until("the profile's header", |out| {
        has(out, &format!("@{username}")) && !has(out, READING)
    })
}

/// A frame after the one that changed a dialog: it sizes itself from the frame before.
fn settled(s: &mut Shell) -> FullOutput {
    s.frame(vec![]);
    s.frame(vec![])
}

/// The picker's items, read back through the app, by media id.
fn picked_items(s: &Shell) -> Vec<String> {
    let id = s.core.snapshot().pending[0].clone();
    match s.run(|core| async move { core.find_instagram(&id).await }) {
        InstagramFindResult::Items { items } => {
            items.into_iter().filter_map(|i| i.media_id).collect()
        }
        other => panic!("no items: {other:?}"),
    }
}

#[test]
fn a_profile_link_opens_its_screen_reading_it_then_its_header_and_posts() {
    let mut s = Shell::start(false);
    s.ig.finder.profile_gate.hold();
    send_link(&mut s, "demo.person");
    let out = s.until("the profile being read", |out| has(out, READING));
    assert_eq!(top(&out, "Profiles").toggled, Some(true));
    // the window took the link's request at once: a resync won't show it again
    assert_eq!(s.core.snapshot().open_request, None);
    s.ig.finder.profile_gate.open();
    let out = s.until("the header", |out| has(out, "Demo Person"));
    assert!(has(&out, "@demo.person"));
    assert!(has(&out, "6 posts"));
    assert!(has(&out, "All profiles"));
    assert_eq!(top(&out, "Posts").toggled, Some(true));
    let highlights = top(&out, "Highlights");
    assert_eq!(highlights.toggled, Some(false));
    assert_eq!(highlights.value.as_deref(), Some("2"));
    assert!(has(&out, "Back up this profile"));
    // its two pages: the end of the grid is on screen, so the second follows the first
    let out = s.until("its six posts", |out| numbered(out, "Post").len() == 6);
    assert!(has_text(&out, "Pinned"));
    assert!(top(&out, "Next (0)").disabled);
    // the profile's page was opened once, with the session
    assert_eq!(
        *s.ig.finder.opened.lock().unwrap(),
        [("demo.person".to_string(), vec!["sessionid".to_string()])]
    );
}

#[test]
fn picked_posts_open_in_the_picker_in_pick_order() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    let out = s.until("its six posts", |out| numbered(out, "Post").len() == 6);
    let posts = numbered(&out, "Post");
    s.click(posts[&3].rect.center());
    s.click(posts[&1].rect.center());
    let out = s.frame(vec![]);
    let posts = numbered(&out, "Post");
    assert_eq!(posts[&3].value.as_deref(), Some("1"));
    assert_eq!(posts[&1].value.as_deref().map(|v| &v[..1]), Some("2"));
    s.click_on(&out, "Next (2)");
    s.until("the picker", |out| has(out, "Download all 2"));
    assert_eq!(picked_items(&s), ["p3", "p1"]);
    let out = s.until("the picks cleared", |out| has(out, "Next (0)"));
    assert!(top(&out, "Next (0)").disabled);
}

#[test]
fn posts_seen_signed_out_are_read_before_their_picker_and_no_browser_says_so() {
    let mut s = Shell::start(true);
    open(&mut s, "demo.public");
    let out = s.until("its posts", |out| !numbered(out, "Post").is_empty());
    s.click(numbered(&out, "Post")[&1].rect.center());
    let out = s.frame(vec![]);
    // each picked post is read from its own page: the bar says so meanwhile
    s.ig.finder.gate.hold();
    *s.ig.finder.answer.lock().unwrap() = Some(FindOutcome::Failed(NO_BROWSER.into()));
    s.click_on(&out, "Next (1)");
    let out = s.until("the reading", |out| has(out, "Reading the picked posts…"));
    assert!(top(&out, "Next (1)").disabled);
    s.ig.finder.gate.open();
    let out = s.until("why", |out| has_text(out, NO_BROWSER));
    assert!(!has(&out, "Reading the picked posts…"));
    assert!(has(&out, "Next (1)"), "the pick stays");
    assert!(s.core.snapshot().pending.is_empty(), "no picker");
}

#[test]
fn the_highlights_keep_their_own_picks_and_are_read_one_at_a_time_before_their_picker_opens() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    let out = s.until("its posts", |out| numbered(out, "Post").len() == 6);
    s.click(numbered(&out, "Post")[&2].rect.center());
    let out = s.frame(vec![]);
    assert!(has(&out, "Next (1)"));
    s.click_on(&out, "Highlights");
    let out = s.until("the highlights", |out| {
        has(out, "Summer") && has(out, "Winter")
    });
    assert_eq!(top(&out, "Highlights").toggled, Some(true));
    assert!(numbered(&out, "Post").is_empty(), "the posts are hidden");
    assert!(has(&out, "Next (0)"), "their own picks");
    assert!(has(&out, "Back up highlights"));
    s.click_on(&out, "Winter");
    let out = s.frame(vec![]);
    s.click_on(&out, "Summer");
    let out = s.frame(vec![]);
    assert_eq!(top(&out, "Winter").value.as_deref(), Some("1"));
    assert_eq!(top(&out, "Summer").value.as_deref(), Some("2"));
    // each read waits at the finder: the first one is held
    s.ig.finder.gate.hold();
    s.click_on(&out, "Next (2)");
    let out = s.until("the first being read", |out| {
        has_text(out, "Loading highlight 1 of 2…")
    });
    assert!(top(&out, "Summer").disabled, "no picking meanwhile");
    assert!(has(&out, "Cancel"));
    s.ig.finder.gate.open();
    s.until("the picker", |out| has(out, "Download all 4"));
    // Winter's two stories, then Summer's: the pick order
    assert_eq!(
        picked_items(&s),
        [
            "h17900000000000003-1",
            "h17900000000000003-2",
            "h17900000000000002-1",
            "h17900000000000002-2"
        ]
    );
    let out = s.until("the highlights' picks cleared", |out| has(out, "Next (0)"));
    assert!(!has_text(&out, "Loading highlight"));
    // the picker (over the screen here) put aside, the posts kept theirs
    s.click_on(&out, "Cancel");
    let out = s.until("the picker closed", |out| !has(out, "Download all 4"));
    s.click_on(&out, "Posts");
    s.until("the post still picked", |out| has(out, "Next (1)"));
}

#[test]
fn cancel_stops_reading_the_highlights_and_opens_no_picker() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    let out = s.frame(vec![]);
    s.click_on(&out, "Highlights");
    let out = s.until("the highlights", |out| has(out, "Summer"));
    s.click_on(&out, "Summer");
    let out = s.frame(vec![]);
    s.ig.finder.gate.hold();
    s.click_on(&out, "Next (1)");
    let out = s.until("the read", |out| has_text(out, "Loading highlight 1 of 1…"));
    // the line shows before the read reaches the finder: wait until it is held there
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.ig.finder.looked.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the read never reached the finder"
        );
        s.frame(vec![]);
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = s.frame(vec![]);
    s.click_on(&out, "Cancel");
    let out = s.frame(vec![]);
    assert!(!has_text(&out, "Loading highlight"));
    assert!(has(&out, "Next (1)"), "the picks stay");
    // the read that was under way answers: nothing comes of it
    s.ig.finder.gate.open();
    let deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < deadline {
        s.frame(vec![]);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(s.core.snapshot().pending.is_empty(), "no picker");
    assert_eq!(s.ig.finder.looked.lock().unwrap().len(), 1);
}

#[test]
fn reading_highlights_says_when_instagram_signed_turbodl_out() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.expired");
    let out = s.frame(vec![]);
    s.click_on(&out, "Highlights");
    let out = s.until("the highlight", |out| has(out, "Gone"));
    s.click_on(&out, "Gone");
    let out = s.frame(vec![]);
    s.click_on(&out, "Next (1)");
    let out = s.until("signed out", |out| {
        has_text(out, "Instagram signed TurboDL out.")
    });
    assert!(has(&out, "Sign in again"));
    assert!(s.core.snapshot().pending.is_empty());
}

/// Picks demo.person's Summer and reads it with Next, its page failing with `failure`; the words shown after.
fn highlight_read_failing_with(failure: &str) -> FullOutput {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    let out = s.frame(vec![]);
    s.click_on(&out, "Highlights");
    let out = s.until("the highlights", |out| has(out, "Summer"));
    s.click_on(&out, "Summer");
    let out = s.frame(vec![]);
    // the profile was read; its highlight's page fails
    *s.ig.finder.answer.lock().unwrap() = Some(FindOutcome::Failed(failure.into()));
    s.click_on(&out, "Next (1)");
    let out = s.until("why", |out| {
        has_text(out, "Couldn't read these highlights.") || has_text(out, NO_BROWSER)
    });
    assert!(!has_text(&out, "Loading highlight"));
    assert_eq!(s.ig.finder.looked.lock().unwrap().len(), 1, "Summer read");
    assert!(s.core.snapshot().pending.is_empty(), "no picker");
    out
}

#[test]
fn a_highlight_that_found_no_browser_says_so() {
    // Rust only: TS says it couldn't read them whatever the reads met
    let out = highlight_read_failing_with(NO_BROWSER);
    assert!(has_text(&out, NO_BROWSER));
    assert!(!has_text(&out, "Couldn't read these highlights."));
    assert!(has(&out, "Next (1)"), "the pick stays");
}

#[test]
fn a_highlight_that_failed_otherwise_says_they_couldnt_be_read() {
    // a page that failed to open this once counts as one that showed nothing (core, as TS); which failure words
    // win is checked in instagram_ui_state.rs
    let out = highlight_read_failing_with("The page didn't load.");
    assert!(has_text(&out, "Couldn't read these highlights."));
    assert!(!has_text(&out, "The page didn't load."));
    assert!(has(&out, "Next (1)"), "the pick stays");
}

#[test]
fn back_up_this_profile_asks_what_to_save_remembers_it_and_starts() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    let out = s.frame(vec![]);
    s.click_on(&out, "Back up this profile");
    let out = s.until("the dialog", |out| has(out, "Back up @demo.person"));
    assert!(has_text(&out, "6 posts"));
    assert!(has_text(
        &out,
        "Every photo and video goes into Instagram › demo.person (highlights and tagged posts into folders of \
         their own). A later backup saves only what is new — and what you tick later is fetched for older posts \
         too."
    ));
    assert!(!has_text(&out, SIGNED_OUT_PACE), "seen signed in");
    let tagged = top(&out, "Tagged");
    assert_eq!((tagged.toggled, tagged.disabled), (Some(true), false));
    assert!(!has_text(&out, "Tagged needs a sign-in to Instagram."));
    for part in ["Posts", "Highlights", "Tagged"] {
        // the dialog's box, over the tab of the same name
        let at = nodes(&out, part).last().unwrap().rect.center();
        s.click(at);
    }
    let out = settled(&mut s);
    assert!(has_text(&out, NO_PART));
    assert!(top(&out, "Start backup").disabled);
    s.click(nodes(&out, "Posts").last().unwrap().rect.center());
    let out = settled(&mut s);
    s.click(top(&out, "Videos").rect.center());
    let out = settled(&mut s);
    assert!(!has_text(&out, NO_PART));
    assert_eq!(top(&out, "Videos").toggled, Some(false));
    assert!(!top(&out, "Start backup").disabled);
    s.ig.cdn.gate.hold();
    s.click_on(&out, "Start backup");
    let out = s.until("the backup running", |out| {
        !has(out, "Back up @demo.person") && has_text(out, "Backing up…")
    });
    assert!(!has(&out, "Back up this profile"), "not while one runs");
    // the whole choice is remembered for the next backup (saved on the core's threads: waited for)
    let chosen = SaveOptions {
        posts: true,
        highlights: false,
        tagged: false,
        photos: true,
        videos: false,
    };
    let core = s.core.clone();
    s.until("the choice remembered", |_| {
        core.snapshot().settings.instagram_save == chosen
    });
    let screen = s
        .core
        .snapshot()
        .screen_backup
        .expect("the screen's backup");
    assert_eq!(screen.username, "demo.person");
}

#[test]
fn the_highlights_backup_offers_only_the_kinds() {
    let mut s = Shell::start(false);
    // the last profile backup saved none of the parts: the highlights' own backup can start all the same
    let nothing = ProfileSaveOptions {
        posts: false,
        highlights: false,
        tagged: false,
        photos: true,
        videos: true,
    };
    s.run(move |core| async move {
        core.update_settings(serde_json::json!({ "instagramSave": nothing }))
            .await
    });
    open(&mut s, "demo.person");
    let out = s.frame(vec![]);
    s.click_on(&out, "Highlights");
    let out = s.until("its backup", |out| has(out, "Back up highlights"));
    s.click_on(&out, "Back up highlights");
    let out = s.until("the dialog", |out| {
        has(out, "Back up @demo.person's highlights")
    });
    assert!(has_text(&out, "Instagram › demo.person · Highlights"));
    assert!(has_text(&out, " highlights"));
    assert!(!has(&out, "Tagged"), "only the kinds");
    assert!(!has_text(&out, NO_PART));
    assert!(!top(&out, "Start backup").disabled);
    s.click(top(&out, "Photos").rect.center());
    s.click(top(&out, "Videos").rect.center());
    let out = settled(&mut s);
    assert!(has_text(&out, NO_KIND));
    assert!(top(&out, "Start backup").disabled);
    s.click(top(&out, "Photos").rect.center());
    let out = settled(&mut s);
    assert!(!has_text(&out, NO_KIND));
    s.ig.cdn.gate.hold();
    s.click_on(&out, "Start backup");
    s.until("the highlights' backup", |out| {
        has(out, "demo.person · Highlights") && has_text(out, "Backing up…")
    });
    // the kinds remembered (saved on the core's threads: waited for)
    let core = s.core.clone();
    s.until("the kinds remembered", |_| {
        let save = core.snapshot().settings.instagram_save;
        (save.photos, save.videos) == (true, false)
    });
}

/// Starts the backup `button` asks for, its first `free` files saved and the next held, stops it from the panel once
/// its first item is in, and checks that `button` became "Continue backup"; then lets it finish and checks `button`
/// is back.
fn stopped_midway_then_finished(s: &mut Shell, button: &str, dialog: &str, free: usize) {
    let out = s.until("the backup's button", |out| has(out, button));
    s.click_on(&out, button);
    let out = s.until("the dialog", |out| has(out, dialog));
    s.ig.cdn.gate.hold();
    s.ig.cdn
        .free
        .store(free, std::sync::atomic::Ordering::SeqCst);
    s.click_on(&out, "Start backup");
    // the ledger holds a saved item once the panel counts it
    let out = s.until("the first file saved", |out| {
        has_text(out, "Backing up…") && has_text(out, "Done 1 ·")
    });
    assert!(!has(&out, button), "not while one runs");
    s.click_on(&out, "Stop");
    s.until("the panel stopped", |out| has_text(out, "Backup stopped"));
    // the plan is read again after the Stop: the backup goes on from where it stopped
    let out = s.until("Continue backup", |out| {
        has(out, "Continue backup") && !has(out, button)
    });
    s.ig.cdn.gate.open();
    s.click_on(&out, "Continue");
    s.until("the backup finished", |out| {
        has_text(out, "Backup finished") && has(out, button) && !has(out, "Continue backup")
    });
}

#[test]
fn a_profile_backup_stopped_midway_is_continued_then_starts_afresh() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    // a post of one file
    stopped_midway_then_finished(&mut s, "Back up this profile", "Back up @demo.person", 1);
}

#[test]
fn a_highlights_backup_stopped_midway_is_continued_then_starts_afresh() {
    let mut s = Shell::start(false);
    open(&mut s, "demo.person");
    let out = s.frame(vec![]);
    s.click_on(&out, "Highlights");
    // a highlight of two stories
    stopped_midway_then_finished(
        &mut s,
        "Back up highlights",
        "Back up @demo.person's highlights",
        2,
    );
}

#[test]
fn a_profile_seen_signed_out_shows_the_limited_banner_and_the_slow_pace() {
    let mut s = Shell::start(true);
    open(&mut s, "demo.public");
    let out = s.until("the banner", |out| has_text(out, "Seen signed out:"));
    assert!(has_text(
        &out,
        "TurboDL reads each post from its own page, which is slower."
    ));
    s.click_on(&out, "Back up this profile");
    let out = s.until("the dialog", |out| has(out, "Back up @demo.public"));
    assert!(has_text(&out, SIGNED_OUT_PACE));
    let tagged = top(&out, "Tagged");
    assert_eq!((tagged.toggled, tagged.disabled), (Some(false), true));
    assert!(has_text(&out, "Tagged needs a sign-in to Instagram."));
    s.click_on(&out, "Cancel");
    let out = s.frame(vec![]);
    assert!(!has(&out, "Back up @demo.public"));
    // the banner's sign-in reads the profile again, with the session
    s.click_on(&out, "Sign in to Instagram");
    let finder = s.ig.finder.clone();
    let with_session = ("demo.public".to_string(), vec!["sessionid".to_string()]);
    s.until("the page opened again with the session", |out| {
        finder.opened.lock().unwrap().contains(&with_session) && has(out, "@demo.public")
    });
    assert_eq!(s.ig.sign_in.opened_at.lock().unwrap().len(), 1);
}

#[test]
fn signed_out_a_backup_remembers_the_tagged_tick_for_later() {
    let mut s = Shell::start(true);
    assert!(
        s.core.snapshot().settings.instagram_save.tagged,
        "ticked by default"
    );
    open(&mut s, "demo.public");
    let out = s.frame(vec![]);
    s.click_on(&out, "Back up this profile");
    let out = s.until("the dialog", |out| has(out, "Back up @demo.public"));
    // a change that lands in the settings, to wait for
    s.click(top(&out, "Videos").rect.center());
    let out = settled(&mut s);
    assert_eq!(top(&out, "Videos").toggled, Some(false));
    s.ig.cdn.gate.hold();
    s.click_on(&out, "Start backup");
    s.until("the backup running", |out| {
        !has(out, "Back up @demo.public") && has_text(out, "Backing up…")
    });
    let core = s.core.clone();
    s.until("the choice remembered", |_| {
        !core.snapshot().settings.instagram_save.videos
    });
    // shown unticked, the tick stays for a backup with a session (the whole choice is remembered)
    assert!(s.core.snapshot().settings.instagram_save.tagged);
}

#[test]
fn a_private_profile_says_so() {
    let mut s = Shell::start(false);
    let out = open(&mut s, "demo.locked");
    let out = if has(&out, "This account is private") {
        out
    } else {
        s.until("private", |out| has(out, "This account is private"))
    };
    assert!(has(&out, "Demo Locked"));
    assert!(!has(&out, "Posts"));
    assert!(!has(&out, "Back up this profile"));
}

#[test]
fn a_profile_that_cant_be_read_says_why_and_tries_again() {
    let mut s = Shell::start(false);
    *s.ig.finder.profile_fails.lock().unwrap() = Some(Refusal::Message(NO_BROWSER.into()));
    send_link(&mut s, "demo.person");
    let out = s.until("why", |out| has_text(out, NO_BROWSER));
    assert!(has(&out, "Try again"));
    *s.ig.finder.profile_fails.lock().unwrap() = None;
    s.click_on(&out, "Try again");
    s.until("the profile", |out| has(out, "Demo Person"));
}

#[test]
fn a_profile_instagram_shows_only_signed_in_asks_to_sign_in() {
    let mut s = Shell::start(false);
    *s.ig.finder.profile_fails.lock().unwrap() = Some(Refusal::SignedOut);
    send_link(&mut s, "demo.person");
    let out = s.until("the prompt", |out| {
        has_text(out, "Sign in to Instagram to see this profile's posts.")
    });
    *s.ig.finder.profile_fails.lock().unwrap() = None;
    s.click_on(&out, "Sign in to Instagram");
    s.until("the profile", |out| has(out, "Demo Person"));
    assert_eq!(s.ig.sign_in.opened_at.lock().unwrap().len(), 1);
}

#[test]
fn a_sign_in_that_cant_open_says_why() {
    let mut s = Shell::start(false);
    *s.ig.finder.profile_fails.lock().unwrap() = Some(Refusal::SignedOut);
    *s.ig.sign_in.answer.lock().unwrap() = Some(Err(NO_BROWSER.into()));
    send_link(&mut s, "demo.person");
    let out = s.until("the prompt", |out| {
        has_text(out, "Sign in to Instagram to see this profile's posts.")
    });
    s.click_on(&out, "Sign in to Instagram");
    s.until("why", |out| has_text(out, NO_BROWSER));
}

#[test]
fn the_save_options_start_from_what_the_last_backup_chose() {
    let mut s = Shell::start(false);
    let options = ProfileSaveOptions {
        posts: false,
        highlights: true,
        tagged: true,
        photos: false,
        videos: true,
    };
    s.run(move |core| async move {
        core.update_settings(serde_json::json!({ "instagramSave": options }))
            .await
    });
    open(&mut s, "demo.person");
    let out = s.frame(vec![]);
    s.click_on(&out, "Back up this profile");
    let out = s.until("the dialog", |out| has(out, "Back up @demo.person"));
    assert_eq!(nodes(&out, "Posts").last().unwrap().toggled, Some(false));
    assert_eq!(
        nodes(&out, "Highlights").last().unwrap().toggled,
        Some(true)
    );
    assert_eq!(top(&out, "Photos").toggled, Some(false));
    assert_eq!(top(&out, "Videos").toggled, Some(true));
}
