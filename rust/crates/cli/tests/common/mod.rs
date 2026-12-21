//! A stand-in app for the command's tests (port of `apps/desktop/test/cli/fake-api.ts`): the real API routes (core's
//! bridge) on a free port, backed by scripted jobs, with `api.json` in a temporary user data folder; and a clock
//! that only moves when the command waits.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Notify;
use turbodl_cli::seams::Clock;
use turbodl_core::api::{ApiInfo, InstagramLoginResult, ParsedListRequest};
use turbodl_core::bridge::{ApiHandlers, BridgeHandlers, BridgeServer};
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::job_record::{JobListener, Unsubscribe};
use turbodl_core::jobs::model::{
    Job, JobEvent, JobEventBody, JobKind, JobProgress, JobRequest, JobState,
};
use turbodl_core::model::{BridgeConfig, DownloadRequest, DownloadResponse, MediaRequest};
use turbodl_core::telegram::types::{
    TelegramPairResult, TelegramPairing, TelegramState, TelegramStatus, TokenChangeError,
};

pub const TOKEN: &str = "secret-token-0123456789";
/// How long a test waits for the command before it fails instead of hanging.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// A job as the fake app holds it.
pub fn make_job(id: &str) -> Job {
    Job {
        id: id.into(),
        url: "https://example.com/a.zip".into(),
        kind: JobKind::File,
        state: JobState::Running,
        reason: None,
        error: None,
        limited: None,
        warnings: vec![],
        files: vec![],
        failed_items: 0,
        missed_items: None,
        progress: JobProgress::default(),
        created_at: 1,
        ended_at: None,
    }
}

/// What the fake app holds and was asked.
pub struct FakeState {
    pub port: u16,
    /// In the order they were made.
    pub jobs: Vec<Job>,
    pub requests: Vec<JobRequest>,
    pub cancelled: Vec<String>,
    pub instagram: InstagramLoginResult,
    pub logged_out: bool,
    /// What `GET /v1/lists/current` answers; a started list runs its first row.
    pub list: Option<ProfileListView>,
    /// The lists started, as the API parsed them.
    pub list_requests: Vec<ParsedListRequest>,
    /// Set: starting a list fails with it (UNFINISHED answers 409, anything else 400).
    pub list_refusal: Option<String>,
    pub list_stops: u32,
    pub list_reads: u32,
    /// The Telegram status the API answers.
    pub telegram: TelegramStatus,
    /// The Telegram calls made, in order: `["token", value]`, `["chat", id]`, `["enabled", flag]`, `["pair"]`.
    pub telegram_calls: Vec<serde_json::Value>,
    /// How many times the status was read.
    pub telegram_reads: u32,
    /// When the code the fake hands out stops being valid.
    pub pair_expires_at: i64,
    /// Set: every Telegram change is refused with it.
    pub telegram_refusal: Option<String>,
    /// What a profile read answers.
    pub profile: ProfileInfo,
    /// The profiles read, by the name the API handed over.
    pub profile_reads: Vec<String>,
    listeners: HashMap<String, Vec<(u64, JobListener)>>,
    subscriptions: HashMap<String, u32>,
    next_listener: u64,
}

impl FakeState {
    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    /// Keeps `job`, in place of the one with its id.
    pub fn set_job(&mut self, job: Job) {
        match self.jobs.iter_mut().find(|j| j.id == job.id) {
            Some(old) => *old = job,
            None => self.jobs.push(job),
        }
    }

    pub fn listeners(&self, id: &str) -> usize {
        self.listeners.get(id).map_or(0, Vec::len)
    }

    /// Changes the list as its runner would: `patch` over it.
    pub fn update_list(&mut self, patch: impl FnOnce(&mut ProfileListView)) {
        patch(self.list.as_mut().expect("no list"));
    }
}

struct Shared {
    state: Mutex<FakeState>,
    changed: Notify,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap()
    }

    fn notify(&self) {
        self.changed.notify_waiters();
    }

    /// Records a Telegram call; the refusal set, or `change` to the status.
    fn telegram_call(
        &self,
        call: serde_json::Value,
        change: impl FnOnce(&mut TelegramStatus),
    ) -> Result<(), String> {
        let refused = {
            let mut s = self.state();
            s.telegram_calls.push(call);
            match s.telegram_refusal.clone() {
                Some(refusal) => Some(refusal),
                None => {
                    change(&mut s.telegram);
                    None
                }
            }
        };
        self.notify();
        refused.map_or(Ok(()), Err)
    }

    /// Sends an event to the job's followers (outside the lock: a follower may call back).
    fn emit(&self, id: &str, body: JobEventBody) {
        let listeners: Vec<JobListener> = self
            .state()
            .listeners
            .get(id)
            .map(|l| l.iter().map(|(_, f)| f.clone()).collect())
            .unwrap_or_default();
        let event = JobEvent {
            body,
            job_id: id.into(),
        };
        for listener in listeners {
            listener(&event);
        }
    }
}

struct Handlers(Arc<Shared>);

#[async_trait]
impl ApiHandlers for Handlers {
    fn token(&self) -> String {
        TOKEN.into()
    }
    async fn info(&self) -> ApiInfo {
        ApiInfo {
            app: "turbodl".into(),
            version: "1.2.3".into(),
            api: 1,
            instagram: self.0.state().instagram.clone(),
            features: vec!["posts".into()],
        }
    }
    fn create_job(&self, request: JobRequest) -> Job {
        let job = {
            let mut s = self.0.state();
            let job = Job {
                url: request.url.clone(),
                state: JobState::Queued,
                ..make_job(&format!("job{}", s.jobs.len() + 1))
            };
            s.jobs.push(job.clone());
            s.requests.push(request);
            job
        };
        self.0.notify();
        job
    }
    fn jobs(&self) -> Vec<Job> {
        self.0.state().jobs.iter().rev().cloned().collect()
    }
    fn job(&self, id: &str) -> Option<Job> {
        self.0.state().job(id).cloned()
    }
    fn cancel_job(&self, id: &str) -> Option<Job> {
        let job = {
            let mut s = self.0.state();
            let job = s.job(id).cloned();
            if job.is_some() {
                s.cancelled.push(id.into());
            }
            job
        };
        self.0.notify();
        job
    }
    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)> {
        let (job, key) = {
            let mut s = self.0.state();
            let job = s.job(id)?.clone();
            let key = s.next_listener;
            s.next_listener += 1;
            s.listeners
                .entry(id.into())
                .or_default()
                .push((key, listener));
            *s.subscriptions.entry(id.into()).or_default() += 1;
            (job, key)
        };
        self.0.notify();
        let shared = self.0.clone();
        let id = id.to_string();
        let unsubscribe = Unsubscribe::new(move || {
            if let Some(list) = shared.state().listeners.get_mut(&id) {
                list.retain(|(k, _)| *k != key);
            }
            shared.notify();
        });
        Some((job, unsubscribe))
    }
    async fn instagram_login(&self) -> Result<InstagramLoginResult, String> {
        Ok(self.0.state().instagram.clone())
    }
    async fn instagram_profile(&self, username: String) -> ProfileInfo {
        let mut s = self.0.state();
        s.profile_reads.push(username);
        s.profile.clone()
    }
    async fn instagram_logout(&self) -> Result<(), String> {
        let mut s = self.0.state();
        s.logged_out = true;
        s.instagram = InstagramLoginResult {
            signed_in: false,
            username: None,
        };
        Ok(())
    }
    fn list(&self) -> Option<ProfileListView> {
        let list = {
            let mut s = self.0.state();
            s.list_reads += 1;
            s.list.clone()
        };
        self.0.notify();
        list
    }
    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String> {
        let refused = {
            let mut s = self.0.state();
            s.list_requests.push(request.clone());
            match s.list_refusal.clone() {
                Some(refusal) => Some(refusal),
                None => {
                    s.list = Some(ProfileListView {
                        name: request.name.clone(),
                        rows: request
                            .usernames
                            .iter()
                            .enumerate()
                            .map(|(i, username)| ProfileListRow {
                                username: username.clone(),
                                state: if i == 0 {
                                    ListRowState::Running
                                } else {
                                    ListRowState::Waiting
                                },
                                note: None,
                                files: None,
                                fetched: None,
                            })
                            .collect(),
                        index: 0,
                        state: ListState::Running,
                        next_at: None,
                        message: None,
                        options: request.options,
                        wait: request.wait,
                        progress: None,
                    });
                    None
                }
            }
        };
        self.0.notify();
        refused.map_or(Ok(()), Err)
    }
    async fn stop_list(&self) {
        {
            let mut s = self.0.state();
            s.list_stops += 1;
            if let Some(list) = &mut s.list
                && matches!(
                    list.state,
                    ListState::Running | ListState::Waiting | ListState::SlowedDown
                )
            {
                list.state = ListState::Stopped;
                for row in &mut list.rows {
                    if row.state == ListRowState::Running {
                        row.state = ListRowState::Waiting;
                    }
                }
            }
        }
        self.0.notify();
    }
    async fn continue_list(&self) -> Result<(), String> {
        Err("not in the fake".into())
    }
    async fn close_list(&self) -> Result<(), String> {
        Err("not in the fake".into())
    }
    fn telegram_status(&self) -> TelegramStatus {
        let status = {
            let mut s = self.0.state();
            s.telegram_reads += 1;
            s.telegram.clone()
        };
        self.0.notify();
        status
    }
    async fn telegram_set_token(&self, token: Option<String>) -> Result<(), TokenChangeError> {
        self.0
            .telegram_call(json!(["token", token]), |t| {
                t.token_set = token.is_some();
                t.state = if token.is_some() {
                    TelegramState::Connecting
                } else {
                    TelegramState::NoToken
                };
            })
            .map_err(TokenChangeError::Refused)
    }
    async fn telegram_set_chat(&self, chat_id: Option<i64>) -> Result<(), String> {
        self.0.telegram_call(json!(["chat", chat_id]), |t| {
            t.chat_id = chat_id.map(|id| id as u64);
        })
    }
    async fn telegram_set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.0
            .telegram_call(json!(["enabled", enabled]), |t| t.enabled = enabled)
    }
    async fn telegram_pair(&self) -> TelegramPairResult {
        let expires_at = self.0.state().pair_expires_at;
        let pairing = TelegramPairing {
            code: "123456".into(),
            expires_at,
        };
        let paired = self.0.telegram_call(json!(["pair"]), |t| {
            t.pairing = Some(pairing.clone());
        });
        match paired {
            Err(error) => TelegramPairResult::Refused { error },
            Ok(()) => TelegramPairResult::Paired {
                bot: self.0.state().telegram.bot.clone(),
                pairing,
            },
        }
    }
}

#[async_trait]
impl BridgeHandlers for Handlers {
    fn version(&self) -> String {
        "1.2.3".into()
    }
    fn allowed_origin(&self) -> String {
        EXTENSION_ORIGIN.into()
    }
    fn config(&self) -> BridgeConfig {
        BridgeConfig {
            capture_enabled: true,
            capture_extensions: Vec::new(),
            min_capture_size: 0,
        }
    }
    async fn on_download(&self, _req: DownloadRequest) -> DownloadResponse {
        DownloadResponse::accepted()
    }
    async fn on_media(&self, _req: MediaRequest) -> Result<(), String> {
        Ok(())
    }
    fn api(&self) -> Option<Arc<dyn ApiHandlers>> {
        Some(Arc::new(Handlers(self.0.clone())))
    }
}

/// The fake app.
pub struct FakeApi {
    /// The temporary user data folder holding api.json.
    pub dir: TempDir,
    shared: Arc<Shared>,
    servers: tokio::sync::Mutex<Vec<BridgeServer>>,
    /// A port that drops every connection at once: where api.json points once the app quit.
    dead_port: u16,
}

/// A port that takes connections and drops them at once, answering nothing. A closed port would do as well, but
/// Windows takes about 2 s to refuse a connection to one, and the command pings 20 times while it looks for an app
/// that quit. A task of the test's runtime: it ends with the test.
async fn dead_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            drop(connection);
        }
    });
    port
}

impl FakeApi {
    pub async fn start() -> Arc<FakeApi> {
        let shared = Arc::new(Shared {
            state: Mutex::new(FakeState {
                port: 0,
                jobs: vec![],
                requests: vec![],
                cancelled: vec![],
                instagram: InstagramLoginResult {
                    signed_in: false,
                    username: None,
                },
                logged_out: false,
                list: None,
                list_requests: vec![],
                list_refusal: None,
                list_stops: 0,
                list_reads: 0,
                telegram: TelegramStatus {
                    state: TelegramState::Ok,
                    token_set: true,
                    bot: Some("turbo_bot".into()),
                    chat_id: None,
                    enabled: true,
                    pairing: None,
                    paired_at: None,
                    error: None,
                },
                telegram_calls: vec![],
                telegram_reads: 0,
                pair_expires_at: 600_000,
                telegram_refusal: None,
                profile: ProfileInfo::RateLimited,
                profile_reads: Vec::new(),
                listeners: HashMap::new(),
                subscriptions: HashMap::new(),
                next_listener: 0,
            }),
            changed: Notify::new(),
        });
        let fake = FakeApi {
            dir: tempfile::tempdir().unwrap(),
            shared,
            servers: tokio::sync::Mutex::new(vec![]),
            dead_port: dead_port().await,
        };
        fake.restart().await;
        Arc::new(fake)
    }

    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.shared.state()
    }

    pub fn port(&self) -> u16 {
        self.state().port
    }

    /// Resolves once `cond` holds; checked now and after every API call. Fails the test after [`PATIENCE`].
    pub async fn until(&self, cond: impl Fn(&FakeState) -> bool) {
        let wait = async {
            loop {
                let changed = self.shared.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if cond(&self.state()) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(PATIENCE, wait)
            .await
            .expect("the fake app never got there");
    }

    /// Resolves once the job's events were subscribed to `count` times in all.
    pub async fn subscribed(&self, id: &str, count: u32) {
        self.until(|s| s.subscriptions.get(id).copied().unwrap_or(0) >= count)
            .await;
    }

    pub fn listeners(&self, id: &str) -> usize {
        self.state().listeners(id)
    }

    /// Sends an event to the job's followers and updates the job.
    pub fn push(&self, id: &str, body: JobEventBody) {
        {
            let mut s = self.state();
            let job = s
                .jobs
                .iter_mut()
                .find(|j| j.id == id)
                .unwrap_or_else(|| panic!("no job {id}"));
            match &body {
                JobEventBody::File { path, .. } => job.files.push(path.clone()),
                JobEventBody::State { state } => job.state = *state,
                JobEventBody::Progress { progress } => job.progress = progress.clone(),
                JobEventBody::Warning { message } => job.warnings.push(message.clone()),
                _ => {}
            }
        }
        self.shared.emit(id, body);
    }

    /// Ends the job with `patch` (at least its state) and sends `end`.
    pub fn end(&self, id: &str, patch: impl FnOnce(&mut Job)) {
        let job = {
            let mut s = self.state();
            let job = s
                .jobs
                .iter_mut()
                .find(|j| j.id == id)
                .unwrap_or_else(|| panic!("no job {id}"));
            patch(job);
            job.ended_at = Some(2);
            job.clone()
        };
        self.shared
            .emit(id, JobEventBody::End { job: Box::new(job) });
    }

    /// Closes the server, cutting every stream, as a quitting app does; api.json then names a port nothing answers
    /// on (see [`dead_port`]).
    pub async fn stop(&self) {
        let mut servers = self.servers.lock().await;
        if let Some(server) = servers.last_mut() {
            server.close().await;
        }
        self.write_api_file(self.dead_port);
    }

    fn write_api_file(&self, port: u16) {
        let file = json!({
            "api": 1,
            "version": "1.2.3",
            "port": port,
            "token": TOKEN,
            "launch": {"file": "turbodl-test-never-started", "args": ["--hidden"]},
        });
        std::fs::write(self.dir.path().join("api.json"), file.to_string()).unwrap();
    }

    /// Serves the same jobs on a new port and rewrites api.json, as a port change in Settings does.
    pub async fn restart(&self) {
        let handlers: Arc<dyn BridgeHandlers> = Arc::new(Handlers(self.shared.clone()));
        let server = BridgeServer::listen(handlers, 0).await.unwrap();
        let port = server.port();
        self.servers.lock().await.push(server);
        self.write_api_file(port);
        self.state().port = port;
    }
}

/// What a fake clock runs on each wait.
pub type OnSleep = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// A clock that only moves when the command waits; every wait is noted, runs `on_sleep`, then lets the rest of the
/// test run once.
pub struct FakeClock {
    t: AtomicU64,
    pub sleeps: Mutex<Vec<u64>>,
    on_sleep: Option<OnSleep>,
}

impl FakeClock {
    pub fn new(on_sleep: Option<OnSleep>) -> Arc<Self> {
        Arc::new(Self {
            t: AtomicU64::new(0),
            sleeps: Mutex::new(vec![]),
            on_sleep,
        })
    }

    pub fn sleeps(&self) -> Vec<u64> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> u64 {
        self.t.load(Ordering::SeqCst)
    }

    fn epoch_ms(&self) -> i64 {
        self.now() as i64
    }

    fn sleep(&self, ms: u64) -> BoxFuture<'static, ()> {
        self.t.fetch_add(ms, Ordering::SeqCst);
        self.sleeps.lock().unwrap().push(ms);
        let hook = self.on_sleep.clone();
        async move {
            if let Some(hook) = hook {
                hook().await;
            }
            tokio::task::yield_now().await;
        }
        .boxed()
    }
}

/// An `on_sleep` that runs the next step on each wait (one poll of a list each), then nothing.
pub fn steps(steps: Vec<Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>>) -> OnSleep {
    let steps = Arc::new(Mutex::new(VecDeque::from(steps)));
    Arc::new(move || {
        let next = steps.lock().unwrap().pop_front();
        match next {
            Some(step) => step(),
            None => async {}.boxed(),
        }
    })
}

/// An `on_sleep` that changes the fake app's state on every wait.
pub fn each_sleep(
    fake: &Arc<FakeApi>,
    change: impl Fn(&mut FakeState) + Send + Sync + 'static,
) -> OnSleep {
    let fake = fake.clone();
    let change = Arc::new(change);
    Arc::new(move || {
        change(&mut fake.state());
        async {}.boxed()
    })
}

/// A step that changes the fake app's list.
pub fn list_step(
    fake: &Arc<FakeApi>,
    patch: impl FnOnce(&mut ProfileListView) + Send + 'static,
) -> Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send> {
    let fake = fake.clone();
    Box::new(move || {
        fake.state().update_list(patch);
        async {}.boxed()
    })
}
