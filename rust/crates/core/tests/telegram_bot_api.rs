//! The Bot API client (TS `test/telegram/bot-api.test.ts`) against the fake Telegram, plus raw sockets where the TS
//! test swapped `fetch`: a refused connection, a body that isn't JSON or breaks off, a server that never answers.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use turbodl_core::telegram::bot_api::{
    BotApi, BotCommand, CallError, TelegramError, TelegramErrorKind, scrub,
};
use turbodl_core::telegram::types::{InlineButton, Update};
use turbodl_testkit::fake_telegram::{FAKE_BOT_ID, FAKE_BOT_NAME, FAKE_TOKEN, FakeTelegram};
use turbodl_testkit::{FileSpec, HandlerAnswer, TestServer};

async fn setup() -> (FakeTelegram, BotApi) {
    let fake = FakeTelegram::start().await;
    let api = BotApi::new(fake.token(), fake.url());
    (fake, api)
}

/// The error's `Display` and `Debug` never hold the token.
fn clean(err: &TelegramError, token: &str) -> TelegramError {
    assert!(!err.to_string().contains(token), "{err}");
    assert!(!format!("{err:?}").contains(token), "{err:?}");
    assert!(!err.message.contains(token));
    err.clone()
}

/// Every error the tests meet goes through this: neither its `Display` nor its `Debug` holds the fake token.
trait Checked {
    fn checked(self) -> Self;
}

impl Checked for TelegramError {
    fn checked(self) -> Self {
        clean(&self, FAKE_TOKEN)
    }
}

impl Checked for CallError {
    fn checked(self) -> Self {
        if let CallError::Telegram(err) = &self {
            clean(err, FAKE_TOKEN);
        }
        assert!(!format!("{self} {self:?}").contains(FAKE_TOKEN), "{self:?}");
        self
    }
}

fn telegram(err: CallError) -> TelegramError {
    match err {
        CallError::Telegram(err) => err,
        CallError::Aborted => panic!("expected a Telegram error, not an abort"),
    }
}

/// A port nothing listens on.
async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

/// A server that takes connections and never answers.
async fn hung_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            open.push(socket);
        }
    });
    (url, task)
}

/// A server that answers every request with these raw bytes, then closes the connection.
async fn raw_server(answer: impl Into<Vec<u8>>) -> (String, tokio::task::JoinHandle<()>) {
    let answer: Vec<u8> = answer.into();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 64 * 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(&answer).await;
            let _ = socket.shutdown().await;
        }
    });
    (url, task)
}

#[tokio::test]
async fn get_me_returns_the_bot() {
    let (fake, api) = setup().await;
    let me = api.get_me(None).await.unwrap();
    assert_eq!(me.id, FAKE_BOT_ID);
    assert_eq!(me.username, FAKE_BOT_NAME);
    fake.close().await;
}

#[tokio::test]
async fn send_message_returns_the_message_id_and_sends_the_keyboard() {
    let (fake, api) = setup().await;
    let keyboard = vec![vec![InlineButton::new("Yes", "y")]];
    let id = api
        .send_message(7, "hello", Some(&keyboard), Some(5))
        .await
        .unwrap();
    let sent = fake.sent(Some(7));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].message_id, id);
    assert_eq!(sent[0].text, "hello");
    assert_eq!(
        sent[0].keyboard,
        Some(serde_json::to_value(&keyboard).unwrap())
    );
    assert_eq!(sent[0].reply_to, Some(5));
    let body = fake.calls().last().unwrap().body.clone();
    assert!(body.get("parse_mode").is_none());
    assert_eq!(
        body["reply_parameters"],
        json!({"message_id": 5, "allow_sending_without_reply": true})
    );
    assert_eq!(
        body["reply_markup"],
        json!({"inline_keyboard": [[{"text": "Yes", "callback_data": "y"}]]})
    );
    // nothing to reply to and no buttons: neither is sent
    api.send_message(7, "plain", None, None).await.unwrap();
    let body = fake.calls().last().unwrap().body.clone();
    assert_eq!(body, json!({"chat_id": 7, "text": "plain"}));
    fake.close().await;
}

#[tokio::test]
async fn edit_message_text_with_none_removes_the_buttons() {
    let (fake, api) = setup().await;
    let id = api
        .send_message(
            7,
            "one",
            Some(&vec![vec![InlineButton::new("A", "a")]]),
            None,
        )
        .await
        .unwrap();
    api.edit_message_text(7, id, "two", None).await.unwrap();
    let sent = &fake.sent(Some(7))[0];
    assert_eq!(
        (sent.message_id, sent.text.as_str(), &sent.keyboard),
        (id, "two", &None)
    );
    assert_eq!(
        fake.calls().last().unwrap().body["reply_markup"],
        json!({"inline_keyboard": []})
    );
    fake.close().await;
}

#[tokio::test]
async fn status_401_is_unauthorized() {
    let fake = FakeTelegram::start().await;
    let bad = BotApi::new("0:wrong", fake.url());
    let err = clean(
        &telegram(bad.get_me(None).await.unwrap_err().checked()),
        "0:wrong",
    );
    assert_eq!(err.kind, TelegramErrorKind::Unauthorized);
    assert_eq!(err.message, "Unauthorized");
    fake.close().await;
}

#[tokio::test]
async fn status_409_is_conflict() {
    let (fake, api) = setup().await;
    fake.fail_next("getUpdates", 409, None);
    let err = telegram(
        api.get_updates(0, 0, &CancellationToken::new())
            .await
            .unwrap_err()
            .checked(),
    );
    assert_eq!(err.kind, TelegramErrorKind::Conflict);
    assert_eq!(
        err.message,
        "Conflict: terminated by other getUpdates request"
    );
    fake.close().await;
}

#[tokio::test]
async fn status_429_carries_retry_after() {
    let (fake, api) = setup().await;
    fake.fail_next(
        "sendMessage",
        429,
        Some(json!({"ok": false, "error_code": 429, "description": "Too Many Requests", "parameters": {"retry_after": 7}})),
    );
    let err = api
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::RateLimited);
    assert_eq!(err.retry_after, Some(7));
    // without the parameter, none
    fake.fail_next("sendMessage", 429, None);
    let err = api
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.retry_after, None);
    fake.close().await;
}

#[tokio::test]
async fn not_modified_and_not_found_are_told_apart() {
    let (fake, api) = setup().await;
    let id = api.send_message(1, "same", None, None).await.unwrap();
    let err = api
        .edit_message_text(1, id, "same", None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::NotModified);
    let err = api
        .edit_message_text(1, id + 999, "x", None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::NotFound);
    fake.fail_next(
        "editMessageText",
        400,
        Some(json!({"ok": false, "description": "Bad Request: message can't be edited"})),
    );
    let err = api
        .edit_message_text(1, id, "y", None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::NotFound);
    fake.close().await;
}

#[tokio::test]
async fn other_400_is_bad_request_and_5xx_is_server() {
    let (fake, api) = setup().await;
    fake.fail_next(
        "sendMessage",
        400,
        Some(json!({"ok": false, "description": "Bad Request: chat not found"})),
    );
    let err = api
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::BadRequest);
    assert_eq!(err.message, "Bad Request: chat not found");
    fake.fail_next("sendMessage", 502, None);
    assert_eq!(
        api.send_message(1, "x", None, None)
            .await
            .unwrap_err()
            .checked()
            .kind,
        TelegramErrorKind::Server
    );
    // a 404 is not found; a 200 whose answer is not ok is a bad request
    fake.fail_next("getMe", 404, None);
    assert_eq!(
        telegram(api.get_me(None).await.unwrap_err().checked()).kind,
        TelegramErrorKind::NotFound
    );
    fake.fail_next(
        "getMe",
        200,
        Some(json!({"ok": false, "description": "odd"})),
    );
    assert_eq!(
        telegram(api.get_me(None).await.unwrap_err().checked()).kind,
        TelegramErrorKind::BadRequest
    );
    fake.close().await;
}

#[tokio::test]
async fn a_refused_connection_is_network() {
    let api = BotApi::new(
        FAKE_TOKEN,
        &format!("http://127.0.0.1:{}", closed_port().await),
    );
    let err = clean(
        &telegram(api.get_me(None).await.unwrap_err().checked()),
        FAKE_TOKEN,
    );
    assert_eq!(err.kind, TelegramErrorKind::Network);
    assert!(err.unsent);
    assert!(
        err.message.starts_with("Network error: "),
        "{}",
        err.message
    );
    // a send that never left is unsent too
    let err = api
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert!(err.unsent);
}

#[tokio::test]
async fn errors_never_contain_the_token() {
    let fake = FakeTelegram::start().await;
    let token = "99:secret-token";
    let unauthorized = telegram(
        BotApi::new(token, fake.url())
            .get_me(None)
            .await
            .unwrap_err()
            .checked(),
    );
    clean(&unauthorized, token);
    let refused = BotApi::new(token, &format!("http://127.0.0.1:{}", closed_port().await));
    let network = telegram(refused.get_me(None).await.unwrap_err().checked());
    assert_eq!(network.kind, TelegramErrorKind::Network);
    clean(&network, token);
    let call = refused
        .answer_callback_query("q", None, None)
        .await
        .unwrap_err()
        .checked();
    assert!(!format!("{call} {call:?}").contains(token));
    fake.close().await;
}

#[test]
fn scrub_replaces_every_occurrence() {
    assert_eq!(scrub("a tok b tok", "tok"), "a <token> b <token>");
    assert_eq!(scrub("nothing", ""), "nothing");
}

#[tokio::test]
async fn download_document_returns_the_content_and_refuses_a_file_over_max_bytes_as_too_large() {
    let (fake, api) = setup().await;
    fake.document(1, "links.txt", b"https://example.com/a");
    let updates = api
        .get_updates(0, 0, &CancellationToken::new())
        .await
        .unwrap();
    let update: Update = serde_json::from_value(updates[0].clone()).unwrap();
    let doc = update.message.unwrap().document.unwrap();
    assert_eq!(
        api.download_document(&doc.file_id, 1000).await.unwrap(),
        b"https://example.com/a"
    );
    let err = api
        .download_document(&doc.file_id, 5)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::TooLarge);
    assert_eq!(err.message, "The file is larger than 5 bytes");
    // a file Telegram won't hand over
    fake.fail_next("getFile", 400, None);
    assert_eq!(
        api.download_document(&doc.file_id, 1000)
            .await
            .unwrap_err()
            .checked()
            .kind,
        TelegramErrorKind::BadRequest
    );
    fake.close().await;
}

/// A Bot API whose getFile names `big.txt` with no size, and serves it as `spec`.
async fn file_server(spec: FileSpec, file_path: &'static str) -> TestServer {
    let server = TestServer::start().await;
    server.set_handler(&format!("/bot{FAKE_TOKEN}/getFile"), move |_| {
        HandlerAnswer {
            status: None,
            data: json!({"ok": true, "result": {"file_id": "f", "file_path": file_path}})
                .to_string()
                .into_bytes(),
            content_type: Some("application/json".into()),
        }
    });
    server.set_file(&format!("/file/bot{FAKE_TOKEN}/big.txt"), spec);
    server
}

#[tokio::test]
async fn download_document_checks_the_length_and_the_bytes_as_they_come() {
    // getFile gave no size: the Content-Length tells
    let server = file_server(FileSpec::new(vec![b'a'; 100]), "big.txt").await;
    let api = BotApi::new(FAKE_TOKEN, &server.url(""));
    let err = api.download_document("f", 10).await.unwrap_err().checked();
    assert_eq!(err.kind, TelegramErrorKind::TooLarge);
    assert_eq!(api.download_document("f", 100).await.unwrap().len(), 100);
    server.close().await;
    // no Content-Length either: the bytes past the limit tell
    let chunked = FileSpec {
        omit_length: true,
        ..FileSpec::new(vec![b'a'; 100])
    };
    let server = file_server(chunked, "big.txt").await;
    let api = BotApi::new(FAKE_TOKEN, &server.url(""));
    let err = api.download_document("f", 10).await.unwrap_err().checked();
    assert_eq!(err.kind, TelegramErrorKind::TooLarge);
    server.close().await;
    // no path at all
    let server = file_server(FileSpec::new(vec![]), "").await;
    let api = BotApi::new(FAKE_TOKEN, &server.url(""));
    let err = api.download_document("f", 10).await.unwrap_err().checked();
    assert_eq!(err.kind, TelegramErrorKind::NotFound);
    assert_eq!(err.message, "Telegram returned no file path");
    server.close().await;
}

#[tokio::test]
async fn get_updates_passes_offset_and_allowed_updates() {
    let (fake, api) = setup().await;
    fake.text(1, "a");
    fake.text(1, "b");
    let cancel = CancellationToken::new();
    let first = api.get_updates(0, 0, &cancel).await.unwrap();
    assert_eq!(first.len(), 2);
    let call = fake.calls().last().unwrap().clone();
    assert_eq!(call.method, "getUpdates");
    assert_eq!(
        call.body,
        json!({"offset": 0, "timeout": 0, "allowed_updates": ["message", "callback_query"]})
    );
    let next = first[0]["update_id"].as_i64().unwrap() + 1;
    let rest = api.get_updates(next, 0, &cancel).await.unwrap();
    let texts: Vec<&Value> = rest.iter().map(|u| &u["message"]["text"]).collect();
    assert_eq!(texts, [&json!("b")]);
    fake.close().await;
}

#[tokio::test]
async fn an_aborted_get_updates_rejects_without_a_network_error() {
    let (fake, api) = setup().await;
    let cancel = CancellationToken::new();
    let aborting = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        aborting.cancel();
    });
    let started = std::time::Instant::now();
    assert_eq!(
        api.get_updates(0, 50, &cancel).await.unwrap_err().checked(),
        CallError::Aborted
    );
    assert!(started.elapsed() < Duration::from_millis(800));
    fake.close().await;
}

#[tokio::test]
async fn an_error_from_a_400_never_contains_the_token() {
    let (fake, api) = setup().await;
    fake.fail_next(
        "getMe",
        400,
        Some(json!({"ok": false, "error_code": 400, "description": format!("Bad Request: {FAKE_TOKEN} is bad")})),
    );
    let err = clean(
        &telegram(api.get_me(None).await.unwrap_err().checked()),
        FAKE_TOKEN,
    );
    assert_eq!(err.kind, TelegramErrorKind::BadRequest);
    assert_eq!(err.message, "Bad Request: <token> is bad");
    fake.close().await;
}

#[tokio::test]
async fn a_good_status_with_an_unreadable_body_is_a_network_error() {
    let server = TestServer::start().await;
    server.set_handler(&format!("/bot{FAKE_TOKEN}/getMe"), |_| HandlerAnswer {
        status: None,
        data: b"not json".to_vec(),
        content_type: None,
    });
    let api = BotApi::new(FAKE_TOKEN, &server.url(""));
    let err = clean(
        &telegram(api.get_me(None).await.unwrap_err().checked()),
        FAKE_TOKEN,
    );
    assert_eq!(err.kind, TelegramErrorKind::Network);
    assert!(!err.unsent);
    server.close().await;
    // the body breaks off
    let (url, task) = raw_server(
        b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{\"ok\":",
    )
    .await;
    let api = BotApi::new(FAKE_TOKEN, &url);
    let err = telegram(
        api.get_updates(0, 0, &CancellationToken::new())
            .await
            .unwrap_err()
            .checked(),
    );
    let err = clean(&err, FAKE_TOKEN);
    assert_eq!(err.kind, TelegramErrorKind::Network);
    assert!(!err.unsent);
    task.abort();
    // a bad status with an unreadable body names the status
    let (url, task) =
        raw_server(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 5\r\n\r\noops!").await;
    let err = BotApi::new(FAKE_TOKEN, &url)
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (TelegramErrorKind::Server, "HTTP 502")
    );
    task.abort();
    // a good answer whose result isn't what the method returns
    let (url, task) =
        raw_server(b"HTTP/1.1 200 OK\r\ncontent-length: 25\r\n\r\n{\"ok\":true,\"result\":true}")
            .await;
    let err = BotApi::new(FAKE_TOKEN, &url)
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::Network);
    task.abort();
}

#[tokio::test]
async fn a_call_nobody_answers_ends_as_a_network_error_after_the_timeout() {
    let (url, task) = hung_server().await;
    let slow = BotApi::new(FAKE_TOKEN, &url)
        .with_timeouts(Duration::from_millis(50), Duration::from_millis(50));
    let err = slow
        .send_message(1, "x", None, None)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err.kind, TelegramErrorKind::Network);
    assert_eq!(err.message, "Network error: no answer within 0 s");
    assert!(!err.unsent);
    let err = telegram(
        slow.get_updates(0, 0, &CancellationToken::new())
            .await
            .unwrap_err()
            .checked(),
    );
    assert_eq!(err.kind, TelegramErrorKind::Network);
    assert_eq!(
        slow.download_document("f", 10)
            .await
            .unwrap_err()
            .checked()
            .kind,
        TelegramErrorKind::Network
    );
    task.abort();
}

#[tokio::test]
async fn an_abort_ends_get_me_set_my_commands_and_answer_callback_query_as_a_plain_abort() {
    let (url, task) = hung_server().await;
    let hung = BotApi::new(FAKE_TOKEN, &url);
    for which in 0..3 {
        let cancel = CancellationToken::new();
        let aborting = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            aborting.cancel();
        });
        let err = match which {
            0 => hung.get_me(Some(&cancel)).await.map(|_| ()),
            1 => hung.set_my_commands(&[], Some(&cancel)).await,
            _ => hung.answer_callback_query("x", None, Some(&cancel)).await,
        };
        assert_eq!(
            err.map_err(Checked::checked),
            Err(CallError::Aborted),
            "call {which}"
        );
    }
    // cancelled before it starts: an abort at once
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        hung.get_me(Some(&cancel)).await.unwrap_err().checked(),
        CallError::Aborted
    );
    task.abort();
}

#[tokio::test]
async fn the_callers_abort_still_wins_over_the_timeout_wiring() {
    let (url, task) = hung_server().await;
    // a long poll the caller ends is an abort, not a timeout
    let cancel = CancellationToken::new();
    let aborting = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        aborting.cancel();
    });
    let err = BotApi::new(FAKE_TOKEN, &url)
        .get_updates(0, 50, &cancel)
        .await
        .unwrap_err()
        .checked();
    assert_eq!(err, CallError::Aborted);
    // with the abort and the time-out both due, the caller hears the abort
    let quick = BotApi::new(FAKE_TOKEN, &url).with_timeouts(Duration::ZERO, Duration::ZERO);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        quick
            .get_updates(0, 0, &cancel)
            .await
            .unwrap_err()
            .checked(),
        CallError::Aborted
    );
    task.abort();
}

#[tokio::test]
async fn set_my_commands_and_answer_callback_query_send_what_the_bot_says() {
    let (fake, api) = setup().await;
    let commands = [BotCommand {
        command: "status".into(),
        description: "What is running".into(),
    }];
    api.set_my_commands(&commands, None).await.unwrap();
    api.answer_callback_query("q1", None, None).await.unwrap();
    api.answer_callback_query("q2", Some("Stopped."), None)
        .await
        .unwrap();
    let bodies: Vec<(String, Value)> = fake
        .calls()
        .into_iter()
        .map(|c| (c.method, c.body))
        .collect();
    assert_eq!(
        bodies,
        [
            (
                "setMyCommands".to_string(),
                json!({"commands": [{"command": "status", "description": "What is running"}]})
            ),
            (
                "answerCallbackQuery".to_string(),
                json!({"callback_query_id": "q1"})
            ),
            (
                "answerCallbackQuery".to_string(),
                json!({"callback_query_id": "q2", "text": "Stopped."})
            ),
        ]
    );
    fake.close().await;
}

#[tokio::test]
async fn a_trailing_slash_on_the_base_is_dropped() {
    let fake = FakeTelegram::start().await;
    let api = BotApi::new(fake.token(), &format!("{}//", fake.url()));
    assert_eq!(api.get_me(None).await.unwrap().id, FAKE_BOT_ID);
    fake.close().await;
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The files under `rust/crates` whose text matches `pattern`, as `crate/…` paths.
fn files_matching(pattern: &regex::Regex) -> Vec<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    let mut naming: Vec<String> = files
        .iter()
        .filter(|f| pattern.is_match(&std::fs::read_to_string(f).unwrap()))
        .map(|f| {
            f.strip_prefix(crates)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    naming.sort();
    naming
}

/// Where the real Telegram may be named: the client, which only defines it (the only file with its host), and the
/// app's start, which passes the const to the bot outside test runs; no test, example or other module ever may.
const MAY_NAME_THE_REAL_TELEGRAM: [&str; 2] = ["app/src/main.rs", "core/src/telegram/bot_api.rs"];

#[test]
fn only_the_api_client_names_the_real_telegram() {
    // the host
    let host = regex::Regex::new(concat!("api", r"\.", "telegram", r"\.", "org")).unwrap();
    assert_eq!(files_matching(&host), ["core/src/telegram/bot_api.rs"]);
    // and the const that holds it (a whole word: `TURBODL_TELEGRAM_API`, the test hook's variable, is another name)
    let constant = regex::Regex::new(&format!(r"\b{}\b", concat!("TELEGRAM", "_API"))).unwrap();
    assert_eq!(files_matching(&constant), MAY_NAME_THE_REAL_TELEGRAM);
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_the_token_never_reaches_another_server() {
    // the other server logs whatever reaches it
    let elsewhere = TestServer::start().await;
    let target = elsewhere.url("/x");
    let answer = format!("HTTP/1.1 302 Found\r\nlocation: {target}\r\ncontent-length: 0\r\n\r\n");
    let (url, task) = raw_server(answer.into_bytes()).await;
    let api = BotApi::new(FAKE_TOKEN, &url);
    let err = clean(
        &api.send_message(1, "x", None, None)
            .await
            .unwrap_err()
            .checked(),
        FAKE_TOKEN,
    );
    assert_eq!(
        (err.kind, err.message.as_str()),
        (TelegramErrorKind::BadRequest, "HTTP 302")
    );
    let err = clean(
        &telegram(api.get_me(None).await.unwrap_err().checked()),
        FAKE_TOKEN,
    );
    assert_eq!(err.message, "HTTP 302");
    task.abort();
    // the file's address redirects too
    let server = TestServer::start().await;
    server.set_handler(&format!("/bot{FAKE_TOKEN}/getFile"), |_| HandlerAnswer {
        status: None,
        data: json!({"ok": true, "result": {"file_id": "f", "file_path": "a.txt"}})
            .to_string()
            .into_bytes(),
        content_type: Some("application/json".into()),
    });
    server.set_file(
        &format!("/file/bot{FAKE_TOKEN}/a.txt"),
        FileSpec {
            redirect_to: Some(target.clone()),
            ..FileSpec::new(b"nasa".to_vec())
        },
    );
    let err = BotApi::new(FAKE_TOKEN, &server.url(""))
        .download_document("f", 100)
        .await
        .unwrap_err()
        .checked();
    let err = clean(&err, FAKE_TOKEN);
    assert_eq!(
        (err.kind, err.message.as_str()),
        (TelegramErrorKind::BadRequest, "HTTP 302")
    );
    // nothing went there, so no Referer carried the token anywhere
    let reached = elsewhere.requests();
    assert!(
        reached
            .iter()
            .all(|r| r.header("referer").is_none_or(|v| !v.contains(FAKE_TOKEN))),
        "the token went to another server"
    );
    assert_eq!(reached.len(), 0, "a redirect was followed");
    server.close().await;
    elsewhere.close().await;
}

#[tokio::test]
async fn the_file_itself_is_under_the_timeout_and_its_status_is_told() {
    // getFile answers at once; the file never comes within the request timeout
    let stalled = FileSpec {
        delay: Some(Duration::from_secs(5)),
        ..FileSpec::new(b"nasa".to_vec())
    };
    let server = file_server(stalled, "big.txt").await;
    let api = BotApi::new(FAKE_TOKEN, &server.url(""))
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(300));
    let started = std::time::Instant::now();
    let err = api.download_document("f", 100).await.unwrap_err().checked();
    assert_eq!(
        (err.kind, err.message.as_str(), err.unsent),
        (
            TelegramErrorKind::Network,
            "Network error: no answer within 0 s",
            false
        )
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    // the getFile call went through: it was the file that timed out
    assert!(
        server
            .requests()
            .iter()
            .any(|r| r.path == format!("/file/bot{FAKE_TOKEN}/big.txt"))
    );
    server.close().await;
    // a file Telegram won't serve: its status
    for (status, kind) in [
        (404, TelegramErrorKind::NotFound),
        (500, TelegramErrorKind::Server),
        (403, TelegramErrorKind::BadRequest),
    ] {
        let missing = FileSpec {
            status: Some(status),
            ..FileSpec::new(Vec::new())
        };
        let server = file_server(missing, "big.txt").await;
        let err = BotApi::new(FAKE_TOKEN, &server.url(""))
            .download_document("f", 100)
            .await
            .unwrap_err()
            .checked();
        assert_eq!((err.kind, err.message), (kind, format!("HTTP {status}")));
        server.close().await;
    }
}
