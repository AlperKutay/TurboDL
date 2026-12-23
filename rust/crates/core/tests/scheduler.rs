//! Port of `apps/desktop/src/main/scheduler.test.ts`, plus the manager wiring.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Local, TimeZone};
use turbodl_core::model::{AfterAllAction, CountdownState};
use turbodl_core::scheduler::{Scheduler, SchedulerOptions, SchedulerTarget, crossed, parse_time};
use turbodl_core::settings::{AfterAll, SchedulerSettings};

fn at(h: u32, m: u32, s: u32, day: u32) -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 10, day, h, m, s).unwrap()
}

#[test]
fn parses_times() {
    assert_eq!(parse_time("02:00"), Some((2, 0)));
    assert_eq!(parse_time("23:59"), Some((23, 59)));
    for bad in [
        "", "2:00", "24:00", "12:60", "12-30", "ab:cd", "12:300", "+1:00",
    ] {
        assert_eq!(parse_time(bad), None, "{bad}");
    }
}

#[test]
fn detects_a_time_inside_the_interval() {
    assert!(crossed(at(1, 59, 50, 12), at(2, 0, 5, 12), "02:00"));
    assert!(!crossed(at(2, 0, 5, 12), at(2, 0, 20, 12), "02:00"));
    assert!(!crossed(at(1, 0, 0, 12), at(1, 30, 0, 12), "02:00"));
    // the end of the interval is included, its start is not
    assert!(crossed(at(1, 0, 0, 12), at(2, 0, 0, 12), "02:00"));
    assert!(!crossed(at(2, 0, 0, 12), at(3, 0, 0, 12), "02:00"));
    assert!(!crossed(at(1, 0, 0, 12), at(3, 0, 0, 12), "garbage"));
}

#[test]
fn works_across_midnight() {
    assert!(crossed(at(23, 59, 50, 12), at(0, 0, 10, 13), "00:00"));
    assert!(!crossed(at(23, 59, 50, 12), at(0, 0, 10, 13), "23:59"));
}

#[derive(Default)]
struct FakeTarget {
    calls: Mutex<Vec<&'static str>>,
    activated: AtomicUsize,
    suspended: AtomicUsize,
    remaining: AtomicBool,
    busy: AtomicBool,
    cleared: AtomicUsize,
}

#[async_trait]
impl SchedulerTarget for FakeTarget {
    fn activate_scheduled(&self) -> usize {
        self.activated.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push("activate");
        2
    }

    async fn suspend_scheduled(&self) {
        self.suspended.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push("suspend");
    }

    fn scheduler_work_remaining(&self) -> bool {
        self.remaining.load(Ordering::SeqCst)
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    fn clear_scheduler_flags(&self) {
        self.cleared.fetch_add(1, Ordering::SeqCst);
    }
}

struct Fixture {
    now: Arc<Mutex<DateTime<Local>>>,
    settings: Arc<Mutex<SchedulerSettings>>,
    target: Arc<FakeTarget>,
    actions: Arc<Mutex<Vec<AfterAllAction>>>,
    countdowns: Arc<Mutex<Vec<Option<CountdownState>>>>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(at(1, 59, 50, 12))),
            settings: Arc::new(Mutex::new(SchedulerSettings {
                enabled: true,
                start_time: "02:00".into(),
                stop_time: Some("06:00".into()),
                after_all: AfterAll::Shutdown,
            })),
            target: Arc::default(),
            actions: Arc::default(),
            countdowns: Arc::default(),
        }
    }

    fn make(&self) -> Scheduler {
        let (now, settings) = (self.now.clone(), self.settings.clone());
        let (actions, countdowns) = (self.actions.clone(), self.countdowns.clone());
        Scheduler::new(SchedulerOptions {
            target: self.target.clone(),
            settings: Arc::new(move || settings.lock().unwrap().clone()),
            run_action: Arc::new(move |a| actions.lock().unwrap().push(a)),
            on_countdown: Arc::new(move |s| countdowns.lock().unwrap().push(s)),
            now: Some(Arc::new(move || *now.lock().unwrap())),
            countdown_seconds: Some(3),
        })
    }

    fn set_now(&self, time: DateTime<Local>) {
        *self.now.lock().unwrap() = time;
    }

    fn activated(&self) -> usize {
        self.target.activated.load(Ordering::SeqCst)
    }

    fn actions(&self) -> Vec<AfterAllAction> {
        self.actions.lock().unwrap().clone()
    }

    fn countdowns(&self) -> Vec<Option<CountdownState>> {
        self.countdowns.lock().unwrap().clone()
    }
}

const SHUTDOWN_IN_3: CountdownState = CountdownState {
    action: AfterAllAction::Shutdown,
    seconds_left: 3,
};

#[tokio::test]
async fn activates_scheduled_downloads_at_the_start_time() {
    let f = Fixture::new();
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    assert_eq!(f.activated(), 1);
    s.tick().await;
    assert_eq!(f.activated(), 1);
}

#[tokio::test]
async fn does_nothing_when_disabled() {
    let f = Fixture::new();
    f.settings.lock().unwrap().enabled = false;
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    assert_eq!(f.activated(), 0);
}

#[tokio::test]
async fn suspends_scheduler_work_at_the_stop_time_without_an_after_all_action() {
    let f = Fixture::new();
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    f.set_now(at(6, 0, 1, 12));
    s.tick().await;
    assert_eq!(f.target.suspended.load(Ordering::SeqCst), 1);
    s.on_idle();
    assert_eq!(f.countdowns(), vec![]);
}

#[tokio::test]
async fn a_stop_time_of_none_never_suspends() {
    let f = Fixture::new();
    f.settings.lock().unwrap().stop_time = None;
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    f.set_now(at(6, 0, 1, 12));
    s.tick().await;
    assert_eq!(f.target.suspended.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn counts_down_and_runs_the_after_all_action_when_the_cycle_finishes() {
    let f = Fixture::new();
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    f.target.remaining.store(true, Ordering::SeqCst);
    s.on_idle();
    assert_eq!(f.countdowns(), vec![]);
    f.target.remaining.store(false, Ordering::SeqCst);
    s.on_idle();
    assert_eq!(f.target.cleared.load(Ordering::SeqCst), 1);
    assert_eq!(f.countdowns(), vec![Some(SHUTDOWN_IN_3)]);
    assert_eq!(s.countdown(), Some(SHUTDOWN_IN_3));
    // once per second, and the action runs when it reaches zero
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(f.actions(), vec![]);
    assert_eq!(
        s.countdown().map(|c| c.seconds_left),
        Some(1),
        "counts down one second at a time"
    );
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(f.actions(), vec![AfterAllAction::Shutdown]);
    assert_eq!(f.countdowns().last(), Some(&None));
    assert_eq!(s.countdown(), None);
    // and only once
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(f.actions(), vec![AfterAllAction::Shutdown]);
}

#[tokio::test(start_paused = true)]
async fn can_cancel_the_countdown() {
    let f = Fixture::new();
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    s.on_idle();
    assert_eq!(
        s.countdown().map(|c| c.action),
        Some(AfterAllAction::Shutdown)
    );
    s.cancel_countdown();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(f.actions(), vec![]);
    assert_eq!(f.countdowns().last(), Some(&None));
    // cancelling again reports nothing more
    let reported = f.countdowns().len();
    s.cancel_countdown();
    assert_eq!(f.countdowns().len(), reported);
}

/// A download started during the countdown must not be cut off: the action waits until everything is done.
#[tokio::test(start_paused = true)]
async fn work_started_during_the_countdown_puts_the_action_off_until_it_is_done() {
    let f = Fixture::new();
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    s.on_idle();
    assert_eq!(s.countdown(), Some(SHUTDOWN_IN_3));
    // in its last second
    tokio::time::sleep(Duration::from_millis(2500)).await;
    f.target.busy.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(f.actions(), vec![]);
    assert_eq!(s.countdown(), None);
    assert_eq!(f.countdowns().last(), Some(&None));
    // done: the whole countdown again, then the action
    f.target.busy.store(false, Ordering::SeqCst);
    s.on_idle();
    assert_eq!(s.countdown(), Some(SHUTDOWN_IN_3));
    tokio::time::sleep(Duration::from_millis(3100)).await;
    assert_eq!(f.actions(), vec![AfterAllAction::Shutdown]);
}

#[tokio::test(start_paused = true)]
async fn the_quit_action_counts_down_like_the_others() {
    let f = Fixture::new();
    f.settings.lock().unwrap().after_all = AfterAll::Quit;
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    s.on_idle();
    tokio::time::sleep(Duration::from_millis(3100)).await;
    assert_eq!(f.actions(), vec![AfterAllAction::Quit]);
}

#[tokio::test(start_paused = true)]
async fn stopping_cancels_the_countdown() {
    let f = Fixture::new();
    let s = f.make();
    f.set_now(at(2, 0, 5, 12));
    s.tick().await;
    s.on_idle();
    s.stop();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(f.actions(), vec![]);
    assert_eq!(s.countdown(), None);
}

#[tokio::test]
async fn ignores_idle_when_no_scheduler_cycle_is_active() {
    let f = Fixture::new();
    let s = f.make();
    s.on_idle();
    assert_eq!(f.countdowns(), vec![]);
}

/// Asks the scheduler for its countdown from `scheduler_work_remaining`: that blocks (or panics)
/// if `on_idle` holds the scheduler's own lock while it asks.
struct ReentrantTarget {
    scheduler: std::sync::OnceLock<std::sync::Weak<Scheduler>>,
}

#[async_trait]
impl SchedulerTarget for ReentrantTarget {
    fn activate_scheduled(&self) -> usize {
        1
    }

    async fn suspend_scheduled(&self) {}

    fn scheduler_work_remaining(&self) -> bool {
        if let Some(s) = self.scheduler.get().and_then(std::sync::Weak::upgrade) {
            let _ = s.countdown();
        }
        true
    }

    fn is_busy(&self) -> bool {
        false
    }

    fn clear_scheduler_flags(&self) {}
}

#[tokio::test]
async fn on_idle_asks_the_target_without_holding_its_lock() {
    let target = Arc::new(ReentrantTarget {
        scheduler: std::sync::OnceLock::new(),
    });
    let now = Arc::new(Mutex::new(at(1, 59, 50, 12)));
    let s = Arc::new(Scheduler::new(SchedulerOptions {
        target: target.clone(),
        settings: Arc::new(|| SchedulerSettings {
            enabled: true,
            start_time: "02:00".into(),
            stop_time: None,
            after_all: AfterAll::Sleep,
        }),
        run_action: Arc::new(|_| {}),
        on_countdown: Arc::new(|_| {}),
        now: Some({
            let now = now.clone();
            Arc::new(move || *now.lock().unwrap())
        }),
        countdown_seconds: None,
    }));
    let _ = target.scheduler.set(Arc::downgrade(&s));
    *now.lock().unwrap() = at(2, 0, 5, 12);
    s.tick().await;
    let (tx, rx) = std::sync::mpsc::channel();
    let idle = s.clone();
    std::thread::spawn(move || {
        idle.on_idle();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(5))
        .expect("on_idle held its lock while asking the target");
}

#[tokio::test(start_paused = true)]
async fn ticks_by_itself_every_interval() {
    let f = Fixture::new();
    let s = f.make();
    s.start_every(Duration::from_secs(15));
    f.set_now(at(2, 0, 5, 12));
    tokio::time::sleep(Duration::from_secs(14)).await;
    assert_eq!(f.activated(), 0);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(f.activated(), 1);
    s.stop();
    f.set_now(at(2, 0, 5, 13));
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(f.activated(), 1);
}

/// The computer slept through both times: the later one says what holds now.
#[tokio::test]
async fn takes_a_stop_and_a_start_missed_together_in_the_order_they_came() {
    let f = Fixture::new();
    {
        let mut s = f.settings.lock().unwrap();
        s.start_time = "23:00".into();
        s.stop_time = Some("07:00".into());
    }
    f.set_now(at(6, 0, 0, 12));
    let s = f.make();
    f.set_now(at(23, 30, 0, 12));
    s.tick().await;
    assert_eq!(*f.target.calls.lock().unwrap(), ["suspend", "activate"]);
    // the new cycle runs: its end starts the countdown
    s.on_idle();
    assert_eq!(f.countdowns(), [Some(SHUTDOWN_IN_3)]);
}

#[tokio::test]
async fn takes_a_start_and_a_stop_missed_together_in_the_order_they_came() {
    let f = Fixture::new();
    f.set_now(at(1, 0, 0, 12));
    let s = f.make();
    f.set_now(at(7, 0, 0, 12));
    s.tick().await;
    assert_eq!(*f.target.calls.lock().unwrap(), ["activate", "suspend"]);
    s.on_idle();
    assert_eq!(f.countdowns(), []);
}
