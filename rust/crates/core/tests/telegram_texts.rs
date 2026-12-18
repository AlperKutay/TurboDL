//! The bot's texts and keyboards (TS `test/telegram/texts.test.ts`), plus UTF-16 cases with emoji.

use turbodl_core::api::model::InstagramLoginResult;
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::instagram::profile_list::{
    ListProgress, ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::model::{Job, JobKind, JobProgress, JobReason, JobState};
use turbodl_core::telegram::texts::{
    CANCELLED, EXPIRED, FILE_NOT_RECEIVED, HELP, LIST_CLOSED, LIST_TOO_LARGE, LabeledJob, MAX_TEXT,
    NO_LIST, NOTHING_RUNNING, PAIRED, RESTARTED_LINK, RESTARTED_PROFILE, RESTARTED_UNSTARTED,
    SAVED_REFUSED, SEND_SOMETHING, STOP_WHAT, StatusInfo, clip, job_final_text, job_keyboard,
    job_label, job_restarted_text, job_summary, job_text, list_keyboard, list_restarted_text,
    list_text, not_started_text, reason_text, show_list_keyboard, status_text, stop_keyboard,
};
use turbodl_core::telegram::types::{InlineButton, Keyboard};

/// JS `string.length`.
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

fn job() -> Job {
    Job {
        id: "job-1".into(),
        url: "https://www.instagram.com/nasa/".into(),
        kind: JobKind::InstagramProfile,
        state: JobState::Running,
        reason: None,
        error: None,
        limited: None,
        warnings: vec![],
        files: vec![],
        failed_items: 0,
        missed_items: None,
        progress: JobProgress {
            done: 3,
            total: Some(10),
            ..JobProgress::default()
        },
        created_at: 0,
        ended_at: None,
    }
}

fn with(f: impl FnOnce(&mut Job)) -> Job {
    let mut j = job();
    f(&mut j);
    j
}

fn list() -> ProfileListView {
    ProfileListView {
        name: "mylist.txt".into(),
        rows: vec![],
        index: 0,
        state: ListState::Running,
        next_at: None,
        message: None,
        options: ProfileSaveOptions {
            posts: true,
            highlights: true,
            tagged: false,
            photos: true,
            videos: true,
        },
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    }
}

fn row(username: impl Into<String>, state: ListRowState, note: Option<&str>) -> ProfileListRow {
    ProfileListRow {
        username: username.into(),
        state,
        note: note.map(String::from),
        files: None,
        fetched: None,
    }
}

fn datas(k: Option<&Keyboard>) -> Vec<String> {
    k.map(|k| {
        k.iter()
            .flatten()
            .map(|b| b.callback_data.clone())
            .collect()
    })
    .unwrap_or_default()
}

fn long_note() -> String {
    "x".repeat(300)
}

/// A lone high surrogate, as the TS test's `/[\uD800-\uDBFF](?![\uDC00-\uDFFF])/` finds it.
fn has_lone_surrogate(s: &str) -> bool {
    let u: Vec<u16> = s.encode_utf16().collect();
    u.iter().enumerate().any(|(i, &c)| {
        (0xd800..=0xdbff).contains(&c)
            && !u.get(i + 1).is_some_and(|n| (0xdc00..=0xdfff).contains(n))
    })
}

#[test]
fn every_text_stays_under_4096() {
    // very long names in the rows that are shown push the list text past the cap
    let mut rows: Vec<ProfileListRow> = (0..1000)
        .map(|i| {
            row(
                format!("{}{i}", "u".repeat(2000)),
                ListRowState::Done,
                Some(&long_note()),
            )
        })
        .collect();
    rows.push(row("n".repeat(3000), ListRowState::Running, None));
    let big = ProfileListView {
        rows,
        index: 1000,
        next_at: Some(60_000),
        state: ListState::Waiting,
        message: Some(long_note()),
        progress: Some(ListProgress {
            done: 1,
            total: Some(2),
            note: Some(long_note()),
        }),
        ..list()
    };
    let failed = with(|j| {
        j.state = JobState::Failed;
        j.error = Some("y".repeat(9000));
    });
    let over = [
        list_text(&big, 0),
        job_final_text(&failed, "x", 0),
        job_summary(&failed, "x", 0),
        reason_text(&with(|j| j.error = Some("y".repeat(9000)))),
    ];
    for t in &over {
        assert_eq!(units(t), MAX_TEXT);
        assert!(t.ends_with('…'));
    }
    assert!(units(&list_restarted_text(&big)) <= MAX_TEXT);
    let noisy = with(|j| {
        j.warnings = vec![long_note(); 50];
        j.files = vec!["/a/b.jpg".into()];
        j.progress = JobProgress {
            done: 1,
            note: Some(long_note()),
            ..JobProgress::default()
        };
    });
    assert!(units(&job_text(&noisy, &"L".repeat(9000))) <= MAX_TEXT);
    // a done job with a long warning, a long label and a very deep folder
    let deep = with(|j| {
        j.state = JobState::Done;
        j.limited = Some(true);
        j.warnings = vec!["w".repeat(9000)];
        j.files = vec![format!("/{}/a.jpg", "d".repeat(9000))];
    });
    let summary = job_summary(&deep, &"L".repeat(9000), 3);
    assert_eq!(units(&summary), MAX_TEXT);
    assert!(summary.contains("\nSome parts were left out: "));
    let jobs: Vec<(String, Job)> = (0..12)
        .map(|i| {
            (
                format!("{}{i}", "L".repeat(500)),
                with(|j| {
                    j.id = format!("j{i}");
                    j.progress = JobProgress {
                        done: 1,
                        note: Some(long_note()),
                        ..JobProgress::default()
                    };
                }),
            )
        })
        .collect();
    let labeled: Vec<LabeledJob> = jobs
        .iter()
        .map(|(label, job)| LabeledJob { label, job })
        .collect();
    let status = status_text(&StatusInfo {
        version: "0.10.0",
        instagram: &InstagramLoginResult {
            signed_in: true,
            username: Some("me".into()),
        },
        jobs: &labeled,
        list: Some(&big),
    });
    assert!(units(&status) <= MAX_TEXT);
}

#[test]
fn never_leaves_half_a_surrogate_pair_before_the_ellipsis() {
    for n in [MAX_TEXT, 100, 61] {
        for pad in ["", "a"] {
            let t = clip(&format!("{pad}{}", "😀".repeat(MAX_TEXT)), n);
            assert!(units(&t) <= n);
            assert!(t.ends_with('…'));
            assert!(!has_lone_surrogate(&t));
        }
    }
    let t = reason_text(&with(|j| j.error = Some(format!("a{}", "😀".repeat(5000)))));
    assert!(!has_lone_surrogate(&t));
}

#[test]
fn clip_counts_utf16_units_with_emoji() {
    // four emoji are eight UTF-16 units: they fit in 8, not in 7
    assert_eq!(clip("😀😀😀😀", 8), "😀😀😀😀");
    // 7 units: 6 before the ellipsis, three whole emoji
    assert_eq!(clip("😀😀😀😀", 7), "😀😀😀…");
    // 6 units: 5 before the ellipsis would split the third emoji, so it goes
    assert_eq!(clip("😀😀😀😀", 6), "😀😀…");
    assert_eq!(units(&clip("😀😀😀😀", 6)), 5);
    // "é" is one unit
    assert_eq!(clip("ééé", 3), "ééé");
    assert_eq!(clip("éééé", 3), "éé…");
}

#[test]
fn cuts_an_over_long_text_with_a_trailing_ellipsis() {
    let t = reason_text(&with(|j| j.error = Some("y".repeat(5000))));
    assert_eq!(units(&t), MAX_TEXT);
    assert!(t.ends_with('…'));
}

#[test]
fn job_label_names_profiles_and_links() {
    assert_eq!(
        job_label("https://www.instagram.com/nasa/", JobKind::InstagramProfile),
        "@nasa profile backup"
    );
    assert_eq!(
        job_label("https://example.com/files/movie.mp4?x=1", JobKind::File),
        "example.com movie.mp4"
    );
}

#[test]
fn job_label_decodes_the_last_part_and_falls_back_to_the_link() {
    assert_eq!(
        job_label("https://example.com/a/My%20Movie.mp4", JobKind::File),
        "example.com My Movie.mp4"
    );
    assert_eq!(
        job_label("https://example.com/", JobKind::File),
        "example.com"
    );
    // decodeURIComponent throws on a malformed escape: the link itself, clipped to 60
    let bad = format!("https://example.com/{}%zz", "a".repeat(80));
    assert_eq!(job_label(&bad, JobKind::File), clip(&bad, 60));
    assert_eq!(
        job_label("https://example.com/%E0%A4%A", JobKind::File),
        "https://example.com/%E0%A4%A"
    );
    assert_eq!(job_label("not a link", JobKind::Media), "not a link");
    // a profile job whose link names no profile is labelled as a link
    assert_eq!(
        job_label(
            "https://www.instagram.com/p/abc/",
            JobKind::InstagramProfile
        ),
        "www.instagram.com abc"
    );
}

#[test]
fn job_text_shows_state_counts_bytes_and_the_note() {
    let j = with(|j| {
        j.state = JobState::Queued;
        j.progress = JobProgress {
            done: 2,
            total: Some(5),
            bytes: Some(1024 * 1024),
            total_bytes: Some(4 * 1024 * 1024),
            speed: Some(2048.0),
            note: Some("reading posts".into()),
        };
    });
    let t = job_text(&j, "@nasa profile backup");
    for part in [
        "@nasa profile backup",
        "Queued",
        "2/5",
        "1.0 MB",
        "2.0 KB/s",
        "reading posts",
    ] {
        assert!(t.contains(part), "{t:?} lacks {part:?}");
    }
    assert_eq!(
        t,
        "@nasa profile backup\nQueued\n2/5\n1.0 MB of 4.0 MB, 2.0 KB/s\nreading posts"
    );
    // running, a count without a total, bytes without a size or a speed, an empty note
    let j = with(|j| {
        j.progress = JobProgress {
            done: 4,
            bytes: Some(10),
            speed: Some(0.0),
            note: Some(String::new()),
            ..JobProgress::default()
        };
    });
    assert_eq!(job_text(&j, "x"), "x\nRunning\n4\n10 B");
}

#[test]
fn job_summary_counts_what_was_already_there() {
    let files: Vec<String> = (0..143).map(|i| format!("/dl/nasa/{i}.jpg")).collect();
    let t = job_summary(
        &with(|j| {
            j.state = JobState::Done;
            j.files = files;
        }),
        "@nasa profile backup",
        12,
    );
    assert!(t.starts_with("Done: "));
    assert!(t.contains("143"));
    assert!(t.contains("12"));
    assert_eq!(
        t,
        "Done: @nasa profile backup — 143 files saved (12 already there).\nFolder: /dl/nasa"
    );
}

#[test]
fn job_summary_says_failed_items_and_failures() {
    let done = with(|j| {
        j.state = JobState::Done;
        j.files = vec!["/a/b".into()];
        j.failed_items = 2;
    });
    assert!(job_summary(&done, "x", 0).starts_with("Done with 2 failed items: "));
    let one = with(|j| {
        j.state = JobState::Done;
        j.failed_items = 1;
    });
    assert_eq!(
        job_summary(&one, "x", 0),
        "Done with 1 failed item: x — 0 files saved."
    );
    let failed = with(|j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::Private);
    });
    assert_eq!(
        job_summary(&failed, "x", 0),
        "Failed: x - This account is private."
    );
    let stopped = with(|j| j.state = JobState::Cancelled);
    assert_eq!(job_summary(&stopped, "x", 0), "Stopped: x");
}

#[test]
fn job_summary_says_when_parts_were_left_out() {
    let files = vec!["/dl/nasa/a.jpg".to_string()];
    let done = |f: &dyn Fn(&mut Job)| {
        with(|j| {
            j.state = JobState::Done;
            j.files = files.clone();
            f(j);
        })
    };
    // a profile backup's warnings: its plan (news, not a warning), then what it couldn't save; the last one says it
    let plan = "Backing up 6 posts, about 12 MB, 177 GB free on the drive.";
    let warned = done(&|j| {
        j.limited = Some(true);
        j.warnings = vec![
            plan.into(),
            "This profile has no highlights.".into(),
            "Tagged posts need a sign-in to Instagram; they weren't saved.".into(),
        ];
    });
    assert_eq!(
        job_summary(&warned, "@nasa profile backup", 0),
        "Done: @nasa profile backup — 1 file saved.\nSome parts were left out: Tagged posts need a sign-in to Instagram; they weren't saved.\nFolder: /dl/nasa"
    );
    // the plan alone leaves nothing out
    assert_eq!(
        job_summary(&done(&|j| j.warnings = vec![plan.into()]), "x", 0),
        "Done: x — 1 file saved.\nFolder: /dl/nasa"
    );
    assert!(
        !job_summary(
            &done(&|j| j.warnings =
                vec!["Backing up every post; it continues an earlier backup.".into()]),
            "x",
            0
        )
        .contains("left out")
    );
    assert_eq!(
        job_summary(
            &done(&|j| {
                j.limited = Some(true);
                j.warnings = vec![plan.into()];
            }),
            "x",
            0
        ),
        "Done: x — 1 file saved.\nSome parts were left out.\nFolder: /dl/nasa"
    );
    assert_eq!(
        job_summary(&done(&|j| j.limited = Some(true)), "x", 0),
        "Done: x — 1 file saved.\nSome parts were left out.\nFolder: /dl/nasa"
    );
    assert!(
        job_summary(
            &done(&|j| j.warnings =
                vec!["Some posts are shown only to signed-in visitors.".into()]),
            "x",
            0
        )
        .contains("\nSome parts were left out: Some posts are shown only to signed-in visitors.\n")
    );
    // the warning is clipped to 200
    let long = job_summary(&done(&|j| j.warnings = vec!["w".repeat(500)]), "x", 0);
    assert!(long.contains(&format!(
        "\nSome parts were left out: {}…\nFolder: ",
        "w".repeat(199)
    )));
    // nothing left out: nothing said
    assert_eq!(
        job_summary(&done(&|_| {}), "x", 0),
        "Done: x — 1 file saved.\nFolder: /dl/nasa"
    );
    // a failed or stopped job says only that
    let failed = with(|j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::Private);
        j.warnings = vec!["w".into()];
        j.limited = Some(true);
    });
    assert!(!job_summary(&failed, "x", 0).contains("left out"));
    let stopped = with(|j| {
        j.state = JobState::Cancelled;
        j.warnings = vec!["w".into()];
    });
    assert!(!job_summary(&stopped, "x", 0).contains("left out"));
}

#[test]
fn job_summary_names_the_folder_of_the_first_file() {
    let done = |files: &[&str]| {
        with(|j| {
            j.state = JobState::Done;
            j.files = files.iter().map(|f| f.to_string()).collect();
        })
    };
    assert!(job_summary(&done(&["/dl/nasa/a.jpg", "/other/b.jpg"]), "x", 0).contains("/dl/nasa"));
    assert!(
        job_summary(&done(&["C:\\dl\\nasa\\a.jpg"]), "x", 0).ends_with("\nFolder: C:\\dl\\nasa")
    );
    // a file at the root keeps its whole name
    assert!(job_summary(&done(&["/a.jpg"]), "x", 0).ends_with("\nFolder: /a.jpg"));
}

#[test]
fn reason_text_words_each_reason() {
    let reasons = [
        JobReason::SignInRequired,
        JobReason::RateLimited,
        JobReason::Private,
        JobReason::NotFound,
        JobReason::Unsupported,
        JobReason::Stopped,
        JobReason::Error,
    ];
    let texts: Vec<String> = reasons
        .iter()
        .map(|r| reason_text(&with(|j| j.reason = Some(*r))))
        .collect();
    assert_eq!(
        texts,
        [
            "Instagram needs a sign-in for this; sign in to Instagram in TurboDL.",
            "Instagram asked TurboDL to slow down; try again later.",
            "This account is private.",
            "This was not found.",
            "TurboDL can't download this.",
            "Stopped.",
            "Something went wrong.",
        ]
    );
    assert_eq!(
        reason_text(&with(|j| {
            j.reason = Some(JobReason::Error);
            j.error = Some("boom".into());
        })),
        "boom"
    );
    assert_eq!(
        reason_text(&with(|j| j.error = Some("boom".into()))),
        "boom"
    );
    assert_eq!(reason_text(&job()), "Something went wrong.");
    // an empty error is no error
    assert_eq!(
        reason_text(&with(|j| j.error = Some(String::new()))),
        "Something went wrong."
    );
}

#[test]
fn job_final_and_restarted_texts() {
    let done = with(|j| {
        j.state = JobState::Done;
        j.files = vec!["/a/b.jpg".into(), "/a/c.jpg".into()];
    });
    assert_eq!(
        job_final_text(&done, "x", 1),
        "x\n2 files saved (1 already there)"
    );
    assert_eq!(
        job_final_text(&with(|j| j.state = JobState::Cancelled), "x", 0),
        "x\nStopped."
    );
    assert_eq!(
        job_final_text(
            &with(|j| {
                j.state = JobState::Failed;
                j.reason = Some(JobReason::NotFound);
            }),
            "x",
            0
        ),
        "x\nFailed: This was not found."
    );
    assert_eq!(job_restarted_text("x"), "x\nTurboDL restarted.");
    assert_eq!(
        job_restarted_text(&"L".repeat(300)),
        format!("{}…\nTurboDL restarted.", "L".repeat(199))
    );
}

#[test]
fn list_keyboard_by_state() {
    assert_eq!(
        list_keyboard(&list()),
        vec![vec![InlineButton::new("Stop", "sl")]]
    );
    for state in [ListState::Waiting, ListState::SlowedDown] {
        let k = list_keyboard(&ProfileListView { state, ..list() });
        assert_eq!(datas(Some(&k)), ["sl"]);
    }
    for state in [
        ListState::Stopped,
        ListState::RateLimited,
        ListState::SignedOut,
    ] {
        let k = list_keyboard(&ProfileListView { state, ..list() });
        assert_eq!(datas(Some(&k)), ["lc", "lx"]);
        assert_eq!(k[0][0].text, "Continue");
        assert_eq!(k[0][1].text, "Close");
    }
    assert_eq!(
        list_keyboard(&ProfileListView {
            state: ListState::Finished,
            ..list()
        }),
        vec![vec![InlineButton::new("Close", "lx")]]
    );
}

#[test]
fn list_text_shows_the_running_profile_the_next_start_and_the_last_5_rows() {
    let mut rs: Vec<ProfileListRow> = (0..8)
        .map(|i| row(format!("done{i}"), ListRowState::Done, None))
        .collect();
    rs.push(row("now", ListRowState::Running, None));
    rs.push(row("later", ListRowState::Waiting, None));
    let view = ProfileListView {
        rows: rs,
        index: 8,
        state: ListState::Waiting,
        next_at: Some(3 * 60_000),
        progress: Some(ListProgress {
            done: 4,
            total: Some(9),
            note: None,
        }),
        ..list()
    };
    let t = list_text(&view, 0);
    assert!(t.contains("mylist.txt"));
    assert!(t.contains("@now"));
    assert!(t.contains("3 min"));
    for n in [3, 4, 5, 6, 7] {
        assert!(t.contains(&format!("@done{n}")));
    }
    for n in [0, 1, 2] {
        assert!(!t.contains(&format!("@done{n}")));
    }
    assert!(t.contains("8/10"));
    assert_eq!(
        t,
        "List: mylist.txt - waiting for the next profile\n8/10 profiles\nNow: @now 4/9\nNext profile in 3 min 0 s\n\nLast finished:\n@done3 - done\n@done4 - done\n@done5 - done\n@done6 - done\n@done7 - done"
    );
}

#[test]
fn list_text_counts_failures_skips_notes_and_the_message() {
    let view = ProfileListView {
        rows: vec![
            row("a", ListRowState::Failed, Some("This account is private.")),
            row("b", ListRowState::Skipped, Some("")),
            row("c", ListRowState::Running, None),
        ],
        state: ListState::SlowedDown,
        message: Some("Instagram asked to slow down.".into()),
        next_at: Some(1_000),
        progress: Some(ListProgress {
            done: 2,
            total: None,
            note: Some("reading".into()),
        }),
        ..list()
    };
    // the start is in the past: no time left
    assert_eq!(
        list_text(&view, 5_000),
        "List: mylist.txt - slowed down by Instagram\n2/3 profiles (1 failed, 1 skipped)\nInstagram asked to slow down.\nNow: @c 2 - reading\nNext profile in 0 s\n\nLast finished:\n@a - failed: This account is private.\n@b - skipped"
    );
    // a running list says no next start, and a running row without progress shows only its name
    let running = ProfileListView {
        rows: vec![row("c", ListRowState::Running, None)],
        next_at: Some(1_000),
        ..list()
    };
    assert_eq!(
        list_text(&running, 0),
        "List: mylist.txt - running\n0/1 profiles\nNow: @c"
    );
}

#[test]
fn list_restarted_text_says_where_the_list_stopped() {
    let rs: Vec<ProfileListRow> = (0..1000)
        .map(|i| {
            let state = if i < 120 {
                ListRowState::Done
            } else {
                ListRowState::Waiting
            };
            row(format!("u{i}"), state, None)
        })
        .collect();
    let view = ProfileListView {
        rows: rs,
        state: ListState::Stopped,
        ..list()
    };
    assert_eq!(
        list_restarted_text(&view),
        "TurboDL restarted; the list stopped at 120/1000."
    );
}

#[test]
fn status_text_shows_the_sign_in_the_jobs_and_the_list() {
    let signed_out = InstagramLoginResult {
        signed_in: false,
        username: None,
    };
    assert_eq!(
        status_text(&StatusInfo {
            version: "0.13.0",
            instagram: &signed_out,
            jobs: &[],
            list: None,
        }),
        "TurboDL 0.13.0\nInstagram: signed out\nNo downloads running."
    );
    let signed_in = InstagramLoginResult {
        signed_in: true,
        username: None,
    };
    let queued = with(|j| {
        j.state = JobState::Queued;
        j.progress = JobProgress::default();
    });
    let running = job();
    let jobs = [
        LabeledJob {
            label: "a",
            job: &queued,
        },
        LabeledJob {
            label: "b",
            job: &running,
        },
    ];
    let view = ProfileListView {
        rows: vec![
            row("x", ListRowState::Done, None),
            row("y", ListRowState::Waiting, None),
        ],
        state: ListState::Stopped,
        ..list()
    };
    assert_eq!(
        status_text(&StatusInfo {
            version: "0.13.0",
            instagram: &signed_in,
            jobs: &jobs,
            list: Some(&view),
        }),
        "TurboDL 0.13.0\nInstagram: signed in\n\nDownloads:\na - queued\nb - running, 3/10\n\nList mylist.txt: stopped, 1/2 profiles"
    );
    let me = InstagramLoginResult {
        signed_in: true,
        username: Some("me".into()),
    };
    let many: Vec<Job> = (0..12).map(|_| job()).collect();
    let labeled: Vec<LabeledJob> = many
        .iter()
        .map(|job| LabeledJob { label: "j", job })
        .collect();
    let t = status_text(&StatusInfo {
        version: "1",
        instagram: &me,
        jobs: &labeled,
        list: None,
    });
    assert!(t.starts_with("TurboDL 1\nInstagram: signed in as @me\n"));
    assert_eq!(t.matches("j - running").count(), 10);
    assert!(t.ends_with("\nand 2 more"));
}

#[test]
fn stop_keyboard_is_null_when_nothing_runs() {
    assert_eq!(stop_keyboard(&[], false), None);
    let done = with(|j| j.state = JobState::Done);
    assert_eq!(
        stop_keyboard(
            &[LabeledJob {
                label: "a",
                job: &done
            }],
            false
        ),
        None
    );
    let running = job();
    let k = stop_keyboard(
        &[LabeledJob {
            label: "a",
            job: &running,
        }],
        true,
    );
    assert_eq!(datas(k.as_ref()), ["s:job-1", "sl", "sa"]);
    let k = k.unwrap();
    assert_eq!(k[0][0].text, "Stop a");
    assert_eq!(k[1][0].text, "Stop list");
    assert_eq!(k[2][0].text, "Stop all");
    // only the list: its stop and stop all
    assert_eq!(datas(stop_keyboard(&[], true).as_ref()), ["sl", "sa"]);
}

#[test]
fn every_callback_data_fits_in_64_bytes() {
    let id = "0123456789abcdef0123456789abcdef0123";
    let j = with(|j| j.id = id.into());
    let label = "é".repeat(100);
    let ks = [
        Some(job_keyboard(id)),
        stop_keyboard(
            &[LabeledJob {
                label: &label,
                job: &j,
            }],
            true,
        ),
        Some(list_keyboard(&ProfileListView {
            state: ListState::Stopped,
            ..list()
        })),
        Some(show_list_keyboard()),
    ];
    for k in &ks {
        for d in datas(k.as_ref()) {
            assert!(d.len() <= 64, "{d}");
        }
    }
    assert_eq!(
        job_keyboard("abc"),
        vec![vec![InlineButton::new("Stop", "s:abc")]]
    );
    assert_eq!(
        show_list_keyboard(),
        vec![vec![InlineButton::new("Show list", "lv")]]
    );
}

#[test]
fn the_fixed_texts_are_the_apps_words() {
    assert_eq!(
        HELP,
        "Send TurboDL one of these:\n- a username (nasa or @nasa) or an Instagram profile link: back the profile up\n- several usernames in one message, or a .txt with one profile per line: back up a list\n- any other link (Instagram post, reel or story, YouTube, a file): download it\n\nCommands:\n/status - what is running and the Instagram sign-in\n/stop - stop a download or the list\n/list - show the profile list\n/help - this text"
    );
    assert_eq!(PAIRED, "This chat now controls TurboDL.");
    assert_eq!(
        SAVED_REFUSED,
        "Saved collections can't be backed up from Telegram yet; use the TurboDL app."
    );
    assert_eq!(SEND_SOMETHING, "Send a username, a link or a .txt.");
    assert_eq!(EXPIRED, "This expired; send it again.");
    assert_eq!(NOTHING_RUNNING, "Nothing is running.");
    assert_eq!(NO_LIST, "There is no list.");
    assert_eq!(
        RESTARTED_PROFILE,
        "TurboDL restarted before this finished. Send it again; it skips what it already saved."
    );
    assert_eq!(
        RESTARTED_LINK,
        "TurboDL restarted. This download goes on in TurboDL, but the bot can't follow it any more."
    );
    assert_eq!(
        RESTARTED_UNSTARTED,
        "TurboDL restarted before this started. Send it again."
    );
    assert_eq!(LIST_CLOSED, "The list was closed.");
    assert_eq!(CANCELLED, "Cancelled.");
    assert_eq!(STOP_WHAT, "What should TurboDL stop?");
    assert_eq!(
        LIST_TOO_LARGE,
        "This file is too large for a list of profiles (over 1 MB)."
    );
    assert_eq!(
        FILE_NOT_RECEIVED,
        "TurboDL couldn't get the file from Telegram; send it again."
    );
}

#[test]
fn not_started_text_names_the_link_and_the_error() {
    assert_eq!(
        not_started_text("https://x.y/a.zip", "The address is not a link."),
        "TurboDL couldn't start https://x.y/a.zip: The address is not a link."
    );
    let long = format!("https://x.y/{}", "a".repeat(300));
    let t = not_started_text(&long, &"e".repeat(9000));
    assert_eq!(units(&t), MAX_TEXT);
    assert!(t.starts_with(&format!("TurboDL couldn't start {}…: ", &long[..199])));
}
