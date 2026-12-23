//! The download scheduler: starts "later" downloads at the start time, pauses them at the stop
//! time and, when a cycle's downloads are done, counts down to the after-all action.
//! Port of `apps/desktop/src/main/scheduler.ts`.
//!
//! The scheduler never touches the machine itself: the action to run is handed to the
//! `run_action` callback, which the app wires to a power runner.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Days, Local, NaiveDate, NaiveTime, TimeZone};
use tokio::task::JoinHandle;

use crate::manager::DownloadManager;
use crate::model::{AfterAllAction, CountdownState};
use crate::settings::SchedulerSettings;

/// How often `start` checks the clock.
pub const TICK_INTERVAL: Duration = Duration::from_secs(15);
/// The default wait before the after-all action runs.
pub const COUNTDOWN_SECONDS: u32 = 60;

/// Parses "HH:MM" (two digits each, a valid time of day).
pub fn parse_time(hhmm: &str) -> Option<(u32, u32)> {
    let bytes = hhmm.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let digit = |i: usize| {
        bytes[i]
            .is_ascii_digit()
            .then(|| u32::from(bytes[i] - b'0'))
    };
    let h = digit(0)? * 10 + digit(1)?;
    let m = digit(3)? * 10 + digit(4)?;
    (h < 24 && m < 60).then_some((h, m))
}

/// The local time `h:m` on `date`. Like JavaScript's `Date`: an ambiguous time (clocks set back)
/// is the earlier one, a time that does not exist (clocks set forward) is read past the gap.
fn local_at(date: NaiveDate, h: u32, m: u32) -> Option<DateTime<Local>> {
    let naive = date.and_time(NaiveTime::from_hms_opt(h, m, 0)?);
    Local.from_local_datetime(&naive).earliest().or_else(|| {
        Local
            .from_local_datetime(&(naive + chrono::Duration::hours(1)))
            .earliest()
    })
}

/// True when the wall-clock time `hhmm` happened in the interval `(prev, now]`.
pub fn crossed(prev: DateTime<Local>, now: DateTime<Local>, hhmm: &str) -> bool {
    last_crossing(prev, now, hhmm).is_some()
}

/// When the wall-clock time `hhmm` last happened in the interval `(prev, now]`. Today's and yesterday's date are
/// tried, so a time just before midnight is found after midnight.
fn last_crossing(
    prev: DateTime<Local>,
    now: DateTime<Local>,
    hhmm: &str,
) -> Option<DateTime<Local>> {
    let (h, m) = parse_time(hhmm)?;
    let today = now.date_naive();
    [Some(today), today.checked_sub_days(Days::new(1))]
        .into_iter()
        .flatten()
        .filter_map(|date| local_at(date, h, m))
        .find(|candidate| *candidate > prev && *candidate <= now)
}

/// What the scheduler drives: the download manager, or a fake in tests.
#[async_trait]
pub trait SchedulerTarget: Send + Sync {
    /// Queues the scheduled downloads; how many.
    fn activate_scheduled(&self) -> usize;
    async fn suspend_scheduled(&self);
    fn scheduler_work_remaining(&self) -> bool;
    /// Any download runs or waits in the queue, the scheduler's or not.
    fn is_busy(&self) -> bool;
    fn clear_scheduler_flags(&self);
}

#[async_trait]
impl SchedulerTarget for DownloadManager {
    fn activate_scheduled(&self) -> usize {
        DownloadManager::activate_scheduled(self)
    }

    async fn suspend_scheduled(&self) {
        DownloadManager::suspend_scheduled(self).await;
    }

    fn scheduler_work_remaining(&self) -> bool {
        DownloadManager::scheduler_work_remaining(self)
    }

    fn is_busy(&self) -> bool {
        DownloadManager::is_busy(self)
    }

    fn clear_scheduler_flags(&self) {
        DownloadManager::clear_scheduler_flags(self);
    }
}

pub type Clock = Arc<dyn Fn() -> DateTime<Local> + Send + Sync>;

pub struct SchedulerOptions {
    pub target: Arc<dyn SchedulerTarget>,
    pub settings: Arc<dyn Fn() -> SchedulerSettings + Send + Sync>,
    /// Runs the after-all action when its countdown ends.
    pub run_action: Arc<dyn Fn(AfterAllAction) + Send + Sync>,
    /// Told about every countdown step; `None` when it ended or was cancelled.
    pub on_countdown: Arc<dyn Fn(Option<CountdownState>) + Send + Sync>,
    /// The wall clock; the system's when `None`.
    pub now: Option<Clock>,
    /// The countdown's length; `COUNTDOWN_SECONDS` when `None`.
    pub countdown_seconds: Option<u32>,
}

struct State {
    last: DateTime<Local>,
    cycle_active: bool,
    interval: Option<JoinHandle<()>>,
    countdown_task: Option<JoinHandle<()>>,
    countdown: Option<CountdownState>,
    /// Which countdown the task belongs to, so a cancelled one can't count on.
    countdown_id: u64,
}

struct Inner {
    opts: SchedulerOptions,
    state: Mutex<State>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> DateTime<Local> {
        match &self.opts.now {
            Some(now) => now(),
            None => Local::now(),
        }
    }

    async fn tick(&self) {
        let now = self.now();
        let prev = std::mem::replace(&mut self.lock().last, now);
        let s = (self.opts.settings)();
        if !s.enabled {
            return;
        }
        let start = last_crossing(prev, now, &s.start_time);
        let stop = s
            .stop_time
            .as_deref()
            .and_then(|t| last_crossing(prev, now, t));
        // both passed since the last check (the computer slept): the later one says what holds now
        let start_last = matches!((start, stop), (Some(start), Some(stop)) if start > stop);
        if start.is_some() && !start_last {
            self.start_cycle();
        }
        if stop.is_some() {
            self.lock().cycle_active = false;
            self.opts.target.suspend_scheduled().await;
        }
        if start_last {
            self.start_cycle();
        }
    }

    fn start_cycle(&self) {
        if self.opts.target.activate_scheduled() > 0 {
            self.lock().cycle_active = true;
        }
    }

    fn cancel_countdown(&self) {
        let ended = {
            let mut st = self.lock();
            st.countdown_id += 1;
            if let Some(task) = st.countdown_task.take() {
                task.abort();
            }
            st.countdown.take().is_some()
        };
        if ended {
            (self.opts.on_countdown)(None);
        }
    }

    fn on_idle(self: &Arc<Self>) {
        // the target is asked without the state's lock held: it takes its own
        let active = self.lock().cycle_active;
        if !active || self.opts.target.scheduler_work_remaining() {
            return;
        }
        if !std::mem::replace(&mut self.lock().cycle_active, false) {
            // another call ended the cycle meanwhile
            return;
        }
        self.opts.target.clear_scheduler_flags();
        if let Some(action) = (self.opts.settings)().after_all.action() {
            self.begin_countdown(action);
        }
    }

    fn begin_countdown(self: &Arc<Self>, action: AfterAllAction) {
        self.cancel_countdown();
        let state = CountdownState {
            action,
            seconds_left: self.opts.countdown_seconds.unwrap_or(COUNTDOWN_SECONDS),
        };
        let id = {
            let mut st = self.lock();
            st.countdown = Some(state);
            st.countdown_id
        };
        (self.opts.on_countdown)(Some(state));
        let weak = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let second = Duration::from_secs(1);
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + second, second);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.opts.target.is_busy() {
                    inner.put_off_countdown(id);
                    return;
                }
                let step = {
                    let mut st = inner.lock();
                    if st.countdown_id != id {
                        return;
                    }
                    let Some(mut left) = st.countdown else {
                        return;
                    };
                    left.seconds_left = left.seconds_left.saturating_sub(1);
                    if left.seconds_left == 0 {
                        st.countdown = None;
                        st.countdown_task = None;
                        None
                    } else {
                        st.countdown = Some(left);
                        Some(left)
                    }
                };
                match step {
                    Some(left) => (inner.opts.on_countdown)(Some(left)),
                    None => {
                        (inner.opts.on_countdown)(None);
                        (inner.opts.run_action)(action);
                        return;
                    }
                }
            }
        });
        let mut st = self.lock();
        if st.countdown_id == id {
            st.countdown_task = Some(task);
        } else {
            task.abort();
        }
    }

    /// Work came in during the countdown: the action waits for it, as for the rest of the cycle, and counts down
    /// anew once everything is done.
    fn put_off_countdown(self: &Arc<Self>, id: u64) {
        {
            let mut st = self.lock();
            if st.countdown_id != id || st.countdown.take().is_none() {
                return;
            }
            st.countdown_id += 1;
            st.countdown_task = None;
            st.cycle_active = true;
        }
        (self.opts.on_countdown)(None);
        if !self.opts.target.is_busy() {
            // it ended meanwhile: its idle may have come before the cycle was active again
            self.on_idle();
        }
    }
}

/// Starts and stops the scheduler's downloads by the clock. Dropping it stops it.
pub struct Scheduler {
    inner: Arc<Inner>,
}

impl Scheduler {
    pub fn new(opts: SchedulerOptions) -> Self {
        let inner = Arc::new(Inner {
            opts,
            state: Mutex::new(State {
                last: Local::now(),
                cycle_active: false,
                interval: None,
                countdown_task: None,
                countdown: None,
                countdown_id: 0,
            }),
        });
        let now = inner.now();
        inner.lock().last = now;
        Self { inner }
    }

    /// The running countdown, if any.
    pub fn countdown(&self) -> Option<CountdownState> {
        self.inner.lock().countdown
    }

    /// Checks the clock every `TICK_INTERVAL`. Needs a tokio runtime.
    pub fn start(&self) {
        self.start_every(TICK_INTERVAL);
    }

    pub fn start_every(&self, every: Duration) {
        self.stop();
        let now = self.inner.now();
        let weak = Arc::downgrade(&self.inner);
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                inner.tick().await;
            }
        });
        let mut st = self.inner.lock();
        st.last = now;
        st.interval = Some(task);
    }

    /// Stops the clock checks and cancels a running countdown.
    pub fn stop(&self) {
        if let Some(task) = self.inner.lock().interval.take() {
            task.abort();
        }
        self.inner.cancel_countdown();
    }

    /// One clock check: starts the scheduled downloads when the start time passed since the last
    /// check, pauses them when the stop time did.
    pub async fn tick(&self) {
        self.inner.tick().await;
    }

    /// Call whenever the download manager becomes idle. Needs a tokio runtime.
    pub fn on_idle(&self) {
        self.inner.on_idle();
    }

    pub fn cancel_countdown(&self) {
        self.inner.cancel_countdown();
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        if let Some(task) = st.interval.take() {
            task.abort();
        }
        if let Some(task) = st.countdown_task.take() {
            task.abort();
        }
    }
}
