//! The local jobs API on the bridge (port of `api-routes.ts`: `handleApi`, `streamEvents`, `handleLists`, and the
//! token check of `bridge-server.ts`). The bridge sends a request here once its Host, token and Origin were checked.
//!
//! - Every answer is JSON with `Cache-Control: no-store` and no CORS headers; an error is `{"error": text}`.
//! - A request is read by hand ([`parse_job_request`], [`parse_list_request`]) before the app sees it.
//! - A job's events are a stream of JSON lines: the job as it is, then every event after it with nothing missed,
//!   until its end. A client that hangs up, or the bridge closing, lets go of the job.
//! - The lines wait for their reader in memory, without a bound, as Node's unchecked `res.write` lets them: one
//!   job's events per open stream (progress at most every 250 ms, a post list's posts up to its limit). A client
//!   that keeps its connection open and never reads never takes its `end` either, so it holds the follow, and a post
//!   list counts as followed, until it hangs up or the bridge closes, as in the TS.
//! - The Telegram routes (`handle_telegram`, TS `handleTelegram`): the status, the token, the chat, on and off, and a
//!   pairing code. Nothing there ever answers with the token.
//! - An answer the app's values can't be written as fails with 500 (the bridge's answer), not a 200 of `null`.
//!
//! Bodies serde_json can't read where `JSON.parse` can answer `"json"`, where the TS reads on: a number past f64
//! (`1e400`, JS `Infinity`), a lone surrogate escape (`"\ud800"`), and nesting deeper than 128 levels.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{is_json_body, read_body};
use crate::api::{ApiInfo, InstagramLoginResult, ParsedListRequest};
use crate::api::{parse_job_request, parse_list_request};
use crate::filename::decode_uri_component;
use crate::instagram::options::profile_name;
use crate::instagram::profile_info::ProfileInfo;
use crate::instagram::profile_list::ProfileListView;
use crate::instagram::texts::not_a_profile;
use crate::jobs::job_record::{JobListener, Unsubscribe};
use crate::jobs::model::{Job, JobEvent, JobEventBody, JobRequest};
use crate::jobs::profile_lists::UNFINISHED;
use crate::telegram::types::{
    CHAT_ID_PROBLEM, TelegramPairResult, TelegramStatus, TokenChangeError, chat_id_problem,
};

/// What the bridge needs from the app to serve the jobs API (TS `ApiHandlers`). An `Err` from a call that has no
/// refusal of its own answers 500 with its text, as a TS handler that throws.
#[async_trait]
pub trait ApiHandlers: Send + Sync {
    /// The token clients must send; an empty one lets nobody in.
    fn token(&self) -> String;
    async fn info(&self) -> ApiInfo;
    fn create_job(&self, request: JobRequest) -> Job;
    /// Newest first.
    fn jobs(&self) -> Vec<Job>;
    fn job(&self, id: &str) -> Option<Job>;
    /// The job right after the cancel; None: no such job.
    fn cancel_job(&self, id: &str) -> Option<Job>;
    /// The job as it is now and every event after it, from one moment, with nothing missed or told twice; None: no
    /// such job.
    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)>;
    /// The app's sign-in window; answers once it is closed.
    async fn instagram_login(&self) -> Result<InstagramLoginResult, String>;
    async fn instagram_logout(&self) -> Result<(), String>;
    /// One profile as its own page shows it, read once without touching the screen's page; `username` is a name
    /// already checked and lowercased.
    async fn instagram_profile(&self, username: String) -> ProfileInfo;
    /// The profile list, or None when there is none.
    fn list(&self) -> Option<ProfileListView>;
    /// Starts the list; `Err(UNFINISHED)` while another is unfinished, or the app's other refusal.
    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String>;
    /// Done once the list has stopped.
    async fn stop_list(&self);
    async fn continue_list(&self) -> Result<(), String>;
    async fn close_list(&self) -> Result<(), String>;
    /// The Telegram bot's status; never the token.
    fn telegram_status(&self) -> TelegramStatus;
    /// Saves the bot token (None removes it); a refusal answers 400, a failure 500.
    async fn telegram_set_token(&self, token: Option<String>) -> Result<(), TokenChangeError>;
    /// Binds the chat (None unbinds it); the id was checked already.
    async fn telegram_set_chat(&self, chat_id: Option<i64>) -> Result<(), String>;
    async fn telegram_set_enabled(&self, enabled: bool) -> Result<(), String>;
    /// A pairing code, or why not.
    async fn telegram_pair(&self) -> TelegramPairResult;
}

/// The API's routes: /v1/info, /v1/jobs…, /v1/lists…, /v1/instagram/…, /v1/telegram…
pub(super) fn is_api_path(p: &str) -> bool {
    p == "/v1/info"
        || p == "/v1/jobs"
        || p.starts_with("/v1/jobs/")
        || is_lists_path(p)
        || p.starts_with("/v1/instagram/")
        || p == "/v1/telegram"
        || p.starts_with("/v1/telegram/")
}

fn is_lists_path(p: &str) -> bool {
    p == "/v1/lists" || p.starts_with("/v1/lists/")
}

/// The methods the API answers on a path: only the lists routes take DELETE.
pub(super) fn is_api_method(method: &Method, p: &str) -> bool {
    *method == Method::GET
        || *method == Method::POST
        || (*method == Method::DELETE && is_lists_path(p))
}

/// True when the Authorization header is `Bearer <token>`, compared in constant time; an empty token is never right.
pub(super) fn has_token(header: Option<&HeaderValue>, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let given = header.map(HeaderValue::as_bytes).unwrap_or_default();
    let wanted = format!("Bearer {token}");
    let wanted = wanted.as_bytes();
    if given.len() != wanted.len() {
        return false;
    }
    let differs = given
        .iter()
        .zip(wanted)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    std::hint::black_box(differs) == 0
}

static JOB_ROUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/v1/jobs/([^/]+)(/events|/cancel)?$").expect("job route regex"));
static PROFILE_ROUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/v1/instagram/profiles/([^/]*)$").expect("profile route regex"));

/// A route's answer; an `Err` answers 500 with its text (the bridge's own answer, as a TS handler that throws).
type Answer = Result<Response, String>;

fn respond(status: StatusCode, bytes: Vec<u8>) -> Response {
    let mut res = Response::new(Body::from(bytes));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// The app's value as the answer; one that can't be written as JSON fails the request (500), never a 200 of `null`.
fn send_json(status: StatusCode, body: &impl Serialize) -> Answer {
    let bytes = serde_json::to_vec(body).map_err(|err| err.to_string())?;
    Ok(respond(status, bytes))
}

/// `{key: value}`, as the TS `{ job }`, `{ jobs }`, `{ list }`.
fn send_field(status: StatusCode, key: &str, value: &impl Serialize) -> Answer {
    let value = serde_json::to_value(value).map_err(|err| err.to_string())?;
    send_json(status, &json!({ key: value }))
}

fn error(status: StatusCode, text: &str) -> Response {
    respond(status, json!({ "error": text }).to_string().into_bytes())
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not found")
}

/// The JSON a POST carries, or the answer that refuses it.
async fn read_json(req: Request) -> Result<Value, Response> {
    if !is_json_body(&req) {
        return Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "content-type"));
    }
    let Some(text) = read_body(req.into_body()).await else {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "too large"));
    };
    serde_json::from_str(&text).map_err(|_| error(StatusCode::BAD_REQUEST, "json"))
}

/// Answers an API request whose token and Origin were already checked; an `Err` answers 500 with its text.
pub(super) async fn handle_api(req: Request, path: &str, api: Arc<dyn ApiHandlers>) -> Answer {
    let get = req.method() == Method::GET;
    let post = req.method() == Method::POST;
    if get && path == "/v1/info" {
        return send_json(StatusCode::OK, &api.info().await);
    }
    if path == "/v1/jobs" {
        if get {
            return send_field(StatusCode::OK, "jobs", &api.jobs());
        }
        if post {
            let json = match read_json(req).await {
                Ok(json) => json,
                Err(refused) => return Ok(refused),
            };
            return match parse_job_request(&json) {
                Err(field) => Ok(error(StatusCode::BAD_REQUEST, &field)),
                Ok(request) => send_field(StatusCode::CREATED, "job", &api.create_job(request)),
            };
        }
    }
    if let Some(route) = JOB_ROUTE.captures(path) {
        let Some(id) = decode_uri_component(&route[1]) else {
            return Ok(not_found());
        };
        let action = route.get(2).map(|m| m.as_str());
        let job = |job: Option<Job>| match job {
            Some(job) => send_field(StatusCode::OK, "job", &job),
            None => Ok(not_found()),
        };
        match action {
            None if get => return job(api.job(&id)),
            Some("/events") if get => return stream_events(id, api.as_ref()),
            Some("/cancel") if post => return job(api.cancel_job(&id)),
            _ => {}
        }
    }
    if path.starts_with("/v1/lists") {
        return handle_lists(req, path, api.as_ref()).await;
    }
    if post && path == "/v1/instagram/login" {
        let account = api.instagram_login().await?;
        return send_json(StatusCode::OK, &account);
    }
    if post && path == "/v1/instagram/logout" {
        api.instagram_logout().await?;
        return send_json(StatusCode::OK, &json!({ "signedIn": false }));
    }
    if get && let Some(route) = PROFILE_ROUTE.captures(path) {
        // a name, an @name or a profile link, as a list takes them; the one place a client's text becomes a name
        let typed = decode_uri_component(&route[1]);
        return match typed.as_deref().and_then(profile_name) {
            Some(username) => send_json(StatusCode::OK, &api.instagram_profile(username).await),
            None => {
                let typed = typed.as_deref().unwrap_or(&route[1]);
                Ok(error(StatusCode::BAD_REQUEST, &not_a_profile(typed)))
            }
        };
    }
    if path == "/v1/telegram" || path.starts_with("/v1/telegram/") {
        return handle_telegram(req, path, api.as_ref()).await;
    }
    Ok(not_found())
}

/// The Telegram routes: the status, the token, the chat, on and off, and a pairing code. Nothing here ever answers
/// with the token.
async fn handle_telegram(req: Request, path: &str, api: &dyn ApiHandlers) -> Answer {
    let status =
        |api: &dyn ApiHandlers| send_field(StatusCode::OK, "telegram", &api.telegram_status());
    if req.method() == Method::GET && path == "/v1/telegram" {
        return status(api);
    }
    if req.method() != Method::POST {
        return Ok(not_found());
    }
    if path == "/v1/telegram/pair" {
        return match api.telegram_pair().await {
            TelegramPairResult::Refused { error: refused } => {
                Ok(error(StatusCode::BAD_REQUEST, &refused))
            }
            TelegramPairResult::Paired { bot, pairing } => {
                let mut body = json!({ "code": pairing.code });
                // TS `bot: undefined` is left out of the JSON
                if let Some(bot) = bot {
                    body["bot"] = json!(bot);
                }
                body["expiresAt"] = json!(pairing.expires_at);
                send_json(StatusCode::OK, &body)
            }
        };
    }
    if !matches!(
        path,
        "/v1/telegram/token" | "/v1/telegram/chat" | "/v1/telegram/enabled"
    ) {
        return Ok(not_found());
    }
    let json = match read_json(req).await {
        Ok(json) => json,
        Err(refused) => return Ok(refused),
    };
    let Some(body) = json.as_object() else {
        return Ok(error(StatusCode::BAD_REQUEST, "body"));
    };
    let result = match path {
        "/v1/telegram/token" => {
            let token = match body.get("token") {
                Some(Value::Null) => None,
                Some(Value::String(token)) => Some(token.clone()),
                _ => return Ok(error(StatusCode::BAD_REQUEST, "token")),
            };
            match api.telegram_set_token(token).await {
                Ok(()) => Ok(()),
                Err(TokenChangeError::Refused(refused)) => Err(refused),
                // TS: the handler throws, and the bridge answers 500 with its message
                Err(TokenChangeError::Failed(failed)) => return Err(failed),
            }
        }
        "/v1/telegram/chat" => {
            let chat_id = match body.get("chatId") {
                Some(Value::Null) => None,
                // TS `chatIdProblem(undefined)`
                None => return Ok(error(StatusCode::BAD_REQUEST, CHAT_ID_PROBLEM)),
                Some(value) => {
                    if let Some(problem) = chat_id_problem(value) {
                        return Ok(error(StatusCode::BAD_REQUEST, problem));
                    }
                    // a whole number in 1..=2^53-1, maybe written as `1e3` or `42.0`
                    Some(
                        value
                            .as_i64()
                            .unwrap_or_else(|| value.as_f64().unwrap_or(0.0) as i64),
                    )
                }
            };
            api.telegram_set_chat(chat_id).await
        }
        _ => match body.get("enabled") {
            Some(Value::Bool(enabled)) => api.telegram_set_enabled(*enabled).await,
            _ => return Ok(error(StatusCode::BAD_REQUEST, "enabled")),
        },
    };
    match result {
        Ok(()) => status(api),
        Err(refused) => Ok(error(StatusCode::BAD_REQUEST, &refused)),
    }
}

/// The list routes: start it, read it, stop it, continue it, close it.
async fn handle_lists(req: Request, path: &str, api: &dyn ApiHandlers) -> Answer {
    let method = req.method().clone();
    let list = |status: StatusCode, api: &dyn ApiHandlers| send_field(status, "list", &api.list());
    if path == "/v1/lists" && method == Method::POST {
        let json = match read_json(req).await {
            Ok(json) => json,
            Err(refused) => return Ok(refused),
        };
        let request = match parse_list_request(&json) {
            Ok(request) => request,
            Err(field) => return Ok(error(StatusCode::BAD_REQUEST, &field)),
        };
        return match api.start_list(request).await {
            Ok(()) => list(StatusCode::CREATED, api),
            Err(refused) if refused == UNFINISHED => Ok(error(StatusCode::CONFLICT, &refused)),
            Err(refused) => Ok(error(StatusCode::BAD_REQUEST, &refused)),
        };
    }
    let none = || send_json(StatusCode::OK, &json!({ "list": null }));
    match (path, method) {
        ("/v1/lists/current", Method::GET) => list(StatusCode::OK, api),
        ("/v1/lists/current/stop", Method::POST) => {
            api.stop_list().await;
            list(StatusCode::OK, api)
        }
        ("/v1/lists/current/continue", Method::POST) => match api.continue_list().await {
            Ok(()) => list(StatusCode::OK, api),
            Err(refused) => Ok(error(StatusCode::CONFLICT, &refused)),
        },
        ("/v1/lists/current", Method::DELETE) => {
            if api.list().is_none() {
                return none();
            }
            match api.close_list().await {
                Ok(()) => none(),
                Err(refused) => Ok(error(StatusCode::CONFLICT, &refused)),
            }
        }
        _ => Ok(not_found()),
    }
}

/// Lets go of a job's events when dropped: by the stream at the job's end, or with the stream when the client hangs
/// up or the bridge closes.
struct Following(Option<Unsubscribe>);

impl Drop for Following {
    fn drop(&mut self) {
        if let Some(unsubscribe) = self.0.take() {
            unsubscribe.unsubscribe();
        }
    }
}

/// An event as its line; one that can't be written as JSON is an error, which ends the stream.
fn line(event: &impl Serialize) -> Result<Bytes, String> {
    let mut text = serde_json::to_string(event).map_err(|err| err.to_string())?;
    text.push('\n');
    Ok(Bytes::from(text))
}

/// The lines `streamEvents` writes itself (the job as it is, and the end of a job that already ended): TS
/// `{ type, jobId, job }`, in that order. The record's own events are `{ ...body, jobId }`.
#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "jobId")]
    job_id: &'a str,
    job: &'a Job,
}

/// Streams a job's events, one JSON line each: the job as it is first, then every event until its end, then closes.
/// An ended job gets its end at once. A first line that can't be written answers 500 before the stream starts.
fn stream_events(id: String, api: &dyn ApiHandlers) -> Answer {
    let (tx, rx) = mpsc::unbounded_channel::<JobEvent>();
    let listener: JobListener = Arc::new(move |event: &JobEvent| {
        let _ = tx.send(event.clone());
    });
    let Some((job, unsubscribe)) = api.follow(&id, listener) else {
        return Ok(not_found());
    };
    let following = Following(Some(unsubscribe));
    let ended = job.state.is_ended();
    let first = line(&Snapshot {
        kind: "job",
        job_id: &id,
        job: &job,
    })?;
    let body = if ended {
        drop(following);
        let end = line(&Snapshot {
            kind: "end",
            job_id: &id,
            job: &job,
        })?;
        Body::from_stream(stream::iter([Ok::<_, String>(first), Ok(end)]))
    } else {
        let rest = stream::unfold(Some((rx, following)), |going| async move {
            let (mut rx, following) = going?;
            let event = rx.recv().await?;
            let line = line(&event);
            let going = if line.is_err() || matches!(event.body, JobEventBody::End { .. }) {
                drop(following);
                None
            } else {
                Some((rx, following))
            };
            Some((line, going))
        });
        Body::from_stream(stream::once(async { Ok(first) }).chain(rest))
    };
    let mut res = Response::new(body);
    let h = res.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_bearer_and_the_token_and_never_an_empty_token() {
        let header = |text: &'static str| Some(HeaderValue::from_static(text));
        assert!(has_token(header("Bearer abc").as_ref(), "abc"));
        for (given, token) in [
            (header("Bearer abd"), "abc"),
            (header("Bearer ab"), "abc"),
            (header("Bearer abcd"), "abc"),
            (header("bearer abc"), "abc"),
            (header("abc"), "abc"),
            (None, "abc"),
            // an app without a token lets nobody in, not even a client that sends none
            (header("Bearer "), ""),
            (header("Bearer"), ""),
            (None, ""),
        ] {
            assert!(!has_token(given.as_ref(), token), "{given:?} {token:?}");
        }
    }

    #[test]
    fn knows_the_apis_paths_and_methods() {
        for p in [
            "/v1/info",
            "/v1/jobs",
            "/v1/jobs/",
            "/v1/jobs/x/events",
            "/v1/lists",
            "/v1/lists/current",
            "/v1/instagram/login",
            "/v1/instagram/",
            "/v1/telegram",
            "/v1/telegram/pair",
        ] {
            assert!(is_api_path(p), "{p}");
        }
        for p in [
            "/v1/info/",
            "/v1/jobsx",
            "/v1/listsx",
            "/v1/instagram",
            "/v1/telegramx",
            "/v1/ping",
            "/v1/downloads",
        ] {
            assert!(!is_api_path(p), "{p}");
        }
        assert!(is_api_method(&Method::GET, "/v1/info"));
        assert!(is_api_method(&Method::POST, "/v1/jobs"));
        assert!(is_api_method(&Method::DELETE, "/v1/lists"));
        assert!(is_api_method(&Method::DELETE, "/v1/lists/current"));
        assert!(!is_api_method(&Method::DELETE, "/v1/jobs/x"));
        assert!(!is_api_method(&Method::PUT, "/v1/lists/current"));
        assert!(!is_api_method(&Method::OPTIONS, "/v1/jobs"));
        assert!(!is_api_method(&Method::HEAD, "/v1/info"));
    }

    /// A value serde can't write.
    struct Unwritable;

    impl Serialize for Unwritable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("can't be written"))
        }
    }

    #[test]
    fn fails_an_answer_it_cant_write_instead_of_sending_null() {
        assert_eq!(
            send_json(StatusCode::OK, &Unwritable).err().as_deref(),
            Some("can't be written")
        );
        assert_eq!(
            send_field(StatusCode::OK, "job", &Unwritable)
                .err()
                .as_deref(),
            Some("can't be written")
        );
        let ok = send_field(StatusCode::CREATED, "list", &None::<u8>).unwrap();
        assert_eq!(ok.status(), StatusCode::CREATED);
    }
}
