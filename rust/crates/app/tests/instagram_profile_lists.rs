//! The profile list on the Profiles screen (`ProfileListDialog.tsx`, `ProfileListPanel.tsx`, the banner of
//! `ProfilesView.tsx`) run headless in the main window against a real `AppCore` and the demo: a .txt chosen through
//! an injected open dialog and read by the app, what keeps the list from starting, the list started with its wait and
//! what it saves remembered, its panel (Stop, Continue, Close, a row per profile), the line leading back to it from a
//! profile; and the panel drawn on its own for the states the demo doesn't reach.

mod ig_shell;

use std::time::Duration;

use eframe::egui::{
    self, Event, FullOutput, Key, Modifiers, Pos2, RawInput, Rect, Vec2, ViewportId,
};
use ig_shell::{Shell, has, has_text, nodes, top};
use turbodl_app::ui::instagram::list_panel::ListPanel;
use turbodl_app::ui::instagram::save_options::SIGNED_OUT_PACE;
use turbodl_core::instagram::options::DEFAULT_SAVE_OPTIONS;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};

const TITLE: &str = "Back up a list";
const ONE_PER_LINE: &str = "One profile per line: a link, @name or name.";
const WAIT_PROBLEM: &str = "Waits are whole minutes from 0 to 1440, the most at least the least.";
const NO_PART: &str = "Pick at least one of posts, highlights and tagged posts.";
const UNFINISHED: &str = "Close the list that is there first.";

/// Shows Profiles from the sidebar.
fn profiles(s: &mut Shell) -> FullOutput {
    let out = s.frame(vec![]);
    s.click_on(&out, "Profiles");
    s.until("Profiles", |out| has(out, "Back up a list…"))
}

/// A frame after the one that changed a dialog: it sizes itself from the frame before.
fn settled(s: &mut Shell) -> FullOutput {
    s.frame(vec![]);
    s.frame(vec![])
}

/// Writes a list's file in the test's folder and has the open dialog answer it.
fn list_file(s: &Shell, name: &str, text: &str) {
    let path = s.root.path().join(name);
    std::fs::write(&path, text).unwrap();
    *s.list_file.lock().unwrap() = Some(path);
}

/// Replaces what the field named `name` holds with `text`.
fn retype(s: &mut Shell, name: &str, text: &str) -> FullOutput {
    let out = settled(s);
    s.click(top(&out, name).rect.center());
    s.frame(vec![Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }]);
    s.type_text(text);
    settled(s)
}

/// The value of the field named `name`.
fn value(out: &FullOutput, name: &str) -> Option<String> {
    nodes(out, name).into_iter().find_map(|n| n.value)
}

/// Opens the dialog, chooses the list's file and waits for it to be read.
fn dialog_with(s: &mut Shell, summary: &str) -> FullOutput {
    let out = profiles(s);
    s.click_on(&out, "Back up a list…");
    let out = s.until("the dialog", |out| has(out, TITLE));
    s.click_on(&out, "Choose a .txt file…");
    s.until("the file read", |out| has(out, summary))
}

/// Starts a list of demo.plain and demo.person, posts only, no wait; the first file of its first backup held.
fn start_two(s: &mut Shell) -> FullOutput {
    list_file(s, "list.txt", "demo.plain\n@demo.person\n");
    dialog_with(s, "list.txt · 2 profiles");
    retype(s, "At least", "0");
    let out = retype(s, "At most", "0");
    s.click(top(&out, "Highlights").rect.center());
    let out = settled(s);
    s.click(top(&out, "Tagged").rect.center());
    let out = settled(s);
    s.ig.cdn.gate.hold();
    s.click_on(&out, "Start");
    s.until("the list running", |out| {
        !has(out, TITLE) && has_text(out, "Backing up @demo.plain")
    })
}

#[test]
fn a_lists_txt_is_read_and_what_keeps_it_from_starting_is_said() {
    let mut s = Shell::start(false);
    list_file(&s, "list.csv", "demo.plain\n");
    let out = profiles(&mut s);
    s.click_on(&out, "Back up a list…");
    let out = s.until("the dialog", |out| has(out, TITLE));
    assert!(has(&out, ONE_PER_LINE));
    assert!(top(&out, "Start").disabled, "no file yet");
    // the last list's wait (the settings' default)
    assert_eq!(value(&out, "At least").as_deref(), Some("2"));
    assert_eq!(value(&out, "At most").as_deref(), Some("5"));
    assert!(!has_text(&out, SIGNED_OUT_PACE), "signed in");
    // a wrong wait says so before any file is chosen
    let out = retype(&mut s, "At least", "9");
    assert!(has(&out, WAIT_PROBLEM));
    let out = retype(&mut s, "At least", "2");
    assert!(!has(&out, WAIT_PROBLEM));
    s.click_on(&out, "Choose a .txt file…");
    s.until("why not", |out| {
        has(out, "A list of profiles is a .txt file.")
    });
    assert_eq!(
        s.list_file_asked.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    list_file(&s, "list.txt", "demo.plain\nnot a profile!\n@demo.person\n");
    let out = s.frame(vec![]);
    s.click_on(&out, "Choose a .txt file…");
    let out = s.until("the file read", |out| has(out, "list.txt · 2 profiles"));
    assert!(!has(&out, "A list of profiles is a .txt file."));
    assert!(has(&out, "@demo.plain, @demo.person"));
    assert!(has_text(&out, "Line 2 isn't a profile: not a profile!"));
    assert!(!top(&out, "Start").disabled);
    // the wait
    let out = retype(&mut s, "At least", "9");
    assert!(has(&out, WAIT_PROBLEM));
    assert!(top(&out, "Start").disabled);
    assert!(!has(&out, NO_PART), "one problem at a time");
    let out = retype(&mut s, "At least", "1.5");
    assert!(has(&out, WAIT_PROBLEM));
    let out = retype(&mut s, "At least", "0");
    assert!(!has(&out, WAIT_PROBLEM));
    assert!(!top(&out, "Start").disabled);
    // what it saves
    for part in ["Posts", "Highlights", "Tagged"] {
        let out = settled(&mut s);
        s.click(top(&out, part).rect.center());
    }
    let out = settled(&mut s);
    assert!(has(&out, NO_PART));
    assert!(top(&out, "Start").disabled);
    s.click(top(&out, "Posts").rect.center());
    let out = settled(&mut s);
    assert!(!has(&out, NO_PART));
    s.click_on(&out, "Cancel");
    let out = settled(&mut s);
    assert!(!has(&out, TITLE));
    assert_eq!(s.core.snapshot().profile_list, None);
}

#[test]
fn signed_out_the_dialog_says_how_slow_it_is_and_keeps_tagged_off() {
    let mut s = Shell::start(true);
    list_file(&s, "list.txt", "demo.public\n");
    dialog_with(&mut s, "list.txt · 1 profile");
    let out = settled(&mut s);
    assert!(has(&out, SIGNED_OUT_PACE));
    let tagged = top(&out, "Tagged");
    assert_eq!((tagged.toggled, tagged.disabled), (Some(false), true));
    // signed in from the dialog: Tagged can be ticked, the pace goes
    s.click_on(&out, "Sign in");
    let out = s.until("signed in", |out| !has(out, SIGNED_OUT_PACE));
    let tagged = top(&out, "Tagged");
    assert_eq!((tagged.toggled, tagged.disabled), (Some(true), false));
}

#[test]
fn a_list_starts_runs_in_its_panel_stops_continues_finishes_and_closes() {
    let mut s = Shell::start(false);
    let out = start_two(&mut s);
    // its first row starts an instant after Start: nothing about it is an error
    assert!(has(&out, "list.txt · 1 of 2"));
    assert!(!has_text(&out, "Stopped"));
    assert!(has(&out, "· @demo.person — waiting"));
    assert!(has(&out, "Stop"));
    // what it waits and saves is what the next list starts with
    let settings = s.core.snapshot().settings;
    assert_eq!((settings.list_wait.min, settings.list_wait.max), (0, 0));
    let save = settings.instagram_save;
    assert_eq!(
        (save.posts, save.highlights, save.tagged),
        (true, false, false)
    );
    // one list at a time
    s.click_on(&out, "Back up a list…");
    let out = s.frame(vec![]);
    assert!(has(&out, UNFINISHED));
    assert!(!has(&out, TITLE));
    s.click_on(&out, "Stop");
    let out = s.until("stopped", |out| has(out, "Stopped"));
    assert!(!has(&out, "Stop"));
    assert!(has(&out, "Continue"));
    assert!(has(&out, "Close"));
    s.ig.cdn.gate.open();
    s.click_on(&out, "Continue");
    let out = s.until("finished", |out| {
        has(out, "Finished: 2 backed up, 0 skipped")
    });
    assert!(has_text(&out, "✓ @demo.plain — "));
    assert!(has_text(&out, "✓ @demo.person — "));
    // the profiles joined the list below as their backups ended
    s.until("the backed-up profiles", |out| {
        has(out, "@demo.plain") && has(out, "@demo.person")
    });
    let out = s.frame(vec![]);
    s.click_on(&out, "Close");
    s.until("the panel gone", |out| !has(out, "list.txt · 2 of 2"));
    assert_eq!(s.core.snapshot().profile_list, None);
}

#[test]
fn the_wait_between_profiles_counts_down_and_stop_ends_it() {
    let mut s = Shell::start(false);
    list_file(&s, "list.txt", "demo.plain\n@demo.person\n");
    dialog_with(&mut s, "list.txt · 2 profiles");
    retype(&mut s, "At least", "1");
    let out = retype(&mut s, "At most", "1");
    s.click_on(&out, "Start");
    let out = s.until("the wait", |out| has_text(out, "Next profile in 0:"));
    assert!(has_text(&out, "✓ @demo.plain — "));
    assert!(has(&out, "list.txt · 2 of 2"));
    s.click_on(&out, "Stop");
    let out = s.until("stopped", |out| has(out, "Stopped"));
    assert!(has(&out, "· @demo.person — waiting"));
}

#[test]
fn a_row_opens_its_profile_and_the_banner_leads_back_to_the_list() {
    let mut s = Shell::start(false);
    let out = start_two(&mut s);
    s.click_on(&out, "· @demo.person — waiting");
    let out = s.until("the profile", |out| has(out, "Demo Person"));
    let banner = "List: 1 of 2 — @demo.plain";
    assert!(has(&out, banner));
    s.click_on(&out, banner);
    let out = s.until("the list again", |out| has(out, "list.txt · 1 of 2"));
    assert!(!has(&out, "Demo Person"));
    let closed = s.ig.finder.closed.clone();
    s.until("the profile's page closed", |_| {
        closed.lock().unwrap().contains(&"demo.person".to_string())
    });
}

// --- the panel on its own ---

fn row(username: &str, state: ListRowState) -> ProfileListRow {
    ProfileListRow {
        username: username.into(),
        state,
        note: None,
        files: None,
        fetched: None,
    }
}

fn view(state: ListState, rows: Vec<ProfileListRow>) -> ProfileListView {
    ProfileListView {
        name: "list.txt".into(),
        rows,
        index: 0,
        state,
        next_at: None,
        message: None,
        options: DEFAULT_SAVE_OPTIONS,
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    }
}

/// One frame of the panel alone in a 900×600 window, as `list` stands at `now`.
fn draw(list: &ProfileListView, now: i64) -> FullOutput {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx.set_fonts(turbodl_app::ui::fonts::bundled());
    turbodl_app::ui::theme::install(&ctx);
    let panel = ListPanel::default();
    let mut out = None;
    // a new context asks for frames of its own at first: the last of a few says what the panel asked for
    for _ in 0..5 {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
            ..Default::default()
        };
        let mut frame = ctx.run_ui(input, |ui| {
            panel.draw(ui, list, None, now);
        });
        frame.textures_delta.clear();
        out = Some(frame);
    }
    out.unwrap()
}

#[test]
fn the_panel_draws_a_list_whose_first_row_is_about_to_start_as_running() {
    let list = view(
        ListState::Running,
        vec![
            row("a", ListRowState::Waiting),
            row("b", ListRowState::Waiting),
        ],
    );
    let out = draw(&list, 0);
    assert!(has(&out, "list.txt · 1 of 2"));
    assert!(has(&out, "Backing up @a"));
    assert!(has(&out, "· @a — waiting"));
    assert!(!top(&out, "Stop").disabled);
    for absent in ["Continue", "Close", "Sign in"] {
        assert!(!has(&out, absent), "{absent}");
    }
}

#[test]
fn signed_out_the_panel_offers_sign_in_continue_and_close_in_that_order() {
    let list = view(
        ListState::SignedOut,
        vec![
            row("a", ListRowState::Done),
            row("b", ListRowState::Waiting),
        ],
    );
    let out = draw(&list, 0);
    assert!(has(
        &out,
        "Instagram signed TurboDL out. Sign in, then continue."
    ));
    assert!(!has(&out, "Stop"));
    let x = |name| top(&out, name).rect.min.x;
    assert!(x("Sign in") < x("Continue"));
    assert!(x("Continue") < x("Close"));
}

#[test]
fn the_wait_counts_down_a_frame_each_second() {
    let mut list = view(
        ListState::Waiting,
        vec![
            row("a", ListRowState::Done),
            row("b", ListRowState::Waiting),
        ],
    );
    list.index = 1;
    list.next_at = Some(100_000 + 65_000);
    let out = draw(&list, 100_000);
    assert!(has(&out, "Next profile in 1:05"));
    let delay = out.viewport_output[&ViewportId::ROOT].repaint_delay;
    assert!(delay <= Duration::from_secs(1), "{delay:?}");
    // nothing counts down: no frame asked for
    list.state = ListState::Stopped;
    let out = draw(&list, 100_000);
    assert!(has(&out, "Stopped"));
    let delay = out.viewport_output[&ViewportId::ROOT].repaint_delay;
    assert!(delay > Duration::from_secs(60), "{delay:?}");
}
