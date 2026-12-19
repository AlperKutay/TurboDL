//! How Instagram jobs share the account (TS `jobs/instagram-lane.ts`): their backups one job at a time in arrival
//! order, after the screens' backups too, and the pages they read one at a time, 3–6 s apart, whoever reads them.
//!
//! The TS lane is a set of promise chains; here it is two explicit state machines:
//! - the turn: the job holding it and the jobs waiting for it, in arrival order, under one lock. A job is handed the
//!   turn through a oneshot; each wait in the lane races the job's cancel and the lane's slow-down broadcast (a
//!   generation counter, so a slow-down wakes only the waits going on at that moment).
//! - the read slot: a FIFO async mutex (the TS `Promise.all` chain: a read waits for every read asked for before it,
//!   a read called off early included), and the time the next read may start, set by a guard when a read ends,
//!   however it ends (a dropped read too).

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use futures_util::future::BoxFuture;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::backups::{StartReason, StartResult};
use super::driver::CANCELLED;
use super::pacer::{PaceClock, SLOW_DOWN};

/// ms from one page a job read to the next, picked at random in the range (the gap highlight backups leave between
/// pages).
const READ_GAP: (f64, f64) = (3000.0, 6000.0);
/// ms before a lane job looks at the backup slot again after a screen took it first.
const BUSY_AGAIN: u64 = 250;

/// A job as the lane knows it: who it is, its cancel, and its end. The job layer's record hands one out; its clones
/// are the same job.
#[derive(Clone)]
pub struct LaneJob {
    tokens: Arc<JobTokens>,
}

type OnEnd = Box<dyn FnOnce() + Send>;

struct JobTokens {
    cancel: CancellationToken,
    ended: CancellationToken,
    /// Set once the job reads as ended ([`LaneJob::ending`]), before its end is told and its turn passed on.
    ending: AtomicBool,
    /// What runs as [`LaneJob::end`] ends the job (the lane giving up its turn), each once.
    on_end: Mutex<Vec<OnEnd>>,
}

impl LaneJob {
    /// `cancel` fires when a client cancels the job; `ended` once it has ended, however it ended.
    pub fn new(cancel: CancellationToken, ended: CancellationToken) -> Self {
        Self {
            tokens: Arc::new(JobTokens {
                cancel,
                ended,
                ending: AtomicBool::new(false),
                on_end: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn cancel_token(&self) -> &CancellationToken {
        &self.tokens.cancel
    }

    pub fn ended_token(&self) -> &CancellationToken {
        &self.tokens.ended
    }

    /// The job reads as ended from now on (its record says so), though its end is still being told and its turn
    /// passes on only at [`Self::end`]: the lane no longer counts it [`busy`](InstagramLane::busy). Whoever reads the
    /// job as ended may start a backup at once (in TS nothing ran between the two).
    pub fn ending(&self) {
        self.tokens.ending.store(true, Ordering::SeqCst);
    }

    /// The job has ended: fires `ended`, and the turn it held is the next job's before this returns (as the TS
    /// lane's `job.ended.then` runs before whoever awaited the end after it). A job ended by its token alone gives
    /// the turn up a moment later, from a task of the lane's.
    pub fn end(&self) {
        self.ending();
        let ends = {
            let mut on_end = self.tokens.on_end.lock().unwrap_or_else(|e| e.into_inner());
            self.tokens.ended.cancel();
            std::mem::take(&mut *on_end)
        };
        for end in ends {
            end();
        }
    }

    /// Runs `f` as the job ends (at once when it has).
    fn when_ended(&self, f: OnEnd) {
        let mut on_end = self.tokens.on_end.lock().unwrap_or_else(|e| e.into_inner());
        if self.tokens.ended.is_cancelled() {
            drop(on_end);
            f();
        } else {
            on_end.push(f);
        }
    }

    fn is_ending(&self) -> bool {
        self.tokens.ending.load(Ordering::SeqCst)
    }

    fn is(&self, other: &LaneJob) -> bool {
        Arc::ptr_eq(&self.tokens, &other.tokens)
    }

    fn cancelled(&self) -> bool {
        self.tokens.cancel.is_cancelled()
    }
}

/// What a backup asked of the lane came to: the start's answer, or the job was cancelled first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneBackup {
    Answer(StartResult),
    Cancelled,
}

/// A read called off before it had the read slot (`Cancelled.`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalledOff;

impl fmt::Display for CalledOff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(CANCELLED)
    }
}

impl std::error::Error for CalledOff {}

/// A backup Instagram's slow-down kept from starting.
pub fn slowed_down() -> StartResult {
    StartResult::refused(SLOW_DOWN, StartReason::RateLimited)
}

/// What the lane needs from the app: the account's clock and pace, and its one backup slot.
#[derive(Clone)]
pub struct LaneDeps {
    /// Its waits and its time in ms.
    pub clock: Arc<dyn PaceClock>,
    /// 0…1
    pub random: Arc<dyn Fn() -> f64 + Send + Sync>,
    /// Instagram asked to slow down a moment ago.
    pub held: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Resolves when no backup is going on, the screens' included (`Backups::settled`).
    pub settled: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    Go,
    Cancelled,
    RateLimited,
}

#[derive(Default)]
struct Turn {
    /// The job whose backups run now; it keeps the turn until it ends.
    holder: Option<LaneJob>,
    /// Jobs waiting for the turn, in arrival order, each with how it is handed the turn.
    queue: VecDeque<(LaneJob, oneshot::Sender<()>)>,
}

struct Shared {
    deps: LaneDeps,
    turn: Mutex<Turn>,
    /// Bumped by every slow-down: each wait in the lane going on then ends at once.
    slow_downs: watch::Sender<u64>,
    /// Held by the read going on; FIFO, so reads take the slot in the order they asked for it.
    reading: tokio::sync::Mutex<()>,
    /// When the next read may start (ms on the clock): the last one's end and the gap drawn after it.
    read_at: Mutex<u64>,
}

impl Shared {
    fn turn(&self) -> MutexGuard<'_, Turn> {
        self.turn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The turn goes to the next job waiting (one whose backup is no longer waiting is passed over).
    fn release(&self, job: &LaneJob) {
        let mut turn = self.turn();
        if !turn.holder.as_ref().is_some_and(|h| h.is(job)) {
            return;
        }
        turn.holder = None;
        while let Some((next, go)) = turn.queue.pop_front() {
            if go.send(()).is_ok() {
                turn.holder = Some(next);
                break;
            }
        }
    }

    fn slow_down(&self) {
        self.slow_downs.send_modify(|n| *n = n.wrapping_add(1));
    }
}

/// How Instagram jobs share the account: their backups one job at a time in arrival order, after the screens'
/// backups too, and the pages they read one at a time, 3–6 s apart, whoever reads them. Clones are the same lane.
#[derive(Clone)]
pub struct InstagramLane {
    shared: Arc<Shared>,
}

impl InstagramLane {
    pub fn new(deps: LaneDeps) -> Self {
        Self {
            shared: Arc::new(Shared {
                deps,
                turn: Mutex::new(Turn::default()),
                slow_downs: watch::Sender::new(0),
                reading: tokio::sync::Mutex::new(()),
                read_at: Mutex::new(0),
            }),
        }
    }

    /// A job holds the turn or waits for it: a backup started outside the lane now would come between its parts. A
    /// job that reads as ended counts no more, though it may hold the turn a moment longer: it starts no further part.
    /// A backup it already started is still seen by `Backups::is_running`, which the callers ask too.
    pub fn busy(&self) -> bool {
        let turn = self.shared.turn();
        turn.holder.as_ref().is_some_and(|job| !job.is_ending())
            || turn.queue.iter().any(|(job, _)| !job.is_ending())
    }

    /// Starts a backup in its turn: one lane job at a time in arrival order, then once the backup slot is free (also
    /// of the screens' backups); `Busy` means a screen started one first, so it waits again. `Cancelled` when the
    /// job is.
    pub async fn backup<F, Fut>(&self, job: &LaneJob, mut start: F) -> LaneBackup
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = StartResult>,
    {
        if job.cancelled() {
            return LaneBackup::Cancelled;
        }
        let holds = self
            .shared
            .turn()
            .holder
            .as_ref()
            .is_some_and(|h| h.is(job));
        if !holds {
            // listening for slow-downs before the job is in the queue: none can slip past it
            let slow_downs = self.subscribe();
            let turn = self.take(job);
            let handed = async move {
                // a place taken out of the queue without the turn (the sender gone) hands nothing: it waits on, as
                // the TS promise that is never resolved, until the job is cancelled or slowed down
                if turn.await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            let wake = self.until(job, slow_downs, handed).await;
            if wake != Wake::Go {
                return self.leave(job, wake);
            }
        }
        loop {
            let free = self
                .until(job, self.subscribe(), (self.shared.deps.settled)())
                .await;
            if free != Wake::Go {
                return self.leave(job, free);
            }
            if (self.shared.deps.held)() {
                return self.leave(job, Wake::RateLimited);
            }
            let result = start().await;
            // the turn stays the job's until it ends: its next part goes next
            let reason = match &result {
                StartResult::Ok => return LaneBackup::Answer(result),
                StartResult::Refused { reason, .. } => *reason,
            };
            if job.cancelled() {
                return self.leave(job, Wake::Cancelled);
            }
            if reason == Some(StartReason::RateLimited) {
                return self.leave(job, Wake::RateLimited);
            }
            if reason != Some(StartReason::Busy) {
                self.shared.release(job);
                return LaneBackup::Answer(result);
            }
            let clock = self.shared.deps.clock.clone();
            let cancel = job.cancel_token().clone();
            let again = self
                .until(job, self.subscribe(), async move {
                    clock.wait(BUSY_AGAIN, Some(&cancel)).await
                })
                .await;
            if again != Wake::Go {
                return self.leave(job, again);
            }
        }
    }

    /// A page read in the jobs' one read slot, held until `read` is done: it starts once no other read holds the
    /// slot, and 3–6 s (uniform random) after the last one ended, whoever read it. `CalledOff`, running nothing, when
    /// `cancel` fires before the slot is its; while Instagram's slow-down holds there is no gap (the read asks
    /// nothing then).
    pub async fn read<T, Fut>(
        &self,
        cancel: Option<&CancellationToken>,
        read: impl FnOnce() -> Fut,
    ) -> Result<T, CalledOff>
    where
        Fut: Future<Output = T>,
    {
        let shared = &self.shared;
        let _slot = match cancel {
            Some(cancel) => tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CalledOff),
                slot = shared.reading.lock() => slot,
            },
            None => shared.reading.lock().await,
        };
        let called_off = || cancel.is_some_and(|c| c.is_cancelled());
        let read_at = *shared.read_at.lock().unwrap_or_else(|e| e.into_inner());
        let wait = read_at.saturating_sub(shared.deps.clock.now());
        if wait > 0 && !called_off() && !(shared.deps.held)() {
            shared.deps.clock.wait(wait, cancel).await;
        }
        if called_off() {
            return Err(CalledOff);
        }
        // dropped before the slot: the gap is drawn when the read ends, however it ends
        let _gap = Gap(shared);
        Ok(read().await)
    }

    /// Instagram asked a job to slow down: every job still waiting in the lane gets the same answer, at once.
    pub fn slow_down(&self) {
        self.shared.slow_down();
    }

    /// Resolves once `job` holds the turn; the turn is given up when the job ends.
    fn take(&self, job: &LaneJob) -> oneshot::Receiver<()> {
        let (go, turn) = oneshot::channel();
        {
            let mut state = self.shared.turn();
            if state.holder.is_none() {
                state.holder = Some(job.clone());
                let _ = go.send(());
            } else {
                state.queue.push_back((job.clone(), go));
            }
        }
        // only once the job is in the lane: a job that has already ended gives the turn straight back, whichever
        // thread runs this first; ended through `LaneJob::end`, before that call returns
        let weak: Weak<Shared> = Arc::downgrade(&self.shared);
        let tokens = Arc::downgrade(&job.tokens);
        job.when_ended(Box::new({
            let weak = weak.clone();
            move || {
                if let (Some(shared), Some(tokens)) = (weak.upgrade(), tokens.upgrade()) {
                    shared.release(&LaneJob { tokens });
                }
            }
        }));
        let ended = job.clone();
        tokio::spawn(async move {
            ended.ended_token().cancelled().await;
            if let Some(shared) = weak.upgrade() {
                shared.release(&ended);
            }
        });
        turn
    }

    /// The job leaves the lane without a backup; a slow-down ends every other waiting job first.
    fn leave(&self, job: &LaneJob, why: Wake) -> LaneBackup {
        {
            // one place, as the TS `splice(…, 1)`: another backup of the same job may wait in the queue too
            let mut turn = self.shared.turn();
            if let Some(at) = turn.queue.iter().position(|(waiting, _)| waiting.is(job)) {
                turn.queue.remove(at);
            }
        }
        if why == Wake::RateLimited {
            self.shared.slow_down();
        }
        self.shared.release(job);
        if why == Wake::Cancelled {
            LaneBackup::Cancelled
        } else {
            LaneBackup::Answer(slowed_down())
        }
    }

    /// Listens for slow-downs from now on.
    fn subscribe(&self) -> watch::Receiver<u64> {
        self.shared.slow_downs.subscribe()
    }

    /// What comes first: `work`, the job's cancel, or a slow-down `slow_downs` hears (it listens from when it was
    /// subscribed, before `work` was asked for).
    async fn until(
        &self,
        job: &LaneJob,
        mut slow_downs: watch::Receiver<u64>,
        work: impl Future,
    ) -> Wake {
        if job.cancelled() {
            return Wake::Cancelled;
        }
        tokio::select! {
            biased;
            () = job.cancel_token().cancelled() => Wake::Cancelled,
            _ = slow_downs.changed() => Wake::RateLimited,
            _ = work => Wake::Go,
        }
    }
}

/// Sets when the next read may start as a read ends, however it ends.
struct Gap<'a>(&'a Shared);

impl Drop for Gap<'_> {
    fn drop(&mut self) {
        let shared = self.0;
        let gap = READ_GAP.0 + (shared.deps.random)() * (READ_GAP.1 - READ_GAP.0);
        let at = shared.deps.clock.now() + gap.round() as u64;
        *shared.read_at.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures_util::FutureExt;

    use super::*;
    use crate::instagram::pacer::SystemClock;

    fn lane() -> InstagramLane {
        InstagramLane::new(LaneDeps {
            clock: Arc::new(SystemClock::new()),
            random: Arc::new(|| 0.0),
            held: Arc::new(|| false),
            settled: Arc::new(|| async {}.boxed()),
        })
    }

    fn job() -> LaneJob {
        LaneJob::new(CancellationToken::new(), CancellationToken::new())
    }

    fn queued(l: &InstagramLane) -> usize {
        l.shared.turn().queue.len()
    }

    #[tokio::test(start_paused = true)]
    async fn takes_only_one_of_a_jobs_places_out_of_the_queue_as_it_leaves() {
        let l = lane();
        let (a, b) = (job(), job());
        let _held = l.take(&a);
        let _first = l.take(&b);
        let _second = l.take(&b);
        assert_eq!(queued(&l), 2);
        assert_eq!(l.leave(&b, Wake::Cancelled), LaneBackup::Cancelled);
        assert_eq!(queued(&l), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn hands_no_turn_to_a_job_whose_place_in_the_queue_went() {
        let l = lane();
        let (a, b) = (job(), job());
        l.backup(&a, || async { StartResult::Ok }).await;
        let starts = Arc::new(AtomicUsize::new(0));
        let mut waiting = Box::pin({
            let (l, b, starts) = (l.clone(), b.clone(), starts.clone());
            async move {
                l.backup(&b, move || {
                    starts.fetch_add(1, Ordering::SeqCst);
                    async { StartResult::Ok }
                })
                .await
            }
        });
        assert!((&mut waiting).now_or_never().is_none());
        assert_eq!(queued(&l), 1);
        // its place is gone without it being handed the turn: it waits on, starting nothing
        l.shared.turn().queue.clear();
        assert!((&mut waiting).now_or_never().is_none());
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        b.cancel_token().cancel();
        assert_eq!(waiting.await, LaneBackup::Cancelled);
        assert_eq!(starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn ends_a_wait_with_a_slow_down_that_came_after_it_was_asked_for_before_it_was_polled() {
        let l = lane();
        let a = job();
        let slow_downs = l.subscribe();
        let wait = l.until(&a, slow_downs, std::future::pending::<()>());
        l.slow_down();
        assert_eq!(wait.await, Wake::RateLimited);
    }
}
