//! The Instagram jobs' lane (TS `instagram-lane.test.ts`, and the read slot's cases of `instagram-job.test.ts`): its
//! turn, its backup slot waits and slow-downs, and its read slot, on Tokio's paused clock.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::backups::{BACKUP_RUNNING, StartReason, StartResult};
use turbodl_core::instagram::lane::{
    CalledOff, InstagramLane, LaneBackup, LaneDeps, LaneJob, slowed_down,
};
use turbodl_core::instagram::pacer::{SLOW_DOWN, SystemClock};

/// What the tests change of the lane's world: Instagram's slow-down, the backup slot, the random draws.
struct World {
    held: Arc<AtomicBool>,
    /// `true` while no backup goes on.
    free: watch::Sender<bool>,
    /// The draws in turn; the last stays.
    draws: Arc<Mutex<Vec<f64>>>,
}

fn world() -> (InstagramLane, World) {
    let held = Arc::new(AtomicBool::new(false));
    let free = watch::Sender::new(true);
    let draws = Arc::new(Mutex::new(vec![0.0]));
    let lane = InstagramLane::new(LaneDeps {
        clock: Arc::new(SystemClock::new()),
        random: Arc::new({
            let draws = draws.clone();
            move || {
                let mut draws = draws.lock().unwrap();
                if draws.len() > 1 {
                    draws.remove(0)
                } else {
                    draws[0]
                }
            }
        }),
        held: Arc::new({
            let held = held.clone();
            move || held.load(Ordering::SeqCst)
        }),
        settled: Arc::new({
            let free = free.subscribe();
            move || {
                let mut free = free.clone();
                async move {
                    let _ = free.wait_for(|free| *free).await;
                }
                .boxed()
            }
        }),
    });
    (lane, World { held, free, draws })
}

/// A lane whose clock never matters and whose backup slot is always free.
fn lane() -> InstagramLane {
    world().0
}

struct Job {
    lane: LaneJob,
    cancel: CancellationToken,
    ended: CancellationToken,
}

impl Job {
    fn new() -> Self {
        let cancel = CancellationToken::new();
        let ended = CancellationToken::new();
        Self {
            lane: LaneJob::new(cancel.clone(), ended.clone()),
            cancel,
            ended,
        }
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }

    fn end(&self) {
        self.ended.cancel();
    }
}

/// Lets everything that is ready run (no time passes).
async fn flush() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// A start that answers `result` and counts its calls.
fn starts(
    result: StartResult,
) -> (
    Arc<AtomicUsize>,
    impl FnMut() -> futures_util::future::Ready<StartResult>,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    (calls, move || {
        counted.fetch_add(1, Ordering::SeqCst);
        futures_util::future::ready(result.clone())
    })
}

fn ok() -> LaneBackup {
    LaneBackup::Answer(StartResult::Ok)
}

fn spawn_backup(
    lane: &InstagramLane,
    job: &Job,
    result: StartResult,
) -> tokio::task::JoinHandle<LaneBackup> {
    let lane = lane.clone();
    let job = job.lane.clone();
    tokio::spawn(async move {
        lane.backup(&job, move || futures_util::future::ready(result.clone()))
            .await
    })
}

// --- the turn (TS instagram-lane.test.ts) ---

#[tokio::test(start_paused = true)]
async fn is_busy_while_a_job_holds_the_turn_or_waits_for_it_and_free_once_they_end() {
    let l = lane();
    assert!(!l.busy());
    let (a, b) = (Job::new(), Job::new());
    assert_eq!(l.backup(&a.lane, starts(StartResult::Ok).1).await, ok());
    // a keeps the turn after its backup started, until it ends
    assert!(l.busy());
    let second = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    a.end();
    flush().await;
    // the turn went to b, which waited for it
    assert!(l.busy());
    assert_eq!(second.await.unwrap(), ok());
    b.end();
    flush().await;
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn counts_a_job_that_reads_as_ended_no_more_though_it_holds_the_turn_until_its_end() {
    let l = lane();
    let (a, b) = (Job::new(), Job::new());
    assert_eq!(l.backup(&a.lane, starts(StartResult::Ok).1).await, ok());
    a.lane.ending();
    assert!(!l.busy());
    // a job waiting behind it still counts, and gets the turn only at the end
    let second = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    assert!(l.busy());
    assert!(!second.is_finished());
    a.lane.end();
    assert_eq!(second.await.unwrap(), ok());
    b.lane.ending();
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn leaves_a_cancelled_waiting_job_out() {
    let l = lane();
    let (a, b) = (Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let waiting = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    b.cancel();
    assert_eq!(waiting.await.unwrap(), LaneBackup::Cancelled);
    assert!(l.busy());
    a.end();
    flush().await;
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn is_free_again_after_a_job_whose_backup_was_refused() {
    let l = lane();
    let a = Job::new();
    let private = StartResult::refused("This account is private.", StartReason::Private);
    assert_eq!(
        l.backup(&a.lane, starts(private.clone()).1).await,
        LaneBackup::Answer(private)
    );
    assert!(!l.busy());
}

// --- the turn, beyond the TS file's cases ---

#[tokio::test(start_paused = true)]
async fn gives_the_turn_to_the_waiting_jobs_in_arrival_order() {
    let l = lane();
    let (a, b, c) = (Job::new(), Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let second = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    let third = spawn_backup(&l, &c, StartResult::Ok);
    flush().await;
    a.end();
    flush().await;
    assert!(second.is_finished());
    assert!(!third.is_finished());
    b.end();
    assert_eq!(third.await.unwrap(), ok());
    assert_eq!(second.await.unwrap(), ok());
}

/// On a runtime with several threads too: the job is in the lane before its end is watched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gives_the_turn_straight_back_for_a_job_that_already_ended() {
    for _ in 0..50 {
        let l = lane();
        let a = Job::new();
        a.end();
        assert_eq!(l.backup(&a.lane, starts(StartResult::Ok).1).await, ok());
        for _ in 0..1000 {
            if !l.busy() {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_micros(50));
        }
        assert!(!l.busy());
    }
}

#[tokio::test(start_paused = true)]
async fn lets_the_job_holding_the_turn_start_its_next_part_before_the_jobs_waiting() {
    let l = lane();
    let (a, b) = (Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let waiting = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    assert_eq!(l.backup(&a.lane, starts(StartResult::Ok).1).await, ok());
    assert!(!waiting.is_finished());
    a.end();
    assert_eq!(waiting.await.unwrap(), ok());
}

#[tokio::test(start_paused = true)]
async fn answers_cancelled_without_starting_for_a_job_already_cancelled() {
    let l = lane();
    let a = Job::new();
    a.cancel();
    let (calls, start) = starts(StartResult::Ok);
    assert_eq!(l.backup(&a.lane, start).await, LaneBackup::Cancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn starts_once_the_backup_slot_is_free_of_the_screens_backups_too() {
    let (l, w) = world();
    w.free.send_replace(false);
    let a = Job::new();
    let (calls, start) = starts(StartResult::Ok);
    let backup = {
        let l = l.clone();
        let job = a.lane.clone();
        tokio::spawn(async move { l.backup(&job, start).await })
    };
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    w.free.send_replace(true);
    assert_eq!(backup.await.unwrap(), ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn is_cancelled_while_it_waits_for_the_backup_slot_and_gives_the_turn_up() {
    let (l, w) = world();
    w.free.send_replace(false);
    let a = Job::new();
    let backup = spawn_backup(&l, &a, StartResult::Ok);
    flush().await;
    assert!(l.busy());
    a.cancel();
    assert_eq!(backup.await.unwrap(), LaneBackup::Cancelled);
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn starts_nothing_while_instagrams_slow_down_holds() {
    let (l, w) = world();
    w.held.store(true, Ordering::SeqCst);
    let a = Job::new();
    let (calls, start) = starts(StartResult::Ok);
    assert_eq!(
        l.backup(&a.lane, start).await,
        LaneBackup::Answer(slowed_down())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!l.busy());
}

#[test]
fn a_slowed_down_start_says_so_as_the_pacer_does() {
    assert_eq!(
        slowed_down(),
        StartResult::refused(SLOW_DOWN, StartReason::RateLimited)
    );
}

#[tokio::test(start_paused = true)]
async fn tries_a_start_a_screens_backup_came_before_again_250_ms_later() {
    let l = lane();
    let a = Job::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let at = Instant::now();
    let answer = l
        .backup(&a.lane, {
            let calls = calls.clone();
            move || {
                let mut calls = calls.lock().unwrap();
                calls.push(at.elapsed().as_millis());
                futures_util::future::ready(if calls.len() < 3 {
                    StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
                } else {
                    StartResult::Ok
                })
            }
        })
        .await;
    assert_eq!(answer, ok());
    assert_eq!(*calls.lock().unwrap(), vec![0, 250, 500]);
    assert!(l.busy());
}

#[tokio::test(start_paused = true)]
async fn is_cancelled_while_it_waits_to_try_a_busy_start_again() {
    let l = lane();
    let a = Job::new();
    let (calls, start) = starts(StartResult::refused(BACKUP_RUNNING, StartReason::Busy));
    let backup = {
        let l = l.clone();
        let job = a.lane.clone();
        tokio::spawn(async move { l.backup(&job, start).await })
    };
    tokio::time::sleep(Duration::from_millis(600)).await;
    a.cancel();
    assert_eq!(backup.await.unwrap(), LaneBackup::Cancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn answers_cancelled_for_a_start_refused_because_the_job_was_cancelled_meanwhile() {
    let l = lane();
    let a = Job::new();
    let cancel = a.cancel.clone();
    let answer = l
        .backup(&a.lane, move || {
            cancel.cancel();
            futures_util::future::ready(StartResult::failed("Cancelled."))
        })
        .await;
    assert_eq!(answer, LaneBackup::Cancelled);
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn ends_every_job_waiting_in_the_lane_when_a_start_is_slowed_down() {
    let l = lane();
    let (a, b, c) = (Job::new(), Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let second = spawn_backup(&l, &b, StartResult::Ok);
    let third = spawn_backup(&l, &c, StartResult::Ok);
    flush().await;
    // a's next part meets the slow-down
    let limited = StartResult::refused(SLOW_DOWN, StartReason::RateLimited);
    assert_eq!(
        l.backup(&a.lane, starts(limited).1).await,
        LaneBackup::Answer(slowed_down())
    );
    assert_eq!(second.await.unwrap(), LaneBackup::Answer(slowed_down()));
    assert_eq!(third.await.unwrap(), LaneBackup::Answer(slowed_down()));
    assert!(!l.busy());
}

#[tokio::test(start_paused = true)]
async fn a_slow_down_ends_every_job_waiting_at_once_but_not_the_jobs_that_come_later() {
    let l = lane();
    let (a, b, c) = (Job::new(), Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let second = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    l.slow_down();
    assert_eq!(second.await.unwrap(), LaneBackup::Answer(slowed_down()));
    // the holder kept its turn: it waited for nothing
    assert!(l.busy());
    let later = spawn_backup(&l, &c, StartResult::Ok);
    flush().await;
    assert!(!later.is_finished());
    a.end();
    assert_eq!(later.await.unwrap(), ok());
}

#[tokio::test(start_paused = true)]
async fn gives_the_turn_on_after_another_refusal() {
    let l = lane();
    let (a, b) = (Job::new(), Job::new());
    let first = spawn_backup(
        &l,
        &a,
        StartResult::refused("This profile has no highlights.", StartReason::Empty),
    );
    let second = spawn_backup(&l, &b, StartResult::Ok);
    assert!(matches!(
        first.await.unwrap(),
        LaneBackup::Answer(StartResult::Refused { .. })
    ));
    // a never ended, yet b has the turn
    assert_eq!(second.await.unwrap(), ok());
}

#[tokio::test(start_paused = true)]
async fn passes_the_turn_on_when_the_job_it_was_given_to_was_cancelled_in_the_same_moment() {
    let l = lane();
    let (a, b, c) = (Job::new(), Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let second = spawn_backup(&l, &b, StartResult::Ok);
    let third = spawn_backup(&l, &c, StartResult::Ok);
    flush().await;
    b.cancel();
    a.end();
    assert_eq!(second.await.unwrap(), LaneBackup::Cancelled);
    assert_eq!(third.await.unwrap(), ok());
}

#[tokio::test(start_paused = true)]
async fn skips_a_waiting_job_whose_backup_was_dropped() {
    let l = lane();
    let (a, b, c) = (Job::new(), Job::new(), Job::new());
    l.backup(&a.lane, starts(StartResult::Ok).1).await;
    let dropped = spawn_backup(&l, &b, StartResult::Ok);
    let third = spawn_backup(&l, &c, StartResult::Ok);
    flush().await;
    dropped.abort();
    flush().await;
    a.end();
    assert_eq!(third.await.unwrap(), ok());
}

// --- the read slot ---

/// Reads `n` pages through the lane at once, each taking `takes` ms; when each started and ended, and how many ran
/// at once at most.
async fn read_pages(l: &InstagramLane, n: usize, takes: u64) -> (Vec<(u128, u128)>, usize) {
    let at = Instant::now();
    let reading = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let reads: Vec<_> = (0..n)
        .map(|_| {
            let l = l.clone();
            let (reading, most) = (reading.clone(), most.clone());
            tokio::spawn(async move {
                l.read(None, || async move {
                    let start = at.elapsed().as_millis();
                    most.fetch_max(reading.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(takes)).await;
                    reading.fetch_sub(1, Ordering::SeqCst);
                    (start, at.elapsed().as_millis())
                })
                .await
                .unwrap()
            })
        })
        .collect();
    let mut times = Vec::new();
    for read in reads {
        times.push(read.await.unwrap());
    }
    (times, most.load(Ordering::SeqCst))
}

#[tokio::test(start_paused = true)]
async fn spaces_the_pages_it_reads_3_to_6_s_apart() {
    let (l, w) = world();
    *w.draws.lock().unwrap() = vec![0.0, 1.0, 0.5];
    let (times, _) = read_pages(&l, 3, 0).await;
    let starts: Vec<u128> = times.iter().map(|t| t.0).collect();
    // the first one at once; then the gap drawn after each read
    assert_eq!(starts, vec![0, 3000, 9000]);
}

#[tokio::test(start_paused = true)]
async fn reads_one_page_at_a_time_each_3_to_6_s_after_the_last_one_ended() {
    let (l, w) = world();
    *w.draws.lock().unwrap() = vec![0.25];
    // each page takes 7 s, longer than any gap: gaps counted from a read's start would fail
    let (times, most) = read_pages(&l, 3, 7000).await;
    assert_eq!(most, 1);
    for k in [1, 2] {
        assert_eq!(times[k].0 - times[k - 1].1, 3750);
    }
}

#[tokio::test(start_paused = true)]
async fn leaves_no_gap_while_instagrams_slow_down_holds() {
    let (l, w) = world();
    w.held.store(true, Ordering::SeqCst);
    let (times, most) = read_pages(&l, 3, 1000).await;
    assert_eq!(most, 1);
    let starts: Vec<u128> = times.iter().map(|t| t.0).collect();
    assert_eq!(starts, vec![0, 1000, 2000]);
}

#[tokio::test(start_paused = true)]
async fn rounds_the_gap_to_whole_ms() {
    let (l, w) = world();
    *w.draws.lock().unwrap() = vec![0.33333];
    let (times, _) = read_pages(&l, 2, 0).await;
    // 3000 + 0.33333 * 3000 = 3999.99
    assert_eq!(times[1].0, 4000);
}

/// A read in the slot that takes `ms`, through the lane, called off by `cancel`; whether its work ran.
fn spawn_read(
    l: &InstagramLane,
    cancel: Option<CancellationToken>,
    ms: u64,
) -> (
    Arc<AtomicBool>,
    tokio::task::JoinHandle<Result<u128, CalledOff>>,
) {
    let ran = Arc::new(AtomicBool::new(false));
    let l = l.clone();
    let marked = ran.clone();
    let at = Instant::now();
    let task = tokio::spawn(async move {
        l.read(cancel.as_ref(), || async move {
            marked.store(true, Ordering::SeqCst);
            let start = at.elapsed().as_millis();
            tokio::time::sleep(Duration::from_millis(ms)).await;
            start
        })
        .await
    });
    (ran, task)
}

#[tokio::test(start_paused = true)]
async fn calls_a_read_off_before_it_has_the_slot_and_the_next_one_still_waits_for_the_one_reading()
{
    let l = lane();
    let at = Instant::now();
    let (_, first) = spawn_read(&l, None, 5000);
    flush().await;
    let cancel = CancellationToken::new();
    let (ran, second) = spawn_read(&l, Some(cancel.clone()), 0);
    flush().await;
    let (_, third) = spawn_read(&l, None, 0);
    flush().await;
    cancel.cancel();
    let called_off = second.await.unwrap();
    assert_eq!(called_off, Err(CalledOff));
    assert_eq!(called_off.unwrap_err().to_string(), "Cancelled.");
    assert!(!ran.load(Ordering::SeqCst));
    assert!(at.elapsed() < Duration::from_millis(5000));
    // the third read waited for the first one to end, and the gap after it
    assert_eq!(first.await.unwrap(), Ok(0));
    assert_eq!(third.await.unwrap(), Ok(8000));
}

#[tokio::test(start_paused = true)]
async fn calls_a_read_off_during_its_gap_leaving_the_gap_to_the_next_one() {
    let l = lane();
    let (_, first) = spawn_read(&l, None, 0);
    assert_eq!(first.await.unwrap(), Ok(0));
    let cancel = CancellationToken::new();
    let (ran, second) = spawn_read(&l, Some(cancel.clone()), 0);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    cancel.cancel();
    assert_eq!(second.await.unwrap(), Err(CalledOff));
    assert!(!ran.load(Ordering::SeqCst));
    // the gap still counts from the first read's end, at 0
    let at = Instant::now();
    let (_, third) = spawn_read(&l, None, 0);
    third.await.unwrap().unwrap();
    assert_eq!(at.elapsed(), Duration::from_millis(2000));
}

#[tokio::test(start_paused = true)]
async fn runs_nothing_for_a_read_already_called_off_even_with_the_slot_free() {
    let l = lane();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let (ran, read) = spawn_read(&l, Some(cancel), 0);
    assert_eq!(read.await.unwrap(), Err(CalledOff));
    assert!(!ran.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn draws_the_gap_after_a_read_whose_work_failed() {
    let l = lane();
    let failed: Result<Result<(), String>, CalledOff> =
        l.read(None, || async { Err("no page".to_string()) }).await;
    assert_eq!(failed, Ok(Err("no page".to_string())));
    let at = Instant::now();
    l.read(None, || async {}).await.unwrap();
    assert_eq!(at.elapsed(), Duration::from_millis(3000));
}

#[tokio::test(start_paused = true)]
async fn frees_the_slot_and_draws_the_gap_when_a_read_is_dropped_midway() {
    let l = lane();
    let (_, first) = spawn_read(&l, None, 60_000);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    first.abort();
    flush().await;
    let at = Instant::now();
    l.read(None, || async {}).await.unwrap();
    // the gap counts from when the read was dropped
    assert_eq!(at.elapsed(), Duration::from_millis(3000));
}

#[tokio::test(start_paused = true)]
async fn a_read_is_not_held_up_by_the_backup_turn() {
    let (l, w) = world();
    w.free.send_replace(false);
    let a = Job::new();
    let backup = spawn_backup(&l, &a, StartResult::Ok);
    flush().await;
    assert!(l.busy());
    let at = Instant::now();
    l.read(None, || async {}).await.unwrap();
    assert_eq!(at.elapsed(), Duration::ZERO);
    a.cancel();
    assert_eq!(backup.await.unwrap(), LaneBackup::Cancelled);
}

/// `read` and `backup` futures can be moved to other threads.
#[allow(dead_code)]
fn futures_are_send(l: InstagramLane, job: LaneJob) {
    fn send<F: Future + Send>(_: F) {}
    send(async move { l.read(None, || async { 1 }).await });
    let lane = lane();
    send(async move { lane.backup(&job, || async { StartResult::Ok }).await });
}

#[tokio::test(start_paused = true)]
async fn gives_the_turn_up_before_a_jobs_end_comes_back_when_ended_through_its_lane_job() {
    let l = lane();
    let (a, b) = (Job::new(), Job::new());
    assert_eq!(l.backup(&a.lane, starts(StartResult::Ok).1).await, ok());
    let waiting = spawn_backup(&l, &b, StartResult::Ok);
    flush().await;
    a.lane.end();
    // the next job holds it now, though no task of the lane's has run since
    assert!(a.ended.is_cancelled());
    assert!(l.busy());
    assert_eq!(waiting.await.unwrap(), ok());
    b.lane.end();
    assert!(!l.busy());
    // ended before it asks: the turn comes straight back
    let late = Job::new();
    late.lane.end();
    assert_eq!(l.backup(&late.lane, starts(StartResult::Ok).1).await, ok());
    assert!(!l.busy());
}
