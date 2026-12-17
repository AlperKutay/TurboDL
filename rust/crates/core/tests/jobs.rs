//! The jobs' records and registry (TS `test/jobs/jobs.test.ts`), plus what the Rust record adds: events in order from
//! several threads, a follow from one moment, a kind that changes, and a job that ends however its runner goes.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use serde_json::json;
use turbodl_core::instagram::backups::StartResult;
use turbodl_core::instagram::lane::{InstagramLane, LaneBackup, LaneDeps};
use turbodl_core::instagram::pacer::SystemClock;
use turbodl_core::instagram::post_list::InstagramPostInfo;
use turbodl_core::jobs::job_record::{JobOutcome, JobRecord};
use turbodl_core::jobs::kind::job_kind_of;
use turbodl_core::jobs::model::{
    Job, JobEvent, JobEventBody, JobKind, JobProgress, JobReason, JobRequest, JobState,
};
use turbodl_core::jobs::registry::{JobRunner, Jobs, JobsOptions};

const URL_A: &str = "https://example.com/a.zip";

fn runner<F, Fut>(f: F) -> JobRunner
where
    F: Fn(JobRecord) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    Arc::new(move |job| f(job).boxed())
}

fn make(run: JobRunner, keep: Option<usize>) -> Jobs {
    let n = Arc::new(AtomicUsize::new(0));
    Jobs::new(JobsOptions {
        run,
        now: Some(Arc::new(|| 1000)),
        new_id: Some(Arc::new(move || {
            format!("j{}", n.fetch_add(1, Ordering::SeqCst) + 1)
        })),
        keep,
    })
}

/// Records every event it hears.
fn events() -> (
    Arc<Mutex<Vec<JobEvent>>>,
    impl Fn(&JobEvent) + Send + Sync + 'static,
) {
    let seen: Arc<Mutex<Vec<JobEvent>>> = Arc::default();
    let push = {
        let seen = seen.clone();
        move |e: &JobEvent| seen.lock().unwrap().push(e.clone())
    };
    (seen, push)
}

fn types(events: &[JobEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e.body {
            JobEventBody::Job { .. } => "job",
            JobEventBody::State { .. } => "state",
            JobEventBody::Progress { .. } => "progress",
            JobEventBody::File { .. } => "file",
            JobEventBody::Post { .. } => "post",
            JobEventBody::Warning { .. } => "warning",
            JobEventBody::End { .. } => "end",
        })
        .collect()
}

/// A gate a runner waits at until the test opens it.
fn gate() -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
    let notify = Arc::new(tokio::sync::Notify::new());
    (notify.clone(), notify)
}

/// Lets the spawned runners run.
async fn flush() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn starts_a_job_queued_with_its_kind_and_runs_it() {
    let ran = Arc::new(AtomicBool::new(false));
    let jobs = make(
        runner({
            let ran = ran.clone();
            move |_job| {
                let ran = ran.clone();
                async move {
                    ran.store(true, Ordering::SeqCst);
                    std::future::pending::<()>().await;
                }
            }
        }),
        None,
    );
    let job = jobs.create(JobRequest::url(URL_A));
    // run up to its first wait before `create` comes back, as the TS runner is
    assert!(ran.load(Ordering::SeqCst));
    assert_eq!(
        serde_json::to_value(&job).unwrap(),
        json!({
            "id": "j1",
            "url": URL_A,
            "kind": "file",
            "state": "queued",
            "warnings": [],
            "files": [],
            "failedItems": 0,
            "progress": { "done": 0 },
            "createdAt": 1000,
        })
    );
    assert_eq!(jobs.get("j1"), Some(job));
    assert_eq!(jobs.get("nope"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn takes_the_lanes_turn_in_the_order_the_jobs_were_created_however_the_threads_run() {
    for _ in 0..20 {
        let lane = InstagramLane::new(LaneDeps {
            clock: Arc::new(SystemClock::new()),
            random: Arc::new(|| 0.0),
            held: Arc::new(|| false),
            settled: Arc::new(|| async {}.boxed()),
        });
        let started: Arc<Mutex<Vec<String>>> = Arc::default();
        let jobs = Jobs::new(JobsOptions::new(runner({
            let (lane, started) = (lane.clone(), started.clone());
            move |job: JobRecord| {
                let (lane, started) = (lane.clone(), started.clone());
                async move {
                    let me = job.request().url.clone();
                    // each job's backup keeps the turn until the job ends
                    lane.backup(job.lane_job(), || {
                        started.lock().unwrap().push(me.clone());
                        async { StartResult::Ok }
                    })
                    .await;
                    job.end(JobOutcome::done());
                }
            }
        })));
        let ids: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|n| jobs.create(JobRequest::url(*n)).id)
            .collect();
        for id in &ids {
            jobs.ended(id).unwrap().await;
        }
        assert_eq!(*started.lock().unwrap(), ["a", "b", "c", "d"]);
    }
}

#[tokio::test]
async fn tells_its_followers_every_change_the_end_last() {
    let (open, wait) = gate();
    let jobs = make(
        runner(move |job| {
            let wait = wait.clone();
            async move {
                wait.notified().await;
                job.start();
                job.file(Path::new("/x/a.jpg"), None);
                job.warn("careful");
                job.end(JobOutcome::done());
            }
        }),
        None,
    );
    let job = jobs.create(JobRequest::url(URL_A));
    let (seen, push) = events();
    jobs.subscribe(&job.id, push).unwrap();
    open.notify_one();
    let last = jobs.ended(&job.id).unwrap().await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(types(&seen), ["state", "file", "warning", "state", "end"]);
    assert!(seen.iter().all(|e| e.job_id == "j1"));
    assert_eq!(
        seen[0].body,
        JobEventBody::State {
            state: JobState::Running
        }
    );
    assert_eq!(
        seen[4].body,
        JobEventBody::End {
            job: Box::new(last.clone())
        }
    );
    assert_eq!(last.state, JobState::Done);
    assert_eq!(last.files, ["/x/a.jpg"]);
    assert_eq!(last.warnings, ["careful"]);
    assert_eq!(last.ended_at, Some(1000));
    assert_eq!(jobs.get("j1"), Some(last));
}

#[tokio::test]
async fn marks_a_limited_job_done_with_sign_in_required() {
    let jobs = make(
        runner(|job| async move {
            job.start();
            job.end(JobOutcome::Done { limited: true });
        }),
        None,
    );
    let id = jobs.create(JobRequest::url(URL_A)).id;
    let job = jobs.ended(&id).unwrap().await;
    assert_eq!(
        (job.state, job.limited, job.reason),
        (JobState::Done, Some(true), Some(JobReason::SignInRequired))
    );
}

fn post(code: &str) -> InstagramPostInfo {
    InstagramPostInfo {
        code: code.into(),
        url: format!("https://www.instagram.com/p/{code}/"),
        taken_at: None,
        pinned: false,
        owner: Some("u".into()),
        caption: None,
        tagged_users: Vec::new(),
        sign_in_only: None,
        known: None,
        items: Vec::new(),
    }
}

#[tokio::test]
async fn emits_a_post_event_and_counts_it_in_progress() {
    let (open, wait) = gate();
    let jobs = make(
        runner(move |job| {
            let wait = wait.clone();
            async move {
                wait.notified().await;
                job.start();
                job.post(post("C1"));
                job.post(post("C2"));
                job.end(JobOutcome::done());
            }
        }),
        None,
    );
    let job = jobs.create(JobRequest::url(URL_A));
    let (seen, push) = events();
    jobs.subscribe(&job.id, push).unwrap();
    open.notify_one();
    let last = jobs.ended(&job.id).unwrap().await;
    let seen = seen.lock().unwrap().clone();
    let posts: Vec<_> = seen
        .iter()
        .filter_map(|e| match &e.body {
            JobEventBody::Post { post } => Some((e.job_id.as_str(), post.code.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(posts, [("j1", "C1"), ("j1", "C2")]);
    assert_eq!(last.progress.done, 2);
}

#[tokio::test]
async fn sends_no_post_event_once_ended() {
    let (open, wait) = gate();
    let jobs = make(
        runner(move |job| {
            let wait = wait.clone();
            async move {
                wait.notified().await;
                job.end(JobOutcome::cancelled());
                job.post(post("C1"));
            }
        }),
        None,
    );
    let job = jobs.create(JobRequest::url(URL_A));
    let (seen, push) = events();
    jobs.subscribe(&job.id, push).unwrap();
    open.notify_one();
    let last = jobs.ended(&job.id).unwrap().await;
    assert!(!types(&seen.lock().unwrap()).contains(&"post"));
    assert_eq!(last.progress.done, 0);
}

#[tokio::test]
async fn counts_its_followers() {
    let jobs = make(runner(|_job| std::future::pending()), None);
    let job = jobs.create(JobRequest::url(URL_A));
    let record = jobs.record(&job.id).unwrap();
    assert_eq!(record.followers(), 0);
    let off = jobs.subscribe(&job.id, |_| {}).unwrap();
    assert_eq!(record.followers(), 1);
    off.unsubscribe();
    assert_eq!(record.followers(), 0);
}

#[tokio::test]
async fn tells_when_a_client_first_follows_it_or_when_it_is_cancelled_first() {
    let jobs = make(runner(|_job| std::future::pending()), None);
    let followed_job = jobs
        .record(&jobs.create(JobRequest::url(URL_A)).id)
        .unwrap();
    let mut waiting = Box::pin(followed_job.followed());
    flush().await;
    assert_eq!((&mut waiting).now_or_never(), None);
    jobs.subscribe(followed_job.id(), |_| {}).unwrap();
    // a lost wake-up fails rather than hangs
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the follow didn't end the wait");
    // a follower already there: at once
    assert_eq!(followed_job.followed().now_or_never(), Some(()));
    let cancelled = jobs
        .record(&jobs.create(JobRequest::url(URL_A)).id)
        .unwrap();
    let still_waiting = cancelled.followed();
    jobs.cancel(cancelled.id());
    tokio::time::timeout(Duration::from_secs(5), still_waiting)
        .await
        .expect("the cancel didn't end the wait");
    assert_eq!(cancelled.followers(), 0);
}

/// What the TS does that its tests leave out: a follower that left before the call is none, one that comes and goes
/// after it still counts (the TS resolves the wait as it subscribes), a job cancelled before the call answers at once,
/// and a job dropped (its runner gone) lets the wait go.
#[tokio::test]
async fn waits_for_a_follower_as_the_typescript_does() {
    let left = record();
    left.subscribe(|_| {}).unsubscribe();
    let mut waiting = Box::pin(left.followed());
    flush().await;
    assert_eq!((&mut waiting).now_or_never(), None);
    let came_and_went = left.subscribe(|_| {});
    came_and_went.unsubscribe();
    assert_eq!(waiting.now_or_never(), Some(()));

    let cancelled = record();
    cancelled.cancel();
    assert_eq!(cancelled.followed().now_or_never(), Some(()));

    let dropped = record();
    let waiting = dropped.followed();
    drop(dropped);
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("a dropped job lets its wait go");
}

#[test]
fn tells_a_new_kind_as_the_job_and_nothing_for_the_same_kind_or_once_ended() {
    let job = record();
    let (seen, push) = events();
    job.subscribe(push);
    job.set_kind(JobKind::File);
    job.set_kind(JobKind::Media);
    job.end(JobOutcome::done());
    job.set_kind(JobKind::InstagramPost);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(types(&seen), ["job", "state", "end"]);
    let JobEventBody::Job { job: told } = &seen[0].body else {
        unreachable!()
    };
    assert_eq!(told.kind, JobKind::Media);
    assert_eq!(told.state, JobState::Queued);
    assert_eq!(job.view().kind, JobKind::Media);
}

#[tokio::test]
async fn ends_a_job_whose_runner_panics_as_failed_with_the_message() {
    let jobs = make(runner(|_job| async { panic!("boom") }), None);
    let id = jobs.create(JobRequest::url(URL_A)).id;
    let job = jobs.ended(&id).unwrap().await;
    assert_eq!(
        (job.state, job.reason, job.error.as_deref()),
        (JobState::Failed, Some(JobReason::Error), Some("boom"))
    );
}

#[tokio::test]
async fn ends_a_job_whose_runner_returns_without_a_result_as_failed() {
    let jobs = make(runner(|_job| async {}), None);
    let id = jobs.create(JobRequest::url(URL_A)).id;
    let job = jobs.ended(&id).unwrap().await;
    assert_eq!(
        (job.state, job.reason, job.error.as_deref()),
        (
            JobState::Failed,
            Some(JobReason::Error),
            Some("The job ended without a result.")
        )
    );
}

#[tokio::test]
async fn cancels_the_runners_token_fires_and_a_queued_job_ends_cancelled_at_once_cancelling_again_or_after_the_end_changes_nothing()
 {
    let token = Arc::new(Mutex::new(None));
    let jobs = make(
        runner({
            let token = token.clone();
            move |job| {
                *token.lock().unwrap() = Some(job.cancel_token().clone());
                std::future::pending()
            }
        }),
        None,
    );
    let job = jobs.create(JobRequest::url(URL_A));
    flush().await;
    let (seen, push) = events();
    jobs.subscribe(&job.id, push).unwrap();
    let first = jobs.cancel(&job.id).unwrap();
    assert!(token.lock().unwrap().as_ref().unwrap().is_cancelled());
    assert_eq!(
        (first.state, first.ended_at),
        (JobState::Cancelled, Some(1000))
    );
    assert_eq!(types(&seen.lock().unwrap()), ["state", "end"]);
    assert_eq!(jobs.cancel(&job.id), Some(first));
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(
        jobs.ended(&job.id).unwrap().await.state,
        JobState::Cancelled
    );
    assert_eq!(jobs.cancel("nope"), None);
}

#[tokio::test]
async fn leaves_a_running_job_to_its_runner_when_cancelled() {
    let jobs = make(
        runner(|job| async move {
            job.start();
            job.cancel_token().cancelled().await;
            job.end(JobOutcome::Cancelled {
                reason: Some(JobReason::Stopped),
                error: None,
            });
        }),
        None,
    );
    let id = jobs.create(JobRequest::url(URL_A)).id;
    flush().await;
    assert_eq!(jobs.cancel(&id).unwrap().state, JobState::Running);
    let job = jobs.ended(&id).unwrap().await;
    assert_eq!(
        (job.state, job.reason),
        (JobState::Cancelled, Some(JobReason::Stopped))
    );
}

#[tokio::test]
async fn throttles_progress_events_but_keeps_the_latest_values_in_view() {
    let t = Arc::new(AtomicI64::new(0));
    let record: Arc<Mutex<Option<JobRecord>>> = Arc::default();
    let jobs = Jobs::new(JobsOptions {
        run: runner({
            let record = record.clone();
            move |job| {
                *record.lock().unwrap() = Some(job);
                std::future::pending()
            }
        }),
        now: Some(Arc::new({
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        })),
        new_id: Some(Arc::new(|| "p".to_string())),
        keep: None,
    });
    jobs.create(JobRequest::url(URL_A));
    flush().await;
    let (seen, push) = events();
    jobs.subscribe("p", push).unwrap();
    let rec = record.lock().unwrap().clone().unwrap();
    let done = |n| JobProgress {
        done: n,
        ..JobProgress::default()
    };
    rec.progress(done(1));
    t.store(100, Ordering::SeqCst);
    rec.progress(done(2));
    assert_eq!(rec.view().progress, done(2));
    assert_eq!(seen.lock().unwrap().len(), 1);
    t.store(300, Ordering::SeqCst);
    rec.progress(done(3));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].body, JobEventBody::Progress { progress: done(3) });
}

#[tokio::test]
async fn keeps_the_newest_200_jobs_dropping_only_ended_ones() {
    let all = make(
        runner(|job| async move { job.end(JobOutcome::done()) }),
        None,
    );
    for _ in 0..201 {
        all.create(JobRequest::url(URL_A));
        // the TS runner ends its job inside `create`
        flush().await;
    }
    assert_eq!(all.list().len(), 200);
    assert_eq!(all.get("j1"), None);
    assert_eq!(all.list()[0].id, "j201");

    let first = Arc::new(AtomicBool::new(true));
    let mixed = make(
        runner(move |job| {
            let first = first.swap(false, Ordering::SeqCst);
            async move {
                if first {
                    job.start();
                    return std::future::pending().await;
                }
                job.end(JobOutcome::done());
            }
        }),
        None,
    );
    for _ in 0..201 {
        mixed.create(JobRequest::url(URL_A));
        flush().await;
    }
    assert_eq!(mixed.list().len(), 200);
    assert!(mixed.get("j1").is_some());
    assert_eq!(mixed.get("j2"), None);
}

#[tokio::test]
async fn never_drops_the_job_just_created_though_it_ended_at_once_and_every_other_one_is_live() {
    let live = Arc::new(AtomicI64::new(3));
    let jobs = make(
        runner(move |job| {
            let live = live.fetch_sub(1, Ordering::SeqCst) > 0;
            async move {
                if live {
                    job.start();
                    return std::future::pending().await;
                }
                job.end(JobOutcome::failed(JobReason::RateLimited, "Slow down."));
            }
        }),
        Some(3),
    );
    for _ in 0..3 {
        jobs.create(JobRequest::url(URL_A));
        flush().await;
    }
    let id = jobs.create(JobRequest::url(URL_A)).id;
    flush().await;
    // a fifth job trims nothing still live; the fourth, ended, is the oldest that may go
    let job = jobs.get(&id).unwrap();
    assert_eq!(
        (job.id.as_str(), job.state, job.reason),
        ("j4", JobState::Failed, Some(JobReason::RateLimited))
    );
    assert_eq!(jobs.ended(&id).unwrap().await.state, JobState::Failed);
    assert_eq!(jobs.list().len(), 4);
}

#[test]
fn reads_each_address_as_its_kind() {
    let highlight = format!(
        "https://www.instagram.com/s/{}/",
        "aGlnaGxpZ2h0OjE=" // base64 of "highlight:1"
    );
    for (url, kind) in [
        ("https://www.instagram.com/p/ABC/", JobKind::InstagramPost),
        (
            "https://www.instagram.com/reel/ABC/",
            JobKind::InstagramPost,
        ),
        (
            "https://www.instagram.com/stories/u/1/",
            JobKind::InstagramStory,
        ),
        (
            "https://www.instagram.com/stories/highlights/1/",
            JobKind::InstagramHighlight,
        ),
        (highlight.as_str(), JobKind::InstagramHighlight),
        (
            "https://instagram.com/NASA?igsh=abc",
            JobKind::InstagramProfile,
        ),
        (
            "https://www.instagram.com/u/saved/",
            JobKind::InstagramSaved,
        ),
        ("https://www.instagram.com/explore/", JobKind::File),
        ("https://example.com/a.zip", JobKind::File),
    ] {
        assert_eq!(job_kind_of(url), kind, "{url}");
    }
}

// --- what the Rust record adds ---

fn record() -> JobRecord {
    JobRecord::new(
        "j1",
        JobRequest::url(URL_A),
        JobKind::File,
        Arc::new(|| 1000),
    )
}

#[test]
fn writes_a_job_and_its_events_in_the_apis_json_shapes() {
    let job = record();
    let (seen, push) = events();
    job.subscribe(push);
    job.start();
    job.file(Path::new("/x/a.jpg"), Some(false));
    job.file(Path::new("/x/b.jpg"), None);
    job.progress(JobProgress {
        done: 1,
        total: Some(2),
        note: Some("n".into()),
        ..JobProgress::default()
    });
    job.fail_item();
    job.end(JobOutcome::Failed {
        reason: JobReason::Error,
        error: "e".into(),
        missed_items: Some(1),
    });
    let seen: Vec<serde_json::Value> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();
    assert_eq!(
        seen[0],
        json!({ "type": "state", "state": "running", "jobId": "j1" })
    );
    assert_eq!(
        seen[1],
        json!({ "type": "file", "path": "/x/a.jpg", "existing": false, "jobId": "j1" })
    );
    assert_eq!(
        seen[2],
        json!({ "type": "file", "path": "/x/b.jpg", "jobId": "j1" })
    );
    assert_eq!(
        seen[3],
        json!({ "type": "progress", "progress": { "done": 1, "total": 2, "note": "n" }, "jobId": "j1" })
    );
    assert_eq!(
        seen[4],
        json!({ "type": "state", "state": "failed", "jobId": "j1" })
    );
    assert_eq!(
        seen[5]["job"],
        json!({
            "id": "j1",
            "url": URL_A,
            "kind": "file",
            "state": "failed",
            "reason": "error",
            "error": "e",
            "warnings": [],
            "files": ["/x/a.jpg", "/x/b.jpg"],
            "failedItems": 1,
            "missedItems": 1,
            "progress": { "done": 1, "total": 2, "note": "n" },
            "createdAt": 1000,
            "endedAt": 1000,
        })
    );
}

#[test]
fn tells_nothing_once_ended_and_keeps_a_cancels_reason_and_error_only_when_given() {
    let job = record();
    let (seen, push) = events();
    job.subscribe(push);
    job.end(JobOutcome::stopped("The backup was stopped in TurboDL."));
    job.file(Path::new("/x"), None);
    job.warn("late");
    job.fail_item();
    job.start();
    job.end(JobOutcome::done());
    assert_eq!(types(&seen.lock().unwrap()), ["state", "end"]);
    let view = job.view();
    assert_eq!(
        (
            view.state,
            view.reason,
            view.error.as_deref(),
            view.failed_items
        ),
        (
            JobState::Cancelled,
            Some(JobReason::Stopped),
            Some("The backup was stopped in TurboDL."),
            0
        )
    );
    let plain = record();
    plain.end(JobOutcome::cancelled());
    assert_eq!((plain.view().reason, plain.view().error), (None, None));
}

#[test]
fn lets_a_listener_unsubscribe_and_change_the_job_from_inside_its_own_call() {
    let job = record();
    let (seen, push) = events();
    let me: Arc<Mutex<Option<turbodl_core::jobs::job_record::Unsubscribe>>> = Arc::default();
    let unsubscribe = job.subscribe({
        let me = me.clone();
        let job = job.clone();
        move |e: &JobEvent| {
            if let JobEventBody::State {
                state: JobState::Running,
            } = e.body
            {
                // the job hears it after this call, in order
                job.warn("from a listener");
                if let Some(unsubscribe) = me.lock().unwrap().take() {
                    unsubscribe.unsubscribe();
                }
            }
        }
    });
    *me.lock().unwrap() = Some(unsubscribe);
    job.subscribe(push);
    job.start();
    job.warn("after");
    let seen = seen.lock().unwrap();
    assert_eq!(types(&seen), ["state", "warning", "warning"]);
    assert_eq!(
        seen[1].body,
        JobEventBody::Warning {
            message: "from a listener".into()
        }
    );
    assert_eq!(job.view().warnings, ["from a listener", "after"]);
}

#[test]
fn keeps_going_past_a_listener_that_panics() {
    let job = record();
    job.subscribe(|_: &JobEvent| panic!("broken follower"));
    let (seen, push) = events();
    job.subscribe(push);
    job.start();
    job.end(JobOutcome::done());
    assert_eq!(types(&seen.lock().unwrap()), ["state", "state", "end"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tells_each_follower_everything_after_the_view_it_was_given_however_the_threads_run() {
    for _ in 0..50 {
        let job = record();
        job.start();
        let writer = {
            let job = job.clone();
            tokio::spawn(async move {
                for n in 0..200 {
                    job.file(Path::new(&format!("/f/{n}")), Some(false));
                    if n % 50 == 0 {
                        tokio::task::yield_now().await;
                    }
                }
                job.end(JobOutcome::done());
            })
        };
        tokio::task::yield_now().await;
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let (view, _unsubscribe) = job.follow({
            let heard = heard.clone();
            move |e: &JobEvent| {
                if let JobEventBody::File { path, .. } = &e.body {
                    heard.lock().unwrap().push(path.clone());
                }
            }
        });
        let last = job.ended().await;
        writer.await.unwrap();
        let mut files = view.files.clone();
        files.extend(heard.lock().unwrap().iter().cloned());
        // nothing missed, nothing told twice, in order: everything the job heard by its end
        assert_eq!(files, last.files);
        assert_eq!(files.len(), 200);
    }
}

#[tokio::test]
async fn tells_the_jobs_end_only_once_its_events_before_it_were_told() {
    let job = record();
    let slow_done = Arc::new(AtomicBool::new(false));
    let (inside_tx, inside) = std::sync::mpsc::channel();
    let inside_tx = Mutex::new(inside_tx);
    job.subscribe({
        let slow_done = slow_done.clone();
        move |e: &JobEvent| {
            if matches!(e.body, JobEventBody::File { .. }) {
                let _ = inside_tx.lock().unwrap().send(());
                std::thread::sleep(Duration::from_millis(50));
                slow_done.store(true, Ordering::SeqCst);
            }
        }
    });
    let ended = job.ended();
    let writer = {
        let job = job.clone();
        std::thread::spawn(move || job.file(Path::new("/a"), Some(false)))
    };
    // the file is being told (the listener is inside) before the job ends
    inside.recv_timeout(Duration::from_secs(10)).unwrap();
    // ended from another thread while the file is still being told: the end waits for it
    job.end(JobOutcome::done());
    let _ = ended.await;
    assert!(slow_done.load(Ordering::SeqCst));
    writer.join().unwrap();
}

#[tokio::test]
async fn follows_a_job_created_from_before_its_runner_starts() {
    let jobs = Jobs::new(JobsOptions::new(runner(|job| async move {
        job.start();
        job.file(Path::new("/a"), Some(false));
        job.end(JobOutcome::done());
    })));
    let (seen, push) = events();
    let (job, _unsubscribe) = jobs.create_followed(JobRequest::url(URL_A), push);
    assert_eq!(job.state, JobState::Queued);
    jobs.ended(&job.id).unwrap().await;
    assert_eq!(
        types(&seen.lock().unwrap()),
        ["state", "file", "state", "end"]
    );
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn ends_a_job_whose_runners_task_was_dropped() {
    let jobs = Jobs::new(JobsOptions::new(runner(|job| async move {
        job.start();
        std::future::pending::<()>().await;
    })));
    // the runner's task lives on a runtime that goes away: its future is dropped without ending the job
    let first = runtime();
    let id = first.block_on(async {
        let id = jobs.create(JobRequest::url(URL_A)).id;
        flush().await;
        id
    });
    assert_eq!(jobs.get(&id).unwrap().state, JobState::Running);
    drop(first);
    let ended = runtime().block_on(jobs.ended(&id).unwrap());
    assert_eq!(
        (ended.state, ended.error.as_deref()),
        (JobState::Failed, Some("The job ended without a result."))
    );
    assert!(jobs.record(&id).unwrap().cancel_token().is_cancelled());
}

#[tokio::test]
async fn lets_go_of_the_lanes_turn_when_a_job_holding_it_is_dropped_before_its_end() {
    let lane = InstagramLane::new(LaneDeps {
        clock: Arc::new(SystemClock::new()),
        random: Arc::new(|| 0.0),
        held: Arc::new(|| false),
        settled: Arc::new(|| async {}.boxed()),
    });
    let holder = record();
    // its first part takes the turn, which it keeps until it ends
    assert_eq!(
        lane.backup(holder.lane_job(), || async { StartResult::Ok })
            .await,
        LaneBackup::Answer(StartResult::Ok)
    );
    let next = JobRecord::new("j2", JobRequest::url(URL_A), JobKind::File, Arc::new(|| 0));
    let waiting = {
        let lane = lane.clone();
        let next = next.clone();
        tokio::spawn(async move {
            lane.backup(next.lane_job(), || async { StartResult::Ok })
                .await
        })
    };
    flush().await;
    assert!(!waiting.is_finished());
    drop(holder);
    let started = tokio::time::timeout(Duration::from_secs(5), waiting).await;
    assert_eq!(
        started.unwrap().unwrap(),
        LaneBackup::Answer(StartResult::Ok)
    );
}

#[tokio::test]
async fn ends_a_record_dropped_before_its_end_for_whoever_waits_for_it() {
    let job = record();
    let token = job.cancel_token().clone();
    let ended = job.ended();
    let lane_ended = job.lane_job().ended_token().clone();
    drop(job);
    let last: Job = ended.await;
    assert_eq!(
        (last.state, last.error.as_deref()),
        (JobState::Failed, Some("The job ended without a result."))
    );
    assert!(token.is_cancelled());
    assert!(lane_ended.is_cancelled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn frees_the_lane_before_anyone_hears_that_the_job_holding_it_ended() {
    let lane = InstagramLane::new(LaneDeps {
        clock: Arc::new(SystemClock::new()),
        random: Arc::new(|| 0.0),
        held: Arc::new(|| false),
        settled: Arc::new(|| async {}.boxed()),
    });
    let jobs = Jobs::new(JobsOptions::new(runner({
        let lane = lane.clone();
        move |job: JobRecord| {
            let lane = lane.clone();
            async move {
                lane.backup(job.lane_job(), || async { StartResult::Ok })
                    .await;
                tokio::task::yield_now().await;
                job.end(JobOutcome::done());
            }
        }
    })));
    for _ in 0..100 {
        let id = jobs.create(JobRequest::url(URL_A)).id;
        jobs.ended(&id).unwrap().await;
        assert!(!lane.busy());
    }
}

#[tokio::test]
async fn hands_a_followed_job_its_end_even_once_it_is_no_longer_kept() {
    let jobs = make(
        runner(|job| async move { job.end(JobOutcome::done()) }),
        Some(1),
    );
    let (_seen, push) = events();
    let (first, _unsubscribe, ended) = jobs.create_followed_with_end(JobRequest::url(URL_A), push);
    // the next job's start lets go of the first, which has ended
    jobs.create(JobRequest::url(URL_A));
    assert!(jobs.get(&first.id).is_none());
    let job = tokio::time::timeout(Duration::from_secs(5), ended)
        .await
        .expect("its end");
    assert_eq!((job.id, job.state), (first.id, JobState::Done));
}
