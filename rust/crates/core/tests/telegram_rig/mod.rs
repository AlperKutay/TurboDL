//! The bot's owner handling and recovery against the fake Telegram (TS `test/telegram/bot-owner.test.ts`,
//! `bot-recovery.test.ts` and `test/fixtures/fake-bot-app.ts`): a [`BotApp`] over the app's real job registry, where a
//! test drives each job through its record (start, progress, file, end), and a clock that jumps 10 s at every read,
//! so the outbox's 1 s gap and 5 s edit hold never hold a test up.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use turbodl_core::api::{ApiInfo, InstagramLoginResult, ParsedListRequest};
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::profile_list::{
    DEFAULT_LIST_WAIT, ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::job_record::{JobListener, JobOutcome, JobRecord, Unsubscribe};
use turbodl_core::jobs::model::{Job, JobReason, JobRequest};
use turbodl_core::jobs::profile_lists::UNFINISHED;
use turbodl_core::jobs::registry::{Jobs, JobsOptions};
use turbodl_core::store::JsonStore;
use turbodl_core::telegram::bot::{
    BotApp, BotClock, BotDefaults, BotHost, BotOptions, BotReport, SystemClock, TelegramBot,
};
use turbodl_core::telegram::bot_api::BotApi;
use turbodl_core::telegram::state::BotStateFile;
use turbodl_core::telegram::types::{TelegramPairing, TelegramState};
use turbodl_testkit::fake_telegram::{FAKE_TOKEN, FakeCall, FakeTelegram, SentMessage};

pub const OWNER: i64 = 7;
pub const WAIT: Duration = Duration::from_secs(5);

/// What a test sets and reads of the app the bot talks to.
pub struct FakeApp {
    pub jobs: Jobs,
    records: Arc<Mutex<HashMap<String, JobRecord>>>,
    pub created: Mutex<Vec<JobRequest>>,
    pub cancelled: Mutex<Vec<String>>,
    pub started: Mutex<Vec<ParsedListRequest>>,
    pub list_calls: Mutex<Vec<&'static str>>,
    pub list: Mutex<Option<ProfileListView>>,
    pub instagram: Mutex<InstagramLoginResult>,
    pub save: Mutex<ProfileSaveOptions>,
    pub wait: Mutex<ListWait>,
    pub continue_result: Mutex<Result<(), String>>,
    pub close_result: Mutex<Result<(), String>>,
    /// `start_list` refuses with this, when set.
    pub start_refusal: Mutex<Option<String>>,
    /// Jobs end before `create_job` returns, as one that has nothing to do.
    end_at_once: Arc<AtomicBool>,
    /// `create_job` refuses a link holding the first text with the second.
    pub refuse: Mutex<Option<(String, String)>>,
    /// Jobs the app no longer has: `job` and `follow` don't find them.
    pub gone: Mutex<HashSet<String>>,
    /// Called inside `start_list`, after the list started (the app tells the bot of every change).
    pub on_start_list: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// `continue_list` panics with this.
    pub continue_panics: Mutex<Option<&'static str>>,
}

impl FakeApp {
    pub fn new() -> Arc<Self> {
        let records: Arc<Mutex<HashMap<String, JobRecord>>> = Arc::default();
        let end_at_once = Arc::new(AtomicBool::new(false));
        let ids = Arc::new(AtomicU64::new(0));
        let job_clock = Arc::new(AtomicI64::new(0));
        let run = {
            let records = records.clone();
            let end_at_once = end_at_once.clone();
            Arc::new(move |record: JobRecord| -> BoxFuture<'static, ()> {
                records
                    .lock()
                    .unwrap()
                    .insert(record.id().to_string(), record.clone());
                let at_once = end_at_once.load(Ordering::SeqCst);
                Box::pin(async move {
                    if at_once {
                        record.file(Path::new("C:/dl/at-once.zip"), None);
                        record.end(JobOutcome::done());
                    }
                    // a cancel ends the job, as the app's runners do
                    tokio::select! {
                        _ = record.cancel_token().cancelled() => record.end(JobOutcome::Cancelled {
                            reason: Some(JobReason::Stopped),
                            error: None,
                        }),
                        _ = record.ended() => {}
                    }
                })
            })
        };
        let mut options = JobsOptions::new(run);
        options.new_id = Some(Arc::new(move || {
            format!("job{}", ids.fetch_add(1, Ordering::SeqCst) + 1)
        }));
        // a second a read: every progress report goes out
        options.now = Some(Arc::new(move || {
            job_clock.fetch_add(1000, Ordering::SeqCst) + 1000
        }));
        Arc::new(Self {
            jobs: Jobs::new(options),
            records,
            created: Mutex::default(),
            cancelled: Mutex::default(),
            started: Mutex::default(),
            list_calls: Mutex::default(),
            list: Mutex::default(),
            instagram: Mutex::new(InstagramLoginResult {
                signed_in: false,
                username: None,
            }),
            save: Mutex::new(DEFAULT_SAVE_OPTIONS),
            wait: Mutex::new(DEFAULT_LIST_WAIT),
            continue_result: Mutex::new(Ok(())),
            close_result: Mutex::new(Ok(())),
            start_refusal: Mutex::default(),
            end_at_once,
            refuse: Mutex::default(),
            gone: Mutex::default(),
            on_start_list: Mutex::default(),
            continue_panics: Mutex::default(),
        })
    }

    pub fn record(&self, id: &str) -> JobRecord {
        self.records
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_else(|| panic!("no job {id}"))
    }

    pub fn end_at_once(&self) {
        self.end_at_once.store(true, Ordering::SeqCst);
    }

    pub fn set_list(&self, list: Option<ProfileListView>) {
        *self.list.lock().unwrap() = list;
    }

    pub fn list_now(&self) -> Option<ProfileListView> {
        self.list.lock().unwrap().clone()
    }

    pub fn signed_in_as(&self, username: &str) {
        *self.instagram.lock().unwrap() = InstagramLoginResult {
            signed_in: true,
            username: Some(username.to_string()),
        };
    }

    pub fn created(&self) -> Vec<JobRequest> {
        self.created.lock().unwrap().clone()
    }

    pub fn cancelled(&self) -> Vec<String> {
        self.cancelled.lock().unwrap().clone()
    }

    pub fn started(&self) -> Vec<ParsedListRequest> {
        self.started.lock().unwrap().clone()
    }

    pub fn list_calls(&self) -> Vec<&'static str> {
        self.list_calls.lock().unwrap().clone()
    }

    fn is_gone(&self, id: &str) -> bool {
        self.gone.lock().unwrap().contains(id)
    }
}

#[async_trait]
impl BotApp for FakeApp {
    async fn info(&self) -> ApiInfo {
        ApiInfo {
            app: "TurboDL".into(),
            version: "0.10.0".into(),
            api: 1,
            instagram: self.instagram.lock().unwrap().clone(),
            features: Vec::new(),
        }
    }

    fn create_job(&self, request: JobRequest) -> Result<Job, String> {
        if let Some((part, error)) = self.refuse.lock().unwrap().clone()
            && request.url.contains(&part)
        {
            return Err(error);
        }
        self.created.lock().unwrap().push(request.clone());
        Ok(self.jobs.create(request))
    }

    fn job(&self, id: &str) -> Option<Job> {
        if self.is_gone(id) {
            return None;
        }
        self.jobs.get(id)
    }

    fn cancel_job(&self, id: &str) -> Option<Job> {
        self.cancelled.lock().unwrap().push(id.to_string());
        self.jobs.cancel(id)
    }

    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)> {
        if self.is_gone(id) {
            return None;
        }
        let record = self.jobs.record(id)?;
        Some(record.follow(move |event| listener(event)))
    }

    fn list(&self) -> Option<ProfileListView> {
        self.list_now()
    }

    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String> {
        self.started.lock().unwrap().push(request.clone());
        if let Some(refusal) = self.start_refusal.lock().unwrap().clone() {
            return Err(refusal);
        }
        {
            let mut list = self.list.lock().unwrap();
            if list
                .as_ref()
                .is_some_and(|l| l.state != ListState::Finished)
            {
                return Err(UNFINISHED.to_string());
            }
            *list = Some(list_view(
                ListState::Running,
                &request.usernames,
                &request.name,
            ));
        }
        if let Some(told) = self.on_start_list.lock().unwrap().as_ref() {
            told();
        }
        Ok(())
    }

    async fn stop_list(&self) {
        self.list_calls.lock().unwrap().push("stop");
        if let Some(list) = self.list.lock().unwrap().as_mut() {
            list.state = ListState::Stopped;
        }
    }

    async fn continue_list(&self) -> Result<(), String> {
        self.list_calls.lock().unwrap().push("continue");
        let panics = *self.continue_panics.lock().unwrap();
        if let Some(text) = panics {
            panic!("{text}");
        }
        self.continue_result.lock().unwrap().clone()
    }

    async fn close_list(&self) -> Result<(), String> {
        self.list_calls.lock().unwrap().push("close");
        self.close_result.lock().unwrap().clone()
    }

    fn defaults(&self) -> BotDefaults {
        BotDefaults {
            save: *self.save.lock().unwrap(),
            wait: *self.wait.lock().unwrap(),
        }
    }
}

/// A list in this state, its rows all waiting.
pub fn list_view<S: AsRef<str>>(state: ListState, usernames: &[S], name: &str) -> ProfileListView {
    ProfileListView {
        name: name.to_string(),
        rows: usernames
            .iter()
            .map(|u| ProfileListRow {
                username: u.as_ref().to_string(),
                state: ListRowState::Waiting,
                note: None,
                files: None,
                fetched: None,
            })
            .collect(),
        index: 0,
        state,
        next_at: None,
        message: None,
        options: DEFAULT_SAVE_OPTIONS,
        wait: DEFAULT_LIST_WAIT,
        progress: None,
    }
}

/// `list_view(state)` with the TS defaults: `nasa`, `vercel`, named `old`.
pub fn a_list(state: ListState) -> ProfileListView {
    list_view(state, &["nasa", "vercel"], "old")
}

/// The service's side: the chat the bot is bound to, and its log.
#[derive(Default)]
pub struct Host {
    pub chat_id: Mutex<Option<u64>>,
    pub logs: Mutex<Vec<String>>,
}

impl Host {
    pub fn bind(&self, chat_id: Option<u64>) {
        *self.chat_id.lock().unwrap() = chat_id;
    }

    pub fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }
}

impl BotHost for Host {
    fn chat_id(&self) -> Option<u64> {
        *self.chat_id.lock().unwrap()
    }

    fn pairing(&self) -> Option<TelegramPairing> {
        None
    }

    fn paired(&self, _chat_id: u64) {}

    fn status(&self, _state: TelegramState, _report: BotReport) {}

    fn log(&self, text: &str) {
        self.logs.lock().unwrap().push(text.to_string());
    }
}

/// 10 s further at every read; the loop's waits are 10 ms, or held until released (or the bot stops).
pub struct JumpClock {
    now: AtomicI64,
    held: Mutex<Option<CancellationToken>>,
}

impl JumpClock {
    fn new() -> Self {
        Self {
            now: AtomicI64::new(SystemClock.now()),
            held: Mutex::default(),
        }
    }

    /// From now on the loop's waits hold until [`Self::release`].
    pub fn hold(&self) {
        *self.held.lock().unwrap() = Some(CancellationToken::new());
    }

    pub fn release(&self) {
        if let Some(held) = self.held.lock().unwrap().take() {
            held.cancel();
        }
    }
}

impl BotClock for JumpClock {
    fn now(&self) -> i64 {
        self.now.fetch_add(10_000, Ordering::SeqCst) + 10_000
    }

    fn wait(&self, _ms: u64, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        let held = self.held.lock().unwrap().clone();
        Box::pin(async move {
            match held {
                Some(held) => tokio::select! {
                    _ = held.cancelled() => {}
                    _ = cancel.cancelled() => {}
                },
                None => tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                    _ = cancel.cancelled() => {}
                },
            }
        })
    }
}

pub struct Rig {
    pub fake: FakeTelegram,
    pub dir: tempfile::TempDir,
    pub store: Mutex<Arc<JsonStore<BotStateFile>>>,
    pub host: Arc<Host>,
    pub clock: Arc<JumpClock>,
    bots: Mutex<Vec<Arc<TelegramBot>>>,
}

impl Rig {
    pub async fn new() -> Self {
        let fake = FakeTelegram::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(JsonStore::new(
            dir.path().join("telegram-state.json"),
            Duration::ZERO,
        ));
        let host = Arc::new(Host::default());
        host.bind(Some(OWNER as u64));
        Self {
            fake,
            dir,
            store: Mutex::new(store),
            host,
            clock: Arc::new(JumpClock::new()),
            bots: Mutex::default(),
        }
    }

    /// From now on bots keep the state with a debounce that never fires in a test: only an explicit flush writes it.
    pub fn slow_store(&self) {
        *self.store.lock().unwrap() = Arc::new(JsonStore::new(
            self.dir.path().join("telegram-state.json"),
            Duration::from_secs(60),
        ));
    }

    pub fn store(&self) -> Arc<JsonStore<BotStateFile>> {
        self.store.lock().unwrap().clone()
    }

    /// A bot on the fake, not started; its first start inside this app run.
    pub fn bot(&self, app: &Arc<FakeApp>) -> Arc<TelegramBot> {
        self.bot_after(app, false)
    }

    /// A bot on the fake, not started; `after_app_start`: the bot's first start since the app started.
    pub fn bot_after(&self, app: &Arc<FakeApp>, after_app_start: bool) -> Arc<TelegramBot> {
        let bot = Arc::new(TelegramBot::new(BotOptions {
            api: Arc::new(
                BotApi::new(FAKE_TOKEN, self.fake.url())
                    .with_timeouts(Duration::from_secs(2), Duration::from_secs(1)),
            ),
            app: app.clone(),
            host: self.host.clone(),
            owner: None,
            store: self.store(),
            after_app_start,
            clock: self.clock.clone(),
        }));
        self.bots.lock().unwrap().push(bot.clone());
        bot
    }

    /// Starts a bot and waits for its next poll: whatever it recovered is queued by then.
    pub async fn start(&self, app: &Arc<FakeApp>) -> Arc<TelegramBot> {
        self.start_after(app, false).await
    }

    /// As [`Self::start`], for a bot that may be the first since the app started.
    pub async fn start_after(&self, app: &Arc<FakeApp>, after_app_start: bool) -> Arc<TelegramBot> {
        let before = self.polls();
        let bot = self.bot_after(app, after_app_start);
        bot.start();
        self.until(|f| polls(&f.calls()) > before).await;
        bot
    }

    pub fn polls(&self) -> usize {
        polls(&self.fake.calls())
    }

    pub async fn until(&self, pred: impl Fn(&FakeTelegram) -> bool) {
        self.fake.wait_for(pred, WAIT).await;
    }

    pub async fn until_long(&self, pred: impl Fn(&FakeTelegram) -> bool) {
        self.fake.wait_for(pred, Duration::from_secs(15)).await;
    }

    /// Until the state file holds this.
    pub async fn until_state(&self, pred: impl Fn(&Value) -> bool) {
        let file = self.dir.path().join("telegram-state.json");
        self.fake.wait_for(|_| pred(&state_at(&file)), WAIT).await;
    }

    /// The bot's messages to the owner, as they read now.
    pub fn sent(&self) -> Vec<SentMessage> {
        self.fake.sent(Some(OWNER))
    }

    /// The answers to button presses.
    pub fn answers(&self) -> Vec<FakeCall> {
        calls_of(&self.fake, "answerCallbackQuery")
    }

    pub fn calls(&self, method: &str) -> usize {
        calls_of(&self.fake, method).len()
    }

    /// Presses a button and waits for the bot's answer to it; the answer's toast, if any.
    pub async fn press(&self, message_id: i64, data: &str) -> Option<String> {
        let before = self.answers().len();
        self.fake.press(OWNER, message_id, data);
        self.until(|f| calls_of(f, "answerCallbackQuery").len() > before)
            .await;
        self.answers()[before].body["text"]
            .as_str()
            .map(str::to_string)
    }

    /// The state file as JSON (the empty state when there is none).
    pub fn state(&self) -> Value {
        state_at(&self.dir.path().join("telegram-state.json"))
    }

    /// `state.jobs` as JSON.
    pub fn open_jobs(&self) -> Vec<Value> {
        self.state()["jobs"].as_array().cloned().unwrap_or_default()
    }

    pub async fn finish(self) {
        let bots = std::mem::take(&mut *self.bots.lock().unwrap());
        for bot in bots {
            bot.stop().await;
        }
        self.fake.close().await;
    }
}

fn state_at(file: &Path) -> Value {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"botId": null, "offset": 0, "jobs": [], "list": null}))
}

pub fn polls(calls: &[FakeCall]) -> usize {
    calls.iter().filter(|c| c.method == "getUpdates").count()
}

pub fn calls_of(fake: &FakeTelegram, method: &str) -> Vec<FakeCall> {
    fake.calls()
        .into_iter()
        .filter(|c| c.method == method)
        .collect()
}

/// The buttons of a message, by row, as (text, data).
pub fn buttons(message: &SentMessage) -> Vec<Vec<(String, String)>> {
    message
        .keyboard
        .as_ref()
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    row.as_array()
                        .unwrap()
                        .iter()
                        .map(|b| {
                            (
                                b["text"].as_str().unwrap().to_string(),
                                b["callback_data"].as_str().unwrap().to_string(),
                            )
                        })
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The options ticked on a prompt.
pub fn ticked(message: &SentMessage) -> Vec<String> {
    buttons(message)
        .into_iter()
        .flatten()
        .filter_map(|(text, _)| text.strip_prefix("✓ ").map(str::to_string))
        .collect()
}

/// A button's data, by its label (ticked or not).
pub fn button(message: &SentMessage, label: &str) -> String {
    buttons(message)
        .into_iter()
        .flatten()
        .find(|(text, _)| text.strip_prefix("✓ ").unwrap_or(text) == label)
        .unwrap_or_else(|| panic!("no {label} button in {:?}", message.keyboard))
        .1
}

/// A keyboard as the fake keeps it.
pub fn keyboard(rows: &[&[(&str, &str)]]) -> Option<Value> {
    Some(Value::Array(
        rows.iter()
            .map(|row| {
                Value::Array(
                    row.iter()
                        .map(|(text, data)| json!({"text": text, "callback_data": data}))
                        .collect(),
                )
            })
            .collect(),
    ))
}

/// The edits asked of one message, from the `from`th call on.
pub fn edits_of(fake: &FakeTelegram, message_id: i64, from: usize) -> Vec<Value> {
    fake.calls()[from..]
        .iter()
        .filter(|c| c.method == "editMessageText" && c.body["message_id"] == json!(message_id))
        .map(|c| c.body.clone())
        .collect()
}

pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}
