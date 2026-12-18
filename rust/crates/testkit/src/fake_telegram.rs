//! A local stand-in for the Telegram Bot API (port of `apps/desktop/test/fixtures/fake-telegram.ts`): 127.0.0.1 on a
//! free port, accepting [`FAKE_TOKEN`] and any token added with [`FakeTelegram::accept_token`]. Tests never reach
//! the real Telegram.
//!
//! - `POST /bot<token>/<method>` with a JSON body, as the Bot API: `getMe`, `getUpdates` (held until an update is
//!   queued, for at most a second; an offset drops the updates below it), `setMyCommands`, `sendMessage`,
//!   `editMessageText` (400 "message is not modified" for an unchanged message, 400 "message to edit not found" for
//!   an unknown one), `answerCallbackQuery` and `getFile`; anything else is 404.
//! - `GET /file/bot<token>/documents/<file_id>/<name>`: a document pushed with [`FakeTelegram::document`].
//! - It counts the `getUpdates` calls open at once ([`FakeTelegram::max_open_polls`]); a client that leaves ends its
//!   poll.
//!
//! It knows nothing of TurboDL's types: updates, bodies and keyboards are JSON.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// The token the fake accepts unless told another: in the shape the app checks before saving, but plainly not a
/// real one (a short id), so secret scanners do not take it for a live bot token.
pub const FAKE_TOKEN: &str = "424242:not-a-real-token-turbodl-tests";
pub const FAKE_BOT_ID: i64 = 424242;
pub const FAKE_BOT_NAME: &str = "turbodl_test_bot";

/// The longest a `getUpdates` is held, whatever timeout it asks for.
const HOLD_MAX: Duration = Duration::from_secs(1);

/// One authorised Bot API call, in the order they came.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeCall {
    pub method: String,
    pub body: Value,
    /// The token the call came with (one of the accepted ones).
    pub token: String,
}

/// A message the bot sent, as it reads now (after its edits).
#[derive(Debug, Clone, PartialEq)]
pub struct SentMessage {
    pub message_id: i64,
    pub text: String,
    /// `inline_keyboard`; None once an edit removed the buttons.
    pub keyboard: Option<Value>,
    pub reply_to: Option<i64>,
}

#[derive(Debug, Clone)]
struct Message {
    chat_id: i64,
    sent: SentMessage,
}

struct Failure {
    status: u16,
    body: Option<Value>,
}

struct Data {
    tokens: HashSet<String>,
    queue: Vec<Value>,
    messages: Vec<Message>,
    files: HashMap<String, (String, Vec<u8>)>,
    failures: HashMap<String, VecDeque<Failure>>,
    calls: Vec<FakeCall>,
    update_id: i64,
    message_id: i64,
    file_count: u64,
}

struct Shared {
    data: Mutex<Data>,
    /// Told when an update is queued or the fake closes.
    changed: Notify,
    closing: AtomicBool,
    open_polls: AtomicUsize,
    max_open_polls: AtomicUsize,
}

impl Shared {
    fn data(&self) -> std::sync::MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Counts a `getUpdates` as open until its handler ends, or is dropped with its connection.
struct OpenPoll(Arc<Shared>);

impl OpenPoll {
    fn new(shared: &Arc<Shared>) -> Self {
        let open = shared.open_polls.fetch_add(1, Ordering::SeqCst) + 1;
        shared.max_open_polls.fetch_max(open, Ordering::SeqCst);
        Self(shared.clone())
    }
}

impl Drop for OpenPoll {
    fn drop(&mut self) {
        self.0.open_polls.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct FakeTelegram {
    url: String,
    shared: Arc<Shared>,
    shutdown: CancellationToken,
    accept_task: Option<tokio::task::JoinHandle<()>>,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl FakeTelegram {
    /// Starts the fake on 127.0.0.1 with a free port, accepting [`FAKE_TOKEN`].
    pub async fn start() -> FakeTelegram {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the fake Telegram");
        let port = listener.local_addr().expect("local addr").port();
        let shared = Arc::new(Shared {
            data: Mutex::new(Data {
                tokens: HashSet::from([FAKE_TOKEN.to_string()]),
                queue: Vec::new(),
                messages: Vec::new(),
                files: HashMap::new(),
                failures: HashMap::new(),
                calls: Vec::new(),
                update_id: 100,
                message_id: 1000,
                file_count: 0,
            }),
            changed: Notify::new(),
            closing: AtomicBool::new(false),
            open_polls: AtomicUsize::new(0),
            max_open_polls: AtomicUsize::new(0),
        });
        let shutdown = CancellationToken::new();
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let accept_task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { continue };
                            let service = TowerToHyperService::new(app.clone());
                            while connections.try_join_next().is_some() {}
                            connections.spawn(async move {
                                let _ = Builder::new(TokioExecutor::new())
                                    .serve_connection(TokioIo::new(stream), service)
                                    .await;
                            });
                        }
                    }
                }
                // dropping the set aborts every open connection, like destroying the sockets
                drop(connections);
            }
        });
        FakeTelegram {
            url: format!("http://127.0.0.1:{port}"),
            shared,
            shutdown,
            accept_task: Some(accept_task),
        }
    }

    /// The base to give the Bot API client.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The token it accepts from the start.
    pub fn token(&self) -> &'static str {
        FAKE_TOKEN
    }

    /// Accepts this token too (the bot is the same).
    pub fn accept_token(&self, token: &str) {
        self.shared.data().tokens.insert(token.to_string());
    }

    /// Queues an update (its `update_id` is set here); a waiting `getUpdates` answers at once.
    pub fn push(&self, mut update: Value) {
        {
            let mut data = self.shared.data();
            data.update_id += 1;
            update["update_id"] = json!(data.update_id);
            data.queue.push(update);
        }
        self.shared.changed.notify_waiters();
    }

    /// Queues an update as it is, `update_id` and all (one Telegram would never send, for the bot's own checks).
    pub fn push_raw(&self, update: Value) {
        self.shared.data().queue.push(update);
        self.shared.changed.notify_waiters();
    }

    fn next_message_id(&self) -> i64 {
        let mut data = self.shared.data();
        data.message_id += 1;
        data.message_id
    }

    /// A text from a private chat whose user has the chat's id.
    pub fn text(&self, chat_id: i64, text: &str) {
        self.text_in(chat_id, text, "private");
    }

    /// A text from a chat of this type (`private`, `group`, …), sent by the user with the chat's id.
    pub fn text_in(&self, chat_id: i64, text: &str, chat_type: &str) {
        let message_id = self.next_message_id();
        self.push(json!({
            "message": {
                "message_id": message_id, "date": now_secs(),
                "chat": {"id": chat_id, "type": chat_type}, "from": {"id": chat_id}, "text": text
            }
        }));
    }

    /// A press on a button of a bot message in a private chat, by the chat's user.
    pub fn press(&self, chat_id: i64, message_id: i64, data: &str) {
        self.press_from(chat_id, message_id, data, chat_id);
    }

    /// A press by another user.
    pub fn press_from(&self, chat_id: i64, message_id: i64, data: &str, from_id: i64) {
        let id = {
            let mut d = self.shared.data();
            d.update_id += 1;
            format!("cb{}", d.update_id)
        };
        self.push(json!({
            "callback_query": {
                "id": id, "from": {"id": from_id}, "data": data,
                "message": {
                    "message_id": message_id, "date": now_secs(),
                    "chat": {"id": chat_id, "type": "private"},
                    "from": {"id": FAKE_BOT_ID, "username": FAKE_BOT_NAME}
                }
            }
        }));
    }

    /// A document sent from a private chat; `getFile` and the file's URL give it back.
    pub fn document(&self, chat_id: i64, file_name: &str, content: &[u8]) {
        let file_id = {
            let mut d = self.shared.data();
            d.file_count += 1;
            let file_id = format!("file{}", d.file_count);
            d.files
                .insert(file_id.clone(), (file_name.to_string(), content.to_vec()));
            file_id
        };
        let message_id = self.next_message_id();
        self.push(json!({
            "message": {
                "message_id": message_id, "date": now_secs(),
                "chat": {"id": chat_id, "type": "private"}, "from": {"id": chat_id},
                "document": {"file_id": file_id, "file_name": file_name, "file_size": content.len()}
            }
        }));
    }

    /// The current text of each bot message, in one chat or all.
    pub fn sent(&self, chat_id: Option<i64>) -> Vec<SentMessage> {
        self.shared
            .data()
            .messages
            .iter()
            .filter(|m| chat_id.is_none_or(|c| m.chat_id == c))
            .map(|m| m.sent.clone())
            .collect()
    }

    /// The next call of `method` answers with this status, and this body or the Bot API's usual one.
    pub fn fail_next(&self, method: &str, status: u16, body: Option<Value>) {
        self.shared
            .data()
            .failures
            .entry(method.to_string())
            .or_default()
            .push_back(Failure { status, body });
    }

    /// Every authorised call so far.
    pub fn calls(&self) -> Vec<FakeCall> {
        self.shared.data().calls.clone()
    }

    /// `getUpdates` calls open now.
    pub fn open_polls(&self) -> usize {
        self.shared.open_polls.load(Ordering::SeqCst)
    }

    /// The most `getUpdates` calls that were open at once.
    pub fn max_open_polls(&self) -> usize {
        self.shared.max_open_polls.load(Ordering::SeqCst)
    }

    /// Waits until `pred` holds, checking every 25 ms; panics after `timeout`.
    pub async fn wait_for(&self, pred: impl Fn(&FakeTelegram) -> bool, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !pred(self) {
            if Instant::now() >= deadline {
                panic!("waitFor timed out");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Ends every held poll and connection and stops accepting.
    pub async fn close(mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.changed.notify_waiters();
        self.shutdown.cancel();
        if let Some(task) = self.accept_task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for FakeTelegram {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.changed.notify_waiters();
        self.shutdown.cancel();
    }
}

fn reply(status: u16, body: &Value) -> Response {
    let text = body.to_string();
    let mut res = Response::new(Body::from(text));
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    res
}

fn error(status: u16, description: &str) -> Response {
    reply(
        status,
        &json!({"ok": false, "error_code": status, "description": description}),
    )
}

fn default_description(status: u16) -> &'static str {
    match status {
        401 => "Unauthorized",
        409 => "Conflict: terminated by other getUpdates request",
        429 => "Too Many Requests: retry later",
        400 => "Bad Request",
        _ => "Error",
    }
}

/// `/bot<token>/<method>` with `<method>` a word (TS `/^\/bot([^/]+)\/(\w+)$/`).
fn method_path(path: &str) -> Option<(&str, &str)> {
    let (token, method) = path.strip_prefix("/bot")?.split_once('/')?;
    let word = !method.is_empty()
        && method
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (!token.is_empty() && word).then_some((token, method))
}

/// A JSON number as JavaScript's `Number(x)` would use it, else `fallback`.
fn number(v: Option<&Value>, fallback: f64) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(fallback)
}

async fn handle(State(shared): State<Arc<Shared>>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), usize::MAX).await else {
        return error(400, "Bad Request");
    };

    if method == Method::GET {
        let file = {
            let data = shared.data();
            data.tokens
                .iter()
                .find_map(|t| path.strip_prefix(&format!("/file/bot{t}/documents/")))
                .and_then(|rest| data.files.get(rest.split('/').next().unwrap_or_default()))
                .map(|(_, content)| content.clone())
        };
        return match file {
            Some(content) => {
                let mut res = Response::new(Body::from(content));
                res.headers_mut().insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("application/octet-stream"),
                );
                res
            }
            None => error(404, "Not Found"),
        };
    }

    let Some((token, name)) = method_path(&path).filter(|_| method == Method::POST) else {
        return error(404, "Not Found");
    };
    if !shared.data().tokens.contains(token) {
        return error(401, "Unauthorized");
    }
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) => return error(400, "Bad Request: invalid JSON"),
        }
    };
    let failure = {
        let mut data = shared.data();
        data.calls.push(FakeCall {
            method: name.to_string(),
            body: body.clone(),
            token: token.to_string(),
        });
        data.failures.get_mut(name).and_then(VecDeque::pop_front)
    };
    if let Some(Failure { status, body }) = failure {
        let body = body.unwrap_or_else(|| {
            json!({"ok": false, "error_code": status, "description": default_description(status)})
        });
        return reply(status, &body);
    }
    match name {
        "getMe" => reply(
            200,
            &json!({"ok": true, "result": {
                "id": FAKE_BOT_ID, "username": FAKE_BOT_NAME, "is_bot": true, "first_name": "TurboDL test"
            }}),
        ),
        "setMyCommands" | "answerCallbackQuery" => reply(200, &json!({"ok": true, "result": true})),
        "getUpdates" => get_updates(&shared, &body).await,
        "sendMessage" => {
            let mut data = shared.data();
            data.message_id += 1;
            let sent = SentMessage {
                message_id: data.message_id,
                text: js_string(body.get("text")),
                keyboard: body
                    .get("reply_markup")
                    .and_then(|m| m.get("inline_keyboard"))
                    .cloned(),
                reply_to: body
                    .get("reply_parameters")
                    .and_then(|p| p.get("message_id"))
                    .and_then(Value::as_i64),
            };
            let chat_id = number(body.get("chat_id"), f64::NAN) as i64;
            let answer = json!({"ok": true, "result": {
                "message_id": sent.message_id, "date": now_secs(),
                "chat": {"id": chat_id, "type": "private"}, "text": sent.text
            }});
            data.messages.push(Message { chat_id, sent });
            reply(200, &answer)
        }
        "editMessageText" => {
            let mut data = shared.data();
            let chat_id = number(body.get("chat_id"), f64::NAN);
            let message_id = number(body.get("message_id"), f64::NAN);
            let Some(target) = data
                .messages
                .iter_mut()
                .find(|m| m.chat_id as f64 == chat_id && m.sent.message_id as f64 == message_id)
            else {
                return error(400, "Bad Request: message to edit not found");
            };
            let keyboard = body
                .get("reply_markup")
                .and_then(|m| m.get("inline_keyboard"))
                .filter(|k| k.as_array().is_some_and(|k| !k.is_empty()))
                .cloned();
            let same_text = body.get("text").and_then(Value::as_str) == Some(&target.sent.text);
            if same_text && target.sent.keyboard == keyboard {
                return error(400, "Bad Request: message is not modified");
            }
            target.sent.text = js_string(body.get("text"));
            target.sent.keyboard = keyboard;
            reply(200, &json!({"ok": true, "result": true}))
        }
        "getFile" => {
            let file_id = js_string(body.get("file_id"));
            let data = shared.data();
            match data.files.get(&file_id) {
                Some((file_name, content)) => reply(
                    200,
                    &json!({"ok": true, "result": {
                        "file_id": file_id, "file_size": content.len(),
                        "file_path": format!("documents/{file_id}/{file_name}")
                    }}),
                ),
                None => error(400, "Bad Request: wrong file_id"),
            }
        }
        _ => error(404, "Not Found"),
    }
}

/// JS `String(x)`, for the fields read as text.
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Holds the poll until an update is queued, its timeout (at most a second) passes or the fake closes; Telegram
/// forgets the updates below the offset.
async fn get_updates(shared: &Arc<Shared>, body: &Value) -> Response {
    let _open = OpenPoll::new(shared);
    let offset = number(body.get("offset"), 0.0);
    if offset > 0.0 {
        shared
            .data()
            .queue
            .retain(|u| u["update_id"].as_f64().unwrap_or(0.0) >= offset);
    }
    let hold =
        Duration::from_secs_f64(number(body.get("timeout"), 0.0).clamp(0.0, 1.0)).min(HOLD_MAX);
    let deadline = Instant::now() + hold;
    loop {
        let changed = shared.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if shared.closing.load(Ordering::SeqCst) || !shared.data().queue.is_empty() {
            break;
        }
        tokio::select! {
            _ = changed => {}
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    if shared.closing.load(Ordering::SeqCst) {
        // the connection is dropped with the server, as the TS fake destroys the socket
        std::future::pending::<()>().await;
    }
    let result: Vec<Value> = shared
        .data()
        .queue
        .iter()
        .filter(|u| u["update_id"].as_f64().unwrap_or(0.0) >= offset)
        .cloned()
        .collect();
    reply(200, &json!({"ok": true, "result": result}))
}
