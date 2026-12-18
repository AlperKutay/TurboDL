//! Whole command lines against the stand-in app (port of `apps/desktop/test/cli/main.test.ts`), with in-memory
//! streams and a clock that only moves when the command waits.
//!
//! Adapted from the TS: the Telegram cases are left out (D6: the bot is postponed); in their place
//! `says_there_is_no_telegram_bot_yet_without_turbodl`. Beyond the TS: starting a closed app, its program gone, a closed
//! stdout.

mod common;

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{FakeApi, FakeClock, OnSleep, PATIENCE, list_step, make_job, steps};
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use turbodl_cli::args::help;
use turbodl_cli::run::{Cli, run};
use turbodl_cli::seams::{Clock, Interrupts, SystemClock};
use turbodl_core::api::{ApiLaunch, InstagramLoginResult};
use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::options::{JobOptions, ProfileSaveOptions};
use turbodl_core::instagram::post_list::{InstagramPostInfo, InstagramPostItem};
use turbodl_core::instagram::profile_list::{ListRowState, ListState, ListWait};
use turbodl_core::jobs::model::{
    Job, JobEventBody, JobKind, JobProgress, JobReason, JobRequest, JobState,
};
use turbodl_core::jobs::profile_lists::UNFINISHED;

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

struct ClosedPipe;

impl Write for ClosedPipe {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

#[derive(Default)]
struct Opts {
    tty: bool,
    /// User data folder; the fake app's by default.
    dir: Option<PathBuf>,
    /// Runs on every wait of the command's clock.
    on_sleep: Option<OnSleep>,
    /// The files the command can read, by absolute path.
    files: HashMap<PathBuf, String>,
    /// The command's own timers instead of the clock that only moves when it waits.
    real_clock: bool,
    /// The Ctrl+C a step of the test presses.
    interrupts: Option<Interrupts>,
    /// How starting the app fails.
    spawn_error: Option<io::ErrorKind>,
    /// stdout's reader closed early.
    closed_stdout: bool,
}

struct Running {
    stdout: Sink,
    stderr: Sink,
    spawned: Arc<Mutex<Vec<ApiLaunch>>>,
    clock: Arc<FakeClock>,
    interrupts: Interrupts,
    done: JoinHandle<i32>,
}

impl Running {
    /// Ctrl+C.
    fn interrupt(&self) {
        assert!(self.interrupts.press(), "no Ctrl+C handler");
    }

    async fn done(&mut self) -> i32 {
        tokio::time::timeout(PATIENCE, &mut self.done)
            .await
            .expect("the command never ended")
            .unwrap()
    }

    fn stdout(&self) -> String {
        self.stdout.text()
    }

    fn stderr(&self) -> String {
        self.stderr.text()
    }

    fn spawned(&self) -> Vec<ApiLaunch> {
        self.spawned.lock().unwrap().clone()
    }
}

fn cwd() -> PathBuf {
    std::env::temp_dir().join("turbodl-cli-cwd")
}

/// Runs the command against the fake app.
fn cli(fake: &FakeApi, argv: &[&str], o: Opts) -> Running {
    let (stdout, stderr) = (Sink::default(), Sink::default());
    let spawned = Arc::new(Mutex::new(vec![]));
    let clock = FakeClock::new(o.on_sleep);
    let interrupts = o.interrupts.unwrap_or_default();
    let seen = spawned.clone();
    let spawn_error = o.spawn_error;
    let files = o.files;
    let used_clock: Arc<dyn Clock> = if o.real_clock {
        Arc::new(SystemClock::new())
    } else {
        clock.clone()
    };
    let io = Cli {
        argv: argv.iter().map(|a| a.to_string()).collect(),
        cwd: cwd(),
        stdout: if o.closed_stdout {
            Box::new(ClosedPipe)
        } else {
            Box::new(stdout.clone())
        },
        stderr: Box::new(stderr.clone()),
        tty: o.tty,
        columns: None,
        version: "9.9.9".into(),
        user_data: o.dir.unwrap_or_else(|| fake.dir.path().to_path_buf()),
        spawn: Box::new(move |launch| {
            seen.lock().unwrap().push(launch.clone());
            match spawn_error {
                Some(kind) => Err(io::Error::from(kind)),
                None => Ok(()),
            }
        }),
        clock: used_clock,
        interrupts: interrupts.clone(),
        read_file: Box::new(move |p: &Path| {
            files.get(p).cloned().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("ENOENT: no such file or directory, open '{}'", p.display()),
                )
            })
        }),
    };
    Running {
        stdout,
        stderr,
        spawned,
        clock,
        interrupts,
        done: tokio::spawn(run(io)),
    }
}

fn file(name: &str) -> String {
    std::env::temp_dir()
        .join("turbodl-out")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn requests(fake: &FakeApi) -> Vec<JobRequest> {
    fake.state().requests.clone()
}

fn cancelled(fake: &FakeApi) -> Vec<String> {
    fake.state().cancelled.clone()
}

fn mb(n: u64) -> u64 {
    n * 1_048_576
}

fn done() -> impl FnOnce(&mut Job) {
    |j| j.state = JobState::Done
}

fn state(state: JobState) -> impl FnOnce(&mut Job) {
    move |j| j.state = state
}

fn file_body(path: &str) -> JobEventBody {
    JobEventBody::File {
        path: path.into(),
        existing: None,
    }
}

fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

// --- turbodl get ---

#[tokio::test]
async fn gets_a_link_file_paths_on_stdout_the_end_on_stderr_code_0() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/a.zip", "-d", "out"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.push(
        "job1",
        JobEventBody::State {
            state: JobState::Running,
        },
    );
    fake.push("job1", file_body(&file("a.zip")));
    fake.push(
        "job1",
        JobEventBody::File {
            path: file("b.zip"),
            existing: Some(true),
        },
    );
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert_eq!(
        c.stdout(),
        format!("{}\n{}\n", file("a.zip"), file("b.zip"))
    );
    assert_eq!(c.stderr(), "job1: done, 2 files\n");
    assert_eq!(
        requests(&fake),
        [JobRequest {
            dir: Some(cwd().join("out").to_string_lossy().into_owned()),
            ..JobRequest::url("https://example.com/a.zip")
        }]
    );
    assert_eq!(c.spawned(), []);
}

#[tokio::test]
async fn sends_the_options_the_name_and_nothing_it_wasnt_given() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &[
            "get",
            "https://example.com/v",
            "--name",
            "clip.mp4",
            "--max-height",
            "720",
            "--audio",
        ],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert_eq!(
        requests(&fake),
        [JobRequest {
            name: Some("clip.mp4".into()),
            options: Some(JobOptions {
                max_height: Some(720),
                audio: Some(true),
                ..JobOptions::default()
            }),
            ..JobRequest::url("https://example.com/v")
        }]
    );
}

#[tokio::test]
async fn prints_only_json_lines_on_stdout_with_json() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/a.zip", "--json"],
        Opts {
            tty: true,
            ..Opts::default()
        },
    );
    fake.subscribed("job1", 1).await;
    fake.push(
        "job1",
        JobEventBody::Progress {
            progress: JobProgress {
                done: 0,
                total: Some(1),
                bytes: Some(1024),
                total_bytes: Some(4096),
                speed: Some(512.0),
                note: None,
            },
        },
    );
    fake.push(
        "job1",
        JobEventBody::Warning {
            message: "careful".into(),
        },
    );
    fake.push("job1", file_body(&file("a.zip")));
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert!(c.stdout().ends_with('\n'));
    let events = lines(&c.stdout());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["job", "progress", "warning", "file", "end"]);
    assert!(events.iter().all(|e| e["jobId"] == "job1"));
    assert_eq!(
        events[3],
        json!({"type": "file", "path": file("a.zip"), "jobId": "job1"})
    );
    assert_eq!(c.stderr(), "");
}

fn progress_mb(bytes: u64) -> JobEventBody {
    JobEventBody::Progress {
        progress: JobProgress {
            done: 0,
            total: Some(1),
            bytes: Some(bytes),
            total_bytes: Some(mb(4)),
            speed: Some(mb(1) as f64),
            note: None,
        },
    }
}

#[tokio::test]
async fn prints_no_progress_on_stdout_and_no_carriage_returns_without_a_tty() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/a.zip"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.push("job1", progress_mb(mb(1)));
    fake.push("job1", progress_mb(mb(2)));
    fake.push("job1", file_body(&file("a.zip")));
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert_eq!(c.stdout(), format!("{}\n", file("a.zip")));
    assert!(!c.stdout().contains('\r'));
    assert!(!c.stderr().contains('\r'));
    assert_eq!(c.stderr(), "job1: done, 1 file\n");
}

#[tokio::test]
async fn rewrites_one_progress_line_on_stderr_on_a_terminal_and_keeps_stdout_to_the_paths() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/a.zip"],
        Opts {
            tty: true,
            ..Opts::default()
        },
    );
    fake.subscribed("job1", 1).await;
    fake.push("job1", progress_mb(mb(1)));
    fake.push("job1", file_body(&file("a.zip")));
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert_eq!(c.stdout(), format!("{}\n", file("a.zip")));
    assert!(
        c.stderr()
            .contains("\rjob1  0/1  1.0 MB / 4.0 MB  1.0 MB/s")
    );
    assert!(c.stderr().ends_with("job1: done, 1 file\n"));
}

#[tokio::test]
async fn shows_on_the_progress_line_what_a_job_is_doing_when_it_says() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://www.instagram.com/someone/"],
        Opts {
            tty: true,
            ..Opts::default()
        },
    );
    fake.subscribed("job1", 1).await;
    fake.push(
        "job1",
        JobEventBody::Progress {
            progress: JobProgress {
                done: 2,
                total: Some(7),
                note: Some("Signed out: reading each post from its own page".into()),
                ..JobProgress::default()
            },
        },
    );
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert!(
        c.stderr()
            .contains("\rjob1  2/7  Signed out: reading each post from its own page")
    );
}

#[tokio::test]
async fn prints_warnings_and_why_a_job_failed_on_stderr() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/a.zip"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.push(
        "job1",
        JobEventBody::Warning {
            message: "1 post is shown only to signed-in visitors; sign in to save them.".into(),
        },
    );
    fake.end("job1", |j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::NotFound);
        j.error = Some("That post doesn't exist.".into());
    });
    assert_eq!(c.done().await, 1);
    assert_eq!(c.stdout(), "");
    assert_eq!(
        c.stderr(),
        "job1: warning: 1 post is shown only to signed-in visitors; sign in to save them.\njob1: failed (notFound), 0 files: That post doesn't exist.\n"
    );
}

#[tokio::test]
async fn exits_3_for_a_limited_job_and_4_for_instagrams_slow_down() {
    let fake = FakeApi::start().await;
    let mut limited = cli(
        &fake,
        &["get", "https://www.instagram.com/someone/"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.end("job1", |j| {
        j.state = JobState::Done;
        j.limited = Some(true);
        j.reason = Some(JobReason::SignInRequired);
    });
    assert_eq!(limited.done().await, 3);

    let mut slow = cli(
        &fake,
        &["get", "https://www.instagram.com/p/abc/"],
        Opts::default(),
    );
    fake.subscribed("job2", 1).await;
    fake.end("job2", |j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::RateLimited);
    });
    assert_eq!(slow.done().await, 4);
}

#[tokio::test]
async fn follows_several_links_and_exits_with_the_code_that_comes_first_in_the_order() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &[
            "get",
            "https://example.com/1",
            "https://example.com/2",
            "https://example.com/3",
        ],
        Opts::default(),
    );
    for id in ["job1", "job2", "job3"] {
        fake.subscribed(id, 1).await;
    }
    let urls: Vec<String> = requests(&fake).into_iter().map(|r| r.url).collect();
    assert_eq!(
        urls,
        [
            "https://example.com/1",
            "https://example.com/2",
            "https://example.com/3"
        ]
    );
    fake.push("job2", file_body(&file("2.bin")));
    fake.end("job2", |j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::Error);
        j.error = Some("boom".into());
    });
    fake.push("job1", file_body(&file("1.bin")));
    fake.end("job1", |j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::RateLimited);
    });
    fake.end("job3", |j| {
        j.state = JobState::Done;
        j.limited = Some(true);
        j.reason = Some(JobReason::SignInRequired);
    });
    assert_eq!(c.done().await, 1);
    // each job has a stream of its own, so the two saved files may be printed in either order
    let stdout = c.stdout();
    let mut printed: Vec<&str> = stdout.lines().collect();
    printed.sort_unstable();
    let (one, two) = (file("1.bin"), file("2.bin"));
    let mut expected = vec![one.as_str(), two.as_str()];
    expected.sort_unstable();
    assert_eq!(printed, expected);
    assert!(stdout.ends_with('\n'));
}

#[tokio::test]
async fn cancels_the_followed_jobs_on_ctrl_c_and_exits_130() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/1", "https://example.com/2"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.subscribed("job2", 1).await;
    c.interrupt();
    fake.until(|s| s.cancelled.len() == 2).await;
    let mut seen = cancelled(&fake);
    seen.sort();
    assert_eq!(seen, ["job1", "job2"]);
    fake.end("job1", state(JobState::Cancelled));
    fake.end("job2", state(JobState::Cancelled));
    assert_eq!(c.done().await, 130);
}

#[tokio::test]
async fn exits_130_at_once_on_a_second_ctrl_c_and_lets_go_of_the_streams() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["get", "https://example.com/1"], Opts::default());
    fake.subscribed("job1", 1).await;
    c.interrupt();
    fake.until(|s| s.cancelled.len() == 1).await;
    c.interrupt();
    assert_eq!(c.done().await, 130);
    fake.until(|s| s.listeners("job1") == 0).await;
}

#[tokio::test]
async fn exits_6_when_another_client_cancels_the_job_it_follows() {
    let fake = FakeApi::start().await;
    let mut other = cli(&fake, &["get", "https://example.com/1"], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.end("job1", state(JobState::Cancelled));
    assert_eq!(other.done().await, 6);

    let mut stopped = cli(&fake, &["get", "https://example.com/2"], Opts::default());
    fake.subscribed("job2", 1).await;
    fake.end("job2", |j| {
        j.state = JobState::Cancelled;
        j.reason = Some(JobReason::Stopped);
        j.warnings = vec!["Paused in TurboDL.".into()];
    });
    assert_eq!(stopped.done().await, 6);
    assert_eq!(cancelled(&fake), Vec::<String>::new());
}

#[tokio::test]
async fn exits_5_with_turbodl_quit_when_the_stream_closes_before_the_end() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/1", "https://example.com/2"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.subscribed("job2", 1).await;
    fake.stop().await;
    assert_eq!(c.done().await, 5);
    assert_eq!(c.stderr(), "turbodl: TurboDL quit.\n");
    // each stream looked for the app, 250 ms apart (on one clock, so together for 5 s)
    assert!(!c.clock.sleeps().is_empty());
    assert!(c.clock.sleeps().iter().all(|ms| *ms == 250));
}

#[tokio::test]
async fn looks_for_turbodl_for_5_seconds_after_a_stream_closed() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["get", "https://example.com/1"], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.stop().await;
    assert_eq!(c.done().await, 5);
    // api.json names a port nothing answers on: a ping every 250 ms until 5 s have passed
    assert_eq!(c.clock.sleeps(), vec![250; 20]);
    assert_eq!(c.clock.now(), 5000);
}

#[tokio::test]
async fn keeps_following_a_job_when_turbodl_moves_to_another_port_without_printing_a_file_twice() {
    let fake = FakeApi::start().await;
    let moved = Arc::new(AtomicBool::new(false));
    let (f, m) = (fake.clone(), moved.clone());
    let mut c = cli(
        &fake,
        &["get", "https://example.com/1"],
        Opts {
            on_sleep: Some(Arc::new(move || {
                let (f, m) = (f.clone(), m.clone());
                async move {
                    if !m.swap(true, Ordering::SeqCst) {
                        f.restart().await;
                    }
                }
                .boxed()
            })),
            ..Opts::default()
        },
    );
    fake.subscribed("job1", 1).await;
    fake.push("job1", file_body(&file("a.bin")));
    fake.stop().await;
    fake.subscribed("job1", 2).await;
    fake.push("job1", file_body(&file("b.bin")));
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert!(moved.load(Ordering::SeqCst));
    assert_eq!(
        c.stdout(),
        format!("{}\n{}\n", file("a.bin"), file("b.bin"))
    );
    assert_eq!(c.stderr(), "job1: done, 2 files\n");
}

#[tokio::test]
async fn sends_a_ctrl_cs_cancel_again_when_turbodl_comes_back_on_another_port() {
    let fake = FakeApi::start().await;
    let moved = Arc::new(AtomicBool::new(false));
    let interrupts = Interrupts::default();
    let (f, m, i) = (fake.clone(), moved.clone(), interrupts.clone());
    let mut c = cli(
        &fake,
        &["get", "https://example.com/1"],
        Opts {
            interrupts: Some(interrupts),
            on_sleep: Some(Arc::new(move || {
                let (f, m, i) = (f.clone(), m.clone(), i.clone());
                async move {
                    if !m.swap(true, Ordering::SeqCst) {
                        // Ctrl+C while the stream is cut: its cancel goes to the old, closed port
                        assert!(i.press());
                        f.restart().await;
                    }
                }
                .boxed()
            })),
            ..Opts::default()
        },
    );
    fake.subscribed("job1", 1).await;
    fake.stop().await;
    fake.subscribed("job1", 2).await;
    fake.until(|s| s.cancelled.len() == 1).await;
    assert_eq!(cancelled(&fake), ["job1"]);
    fake.end("job1", state(JobState::Cancelled));
    assert_eq!(c.done().await, 130);
    assert!(moved.load(Ordering::SeqCst));
}

#[tokio::test]
async fn answers_a_usage_error_with_code_2_and_a_bad_request_from_the_api_with_code_2() {
    let fake = FakeApi::start().await;
    let mut usage = cli(&fake, &["get"], Opts::default());
    assert_eq!(usage.done().await, 2);
    assert_eq!(
        usage.stderr(),
        "turbodl: get needs at least one link\nRun turbodl --help.\n"
    );
    assert_eq!(usage.stdout(), "");

    let mut bad = cli(
        &fake,
        &["get", "https://example.com/1", "ftp://example.com/2"],
        Opts::default(),
    );
    assert_eq!(bad.done().await, 2);
    assert_eq!(cancelled(&fake), ["job1"]);
    assert_eq!(
        bad.stderr(),
        "turbodl: TurboDL refused ftp://example.com/2: url\n"
    );
    assert_eq!(bad.stdout(), "");
}

#[tokio::test]
async fn answers_a_usage_error_with_a_json_line_too_with_json() {
    let fake = FakeApi::start().await;
    let mut usage = cli(&fake, &["get", "--json"], Opts::default());
    assert_eq!(usage.done().await, 2);
    assert_eq!(
        usage.stdout(),
        "{\"type\":\"error\",\"message\":\"get needs at least one link\"}\n"
    );
    assert_eq!(
        usage.stderr(),
        "turbodl: get needs at least one link\nRun turbodl --help.\n"
    );
}

#[tokio::test]
async fn exits_5_with_the_never_opened_message_when_there_is_no_api_json() {
    let fake = FakeApi::start().await;
    let empty = tempfile::tempdir().unwrap();
    let mut c = cli(
        &fake,
        &["get", "https://example.com/1"],
        Opts {
            dir: Some(empty.path().to_path_buf()),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 5);
    assert_eq!(
        c.stderr(),
        "turbodl: TurboDL hasn't been opened on this computer yet. Open it once, then try again.\n"
    );
    assert_eq!(c.spawned(), []);

    let mut json = cli(
        &fake,
        &["list", "--json"],
        Opts {
            dir: Some(empty.path().to_path_buf()),
            ..Opts::default()
        },
    );
    assert_eq!(json.done().await, 5);
    assert_eq!(
        serde_json::from_str::<Value>(&json.stdout()).unwrap(),
        json!({"type": "error", "message": "TurboDL hasn't been opened on this computer yet. Open it once, then try again."})
    );
}

#[tokio::test]
async fn starts_turbodl_when_it_is_closed_and_says_when_it_is_not_installed_any_more() {
    let fake = FakeApi::start().await;
    fake.stop().await;
    // the app is closed: the command starts it from api.json's launch, which is gone
    let mut c = cli(
        &fake,
        &["list"],
        Opts {
            spawn_error: Some(io::ErrorKind::NotFound),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 5);
    assert_eq!(
        c.spawned(),
        [ApiLaunch {
            file: "turbodl-test-never-started".into(),
            args: vec!["--hidden".into()],
        }]
    );
    assert_eq!(c.stderr(), "turbodl: TurboDL is not installed any more.\n");
}

#[tokio::test]
async fn starts_turbodl_when_it_is_closed_and_waits_until_it_answers() {
    let fake = FakeApi::start().await;
    fake.stop().await;
    let f = fake.clone();
    let mut c = cli(
        &fake,
        &["list"],
        Opts {
            // the started app opens its port after the first wait
            on_sleep: Some(steps(vec![Box::new(move || {
                async move { f.restart().await }.boxed()
            })])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 0);
    assert_eq!(c.spawned().len(), 1);
    assert_eq!(c.clock.sleeps(), [250]);
}

// --- turbodl wait ---

#[tokio::test]
async fn follows_jobs_it_didnt_start_and_prints_the_files_of_one_that_already_ended() {
    let fake = FakeApi::start().await;
    fake.state().set_job(Job {
        state: JobState::Done,
        files: vec![file("old.bin")],
        ..make_job("old")
    });
    fake.state().set_job(make_job("live"));
    let mut c = cli(&fake, &["wait", "old", "live"], Opts::default());
    fake.subscribed("live", 1).await;
    fake.push("live", file_body(&file("live.bin")));
    fake.end("live", done());
    assert_eq!(c.done().await, 0);
    let mut printed: Vec<String> = c.stdout().split('\n').map(String::from).collect();
    printed.sort();
    let mut expected = vec![String::new(), file("live.bin"), file("old.bin")];
    expected.sort();
    assert_eq!(printed, expected);
    assert_eq!(requests(&fake), []);
}

#[tokio::test]
async fn wait_cancels_on_ctrl_c_like_get() {
    let fake = FakeApi::start().await;
    fake.state().set_job(make_job("live"));
    let mut c = cli(&fake, &["wait", "live"], Opts::default());
    fake.subscribed("live", 1).await;
    c.interrupt();
    fake.until(|s| s.cancelled.len() == 1).await;
    fake.end("live", state(JobState::Cancelled));
    assert_eq!(c.done().await, 130);
}

// --- turbodl add, list, status, cancel ---

#[tokio::test]
async fn adds_jobs_and_prints_their_ids() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["add", "https://example.com/1", "https://example.com/2"],
        Opts::default(),
    );
    assert_eq!(c.done().await, 0);
    assert_eq!(c.stdout(), "job1\njob2\n");
    assert_eq!(c.stderr(), "");
    assert_eq!(fake.listeners("job1"), 0);

    let mut json = cli(
        &fake,
        &["add", "https://example.com/3", "--json"],
        Opts::default(),
    );
    assert_eq!(json.done().await, 0);
    let line: Value = serde_json::from_str(&json.stdout()).unwrap();
    assert_eq!(line["type"], "job");
    assert_eq!(line["jobId"], "job3");
    assert_eq!(line["job"]["id"], "job3");
    assert_eq!(line["job"]["url"], "https://example.com/3");
}

#[tokio::test]
async fn lists_shows_and_cancels_jobs() {
    let fake = FakeApi::start().await;
    fake.state().set_job(Job {
        state: JobState::Done,
        files: vec![file("a.zip")],
        ..make_job("a1")
    });
    fake.state().set_job(Job {
        url: "https://www.instagram.com/p/x/".into(),
        kind: JobKind::InstagramPost,
        reason: Some(JobReason::SignInRequired),
        limited: Some(true),
        ..make_job("b22")
    });

    let mut list = cli(&fake, &["list"], Opts::default());
    assert_eq!(list.done().await, 0);
    assert_eq!(
        list.stdout(),
        "b22  running  instagramPost  https://www.instagram.com/p/x/\na1   done     file           https://example.com/a.zip\n"
    );

    let mut list_json = cli(&fake, &["list", "--json"], Opts::default());
    assert_eq!(list_json.done().await, 0);
    let ids: Vec<Value> = lines(&list_json.stdout())
        .into_iter()
        .map(|l| l["jobId"].clone())
        .collect();
    assert_eq!(ids, [json!("b22"), json!("a1")]);

    let mut status = cli(&fake, &["status", "a1"], Opts::default());
    assert_eq!(status.done().await, 0);
    assert_eq!(
        status.stdout(),
        format!(
            "id: a1\nurl: https://example.com/a.zip\nkind: file\nstate: done\nfile: {}\ncreated: 1970-01-01T00:00:00.001Z\n",
            file("a.zip")
        )
    );

    let mut cancel = cli(&fake, &["cancel", "b22"], Opts::default());
    assert_eq!(cancel.done().await, 0);
    assert_eq!(cancelled(&fake), ["b22"]);
    assert!(cancel.stdout().contains("id: b22\n"));
    assert!(
        cancel
            .stdout()
            .contains("reason: signInRequired\nlimited: true\n")
    );

    let mut json = cli(&fake, &["status", "a1", "--json"], Opts::default());
    assert_eq!(json.done().await, 0);
    let a1 = serde_json::to_value(fake.state().job("a1").unwrap()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&json.stdout()).unwrap(),
        json!({"type": "job", "jobId": "a1", "job": a1})
    );
}

#[tokio::test]
async fn answers_an_unknown_job_id_with_code_1() {
    let fake = FakeApi::start().await;
    let mut status = cli(&fake, &["status", "nope"], Opts::default());
    assert_eq!(status.done().await, 1);
    assert_eq!(status.stderr(), "turbodl: No job nope.\n");

    fake.state().set_job(make_job("a1"));
    let mut cancel = cli(&fake, &["cancel", "nope", "a1"], Opts::default());
    assert_eq!(cancel.done().await, 1);
    assert_eq!(cancelled(&fake), ["a1"]);
    assert_eq!(cancel.stderr(), "turbodl: No job nope.\n");

    let mut wait = cli(&fake, &["wait", "nope"], Opts::default());
    assert_eq!(wait.done().await, 1);
    assert_eq!(wait.stderr(), "turbodl: No job nope.\n");

    let mut json = cli(&fake, &["status", "nope", "--json"], Opts::default());
    assert_eq!(json.done().await, 1);
    assert_eq!(
        serde_json::from_str::<Value>(&json.stdout()).unwrap(),
        json!({"type": "error", "message": "No job nope."})
    );
    assert_eq!(json.stderr(), "turbodl: No job nope.\n");
}

// --- turbodl instagram, help and version ---

#[tokio::test]
async fn logs_in_to_instagram_and_exits_3_when_the_window_was_closed_signed_out() {
    let fake = FakeApi::start().await;
    let mut out = cli(&fake, &["instagram", "login"], Opts::default());
    assert_eq!(out.done().await, 3);
    assert_eq!(out.stdout(), "signedIn: false\n");

    fake.state().instagram = InstagramLoginResult {
        signed_in: true,
        username: Some("someone".into()),
    };
    let mut signed_in = cli(&fake, &["instagram", "login", "--json"], Opts::default());
    assert_eq!(signed_in.done().await, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&signed_in.stdout()).unwrap(),
        json!({"type": "instagram", "signedIn": true, "username": "someone"})
    );

    let mut status = cli(&fake, &["instagram", "status"], Opts::default());
    assert_eq!(status.done().await, 0);
    assert_eq!(status.stdout(), "signedIn: true\nusername: someone\n");

    let mut logout = cli(&fake, &["instagram", "logout"], Opts::default());
    assert_eq!(logout.done().await, 0);
    assert!(fake.state().logged_out);
    assert_eq!(logout.stdout(), "signedIn: false\n");
}

#[tokio::test]
async fn prints_help_and_the_version_without_turbodl() {
    let fake = FakeApi::start().await;
    let empty = tempfile::tempdir().unwrap();
    let opts = || Opts {
        dir: Some(empty.path().to_path_buf()),
        ..Opts::default()
    };
    let mut version = cli(&fake, &["--version"], opts());
    assert_eq!(version.done().await, 0);
    assert_eq!(version.stdout(), "turbodl 9.9.9\n");

    for argv in [&["help"][..], &[], &["-h"], &["list", "--help"]] {
        let mut help_run = cli(&fake, argv, opts());
        assert_eq!(help_run.done().await, 0);
        assert_eq!(help_run.stdout(), help());
        assert_eq!(help_run.stderr(), "");
        assert_eq!(help_run.spawned(), []);
    }
}

#[tokio::test]
async fn says_there_is_no_telegram_bot_yet_without_turbodl() {
    let fake = FakeApi::start().await;
    fake.stop().await;
    let mut status = cli(&fake, &["telegram", "status"], Opts::default());
    assert_eq!(status.done().await, 1);
    assert_eq!(status.stdout(), "");
    assert_eq!(
        status.stderr(),
        "turbodl: This TurboDL has no Telegram bot yet.\n"
    );
    assert_eq!(status.spawned(), []);

    let mut json = cli(&fake, &["telegram", "pair", "--json"], Opts::default());
    assert_eq!(json.done().await, 1);
    assert_eq!(
        json.stdout(),
        "{\"type\":\"error\",\"message\":\"This TurboDL has no Telegram bot yet.\"}\n"
    );
}

// --- turbodl posts ---

const PROFILE: &str = "https://www.instagram.com/someone/";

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

fn post_body(post: InstagramPostInfo) -> JobEventBody {
    JobEventBody::Post {
        post: Box::new(post),
    }
}

#[tokio::test]
async fn prints_one_line_per_post_and_exits_0() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["posts", PROFILE], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.push(
        "job1",
        post_body(InstagramPostInfo {
            pinned: true,
            items: vec![
                item(InstagramMediaKind::Image, "u1"),
                item(InstagramMediaKind::Video, "u2"),
            ],
            ..post("AAA")
        }),
    );
    fake.push(
        "job1",
        post_body(InstagramPostInfo {
            taken_at: None,
            sign_in_only: Some(true),
            ..post("BBB")
        }),
    );
    fake.push(
        "job1",
        post_body(InstagramPostInfo {
            known: Some(true),
            ..post("CCC")
        }),
    );
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    assert_eq!(
        c.stdout(),
        "AAA\t2026-03-01T10:00:00.000Z\t2 items\tpinned\nBBB\t-\t1 item\tsign-in only\nCCC\t2026-03-01T10:00:00.000Z\t1 item\tknown\n"
    );
}

#[tokio::test]
async fn posts_json_prints_each_post_event_as_a_json_line() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["posts", PROFILE, "--json"], Opts::default());
    fake.subscribed("job1", 1).await;
    let p = post("AAA");
    fake.push("job1", post_body(p.clone()));
    fake.end("job1", done());
    assert_eq!(c.done().await, 0);
    let printed = lines(&c.stdout());
    let posts: Vec<&Value> = printed.iter().filter(|l| l["type"] == "post").collect();
    assert_eq!(
        posts,
        [&json!({"type": "post", "jobId": "job1", "post": serde_json::to_value(&p).unwrap()})]
    );
    assert_eq!(printed.last().unwrap()["type"], "end");
}

#[tokio::test]
async fn posts_exits_4_when_the_list_is_rate_limited() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["posts", PROFILE], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.push("job1", post_body(post("AAA")));
    fake.end("job1", |j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::RateLimited);
    });
    assert_eq!(c.done().await, 4);
}

#[tokio::test]
async fn posts_exits_3_when_it_ended_limited_with_its_warnings_on_stderr() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["posts", PROFILE], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.push(
        "job1",
        JobEventBody::Warning {
            message: "Some posts need a sign-in.".into(),
        },
    );
    fake.end("job1", |j| {
        j.state = JobState::Done;
        j.limited = Some(true);
    });
    assert_eq!(c.done().await, 3);
    assert!(
        c.stderr()
            .contains("job1: warning: Some posts need a sign-in.")
    );
    assert_eq!(c.stdout(), "");
}

#[tokio::test]
async fn posts_exits_5_when_the_stream_drops_instead_of_reconnecting() {
    let fake = FakeApi::start().await;
    // a reconnect would wait for api.json to name an app that answers
    let mut c = cli(&fake, &["posts", PROFILE], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.stop().await;
    assert_eq!(c.done().await, 5);
    assert_eq!(c.stderr(), "turbodl: TurboDL quit.\n");
    assert_eq!(c.clock.sleeps(), Vec::<u64>::new());
}

#[tokio::test]
async fn posts_sends_posts_only_with_since_and_limit() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["posts", PROFILE, "--since", "2026-01-02", "--limit", "5"],
        Opts::default(),
    );
    fake.subscribed("job1", 1).await;
    fake.end("job1", done());
    c.done().await;
    assert_eq!(
        requests(&fake),
        [JobRequest {
            options: Some(JobOptions {
                posts_only: Some(true),
                since: Some("2026-01-02T00:00:00.000Z".into()),
                limit: Some(5),
                ..JobOptions::default()
            }),
            ..JobRequest::url(PROFILE)
        }]
    );
}

#[tokio::test]
async fn posts_sends_only_posts_only_without_the_options() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["posts", PROFILE], Opts::default());
    fake.subscribed("job1", 1).await;
    fake.end("job1", done());
    c.done().await;
    assert_eq!(
        requests(&fake),
        [JobRequest {
            options: Some(JobOptions {
                posts_only: Some(true),
                ..JobOptions::default()
            }),
            ..JobRequest::url(PROFILE)
        }]
    );
}

// --- turbodl get --from-file ---

fn list_file() -> PathBuf {
    cwd().join("list.txt")
}

fn with_list(text: &str) -> HashMap<PathBuf, String> {
    HashMap::from([(list_file(), text.to_string())])
}

const ALL: ProfileSaveOptions = ProfileSaveOptions {
    posts: true,
    highlights: false,
    tagged: false,
    photos: true,
    videos: true,
};

#[tokio::test]
async fn backs_up_the_files_profiles_one_after_another_a_line_for_each_as_it_ends_and_exits_0() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n@NatGeo\nNASA\n"),
            on_sleep: Some(steps(vec![
                list_step(&fake, |l| {
                    l.state = ListState::Waiting;
                    l.next_at = Some(9000);
                    l.rows[0].state = ListRowState::Done;
                    l.rows[0].files = Some(12);
                    l.rows[0].fetched = Some(3);
                }),
                list_step(&fake, |l| {
                    l.state = ListState::Running;
                    l.index = 1;
                    l.rows[1].state = ListRowState::Running;
                }),
                list_step(&fake, |l| {
                    l.state = ListState::Finished;
                    l.rows[1].state = ListRowState::Skipped;
                    l.rows[1].note = Some("This account is private.".into());
                }),
            ])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 0);
    let requests = fake.state().list_requests.clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].name, "list.txt");
    assert_eq!(requests[0].usernames, ["nasa", "natgeo"]);
    assert_eq!(requests[0].options, ALL);
    assert_eq!(requests[0].wait, ListWait { min: 2, max: 5 });
    assert_eq!(
        c.stdout(),
        "nasa: done, 12 files, 3 new\nnatgeo: skipped: This account is private.\n"
    );
    assert_eq!(c.stderr(), "Finished: 1 backed up, 1 skipped\n");
    assert_eq!(c.clock.sleeps(), [2000, 2000, 2000]);
    assert_eq!(c.spawned(), []);
}

#[tokio::test]
async fn prints_a_profiles_line_once_even_when_it_ends_in_the_same_poll_as_the_list() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("a\nb\n"),
            on_sleep: Some(steps(vec![
                list_step(&fake, |l| {
                    l.index = 1;
                    l.rows[0].state = ListRowState::Done;
                    l.rows[0].fetched = Some(0);
                    l.rows[0].note = Some("Some posts need a sign-in.".into());
                    l.rows[1].state = ListRowState::Running;
                }),
                list_step(&fake, |_| {}),
                list_step(&fake, |l| {
                    l.state = ListState::Finished;
                    l.rows[1].state = ListRowState::Failed;
                    l.rows[1].note = Some("That profile doesn't exist.".into());
                }),
            ])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 1);
    assert_eq!(
        c.stdout(),
        "a: done, 0 new: Some posts need a sign-in.\nb: failed: That profile doesn't exist.\n"
    );
    assert_eq!(c.stderr(), "Finished: 1 backed up, 0 skipped, 1 failed\n");
}

#[tokio::test]
async fn json_prints_each_profiles_row_as_it_ends_then_the_list() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt", "--json"],
        Opts {
            files: with_list("nasa\nbad name\n"),
            on_sleep: Some(steps(vec![list_step(&fake, |l| {
                l.state = ListState::Finished;
                l.rows[0].state = ListRowState::Done;
                l.rows[0].files = Some(1);
                l.rows[0].fetched = Some(1);
            })])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 0);
    let list = serde_json::to_value(fake.state().list.clone().unwrap()).unwrap();
    assert_eq!(
        lines(&c.stdout()),
        [
            json!({"type": "warning", "message": "Line 2 isn't a profile: bad name"}),
            json!({"username": "nasa", "state": "done", "files": 1, "fetched": 1}),
            json!({"list": list}),
        ]
    );
    assert_eq!(
        c.stderr(),
        "turbodl: warning: Line 2 isn't a profile: bad name\n"
    );
}

#[tokio::test]
async fn warns_about_the_lines_that_arent_profiles_and_backs_up_the_rest() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\nnot a name!\nhttps://www.instagram.com/p/C1/\n"),
            on_sleep: Some(steps(vec![list_step(&fake, |l| {
                l.state = ListState::Finished;
                l.rows[0].state = ListRowState::Done;
                l.rows[0].fetched = Some(2);
            })])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 0);
    assert_eq!(
        c.stderr(),
        "turbodl: warning: Line 2 isn't a profile: not a name!\nturbodl: warning: Line 3 isn't a profile: https://www.instagram.com/p/C1/\nFinished: 1 backed up, 0 skipped\n"
    );
    assert_eq!(fake.state().list_requests[0].usernames, ["nasa"]);
}

#[tokio::test]
async fn sends_the_save_options_and_the_wait_it_was_given() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &[
            "get",
            "--from-file",
            "list.txt",
            "--no-posts",
            "--highlights",
            "--tagged",
            "--videos-only",
            "--wait",
            "0-1",
        ],
        Opts {
            files: with_list("nasa\n"),
            on_sleep: Some(steps(vec![list_step(&fake, |l| {
                l.state = ListState::Finished;
                l.rows[0].state = ListRowState::Done;
            })])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 0);
    let request = fake.state().list_requests[0].clone();
    assert_eq!(
        request.options,
        ProfileSaveOptions {
            posts: false,
            highlights: true,
            tagged: true,
            photos: false,
            videos: true,
        }
    );
    assert_eq!(request.wait, ListWait { min: 0, max: 1 });
}

#[tokio::test]
async fn exits_4_when_instagram_asked_to_slow_down_too_often_3_when_it_signed_turbodl_out_6_when_the_list_was_stopped_elsewhere()
 {
    let fake = FakeApi::start().await;
    let message = "Instagram asked TurboDL to slow down 3 times in a row. Continue later.";
    let ended_as = |fake: &Arc<FakeApi>, state: ListState, message: Option<&str>| {
        let message = message.map(String::from);
        Opts {
            files: with_list("nasa\n"),
            on_sleep: Some(steps(vec![list_step(fake, move |l| {
                l.state = state;
                l.message = message;
                l.rows[0].state = ListRowState::Waiting;
            })])),
            ..Opts::default()
        }
    };
    let mut slow = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        ended_as(&fake, ListState::RateLimited, Some(message)),
    );
    assert_eq!(slow.done().await, 4);
    assert_eq!(slow.stdout(), "");
    assert_eq!(slow.stderr(), format!("{message}\n"));

    fake.state().list = None;
    let mut out = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        ended_as(&fake, ListState::SignedOut, None),
    );
    assert_eq!(out.done().await, 3);
    assert_eq!(
        out.stderr(),
        "Instagram signed TurboDL out. Sign in, then continue.\n"
    );

    fake.state().list = None;
    let mut stopped = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        ended_as(&fake, ListState::Stopped, None),
    );
    assert_eq!(stopped.done().await, 6);
    assert_eq!(stopped.stderr(), "Stopped. Continue the list in TurboDL.\n");
    assert_eq!(fake.state().list_stops, 0);
}

#[tokio::test]
async fn stops_the_list_on_ctrl_c_and_exits_130() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\nnatgeo\n"),
            ..Opts::default()
        },
    );
    fake.until(|s| s.list_reads >= 3).await;
    c.interrupt();
    assert_eq!(c.done().await, 130);
    assert_eq!(fake.state().list_stops, 1);
    assert_eq!(
        fake.state().list.as_ref().map(|l| l.state),
        Some(ListState::Stopped)
    );
    assert_eq!(c.stdout(), "");
    assert_eq!(c.stderr(), "Stopped. Continue the list in TurboDL.\n");
}

#[tokio::test]
async fn cuts_its_2_second_wait_between_two_reads_short_on_ctrl_c() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n"),
            real_clock: true,
            ..Opts::default()
        },
    );
    fake.until(|s| s.list_reads >= 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = Instant::now();
    c.interrupt();
    assert_eq!(c.done().await, 130);
    assert!(began.elapsed() < Duration::from_millis(1000));
    assert_eq!(fake.state().list_stops, 1);
}

#[tokio::test]
async fn list_exits_130_at_once_on_a_second_ctrl_c() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n"),
            ..Opts::default()
        },
    );
    fake.until(|s| s.list_reads >= 2).await;
    c.interrupt();
    c.interrupt();
    assert_eq!(c.done().await, 130);
    // given up, not ended by the stop's answer (which says "Stopped. Continue the list in TurboDL.")
    assert_eq!(c.stderr(), "");
    assert_eq!(c.stdout(), "");
    // the stop the first press sent was let finish before the command ended
    assert_eq!(fake.state().list_stops, 1);
}

#[tokio::test]
async fn lets_the_cancels_of_a_first_ctrl_c_finish_when_a_second_gives_up() {
    let fake = FakeApi::start().await;
    let mut c = cli(&fake, &["get", "https://example.com/1"], Opts::default());
    fake.subscribed("job1", 1).await;
    // both presses before the cancel the first one sent could reach the app
    c.interrupt();
    c.interrupt();
    assert_eq!(c.done().await, 130);
    assert_eq!(cancelled(&fake), ["job1"]);
}

/// A newer app: `/v1/info` answers, and the job's events are `lines`, then the stream closes.
async fn newer_app(lines: &'static str) -> tempfile::TempDir {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let (kind, body) = if head.starts_with("GET /v1/info ") {
                    ("application/json", "{}")
                } else {
                    ("application/x-ndjson", lines)
                };
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let file = json!({
        "api": 1, "version": "9", "port": port, "token": "tok",
        "launch": {"file": "turbodl-test-never-started", "args": ["--hidden"]},
    });
    std::fs::write(dir.path().join("api.json"), file.to_string()).unwrap();
    dir
}

#[tokio::test]
async fn ends_a_job_at_its_end_even_when_a_newer_app_wrote_it() {
    let fake = FakeApi::start().await;
    // a kind and a reason this version doesn't know
    let app = newer_app(concat!(
        r#"{"type":"job","jobId":"n1","job":{"id":"n1","kind":"instagramReel","state":"running"}}"#,
        "\n",
        r#"{"type":"end","jobId":"n1","job":{"id":"n1","kind":"instagramReel","state":"failed","reason":"rateLimited"}}"#,
        "\n",
    ))
    .await;
    let mut c = cli(
        &fake,
        &["wait", "n1"],
        Opts {
            dir: Some(app.path().to_path_buf()),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 4);
    assert_eq!(c.stderr(), "");
    assert_eq!(c.clock.sleeps(), Vec::<u64>::new());
}

#[tokio::test]
async fn exits_1_with_the_apps_words_when_another_list_is_unfinished_2_when_the_app_refuses_the_list()
 {
    let fake = FakeApi::start().await;
    fake.state().list_refusal = Some(UNFINISHED.into());
    let mut busy = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n"),
            ..Opts::default()
        },
    );
    assert_eq!(busy.done().await, 1);
    assert_eq!(
        busy.stderr(),
        "turbodl: Close the list that is there first.\n"
    );

    fake.state().list_refusal =
        Some("Pick at least one of posts, highlights and tagged posts.".into());
    let mut refused = cli(
        &fake,
        &["get", "--from-file", "list.txt", "--no-posts", "--tagged"],
        Opts {
            files: with_list("nasa\n"),
            ..Opts::default()
        },
    );
    assert_eq!(refused.done().await, 2);
    assert_eq!(
        refused.stderr(),
        "turbodl: TurboDL refused the list: Pick at least one of posts, highlights and tagged posts.\n"
    );
    assert_eq!(fake.state().list_stops, 0);
}

#[tokio::test]
async fn refuses_a_file_it_cant_use_with_code_2_before_looking_for_turbodl() {
    let fake = FakeApi::start().await;
    let empty = tempfile::tempdir().unwrap();
    let many: Vec<String> = (0..1001).map(|i| format!("user{i}")).collect();
    let cases: [(Option<String>, String); 4] = [
        (
            None,
            format!("turbodl: Couldn't read {}.\n", list_file().display()),
        ),
        (
            Some("# nothing here\n\n".into()),
            "turbodl: The file holds no profiles.\n".into(),
        ),
        (
            Some("bad!\n".into()),
            "turbodl: warning: Line 1 isn't a profile: bad!\nturbodl: The file holds no profiles.\n"
                .into(),
        ),
        (
            Some(many.join("\n")),
            "turbodl: A list can hold at most 1,000 profiles.\n".into(),
        ),
    ];
    for (text, stderr) in cases {
        let mut c = cli(
            &fake,
            &["get", "--from-file", "list.txt"],
            Opts {
                dir: Some(empty.path().to_path_buf()),
                files: text.map(|t| with_list(&t)).unwrap_or_default(),
                ..Opts::default()
            },
        );
        assert_eq!(c.done().await, 2);
        assert_eq!(c.stderr(), stderr);
        assert_eq!(c.stdout(), "");
        assert_eq!(c.spawned(), []);
    }
    assert!(fake.state().list_requests.is_empty());
}

#[tokio::test]
async fn answers_a_bad_wait_with_the_apps_message_and_code_2() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt", "--wait", "5-2"],
        Opts {
            files: with_list("nasa\n"),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 2);
    assert_eq!(
        c.stderr(),
        "turbodl: Waits are whole minutes from 0 to 1440, the most at least the least.\nRun turbodl --help.\n"
    );
    assert!(fake.state().list_requests.is_empty());
}

#[tokio::test]
async fn exits_6_when_the_list_is_closed_in_turbodl_while_it_is_followed() {
    let fake = FakeApi::start().await;
    let f = fake.clone();
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n"),
            on_sleep: Some(steps(vec![Box::new(move || {
                f.state().list = None;
                async {}.boxed()
            })])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 6);
    assert_eq!(c.stderr(), "turbodl: The list was closed in TurboDL.\n");
}

#[tokio::test]
async fn list_exits_5_with_turbodl_quit_when_the_app_goes_away() {
    let fake = FakeApi::start().await;
    let f = fake.clone();
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n"),
            on_sleep: Some(steps(vec![Box::new(move || {
                async move { f.stop().await }.boxed()
            })])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 5);
    assert_eq!(c.stderr(), "turbodl: TurboDL quit.\n");
}

#[tokio::test]
async fn keeps_following_the_list_when_turbodl_moves_to_another_port() {
    let fake = FakeApi::start().await;
    let (f1, f2) = (fake.clone(), fake.clone());
    let mut c = cli(
        &fake,
        &["get", "--from-file", "list.txt"],
        Opts {
            files: with_list("nasa\n"),
            on_sleep: Some(steps(vec![
                Box::new(move || async move { f1.stop().await }.boxed()),
                Box::new(move || async move { f2.restart().await }.boxed()),
                list_step(&fake, |l| {
                    l.state = ListState::Finished;
                    l.rows[0].state = ListRowState::Done;
                    l.rows[0].fetched = Some(1);
                }),
            ])),
            ..Opts::default()
        },
    );
    assert_eq!(c.done().await, 0);
    assert_eq!(c.stdout(), "nasa: done, 1 new\n");
}

// --- beyond the TS ---

#[tokio::test]
async fn keeps_its_exit_code_when_the_reader_of_stdout_closed_early() {
    let fake = FakeApi::start().await;
    let mut c = cli(
        &fake,
        &["get", "https://example.com/a.zip"],
        Opts {
            closed_stdout: true,
            ..Opts::default()
        },
    );
    fake.subscribed("job1", 1).await;
    fake.push("job1", file_body(&file("a.zip")));
    fake.end("job1", |j| {
        j.state = JobState::Failed;
        j.reason = Some(JobReason::RateLimited);
    });
    assert_eq!(c.done().await, 4);
    assert_eq!(c.stderr(), "job1: failed (rateLimited), 1 file\n");
}
