//! The jobs API on the bridge (port of `apps/desktop/test/api-routes.test.ts`, the HTTP half; the request parsers'
//! own cases are in `api.rs`). The fake app keeps real job records, so a stream's followers are the records' own and
//! `followed()` can be watched.
//!
//! Adapted from the TS: "streams a job's events" drives a real record, whose end tells `state` before `end`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use turbodl_core::api::{ApiInfo, InstagramLoginResult, ParsedListRequest, api_features};
use turbodl_core::bridge::{ApiHandlers, BridgeHandlers, BridgeServer};
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::instagram::options::{JobOptions, ProfileSaveOptions};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};
use turbodl_core::jobs::job_record::{JobListener, JobOutcome, JobRecord, Unsubscribe};
use turbodl_core::jobs::model::{Job, JobKind, JobProgress, JobReason, JobRequest, JobState};
use turbodl_core::jobs::profile_lists::{STOP_FIRST, UNFINISHED};
use turbodl_core::model::{BridgeConfig, DownloadRequest, DownloadResponse, MediaRequest};
use turbodl_core::telegram::types::{
    TelegramPairResult, TelegramPairing, TelegramState, TelegramStatus, TokenChangeError,
};

const TOKEN: &str = "secret-token-0123456789";
const WEBSITE: &str = "https://site.example";
#[cfg(windows)]
const DIR: &str = "C:\\Downloads";
#[cfg(not(windows))]
const DIR: &str = "/downloads";
const WAIT_TEXT: &str = "Waits are whole minutes from 0 to 1440, the most at least the least.";

fn info() -> ApiInfo {
    ApiInfo {
        app: "turbodl".into(),
        version: "1.2.3".into(),
        api: 1,
        instagram: InstagramLoginResult {
            signed_in: false,
            username: None,
        },
        features: api_features(false),
    }
}

fn record(id: &str) -> JobRecord {
    JobRecord::new(
        id,
        JobRequest::url("https://example.com/a.zip"),
        JobKind::File,
        Arc::new(|| 1),
    )
}

/// The TS fake: jobs kept as records, the list as a view, and what the routes handed over.
#[derive(Default)]
struct Fake {
    jobs: Mutex<Vec<JobRecord>>,
    requests: Mutex<Vec<JobRequest>>,
    list: Mutex<Option<ProfileListView>>,
    list_requests: Mutex<Vec<ParsedListRequest>>,
    start_refusal: Mutex<Option<String>>,
    login_error: Mutex<Option<String>>,
    info_panics: AtomicBool,
    /// None: off, no token, no chat.
    telegram: Mutex<Option<TelegramStatus>>,
    telegram_calls: Mutex<Vec<Value>>,
    telegram_refusal: Mutex<Option<String>>,
    /// Set: a token change fails (TS: its promise rejects) with it.
    token_failure: Mutex<Option<String>>,
    /// The profiles read, by the name the route handed over.
    profile_reads: Mutex<Vec<String>>,
    /// Set: what a profile read answers; else the profile, public.
    profile_answer: Mutex<Option<ProfileInfo>>,
}

impl Fake {
    fn record(&self, id: &str) -> Option<JobRecord> {
        let jobs = self.jobs.lock().unwrap();
        jobs.iter().find(|r| r.id() == id).cloned()
    }

    /// A running (or `state`) job kept as `id`.
    fn add(&self, id: &str, state: JobState) -> JobRecord {
        let r = record(id);
        match state {
            JobState::Queued => {}
            JobState::Running => r.start(),
            JobState::Done => r.end(JobOutcome::done()),
            JobState::Failed => r.end(JobOutcome::failed(JobReason::Error, "broke")),
            JobState::Cancelled => r.end(JobOutcome::cancelled()),
        }
        self.jobs.lock().unwrap().push(r.clone());
        r
    }

    fn telegram(&self) -> TelegramStatus {
        self.telegram
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(TelegramStatus {
                state: TelegramState::Off,
                token_set: false,
                bot: None,
                chat_id: None,
                enabled: false,
                pairing: None,
                paired_at: None,
                error: None,
            })
    }

    /// Records the call; the refusal set, or `change` to the status.
    fn telegram_call(
        &self,
        call: Value,
        change: impl FnOnce(&mut TelegramStatus),
    ) -> Result<(), String> {
        self.telegram_calls.lock().unwrap().push(call);
        if let Some(refusal) = self.telegram_refusal.lock().unwrap().clone() {
            return Err(refusal);
        }
        let mut status = self.telegram();
        change(&mut status);
        *self.telegram.lock().unwrap() = Some(status);
        Ok(())
    }

    fn telegram_calls(&self) -> Vec<Value> {
        self.telegram_calls.lock().unwrap().clone()
    }

    /// TS `liveListeners()`.
    fn live_listeners(&self) -> usize {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.followers())
            .sum()
    }

    fn requests(&self) -> Vec<JobRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn list_requests(&self) -> Vec<ParsedListRequest> {
        self.list_requests.lock().unwrap().clone()
    }

    fn set_list_state(&self, state: ListState) {
        self.list.lock().unwrap().as_mut().unwrap().state = state;
    }
}

#[async_trait]
impl ApiHandlers for Fake {
    fn token(&self) -> String {
        TOKEN.into()
    }
    async fn info(&self) -> ApiInfo {
        if self.info_panics.load(Ordering::SeqCst) {
            panic!("info broke");
        }
        info()
    }
    fn create_job(&self, request: JobRequest) -> Job {
        self.requests.lock().unwrap().push(request);
        let id = format!("job{}", self.jobs.lock().unwrap().len() + 1);
        self.add(&id, JobState::Queued).view()
    }
    /// Newest first, as the app's registry gives them.
    fn jobs(&self) -> Vec<Job> {
        let jobs = self.jobs.lock().unwrap();
        jobs.iter().rev().map(JobRecord::view).collect()
    }
    fn job(&self, id: &str) -> Option<Job> {
        Some(self.record(id)?.view())
    }
    fn cancel_job(&self, id: &str) -> Option<Job> {
        let r = self.record(id)?;
        r.cancel();
        Some(r.view())
    }
    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)> {
        Some(self.record(id)?.follow(move |event| listener(event)))
    }
    async fn instagram_login(&self) -> Result<InstagramLoginResult, String> {
        if let Some(error) = self.login_error.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(InstagramLoginResult {
            signed_in: true,
            username: Some("someone".into()),
        })
    }
    async fn instagram_logout(&self) -> Result<(), String> {
        Ok(())
    }
    async fn instagram_profile(&self, username: String) -> ProfileInfo {
        self.profile_reads.lock().unwrap().push(username.clone());
        let answer = self.profile_answer.lock().unwrap().clone();
        answer.unwrap_or_else(|| ProfileInfo::Profile {
            profile: someone_public(&username),
            limited: Some(true),
        })
    }
    fn list(&self) -> Option<ProfileListView> {
        self.list.lock().unwrap().clone()
    }
    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String> {
        let mut list = self.list.lock().unwrap();
        if list
            .as_ref()
            .is_some_and(|l| l.state != ListState::Finished)
        {
            return Err(UNFINISHED.into());
        }
        if let Some(refused) = self.start_refusal.lock().unwrap().clone() {
            return Err(refused);
        }
        self.list_requests.lock().unwrap().push(request.clone());
        *list = Some(ProfileListView {
            name: request.name,
            rows: request
                .usernames
                .into_iter()
                .map(|username| ProfileListRow {
                    username,
                    state: ListRowState::Waiting,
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
        Ok(())
    }
    async fn stop_list(&self) {
        if let Some(list) = self.list.lock().unwrap().as_mut()
            && list.state == ListState::Running
        {
            list.state = ListState::Stopped;
        }
    }
    async fn continue_list(&self) -> Result<(), String> {
        let mut list = self.list.lock().unwrap();
        let Some(list) = list.as_mut() else {
            return Err("There is no list.".into());
        };
        if list.state != ListState::Stopped {
            return Err("The list is running.".into());
        }
        list.state = ListState::Running;
        Ok(())
    }
    async fn close_list(&self) -> Result<(), String> {
        let mut list = self.list.lock().unwrap();
        let Some(view) = list.as_ref() else {
            return Err("There is no list.".into());
        };
        if view.state == ListState::Running {
            return Err(STOP_FIRST.into());
        }
        *list = None;
        Ok(())
    }
    fn telegram_status(&self) -> TelegramStatus {
        self.telegram()
    }
    async fn telegram_set_token(&self, token: Option<String>) -> Result<(), TokenChangeError> {
        if let Some(failure) = self.token_failure.lock().unwrap().clone() {
            return Err(TokenChangeError::Failed(failure));
        }
        self.telegram_call(json!(["token", token]), |s| {
            s.token_set = token.is_some();
            s.state = if token.is_some() {
                TelegramState::Connecting
            } else {
                TelegramState::NoToken
            };
        })
        .map_err(TokenChangeError::Refused)
    }
    async fn telegram_set_chat(&self, chat_id: Option<i64>) -> Result<(), String> {
        self.telegram_call(json!(["chat", chat_id]), |s| {
            s.chat_id = chat_id.map(|id| id as u64);
        })
    }
    async fn telegram_set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.telegram_call(json!(["enabled", enabled]), |s| s.enabled = enabled)
    }
    async fn telegram_pair(&self) -> TelegramPairResult {
        match self.telegram_call(json!(["pair"]), |_| {}) {
            Err(error) => TelegramPairResult::Refused { error },
            Ok(()) => TelegramPairResult::Paired {
                bot: Some("turbo_bot".into()),
                pairing: TelegramPairing {
                    code: "123456".into(),
                    expires_at: 1_700_000_600_000,
                },
            },
        }
    }
}

/// The bridge's own handlers, with the API.
struct App {
    api: Arc<Fake>,
    downloads: Mutex<Vec<DownloadRequest>>,
}

#[async_trait]
impl BridgeHandlers for App {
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
    async fn on_download(&self, req: DownloadRequest) -> DownloadResponse {
        self.downloads.lock().unwrap().push(req);
        DownloadResponse::accepted()
    }
    async fn on_media(&self, _req: MediaRequest) -> Result<(), String> {
        Ok(())
    }
    fn api(&self) -> Option<Arc<dyn ApiHandlers>> {
        Some(self.api.clone())
    }
}

struct Fixture {
    server: BridgeServer,
    app: Arc<App>,
    port: u16,
    client: reqwest::Client,
}

async fn fixture() -> Fixture {
    let app = Arc::new(App {
        api: Arc::new(Fake::default()),
        downloads: Mutex::new(Vec::new()),
    });
    let server = BridgeServer::listen(app.clone(), 0).await.unwrap();
    let port = server.port();
    Fixture {
        server,
        app,
        port,
        client: reqwest::Client::new(),
    }
}

#[derive(Default)]
struct Call<'a> {
    method: Option<&'a str>,
    origin: Option<&'a str>,
    /// `None`: the right token; `Some(None)`: no Authorization header.
    token: Option<Option<&'a str>>,
    body: Option<String>,
    content_type: Option<&'a str>,
}

struct Reply {
    status: u16,
    json: Value,
    headers: reqwest::header::HeaderMap,
}

fn no_token<'a>() -> Call<'a> {
    Call {
        token: Some(None),
        ..Call::default()
    }
}

impl Fixture {
    fn fake(&self) -> &Fake {
        &self.app.api
    }

    fn request(&self, path: &str, o: &Call<'_>) -> reqwest::RequestBuilder {
        let method = reqwest::Method::from_bytes(o.method.unwrap_or("GET").as_bytes()).unwrap();
        let mut req = self
            .client
            .request(method, format!("http://127.0.0.1:{}{path}", self.port))
            .header(HOST, format!("127.0.0.1:{}", self.port));
        if let Some(origin) = o.origin {
            req = req.header(ORIGIN, origin);
        }
        match o.token {
            None => req = req.header(AUTHORIZATION, format!("Bearer {TOKEN}")),
            Some(Some(token)) => req = req.header(AUTHORIZATION, format!("Bearer {token}")),
            Some(None) => {}
        }
        if let Some(body) = &o.body {
            req = req
                .header(CONTENT_TYPE, o.content_type.unwrap_or("application/json"))
                .body(body.clone());
        }
        req
    }

    async fn call(&self, path: &str, o: Call<'_>) -> Reply {
        let res = self.request(path, &o).send().await.unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let text = res.text().await.unwrap();
        let json = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        Reply {
            status,
            json,
            headers,
        }
    }

    async fn get(&self, path: &str) -> Reply {
        self.call(path, Call::default()).await
    }

    async fn post(&self, path: &str, body: Value) -> Reply {
        self.post_with(path, body, Call::default()).await
    }

    async fn post_with(&self, path: &str, body: Value, o: Call<'_>) -> Reply {
        let o = Call {
            method: Some("POST"),
            body: Some(body.to_string()),
            ..o
        };
        self.call(path, o).await
    }

    async fn del(&self, path: &str, o: Call<'_>) -> Reply {
        self.call(
            path,
            Call {
                method: Some("DELETE"),
                ..o
            },
        )
        .await
    }

    /// Opens an event stream and reads its lines as they arrive (TS `follow`).
    async fn follow(&self, path: &str) -> Stream {
        let res = self.request(path, &Call::default()).send().await.unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let text = Arc::new(Mutex::new(String::new()));
        let task = tokio::spawn({
            let (lines, text) = (lines.clone(), text.clone());
            let mut res = res;
            async move {
                let mut buf: Vec<u8> = Vec::new();
                while let Ok(Some(chunk)) = res.chunk().await {
                    buf.extend_from_slice(&chunk);
                    while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                        let line: Vec<u8> = buf.drain(..=i).collect();
                        let line = String::from_utf8(line).unwrap();
                        text.lock().unwrap().push_str(&line);
                        lines
                            .lock()
                            .unwrap()
                            .push(serde_json::from_str::<Value>(&line).unwrap());
                    }
                }
            }
        });
        Stream {
            status,
            headers,
            lines,
            text,
            task,
        }
    }
}

struct Stream {
    status: u16,
    headers: reqwest::header::HeaderMap,
    lines: Arc<Mutex<Vec<Value>>>,
    text: Arc<Mutex<String>>,
    task: JoinHandle<()>,
}

impl Stream {
    fn lines(&self) -> Vec<Value> {
        self.lines.lock().unwrap().clone()
    }

    fn types(&self) -> Vec<String> {
        self.lines()
            .iter()
            .map(|l| l["type"].as_str().unwrap().to_string())
            .collect()
    }

    async fn wait_for(&self, n: usize) {
        until(|| self.lines.lock().unwrap().len() >= n).await;
    }

    /// Waits for the server to end the stream.
    async fn closed(self) -> Self {
        let Self {
            status,
            headers,
            lines,
            text,
            task,
        } = self;
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the stream didn't close")
            .unwrap();
        Self {
            status,
            headers,
            lines,
            text,
            task: tokio::spawn(async {}),
        }
    }

    /// The client hangs up.
    fn destroy(&self) {
        self.task.abort();
    }
}

/// Polls `done` every 5 ms for up to 2 s.
async fn until(done: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !done() && started.elapsed() < Duration::from_secs(2) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn header<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|v| v.to_str().unwrap())
}

// --- token and origin ---

#[tokio::test]
async fn refuses_api_calls_without_the_token_with_a_wrong_one_and_from_a_website_even_with_the_token()
 {
    let f = fixture().await;
    assert_eq!(f.call("/v1/info", no_token()).await.status, 403);
    let wrong = f
        .call(
            "/v1/info",
            Call {
                token: Some(Some("wrong")),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((wrong.status, wrong.json), (403, json!({"error": "token"})));
    let website = f
        .call(
            "/v1/info",
            Call {
                origin: Some(WEBSITE),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (website.status, website.json),
        (403, json!({"error": "token"}))
    );
}

#[tokio::test]
async fn accepts_the_token_with_no_origin_and_with_the_extensions_origin() {
    let f = fixture().await;
    let bare = f.get("/v1/info").await;
    assert_eq!(bare.status, 200);
    assert_eq!(bare.json, serde_json::to_value(info()).unwrap());
    let ext = f
        .call(
            "/v1/info",
            Call {
                origin: Some(EXTENSION_ORIGIN),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(ext.status, 200);
    assert_eq!(ext.json, serde_json::to_value(info()).unwrap());
}

#[tokio::test]
async fn accepts_the_firefox_builds_origin_with_the_token() {
    let f = fixture().await;
    let firefox = f
        .call(
            "/v1/info",
            Call {
                origin: Some("moz-extension://0123abcd-0123-4abc-8def-0123456789ab"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(firefox.status, 200);
}

#[tokio::test]
async fn refuses_a_token_that_differs_only_in_length_or_case_and_an_empty_bearer() {
    let f = fixture().await;
    for token in [
        TOKEN[..TOKEN.len() - 1].to_string(),
        format!("{TOKEN}0"),
        TOKEN.to_uppercase(),
        String::new(),
    ] {
        let res = f
            .call(
                "/v1/info",
                Call {
                    token: Some(Some(&token)),
                    ..Call::default()
                },
            )
            .await;
        assert_eq!(res.status, 403, "{token:?}");
    }
    // the scheme is part of the header as it must be
    let res = f
        .client
        .get(format!("http://127.0.0.1:{}/v1/info", f.port))
        .header(HOST, format!("127.0.0.1:{}", f.port))
        .header(AUTHORIZATION, format!("bearer {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403);
}

/// An Origin the server can't read as text is still an Origin: it is no client without a browser.
#[tokio::test]
async fn refuses_an_origin_that_is_not_ascii_even_with_the_token() {
    let f = fixture().await;
    let res = f
        .client
        .get(format!("http://127.0.0.1:{}/v1/info", f.port))
        .header(HOST, format!("127.0.0.1:{}", f.port))
        .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(
            ORIGIN,
            reqwest::header::HeaderValue::from_bytes(b"https://caf\xe9.example").unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403);
    assert_eq!(
        serde_json::from_str::<Value>(&res.text().await.unwrap()).unwrap(),
        json!({"error": "token"})
    );
}

#[tokio::test]
async fn checks_the_host_before_the_token() {
    let f = fixture().await;
    let res = f
        .client
        .get(format!("http://127.0.0.1:{}/v1/info", f.port))
        .header(HOST, "evil.example")
        .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403);
    assert_eq!(
        serde_json::from_str::<Value>(&res.text().await.unwrap()).unwrap(),
        json!({"error": "host"})
    );
}

#[tokio::test]
async fn keeps_a_websites_preflight_out() {
    let f = fixture().await;
    let res = f
        .call(
            "/v1/jobs",
            Call {
                method: Some("OPTIONS"),
                origin: Some(WEBSITE),
                token: Some(None),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((res.status, res.json), (403, json!({"error": "origin"})));
    // the website's origin is never echoed back
    assert_eq!(
        header(&res.headers, "access-control-allow-origin"),
        Some(EXTENSION_ORIGIN)
    );
    assert_eq!(header(&res.headers, "access-control-allow-methods"), None);
}

#[tokio::test]
async fn keeps_the_extensions_routes_behind_their_origin_rule() {
    let f = fixture().await;
    let res = f
        .post("/v1/downloads", json!({"url": "https://example.com/a.zip"}))
        .await;
    assert_eq!((res.status, res.json), (403, json!({"error": "origin"})));
    assert!(f.app.downloads.lock().unwrap().is_empty());
}

/// The extension's Origin (Chromium's or the Firefox build's) never stands in for the token on the API's routes.
#[tokio::test]
async fn the_extensions_origin_still_needs_the_token() {
    let f = fixture().await;
    let firefox = "moz-extension://0123abcd-0123-4abc-8def-0123456789ab";
    for origin in [EXTENSION_ORIGIN, firefox] {
        for token in [Some(None), Some(Some("wrong"))] {
            let res = f
                .call(
                    "/v1/info",
                    Call {
                        origin: Some(origin),
                        token,
                        ..Call::default()
                    },
                )
                .await;
            assert_eq!(
                (res.status, res.json),
                (403, json!({"error": "token"})),
                "{origin} {token:?}"
            );
        }
    }
    let create = f
        .post_with(
            "/v1/jobs",
            json!({"url": "https://example.com/a.zip"}),
            Call {
                origin: Some(EXTENSION_ORIGIN),
                token: Some(None),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (create.status, create.json),
        (403, json!({"error": "token"}))
    );
    let start = f
        .post_with(
            "/v1/lists",
            json!({"profiles": ["a"]}),
            Call {
                origin: Some(EXTENSION_ORIGIN),
                token: Some(None),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((start.status, start.json), (403, json!({"error": "token"})));
    let close = f
        .del(
            "/v1/lists/current",
            Call {
                origin: Some(EXTENSION_ORIGIN),
                token: Some(None),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((close.status, close.json), (403, json!({"error": "token"})));
    assert!(f.fake().requests().is_empty());
    assert!(f.fake().list_requests().is_empty());
}

/// With the API on, the extension's own routes answer as before, with no token.
#[tokio::test]
async fn keeps_the_extensions_routes_working_with_the_api_on() {
    let f = fixture().await;
    let ext = |method: &'static str| Call {
        method: Some(method),
        origin: Some(EXTENSION_ORIGIN),
        token: Some(None),
        ..Call::default()
    };
    let ping = f.call("/v1/ping", ext("GET")).await;
    assert_eq!(
        (ping.status, ping.json),
        (200, json!({"app": "turbodl", "version": "1.2.3"}))
    );
    let download = f
        .post_with(
            "/v1/downloads",
            json!({"url": "https://example.com/a.zip"}),
            ext("POST"),
        )
        .await;
    assert_eq!(
        (download.status, download.json),
        (202, json!({"accepted": true}))
    );
    let downloads = f.app.downloads.lock().unwrap().clone();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].url, "https://example.com/a.zip");
    let preflight = f.call("/v1/downloads", ext("OPTIONS")).await;
    assert_eq!(preflight.status, 204);
    for (name, value) in [
        ("access-control-allow-origin", EXTENSION_ORIGIN),
        ("access-control-allow-methods", "GET, POST"),
        ("access-control-allow-headers", "Content-Type"),
        ("access-control-max-age", "600"),
    ] {
        assert_eq!(header(&preflight.headers, name), Some(value), "{name}");
    }
}

/// Only the lists take DELETE, and nothing takes PUT: those go the extension's way, where no Origin is refused.
#[tokio::test]
async fn sends_methods_the_api_does_not_take_the_extensions_way() {
    let f = fixture().await;
    for (method, path) in [
        ("PUT", "/v1/jobs"),
        ("DELETE", "/v1/jobs"),
        ("DELETE", "/v1/info"),
        ("PATCH", "/v1/lists/current"),
    ] {
        let res = f
            .call(
                path,
                Call {
                    method: Some(method),
                    ..Call::default()
                },
            )
            .await;
        assert_eq!(
            (res.status, res.json),
            (403, json!({"error": "origin"})),
            "{method} {path}"
        );
    }
    // with the extension's Origin they reach its routes, which know none of them
    let res = f
        .call(
            "/v1/jobs",
            Call {
                method: Some("PUT"),
                origin: Some(EXTENSION_ORIGIN),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((res.status, res.json), (404, json!({"error": "not found"})));
}

#[tokio::test]
async fn answers_api_json_with_no_store_and_without_cors_and_its_refusals_as_the_bridge_does() {
    let f = fixture().await;
    let ok = f
        .call(
            "/v1/info",
            Call {
                origin: Some(EXTENSION_ORIGIN),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        header(&ok.headers, "content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(header(&ok.headers, "cache-control"), Some("no-store"));
    assert_eq!(header(&ok.headers, "access-control-allow-origin"), None);
    let missing = f.get("/v1/jobs/nope").await;
    assert_eq!(header(&missing.headers, "cache-control"), Some("no-store"));
    assert_eq!(
        header(&missing.headers, "access-control-allow-origin"),
        None
    );
    // the token's refusal is the bridge's own answer, with its CORS headers
    let refused = f.call("/v1/info", no_token()).await;
    assert_eq!(
        header(&refused.headers, "access-control-allow-origin"),
        Some(EXTENSION_ORIGIN)
    );
    assert_eq!(header(&refused.headers, "vary"), Some("Origin"));
    assert_eq!(header(&refused.headers, "cache-control"), None);
}

#[tokio::test]
async fn answers_500_with_the_message_when_the_app_fails() {
    let f = fixture().await;
    *f.fake().login_error.lock().unwrap() = Some("The sign-in window broke.".into());
    let res = f.post("/v1/instagram/login", json!({})).await;
    assert_eq!(
        (res.status, res.json),
        (500, json!({"error": "The sign-in window broke."}))
    );
    assert_eq!(
        header(&res.headers, "access-control-allow-origin"),
        Some(EXTENSION_ORIGIN)
    );
    f.fake().info_panics.store(true, Ordering::SeqCst);
    let res = f.get("/v1/info").await;
    assert_eq!(
        (res.status, res.json),
        (500, json!({"error": "info broke"}))
    );
    // the server goes on
    f.fake().info_panics.store(false, Ordering::SeqCst);
    assert_eq!(f.get("/v1/info").await.status, 200);
}

// --- jobs ---

#[tokio::test]
async fn creates_a_job_and_answers_201_with_it() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/jobs",
            json!({"url": "https://example.com/a.zip", "dir": DIR, "name": "a.zip", "options": {"audio": true}, "extra": 1}),
        )
        .await;
    assert_eq!(res.status, 201);
    assert_eq!(res.json["job"]["id"], "job1");
    assert_eq!(res.json["job"]["state"], "queued");
    assert_eq!(
        f.fake().requests(),
        vec![JobRequest {
            url: "https://example.com/a.zip".into(),
            dir: Some(DIR.into()),
            name: Some("a.zip".into()),
            options: Some(JobOptions {
                audio: Some(true),
                ..JobOptions::default()
            }),
        }]
    );
    assert_eq!(
        f.get("/v1/jobs").await.json["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(f.get("/v1/jobs/job1").await.json["job"]["id"], "job1");
}

#[tokio::test]
async fn answers_400_for_a_bad_url_a_relative_dir_a_bad_max_height_and_conflicting_options() {
    let f = fixture().await;
    let url = "https://example.com/a";
    for (body, error) in [
        (json!({"url": "ftp://example.com/a"}), "url"),
        (
            json!({"url": url, "dir": "relative/dir"}),
            "dir must be an absolute path",
        ),
        (json!({"url": url, "name": ""}), "name"),
        (json!({"url": url, "options": "x"}), "options"),
        (json!({"url": url, "options": {"audio": "yes"}}), "options"),
        (
            json!({"url": url, "options": {"maxHeight": 0}}),
            "maxHeight",
        ),
        (
            json!({"url": url, "options": {"maxHeight": 720.5}}),
            "maxHeight",
        ),
        (
            json!({"url": url, "options": {"collections": []}}),
            "collections",
        ),
        (
            json!({"url": url, "options": {"highlights": true, "highlightsOnly": true}}),
            "highlights and highlightsOnly can't both be set",
        ),
        (
            json!({"url": url, "options": {"collections": ["a"], "allCollections": true}}),
            "collections and allCollections can't both be set",
        ),
    ] {
        let res = f.post("/v1/jobs", body.clone()).await;
        assert_eq!(
            (res.status, res.json),
            (400, json!({"error": error})),
            "{body}"
        );
    }
    assert!(f.fake().requests().is_empty());
}

/// A `postsOnly` the API doesn't take must never reach the app, where it would run a whole profile's backup.
#[tokio::test]
async fn refuses_a_posts_only_that_is_not_a_boolean_before_the_app_sees_it() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/jobs",
            json!({"url": "https://www.instagram.com/someone/", "options": {"postsOnly": "yes"}}),
        )
        .await;
    assert_eq!((res.status, res.json), (400, json!({"error": "options"})));
    assert!(f.fake().requests().is_empty());
}

#[tokio::test]
async fn refuses_profile_options_that_save_nothing_or_contradict_each_other() {
    let f = fixture().await;
    let mut cases = vec![
        (
            json!({"photos": false, "videos": false}),
            "photos and videos can't both be off",
        ),
        (
            json!({"posts": false}),
            "nothing to save: posts is off and neither highlights nor tagged is on",
        ),
        (
            json!({"highlightsOnly": true, "posts": false}),
            "highlightsOnly can't be combined with posts",
        ),
        (
            json!({"highlightsOnly": true, "posts": true}),
            "highlightsOnly can't be combined with posts",
        ),
        (json!({"posts": "no"}), "options"),
    ];
    for extra in [
        json!({"posts": true}),
        json!({"tagged": true}),
        json!({"photos": false}),
        json!({"videos": false}),
    ] {
        let mut options = extra.as_object().unwrap().clone();
        options.insert("postsOnly".into(), json!(true));
        cases.push((
            Value::Object(options),
            "postsOnly can't be combined with posts, tagged, photos or videos",
        ));
    }
    for (options, error) in cases {
        let res = f
            .post(
                "/v1/jobs",
                json!({"url": "https://example.com/a", "options": options}),
            )
            .await;
        assert_eq!(
            (res.status, res.json),
            (400, json!({"error": error})),
            "{options}"
        );
    }
    assert!(f.fake().requests().is_empty());
}

#[tokio::test]
async fn accepts_profile_options_that_leave_something_to_save() {
    let f = fixture().await;
    let all = [
        json!({"posts": false, "tagged": true}),
        json!({"posts": false, "highlights": true}),
        json!({"photos": false}),
        json!({"videos": false, "tagged": false}),
    ];
    for options in &all {
        let res = f
            .post(
                "/v1/jobs",
                json!({"url": "https://example.com/a", "options": options}),
            )
            .await;
        assert_eq!(res.status, 201, "{options}");
    }
    let sent: Vec<Value> = f
        .fake()
        .requests()
        .iter()
        .map(|r| serde_json::to_value(r.options.as_ref().unwrap()).unwrap())
        .collect();
    assert_eq!(sent, all);
}

#[tokio::test]
async fn accepts_a_posts_only_request_with_since_limit_and_known() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/jobs",
            json!({
                "url": "https://www.instagram.com/someone/",
                "options": {"postsOnly": true, "since": "2026-01-02T03:04:05+02:00", "limit": 50, "known": ["abc", "def"]},
            }),
        )
        .await;
    assert_eq!(res.status, 201);
    assert_eq!(
        serde_json::to_value(f.fake().requests()).unwrap(),
        json!([{
            "url": "https://www.instagram.com/someone/",
            "options": {"postsOnly": true, "since": "2026-01-02T01:04:05.000Z", "limit": 50, "known": ["abc", "def"]},
        }])
    );
}

#[tokio::test]
async fn answers_400_for_post_list_options_it_cant_take() {
    let f = fixture().await;
    let many: Vec<&str> = vec!["a"; 10_001];
    let cases = [
        // name, options, error
        (
            "a since nobody can read",
            json!({"postsOnly": true, "since": "not a date"}),
            "since",
        ),
        (
            "a non-string since",
            json!({"postsOnly": true, "since": 5}),
            "since",
        ),
        (
            "a numeric-string since",
            json!({"postsOnly": true, "since": "1"}),
            "since",
        ),
        (
            "a non-ISO since",
            json!({"postsOnly": true, "since": "October 1"}),
            "since",
        ),
        (
            "a since without an offset",
            json!({"postsOnly": true, "since": "2026-01-01T00:00:00"}),
            "since",
        ),
        (
            "a zero limit",
            json!({"postsOnly": true, "limit": 0}),
            "limit",
        ),
        (
            "a fractional limit",
            json!({"postsOnly": true, "limit": 1.5}),
            "limit",
        ),
        (
            "a limit over 100000",
            json!({"postsOnly": true, "limit": 100_001}),
            "limit",
        ),
        (
            "known that is not an array",
            json!({"postsOnly": true, "known": "abc"}),
            "known",
        ),
        (
            "known with an empty code",
            json!({"postsOnly": true, "known": [""]}),
            "known",
        ),
        (
            "known with a code over 64 characters",
            json!({"postsOnly": true, "known": ["a".repeat(65)]}),
            "known",
        ),
        (
            "known with a non-string",
            json!({"postsOnly": true, "known": [1]}),
            "known",
        ),
        (
            "known with over 10000 codes",
            json!({"postsOnly": true, "known": many}),
            "known",
        ),
        (
            "since without postsOnly",
            json!({"since": "2026-01-01"}),
            "since, limit and known need postsOnly",
        ),
        (
            "limit without postsOnly",
            json!({"limit": 5}),
            "since, limit and known need postsOnly",
        ),
        (
            "known without postsOnly",
            json!({"known": ["a"]}),
            "since, limit and known need postsOnly",
        ),
        (
            "postsOnly with highlights",
            json!({"postsOnly": true, "highlights": true}),
            "postsOnly can't be combined with highlights or collections",
        ),
        (
            "postsOnly with highlightsOnly",
            json!({"postsOnly": true, "highlightsOnly": true}),
            "postsOnly can't be combined with highlights or collections",
        ),
        (
            "postsOnly with collections",
            json!({"postsOnly": true, "collections": ["a"]}),
            "postsOnly can't be combined with highlights or collections",
        ),
        (
            "postsOnly with allCollections",
            json!({"postsOnly": true, "allCollections": true}),
            "postsOnly can't be combined with highlights or collections",
        ),
    ];
    for (name, options, error) in cases {
        let res = f
            .post(
                "/v1/jobs",
                json!({"url": "https://www.instagram.com/someone/", "options": options}),
            )
            .await;
        assert_eq!(res.status, 400, "{name}");
        assert_eq!(res.json["error"], error, "{name}");
    }
    assert!(f.fake().requests().is_empty());
}

#[tokio::test]
async fn answers_415_413_and_400_for_a_body_it_cant_read() {
    let f = fixture().await;
    let plain = f
        .call(
            "/v1/jobs",
            Call {
                method: Some("POST"),
                body: Some(json!({"url": "https://example.com/a"}).to_string()),
                content_type: Some("text/plain"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (plain.status, plain.json),
        (415, json!({"error": "content-type"}))
    );
    // a charset after the type is still JSON
    let charset = f
        .call(
            "/v1/jobs",
            Call {
                method: Some("POST"),
                body: Some(json!({"url": "https://example.com/a"}).to_string()),
                content_type: Some("application/json; charset=utf-8"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(charset.status, 201);
    let big = f
        .call(
            "/v1/jobs",
            Call {
                method: Some("POST"),
                body: Some(format!(
                    "{{\"url\":\"https://example.com/a\",\"x\":\"{}\"}}",
                    "a".repeat(1024 * 1024)
                )),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((big.status, big.json), (413, json!({"error": "too large"})));
    let broken = f
        .call(
            "/v1/jobs",
            Call {
                method: Some("POST"),
                body: Some("{".into()),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (broken.status, broken.json),
        (400, json!({"error": "json"}))
    );
    let array = f.post("/v1/jobs", json!([])).await;
    assert_eq!((array.status, array.json), (400, json!({"error": "body"})));
    assert_eq!(f.fake().requests().len(), 1);
}

/// What `JSON.parse` reads and serde_json doesn't: a number past f64 (JS: `Infinity`, then "maxHeight"), a lone
/// surrogate escape (JS: a string, which `new URL` takes as U+FFFD, so the job is created), a body nested past
/// serde_json's 128 levels (JS: "url"). Rust answers "json" for each; documented in the bridge's API module.
#[tokio::test]
async fn answers_json_for_bodies_javascript_reads_and_serde_json_does_not() {
    let f = fixture().await;
    let deep = format!(
        "{{\"url\":\"ftp://x\",\"x\":{}{}}}",
        "[".repeat(200),
        "]".repeat(200)
    );
    for body in [
        r#"{"url":"https://example.com/a","options":{"maxHeight":1e400}}"#.to_string(),
        r#"{"url":"https://example.com/\ud800"}"#.to_string(),
        deep,
    ] {
        let res = f
            .call(
                "/v1/jobs",
                Call {
                    method: Some("POST"),
                    body: Some(body.clone()),
                    ..Call::default()
                },
            )
            .await;
        assert_eq!(
            (res.status, res.json),
            (400, json!({"error": "json"})),
            "{body}"
        );
    }
    assert!(f.fake().requests().is_empty());
}

#[tokio::test]
async fn names_the_features_in_info() {
    let f = fixture().await;
    let features = f.get("/v1/info").await.json["features"].clone();
    assert!(features.as_array().unwrap().contains(&json!("posts")));
    // the app's own list, as the fake hands it over
    assert_eq!(features, json!(api_features(false)));
}

#[tokio::test]
async fn cancels_a_job_and_answers_the_job() {
    let f = fixture().await;
    f.post("/v1/jobs", json!({"url": "https://example.com/a.zip"}))
        .await;
    let res = f.post("/v1/jobs/job1/cancel", json!({})).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.json["job"]["state"], "cancelled");
    // a cancel takes no body and no content type
    let bare = f
        .call(
            "/v1/jobs/job1/cancel",
            Call {
                method: Some("POST"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(bare.status, 200);
}

#[tokio::test]
async fn answers_404_for_an_unknown_job_and_an_unknown_api_route() {
    let f = fixture().await;
    assert_eq!(f.get("/v1/jobs/nope").await.status, 404);
    let events = f.get("/v1/jobs/nope/events").await;
    assert_eq!(
        (events.status, events.json),
        (404, json!({"error": "not found"}))
    );
    assert_eq!(
        header(&events.headers, "content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(f.post("/v1/jobs/nope/cancel", json!({})).await.status, 404);
    assert_eq!(f.get("/v1/instagram/nothing").await.status, 404);
}

#[tokio::test]
async fn reads_a_jobs_id_as_decode_uri_component_does() {
    let f = fixture().await;
    f.post("/v1/jobs", json!({"url": "https://example.com/a.zip"}))
        .await;
    assert_eq!(f.get("/v1/jobs/job%31").await.json["job"]["id"], "job1");
    for path in ["/v1/jobs/%zz", "/v1/jobs/job%3", "/v1/jobs/%E0%A4%A"] {
        let res = f.get(path).await;
        assert_eq!(
            (res.status, res.json),
            (404, json!({"error": "not found"})),
            "{path}"
        );
    }
}

#[tokio::test]
async fn answers_404_for_a_jobs_routes_with_the_wrong_method_or_shape() {
    let f = fixture().await;
    f.post("/v1/jobs", json!({"url": "https://example.com/a.zip"}))
        .await;
    for (method, path) in [
        ("GET", "/v1/jobs/job1/cancel"),
        ("POST", "/v1/jobs/job1/events"),
        ("POST", "/v1/jobs/job1"),
        ("GET", "/v1/jobs/job1/"),
        ("GET", "/v1/jobs/job1/other"),
        ("GET", "/v1/jobs/"),
        ("POST", "/v1/info"),
        ("GET", "/v1/instagram/login"),
        ("GET", "/v1/instagram/logout"),
    ] {
        let res = f
            .call(
                path,
                Call {
                    method: Some(method),
                    ..Call::default()
                },
            )
            .await;
        assert_eq!(
            (res.status, res.json),
            (404, json!({"error": "not found"})),
            "{method} {path}"
        );
    }
    assert_eq!(f.get("/v1/jobs/job1").await.json["job"]["state"], "queued");
}

#[tokio::test]
async fn lists_jobs_newest_first_as_the_app_gives_them() {
    let f = fixture().await;
    assert_eq!(f.get("/v1/jobs").await.json, json!({"jobs": []}));
    f.fake().add("b", JobState::Running);
    f.fake().add("a", JobState::Done);
    f.fake().add("c", JobState::Queued);
    let res = f.get("/v1/jobs").await;
    assert_eq!(res.status, 200);
    let ids: Vec<&str> = res.json["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["c", "a", "b"]);
    assert_eq!(res.json, json!({"jobs": f.fake().jobs()}));
}

#[tokio::test]
async fn runs_the_instagram_routes() {
    let f = fixture().await;
    assert_eq!(
        f.post("/v1/instagram/login", json!({})).await.json,
        json!({"signedIn": true, "username": "someone"})
    );
    assert_eq!(
        f.post("/v1/instagram/logout", json!({})).await.json,
        json!({"signedIn": false})
    );
}

// --- profiles ---

fn someone_public(username: &str) -> InstagramProfile {
    InstagramProfile {
        id: "528817151".into(),
        username: username.into(),
        full_name: "Someone".into(),
        is_private: false,
        following: false,
        picture: None,
        post_count: Some(4321),
    }
}

#[tokio::test]
async fn reads_a_profile_by_its_name_an_at_name_or_its_link() {
    let f = fixture().await;
    for path in [
        "/v1/instagram/profiles/nasa",
        "/v1/instagram/profiles/%40NASA",
        "/v1/instagram/profiles/https%3A%2F%2Fwww.instagram.com%2Fnasa%2F",
        "/v1/instagram/profiles/%20nasa%20",
    ] {
        let res = f.get(path).await;
        assert_eq!(
            (res.status, res.json),
            (
                200,
                json!({
                    "type": "profile",
                    "profile": {
                        "id": "528817151",
                        "username": "nasa",
                        "fullName": "Someone",
                        "isPrivate": false,
                        "following": false,
                        "postCount": 4321,
                    },
                    "limited": true,
                })
            ),
            "{path}"
        );
        assert_eq!(header(&res.headers, "cache-control"), Some("no-store"));
    }
    assert_eq!(
        *f.fake().profile_reads.lock().unwrap(),
        ["nasa", "nasa", "nasa", "nasa"]
    );
}

#[tokio::test]
async fn answers_a_profile_read_that_failed_with_200_and_why() {
    let f = fixture().await;
    for (answer, body) in [
        (ProfileInfo::SignedOut, json!({"type": "signedOut"})),
        (ProfileInfo::RateLimited, json!({"type": "rateLimited"})),
        (
            ProfileInfo::Failed {
                message: "Instagram showed nothing for @nasa: it may not exist, or the page was too slow."
                    .into(),
            },
            json!({"type": "failed", "message": "Instagram showed nothing for @nasa: it may not exist, or the page was too slow."}),
        ),
    ] {
        *f.fake().profile_answer.lock().unwrap() = Some(answer);
        let res = f.get("/v1/instagram/profiles/nasa").await;
        assert_eq!((res.status, res.json), (200, body));
    }
}

#[tokio::test]
async fn refuses_a_profile_read_of_something_that_isnt_a_profile_with_400() {
    let f = fixture().await;
    for (path, typed) in [
        ("/v1/instagram/profiles/not%20a%20name", "not a name"),
        ("/v1/instagram/profiles/%40", "@"),
        ("/v1/instagram/profiles/", ""),
        (
            "/v1/instagram/profiles/https%3A%2F%2Fwww.instagram.com%2Fp%2FC1%2F",
            "https://www.instagram.com/p/C1/",
        ),
        (
            "/v1/instagram/profiles/https%3A%2F%2Fexample.com%2Fnasa%2F",
            "https://example.com/nasa/",
        ),
        ("/v1/instagram/profiles/%zz", "%zz"),
    ] {
        let res = f.get(path).await;
        assert_eq!(
            (res.status, res.json),
            (
                400,
                json!({"error": format!("\"{typed}\" isn't a profile.")})
            ),
            "{path}"
        );
    }
    assert!(f.fake().profile_reads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn answers_404_for_the_profile_route_with_the_wrong_method_or_shape_and_403_without_the_token()
 {
    let f = fixture().await;
    for (method, path) in [
        ("POST", "/v1/instagram/profiles/nasa"),
        ("GET", "/v1/instagram/profiles/nasa/"),
        ("GET", "/v1/instagram/profiles/nasa/posts"),
        ("GET", "/v1/instagram/profiles"),
        ("GET", "/v1/instagram/profile/nasa"),
    ] {
        let res = f
            .call(
                path,
                Call {
                    method: Some(method),
                    body: (method == "POST").then(|| "{}".to_string()),
                    ..Call::default()
                },
            )
            .await;
        assert_eq!(
            (res.status, res.json),
            (404, json!({"error": "not found"})),
            "{method} {path}"
        );
    }
    let refused = f.call("/v1/instagram/profiles/nasa", no_token()).await;
    assert_eq!(refused.status, 403);
    assert!(f.fake().profile_reads.lock().unwrap().is_empty());
}

// --- lists ---

fn all_on() -> ProfileSaveOptions {
    ProfileSaveOptions {
        posts: true,
        highlights: true,
        tagged: false,
        photos: true,
        videos: true,
    }
}

#[tokio::test]
async fn refuses_the_lists_routes_without_the_token_and_from_a_website() {
    let f = fixture().await;
    assert_eq!(f.call("/v1/lists/current", no_token()).await.status, 403);
    let wrong = f
        .post_with(
            "/v1/lists",
            json!({"profiles": ["a"]}),
            Call {
                token: Some(Some("wrong")),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(wrong.status, 403);
    assert_eq!(f.del("/v1/lists/current", no_token()).await.status, 403);
    let website = || Call {
        origin: Some(WEBSITE),
        ..Call::default()
    };
    assert_eq!(f.call("/v1/lists/current", website()).await.status, 403);
    assert_eq!(f.del("/v1/lists/current", website()).await.status, 403);
    assert!(f.fake().list_requests().is_empty());
}

#[tokio::test]
async fn starts_a_list_with_the_defaults() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/lists",
            json!({"profiles": ["@Alice", "https://www.instagram.com/bob/", "alice"]}),
        )
        .await;
    assert_eq!(res.status, 201);
    assert_eq!(res.json["list"]["name"], "API list");
    assert_eq!(res.json["list"]["state"], "running");
    assert_eq!(
        f.fake().list_requests(),
        vec![ParsedListRequest {
            name: "API list".into(),
            usernames: vec!["alice".into(), "bob".into()],
            options: all_on(),
            wait: ListWait { min: 2, max: 5 },
        }]
    );
}

#[tokio::test]
async fn takes_options_a_wait_and_a_name_and_fills_the_options_it_was_not_given() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/lists",
            json!({"profiles": ["a"], "name": "Friends", "wait": {"min": 0, "max": 1}, "options": {"tagged": true, "videos": false}}),
        )
        .await;
    assert_eq!(res.status, 201);
    assert_eq!(
        f.fake().list_requests(),
        vec![ParsedListRequest {
            name: "Friends".into(),
            usernames: vec!["a".into()],
            options: ProfileSaveOptions {
                posts: true,
                highlights: true,
                tagged: true,
                photos: true,
                videos: false,
            },
            wait: ListWait { min: 0, max: 1 },
        }]
    );
}

#[tokio::test]
async fn answers_400_for_list_requests_it_cant_take() {
    let f = fixture().await;
    let many: Vec<String> = (0..1001).map(|i| format!("user{i}")).collect();
    let cases = [
        ("no profiles field", json!({}), "profiles"),
        (
            "profiles that is not an array",
            json!({"profiles": "a"}),
            "profiles",
        ),
        (
            "an empty profiles",
            json!({"profiles": []}),
            "The list has no profiles.",
        ),
        (
            "a non-string profile",
            json!({"profiles": [1]}),
            "The list holds something that isn't a profile's name.",
        ),
        (
            "a profile that is not a name",
            json!({"profiles": ["a", "not a profile!"]}),
            "\"not a profile!\" isn't a profile.",
        ),
        (
            "over 1000 profiles",
            json!({"profiles": many}),
            "A list can hold at most 1,000 profiles.",
        ),
        (
            "options that is not an object",
            json!({"profiles": ["a"], "options": "x"}),
            "options",
        ),
        (
            "an option that is not a boolean",
            json!({"profiles": ["a"], "options": {"posts": "yes"}}),
            "options",
        ),
        (
            "an unknown option",
            json!({"profiles": ["a"], "options": {"audio": true}}),
            "options",
        ),
        (
            "a profile job's option the list lacks",
            json!({"profiles": ["a"], "options": {"postsOnly": true}}),
            "options",
        ),
        (
            "a wait that is not an object",
            json!({"profiles": ["a"], "wait": 5}),
            WAIT_TEXT,
        ),
        (
            "a wait with the most under the least",
            json!({"profiles": ["a"], "wait": {"min": 5, "max": 2}}),
            WAIT_TEXT,
        ),
        (
            "a wait over a day",
            json!({"profiles": ["a"], "wait": {"min": 0, "max": 1441}}),
            WAIT_TEXT,
        ),
        (
            "an empty name",
            json!({"profiles": ["a"], "name": ""}),
            "name",
        ),
        (
            "a name over 255 characters",
            json!({"profiles": ["a"], "name": "x".repeat(256)}),
            "name",
        ),
        (
            "a name that is not text",
            json!({"profiles": ["a"], "name": 3}),
            "name",
        ),
    ];
    for (name, body, error) in cases {
        let res = f.post("/v1/lists", body).await;
        assert_eq!(
            (res.status, res.json),
            (400, json!({"error": error})),
            "{name}"
        );
    }
    assert!(f.fake().list_requests().is_empty());
}

#[tokio::test]
async fn answers_400_for_broken_json_and_for_a_body_that_is_not_an_object() {
    let f = fixture().await;
    let broken = f
        .call(
            "/v1/lists",
            Call {
                method: Some("POST"),
                body: Some("{".into()),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (broken.status, broken.json),
        (400, json!({"error": "json"}))
    );
    let array = f.post("/v1/lists", json!([])).await;
    assert_eq!((array.status, array.json), (400, json!({"error": "body"})));
    let plain = f
        .call(
            "/v1/lists",
            Call {
                method: Some("POST"),
                body: Some(json!({"profiles": ["a"]}).to_string()),
                content_type: Some("text/plain"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (plain.status, plain.json),
        (415, json!({"error": "content-type"}))
    );
    let big = f
        .call(
            "/v1/lists",
            Call {
                method: Some("POST"),
                body: Some(format!("[\"{}\"]", "a".repeat(1024 * 1024))),
                ..Call::default()
            },
        )
        .await;
    assert_eq!((big.status, big.json), (413, json!({"error": "too large"})));
    assert!(f.fake().list_requests().is_empty());
}

#[tokio::test]
async fn answers_409_for_a_list_while_another_is_not_finished_and_allows_one_after_it_finished() {
    let f = fixture().await;
    f.post("/v1/lists", json!({"profiles": ["a"]})).await;
    let second = f.post("/v1/lists", json!({"profiles": ["b"]})).await;
    assert_eq!(
        (second.status, second.json),
        (409, json!({"error": "Close the list that is there first."}))
    );
    f.fake().set_list_state(ListState::Finished);
    assert_eq!(
        f.post("/v1/lists", json!({"profiles": ["b"]})).await.status,
        201
    );
}

#[tokio::test]
async fn answers_400_with_the_apps_own_message_when_the_app_refuses_the_options() {
    let f = fixture().await;
    *f.fake().start_refusal.lock().unwrap() = Some("Pick photos, videos or both.".into());
    let res = f
        .post(
            "/v1/lists",
            json!({"profiles": ["a"], "options": {"photos": false, "videos": false}}),
        )
        .await;
    assert_eq!(
        (res.status, res.json),
        (400, json!({"error": "Pick photos, videos or both."}))
    );
}

#[tokio::test]
async fn answers_the_current_list_or_null_when_there_is_none() {
    let f = fixture().await;
    let none = f.get("/v1/lists/current").await;
    assert_eq!((none.status, none.json), (200, json!({"list": null})));
    f.post("/v1/lists", json!({"profiles": ["a"]})).await;
    let res = f.get("/v1/lists/current").await;
    assert_eq!(res.status, 200);
    assert_eq!(
        res.json["list"]["rows"],
        json!([{"username": "a", "state": "waiting"}])
    );
    assert_eq!(
        res.json["list"],
        serde_json::to_value(f.fake().list()).unwrap()
    );
}

#[tokio::test]
async fn stops_continues_and_closes_the_list() {
    let f = fixture().await;
    f.post("/v1/lists", json!({"profiles": ["a"]})).await;
    let refused = f.del("/v1/lists/current", Call::default()).await;
    assert_eq!(
        (refused.status, refused.json),
        (409, json!({"error": "Stop the list first."}))
    );
    let stopped = f.post("/v1/lists/current/stop", json!({})).await;
    assert_eq!(stopped.status, 200);
    assert_eq!(stopped.json["list"]["state"], "stopped");
    let running = f.post("/v1/lists/current/continue", json!({})).await;
    assert_eq!(running.status, 200);
    assert_eq!(running.json["list"]["state"], "running");
    let again = f.post("/v1/lists/current/continue", json!({})).await;
    assert_eq!(
        (again.status, again.json),
        (409, json!({"error": "The list is running."}))
    );
    f.post("/v1/lists/current/stop", json!({})).await;
    let closed = f.del("/v1/lists/current", Call::default()).await;
    assert_eq!((closed.status, closed.json), (200, json!({"list": null})));
}

#[tokio::test]
async fn answers_null_for_stop_and_close_with_no_list_and_409_for_continue() {
    let f = fixture().await;
    assert_eq!(
        f.post("/v1/lists/current/stop", json!({})).await.json,
        json!({"list": null})
    );
    assert_eq!(
        f.del("/v1/lists/current", Call::default()).await.json,
        json!({"list": null})
    );
    let res = f.post("/v1/lists/current/continue", json!({})).await;
    assert_eq!(
        (res.status, res.json),
        (409, json!({"error": "There is no list."}))
    );
}

#[tokio::test]
async fn answers_404_for_other_lists_routes_and_methods() {
    let f = fixture().await;
    assert_eq!(f.get("/v1/lists").await.status, 404);
    assert_eq!(f.get("/v1/lists/other").await.status, 404);
    assert_eq!(f.post("/v1/lists/current", json!({})).await.status, 404);
    assert_eq!(f.get("/v1/lists/current/stop").await.status, 404);
    assert_eq!(f.del("/v1/lists", Call::default()).await.status, 404);
    assert_eq!(f.del("/v1/lists/other", Call::default()).await.status, 404);
    assert_eq!(
        f.del("/v1/lists/current/stop", Call::default())
            .await
            .status,
        404
    );
}

#[test]
fn lists_and_telegram_are_features_clients_can_look_for() {
    let features = api_features(true);
    assert!(features.contains(&"lists".to_string()));
    assert!(features.contains(&"profile".to_string()));
    assert!(api_features(false).contains(&"profile".to_string()));
    assert_eq!(features.last().map(String::as_str), Some("telegram"));
    assert!(!api_features(false).contains(&"telegram".to_string()));
}

// --- telegram ---

#[tokio::test]
async fn get_telegram_returns_the_status() {
    let f = fixture().await;
    let r = f.get("/v1/telegram").await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.json,
        json!({"telegram": {"state": "off", "tokenSet": false, "chatId": null, "enabled": false}})
    );
}

#[tokio::test]
async fn post_token_chat_and_enabled_call_the_handlers_and_return_the_status() {
    let f = fixture().await;
    let token = f
        .post("/v1/telegram/token", json!({"token": "123:abc"}))
        .await;
    assert_eq!(token.status, 200);
    assert_eq!(
        token.json,
        json!({"telegram": {"state": "connecting", "tokenSet": true, "chatId": null, "enabled": false}})
    );
    let chat = f.post("/v1/telegram/chat", json!({"chatId": 42})).await;
    assert_eq!(chat.json["telegram"]["chatId"], 42);
    let enabled = f
        .post("/v1/telegram/enabled", json!({"enabled": true}))
        .await;
    assert_eq!(enabled.json["telegram"]["enabled"], true);
    let unbound = f.post("/v1/telegram/chat", json!({"chatId": null})).await;
    assert_eq!(unbound.json["telegram"]["chatId"], Value::Null);
    let removed = f.post("/v1/telegram/token", json!({"token": null})).await;
    assert_eq!(removed.json["telegram"]["tokenSet"], false);
    // a whole number written another way is still the id
    let written = f.post("/v1/telegram/chat", json!({"chatId": 1e3})).await;
    assert_eq!(written.json["telegram"]["chatId"], 1000);
    assert_eq!(
        f.fake().telegram_calls(),
        vec![
            json!(["token", "123:abc"]),
            json!(["chat", 42]),
            json!(["enabled", true]),
            json!(["chat", null]),
            json!(["token", null]),
            json!(["chat", 1000]),
        ]
    );
}

#[tokio::test]
async fn answers_a_bad_telegram_body_with_400_and_calls_nothing() {
    let f = fixture().await;
    for (path, body, error) in [
        ("/v1/telegram/token", json!({"token": 5}), "token"),
        ("/v1/telegram/token", json!({}), "token"),
        (
            "/v1/telegram/chat",
            json!({"chatId": "42"}),
            "A chat id is a whole number above 0.",
        ),
        (
            "/v1/telegram/chat",
            json!({"chatId": 0}),
            "A chat id is a whole number above 0.",
        ),
        (
            "/v1/telegram/chat",
            json!({"chatId": 1.5}),
            "A chat id is a whole number above 0.",
        ),
        (
            "/v1/telegram/chat",
            json!({"chatId": -5}),
            "A chat id is a whole number above 0.",
        ),
        (
            "/v1/telegram/chat",
            json!({}),
            "A chat id is a whole number above 0.",
        ),
        ("/v1/telegram/enabled", json!({"enabled": "yes"}), "enabled"),
        ("/v1/telegram/enabled", json!([true]), "body"),
        ("/v1/telegram/token", json!(null), "body"),
    ] {
        let r = f.post(path, body.clone()).await;
        assert_eq!(
            (r.status, r.json),
            (400, json!({"error": error})),
            "{path} {body}"
        );
    }
    let not_json = f
        .call(
            "/v1/telegram/enabled",
            Call {
                method: Some("POST"),
                body: Some("{nope".into()),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(
        (not_json.status, not_json.json),
        (400, json!({"error": "json"}))
    );
    assert_eq!(f.fake().telegram_calls(), Vec::<Value>::new());
}

#[tokio::test]
async fn answers_the_apps_telegram_refusal_with_400_and_its_message() {
    let f = fixture().await;
    *f.fake().telegram_refusal.lock().unwrap() = Some("Telegram refused that token.".into());
    let r = f
        .post("/v1/telegram/token", json!({"token": "123:abc"}))
        .await;
    assert_eq!(
        (r.status, r.json),
        (400, json!({"error": "Telegram refused that token."}))
    );
    let pair = f.post("/v1/telegram/pair", json!({})).await;
    assert_eq!(
        (pair.status, pair.json),
        (400, json!({"error": "Telegram refused that token."}))
    );
}

#[tokio::test]
async fn answers_a_failed_token_change_with_500_and_its_text() {
    let f = fixture().await;
    *f.fake().token_failure.lock().unwrap() = Some("the keyring broke".into());
    let r = f
        .post("/v1/telegram/token", json!({"token": "123:abc"}))
        .await;
    assert_eq!(
        (r.status, r.json),
        (500, json!({"error": "the keyring broke"}))
    );
}

#[tokio::test]
async fn pair_returns_the_code() {
    let f = fixture().await;
    let r = f.post("/v1/telegram/pair", json!({})).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.json,
        json!({"code": "123456", "bot": "turbo_bot", "expiresAt": 1_700_000_600_000_i64})
    );
    // no body at all, or one that isn't JSON: the pairing never reads it
    let bare = f
        .call(
            "/v1/telegram/pair",
            Call {
                method: Some("POST"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(bare.status, 200);
    let odd = f
        .call(
            "/v1/telegram/pair",
            Call {
                method: Some("POST"),
                body: Some("{nope".into()),
                content_type: Some("text/plain"),
                ..Call::default()
            },
        )
        .await;
    assert_eq!(odd.status, 200);
}

#[tokio::test]
async fn knows_only_its_own_telegram_routes_and_methods() {
    let f = fixture().await;
    for res in [
        f.get("/v1/telegram/nope").await,
        f.get("/v1/telegram/token").await,
        f.post("/v1/telegram", json!({})).await,
        f.post("/v1/telegram/nope", json!({})).await,
    ] {
        assert_eq!((res.status, res.json), (404, json!({"error": "not found"})));
    }
    assert_eq!(f.fake().telegram_calls(), Vec::<Value>::new());
}

#[tokio::test]
async fn never_echoes_the_telegram_token() {
    let f = fixture().await;
    let secret = "987654321:SECRET-token-value";
    let mut seen = vec![
        f.post("/v1/telegram/token", json!({"token": secret})).await,
        f.get("/v1/telegram").await,
        f.post("/v1/telegram/token", json!({"token": 5})).await,
        f.post("/v1/telegram/chat", json!({"chatId": 7})).await,
        f.post("/v1/telegram/pair", json!({})).await,
    ];
    *f.fake().telegram_refusal.lock().unwrap() = Some("nope".into());
    seen.push(f.post("/v1/telegram/token", json!({"token": secret})).await);
    for r in seen {
        assert!(!r.json.to_string().contains("SECRET"), "{}", r.json);
    }
}

#[tokio::test]
async fn the_telegram_routes_need_the_token() {
    let f = fixture().await;
    for (method, path) in [
        ("GET", "/v1/telegram"),
        ("POST", "/v1/telegram/token"),
        ("POST", "/v1/telegram/pair"),
    ] {
        let res = f
            .call(
                path,
                Call {
                    method: Some(method),
                    token: Some(None),
                    body: (method == "POST").then(|| "{}".into()),
                    ..Call::default()
                },
            )
            .await;
        assert_eq!(
            (res.status, res.json),
            (403, json!({"error": "token"})),
            "{path}"
        );
    }
    assert_eq!(f.fake().telegram_calls(), Vec::<Value>::new());
}

// --- events ---

#[tokio::test]
async fn streams_a_jobs_events_as_lines_the_job_first_and_the_end_last_then_closes() {
    let f = fixture().await;
    let job = f.fake().add("j", JobState::Queued);
    let stream = f.follow("/v1/jobs/j/events").await;
    assert_eq!(stream.status, 200);
    assert_eq!(
        header(&stream.headers, "content-type"),
        Some("application/x-ndjson; charset=utf-8")
    );
    assert_eq!(header(&stream.headers, "cache-control"), Some("no-store"));
    assert_eq!(header(&stream.headers, "access-control-allow-origin"), None);
    stream.wait_for(1).await;
    job.start();
    job.file(std::path::Path::new("a.zip"), None);
    job.end(JobOutcome::done());
    let stream = stream.closed().await;
    assert_eq!(stream.types(), ["job", "state", "file", "state", "end"]);
    let lines = stream.lines();
    assert!(lines.iter().all(|l| l["jobId"] == "j"));
    assert_eq!(lines[0]["job"]["state"], "queued");
    assert_eq!(lines[4]["job"]["state"], "done");
    assert_eq!(f.fake().live_listeners(), 0);
    // one JSON text per line, each ended by a line feed
    let text = stream.text.lock().unwrap().clone();
    assert!(text.ends_with('\n'));
    assert_eq!(text.matches('\n').count(), 5);
}

#[tokio::test]
async fn answers_an_ended_jobs_events_at_once() {
    let f = fixture().await;
    f.fake().add("j", JobState::Failed);
    let stream = f.follow("/v1/jobs/j/events").await.closed().await;
    assert_eq!(stream.types(), ["job", "end"]);
    let lines = stream.lines();
    assert_eq!(lines[0]["job"], lines[1]["job"]);
    assert_eq!(lines[1]["job"]["state"], "failed");
    assert_eq!(lines[1]["jobId"], "j");
    assert_eq!(f.fake().live_listeners(), 0);
    // TS `streamEvents` writes these two lines itself: `{ type, jobId, job }`, in that order
    let text = stream.text.lock().unwrap().clone();
    let mut sent = text.split_terminator('\n');
    let first = sent.next().unwrap();
    let job = first
        .strip_prefix(r#"{"type":"job","jobId":"j","job":"#)
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or_else(|| panic!("{first}"));
    assert_eq!(serde_json::from_str::<Value>(job).unwrap(), lines[0]["job"]);
    assert_eq!(
        sent.next(),
        Some(format!(r#"{{"type":"end","jobId":"j","job":{job}}}"#).as_str())
    );
    assert_eq!(sent.next(), None);
}

#[tokio::test]
async fn lets_go_of_a_follower_that_hangs_up() {
    let f = fixture().await;
    let job = f.fake().add("j", JobState::Running);
    let stream = f.follow("/v1/jobs/j/events").await;
    stream.wait_for(1).await;
    assert_eq!(f.fake().live_listeners(), 1);
    stream.destroy();
    until(|| f.fake().live_listeners() == 0).await;
    assert_eq!(f.fake().live_listeners(), 0);
    job.warn("still fine");
}

#[tokio::test]
async fn closes_open_event_streams_when_the_bridge_closes() {
    let mut f = fixture().await;
    f.fake().add("j", JobState::Running);
    let stream = f.follow("/v1/jobs/j/events").await;
    stream.wait_for(1).await;
    f.server.close().await;
    let stream = stream.closed().await;
    assert_eq!(stream.types(), ["job"]);
    until(|| f.fake().live_listeners() == 0).await;
    assert_eq!(f.fake().live_listeners(), 0);
}

/// A post list reads nothing until someone follows it: opening its events is that follow.
#[tokio::test]
async fn opening_a_jobs_events_is_the_follow_a_post_list_waits_for() {
    let f = fixture().await;
    let job = f.fake().add("j", JobState::Running);
    let followed = tokio::spawn(job.followed());
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!followed.is_finished());
    let stream = f.follow("/v1/jobs/j/events").await;
    tokio::time::timeout(Duration::from_secs(5), followed)
        .await
        .expect("the follow wasn't heard")
        .unwrap();
    stream.wait_for(1).await;
    assert_eq!(job.followers(), 1);
}

#[tokio::test]
async fn streams_a_kind_change_a_warning_and_a_post_as_they_come() {
    let f = fixture().await;
    let job = f.fake().add("j", JobState::Running);
    let stream = f.follow("/v1/jobs/j/events").await;
    stream.wait_for(1).await;
    job.set_kind(JobKind::Media);
    job.warn("Ünïcode ✓ 𝄞");
    stream.wait_for(3).await;
    let lines = stream.lines();
    assert_eq!(lines[1]["type"], "job");
    assert_eq!(lines[1]["job"]["kind"], "media");
    assert_eq!(
        lines[2],
        json!({"type": "warning", "jobId": "j", "message": "Ünïcode ✓ 𝄞"})
    );
    job.cancel();
    job.end(JobOutcome::cancelled());
    let stream = stream.closed().await;
    assert_eq!(stream.types().last().unwrap(), "end");
}

/// A whole speed goes out as JS writes it, in a job's answer and in its events alike, however large.
#[tokio::test]
async fn writes_a_whole_speed_as_javascript_does() {
    let f = fixture().await;
    let job = f.fake().add("j", JobState::Running);
    let stream = f.follow("/v1/jobs/j/events").await;
    stream.wait_for(1).await;
    job.progress(JobProgress {
        done: 1,
        speed: Some(7.0),
        ..JobProgress::default()
    });
    stream.wait_for(2).await;
    assert!(
        stream.text.lock().unwrap().contains("\"speed\":7}"),
        "{}",
        stream.text.lock().unwrap()
    );
    let text = f
        .request("/v1/jobs/j", &Call::default())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("\"speed\":7}"), "{text}");
    f.fake()
        .add("big", JobState::Running)
        .progress(JobProgress {
            done: 1,
            speed: Some(2f64.powi(66)),
            ..JobProgress::default()
        });
    let big = f.get("/v1/jobs/big").await;
    assert_eq!(big.status, 200);
    assert_eq!(big.json["job"]["progress"]["speed"], 2f64.powi(66));
    assert_eq!(f.get("/v1/jobs").await.status, 200);
}
