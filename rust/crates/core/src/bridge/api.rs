//! The local jobs API on the bridge (port of `api-routes.ts`: `handleApi`, `streamEvents`, `handleLists`, and the
//! token check of `bridge-server.ts`). The bridge sends a request here once its Host, token and Origin were checked.
//!
//! - Every answer is JSON with `Cache-Control: no-store` and no CORS headers; an error is `{"error": text}`.
//! - A request is read by hand ([`parse_job_request`], [`parse_list_request`]) before the app sees it.
//! - A job's events are a stream of JSON lines: the job as it is, then every event after it with nothing missed,
//!   until its end. A client that hangs up, or the bridge closing, lets go of the job.
//! - The Telegram routes answer 404 behind the token: the bot is postponed.
//!
//! Bodies serde_json can't read where `JSON.parse` can answer `"json"`, where the TS reads on: a number past f64
//! (`1e400`, JS `Infinity`), a lone surrogate escape (`"\ud800"`), and nesting deeper than 128 levels.

use std::convert::Infallible;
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
use crate::instagram::profile_list::ProfileListView;
use crate::jobs::job_record::{JobListener, Unsubscribe};
use crate::jobs::model::{Job, JobEvent, JobEventBody, JobRequest};
use crate::jobs::profile_lists::UNFINISHED;

/// What the bridge needs from the app to serve the jobs API (TS `ApiHandlers`, without Telegram for now). An `Err`
/// from a call that has no refusal of its own answers 500 with its text, as a TS handler that throws.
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
    /// The profile list, or None when there is none.
    fn list(&self) -> Option<ProfileListView>;
    /// Starts the list; `Err(UNFINISHED)` while another is unfinished, or the app's other refusal.
    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String>;
    /// Done once the list has stopped.
    async fn stop_list(&self);
    async fn continue_list(&self) -> Result<(), String>;
    async fn close_list(&self) -> Result<(), String>;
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

fn send_json(status: StatusCode, body: &impl Serialize) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"null".to_vec());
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

fn error(status: StatusCode, text: &str) -> Response {
    send_json(status, &json!({ "error": text }))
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
pub(super) async fn handle_api(
    req: Request,
    path: &str,
    api: Arc<dyn ApiHandlers>,
) -> Result<Response, String> {
    let get = req.method() == Method::GET;
    let post = req.method() == Method::POST;
    if get && path == "/v1/info" {
        return Ok(send_json(StatusCode::OK, &api.info().await));
    }
    if path == "/v1/jobs" {
        if get {
            return Ok(send_json(StatusCode::OK, &json!({ "jobs": api.jobs() })));
        }
        if post {
            let json = match read_json(req).await {
                Ok(json) => json,
                Err(refused) => return Ok(refused),
            };
            return Ok(match parse_job_request(&json) {
                Err(field) => error(StatusCode::BAD_REQUEST, &field),
                Ok(request) => send_json(
                    StatusCode::CREATED,
                    &json!({ "job": api.create_job(request) }),
                ),
            });
        }
    }
    if let Some(route) = JOB_ROUTE.captures(path) {
        let Some(id) = decode_uri_component(&route[1]) else {
            return Ok(not_found());
        };
        let action = route.get(2).map(|m| m.as_str());
        let job = |job: Option<Job>| match job {
            Some(job) => send_json(StatusCode::OK, &json!({ "job": job })),
            None => not_found(),
        };
        match action {
            None if get => return Ok(job(api.job(&id))),
            Some("/events") if get => return Ok(stream_events(id, api.as_ref())),
            Some("/cancel") if post => return Ok(job(api.cancel_job(&id))),
            _ => {}
        }
    }
    if path.starts_with("/v1/lists") {
        return Ok(handle_lists(req, path, api.as_ref()).await);
    }
    if post && path == "/v1/instagram/login" {
        let account = api.instagram_login().await?;
        return Ok(send_json(StatusCode::OK, &account));
    }
    if post && path == "/v1/instagram/logout" {
        api.instagram_logout().await?;
        return Ok(send_json(StatusCode::OK, &json!({ "signedIn": false })));
    }
    // the Telegram routes too, while the app has no bot
    Ok(not_found())
}

/// The list routes: start it, read it, stop it, continue it, close it.
async fn handle_lists(req: Request, path: &str, api: &dyn ApiHandlers) -> Response {
    let method = req.method().clone();
    let list = |api: &dyn ApiHandlers| send_json(StatusCode::OK, &json!({ "list": api.list() }));
    if path == "/v1/lists" && method == Method::POST {
        let json = match read_json(req).await {
            Ok(json) => json,
            Err(refused) => return refused,
        };
        let request = match parse_list_request(&json) {
            Ok(request) => request,
            Err(field) => return error(StatusCode::BAD_REQUEST, &field),
        };
        return match api.start_list(request).await {
            Ok(()) => send_json(StatusCode::CREATED, &json!({ "list": api.list() })),
            Err(refused) if refused == UNFINISHED => error(StatusCode::CONFLICT, &refused),
            Err(refused) => error(StatusCode::BAD_REQUEST, &refused),
        };
    }
    match (path, method) {
        ("/v1/lists/current", Method::GET) => list(api),
        ("/v1/lists/current/stop", Method::POST) => {
            api.stop_list().await;
            list(api)
        }
        ("/v1/lists/current/continue", Method::POST) => match api.continue_list().await {
            Ok(()) => list(api),
            Err(refused) => error(StatusCode::CONFLICT, &refused),
        },
        ("/v1/lists/current", Method::DELETE) => {
            if api.list().is_none() {
                return send_json(StatusCode::OK, &json!({ "list": null }));
            }
            match api.close_list().await {
                Ok(()) => send_json(StatusCode::OK, &json!({ "list": null })),
                Err(refused) => error(StatusCode::CONFLICT, &refused),
            }
        }
        _ => not_found(),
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

fn line(event: &JobEvent) -> Result<Bytes, Infallible> {
    let mut text = serde_json::to_string(event).expect("a job event is JSON");
    text.push('\n');
    Ok(Bytes::from(text))
}

/// Streams a job's events, one JSON line each: the job as it is first, then every event until its end, then closes.
/// An ended job gets its end at once.
fn stream_events(id: String, api: &dyn ApiHandlers) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<JobEvent>();
    let listener: JobListener = Arc::new(move |event: &JobEvent| {
        let _ = tx.send(event.clone());
    });
    let Some((job, unsubscribe)) = api.follow(&id, listener) else {
        return not_found();
    };
    let following = Following(Some(unsubscribe));
    let ended = job.state.is_ended();
    let first = line(&JobEvent {
        body: JobEventBody::Job {
            job: Box::new(job.clone()),
        },
        job_id: id.clone(),
    });
    let body = if ended {
        drop(following);
        let end = line(&JobEvent {
            body: JobEventBody::End { job: Box::new(job) },
            job_id: id,
        });
        Body::from_stream(stream::iter([first, end]))
    } else {
        let rest = stream::unfold(Some((rx, following)), |going| async move {
            let (mut rx, following) = going?;
            let event = rx.recv().await?;
            let going = if matches!(event.body, JobEventBody::End { .. }) {
                drop(following);
                None
            } else {
                Some((rx, following))
            };
            Some((line(&event), going))
        });
        Body::from_stream(stream::once(async { first }).chain(rest))
    };
    let mut res = Response::new(body);
    let h = res.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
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
}
