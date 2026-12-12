//! Instagram → Profiles (`ProfilesView.tsx`) run headless in the main window against a real `AppCore` and the demo:
//! a profile opened by link or username (and left with "All profiles", its page closed), the profiles backed up so
//! far, newest run first, removed after asking, and the profile open kept across sections.

mod ig_shell;

use std::time::{Duration, Instant};

use eframe::egui::{Event, FullOutput, Key, Rect, Vec2};
use ig_shell::{Shell, has, has_text, nodes, top};
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};

const FIELD: &str = "Profile link or @username";
const NONE_YET: &str = "Profiles you back up are listed here.";
const ASK_REMOVE: &str = "Remove from the list? Its files stay; a later backup starts over.";

/// A profile's own posts alone (TS `POSTS_ONLY`).
const POSTS_ONLY: ProfileSaveOptions = ProfileSaveOptions {
    highlights: false,
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};

/// Shows Profiles from the sidebar.
fn profiles(s: &mut Shell) -> FullOutput {
    let out = s.frame(vec![]);
    s.click_on(&out, "Profiles");
    s.frame(vec![])
}

/// Backs `username` up (its posts) through the app and waits for its job to end.
fn back_up(s: &Shell, username: &str) {
    let name = username.to_string();
    let started =
        s.run(move |core| async move { core.start_profile_backup(&name, POSTS_ONLY).await });
    assert!(started.is_ok(), "{started:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !s
        .core
        .instagram_jobs()
        .first()
        .is_some_and(|j| j.state.is_ended() && j.url.contains(username))
    {
        assert!(Instant::now() < deadline, "{username}'s backup within 10 s");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A backed-up profile's row: the widest node named after it (the row; its @name label is inside it).
fn row_of(out: &FullOutput, username: &str) -> Rect {
    nodes(out, &format!("@{username}"))
        .into_iter()
        .map(|n| n.rect)
        .max_by(|a, b| a.width().total_cmp(&b.width()))
        .unwrap_or_else(|| panic!("no row of @{username}"))
}

/// The Remove beside `row`.
fn remove_beside(out: &FullOutput, row: Rect) -> Rect {
    nodes(out, "Remove")
        .into_iter()
        .map(|n| n.rect)
        .find(|r| r.center().y > row.min.y && r.center().y < row.max.y && r.min.x > row.max.x)
        .unwrap_or_else(|| panic!("no Remove beside {row:?}"))
}

/// Types `text` into the field.
fn type_in_field(s: &mut Shell, out: &FullOutput, text: &str) -> FullOutput {
    s.click(top(out, FIELD).rect.center());
    s.type_text(text)
}

/// The value the field holds.
fn field_value(out: &FullOutput) -> Option<String> {
    nodes(out, FIELD)
        .into_iter()
        .find_map(|n| n.value)
        .filter(|v| v != FIELD)
}

/// `e.saved.toLocaleString()` and `new Date(e.lastRun).toLocaleDateString()`: the count grouped, the day as the
/// app's other dates show it, in the given zone.
#[test]
fn an_entrys_line_says_how_much_was_saved_and_on_which_day() {
    use chrono::{FixedOffset, TimeZone};
    use turbodl_app::ui::instagram::profiles_view::{entry_line, local_day_in};
    use turbodl_core::instagram::profile_index::ProfileEntry;
    // 2026-03-05 23:30 UTC: already the 6th two hours east
    let at = chrono::Utc
        .with_ymd_and_hms(2026, 3, 5, 23, 30, 0)
        .unwrap()
        .timestamp_millis();
    assert_eq!(
        local_day_in(at, &FixedOffset::east_opt(0).unwrap()),
        "05/03/2026"
    );
    assert_eq!(
        local_day_in(at, &FixedOffset::east_opt(2 * 3600).unwrap()),
        "06/03/2026"
    );
    let entry = ProfileEntry {
        id: "1".into(),
        username: "a".into(),
        full_name: "A".into(),
        picture: None,
        last_run: at,
        saved: 12345,
    };
    let day = local_day_in(at, &chrono::Local);
    assert_eq!(
        entry_line(&entry),
        format!("12,345 saved · last backup {day}")
    );
}

#[test]
fn profiles_opens_a_profile_by_link_or_username_and_all_profiles_lets_it_go() {
    let mut s = Shell::start(false);
    profiles(&mut s);
    let out = s.until("the empty list", |out| has(out, NONE_YET));
    assert_eq!(top(&out, "Profiles").toggled, Some(true));
    assert!(has(&out, FIELD));
    s.click_on(&out, "Open");
    let out = s.frame(vec![]);
    assert!(has(&out, "Enter a profile link or a username."));
    let out = type_in_field(&mut s, &out, "https://www.instagram.com/demo.plain/");
    s.click_on(&out, "Open");
    let out = s.until("the profile", |out| has(out, "Demo Plain"));
    assert!(!has(&out, "Enter a profile link or a username."));
    assert!(!has(&out, NONE_YET));
    s.click_on(&out, "All profiles");
    let out = s.until("the list again", |out| has(out, NONE_YET));
    assert!(!has(&out, "Demo Plain"));
    let closed = s.ig.finder.closed.clone();
    s.until("its page closed", |_| {
        closed.lock().unwrap().contains(&"demo.plain".to_string())
    });
    // @name, any case, Enter in the field
    let out = s.frame(vec![]);
    type_in_field(&mut s, &out, "@Demo.Person");
    s.key(Key::Enter);
    s.until("the other profile", |out| has(out, "Demo Person"));
}

#[test]
fn backed_up_profiles_are_listed_newest_run_first_and_removed_after_asking() {
    let mut s = Shell::start(false);
    back_up(&s, "demo.plain");
    back_up(&s, "demo.person");
    let entries = s.run(|core| async move { core.instagram_profiles().await });
    assert_eq!(entries.len(), 2);
    profiles(&mut s);
    let out = s.until("both profiles", |out| {
        has(out, "@demo.person") && has(out, "@demo.plain")
    });
    assert!(!has(&out, NONE_YET));
    assert!(has(&out, "Demo Plain"));
    // newest run first
    assert!(top(&out, "@demo.person").rect.min.y < top(&out, "@demo.plain").rect.min.y);
    let plain = entries.iter().find(|e| e.username == "demo.plain").unwrap();
    let day = chrono::DateTime::from_timestamp_millis(plain.last_run)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%d/%m/%Y");
    let line = top(&out, &format!("3 saved · last backup {day}")).rect;
    // the row reads left to right: the names, then the line at its right end, both inside the window
    let names = nodes(&out, "@demo.plain")
        .into_iter()
        .map(|n| n.rect)
        .min_by(|a, b| a.width().total_cmp(&b.width()))
        .unwrap();
    assert!(names.min.x > 300.0, "names at {names:?}");
    assert!(
        line.min.x > names.max.x,
        "line at {line:?}, names at {names:?}"
    );
    // the rows line up, each Remove centred beside its row
    let (person, plain) = (row_of(&out, "demo.person"), row_of(&out, "demo.plain"));
    assert!(
        (person.min.x - plain.min.x).abs() < 0.5,
        "{person:?} {plain:?}"
    );
    assert!(
        (person.max.x - plain.max.x).abs() < 0.5,
        "{person:?} {plain:?}"
    );
    for row in [person, plain] {
        let remove = remove_beside(&out, row);
        assert!(
            (remove.center().y - row.center().y).abs() < 1.5,
            "{remove:?} beside {row:?}"
        );
        assert!(remove.min.x > row.max.x, "{remove:?} beside {row:?}");
    }
    // demo.person's Remove asks first; Cancel leaves it
    let remove = |out: &FullOutput| remove_beside(out, row_of(out, "demo.person")).center();
    s.click(remove(&out));
    let out = s.frame(vec![]);
    assert!(has_text(&out, ASK_REMOVE));
    // the question sits beside its row, which keeps its place and at least half the room
    let asking = row_of(&out, "demo.person");
    assert!((asking.min.x - person.min.x).abs() < 0.5, "{asking:?}");
    assert!(
        asking.width() >= person.width() / 2.0,
        "{asking:?} from {person:?}"
    );
    let question = top(&out, ASK_REMOVE).rect;
    assert!(
        question.min.x > asking.max.x,
        "{question:?} beside {asking:?}"
    );
    assert!(question.max.x <= 1120.0, "{question:?}");
    assert!(
        (question.center().y - asking.center().y).abs() < asking.height() / 2.0,
        "{question:?} beside {asking:?}"
    );
    assert_eq!(row_of(&out, "demo.plain"), plain, "the other row stays");
    // a wide window: the question and its links on one line, centred on the row
    s.size = Vec2::new(1500.0, 700.0);
    s.frame(vec![]);
    let out = s.frame(vec![]);
    let wide = row_of(&out, "demo.person");
    assert!((wide.min.x - person.min.x).abs() < 0.5, "{wide:?}");
    let question = top(&out, ASK_REMOVE).rect;
    assert!(question.height() < 20.0, "one line: {question:?}");
    assert!(question.min.x > wide.max.x, "{question:?} beside {wide:?}");
    let links = [remove_beside(&out, wide), top(&out, "Cancel").rect];
    for link in [question].iter().chain(&links) {
        assert!(
            (link.center().y - wide.center().y).abs() < 1.5,
            "{link:?} beside {wide:?}"
        );
        assert!(link.max.x <= 1500.0, "{link:?}");
    }
    assert!(
        links[0].min.x > question.max.x,
        "{links:?} after {question:?}"
    );
    assert!(links[1].min.x > links[0].max.x, "{links:?}");
    // a narrow window: the question wraps rather than squeeze the row
    s.size = Vec2::new(760.0, 700.0);
    s.frame(vec![]);
    let out = s.frame(vec![]);
    let narrow = row_of(&out, "demo.person");
    let room = row_of(&out, "demo.plain").width()
        + remove_beside(&out, row_of(&out, "demo.plain")).width();
    assert!(narrow.width() >= room / 2.0, "{narrow:?} of {room}");
    let question = top(&out, ASK_REMOVE).rect;
    assert!(
        question.min.x > narrow.max.x && question.max.x <= 760.0,
        "{question:?}"
    );
    assert!(question.height() > 20.0, "wrapped: {question:?}");
    s.size = Vec2::new(1120.0, 700.0);
    s.frame(vec![]);
    let out = s.frame(vec![]);
    s.click_on(&out, "Cancel");
    let out = s.frame(vec![]);
    assert!(!has_text(&out, ASK_REMOVE));
    assert!(has(&out, "@demo.person"));
    s.click(remove(&out));
    let out = s.frame(vec![]);
    s.click(remove(&out));
    let out = s.until("demo.person gone", |out| !has(out, "@demo.person"));
    assert!(has(&out, "@demo.plain"));
    let left = s.run(|core| async move { core.instagram_profiles().await });
    assert_eq!(
        left.iter().map(|e| e.username.as_str()).collect::<Vec<_>>(),
        ["demo.plain"]
    );
    // a row opens its profile
    s.click_on(&out, "@demo.plain");
    s.until("the profile", |out| {
        has(out, "All profiles") && has(out, "Demo Plain")
    });
}

#[test]
fn the_profile_open_stays_across_sections() {
    let mut s = Shell::start(false);
    s.frame(vec![]);
    s.run(|core| async move {
        core.add_url("https://www.instagram.com/demo.person/".into())
            .await
    })
    .unwrap();
    let out = s.until("the profile", |out| has(out, "Demo Person"));
    s.click_on(&out, "All downloads");
    let out = s.frame(vec![]);
    assert!(!has(&out, "Demo Person"));
    s.click_on(&out, "Profiles");
    s.until("the profile again", |out| has(out, "Demo Person"));
    // another profile's link shows that one
    s.run(|core| async move {
        core.add_url("https://www.instagram.com/demo.plain/".into())
            .await
    })
    .unwrap();
    let out = s.until("the other profile", |out| has(out, "Demo Plain"));
    assert!(!has(&out, "Demo Person"));
}

#[test]
fn a_link_pasted_into_the_field_goes_into_it_not_into_add_url() {
    let mut s = Shell::start(false);
    let out = profiles(&mut s);
    s.click(top(&out, FIELD).rect.center());
    let pasted = s.frame(vec![Event::Paste(
        "https://www.instagram.com/demo.plain/".into(),
    )]);
    // Add URL's dialog (its field) never opened, nor did the link it would have sent
    assert!(!has(&pasted, "Download address"));
    for _ in 0..10 {
        let out = s.frame(vec![]);
        assert!(!has(&out, "Download address"));
        assert!(!has(&out, "All profiles"), "no profile opened");
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = s.frame(vec![]);
    assert_eq!(
        field_value(&out).as_deref(),
        Some("https://www.instagram.com/demo.plain/")
    );
}
