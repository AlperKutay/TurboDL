//! The registry of jobs (TS `jobs/jobs.ts`): starts them, keeps the latest ones and follows their events.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use indexmap::IndexMap;

use super::job_record::{JobClock, JobOutcome, JobRecord, NO_RESULT, Unsubscribe};
use super::kind::job_kind_of;
use super::model::{Job, JobEvent, JobReason, JobRequest};

/// Does the work of one job and ends it through the record.
pub type JobRunner = Arc<dyn Fn(JobRecord) -> BoxFuture<'static, ()> + Send + Sync>;

/// Jobs kept, at most, besides the ones still going.
const KEEP: usize = 200;

pub struct JobsOptions {
    pub run: JobRunner,
    /// ms; the system clock unless given.
    pub now: Option<JobClock>,
    pub new_id: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// 200 unless given.
    pub keep: Option<usize>,
}

impl JobsOptions {
    pub fn new(run: JobRunner) -> Self {
        Self {
            run,
            now: None,
            new_id: None,
            keep: None,
        }
    }
}

struct Inner {
    run: JobRunner,
    now: JobClock,
    new_id: Arc<dyn Fn() -> String + Send + Sync>,
    keep: usize,
    records: Mutex<IndexMap<String, JobRecord>>,
}

/// The registry of jobs: starts them, keeps the latest ones and follows their events. Clones are the same registry.
#[derive(Clone)]
pub struct Jobs {
    inner: Arc<Inner>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The time in base 36 and six random base-36 digits.
fn new_id() -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let random: String = (0..6)
        .map(|_| DIGITS[fastrand::usize(..36)] as char)
        .collect();
    format!("{}{random}", base36(now_ms().max(0) as u64))
}

/// Ends the job however its runner's task ends: dropped (aborted) or panicking without ending it.
struct EndsTheJob(JobRecord);

impl Drop for EndsTheJob {
    fn drop(&mut self) {
        if !self.0.is_ended() {
            self.0.cancel_token().cancel();
            self.0
                .end(JobOutcome::failed(JobReason::Error, NO_RESULT.to_string()));
        }
    }
}

/// Ends a job its runner came back from: without a result, or with the panic's message.
fn ends(job: &JobRecord, outcome: std::thread::Result<()>) {
    let error = match outcome {
        Ok(()) => NO_RESULT.to_string(),
        Err(panic) => panic_text(&*panic),
    };
    job.end(JobOutcome::failed(JobReason::Error, error));
}

/// A panic's message, as a thrown error's.
pub(crate) fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| NO_RESULT.to_string())
}

impl Jobs {
    pub fn new(o: JobsOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                run: o.run,
                now: o.now.unwrap_or_else(|| Arc::new(now_ms)),
                new_id: o.new_id.unwrap_or_else(|| Arc::new(new_id)),
                keep: o.keep.unwrap_or(KEEP),
                records: Mutex::new(IndexMap::new()),
            }),
        }
    }

    fn records(&self) -> MutexGuard<'_, IndexMap<String, JobRecord>> {
        self.inner.records.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a job for `request`; the job as it was created. Its runner runs here up to its first wait, as the TS
    /// one does (a profile job takes its place in the lane before this returns), then on a task of its own.
    ///
    /// The runner's first steps run in the caller, and may go further than the TS's first `await` (a Rust future
    /// that is ready doesn't wait): they may end the job and tell its listeners before this returns. So:
    /// - never call it holding a lock the job's listeners (or `create_followed`'s listener) take: it deadlocks;
    /// - call it only from a Tokio runtime task, never from the UI thread: the runner's first steps may take as long
    ///   as a page read that happens to be ready, and need the runtime.
    pub fn create(&self, request: JobRequest) -> Job {
        self.start(request, None).0
    }

    /// As [`Self::create`], with `listener` following the job from before its runner starts: nothing it reports is
    /// missed (the TS caller subscribes in the turn it created the job in).
    pub fn create_followed(
        &self,
        request: JobRequest,
        listener: impl Fn(&JobEvent) + Send + Sync + 'static,
    ) -> (Job, Unsubscribe) {
        let (job, unsubscribe, _) = self.start(request, Some(Box::new(listener)));
        (job, unsubscribe.expect("a listener was given"))
    }

    /// As [`Self::create_followed`], with the job once it has ended (as [`Self::ended`]), from its record: the job's
    /// end comes even when the registry no longer keeps it (a later start may let go of a job that has ended).
    pub fn create_followed_with_end(
        &self,
        request: JobRequest,
        listener: impl Fn(&JobEvent) + Send + Sync + 'static,
    ) -> (Job, Unsubscribe, BoxFuture<'static, Job>) {
        let (job, unsubscribe, record) = self.start(request, Some(Box::new(listener)));
        (
            job,
            unsubscribe.expect("a listener was given"),
            record.ended().boxed(),
        )
    }

    #[allow(clippy::type_complexity)]
    fn start(
        &self,
        request: JobRequest,
        listener: Option<Box<dyn Fn(&JobEvent) + Send + Sync>>,
    ) -> (Job, Option<Unsubscribe>, JobRecord) {
        let inner = &self.inner;
        let kind = job_kind_of(&request.url);
        let record = JobRecord::new((inner.new_id)(), request, kind, inner.now.clone());
        let (created, unsubscribe) = match listener {
            Some(listener) => {
                let (job, unsubscribe) = record.follow(listener);
                (job, Some(unsubscribe))
            }
            None => (record.view(), None),
        };
        self.records()
            .insert(record.id().to_string(), record.clone());
        let guard = EndsTheJob(record.clone());
        let mut run = AssertUnwindSafe((inner.run)(record.clone()))
            .catch_unwind()
            .boxed();
        // as the TS runner, it runs here up to its first wait: jobs created one after the other take their places
        // (in the lane above all) in that order; the rest runs on a task of its own, which polls it again at once
        let mut first = Context::from_waker(Waker::noop());
        match run.as_mut().poll(&mut first) {
            Poll::Ready(outcome) => ends(&guard.0, outcome),
            Poll::Pending => {
                tokio::spawn(async move {
                    ends(&guard.0, run.await);
                    drop(guard);
                });
            }
        }
        self.trim(&created.id);
        (created, unsubscribe, record)
    }

    /// Newest first.
    pub fn list(&self) -> Vec<Job> {
        self.records().values().rev().map(JobRecord::view).collect()
    }

    pub fn get(&self, id: &str) -> Option<Job> {
        self.records().get(id).map(JobRecord::view)
    }

    /// The job's record, while it is kept.
    pub fn record(&self, id: &str) -> Option<JobRecord> {
        self.records().get(id).cloned()
    }

    pub fn cancel(&self, id: &str) -> Option<Job> {
        let record = self.record(id)?;
        record.cancel();
        Some(record.view())
    }

    pub fn subscribe(
        &self,
        id: &str,
        listener: impl Fn(&JobEvent) + Send + Sync + 'static,
    ) -> Option<Unsubscribe> {
        Some(self.record(id)?.subscribe(listener))
    }

    /// Resolves with the job once it has ended.
    pub fn ended(&self, id: &str) -> Option<impl Future<Output = Job> + Send + use<>> {
        Some(self.record(id)?.ended())
    }

    /// Drops the oldest ended jobs past `keep`; never `created`, which its client is about to ask for (it may have
    /// ended at once).
    fn trim(&self, created: &str) {
        let keep = self.inner.keep;
        let mut records = self.records();
        let mut at = 0;
        while records.len() > keep && at < records.len() {
            let (id, record) = records.get_index(at).expect("in range");
            if id != created && record.is_ended() {
                records.shift_remove_index(at);
            } else {
                at += 1;
            }
        }
    }
}
