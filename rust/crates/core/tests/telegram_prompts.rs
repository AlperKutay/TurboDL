//! The profile and list prompts (TS `test/telegram/prompts.test.ts`).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use turbodl_core::instagram::options::{ProfileSaveOptions, save_options_problem};
use turbodl_core::instagram::profile_list::ListWait;
use turbodl_core::telegram::prompts::{
    PROMPT_TTL_MS, PressOutcome, Prompt, Prompts, WAIT_PRESETS, prompt_keyboard, prompt_text,
};

const ALL: ProfileSaveOptions = ProfileSaveOptions {
    posts: true,
    highlights: true,
    tagged: true,
    photos: true,
    videos: true,
};

fn wait(min: u32, max: u32) -> ListWait {
    ListWait { min, max }
}

struct Clock(Arc<AtomicI64>);

impl Clock {
    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

fn make() -> (Prompts, Clock) {
    let now = Arc::new(AtomicI64::new(1_000));
    let read = now.clone();
    (
        Prompts::new(move || read.load(Ordering::SeqCst)),
        Clock(now),
    )
}

fn press(p: &mut Prompts, id: &str, key: &str) -> PressOutcome {
    p.press(&format!("p:{id}:{key}"))
}

fn labels(p: &Prompt) -> Vec<String> {
    prompt_keyboard(p)
        .into_iter()
        .flatten()
        .map(|b| b.text)
        .collect()
}

fn changed(out: PressOutcome) -> Prompt {
    match out {
        PressOutcome::Changed(p) => p,
        other => panic!("expected changed, got {other:?}"),
    }
}

fn options(p: &Prompt) -> ProfileSaveOptions {
    match p {
        Prompt::Profile(p) => p.options,
        Prompt::List(p) => p.options,
    }
}

#[test]
fn profile_prompt_starts_from_the_defaults() {
    let (mut prompts, _) = make();
    let p = Prompt::Profile(prompts.open_profile(
        "nasa",
        &ProfileSaveOptions {
            videos: false,
            ..ALL
        },
        true,
        None,
    ));
    assert_eq!(
        options(&p),
        ProfileSaveOptions {
            videos: false,
            ..ALL
        }
    );
    assert!(prompt_text(&p).contains("@nasa"));
    assert!(prompt_text(&p).contains("Signed in"));
    assert_eq!(
        prompt_text(&p),
        "@nasa — what should TurboDL save?\nSigned in."
    );
    let labels = labels(&p);
    for l in ["✓ Posts", "Videos", "Start", "Cancel"] {
        assert!(labels.contains(&l.to_string()), "{labels:?} lacks {l}");
    }
    assert!(!labels.contains(&"✓ Videos".to_string()));
    assert_eq!(
        labels,
        [
            "✓ Posts",
            "✓ Highlights",
            "✓ Tagged",
            "✓ Photos",
            "Videos",
            "Start",
            "Cancel"
        ]
    );
}

#[test]
fn names_the_signed_in_account_when_it_is_known() {
    let (mut prompts, _) = make();
    let p = Prompt::Profile(prompts.open_profile("nasa", &ALL, true, Some("me")));
    assert!(prompt_text(&p).contains("Signed in as @me."));
    let p = Prompt::Profile(prompts.open_profile("nasa", &ALL, true, None));
    assert!(prompt_text(&p).contains("Signed in."));
    let p = Prompt::List(prompts.open_list(
        "l",
        vec!["a".into()],
        vec![],
        &ALL,
        wait(1, 3),
        true,
        Some("me"),
    ));
    assert!(prompt_text(&p).contains("Signed in as @me."));
    let p = Prompt::List(prompts.open_list(
        "l",
        vec!["a".into()],
        vec![],
        &ALL,
        wait(1, 3),
        true,
        None,
    ));
    assert!(prompt_text(&p).contains("Signed in."));
}

#[test]
fn ids_differ_between_processes_so_a_stale_button_is_expired() {
    let mut a = Prompts::new(|| 0);
    let mut ids = std::collections::HashSet::new();
    for _ in 0..20 {
        let mut b = Prompts::new(|| 0);
        ids.insert(b.open_profile("x", &ALL, true, None).id);
    }
    assert!(ids.len() > 15);
    let old = a.open_profile("old", &ALL, true, None);
    for _ in 0..50 {
        let mut b = Prompts::new(|| 0);
        b.open_profile("new", &ALL, true, None);
        assert_eq!(
            b.press(&format!("p:{}:start", old.id)),
            PressOutcome::Expired
        );
    }
}

#[test]
fn opening_a_prompt_sweeps_the_expired_ones() {
    let (mut prompts, clock) = make();
    let old = prompts.open_profile("a", &ALL, true, None);
    clock.advance(PROMPT_TTL_MS + 60_000);
    let fresh = prompts.open_profile("b", &ALL, true, None);
    assert_eq!(press(&mut prompts, &old.id, "posts"), PressOutcome::Expired);
    assert!(matches!(
        press(&mut prompts, &fresh.id, "posts"),
        PressOutcome::Changed(_)
    ));
    assert_eq!(prompts.open_count(), 1);
}

#[test]
fn signed_out_tagged_starts_off_and_is_refused() {
    let (mut prompts, _) = make();
    let p = prompts.open_profile("nasa", &ALL, false, None);
    assert!(!p.options.tagged);
    assert!(prompt_text(&Prompt::Profile(p.clone())).contains("Tagged needs a sign-in."));
    assert_eq!(
        press(&mut prompts, &p.id, "tagged"),
        PressOutcome::Refused {
            toast: "Tagged needs a sign-in.".into()
        }
    );
}

#[test]
fn toggling_changes_the_keyboard() {
    let (mut prompts, _) = make();
    let p = prompts.open_profile("nasa", &ALL, true, None);
    let out = changed(press(&mut prompts, &p.id, "posts"));
    assert!(!options(&out).posts);
    let labels = labels(&out);
    assert!(labels.contains(&"Posts".to_string()));
    assert!(!labels.contains(&"✓ Posts".to_string()));
    let again = changed(press(&mut prompts, &p.id, "highlights"));
    let o = options(&again);
    assert!(!o.posts && !o.highlights);
    // signed in, Tagged toggles too
    let tagged = changed(press(&mut prompts, &p.id, "tagged"));
    assert!(!options(&tagged).tagged);
}

#[test]
fn start_with_nothing_to_save_is_refused_with_the_apps_text() {
    let (mut prompts, _) = make();
    let none = ProfileSaveOptions {
        posts: false,
        highlights: false,
        tagged: false,
        ..ALL
    };
    let p = prompts.open_profile("nasa", &none, true, None);
    assert_eq!(
        press(&mut prompts, &p.id, "start"),
        PressOutcome::Refused {
            toast: save_options_problem(&none).unwrap().into()
        }
    );
    assert!(matches!(
        press(&mut prompts, &p.id, "posts"),
        PressOutcome::Changed(_)
    ));
}

#[test]
fn start_and_cancel_remove_the_prompt() {
    let (mut prompts, _) = make();
    let a = prompts.open_profile("a", &ALL, true, None);
    let b = prompts.open_profile("b", &ALL, true, None);
    match press(&mut prompts, &a.id, "start") {
        PressOutcome::Start(Prompt::Profile(p)) => assert_eq!(p.name, "a"),
        other => panic!("expected start, got {other:?}"),
    }
    assert_eq!(press(&mut prompts, &a.id, "start"), PressOutcome::Expired);
    match press(&mut prompts, &b.id, "cancel") {
        PressOutcome::Cancel(Prompt::Profile(p)) => assert_eq!(p.name, "b"),
        other => panic!("expected cancel, got {other:?}"),
    }
    assert_eq!(press(&mut prompts, &b.id, "posts"), PressOutcome::Expired);
    assert_eq!(prompts.open_count(), 0);
}

#[test]
fn a_prompt_older_than_24_hours_is_expired() {
    let (mut prompts, clock) = make();
    let p = prompts.open_profile("a", &ALL, true, None);
    clock.advance(PROMPT_TTL_MS + 1);
    assert_eq!(press(&mut prompts, &p.id, "posts"), PressOutcome::Expired);
    assert_eq!(prompts.open_count(), 0);
}

#[test]
fn unknown_data_is_expired() {
    let (mut prompts, _) = make();
    let p = prompts.open_profile("a", &ALL, true, None);
    for d in [
        String::new(),
        "zzz".into(),
        "p:nope:posts".into(),
        format!("p:{}:bogus", p.id),
        format!("p:{}", p.id),
        "s:1".into(),
        format!("p:{}:POSTS", p.id),
        // `wait` belongs to list prompts only
        format!("p:{}:wait", p.id),
    ] {
        assert_eq!(prompts.press(&d), PressOutcome::Expired, "{d:?}");
    }
    // none of these took the prompt away
    assert!(matches!(
        press(&mut prompts, &p.id, "posts"),
        PressOutcome::Changed(_)
    ));
}

#[test]
fn the_wait_button_steps_through_the_settings_wait_and_the_presets_without_repeats() {
    let (mut prompts, _) = make();
    let p = prompts.open_list(
        "l",
        vec!["a".into(), "b".into()],
        vec!["bad line".into()],
        &ALL,
        wait(2, 5),
        true,
        None,
    );
    assert_eq!(
        p.waits,
        [
            wait(2, 5),
            wait(1, 3),
            wait(5, 10),
            wait(10, 20),
            wait(30, 60)
        ]
    );
    let mut seen = Vec::new();
    for _ in 0..p.waits.len() + 1 {
        let Prompt::List(l) = changed(press(&mut prompts, &p.id, "wait")) else {
            panic!("expected a list prompt");
        };
        seen.push(format!("{}-{}", l.wait.min, l.wait.max));
    }
    assert_eq!(seen, ["1-3", "5-10", "10-20", "30-60", "2-5", "1-3"]);
    assert_eq!(WAIT_PRESETS.len(), 5);
    assert_eq!(
        prompts
            .open_list("l", vec!["a".into()], vec![], &ALL, wait(7, 9), true, None)
            .waits
            .len(),
        6
    );
}

#[test]
fn list_prompt_text_and_start() {
    let (mut prompts, _) = make();
    let p = prompts.open_list(
        "mine",
        vec!["a".into(), "b".into(), "c".into()],
        vec!["x".into(), "y".into()],
        &ALL,
        wait(2, 5),
        false,
        None,
    );
    let t = prompt_text(&Prompt::List(p.clone()));
    assert!(t.contains("List: 3 profiles"));
    assert!(t.contains("2 lines weren't profiles"));
    assert!(t.contains("2–5"));
    assert_eq!(
        t,
        "List: 3 profiles\n2 lines weren't profiles: x, y\nSigned out: Tagged needs a sign-in.\nWait between profiles: 2–5 min"
    );
    match press(&mut prompts, &p.id, "start") {
        PressOutcome::Start(Prompt::List(l)) => {
            assert_eq!(l.list_name, "mine");
            assert_eq!(l.usernames, ["a", "b", "c"]);
        }
        other => panic!("expected start, got {other:?}"),
    }
}

#[test]
fn list_prompt_text_shows_five_skipped_lines_clipped() {
    let (mut prompts, _) = make();
    let skipped: Vec<String> = (0..7)
        .map(|i| {
            if i == 0 {
                "s".repeat(80)
            } else {
                format!("bad{i}")
            }
        })
        .collect();
    let p = prompts.open_list("l", vec!["a".into()], skipped, &ALL, wait(1, 3), true, None);
    assert_eq!(
        prompt_text(&Prompt::List(p.clone())),
        format!(
            "List: 1 profile\n7 lines weren't profiles: {}…, bad1, bad2, bad3, bad4, and 2 more\nSigned in.\nWait between profiles: 1–3 min",
            "s".repeat(59)
        )
    );
    let one = prompts.open_list(
        "l",
        vec!["a".into()],
        vec!["x".into()],
        &ALL,
        wait(1, 3),
        true,
        None,
    );
    assert!(prompt_text(&Prompt::List(one.clone())).contains("\n1 line wasn't a profile: x\n"));
    let datas: Vec<String> = prompt_keyboard(&Prompt::List(one.clone()))
        .into_iter()
        .flatten()
        .map(|b| format!("{}={}", b.text, b.callback_data))
        .collect();
    let id = &one.id;
    assert_eq!(
        datas,
        [
            format!("✓ Posts=p:{id}:posts"),
            format!("✓ Highlights=p:{id}:highlights"),
            format!("✓ Tagged=p:{id}:tagged"),
            format!("✓ Photos=p:{id}:photos"),
            format!("✓ Videos=p:{id}:videos"),
            format!("Wait 1–3 min=p:{id}:wait"),
            format!("Start=p:{id}:start"),
            format!("Cancel=p:{id}:cancel"),
        ]
    );
}

#[test]
fn prompt_callback_data_fits_in_64_bytes() {
    let (mut prompts, _) = make();
    let mut last = prompts.open_profile("a", &ALL, true, None);
    for _ in 0..5000 {
        last = prompts.open_profile("a", &ALL, true, None);
    }
    let list = prompts.open_list("l", vec!["a".into()], vec![], &ALL, wait(1, 2), true, None);
    for p in [Prompt::Profile(last.clone()), Prompt::List(list.clone())] {
        for b in prompt_keyboard(&p).into_iter().flatten() {
            assert!(b.callback_data.len() <= 64);
        }
    }
    assert_ne!(last.id, list.id);
}
