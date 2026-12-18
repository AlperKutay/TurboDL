//! A thin Telegram Bot API client (TS `telegram/bot-api.ts`): every method is `POST <base>/bot<token>/<method>` with a
//! JSON body; files are `GET <base>/file/bot<token>/<path>`. Plain text only (no `parse_mode`).
//!
//! The token is in every URL, so it must never reach an error text, a log or a `Debug` print: reqwest's errors are
//! taken without their URL, every text is scrubbed, redirects are not followed (so no Referer carries the token to
//! another host), and [`BotApi`] prints no token.
//!
//! The base has no default: the app passes [`TELEGRAM_API`] itself, and tests pass the fake's, so no test can reach
//! the real Telegram by leaving it out.

use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use reqwest::Client;
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::types::Keyboard;

/// The real Bot API; only the app's start passes it.
pub const TELEGRAM_API: &str = "https://api.telegram.org";

/// Every call but getUpdates is cut off as a network error after this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// getUpdates is cut off this long after its own long-poll timeout.
const POLL_GRACE: Duration = Duration::from_secs(10);
/// A connection not made within this long certainly never sent the request (undici's connect timeout).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramErrorKind {
    Unauthorized,
    Conflict,
    RateLimited,
    NotModified,
    NotFound,
    TooLarge,
    BadRequest,
    Server,
    Network,
}

impl TelegramErrorKind {
    /// The kind as the TS names it (`badRequest`, …), for logs.
    pub fn name(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Conflict => "conflict",
            Self::RateLimited => "rateLimited",
            Self::NotModified => "notModified",
            Self::NotFound => "notFound",
            Self::TooLarge => "tooLarge",
            Self::BadRequest => "badRequest",
            Self::Server => "server",
            Self::Network => "network",
        }
    }
}

/// What went wrong with a call, its text scrubbed of the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramError {
    pub kind: TelegramErrorKind,
    pub message: String,
    /// Seconds Telegram asks to wait (`rateLimited`).
    pub retry_after: Option<u64>,
    /// True only when the request certainly never reached Telegram (a connect-phase failure).
    pub unsent: bool,
}

impl TelegramError {
    fn new(kind: TelegramErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
            unsent: false,
        }
    }
}

impl fmt::Display for TelegramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for TelegramError {}

/// A call that takes the caller's cancel token: cancelled, or failed. A cancel is not a Telegram error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    Aborted,
    Telegram(TelegramError),
}

impl From<TelegramError> for CallError {
    fn from(err: TelegramError) -> Self {
        Self::Telegram(err)
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Aborted => f.write_str("aborted"),
            Self::Telegram(err) => err.fmt(f),
        }
    }
}

impl StdError for CallError {}

/// Replaces every occurrence of the token, so an error text can be logged or shown.
pub fn scrub(text: &str, token: &str) -> String {
    if token.is_empty() {
        text.to_string()
    } else {
        text.replace(token, "<token>")
    }
}

/// The bot, as `getMe` tells it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BotInfo {
    pub id: i64,
    #[serde(default)]
    pub username: String,
}

/// One entry of the bot's command menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotCommand {
    pub command: String,
    pub description: String,
}

#[derive(Deserialize)]
struct FileInfo {
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    file_size: Option<f64>,
}

/// An error's text and its causes', at most four, joined with `: `.
fn chain_text(err: &(dyn StdError + 'static)) -> String {
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(cause) = source
        && parts.len() < 4
    {
        parts.push(cause.to_string());
        source = cause.source();
    }
    parts.join(": ")
}

/// `Math.round(ms / 1000)`.
fn whole_seconds(d: Duration) -> u128 {
    (d.as_millis() + 500) / 1000
}

/// Runs `work`, ending it as a network error after `timeout`.
async fn timed<T>(
    timeout: Duration,
    work: impl Future<Output = Result<T, TelegramError>>,
) -> Result<T, TelegramError> {
    tokio::select! {
        biased;
        done = work => done,
        _ = tokio::time::sleep(timeout) => Err(TelegramError::new(
            TelegramErrorKind::Network,
            format!("Network error: no answer within {} s", whole_seconds(timeout)),
        )),
    }
}

/// Runs `work` until the caller cancels; the cancel wins when both are ready.
async fn cancellable<T>(
    cancel: Option<&CancellationToken>,
    work: impl Future<Output = Result<T, TelegramError>>,
) -> Result<T, CallError> {
    match cancel {
        None => Ok(work.await?),
        Some(cancel) => tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(CallError::Aborted),
            done = work => Ok(done?),
        },
    }
}

/// The Bot API for one token.
pub struct BotApi {
    client: Client,
    token: String,
    base: String,
    request_timeout: Duration,
    poll_grace: Duration,
}

impl fmt::Debug for BotApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotApi")
            .field("base", &self.base)
            .field("token", &"<token>")
            .finish_non_exhaustive()
    }
}

impl BotApi {
    /// The API at `base` (trailing slashes dropped), e.g. [`TELEGRAM_API`].
    pub fn new(token: &str, base: &str) -> Self {
        // A redirect is never followed: the token is in the path, and reqwest would hand the old URL to the new host
        // as the Referer. Telegram doesn't redirect its API; a redirect is answered as its status (`HTTP 302`).
        let client = crate::net::build_client(|| {
            Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .referer(false)
                .connect_timeout(CONNECT_TIMEOUT)
        })
        .expect("HTTP client configuration is valid");
        Self {
            client,
            token: token.to_string(),
            base: base.trim_end_matches('/').to_string(),
            request_timeout: REQUEST_TIMEOUT,
            poll_grace: POLL_GRACE,
        }
    }

    /// `text` with this API's token replaced, so it can be logged or shown.
    pub fn scrub(&self, text: &str) -> String {
        scrub(text, &self.token)
    }

    /// Other cut-offs: every call but getUpdates after `request`, getUpdates `poll_grace` after its own timeout.
    pub fn with_timeouts(mut self, request: Duration, poll_grace: Duration) -> Self {
        self.request_timeout = request;
        self.poll_grace = poll_grace;
        self
    }

    pub async fn get_me(&self, cancel: Option<&CancellationToken>) -> Result<BotInfo, CallError> {
        cancellable(cancel, self.call("getMe", json!({}), self.request_timeout)).await
    }

    /// The updates from `offset` on, held up to `timeout_sec` by Telegram. Each update is left as JSON: one that
    /// doesn't read must not hold up the others (the bot moves past its `update_id`).
    pub async fn get_updates(
        &self,
        offset: i64,
        timeout_sec: u64,
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>, CallError> {
        let body = json!({
            "offset": offset,
            "timeout": timeout_sec,
            "allowed_updates": ["message", "callback_query"],
        });
        let timeout = Duration::from_secs(timeout_sec) + self.poll_grace;
        cancellable(Some(cancel), self.call("getUpdates", body, timeout)).await
    }

    pub async fn set_my_commands(
        &self,
        commands: &[BotCommand],
        cancel: Option<&CancellationToken>,
    ) -> Result<(), CallError> {
        let body = json!({ "commands": commands });
        let _: Value = cancellable(
            cancel,
            self.call("setMyCommands", body, self.request_timeout),
        )
        .await?;
        Ok(())
    }

    /// Sends a message; its id.
    pub async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
        reply_to: Option<i64>,
    ) -> Result<i64, TelegramError> {
        let mut body = json!({ "chat_id": chat_id, "text": text });
        if let Some(keyboard) = keyboard {
            body["reply_markup"] = json!({ "inline_keyboard": keyboard });
        }
        if let Some(reply_to) = reply_to {
            body["reply_parameters"] =
                json!({ "message_id": reply_to, "allow_sending_without_reply": true });
        }
        #[derive(Deserialize)]
        struct Sent {
            message_id: i64,
        }
        let sent: Sent = self.call("sendMessage", body, self.request_timeout).await?;
        Ok(sent.message_id)
    }

    /// Edits a message's text; None (or an empty keyboard) takes its buttons away.
    pub async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
    ) -> Result<(), TelegramError> {
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": text,
            "reply_markup": { "inline_keyboard": keyboard.cloned().unwrap_or_default() },
        });
        let _: Value = self
            .call("editMessageText", body, self.request_timeout)
            .await?;
        Ok(())
    }

    /// Answers a button press, with a toast when `text` is given.
    pub async fn answer_callback_query(
        &self,
        id: &str,
        text: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), CallError> {
        let body = match text {
            None => json!({ "callback_query_id": id }),
            Some(text) => json!({ "callback_query_id": id, "text": text }),
        };
        let _: Value = cancellable(
            cancel,
            self.call("answerCallbackQuery", body, self.request_timeout),
        )
        .await?;
        Ok(())
    }

    /// A document's bytes, refused as `tooLarge` past `max_bytes` (by its size, its Content-Length, or as it comes).
    pub async fn download_document(
        &self,
        file_id: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>, TelegramError> {
        let file: FileInfo = self
            .call(
                "getFile",
                json!({ "file_id": file_id }),
                self.request_timeout,
            )
            .await?;
        let Some(path) = file.file_path.filter(|p| !p.is_empty()) else {
            return Err(TelegramError::new(
                TelegramErrorKind::NotFound,
                "Telegram returned no file path",
            ));
        };
        if file.file_size.is_some_and(|size| size > max_bytes as f64) {
            return Err(too_large(max_bytes));
        }
        let url = format!("{}/file/bot{}/{path}", self.base, self.token);
        timed(self.request_timeout, self.read_file(url, max_bytes)).await
    }

    async fn read_file(&self, url: String, max_bytes: u64) -> Result<Vec<u8>, TelegramError> {
        let mut res = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|err| self.network_error(err))?;
        if !res.status().is_success() {
            return Err(self.status_error(res.status().as_u16(), None));
        }
        if res.content_length().is_some_and(|len| len > max_bytes) {
            return Err(too_large(max_bytes));
        }
        let mut out = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|err| self.network_error(err))? {
            if (out.len() + chunk.len()) as u64 > max_bytes {
                return Err(too_large(max_bytes));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// One method call under `timeout`: its `result`, or the error Telegram's answer means.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<T, TelegramError> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        timed(timeout, async move {
            let res = self
                .client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(|err| self.network_error(err))?;
            let status = res.status();
            let reply: Option<Value> = match res.bytes().await {
                Ok(bytes) => match serde_json::from_slice(&bytes) {
                    Ok(reply) => Some(reply),
                    // a good status with an unreadable body is a broken connection, not a bad request
                    Err(err) if status.is_success() => return Err(self.unreadable(&err)),
                    Err(_) => None,
                },
                Err(err) if status.is_success() => return Err(self.network_error(err)),
                Err(_) => None,
            };
            let ok = reply
                .as_ref()
                .and_then(|r| r.get("ok"))
                .and_then(Value::as_bool)
                == Some(true);
            if !status.is_success() || !ok {
                return Err(self.status_error(status.as_u16(), reply.as_ref()));
            }
            let result = reply
                .and_then(|mut r| r.get_mut("result").map(Value::take))
                .unwrap_or(Value::Null);
            serde_json::from_value(result).map_err(|err| self.unreadable(&err))
        })
        .await
    }

    /// A transport failure: reqwest's text without the URL (it holds the token), and its causes, scrubbed.
    fn network_error(&self, err: reqwest::Error) -> TelegramError {
        let unsent = err.is_connect();
        let err = err.without_url();
        TelegramError {
            unsent,
            ..TelegramError::new(TelegramErrorKind::Network, self.network_text(&err))
        }
    }

    /// A network error's text: the error and its causes, scrubbed of the token.
    fn network_text(&self, err: &(dyn StdError + 'static)) -> String {
        scrub(&format!("Network error: {}", chain_text(err)), &self.token)
    }

    /// An answer that came but can't be read.
    fn unreadable(&self, err: &serde_json::Error) -> TelegramError {
        TelegramError::new(TelegramErrorKind::Network, self.network_text(err))
    }

    /// The error an HTTP status and Telegram's answer mean.
    fn status_error(&self, status: u16, reply: Option<&Value>) -> TelegramError {
        use TelegramErrorKind::*;
        let description = reply
            .and_then(|r| r.get("description"))
            .and_then(Value::as_str)
            .map_or_else(|| format!("HTTP {status}"), String::from);
        let description = scrub(&description, &self.token);
        let text = description.to_lowercase();
        let kind = match status {
            401 => Unauthorized,
            409 => Conflict,
            429 => RateLimited,
            400 if text.contains("message is not modified") => NotModified,
            400 if text.contains("message to edit not found")
                || text.contains("message can't be edited") =>
            {
                NotFound
            }
            404 => NotFound,
            500.. => Server,
            _ => BadRequest,
        };
        let retry_after = (kind == RateLimited)
            .then(|| reply?.get("parameters")?.get("retry_after")?.as_f64())
            .flatten()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| s.ceil() as u64);
        TelegramError {
            retry_after,
            ..TelegramError::new(kind, description)
        }
    }
}

fn too_large(max_bytes: u64) -> TelegramError {
    TelegramError::new(
        TelegramErrorKind::TooLarge,
        format!("The file is larger than {max_bytes} bytes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Failure(String, Option<Box<Failure>>);

    impl fmt::Display for Failure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl StdError for Failure {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            self.1.as_deref().map(|e| e as _)
        }
    }

    fn chain(parts: &[&str]) -> Failure {
        parts
            .iter()
            .rev()
            .fold(None, |cause, part| {
                Some(Failure(part.to_string(), cause.map(Box::new)))
            })
            .unwrap()
    }

    #[test]
    fn a_network_errors_causes_are_told_and_scrubbed() {
        // TS "errors never contain the token": a cause that names the URL keeps its words but not the token
        let token = "99:secret-token";
        let api = BotApi::new(token, "http://127.0.0.1:1");
        let err = chain(&[
            "fetch failed",
            &format!("connect ECONNREFUSED http://127.0.0.1:1/bot{token}/getMe"),
        ]);
        let text = api.network_text(&err);
        assert_eq!(
            text,
            "Network error: fetch failed: connect ECONNREFUSED http://127.0.0.1:1/bot<token>/getMe"
        );
        // at most four levels
        let deep = chain(&["a", "b", "c", "d", "e"]);
        assert_eq!(chain_text(&deep), "a: b: c: d");
    }

    #[test]
    fn rounds_the_timeout_as_math_round() {
        assert_eq!(whole_seconds(Duration::from_millis(50)), 0);
        assert_eq!(whole_seconds(Duration::from_millis(500)), 1);
        assert_eq!(whole_seconds(Duration::from_secs(30)), 30);
        assert_eq!(whole_seconds(Duration::from_secs(60)), 60);
    }

    #[test]
    fn the_api_prints_no_token() {
        let api = BotApi::new("99:secret-token", "http://127.0.0.1:1/");
        let shown = format!("{api:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("http://127.0.0.1:1"), "{shown}");
    }
}
