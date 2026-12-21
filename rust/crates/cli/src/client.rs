//! A client for the app's local jobs API (TS `cli/client.ts`): every call answers an [`ApiError`] on failure, with
//! the TS texts. Plain HTTP to 127.0.0.1, never through a proxy; no time limit but the ping's, so an event stream
//! lasts as long as its job.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use turbodl_core::api::{ApiInfo, InstagramLoginResult, ListRequest};
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::model::{Job, JobRequest};
use turbodl_core::telegram::types::TelegramStatus;

use crate::discover::Connection;
use crate::wire::{EventLine, ListedJob, Received};

/// What a call that couldn't reach the app says.
pub const LOST: &str = "Lost the connection to TurboDL.";
const REFUSED_KEY: &str = "TurboDL refused the key in api.json.";
/// How long a ping waits for the app's answer.
const PING_TIMEOUT: Duration = Duration::from_secs(2);

/// A pairing the app started: the code to send the bot, when it stops being valid (the app's clock), and the bot's
/// @name once the app knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramPairingAnswer {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<String>,
    pub expires_at: i64,
}

/// A failed API call; status 0 means the connection itself failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl ApiError {
    fn lost() -> Self {
        Self {
            status: 0,
            message: LOST.into(),
        }
    }

    /// A refusal: 403 is the key; anything else says the body's `error`, or the status.
    pub fn from_answer(status: u16, body: &Value) -> Self {
        let message = if status == 403 {
            REFUSED_KEY.to_string()
        } else {
            match body.get("error") {
                Some(Value::String(error)) => error.clone(),
                _ => format!("TurboDL answered {status}."),
            }
        };
        Self { status, message }
    }
}

/// JS `encodeURIComponent`: everything but letters, digits and `-_.!~*'()`.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn component(id: &str) -> String {
    utf8_percent_encode(id, COMPONENT).to_string()
}

/// A plain HTTP client, never through a proxy; None when it can't be built (the calls then answer as if the app
/// were unreachable).
fn http_client(timeout: Option<Duration>) -> Option<reqwest::Client> {
    // Node's `http.request` follows no redirect: a 3xx is the answer
    turbodl_core::net::build_local_client(|| {
        let builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        match timeout {
            Some(timeout) => builder.timeout(timeout),
            None => builder,
        }
    })
    .ok()
}

fn is_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// A client for the local jobs API.
#[derive(Clone)]
pub struct ApiClient {
    http: Option<reqwest::Client>,
    c: Connection,
}

impl ApiClient {
    pub fn new(c: Connection) -> Self {
        Self {
            http: http_client(None),
            c,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.c.port)
    }

    /// The status and the body.
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<(u16, Vec<u8>), ApiError> {
        let http = self.http.as_ref().ok_or_else(ApiError::lost)?;
        let mut req = http
            .request(method, self.url(path))
            .bearer_auth(&self.c.token);
        if let Some(body) = body {
            let payload = serde_json::to_vec(body).map_err(|_| ApiError::lost())?;
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(payload);
        }
        let res = req.send().await.map_err(|_| ApiError::lost())?;
        let status = res.status().as_u16();
        let bytes = res.bytes().await.map_err(|_| ApiError::lost())?;
        Ok((status, bytes.to_vec()))
    }

    /// The field `key` of a 2xx answer (the whole body without a key); anything else is the API's refusal.
    async fn ok<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&(impl Serialize + ?Sized)>,
        key: Option<&str>,
    ) -> Result<T, ApiError> {
        let (status, body) = self.request(method, path, body).await?;
        if !is_ok(status) {
            return Err(refusal(status, &body));
        }
        read(status, &body, key)
    }

    /// A job, or None when the app doesn't know it.
    async fn job_or_none(
        &self,
        method: Method,
        path: &str,
    ) -> Result<Option<Received<Job>>, ApiError> {
        let (status, body) = self.request(method, path, None::<&()>).await?;
        if status == 404 {
            return Ok(None);
        }
        if !is_ok(status) {
            return Err(refusal(status, &body));
        }
        read(status, &body, Some("job")).map(Some)
    }

    /// GET /v1/info
    pub async fn info(&self) -> Result<ApiInfo, ApiError> {
        self.ok(Method::GET, "/v1/info", None::<&()>, None).await
    }

    /// Starts a job; a refused request answers the API's own message.
    pub async fn create_job(&self, request: &JobRequest) -> Result<Received<Job>, ApiError> {
        self.ok(Method::POST, "/v1/jobs", Some(request), Some("job"))
            .await
    }

    /// All jobs the app knows about, newest first, each by the fields the job list shows.
    pub async fn jobs(&self) -> Result<Vec<ListedJob>, ApiError> {
        self.ok(Method::GET, "/v1/jobs", None::<&()>, Some("jobs"))
            .await
    }

    /// One job, or None when it is unknown.
    pub async fn job(&self, id: &str) -> Result<Option<Received<Job>>, ApiError> {
        self.job_or_none(Method::GET, &format!("/v1/jobs/{}", component(id)))
            .await
    }

    /// Cancels a job; None when it is unknown.
    pub async fn cancel(&self, id: &str) -> Result<Option<Received<Job>>, ApiError> {
        self.job_or_none(Method::POST, &format!("/v1/jobs/{}/cancel", component(id)))
            .await
    }

    /// The job's events: the job as it is, then every event until its end.
    pub async fn events(&self, id: &str) -> Result<EventStream, ApiError> {
        let path = format!("/v1/jobs/{}/events", component(id));
        let http = self.http.as_ref().ok_or_else(ApiError::lost)?;
        let res = http
            .get(self.url(&path))
            .bearer_auth(&self.c.token)
            .send()
            .await
            .map_err(|_| ApiError::lost())?;
        if res.status() != StatusCode::OK {
            let status = res.status().as_u16();
            let bytes = res.bytes().await.unwrap_or_default();
            return Err(refusal(status, &bytes));
        }
        Ok(EventStream {
            chunks: res.bytes_stream().boxed(),
            buffer: Vec::new(),
            done: false,
        })
    }

    /// Starts the app's profile list; a refused list answers the API's own message (409: another one is
    /// unfinished).
    pub async fn start_list(
        &self,
        request: &ListRequest,
    ) -> Result<Option<Received<ProfileListView>>, ApiError> {
        self.ok(Method::POST, "/v1/lists", Some(request), Some("list"))
            .await
    }

    /// The app's profile list, or None when there is none.
    pub async fn current_list(&self) -> Result<Option<Received<ProfileListView>>, ApiError> {
        self.ok(Method::GET, "/v1/lists/current", None::<&()>, Some("list"))
            .await
    }

    /// Stops the profile list; answers it once it stopped (None when there is none).
    pub async fn stop_list(&self) -> Result<Option<Received<ProfileListView>>, ApiError> {
        let empty = serde_json::json!({});
        self.ok(
            Method::POST,
            "/v1/lists/current/stop",
            Some(&empty),
            Some("list"),
        )
        .await
    }

    /// The Telegram bot's status (never its token).
    pub async fn telegram(&self) -> Result<Received<TelegramStatus>, ApiError> {
        self.ok(Method::GET, "/v1/telegram", None::<&()>, Some("telegram"))
            .await
    }

    /// Sets the bot token (None forgets it); a refused one answers the app's message. Answers the status.
    pub async fn set_telegram_token(
        &self,
        token: Option<&str>,
    ) -> Result<Received<TelegramStatus>, ApiError> {
        let body = serde_json::json!({ "token": token });
        self.ok(
            Method::POST,
            "/v1/telegram/token",
            Some(&body),
            Some("telegram"),
        )
        .await
    }

    /// Binds the bot to a chat (None unbinds it). Answers the status.
    pub async fn set_telegram_chat(
        &self,
        chat_id: Option<u64>,
    ) -> Result<Received<TelegramStatus>, ApiError> {
        let body = serde_json::json!({ "chatId": chat_id });
        self.ok(
            Method::POST,
            "/v1/telegram/chat",
            Some(&body),
            Some("telegram"),
        )
        .await
    }

    /// Turns the bot on or off. Answers the status.
    pub async fn set_telegram_enabled(
        &self,
        enabled: bool,
    ) -> Result<Received<TelegramStatus>, ApiError> {
        let body = serde_json::json!({ "enabled": enabled });
        self.ok(
            Method::POST,
            "/v1/telegram/enabled",
            Some(&body),
            Some("telegram"),
        )
        .await
    }

    /// Starts a pairing: the code to send the bot, and the bot's name once it is known.
    pub async fn pair_telegram(&self) -> Result<TelegramPairingAnswer, ApiError> {
        let empty = serde_json::json!({});
        self.ok(Method::POST, "/v1/telegram/pair", Some(&empty), None)
            .await
    }

    /// Opens Instagram's sign-in in the app and answers the outcome.
    pub async fn instagram_login(&self) -> Result<InstagramLoginResult, ApiError> {
        let empty = serde_json::json!({});
        self.ok(Method::POST, "/v1/instagram/login", Some(&empty), None)
            .await
    }

    /// One profile as its own page shows it, or why it can't: the app's answer as it wrote it. `typed` is sent as
    /// it is (a name, an `@name` or a profile link): the app reads the name out of it, and refuses (400) anything
    /// else.
    pub async fn instagram_profile(&self, typed: &str) -> Result<Received<ProfileInfo>, ApiError> {
        let path = format!("/v1/instagram/profiles/{}", component(typed));
        self.ok(Method::GET, &path, None::<&()>, None).await
    }

    /// Signs the app out of Instagram.
    pub async fn instagram_logout(&self) -> Result<(), ApiError> {
        let empty = serde_json::json!({});
        let (status, body) = self
            .request(Method::POST, "/v1/instagram/logout", Some(&empty))
            .await?;
        if is_ok(status) {
            Ok(())
        } else {
            Err(refusal(status, &body))
        }
    }
}

/// A refused call's error, from its body (JSON, or not).
fn refusal(status: u16, body: &[u8]) -> ApiError {
    ApiError::from_answer(status, &serde_json::from_slice(body).unwrap_or(Value::Null))
}

/// A 2xx answer's field `key` (its whole body without a key) as `T`, read from the app's own text so `--json` can
/// pass it on; a missing field is `null`. One of another shape is not the API this client knows.
fn read<T: DeserializeOwned>(status: u16, body: &[u8], key: Option<&str>) -> Result<T, ApiError> {
    let unknown = || ApiError {
        status,
        message: format!("TurboDL answered {status}."),
    };
    let Some(key) = key else {
        return serde_json::from_slice(body).map_err(|_| unknown());
    };
    let fields: HashMap<String, Box<RawValue>> =
        serde_json::from_slice(body).map_err(|_| unknown())?;
    let text = fields.get(key).map_or("null", |raw| raw.get());
    serde_json::from_str(text).map_err(|_| unknown())
}

/// A job's event stream, one JSON line at a time; it simply ends when the stream closes, whether at `end` or cut.
pub struct EventStream {
    chunks: BoxStream<'static, reqwest::Result<bytes::Bytes>>,
    buffer: Vec<u8>,
    done: bool,
}

impl EventStream {
    /// The next line; None once the stream closed (a last line it cut is dropped); an error for a line that isn't
    /// JSON (a bad line from the app is not this client's to hide).
    pub async fn next(&mut self) -> Result<Option<EventLine>, String> {
        loop {
            if let Some(at) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=at).collect();
                // the line is whole here, so a character a chunk cut in two is whole again
                let text = String::from_utf8_lossy(&line[..at]);
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                return EventLine::parse(text)
                    .map(Some)
                    .map_err(|err| err.to_string());
            }
            if self.done {
                return Ok(None);
            }
            match self.chunks.next().await {
                Some(Ok(chunk)) => self.buffer.extend_from_slice(&chunk),
                Some(Err(_)) | None => self.done = true,
            }
        }
    }
}

/// Asks whether the app answers, with one client for every ask (the command asks every 250 ms while it waits).
pub struct Pinger(Option<reqwest::Client>);

impl Pinger {
    pub fn new() -> Self {
        Self(http_client(Some(PING_TIMEOUT)))
    }

    /// `GET /v1/info` answered 200 within 2 s.
    pub async fn ping(&self, c: &Connection) -> bool {
        let Some(http) = &self.0 else {
            return false;
        };
        let url = format!("http://127.0.0.1:{}/v1/info", c.port);
        let res = http.get(url).bearer_auth(&c.token).send().await;
        matches!(res, Ok(res) if res.status() == StatusCode::OK)
    }
}

impl Default for Pinger {
    fn default() -> Self {
        Self::new()
    }
}

/// `GET /v1/info` answered 200 within 2 s (one ask).
pub async fn ping(c: &Connection) -> bool {
    Pinger::new().ping(c).await
}
