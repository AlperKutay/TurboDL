//! What the command prints, as text for people and as JSON lines for scripts (`apps/desktop/src/cli/output.ts`):
//! the output halves of `apps/desktop/test/cli/main.test.ts`, driven straight through `Output` here; the same cases
//! run end to end against a stub API in `tests/run.rs`.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use turbodl_cli::output::{Output, OutputOptions};
use turbodl_cli::wire::{EventLine, ListedJob, Received};
use turbodl_core::api::InstagramLoginResult;
use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::instagram::post_list::{InstagramPostInfo, InstagramPostItem};
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::model::{
    Job, JobEvent, JobEventBody, JobKind, JobProgress, JobReason, JobState,
};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Sink {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Printed {
    out: Output,
    stdout: Sink,
    stderr: Sink,
}

fn output(json: bool, tty: bool, columns: Option<usize>) -> Printed {
    let (stdout, stderr) = (Sink::default(), Sink::default());
    let out = Output::new(
        OutputOptions { json, tty, columns },
        Box::new(stdout.clone()),
        Box::new(stderr.clone()),
    );
    Printed {
        out,
        stdout,
        stderr,
    }
}

fn text() -> Printed {
    output(false, false, None)
}

fn file(name: &str) -> String {
    std::env::temp_dir()
        .join("turbodl-out")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn make_job(id: &str) -> Job {
    Job {
        id: id.into(),
        url: "https://example.com/a.zip".into(),
        kind: JobKind::File,
        state: JobState::Running,
        reason: None,
        error: None,
        limited: None,
        warnings: vec![],
        files: vec![],
        failed_items: 0,
        missed_items: None,
        progress: JobProgress::default(),
        created_at: 1,
        ended_at: None,
    }
}

fn ended(id: &str, state: JobState) -> Job {
    Job {
        state,
        ended_at: Some(2),
        ..make_job(id)
    }
}

fn event(id: &str, body: JobEventBody) -> EventLine {
    EventLine::from_event(&JobEvent {
        body,
        job_id: id.into(),
    })
}

fn job_event(job: &Job) -> EventLine {
    event(
        &job.id,
        JobEventBody::Job {
            job: Box::new(job.clone()),
        },
    )
}

fn file_event(id: &str, path: &str) -> EventLine {
    event(
        id,
        JobEventBody::File {
            path: path.into(),
            existing: None,
        },
    )
}

fn end_event(job: &Job) -> EventLine {
    event(
        &job.id,
        JobEventBody::End {
            job: Box::new(job.clone()),
        },
    )
}

fn progress_event(id: &str, progress: JobProgress) -> EventLine {
    event(id, JobEventBody::Progress { progress })
}

fn warning_event(id: &str, message: &str) -> EventLine {
    event(
        id,
        JobEventBody::Warning {
            message: message.into(),
        },
    )
}

fn mb(n: u64) -> u64 {
    n * 1_048_576
}

// --- followed jobs ---

#[test]
fn prints_each_saved_path_once_on_stdout_and_the_end_on_stderr() {
    let p = text();
    let job = make_job("job1");
    p.out.event(&job_event(&job));
    p.out.event(&event(
        "job1",
        JobEventBody::State {
            state: JobState::Running,
        },
    ));
    p.out.event(&file_event("job1", &file("a.zip")));
    p.out.event(&event(
        "job1",
        JobEventBody::File {
            path: file("b.zip"),
            existing: Some(true),
        },
    ));
    // a re-subscription replays the job, and the end lists every file again
    p.out.event(&job_event(&Job {
        files: vec![file("a.zip")],
        ..job.clone()
    }));
    p.out.event(&end_event(&Job {
        files: vec![file("a.zip"), file("b.zip")],
        ..ended("job1", JobState::Done)
    }));
    p.out.close();
    assert_eq!(
        p.stdout.text(),
        format!("{}\n{}\n", file("a.zip"), file("b.zip"))
    );
    assert_eq!(p.stderr.text(), "job1: done, 2 files\n");
}

#[test]
fn prints_a_file_once_per_job_not_once_for_all() {
    let p = text();
    p.out.event(&file_event("job1", &file("same.bin")));
    p.out.event(&file_event("job2", &file("same.bin")));
    p.out.event(&file_event("job1", &file("same.bin")));
    assert_eq!(
        p.stdout.text(),
        format!("{}\n{}\n", file("same.bin"), file("same.bin"))
    );
}

#[test]
fn prints_only_the_apis_lines_on_stdout_with_json() {
    let p = output(true, true, None);
    let lines = [
        job_event(&make_job("job1")),
        progress_event(
            "job1",
            JobProgress {
                done: 0,
                total: Some(1),
                bytes: Some(1024),
                total_bytes: Some(4096),
                speed: Some(512.0),
                note: None,
            },
        ),
        warning_event("job1", "careful"),
        file_event("job1", &file("a.zip")),
        end_event(&ended("job1", JobState::Done)),
    ];
    for line in &lines {
        p.out.event(line);
    }
    p.out.close();
    let printed: Vec<Value> = p
        .stdout
        .text()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let types: Vec<&str> = printed
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["job", "progress", "warning", "file", "end"]);
    assert!(printed.iter().all(|e| e["jobId"] == "job1"));
    assert_eq!(
        printed[3],
        json!({"type": "file", "path": file("a.zip"), "jobId": "job1"})
    );
    assert_eq!(p.stderr.text(), "");
}

#[test]
fn passes_an_event_line_through_as_the_app_wrote_it() {
    // fields and event types this version doesn't know, in the app's key order
    let line =
        r#"{"type":"post","post":{"code":"X","zeta":1,"alpha":[]},"jobId":"j","extra":true}"#;
    let unknown = r#"{"type":"news","jobId":"j"}"#;
    let p = output(true, false, None);
    p.out.event(&EventLine::parse(line).unwrap());
    p.out.event(&EventLine::parse(unknown).unwrap());
    assert_eq!(p.stdout.text(), format!("{line}\n{unknown}\n"));

    // text: an event it can't read is left out
    let p = text();
    p.out.event(&EventLine::parse(unknown).unwrap());
    p.out.event(&EventLine::parse("42").unwrap());
    assert_eq!(p.stdout.text() + &p.stderr.text(), "");
    assert!(EventLine::parse("{nope").is_err());
}

#[test]
fn prints_no_progress_and_no_carriage_returns_without_a_tty() {
    let p = text();
    for bytes in [mb(1), mb(2)] {
        p.out.event(&progress_event(
            "job1",
            JobProgress {
                done: 0,
                total: Some(1),
                bytes: Some(bytes),
                total_bytes: Some(mb(4)),
                speed: Some(mb(1) as f64),
                note: None,
            },
        ));
    }
    p.out.event(&file_event("job1", &file("a.zip")));
    p.out.event(&end_event(&Job {
        files: vec![file("a.zip")],
        ..ended("job1", JobState::Done)
    }));
    p.out.close();
    assert_eq!(p.stdout.text(), format!("{}\n", file("a.zip")));
    assert!(!p.stdout.text().contains('\r'));
    assert!(!p.stderr.text().contains('\r'));
    assert_eq!(p.stderr.text(), "job1: done, 1 file\n");
}

#[test]
fn rewrites_one_progress_line_on_stderr_on_a_terminal_and_keeps_stdout_to_the_paths() {
    let p = output(false, true, None);
    p.out.event(&progress_event(
        "job1",
        JobProgress {
            done: 0,
            total: Some(1),
            bytes: Some(mb(1)),
            total_bytes: Some(mb(4)),
            speed: Some(mb(1) as f64),
            note: None,
        },
    ));
    p.out.event(&file_event("job1", &file("a.zip")));
    p.out.event(&end_event(&Job {
        files: vec![file("a.zip")],
        ..ended("job1", JobState::Done)
    }));
    p.out.close();
    assert_eq!(p.stdout.text(), format!("{}\n", file("a.zip")));
    let line = "job1  0/1  1.0 MB / 4.0 MB  1.0 MB/s";
    // shown, then wiped before the path is printed
    assert_eq!(
        p.stderr.text(),
        format!("\r{line}\r{}\rjob1: done, 1 file\n", " ".repeat(line.len()))
    );
}

#[test]
fn pads_a_shorter_progress_line_over_the_longer_one_and_clears_on_close() {
    let p = output(false, true, None);
    let progress = |done, note: &str| JobProgress {
        done,
        note: Some(note.into()),
        ..JobProgress::default()
    };
    p.out
        .event(&progress_event("j", progress(3, "a long note")));
    p.out.event(&progress_event("j", progress(4, "short")));
    p.out.close();
    p.out.close();
    let first = "j  3  a long note";
    assert_eq!(
        p.stderr.text(),
        format!(
            "\r{first}\rj  4  short{}\r{}\r",
            " ".repeat(first.len() - "j  4  short".len()),
            " ".repeat(first.len())
        )
    );
}

#[test]
fn cuts_the_progress_line_to_the_terminals_width_less_one_at_least_20() {
    let progress = JobProgress {
        done: 2,
        total: Some(7),
        note: Some("Signed out: reading each post from its own page".into()),
        ..JobProgress::default()
    };
    let p = output(false, true, Some(30));
    p.out.event(&progress_event("job1", progress.clone()));
    assert_eq!(p.stderr.text(), "\rjob1  2/7  Signed out: readin");
    let p = output(false, true, Some(5));
    p.out.event(&progress_event("job1", progress.clone()));
    assert_eq!(p.stderr.text(), "\rjob1  2/7  Signed ou");
    // 80 columns when the terminal doesn't say
    let p = output(false, true, None);
    p.out.event(&progress_event("job1", progress));
    assert_eq!(
        p.stderr.text(),
        "\rjob1  2/7  Signed out: reading each post from its own page"
    );
}

#[test]
fn shows_on_the_progress_line_what_a_job_is_doing_when_it_says() {
    let p = output(false, true, None);
    p.out.event(&progress_event(
        "job1",
        JobProgress {
            done: 2,
            total: Some(7),
            note: Some("Signed out: reading each post from its own page".into()),
            ..JobProgress::default()
        },
    ));
    assert!(
        p.stderr
            .text()
            .contains("\rjob1  2/7  Signed out: reading each post from its own page")
    );
}

#[test]
fn writes_progress_parts_as_the_ts_does() {
    let shown = |progress: JobProgress| {
        let p = output(false, true, None);
        p.out.event(&progress_event("j", progress));
        p.stderr.text()
    };
    // nothing known yet: the id alone
    assert_eq!(shown(JobProgress::default()), "\rj");
    assert_eq!(
        shown(JobProgress {
            done: 5,
            bytes: Some(2048),
            total_bytes: Some(0),
            speed: Some(0.0),
            note: Some(String::new()),
            ..JobProgress::default()
        }),
        "\rj  5  2.0 KB"
    );
}

#[test]
fn prints_warnings_and_why_a_job_failed_on_stderr() {
    let p = text();
    p.out.event(&warning_event(
        "job1",
        "1 post is shown only to signed-in visitors; sign in to save them.",
    ));
    p.out.event(&end_event(&Job {
        reason: Some(JobReason::NotFound),
        error: Some("That post doesn't exist.".into()),
        ..ended("job1", JobState::Failed)
    }));
    assert_eq!(p.stdout.text(), "");
    assert_eq!(
        p.stderr.text(),
        "job1: warning: 1 post is shown only to signed-in visitors; sign in to save them.\njob1: failed (notFound), 0 files: That post doesn't exist.\n"
    );
}

// --- posts ---

fn item(kind: InstagramMediaKind, url: &str) -> InstagramPostItem {
    InstagramPostItem {
        kind,
        url: url.into(),
        media_id: None,
        width: None,
        height: None,
        duration: None,
    }
}

fn post(code: &str) -> InstagramPostInfo {
    InstagramPostInfo {
        code: code.into(),
        url: format!("https://www.instagram.com/p/{code}/"),
        taken_at: Some("2026-03-01T10:00:00.000Z".into()),
        pinned: false,
        owner: Some("someone".into()),
        caption: None,
        tagged_users: vec![],
        sign_in_only: None,
        known: None,
        items: vec![item(InstagramMediaKind::Image, "https://cdn.example/a.jpg")],
    }
}

fn post_event(post: InstagramPostInfo) -> EventLine {
    event(
        "job1",
        JobEventBody::Post {
            post: Box::new(post),
        },
    )
}

#[test]
fn prints_one_line_per_post() {
    let p = text();
    p.out.event(&post_event(InstagramPostInfo {
        pinned: true,
        items: vec![
            item(InstagramMediaKind::Image, "u1"),
            item(InstagramMediaKind::Video, "u2"),
        ],
        ..post("AAA")
    }));
    p.out.event(&post_event(InstagramPostInfo {
        taken_at: None,
        sign_in_only: Some(true),
        ..post("BBB")
    }));
    p.out.event(&post_event(InstagramPostInfo {
        known: Some(true),
        ..post("CCC")
    }));
    assert_eq!(
        p.stdout.text(),
        "AAA\t2026-03-01T10:00:00.000Z\t2 items\tpinned\nBBB\t-\t1 item\tsign-in only\nCCC\t2026-03-01T10:00:00.000Z\t1 item\tknown\n"
    );
}

// --- add, list, status, cancel ---

#[test]
fn prints_an_added_jobs_id_or_its_job_line() {
    let job = Received::new(Job {
        url: "https://example.com/3".into(),
        ..make_job("job3")
    });
    let p = text();
    p.out.added(&job);
    assert_eq!(p.stdout.text(), "job3\n");
    assert_eq!(p.stderr.text(), "");

    let p = output(true, false, None);
    p.out.added(&job);
    let line: Value = serde_json::from_str(p.stdout.text().trim_end()).unwrap();
    assert_eq!(
        line,
        json!({"type": "job", "jobId": "job3", "job": serde_json::to_value(&job.value).unwrap()})
    );
    assert!(
        p.stdout
            .text()
            .starts_with(r#"{"type":"job","jobId":"job3","job":{"#)
    );
}

#[test]
fn prints_the_jobs_as_a_table() {
    let jobs = [
        ListedJob::of(&Received::new(Job {
            url: "https://www.instagram.com/p/x/".into(),
            kind: JobKind::InstagramPost,
            reason: Some(JobReason::SignInRequired),
            limited: Some(true),
            ..make_job("b22")
        })),
        ListedJob::of(&Received::new(Job {
            files: vec![file("a.zip")],
            ..ended("a1", JobState::Done)
        })),
    ];
    let p = text();
    p.out.list(&jobs);
    assert_eq!(
        p.stdout.text(),
        "b22  running  instagramPost  https://www.instagram.com/p/x/\na1   done     file           https://example.com/a.zip\n"
    );
    let p = output(true, false, None);
    p.out.list(&jobs);
    let ids: Vec<Value> = p
        .stdout
        .text()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["jobId"].clone())
        .collect();
    assert_eq!(ids, [json!("b22"), json!("a1")]);
    // no jobs, no lines
    let p = text();
    p.out.list(&[]);
    assert_eq!(p.stdout.text(), "");
}

#[test]
fn lists_a_newer_apps_job_it_cant_read_whole_by_its_fields() {
    let raw =
        r#"{"id":"n1","url":"https://x/","kind":"instagramReel","state":"waiting","extra":1}"#;
    let job: ListedJob = serde_json::from_str(raw).unwrap();
    let p = text();
    p.out.list(std::slice::from_ref(&job));
    assert_eq!(p.stdout.text(), "n1  waiting  instagramReel  https://x/\n");
    let p = output(true, false, None);
    p.out.list(&[job]);
    assert_eq!(
        p.stdout.text(),
        format!("{{\"type\":\"job\",\"jobId\":\"n1\",\"job\":{raw}}}\n")
    );
}

#[test]
fn reads_an_end_line_whose_job_is_a_newer_apps() {
    let line = EventLine::parse(
        r#"{"type":"end","jobId":"j","job":{"id":"j","kind":"instagramReel","state":"failed","reason":"newReason","limited":true}}"#,
    )
    .unwrap();
    assert!(line.event.is_none());
    let end = line.end.unwrap();
    assert_eq!(
        (end.state.as_str(), end.reason.as_deref(), end.limited),
        ("failed", Some("newReason"), true)
    );
    assert!(
        EventLine::parse(r#"{"type":"file","jobId":"j","path":"p"}"#)
            .unwrap()
            .end
            .is_none()
    );
}

#[test]
fn describes_a_job_as_key_value_lines() {
    let p = text();
    p.out.job(&Received::new(Job {
        files: vec![file("a.zip")],
        ended_at: None,
        ..ended("a1", JobState::Done)
    }));
    assert_eq!(
        p.stdout.text(),
        format!(
            "id: a1\nurl: https://example.com/a.zip\nkind: file\nstate: done\nfile: {}\ncreated: 1970-01-01T00:00:00.001Z\n",
            file("a.zip")
        )
    );
}

#[test]
fn describes_every_part_of_a_job_and_parts_two_jobs_with_a_blank_line() {
    let p = text();
    p.out.job(&Received::new(Job {
        reason: Some(JobReason::SignInRequired),
        error: Some("Sign in.".into()),
        limited: Some(true),
        progress: JobProgress {
            done: 3,
            total: Some(12),
            ..JobProgress::default()
        },
        failed_items: 2,
        warnings: vec!["w1".into(), "w2".into()],
        files: vec!["f1".into()],
        url: "https://www.instagram.com/p/x/".into(),
        kind: JobKind::InstagramPost,
        created_at: 1_767_225_600_000,
        ended_at: Some(1_767_225_600_500),
        ..make_job("b22")
    }));
    p.out.job(&Received::new(make_job("c3")));
    assert_eq!(
        p.stdout.text(),
        "id: b22\nurl: https://www.instagram.com/p/x/\nkind: instagramPost\nstate: running\nreason: signInRequired\nerror: Sign in.\nlimited: true\nprogress: 3/12\nfailedItems: 2\nwarning: w1\nwarning: w2\nfile: f1\ncreated: 2026-01-01T00:00:00.000Z\nended: 2026-01-01T00:00:00.500Z\n\nid: c3\nurl: https://example.com/a.zip\nkind: file\nstate: running\ncreated: 1970-01-01T00:00:00.001Z\n"
    );
}

#[test]
fn prints_a_job_as_its_line_with_json() {
    let job = Received::new(Job {
        files: vec![file("a.zip")],
        ..ended("a1", JobState::Done)
    });
    let p = output(true, false, None);
    p.out.job(&job);
    assert_eq!(
        serde_json::from_str::<Value>(&p.stdout.text()).unwrap(),
        json!({"type": "job", "jobId": "a1", "job": serde_json::to_value(&job.value).unwrap()})
    );
}

#[test]
fn passes_a_received_job_through_as_the_app_wrote_it() {
    let raw = r#"{"id":"x","url":"u","kind":"file","state":"done","warnings":[],"files":[],"failedItems":0,"progress":{"done":0},"createdAt":1,"newField":{"b":1,"a":2}}"#;
    let job: Received<Job> = serde_json::from_str(raw).unwrap();
    assert_eq!(job.value.id, "x");
    let p = output(true, false, None);
    p.out.job(&job);
    assert_eq!(
        p.stdout.text(),
        format!("{{\"type\":\"job\",\"jobId\":\"x\",\"job\":{raw}}}\n")
    );
}

// --- errors, warnings, notices ---

#[test]
fn says_errors_and_warnings_on_stderr_and_also_as_json_lines_with_json() {
    let p = text();
    p.out.error("No job nope.");
    p.out.warning("Line 2 isn't a profile: bad name");
    p.out.notice("Done.");
    assert_eq!(p.stdout.text(), "");
    assert_eq!(
        p.stderr.text(),
        "turbodl: No job nope.\nturbodl: warning: Line 2 isn't a profile: bad name\nDone.\n"
    );

    let p = output(true, false, None);
    p.out.error("No job nope.");
    p.out.warning("Line 2 isn't a profile: bad name");
    p.out.notice("Done.");
    assert_eq!(
        p.stdout.text(),
        "{\"type\":\"error\",\"message\":\"No job nope.\"}\n{\"type\":\"warning\",\"message\":\"Line 2 isn't a profile: bad name\"}\n{\"type\":\"notice\",\"message\":\"Done.\"}\n"
    );
    assert_eq!(
        p.stderr.text(),
        "turbodl: No job nope.\nturbodl: warning: Line 2 isn't a profile: bad name\n"
    );
}

#[test]
fn wipes_the_progress_line_before_another_line() {
    let p = output(false, true, None);
    p.out.event(&progress_event(
        "j",
        JobProgress {
            done: 1,
            ..JobProgress::default()
        },
    ));
    p.out.error("x");
    assert_eq!(p.stderr.text(), "\rj  1\r    \rturbodl: x\n");
}

// --- instagram ---

#[test]
fn prints_the_instagram_sign_in_state() {
    let signed_in = InstagramLoginResult {
        signed_in: true,
        username: Some("someone".into()),
    };
    let p = text();
    p.out.instagram(&signed_in);
    p.out.instagram(&InstagramLoginResult {
        signed_in: false,
        username: None,
    });
    assert_eq!(
        p.stdout.text(),
        "signedIn: true\nusername: someone\nsignedIn: false\n"
    );

    let p = output(true, false, None);
    p.out.instagram(&signed_in);
    p.out.instagram(&InstagramLoginResult {
        signed_in: true,
        username: Some(String::new()),
    });
    assert_eq!(
        p.stdout.text(),
        "{\"type\":\"instagram\",\"signedIn\":true,\"username\":\"someone\"}\n{\"type\":\"instagram\",\"signedIn\":true}\n"
    );
}

// --- profile lists ---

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
        options: ProfileSaveOptions {
            posts: true,
            highlights: false,
            tagged: false,
            photos: true,
            videos: true,
        },
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    }
}

#[test]
fn prints_a_line_per_profile_as_it_ends() {
    let p = text();
    for r in [
        ProfileListRow {
            files: Some(12),
            fetched: Some(3),
            ..row("nasa", ListRowState::Done)
        },
        ProfileListRow {
            note: Some("This account is private.".into()),
            ..row("natgeo", ListRowState::Skipped)
        },
        ProfileListRow {
            fetched: Some(0),
            note: Some("Some posts need a sign-in.".into()),
            ..row("a", ListRowState::Done)
        },
        ProfileListRow {
            note: Some("That profile doesn't exist.".into()),
            ..row("b", ListRowState::Failed)
        },
        row("c", ListRowState::Done),
        ProfileListRow {
            files: Some(1),
            ..row("d", ListRowState::Done)
        },
    ] {
        p.out.list_row(&Received::new(r));
    }
    assert_eq!(
        p.stdout.text(),
        "nasa: done, 12 files, 3 new\nnatgeo: skipped: This account is private.\na: done, 0 new: Some posts need a sign-in.\nb: failed: That profile doesn't exist.\nc: done, 0 new\nd: done, 1 file, 0 new\n"
    );
}

#[test]
fn says_how_the_list_stopped_going_on_in_the_apps_words() {
    let said = |list: ProfileListView| {
        let p = text();
        p.out.list_end(&Received::new(list));
        assert_eq!(p.stdout.text(), "");
        p.stderr.text()
    };
    use ListRowState::{Done, Failed, Skipped, Waiting};
    assert_eq!(
        said(view(
            ListState::Finished,
            vec![row("a", Done), row("b", Skipped)]
        )),
        "Finished: 1 backed up, 1 skipped\n"
    );
    assert_eq!(
        said(view(
            ListState::Finished,
            vec![row("a", Done), row("b", Failed), row("c", Failed)]
        )),
        "Finished: 1 backed up, 0 skipped, 2 failed\n"
    );
    let message = "Instagram asked TurboDL to slow down 3 times in a row. Continue later.";
    assert_eq!(
        said(ProfileListView {
            message: Some("Slow.".into()),
            ..view(ListState::RateLimited, vec![row("a", Waiting)])
        }),
        "Slow.\n"
    );
    assert_eq!(
        said(view(ListState::RateLimited, vec![row("a", Waiting)])),
        format!("{message}\n")
    );
    assert_eq!(
        said(view(ListState::SignedOut, vec![row("a", Waiting)])),
        "Instagram signed TurboDL out. Sign in, then continue.\n"
    );
    assert_eq!(
        said(ProfileListView {
            message: Some("ignored".into()),
            ..view(ListState::Stopped, vec![row("a", Waiting)])
        }),
        "Stopped. Continue the list in TurboDL.\n"
    );
    assert_eq!(
        said(view(ListState::Running, vec![row("a", Waiting)])),
        "running\n"
    );
    assert_eq!(
        said(ProfileListView {
            message: Some("Waiting 15 minutes.".into()),
            ..view(ListState::SlowedDown, vec![row("a", Waiting)])
        }),
        "Waiting 15 minutes.\n"
    );
}

#[test]
fn prints_each_row_and_then_the_list_as_json_lines() {
    let list = Received::new(view(
        ListState::Finished,
        vec![ProfileListRow {
            files: Some(1),
            fetched: Some(1),
            ..row("nasa", ListRowState::Done)
        }],
    ));
    let p = output(true, false, None);
    for r in list.rows() {
        p.out.list_row(&r);
    }
    p.out.list_end(&list);
    let lines: Vec<Value> = p
        .stdout
        .text()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines,
        [
            json!({"username": "nasa", "state": "done", "files": 1, "fetched": 1}),
            json!({"list": serde_json::to_value(&list.value).unwrap()}),
        ]
    );
    assert_eq!(p.stderr.text(), "");
}

#[test]
fn passes_a_received_list_and_its_rows_through_as_the_app_wrote_them() {
    let raw = r#"{"name":"l","rows":[{"username":"a","state":"done","fetched":2,"later":"x"}],"index":0,"state":"finished","options":{"posts":true,"highlights":false,"tagged":false,"photos":true,"videos":true},"wait":{"min":2,"max":5},"new":1}"#;
    let list: Received<ProfileListView> = serde_json::from_str(raw).unwrap();
    let p = output(true, false, None);
    for r in list.rows() {
        p.out.list_row(&r);
    }
    p.out.list_end(&list);
    assert_eq!(
        p.stdout.text(),
        format!(
            "{{\"username\":\"a\",\"state\":\"done\",\"fetched\":2,\"later\":\"x\"}}\n{{\"list\":{raw}}}\n"
        )
    );
}

// --- a reader that went away ---

struct ClosedPipe;

impl Write for ClosedPipe {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

#[test]
fn goes_on_quietly_when_the_reader_of_stdout_closed_early() {
    let stderr = Sink::default();
    let out = Output::new(
        OutputOptions {
            json: false,
            tty: false,
            columns: None,
        },
        Box::new(ClosedPipe),
        Box::new(stderr.clone()),
    );
    out.event(&file_event("job1", &file("a.zip")));
    out.event(&end_event(&ended("job1", JobState::Done)));
    out.added(&Received::new(make_job("j")));
    out.close();
    assert_eq!(stderr.text(), "job1: done, 0 files\n");
}
