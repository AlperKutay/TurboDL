//! Profile lists (TS `packages/shared/src/instagram/profile-list.test.ts`), and the texts list outcomes match on.

use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::options::DEFAULT_SAVE_OPTIONS;
use turbodl_core::instagram::profile_list::{
    DEFAULT_LIST_WAIT, InvalidLine, ListProgress, ListRowState, ListState, ListWait,
    PROFILE_LIST_MAX, ParsedProfileList, ProfileListRow, ProfileListView, SLOW_DOWN_WAIT_MINUTES,
    parse_profile_list, wait_problem,
};
use turbodl_core::instagram::texts::{is_plan_warning, profile_showed_nothing};

const MESSAGE: &str = "Waits are whole minutes from 0 to 1440, the most at least the least.";

fn invalid(line: usize, text: &str) -> InvalidLine {
    InvalidLine {
        line,
        text: text.into(),
    }
}

#[test]
fn reads_every_way_a_profile_can_be_written() {
    let text = "\u{feff}nasa\r\n@NatGeo\r\n\r\n# a comment\r\nhttps://www.instagram.com/iremyigtt/?igsh=x\r\nhttps://instagram.com/natgeo/reels/\r\nNASA\r\n";
    assert_eq!(
        parse_profile_list(text),
        ParsedProfileList {
            usernames: vec!["nasa".into(), "natgeo".into(), "iremyigtt".into()],
            invalid: vec![],
            too_many: false,
        }
    );
}

#[test]
fn keeps_the_1_based_line_numbers_of_lines_it_cannot_read() {
    let parsed = parse_profile_list("ok\nnot a name!\nhttps://www.instagram.com/p/C1/\n");
    assert_eq!(parsed.usernames, vec!["ok"]);
    assert_eq!(
        parsed.invalid,
        vec![
            invalid(2, "not a name!"),
            invalid(3, "https://www.instagram.com/p/C1/")
        ]
    );
}

#[test]
fn splits_on_a_lone_cr_and_skips_indented_comments() {
    assert_eq!(
        parse_profile_list("a\rb\n   # c\n  d  ").usernames,
        vec!["a", "b", "d"]
    );
}

#[test]
fn counts_lines_as_split_on_crlf_cr_and_lf_alike() {
    let parsed = parse_profile_list("a\r\n\r!x\n\n?y");
    assert_eq!(parsed.invalid, vec![invalid(3, "!x"), invalid(5, "?y")]);
}

#[test]
fn flags_more_than_the_maximum_of_distinct_names() {
    let names = |count: usize| {
        (0..count)
            .map(|i| format!("user{i}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(PROFILE_LIST_MAX, 1000);
    assert!(!parse_profile_list(&names(1000)).too_many);
    assert!(parse_profile_list(&names(1001)).too_many);
    assert!(!parse_profile_list(&format!("{}\nUSER0", names(1000))).too_many);
}

#[test]
fn accepts_whole_minutes_from_0_to_1440_with_the_most_at_least_the_least() {
    assert_eq!(DEFAULT_LIST_WAIT, ListWait { min: 2, max: 5 });
    assert_eq!(SLOW_DOWN_WAIT_MINUTES, 15);
    let w = |min: f64, max: f64| wait_problem(&Json::Number(min), &Json::Number(max));
    assert_eq!(w(0.0, 0.0), None);
    assert_eq!(w(2.0, 5.0), None);
    assert_eq!(w(1440.0, 1440.0), None);
    assert_eq!(DEFAULT_LIST_WAIT.problem(), None);
}

#[test]
fn refuses_everything_else() {
    let number = Json::Number;
    for (min, max) in [
        (number(5.0), number(2.0)),
        (number(-1.0), number(3.0)),
        (number(1.5), number(3.0)),
        (number(0.0), number(1441.0)),
        (Json::String("2".into()), number(5.0)),
        (number(2.0), Json::Null),
        (number(f64::NAN), number(3.0)),
    ] {
        assert_eq!(wait_problem(&min, &max), Some(MESSAGE), "{min:?} {max:?}");
    }
    assert_eq!(ListWait { min: 5, max: 2 }.problem(), Some(MESSAGE));
    assert_eq!(ListWait { min: 0, max: 1441 }.problem(), Some(MESSAGE));
}

#[test]
fn serializes_list_types_as_the_typescript_shapes() {
    let view = ProfileListView {
        name: "list.txt".into(),
        rows: vec![
            ProfileListRow {
                username: "a".into(),
                state: ListRowState::Done,
                note: None,
                files: Some(4),
                fetched: Some(2),
            },
            ProfileListRow {
                username: "b".into(),
                state: ListRowState::Running,
                note: None,
                files: None,
                fetched: None,
            },
            ProfileListRow {
                username: "c".into(),
                state: ListRowState::Skipped,
                note: Some("why".into()),
                files: None,
                fetched: None,
            },
        ],
        index: 1,
        state: ListState::SlowedDown,
        next_at: Some(1_790_000_000_000),
        message: Some("m".into()),
        options: DEFAULT_SAVE_OPTIONS,
        wait: DEFAULT_LIST_WAIT,
        progress: Some(ListProgress {
            done: 1,
            total: Some(3),
            note: None,
        }),
    };
    let text = r#"{"name":"list.txt","rows":[{"username":"a","state":"done","files":4,"fetched":2},{"username":"b","state":"running"},{"username":"c","state":"skipped","note":"why"}],"index":1,"state":"slowedDown","nextAt":1790000000000,"message":"m","options":{"posts":true,"highlights":true,"tagged":true,"photos":true,"videos":true},"wait":{"min":2,"max":5},"progress":{"done":1,"total":3}}"#;
    assert_eq!(serde_json::to_string(&view).unwrap(), text);
    assert_eq!(serde_json::from_str::<ProfileListView>(text).unwrap(), view);
    for (state, name) in [
        (ListState::Running, "running"),
        (ListState::Waiting, "waiting"),
        (ListState::Stopped, "stopped"),
        (ListState::SignedOut, "signedOut"),
        (ListState::RateLimited, "rateLimited"),
        (ListState::Finished, "finished"),
    ] {
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            format!("\"{name}\"")
        );
    }
    assert_eq!(
        serde_json::to_string(&ListRowState::Waiting).unwrap(),
        r#""waiting""#
    );
    assert_eq!(
        serde_json::to_string(&ListRowState::Failed).unwrap(),
        r#""failed""#
    );
    let parsed = ParsedProfileList {
        usernames: vec!["a".into()],
        invalid: vec![invalid(2, "x")],
        too_many: true,
    };
    assert_eq!(
        serde_json::to_string(&parsed).unwrap(),
        r#"{"usernames":["a"],"invalid":[{"line":2,"text":"x"}],"tooMany":true}"#
    );
}

#[test]
fn names_a_profile_instagram_showed_nothing_for_word_for_word() {
    assert_eq!(
        profile_showed_nothing("sample.user"),
        "Instagram showed nothing for @sample.user: it may not exist, or the page was too slow."
    );
}

#[test]
fn knows_a_backups_plan_warning_by_how_it_starts() {
    assert!(is_plan_warning("Backing up 12 posts, about 3 MB."));
    assert!(is_plan_warning("Backing up every post."));
    assert!(is_plan_warning(
        "Backing up 0 posts; continuing an earlier backup."
    ));
    assert!(!is_plan_warning("Backing up 12 posts"));
    assert!(!is_plan_warning("Backing up ١٢ posts, about 3 MB."));
    assert!(!is_plan_warning(
        "Some posts were skipped. Backing up 12 posts, about 3 MB."
    ));
    assert!(!is_plan_warning("backing up 12 posts, about 3 MB."));
}
