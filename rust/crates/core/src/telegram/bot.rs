//! The bot's loop (TS `telegram/bot.ts`): long polling, recovery from errors, pairing, the bound-chat gate and the
//! state file `<userData>/telegram-state.json`.
//!
//! - [`TelegramBot::start`] runs the loop in a task of its own: `getMe` once (a new bot id empties the state file;
//!   the commands menu is registered, best effort), then `getUpdates` in a loop, each update handled in order.
//! - Each update's `update_id` is read from its JSON, and the offset moves past it before anything else, even when
//!   the update doesn't read as an [`Update`]: an odd update is ignored, never retried, and never holds up the
//!   others. The offset is on disk before an update from the owner is handled, so a crash never replays a command;
//!   ignored updates ride the store's debounce.
//! - `/start <code>` with the live pairing code binds the chat that sent it; otherwise only the bound chat's updates
//!   pass ([`owner_update`]) and go to the [`OwnerHandler`]. Everything else gets no reply at all.
//! - The bot sends and edits only in the bound chat ([`BotLink`]); the pairing reply is the one exception.
//! - The jobs it started are followed ([`super::bot_jobs`]): their listeners, called on the app's threads, only
//!   forward each event to the bot's events task, which runs beside the loop until the bot stops. The app's list
//!   hooks ([`TelegramBot::list_changed`], [`TelegramBot::list_notice`]) forward the same way.
//! - Once per bot, after `getMe` showed the state file is this bot's, what the last run left open is taken up: the
//!   jobs it followed (followed again while the app has them; after an app restart, their last words and a notice
//!   that says whether to send them again) and the list message (re-attached, or closed).
//! - Errors: a rejected token ends the loop (`tokenRejected`); a conflict retries every 30 s; a 429 waits
//!   `retry_after`; anything else is `offline`, backing off from 5 s, doubling up to a minute.
//! - [`TelegramBot::stop`] ends the poll and every wait at once, drops what the outbox still holds, waits for the
//!   loop, and writes the state file. A call the outbox has in flight is not cut short (it ends within its request
//!   cut-off and starts nothing after), as in TS. A started bot dropped without `stop` stops too.
//! - A panic in the owner handling ends only that update (`update <id> failed: …`); one in the status callback is
//!   logged (`status callback failed: …`); anything else that ends the loop is logged as `bot loop ended: …`.
//! - An update whose id can't be read moves the offset past the batch's highest readable id; a batch that confirms
//!   nothing at all is asked for again only after a pause, never in a tight loop.
//!
//! The token is scrubbed from every log line and status the bot gives.

use std::error::Error as StdError;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::bot_api::{BotApi, BotCommand, CallError, TelegramError, TelegramErrorKind};
use super::bot_jobs::JobFollower;
use super::bot_owner::BotOwner;
use super::bot_owner::is_active;
use super::gate::{OwnerUpdate, owner_update, pairing_start};
use super::outbox::{Editing, Outbox, OutboxEnv, SendOpts, Sending};
use super::panic_message;
use super::state::{BotStateFile, EMPTY_STATE, ListMessage, OpenJob};
use super::texts::{
    HELP, LIST_CLOSED, MAX_TEXT, PAIRED, RESTARTED_LINK, RESTARTED_PROFILE, RESTARTED_UNSTARTED,
    clip, job_restarted_text, list_keyboard, list_restarted_text, list_text,
};
use super::types::{Keyboard, TelegramPairing, TelegramState, Update};
use crate::api::{ApiInfo, ParsedListRequest};
use crate::instagram::options::ProfileSaveOptions;
use crate::instagram::profile_list::{ListState, ListWait, ProfileListView};
use crate::jobs::job_record::{JobListener, Unsubscribe};
use crate::jobs::model::{Job, JobEvent, JobEventBody, JobRequest};
use crate::store::JsonStore;

/// How long Telegram holds a `getUpdates` when nothing comes, in seconds.
pub const POLL_TIMEOUT_S: u64 = 50;
const BACKOFF_START_MS: u64 = 5000;
const BACKOFF_MAX_MS: u64 = 60_000;
const CONFLICT_RETRY_MS: u64 = 30_000;
const DEFAULT_RETRY_AFTER_S: u64 = 5;

/// The bot's command menu.
const COMMANDS: [(&str, &str); 4] = [
    ("status", "What is running"),
    ("stop", "Stop a download or the list"),
    ("list", "Show the profile list"),
    ("help", "What the bot understands"),
];

/// What the bot may ask of the app (TS `BotApp`): the jobs API's job and list calls, plus the settings' defaults.
#[async_trait]
pub trait BotApp: Send + Sync {
    async fn info(&self) -> ApiInfo;
    /// The job as it was created, or why the app couldn't start it.
    fn create_job(&self, request: JobRequest) -> Result<Job, String>;
    fn job(&self, id: &str) -> Option<Job>;
    /// The job right after the cancel; None: no such job.
    fn cancel_job(&self, id: &str) -> Option<Job>;
    /// The job as it is now and every event after it, with nothing missed or told twice; None: no such job.
    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)>;
    /// The profile list, or None when there is none.
    fn list(&self) -> Option<ProfileListView>;
    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String>;
    /// Done once the list has stopped.
    async fn stop_list(&self);
    async fn continue_list(&self) -> Result<(), String>;
    async fn close_list(&self) -> Result<(), String>;
    /// What a backup saves and how long a list waits, from the settings.
    fn defaults(&self) -> BotDefaults;
}

/// The settings' defaults for what the chat starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotDefaults {
    pub save: ProfileSaveOptions,
    pub wait: ListWait,
}

/// What comes with a reported state: the bot's @name once known, the problem's text (scrubbed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotReport {
    pub bot: Option<String>,
    pub error: Option<String>,
}

/// The bot's owner (the service): the bound chat, the pairing, and where the bot reports.
pub trait BotHost: Send + Sync {
    /// The bound chat, read anew for each update.
    fn chat_id(&self) -> Option<u64>;
    /// The pairing that waits, if any.
    fn pairing(&self) -> Option<TelegramPairing>;
    /// A chat sent the live pairing code.
    fn paired(&self, chat_id: u64);
    /// The bot's state changed (a repeated state other than `ok` is not told again).
    fn status(&self, state: TelegramState, report: BotReport);
    /// A line for the app's log, already scrubbed of the token.
    fn log(&self, text: &str);
}

/// The bot's clock, and the waits of its loop (backoff, conflict, rate limit).
pub trait BotClock: Send + Sync {
    /// Epoch ms.
    fn now(&self) -> i64;
    /// Waits `ms`, or less when `cancel` fires.
    fn wait(&self, ms: u64, cancel: CancellationToken) -> BoxFuture<'static, ()>;
}

/// The system clock and tokio's timer.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl BotClock for SystemClock {
    fn now(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }

    fn wait(&self, ms: u64, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        Box::pin(cancellable_sleep(ms, cancel))
    }
}

async fn cancellable_sleep(ms: u64, cancel: CancellationToken) {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
        _ = cancel.cancelled() => {}
    }
}

/// Why handling an owner's update failed; logged as `update <id> failed: …`.
pub type HandleError = Box<dyn StdError + Send + Sync>;

/// What the bound chat's messages and presses do (TS `OwnerHandler`). The loop hands it each update in order.
#[async_trait]
pub trait OwnerHandler: Send {
    async fn handle(&mut self, update: OwnerUpdate, bot: &BotLink) -> Result<(), HandleError>;
}

pub struct BotOptions {
    pub api: Arc<BotApi>,
    pub app: Arc<dyn BotApp>,
    pub host: Arc<dyn BotHost>,
    /// What the bound chat's updates go to; None: the bot's own ([`BotOwner`]).
    pub owner: Option<Box<dyn OwnerHandler>>,
    /// `<userData>/telegram-state.json`, shared by every bot in turn.
    pub store: Arc<JsonStore<BotStateFile>>,
    /// True only for the bot's first start since the app started: open jobs the app doesn't have are then a
    /// restart's.
    pub after_app_start: bool,
    pub clock: Arc<dyn BotClock>,
}

struct Status {
    current: TelegramState,
    bot_name: Option<String>,
    backoff_ms: u64,
}

/// Called with a job's id as its entry goes into the state file.
type OpenedHook = Arc<dyn Fn(&str) + Send + Sync>;

/// What reaches the bot's events task from the app's threads.
enum BotEvent {
    Job(JobEvent),
    ListChanged(Option<ProfileListView>),
    ListNotice(String),
}

pub(super) struct Inner {
    api: Arc<BotApi>,
    pub(super) app: Arc<dyn BotApp>,
    host: Arc<dyn BotHost>,
    store: Arc<JsonStore<BotStateFile>>,
    clock: Arc<dyn BotClock>,
    outbox: Outbox,
    /// Ends the poll and every wait on stop.
    cancel: CancellationToken,
    stopped: AtomicBool,
    started: AtomicBool,
    /// Fired once the loop has ended.
    finished: CancellationToken,
    /// Fired once the events task has ended.
    events_finished: CancellationToken,
    /// Set (under the state's lock) once `stop()` wrote the state for the last time: the bot writes it no more, as
    /// the next bot shares the file.
    store_closed: AtomicBool,
    after_app_start: bool,
    /// What the last run left open has been taken up (once per bot).
    resumed: AtomicBool,
    /// The followed list as the bot last heard of it (what its message shows): a finished list that changes is a new
    /// list in its place.
    list_last: Mutex<Option<ProfileListView>>,
    /// Held while the list message is re-attached, replaced or follows a change, so these never interleave (a change
    /// can't flip `active` before recovery reads it, or edit a message that was just retired).
    list_section: Mutex<()>,
    /// Called as a job's entry goes into the state (a test's seam).
    opened_hook: Mutex<Option<OpenedHook>>,
    state: Mutex<BotStateFile>,
    status: Mutex<Status>,
    pub(super) jobs: JobFollower,
    events: mpsc::UnboundedSender<BotEvent>,
    /// Taken by the events task when the bot starts.
    events_rx: Mutex<Option<mpsc::UnboundedReceiver<BotEvent>>>,
}

/// One bot on one token.
pub struct TelegramBot {
    inner: Arc<Inner>,
    owner: Mutex<Option<Box<dyn OwnerHandler>>>,
}

/// The outbox's waits: tokio's timer, ended at once when the bot stops; its log scrubbed of the token.
struct Pause {
    clock: Arc<dyn BotClock>,
    cancel: CancellationToken,
    host: Arc<dyn BotHost>,
    api: Arc<BotApi>,
}

impl OutboxEnv for Pause {
    fn now(&self) -> i64 {
        self.clock.now()
    }

    fn wait(&self, ms: u64) -> BoxFuture<'static, Result<(), String>> {
        let cancel = self.cancel.clone();
        Box::pin(async move {
            cancellable_sleep(ms, cancel).await;
            Ok(())
        })
    }

    fn log(&self, text: &str) {
        self.host.log(&self.api.scrub(text));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl TelegramBot {
    /// A bot, not running yet; its state is read from the store now.
    pub fn new(o: BotOptions) -> Self {
        let cancel = CancellationToken::new();
        let outbox = Outbox::new(
            o.api.clone(),
            Arc::new(Pause {
                clock: o.clock.clone(),
                cancel: cancel.clone(),
                host: o.host.clone(),
                api: o.api.clone(),
            }),
        );
        let state = o.store.load(|| EMPTY_STATE);
        let owner = o
            .owner
            .unwrap_or_else(|| Box::new(BotOwner::new(o.clock.clone())));
        let (events, events_rx) = mpsc::unbounded_channel();
        Self {
            inner: Arc::new(Inner {
                api: o.api,
                app: o.app,
                host: o.host,
                store: o.store,
                clock: o.clock,
                outbox,
                cancel,
                stopped: AtomicBool::new(false),
                started: AtomicBool::new(false),
                finished: CancellationToken::new(),
                events_finished: CancellationToken::new(),
                store_closed: AtomicBool::new(false),
                after_app_start: o.after_app_start,
                resumed: AtomicBool::new(false),
                list_last: Mutex::new(None),
                list_section: Mutex::new(()),
                opened_hook: Mutex::new(None),
                state: Mutex::new(state),
                status: Mutex::new(Status {
                    current: TelegramState::Off,
                    bot_name: None,
                    backoff_ms: BACKOFF_START_MS,
                }),
                jobs: JobFollower::default(),
                events,
                events_rx: Mutex::new(Some(events_rx)),
            }),
            owner: Mutex::new(Some(owner)),
        }
    }

    /// Runs the loop in the background (inside a tokio runtime); once per bot, never after stop.
    pub fn start(&self) {
        let inner = &self.inner;
        if inner.is_stopped() || inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let finished = inner.finished.clone().drop_guard();
        let Some(owner) = lock(&self.owner).take() else {
            return;
        };
        if let Some(events) = lock(&inner.events_rx).take() {
            // fired however the events task ends, even if it never runs
            let done = inner.events_finished.clone().drop_guard();
            let events_inner = Arc::clone(inner);
            tokio::spawn(async move {
                let _done = done;
                events_inner.run_events(events).await;
            });
        }
        let inner = Arc::clone(inner);
        tokio::spawn(async move {
            // fired however the loop ends, even if the task never runs
            let _finished = finished;
            if let Err(panic) = AssertUnwindSafe(Arc::clone(&inner).run(owner))
                .catch_unwind()
                .await
            {
                inner.log(&format!("bot loop ended: {}", panic_message(&*panic)));
            }
        });
    }

    /// Ends the poll and every wait, drops what the outbox holds, waits for the loop, then writes the state file.
    pub async fn stop(&self) {
        let inner = &self.inner;
        if !inner.stopped.swap(true, Ordering::SeqCst) {
            inner.jobs.stop();
            inner.outbox.close();
            inner.cancel.cancel();
            // on disk already, should the caller stop waiting for the loop
            inner.persist_now();
        }
        if inner.started.load(Ordering::SeqCst) {
            inner.finished.cancelled().await;
            // what the app told before the stop is marked (a job's end) before the last write
            inner.events_finished.cancelled().await;
        }
        inner.close_store();
    }
}

impl TelegramBot {
    /// Calls `hook` with a job's id as its entry goes into the state file (a test's seam: it may hold the bot there).
    #[doc(hidden)]
    pub fn on_job_opened(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *lock(&self.inner.opened_hook) = Some(Arc::new(hook));
    }

    /// The profile list changed (the app's list hook; any thread): the list message the bot follows shows it, and
    /// the state file keeps whether it goes on by itself, for the notice after a restart. A closed list's message
    /// says so and is forgotten. Ignored once the bot stopped (the app's quit stops the list after the bot) and
    /// before it has recovered (the state may be another bot's; recovery catches up).
    pub fn list_changed(&self, list: Option<ProfileListView>) {
        let inner = &self.inner;
        if inner.is_stopped() || !inner.resumed.load(Ordering::SeqCst) {
            return;
        }
        let _ = inner.events.send(BotEvent::ListChanged(list));
    }

    /// Something to tell the chat about the list (it finished, or stopped by itself; the app's notify hook, any
    /// thread): a new message, so the phone notifies.
    pub fn list_notice(&self, text: &str) {
        let inner = &self.inner;
        if inner.is_stopped() {
            return;
        }
        // the bound chat is read on the bot's side, not on the app's thread
        let _ = inner.events.send(BotEvent::ListNotice(text.to_string()));
    }
}

impl Drop for TelegramBot {
    /// A started bot nobody stopped: its poll and waits end, and what the outbox holds is dropped.
    fn drop(&mut self) {
        let inner = &self.inner;
        if inner.started.load(Ordering::SeqCst) && !inner.stopped.swap(true, Ordering::SeqCst) {
            inner.jobs.stop();
            inner.outbox.close();
            inner.cancel.cancel();
            inner.persist_now();
        }
    }
}

/// An update's id: a whole number, also when written as `101.0`.
fn update_id(raw: &Value) -> Option<i64> {
    let id = raw.get("update_id")?;
    id.as_i64().or_else(|| {
        id.as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0)
            .map(|f| f as i64)
    })
}

impl Inner {
    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Queues a message to the bound chat; another chat gets nothing (None).
    pub(super) fn send(&self, chat_id: i64, text: impl Into<String>, opts: SendOpts) -> Sending {
        if self.bound(chat_id) {
            self.outbox.send(chat_id, text, opts)
        } else {
            Sending::none()
        }
    }

    /// Queues an edit of a message in the bound chat; one in another chat is dropped.
    pub(super) fn edit(
        &self,
        chat_id: i64,
        message_id: i64,
        text: impl Into<String>,
        keyboard: Option<Keyboard>,
        is_final: bool,
    ) -> Editing {
        if self.bound(chat_id) {
            self.outbox
                .edit(chat_id, message_id, text, keyboard, is_final)
        } else {
            Editing::none()
        }
    }

    /// A job listener for the app: it only hands each event to the bot's events task.
    pub(super) fn listener(&self) -> JobListener {
        let events = self.events.clone();
        Arc::new(move |event: &JobEvent| {
            let _ = events.send(BotEvent::Job(event.clone()));
        })
    }

    /// The events from the app, one at a time, until the bot stops.
    async fn run_events(self: Arc<Self>, mut events: mpsc::UnboundedReceiver<BotEvent>) {
        loop {
            let event = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    self.mark_queued_ends(&mut events);
                    return;
                }
                event = events.recv() => match event {
                    Some(event) => event,
                    None => return,
                },
            };
            let what = match event {
                BotEvent::Job(_) => "following a job",
                BotEvent::ListChanged(_) | BotEvent::ListNotice(_) => "showing the list",
            };
            let handled = catch_unwind(AssertUnwindSafe(|| match event {
                BotEvent::Job(event) => self.jobs.hear(&self, &event),
                BotEvent::ListChanged(list) => self.on_list_changed(list),
                BotEvent::ListNotice(text) => self.on_list_notice(&text),
            }));
            if let Err(panic) = handled {
                self.log(&format!("{what} failed: {}", panic_message(&*panic)));
            }
        }
    }

    /// The bot stopped: a job's end the app told before it, still queued, marks the job's entry as ended (TS marked it
    /// as it came), so a restart doesn't call the job unfinished. Nothing else is acted on.
    fn mark_queued_ends(&self, events: &mut mpsc::UnboundedReceiver<BotEvent>) {
        let mut marked = false;
        while let Ok(event) = events.try_recv() {
            if let BotEvent::Job(JobEvent {
                job_id,
                body: JobEventBody::End { .. },
            }) = event
            {
                marked |= self.mark_job(&job_id, |job| !std::mem::replace(&mut job.ended, true));
            }
        }
        if marked {
            self.save_state();
            self.persist_now();
        }
    }

    /// The last write of the state: from here on the bot leaves the file alone.
    fn close_store(&self) {
        {
            // under the state's lock, as every save: none comes in between
            let _state = self.state();
            self.store_closed.store(true, Ordering::SeqCst);
        }
        if let Err(err) = self.store.flush() {
            self.log(&format!("could not save the bot state: {err}"));
        }
    }

    /// A job has its message: it goes into the state file.
    pub(super) fn job_opened(&self, job: OpenJob) {
        let hook = lock(&self.opened_hook).clone();
        if let Some(hook) = hook {
            hook(&job.job_id);
        }
        self.state().jobs.push(job);
        self.save_state();
    }

    /// The job ended and its last words are going out: on disk at once, so a restart doesn't call it unfinished.
    pub(super) fn job_ended(&self, job_id: &str) {
        let marked = self.mark_job(job_id, |job| {
            job.ended = true;
            true
        });
        if marked {
            self.save_state();
            self.persist_now();
        }
    }

    /// The job got under way (once): on disk at once, so a restart right after doesn't tell the owner to send a
    /// resumed download again.
    pub(super) fn job_started(&self, job_id: &str) {
        let marked = self.mark_job(job_id, |job| !std::mem::replace(&mut job.started, true));
        if marked {
            self.save_state();
            self.persist_now();
        }
    }

    /// The job's summary went out: it leaves the state file.
    pub(super) fn job_closed(&self, job_id: &str) {
        self.state().jobs.retain(|job| job.job_id != job_id);
        self.save_state();
    }

    /// Changes the job's entry in the state; whether `f` changed it.
    fn mark_job(&self, job_id: &str, f: impl FnOnce(&mut OpenJob) -> bool) -> bool {
        self.state()
            .jobs
            .iter_mut()
            .find(|job| job.job_id == job_id)
            .is_some_and(f)
    }

    /// The list message the bot follows from now on.
    pub(super) fn list_opened(&self, chat_id: i64, message_id: i64, active: bool) {
        let _list = lock(&self.list_section);
        let old = self.state().list;
        // the message followed until now would keep buttons that act on whatever list is there from now on
        if let Some(old) = old
            && (old.chat_id != chat_id || old.message_id != message_id)
        {
            self.retire_list(&old);
        }
        *lock(&self.list_last) = self.app.list();
        self.state().list = Some(ListMessage {
            chat_id,
            message_id,
            active,
        });
        self.save_state();
    }

    fn on_list_changed(&self, list: Option<ProfileListView>) {
        let _list = lock(&self.list_section);
        if self.is_stopped() {
            return;
        }
        let Some(followed) = self.state().list else {
            return;
        };
        let Some(list) = list else {
            self.list_closed(&followed);
            return;
        };
        let last_finished = lock(&self.list_last)
            .as_ref()
            .is_some_and(|last| last.state == ListState::Finished);
        if last_finished && list.state != ListState::Finished {
            // a new list took the finished one's place: the message keeps the finished list's last words, without
            // the Close button, which would now close the new list
            self.retire_list(&followed);
            self.forget_list();
            return;
        }
        let active = is_active(Some(&list));
        let changed = {
            let mut state = self.state();
            match state.list.as_mut() {
                Some(l) if l.active != active => {
                    l.active = active;
                    true
                }
                _ => false,
            }
        };
        if changed {
            // on disk at once: a crash before the debounced save would lose the restart notice, or send a false one
            self.save_state();
            self.persist_now();
        }
        drop(self.edit(
            followed.chat_id,
            followed.message_id,
            list_text(&list, self.clock.now()),
            Some(list_keyboard(&list)),
            false,
        ));
        *lock(&self.list_last) = Some(list);
    }

    fn on_list_notice(&self, text: &str) {
        if self.is_stopped() {
            return;
        }
        let Some(chat_id) = self.host.chat_id().and_then(|c| i64::try_from(c).ok()) else {
            return;
        };
        drop(self.send(chat_id, clip(text, MAX_TEXT), SendOpts::default()));
    }

    /// The bot no longer follows a list message.
    fn forget_list(&self) {
        self.state().list = None;
        *lock(&self.list_last) = None;
        self.save_state();
    }

    /// A list message the bot stops following keeps its last words, without buttons that would act on another list.
    fn retire_list(&self, followed: &ListMessage) {
        let list = lock(&self.list_last).clone().or_else(|| self.app.list());
        if let Some(list) = list {
            drop(self.edit(
                followed.chat_id,
                followed.message_id,
                list_text(&list, self.clock.now()),
                None,
                true,
            ));
        }
    }

    /// The list is gone: its message says so, without buttons that could only fail, and is forgotten.
    fn list_closed(&self, followed: &ListMessage) {
        self.forget_list();
        drop(self.edit(
            followed.chat_id,
            followed.message_id,
            LIST_CLOSED,
            None,
            true,
        ));
    }

    fn state(&self) -> MutexGuard<'_, BotStateFile> {
        lock(&self.state)
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        lock(&self.status)
    }

    pub(super) fn log(&self, text: &str) {
        let text = self.api.scrub(text);
        // a broken logger must not stop the bot
        let _ = catch_unwind(AssertUnwindSafe(|| self.host.log(&text)));
    }

    /// `chat_id` is the bound chat.
    fn bound(&self, chat_id: i64) -> bool {
        self.host.chat_id().and_then(|c| i64::try_from(c).ok()) == Some(chat_id)
    }

    /// Saves the state after the store's debounce.
    fn save_state(&self) {
        // under the state's lock: saves reach the store in the order the state changed, whichever task makes them
        let state = self.state();
        if self.store_closed.load(Ordering::SeqCst) {
            return;
        }
        self.store.save(state.clone());
    }

    /// Writes the state to disk now (ignored updates keep the debounced save).
    fn persist_now(&self) {
        if self.store_closed.load(Ordering::SeqCst) {
            return;
        }
        if let Err(err) = self.store.flush() {
            self.log(&format!("could not save the bot state: {err}"));
        }
    }

    fn report(&self, state: TelegramState, report: BotReport) {
        if self.is_stopped() {
            return;
        }
        {
            let mut status = self.status();
            if state == status.current && state != TelegramState::Ok {
                return;
            }
            status.current = state;
        }
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.host.status(state, report))) {
            self.log(&format!(
                "status callback failed: {}",
                panic_message(&*panic)
            ));
        }
    }

    /// A call went through: the connection is fine again.
    fn succeeded(&self) {
        let bot = {
            let mut status = self.status();
            status.backoff_ms = BACKOFF_START_MS;
            if status.current == TelegramState::Ok {
                return;
            }
            status.bot_name.clone()
        };
        self.report(TelegramState::Ok, BotReport { bot, error: None });
    }

    async fn sleep(&self, ms: u64) {
        self.clock.wait(ms, self.cancel.clone()).await;
    }

    async fn run(self: Arc<Self>, mut owner: Box<dyn OwnerHandler>) {
        let link = BotLink {
            inner: Arc::clone(&self),
        };
        self.report(TelegramState::Connecting, BotReport::default());
        let mut ready = false;
        while !self.is_stopped() {
            let err = match self.poll(&mut ready, owner.as_mut(), &link).await {
                Ok(()) => continue,
                Err(CallError::Aborted) => break,
                Err(CallError::Telegram(err)) => err,
            };
            if self.is_stopped() || !self.recover(&err).await {
                break;
            }
        }
    }

    /// One round: the setup until it is done, then a poll and its updates.
    async fn poll(
        self: &Arc<Self>,
        ready: &mut bool,
        owner: &mut dyn OwnerHandler,
        link: &BotLink,
    ) -> Result<(), CallError> {
        if !*ready {
            if !self.setup().await? {
                return Ok(());
            }
            *ready = true;
        }
        let offset = self.state().offset;
        let updates = self
            .api
            .get_updates(offset, POLL_TIMEOUT_S, &self.cancel)
            .await?;
        self.succeeded();
        let highest = updates.iter().filter_map(update_id).max();
        let before = offset;
        let fetched = !updates.is_empty();
        for update in updates {
            if self.is_stopped() {
                break;
            }
            self.handle(update, highest, owner, link).await;
        }
        if fetched && !self.is_stopped() && self.state().offset == before {
            // nothing in it could be confirmed: Telegram would hand it back at once
            self.sleep(BACKOFF_START_MS).await;
        }
        Ok(())
    }

    /// `getMe`, the state file made this bot's, what the last run left open, the command menu. False when the bot
    /// stopped meanwhile.
    async fn setup(self: &Arc<Self>) -> Result<bool, CallError> {
        let me = self.api.get_me(Some(&self.cancel)).await?;
        if self.is_stopped() {
            return Ok(false);
        }
        self.status().bot_name = Some(me.username).filter(|name| !name.is_empty());
        self.succeeded();
        let other_bot = {
            let mut state = self.state();
            let other = state.bot_id != Some(me.id);
            if other {
                *state = BotStateFile {
                    bot_id: Some(me.id),
                    ..EMPTY_STATE
                };
            }
            other
        };
        if other_bot {
            self.save_state();
        }
        self.resume();
        let commands: Vec<BotCommand> = COMMANDS
            .iter()
            .map(|(command, description)| BotCommand {
                command: command.to_string(),
                description: description.to_string(),
            })
            .collect();
        match self
            .api
            .set_my_commands(&commands, Some(&self.cancel))
            .await
        {
            Ok(()) => {}
            Err(CallError::Aborted) => return Ok(false),
            Err(CallError::Telegram(err)) => {
                // the commands menu is a nicety: without it the bot still works
                if self.is_stopped() {
                    return Ok(false);
                }
                self.log(&format!("could not register the commands: {err}"));
            }
        }
        Ok(true)
    }

    /// Once per bot, after the state is known to be this bot's: the jobs and the list message the last run left
    /// open. A job the app still has is followed again; one it lost to a restart gets its last words and a notice;
    /// anything for a chat that is no longer bound is dropped. The state is on disk at once afterwards, so a crash
    /// right after doesn't repeat the notices.
    fn resume(self: &Arc<Self>) {
        // a list change that comes meanwhile waits until the list message is re-attached
        let _list = lock(&self.list_section);
        if self.resumed.swap(true, Ordering::SeqCst) {
            return;
        }
        let chat_id = self.host.chat_id().and_then(|c| i64::try_from(c).ok());
        // the jobs followed again come back through `job_opened`
        let open = std::mem::take(&mut self.state().jobs);
        for entry in open {
            if Some(entry.chat_id) != chat_id {
                continue;
            }
            if entry.ended {
                // its last words were on their way when the bot stopped: never "unfinished", never a second
                // summary; but the final edit may not have gone out, so the message loses its Stop button
                drop(self.edit(
                    entry.chat_id,
                    entry.message_id,
                    job_restarted_text(&entry.label),
                    None,
                    true,
                ));
                continue;
            }
            match self.app.job(&entry.job_id) {
                Some(job) => self.jobs.follow(
                    self,
                    entry.chat_id,
                    job,
                    entry.label,
                    Some(entry.message_id),
                    entry.started,
                ),
                // within one app run a job the app has let go of ended long ago: nothing to say
                None if self.after_app_start => self.restarted(&entry),
                None => {}
            }
        }
        self.resume_list(chat_id);
        self.save_state();
        self.persist_now();
    }

    /// A job the restart ended (a backup, or a link that hadn't got under way) or took out of the bot's hands (a
    /// download that goes on in the app).
    fn restarted(&self, entry: &OpenJob) {
        drop(self.edit(
            entry.chat_id,
            entry.message_id,
            job_restarted_text(&entry.label),
            None,
            true,
        ));
        // a download that started must not be sent again: it would make a second, numbered copy next to the
        // resumed one. One still queued or resolving left nothing in the app to resume.
        let notice = if entry.kind == "instagramProfile" {
            RESTARTED_PROFILE
        } else if entry.started {
            RESTARTED_LINK
        } else {
            RESTARTED_UNSTARTED
        };
        drop(self.send(
            entry.chat_id,
            notice,
            SendOpts {
                keyboard: None,
                reply_to: Some(entry.message_id),
            },
        ));
    }

    /// Re-attaches the list message to the app's list; one that went on by itself before the restart gets a notice.
    /// A list the app no longer has is closed: its message says so, so no dead buttons are left.
    fn resume_list(&self, chat_id: Option<i64>) {
        let Some(followed) = self.state().list else {
            return;
        };
        if Some(followed.chat_id) != chat_id {
            self.state().list = None;
            return;
        }
        let Some(list) = self.app.list() else {
            self.list_closed(&followed);
            return;
        };
        let was_active = followed.active;
        if let Some(l) = self.state().list.as_mut() {
            l.active = is_active(Some(&list));
        }
        *lock(&self.list_last) = Some(list.clone());
        let keyboard = list_keyboard(&list);
        drop(self.edit(
            followed.chat_id,
            followed.message_id,
            list_text(&list, self.clock.now()),
            Some(keyboard.clone()),
            false,
        ));
        // the app stops a running list when it starts; it goes on only when the owner says so
        if self.after_app_start && was_active && list.state == ListState::Stopped {
            drop(self.send(
                followed.chat_id,
                list_restarted_text(&list),
                SendOpts {
                    keyboard: Some(keyboard),
                    reply_to: Some(followed.message_id),
                },
            ));
        }
    }

    /// Reports the error and waits as long as it needs; false when the loop must end.
    async fn recover(&self, err: &TelegramError) -> bool {
        use TelegramErrorKind::*;
        let error = Some(self.api.scrub(&err.message));
        match err.kind {
            // Telegram answers 404 for a malformed token
            Unauthorized | NotFound => {
                self.report(TelegramState::TokenRejected, BotReport { bot: None, error });
                false
            }
            Conflict => {
                self.report(TelegramState::Conflict, BotReport { bot: None, error });
                self.sleep(CONFLICT_RETRY_MS).await;
                true
            }
            RateLimited => {
                let seconds = err.retry_after.unwrap_or(DEFAULT_RETRY_AFTER_S);
                self.sleep(seconds.saturating_mul(1000)).await;
                true
            }
            NotModified | TooLarge | BadRequest | Server | Network => {
                self.report(TelegramState::Offline, BotReport { bot: None, error });
                let ms = {
                    let mut status = self.status();
                    let ms = status.backoff_ms;
                    status.backoff_ms = (ms * 2).min(BACKOFF_MAX_MS);
                    ms
                };
                self.sleep(ms).await;
                true
            }
        }
    }

    /// One update: the offset moves first, and is on disk before an update that gets handled.
    /// `highest`: the highest id of the batch that reads.
    async fn handle(
        &self,
        mut raw: Value,
        highest: Option<i64>,
        owner: &mut dyn OwnerHandler,
        link: &BotLink,
    ) {
        if self.is_stopped() {
            return;
        }
        // without its id an update can't be confirmed on its own (Telegram always sends one)
        let Some(id) = update_id(&raw) else {
            if let Some(highest) = highest {
                let mut state = self.state();
                state.offset = state.offset.max(highest.saturating_add(1));
            }
            self.save_state();
            return;
        };
        self.state().offset = id.saturating_add(1);
        self.save_state();
        raw["update_id"] = Value::from(id);
        let update: Update = match serde_json::from_value(raw) {
            Ok(update) => update,
            Err(err) => {
                // it lacks something the bot needs: ignored, and never fetched again
                self.log(&format!("update {id} failed: {err}"));
                return;
            }
        };
        if let Some(start) = pairing_start(&update)
            && let Some(pairing) = self.host.pairing()
            && start.code == pairing.code
            && self.clock.now() < pairing.expires_at
            && let Ok(chat) = u64::try_from(start.chat_id)
            && chat > 0
        {
            self.persist_now();
            self.host.paired(chat);
            // to the chat that paired, which isn't the bound one yet; nobody waits for it
            drop(self.outbox.send(
                start.chat_id,
                format!("{PAIRED}\n\n{HELP}"),
                SendOpts::default(),
            ));
            return;
        }
        if let Some(update) = owner_update(&update, self.host.chat_id()) {
            self.persist_now();
            let failed = match AssertUnwindSafe(owner.handle(update, link))
                .catch_unwind()
                .await
            {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(err.to_string()),
                Err(panic) => Some(panic_message(&*panic)),
            };
            if let Some(err) = failed {
                self.log(&format!("update {id} failed: {err}"));
            }
        }
    }
}

/// What the owner handling may do through the bot: send and edit in the bound chat (anything for another chat is
/// dropped), follow the jobs it starts, follow the list message, and see whether the bot has stopped.
#[derive(Clone)]
pub struct BotLink {
    inner: Arc<Inner>,
}

impl BotLink {
    /// Queues a message to the bound chat; its id once sent. Another chat gets nothing (None).
    pub fn send(&self, chat_id: i64, text: impl Into<String>, opts: SendOpts) -> Sending {
        self.inner.send(chat_id, text, opts)
    }

    /// Queues an edit of a message in the bound chat; one in another chat is dropped.
    pub fn edit(
        &self,
        chat_id: i64,
        message_id: i64,
        text: impl Into<String>,
        keyboard: Option<Keyboard>,
        is_final: bool,
    ) -> Editing {
        self.inner
            .edit(chat_id, message_id, text, keyboard, is_final)
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.is_stopped()
    }

    /// A token fired when the bot stops, for the owner handling's own calls (cancelling it cancels only them).
    pub fn cancel(&self) -> CancellationToken {
        self.inner.cancel.child_token()
    }

    /// The bot's clock, epoch ms.
    pub fn now(&self) -> i64 {
        self.inner.clock.now()
    }

    /// Logs a line, scrubbed of the token.
    pub fn log(&self, text: &str) {
        self.inner.log(text);
    }

    /// The text without the token.
    pub fn scrub(&self, text: &str) -> String {
        self.inner.api.scrub(text)
    }

    pub fn api(&self) -> &BotApi {
        &self.inner.api
    }

    pub fn app(&self) -> &dyn BotApp {
        self.inner.app.as_ref()
    }

    /// Follows a job the bot just started: its progress message (`message_id`, a prompt's, is taken over; else one is
    /// sent), then its final words and a summary reply.
    pub fn follow_job(&self, chat_id: i64, job: Job, label: String, message_id: Option<i64>) {
        self.inner
            .jobs
            .follow(&self.inner, chat_id, job, label, message_id, false);
    }

    /// The bot's jobs that haven't ended, newest first, with their labels.
    pub fn running_jobs(&self) -> Vec<(String, Job)> {
        self.inner.jobs.running()
    }

    /// The list message the bot follows from now on; `active`: the list goes on by itself.
    pub fn list_opened(&self, chat_id: i64, message_id: i64, active: bool) {
        self.inner.list_opened(chat_id, message_id, active);
    }
}
