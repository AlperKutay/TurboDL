//! Every message and edit of the bot goes through here (TS `telegram/outbox.ts`): one call at a time, at least
//! [`GAP_MS`] apart; edits of one message coalesced to at most one per [`EDIT_EVERY_MS`] (final edits excepted);
//! failures retried or dropped.
//!
//! - A call is queued when [`Outbox::send`] or [`Outbox::edit`] is called, not when its future is awaited, so a
//!   caller may drop the future (TS `void this.edit(…)`). The future gives the sent message's id, or None for a send
//!   that was dropped or failed.
//! - An edit of a message whose edit still waits folds into it: the latest text and keyboard win, `final` sticks.
//! - A worker task drains the queue and ends when it is empty; the next call starts another, in the tokio runtime the
//!   outbox was made in (or the caller's), so a call may come from any thread. An API call or a clock that panics
//!   ends only the call in hand, as an error does (`outbox error: …`); the queue goes on.
//! - Retries: a 429 waits `retry_after` (5 s when Telegram doesn't say) and goes again, with no cap; a network or
//!   server error goes again after 2, 4 and 8 s and is then given up, except a send hit by a network error that may
//!   have reached Telegram, which is never repeated (it could post twice). Other errors are logged and dropped.
//! - The edit state of the 500 most recently stored messages is remembered.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use indexmap::{IndexMap, IndexSet};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use super::bot_api::{BotApi, TelegramError, TelegramErrorKind};
use super::panic_message;
use super::types::Keyboard;

/// Minimum time between two calls to Telegram, in ms.
pub const GAP_MS: i64 = 1000;
/// Minimum time between two (non-final) edits of one message, in ms.
pub const EDIT_EVERY_MS: i64 = 5000;
/// Waits before the retries of a network or server error; after the last one the call is given up.
const RETRY_DELAYS_MS: [u64; 3] = [2000, 4000, 8000];
/// Used when Telegram asks to slow down without saying for how long.
const DEFAULT_RETRY_AFTER_S: u64 = 5;
/// How many messages' edit state is remembered (the least recently stored are forgotten).
const REMEMBERED_MESSAGES: usize = 500;

/// The two Bot API calls the outbox makes.
#[async_trait]
pub trait OutboxApi: Send + Sync {
    async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
        reply_to: Option<i64>,
    ) -> Result<i64, TelegramError>;

    async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
    ) -> Result<(), TelegramError>;
}

#[async_trait]
impl OutboxApi for BotApi {
    async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
        reply_to: Option<i64>,
    ) -> Result<i64, TelegramError> {
        BotApi::send_message(self, chat_id, text, keyboard, reply_to).await
    }

    async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
    ) -> Result<(), TelegramError> {
        BotApi::edit_message_text(self, chat_id, message_id, text, keyboard).await
    }
}

/// The outbox's clock, timer and log.
pub trait OutboxEnv: Send + Sync {
    /// The time in ms.
    fn now(&self) -> i64;
    /// Waits `ms`. An error ends the call in hand (a send with None) and is logged; the later calls go on.
    fn wait(&self, ms: u64) -> BoxFuture<'static, Result<(), String>>;
    fn log(&self, text: &str);
}

/// A send's buttons and the message it answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendOpts {
    pub keyboard: Option<Keyboard>,
    pub reply_to: Option<i64>,
}

/// A queued message's end: its id once sent, None when it was dropped or failed. Dropping it leaves the message queued.
pub struct Sending(oneshot::Receiver<Option<i64>>);

impl Sending {
    /// One that was never queued: None at once.
    pub fn none() -> Self {
        Self(oneshot::channel().1)
    }
}

impl Future for Sending {
    type Output = Option<i64>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map(|id| id.ok().flatten())
    }
}

/// A queued edit's end (it went out, was skipped or dropped). Dropping it leaves the edit queued.
pub struct Editing(oneshot::Receiver<()>);

impl Editing {
    /// One that was never queued: done at once.
    pub fn none() -> Self {
        Self(oneshot::channel().1)
    }
}

impl Future for Editing {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        Pin::new(&mut self.0).poll(cx).map(|_| ())
    }
}

/// How many messages' edit state is remembered now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remembered {
    pub last_sent: usize,
    pub last_edit_at: usize,
    pub gone: usize,
}

/// A message: (chat id, message id).
type Key = (i64, i64);

/// What was last sent as a message's text and keyboard (None and an empty keyboard differ, as in the TS JSON).
type Shown = (String, Option<Keyboard>);

enum Entry {
    Send {
        chat_id: i64,
        text: String,
        opts: SendOpts,
        settle: oneshot::Sender<Option<i64>>,
    },
    Edit {
        key: Key,
        text: String,
        keyboard: Option<Keyboard>,
        is_final: bool,
        settles: Vec<oneshot::Sender<()>>,
    },
}

/// Who waits for a call's end.
enum Settle {
    Send(oneshot::Sender<Option<i64>>),
    Edit(Vec<oneshot::Sender<()>>),
}

impl Settle {
    /// Ends the call: a send gives `id`, an edit just ends.
    fn finish(self, id: Option<i64>) {
        match self {
            Self::Send(settle) => {
                let _ = settle.send(id);
            }
            Self::Edit(settles) => {
                for settle in settles {
                    let _ = settle.send(());
                }
            }
        }
    }
}

/// A call taken from the queue, without its waiters (they stay where `close` can reach them).
enum Job {
    Send {
        chat_id: i64,
        text: String,
        opts: SendOpts,
    },
    Edit {
        key: Key,
        text: String,
        keyboard: Option<Keyboard>,
    },
}

impl Entry {
    fn split(self) -> (Job, Settle) {
        match self {
            Self::Send {
                chat_id,
                text,
                opts,
                settle,
            } => (
                Job::Send {
                    chat_id,
                    text,
                    opts,
                },
                Settle::Send(settle),
            ),
            Self::Edit {
                key,
                text,
                keyboard,
                settles,
                ..
            } => (
                Job::Edit {
                    key,
                    text,
                    keyboard,
                },
                Settle::Edit(settles),
            ),
        }
    }
}

enum Outcome<T> {
    Ok(T),
    NotModified,
    NotFound,
    Dropped,
}

struct State {
    /// Calls in the order they came; an edit still in here is the waiting edit of its message.
    queue: Vec<Entry>,
    /// The waiters of the call in hand.
    current: Option<Settle>,
    last_edit_at: IndexMap<Key, i64>,
    last_sent: IndexMap<Key, Shown>,
    gone: IndexSet<Key>,
    last_call_at: Option<i64>,
    /// A worker task is draining the queue.
    running: bool,
    closed: bool,
    /// Ends the worker's idle wait.
    wake: Option<oneshot::Sender<()>>,
}

struct Shared {
    api: Arc<dyn OutboxApi>,
    env: Arc<dyn OutboxEnv>,
    /// Where the worker runs: the runtime the outbox was made in, if any.
    runtime: Option<Handle>,
    state: Mutex<State>,
}

pub struct Outbox {
    shared: Arc<Shared>,
}

impl Outbox {
    /// Its worker runs in the tokio runtime this is called in (else in the runtime of the first call that has one).
    pub fn new(api: Arc<dyn OutboxApi>, env: Arc<dyn OutboxEnv>) -> Self {
        Self {
            shared: Arc::new(Shared {
                api,
                env,
                runtime: Handle::try_current().ok(),
                state: Mutex::new(State {
                    queue: Vec::new(),
                    current: None,
                    last_edit_at: IndexMap::new(),
                    last_sent: IndexMap::new(),
                    gone: IndexSet::new(),
                    last_call_at: None,
                    running: false,
                    closed: false,
                    wake: None,
                }),
            }),
        }
    }

    /// Queues a message; its id once sent, None when it was dropped or failed (or the outbox is closed).
    pub fn send(&self, chat_id: i64, text: impl Into<String>, opts: SendOpts) -> Sending {
        let (settle, settled) = oneshot::channel();
        let mut start = None;
        {
            let mut st = self.shared.lock();
            if !st.closed {
                st.queue.push(Entry::Send {
                    chat_id,
                    text: text.into(),
                    opts,
                    settle,
                });
                start = self.shared.kick(&mut st);
            }
        }
        if let Some(start) = start {
            start.spawn();
        }
        Sending(settled)
    }

    /// Queues an edit of a message (folded into its waiting edit, if any); None as the keyboard takes the buttons
    /// away. Ends once the edit went out, was skipped or dropped.
    pub fn edit(
        &self,
        chat_id: i64,
        message_id: i64,
        text: impl Into<String>,
        keyboard: Option<Keyboard>,
        is_final: bool,
    ) -> Editing {
        let key = (chat_id, message_id);
        let (settle, settled) = oneshot::channel();
        let mut start = None;
        {
            let mut st = self.shared.lock();
            if !st.closed && !st.gone.contains(&key) {
                let text = text.into();
                let waiting = st.queue.iter_mut().find_map(|e| match e {
                    Entry::Edit {
                        key: k,
                        text,
                        keyboard,
                        is_final,
                        settles,
                    } if *k == key => Some((text, keyboard, is_final, settles)),
                    _ => None,
                });
                match waiting {
                    Some((w_text, w_keyboard, w_final, settles)) => {
                        *w_text = text;
                        *w_keyboard = keyboard;
                        *w_final |= is_final;
                        settles.push(settle);
                    }
                    None => st.queue.push(Entry::Edit {
                        key,
                        text,
                        keyboard,
                        is_final,
                        settles: vec![settle],
                    }),
                }
                start = self.shared.kick(&mut st);
            }
        }
        if let Some(start) = start {
            start.spawn();
        }
        Editing(settled)
    }

    /// Drops what is queued (a send gives None) and the call in hand; later calls end at once.
    pub fn close(&self) {
        let (queue, current, wake) = {
            let mut st = self.shared.lock();
            st.closed = true;
            (
                std::mem::take(&mut st.queue),
                st.current.take(),
                st.wake.take(),
            )
        };
        for entry in queue {
            entry.split().1.finish(None);
        }
        if let Some(current) = current {
            current.finish(None);
        }
        if let Some(wake) = wake {
            let _ = wake.send(());
        }
    }

    /// Whether a worker task is draining the queue now.
    pub fn is_working(&self) -> bool {
        self.shared.lock().running
    }

    /// How many messages' edit state is remembered.
    pub fn remembered(&self) -> Remembered {
        let st = self.shared.lock();
        Remembered {
            last_sent: st.last_sent.len(),
            last_edit_at: st.last_edit_at.len(),
            gone: st.gone.len(),
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log(&self, text: &str) {
        // a broken logger must not stop the queue
        let _ = catch_unwind(AssertUnwindSafe(|| self.env.log(text)));
    }

    /// A new call: ends the worker's idle wait, or gives a worker to start (once the state's lock is let go). With no
    /// runtime at hand the call waits in the queue for the next one that has.
    fn kick(self: &Arc<Self>, st: &mut State) -> Option<WorkerStart> {
        if let Some(wake) = st.wake.take() {
            let _ = wake.send(());
        }
        if st.running {
            return None;
        }
        let runtime = self
            .runtime
            .clone()
            .or_else(|| Handle::try_current().ok())?;
        st.running = true;
        Some(WorkerStart {
            runtime,
            // made before the task: however the task ends, even never polled (its runtime going away), the next call
            // starts another and the call in hand ends
            worker: Worker {
                shared: Arc::clone(self),
                done: false,
            },
        })
    }

    async fn run(self: Arc<Self>, mut worker: Worker) {
        loop {
            self.drain().await;
            // an error ends a drain early: go on with what is left
            let mut st = self.lock();
            if st.closed || st.queue.is_empty() {
                st.running = false;
                worker.done = true;
                return;
            }
        }
    }

    async fn drain(&self) {
        let mut in_hand = false;
        let drained = AssertUnwindSafe(self.drain_queue(&mut in_hand))
            .catch_unwind()
            .await
            // an API call or the clock panicked: as an error, it ends the call in hand
            .unwrap_or_else(|panic| Err(panic_message(&*panic)));
        if let Err(err) = drained {
            // a wait failed: the call in hand ends (a send with None) and the later calls go on
            let victim = {
                let mut st = self.lock();
                let victim = if in_hand {
                    st.current.take()
                } else if st.queue.is_empty() {
                    None
                } else {
                    Some(st.queue.remove(0).split().1)
                };
                st.current = None;
                victim
            };
            if let Some(victim) = victim {
                victim.finish(None);
            }
            self.log(&format!("outbox error: {err}"));
        }
    }

    async fn drain_queue(&self, in_hand: &mut bool) -> Result<(), String> {
        loop {
            let gap = {
                let now = self.env.now();
                let st = self.lock();
                if st.closed || st.queue.is_empty() {
                    return Ok(());
                }
                gap(&st, now)
            };
            if gap > 0 {
                self.env.wait(gap as u64).await?;
            }
            let now = self.env.now();
            let job = {
                let mut st = self.lock();
                if st.closed {
                    return Ok(());
                }
                match take_due(&mut st, now) {
                    Some((job, settle)) => {
                        st.current = Some(settle);
                        Some(job)
                    }
                    None => None,
                }
            };
            let Some(job) = job else {
                self.idle().await?;
                continue;
            };
            *in_hand = true;
            self.process(job).await?;
            *in_hand = false;
        }
    }

    /// Waits for the earliest held edit, or until a new call arrives.
    async fn idle(&self) -> Result<(), String> {
        let now = self.env.now();
        let (until, woken) = {
            let mut st = self.lock();
            let Some(until) = st.queue.iter().map(|e| due_at(&st, e)).min() else {
                return Ok(());
            };
            let (wake, woken) = oneshot::channel();
            st.wake = Some(wake);
            (until, woken)
        };
        let ms = until.saturating_sub(now).max(0) as u64;
        let waited = tokio::select! {
            biased;
            waited = self.env.wait(ms) => waited,
            _ = woken => Ok(()),
        };
        self.lock().wake = None;
        waited
    }

    async fn process(&self, job: Job) -> Result<(), String> {
        match job {
            Job::Send {
                chat_id,
                text,
                opts,
            } => {
                let out = self
                    .call_with_retry("sendMessage", true, || {
                        self.api
                            .send_message(chat_id, &text, opts.keyboard.as_ref(), opts.reply_to)
                    })
                    .await?;
                let id = match out {
                    Outcome::Ok(id) => Some(id),
                    _ => None,
                };
                let current = {
                    let mut st = self.lock();
                    if let Some(id) = id {
                        remember(&mut st.last_sent, (chat_id, id), (text, opts.keyboard));
                    }
                    st.current.take()
                };
                if let Some(current) = current {
                    current.finish(id);
                }
            }
            Job::Edit {
                key,
                text,
                keyboard,
            } => {
                let skip = {
                    let st = self.lock();
                    st.gone.contains(&key)
                        || st
                            .last_sent
                            .get(&key)
                            .is_some_and(|(t, k)| *t == text && *k == keyboard)
                };
                if !skip {
                    let (chat_id, message_id) = key;
                    let out = self
                        .call_with_retry("editMessageText", false, || {
                            self.api.edit_message_text(
                                chat_id,
                                message_id,
                                &text,
                                keyboard.as_ref(),
                            )
                        })
                        .await?;
                    let now = self.env.now();
                    let mut st = self.lock();
                    match out {
                        Outcome::Ok(()) | Outcome::NotModified => {
                            remember(&mut st.last_sent, key, (text, keyboard));
                            remember(&mut st.last_edit_at, key, now);
                        }
                        Outcome::NotFound => remember_gone(&mut st.gone, key),
                        Outcome::Dropped => {}
                    }
                }
                let current = self.lock().current.take();
                if let Some(current) = current {
                    current.finish(None);
                }
            }
        }
        Ok(())
    }

    /// Runs one call, retrying what is worth retrying. Only a failed wait is an error.
    async fn call_with_retry<T, F, Fut>(
        &self,
        what: &str,
        is_send: bool,
        mut call: F,
    ) -> Result<Outcome<T>, String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, TelegramError>>,
    {
        use TelegramErrorKind::*;
        let mut retries = 0;
        loop {
            let gap = gap(&self.lock(), self.env.now());
            if gap > 0 {
                self.env.wait(gap as u64).await?;
            }
            if self.lock().closed {
                return Ok(Outcome::Dropped);
            }
            let result = call().await;
            let now = self.env.now();
            self.lock().last_call_at = Some(now);
            let err = match result {
                Ok(value) => return Ok(Outcome::Ok(value)),
                Err(err) => err,
            };
            match err.kind {
                NotModified => return Ok(Outcome::NotModified),
                NotFound => {
                    // for an edit that means the message is gone; for a send nothing was posted
                    if is_send {
                        self.log(&format!("{what} failed (notFound): {}", err.message));
                    }
                    return Ok(Outcome::NotFound);
                }
                RateLimited => {
                    let seconds = err.retry_after.unwrap_or(DEFAULT_RETRY_AFTER_S);
                    self.env.wait(seconds.saturating_mul(1000)).await?;
                }
                Network | Server => {
                    // a send that may have reached the chat is not repeated: it could post twice
                    if is_send && err.kind == Network && !err.unsent {
                        self.log(&format!(
                            "{what} not retried, it may have been delivered: {}",
                            err.message
                        ));
                        return Ok(Outcome::Dropped);
                    }
                    let Some(&delay) = RETRY_DELAYS_MS.get(retries) else {
                        self.log(&format!(
                            "{what} given up after {retries} retries: {}",
                            err.message
                        ));
                        return Ok(Outcome::Dropped);
                    };
                    retries += 1;
                    self.env.wait(delay).await?;
                }
                Unauthorized | Conflict | TooLarge | BadRequest => {
                    // retrying would not change the answer
                    self.log(&format!(
                        "{what} failed ({}): {}",
                        err.kind.name(),
                        err.message
                    ));
                    return Ok(Outcome::Dropped);
                }
            }
        }
    }
}

/// A worker to start in a task of its own: calls made before the caller yields still coalesce.
struct WorkerStart {
    runtime: Handle,
    worker: Worker,
}

impl WorkerStart {
    fn spawn(self) {
        let shared = Arc::clone(&self.worker.shared);
        self.runtime.spawn(shared.run(self.worker));
    }
}

/// The worker task while it runs: if it is dropped before it is done (its runtime shut down), the outbox no longer
/// counts it as running and the call in hand ends with None.
struct Worker {
    shared: Arc<Shared>,
    done: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let current = {
            let mut st = self.shared.lock();
            st.running = false;
            st.current.take()
        };
        if let Some(current) = current {
            current.finish(None);
        }
    }
}

/// How long the next call must wait for the one before (≤ 0: it may go now).
fn gap(st: &State, now: i64) -> i64 {
    st.last_call_at
        .map_or(i64::MIN, |at| at.saturating_add(GAP_MS).saturating_sub(now))
}

/// When a queued call may go: a send or a final edit at once, an edit EDIT_EVERY_MS after its message's last.
fn due_at(st: &State, e: &Entry) -> i64 {
    match e {
        Entry::Send { .. } | Entry::Edit { is_final: true, .. } => i64::MIN,
        Entry::Edit { key, .. } => st
            .last_edit_at
            .get(key)
            .map_or(i64::MIN, |at| at.saturating_add(EDIT_EVERY_MS)),
    }
}

/// Takes the first queued call that may go now; None when only held edits are left. From here on a newer edit of
/// the same message starts an entry of its own.
fn take_due(st: &mut State, now: i64) -> Option<(Job, Settle)> {
    let index = st.queue.iter().position(|e| due_at(st, e) <= now)?;
    Some(st.queue.remove(index).split())
}

/// Stores a value as the most recent, keeping the REMEMBERED_MESSAGES most recently stored.
fn remember<V>(map: &mut IndexMap<Key, V>, key: Key, value: V) {
    map.shift_remove(&key);
    map.insert(key, value);
    while map.len() > REMEMBERED_MESSAGES {
        map.shift_remove_index(0);
    }
}

fn remember_gone(set: &mut IndexSet<Key>, key: Key) {
    set.shift_remove(&key);
    set.insert(key);
    while set.len() > REMEMBERED_MESSAGES {
        set.shift_remove_index(0);
    }
}
