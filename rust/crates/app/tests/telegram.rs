//! The Telegram bot in the app (TS `controller.test.ts` `describe("Telegram")`), against the fake Telegram: the
//! snapshot and the events carry the status, pairing from the app binds the chat in the settings and the token stays
//! out of everything the app shows or writes, a saved token runs the bot at start, the API's routes reach the bot,
//! and the quit stops the bot first, so the jobs and the list the quit ends stay open in its state file and the chat
//! gets no "Stopped" for them. Started again on the same folder, the app's bot tells the chat that the link goes on
//! in the app and that the list stopped, with Continue and Close.
//!
//! TS "quitting stops the bot before the list" spies on the two stops; here the order is checked by what it leaves:
//! the list stays active in `telegram-state.json`, with nothing sent. A link already downloading is not ended by the
//! quit (its download comes back queued), so the case of a link the quit does end (yt-dlp reading a page) is
//! `crates/testkit/tests/app_telegram.rs`, where the fake yt-dlp is.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use turbodl_app::core::{
    AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions, TelegramOptions,
};
use turbodl_app::instagram::platform::MemoryCrypt;
use turbodl_core::instagram::session::Crypt;
use turbodl_core::settings::TelegramSettings;
use turbodl_core::telegram::texts::RESTARTED_LINK;
use turbodl_core::telegram::types::{TelegramPairResult, TelegramState, TelegramStatus};
use turbodl_testkit::fake_telegram::{FAKE_BOT_NAME, FakeTelegram, SentMessage};
use turbodl_testkit::{FileSpec, TestServer};

const TOKEN: &str = "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const OWNER: i64 = 7;
const WAIT: Duration = Duration::from_secs(10);

struct App {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
}

impl App {
    /// The app on `root` (settings merged into its settings.json), its bot pointed at `telegram` (None: the default,
    /// where nothing answers).
    async fn start(settings: Value, telegram: Option<&FakeTelegram>) -> Self {
        Self::start_in(tempfile::tempdir().unwrap(), settings, telegram).await
    }

    async fn start_in(
        root: tempfile::TempDir,
        settings: Value,
        telegram: Option<&FakeTelegram>,
    ) -> Self {
        let telegram = telegram.map(|fake| TelegramOptions {
            crypt: Arc::new(MemoryCrypt),
            api_base: fake.url().to_string(),
        });
        Self::start_with(root, settings, telegram).await
    }

    async fn start_with(
        root: tempfile::TempDir,
        settings: Value,
        telegram: Option<TelegramOptions>,
    ) -> Self {
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let mut file = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        for (k, v) in settings.as_object().unwrap() {
            file[k] = v.clone();
        }
        std::fs::write(data.join("settings.json"), file.to_string()).unwrap();
        let core = AppCore::start(
            AppPaths {
                data_dir: data,
                downloads_dir: root.path().join("Downloads"),
            },
            StartOptions {
                port: Some(0),
                version: "0.0.1".into(),
                opener: Arc::new(NoOpener),
                save_debounce: Duration::from_millis(10),
                documents_dir: Some(root.path().join("Documents")),
                extension_dir: Some(root.path().join("extension-src")),
                telegram,
                ..StartOptions::default()
            },
        )
        .await
        .unwrap_or_else(|err| panic!("start: {err}"));
        let events = core.subscribe();
        Self { root, core, events }
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("user")
    }

    fn status(&self) -> TelegramStatus {
        self.core.snapshot().telegram
    }

    /// Every event so far, without waiting.
    fn drain(&mut self) -> Vec<CoreEvent> {
        let mut out = Vec::new();
        while let Some(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }

    fn state_file(&self) -> Value {
        read_json(&self.data().join("telegram-state.json"))
    }

    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let file = read_json(&self.data().join("api.json"));
        let port = file["port"].as_u64().unwrap();
        let token = file["token"].as_str().unwrap();
        let mut req = reqwest::Client::new()
            .request(method, format!("http://127.0.0.1:{port}{path}"))
            .bearer_auth(token);
        if let Some(body) = body {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let res = req.send().await.unwrap();
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

fn read_json(file: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

async fn until(what: &str, pred: impl Fn() -> bool) {
    let end = Instant::now() + WAIT;
    while !pred() {
        assert!(Instant::now() < end, "until timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn telegram_events(events: &[CoreEvent]) -> Vec<TelegramStatus> {
    events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::Telegram(status) => Some(status.clone()),
            _ => None,
        })
        .collect()
}

fn sent_texts(fake: &FakeTelegram) -> Vec<String> {
    fake.sent(Some(OWNER)).into_iter().map(|m| m.text).collect()
}

/// The callback data of the button with this label.
fn button(message: &SentMessage, label: &str) -> String {
    message
        .keyboard
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .find(|b| b["text"] == label)
        .and_then(|b| b["callback_data"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no {label} button on {:?}", message.text))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_snapshot_carries_the_telegram_status() {
    let mut app = App::start(
        json!({ "telegram": { "enabled": false, "chatId": 42 } }),
        None,
    )
    .await;
    until("a telegram event", || {
        app.core.snapshot().telegram.state == TelegramState::NoToken
    })
    .await;
    assert_eq!(
        app.status(),
        TelegramStatus {
            state: TelegramState::NoToken,
            token_set: false,
            bot: None,
            chat_id: Some(42),
            enabled: false,
            pairing: None,
            paired_at: None,
            error: None,
        }
    );
    // the snapshot can show the status a moment before its event is delivered: wait for the event
    let status = app.status();
    let end = Instant::now() + WAIT;
    let mut told = Vec::new();
    loop {
        told.extend(telegram_events(&app.drain()));
        if told.last() == Some(&status) {
            break;
        }
        assert!(
            Instant::now() < end,
            "no telegram event with {status:?}: {told:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    app.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_from_the_app_binds_the_chat_in_settings_and_the_token_stays_out_of_everything_it_shows()
 {
    let fake = FakeTelegram::start().await;
    fake.accept_token(TOKEN);
    let mut app = App::start(json!({}), Some(&fake)).await;
    until("no token", || app.status().state == TelegramState::NoToken).await;
    assert_eq!(
        app.core.telegram_set_token(Some(TOKEN.into())).await,
        Ok(())
    );
    let now = app.status();
    assert_eq!((now.state, now.token_set), (TelegramState::Off, true));
    let code = match app.core.telegram_pair().await {
        TelegramPairResult::Paired { pairing, .. } => pairing.code,
        TelegramPairResult::Refused { error } => panic!("{error}"),
    };
    fake.wait_for(|f| f.calls().iter().any(|c| c.method == "getUpdates"), WAIT)
        .await;
    fake.text(OWNER, &format!("/start {code}"));
    until("bound", || {
        app.core.snapshot().settings.telegram.chat_id == Some(OWNER as u64)
    })
    .await;
    assert!(app.core.snapshot().settings.telegram.enabled);
    until("ok", || app.status().state == TelegramState::Ok).await;
    let now = app.status();
    assert!(now.paired_at.is_some());
    assert_eq!(
        now,
        TelegramStatus {
            state: TelegramState::Ok,
            token_set: true,
            bot: Some(FAKE_BOT_NAME.into()),
            chat_id: Some(OWNER as u64),
            enabled: true,
            pairing: None,
            paired_at: now.paired_at,
            error: None,
        }
    );
    let mut events = app.drain();
    let settings = app.core.snapshot().settings;
    assert!(events.contains(&CoreEvent::Settings(settings)));
    assert_eq!(telegram_events(&events).last(), Some(&app.status()));
    // turning it off in Settings stops the bot
    app.core
        .update_settings(json!({ "telegram": { "enabled": false, "chatId": OWNER } }))
        .await;
    assert_eq!(app.status().state, TelegramState::Off);
    fake.wait_for(|f| f.open_polls() == 0, WAIT).await;
    events.extend(app.drain());
    let snapshot = format!("{:?}", app.core.snapshot());
    app.core.shutdown().await.unwrap();
    for file in ["settings.json", "api.json", "telegram-state.json"] {
        let text = std::fs::read_to_string(app.data().join(file)).unwrap();
        assert!(!text.contains(TOKEN), "{file}");
    }
    assert_eq!(
        std::fs::read_to_string(app.data().join("telegram-token")).unwrap(),
        TOKEN
    );
    assert!(!format!("{events:?}").contains(TOKEN));
    assert!(!snapshot.contains(TOKEN));
    fake.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_token_runs_the_bot_when_the_app_starts_and_the_api_reaches_it() {
    let fake = FakeTelegram::start().await;
    fake.accept_token(TOKEN);
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("user")).unwrap();
    std::fs::write(root.path().join("user").join("telegram-token"), TOKEN).unwrap();
    let app = App::start_in(
        root,
        json!({ "telegram": { "enabled": true, "chatId": OWNER } }),
        Some(&fake),
    )
    .await;
    until("ok", || app.status().state == TelegramState::Ok).await;
    // the owner's /help is answered
    fake.text(OWNER, "/help");
    fake.wait_for(|f| f.sent(Some(OWNER)).len() == 1, WAIT)
        .await;
    let (status, body) = app.api(Method::GET, "/v1/telegram", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"telegram": {"state": "ok", "tokenSet": true, "bot": FAKE_BOT_NAME, "chatId": OWNER, "enabled": true}})
    );
    let (status, info) = app.api(Method::GET, "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        info["features"].as_array().unwrap().last(),
        Some(&json!("telegram"))
    );
    // off through the API: the bot stops, and the settings say so
    let (status, body) = app
        .api(
            Method::POST,
            "/v1/telegram/enabled",
            Some(json!({"enabled": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["telegram"]["state"], "off");
    // only what changed is written: the chat stays bound
    assert_eq!(
        app.core.snapshot().settings.telegram,
        TelegramSettings {
            enabled: false,
            chat_id: Some(OWNER as u64)
        }
    );
    // unpaired through the API: no chat, and on/off as it was
    let (status, body) = app
        .api(
            Method::POST,
            "/v1/telegram/chat",
            Some(json!({"chatId": null})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["telegram"]["chatId"], Value::Null);
    assert_eq!(
        app.core.snapshot().settings.telegram,
        TelegramSettings {
            enabled: false,
            chat_id: None
        }
    );
    assert_eq!(app.status().chat_id, None);
    let (status, body) = app
        .api(
            Method::POST,
            "/v1/telegram/token",
            Some(json!({"token": "nope"})),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "That doesn't look like a bot token from @BotFather."})
        )
    );
    app.core.shutdown().await.unwrap();
    fake.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_quit_stops_the_bot_first_so_its_link_and_list_stay_open_for_the_restart() {
    let fake = FakeTelegram::start().await;
    fake.accept_token(TOKEN);
    // a file that takes a minute to come
    let server = TestServer::start().await;
    let mut slow = FileSpec::new(vec![7u8; 4 * 1024 * 1024]);
    slow.throttle_bytes_per_sec = Some(64 * 1024);
    server.set_file("/big.bin", slow);
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("user")).unwrap();
    std::fs::write(root.path().join("user").join("telegram-token"), TOKEN).unwrap();
    let settings = json!({ "telegram": { "enabled": true, "chatId": OWNER }, "listWait": { "min": 60, "max": 60 } });
    let app = App::start_in(root, settings.clone(), Some(&fake)).await;
    until("ok", || app.status().state == TelegramState::Ok).await;
    // a link: its download is under way, and the bot's entry says so
    fake.text(OWNER, &server.url("/big.bin"));
    until("the link under way", || {
        std::fs::read_to_string(app.data().join("telegram-state.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|state| state["jobs"][0]["started"] == true)
    })
    .await;
    // a list of names, started from its prompt: the bot follows its message
    fake.text(OWNER, "one.user two.user");
    fake.wait_for(
        |f| {
            f.sent(Some(OWNER))
                .iter()
                .any(|m| m.text.starts_with("List: 2 profiles") && m.keyboard.is_some())
        },
        WAIT,
    )
    .await;
    let prompt = fake
        .sent(Some(OWNER))
        .into_iter()
        .rev()
        .find(|m| m.keyboard.is_some())
        .unwrap();
    fake.press(OWNER, prompt.message_id, &button(&prompt, "Start"));
    until("the list followed and going on", || {
        std::fs::read_to_string(app.data().join("telegram-state.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|state| state["list"]["active"] == true)
    })
    .await;
    assert!(app.core.snapshot().profile_list.is_some());
    let sent = sent_texts(&fake);
    app.core.shutdown().await.unwrap();
    let state = app.state_file();
    // the link's entry is left as going on: after the restart the chat is told it goes on in the app
    assert_eq!(state["jobs"].as_array().unwrap().len(), 1, "{state}");
    assert_eq!(state["jobs"][0]["ended"], Value::Null, "{state}");
    // the list too: after the restart the chat is told it stopped with the app
    assert_eq!(state["list"]["active"], true, "{state}");
    // and nothing the quit ended reached the chat
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sent_texts(&fake), sent);
    assert!(
        fake.sent(Some(OWNER))
            .iter()
            .all(|m| !m.text.contains("Stopped")),
        "{:?}",
        sent_texts(&fake)
    );

    // the app starts again on the same folder: the chat is told what the restart did to the link and the list
    let (link_message, list_message) = (
        state["jobs"][0]["messageId"].as_i64().unwrap(),
        state["list"]["messageId"].as_i64().unwrap(),
    );
    let again = App::start_in(app.root, settings, Some(&fake)).await;
    let notice = fake.wait_for(
        |f| {
            f.sent(Some(OWNER))
                .iter()
                .any(|m| m.text == RESTARTED_LINK && m.reply_to == Some(link_message))
        },
        WAIT,
    );
    notice.await;
    fake.wait_for(
        |f| {
            f.sent(Some(OWNER)).iter().any(|m| {
                m.text == "TurboDL restarted; the list stopped at 0/2."
                    && m.reply_to == Some(list_message)
            })
        },
        WAIT,
    )
    .await;
    let reply = fake
        .sent(Some(OWNER))
        .into_iter()
        .find(|m| m.reply_to == Some(list_message) && m.text.starts_with("TurboDL restarted"))
        .unwrap();
    button(&reply, "Continue");
    button(&reply, "Close");
    again.core.shutdown().await.unwrap();
    fake.close().await;
    server.close().await;
}

/// The system's encryption, whose reads hang until the test lets them go (a keyring that never answers).
struct HungRead {
    reading: AtomicBool,
    release: Mutex<mpsc::Receiver<()>>,
    let_go: Mutex<mpsc::Sender<()>>,
}

impl HungRead {
    fn new() -> Arc<Self> {
        let (let_go, release) = mpsc::channel();
        Arc::new(Self {
            reading: AtomicBool::new(false),
            release: Mutex::new(release),
            let_go: Mutex::new(let_go),
        })
    }
}

impl Crypt for HungRead {
    fn available(&self) -> bool {
        true
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        self.reading.store(true, Ordering::SeqCst);
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
        Ok(sealed.to_vec())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_never_waits_on_a_token_read_that_hangs() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    // a sealed token is saved: reading it asks the keyring, which never answers
    std::fs::write(data.join("telegram-token.bin"), TOKEN).unwrap();
    let crypt = HungRead::new();
    let started = Instant::now();
    let app = App::start_with(
        root,
        json!({ "telegram": { "enabled": true, "chatId": OWNER } }),
        Some(TelegramOptions {
            crypt: crypt.clone(),
            // nothing answers there: the bot never gets that far in this test
            ..TelegramOptions::default()
        }),
    )
    .await;
    let took = started.elapsed();
    // the token read did start, and hangs
    until("reading the token", || crypt.reading.load(Ordering::SeqCst)).await;
    assert!(took < Duration::from_secs(2), "the start took {took:?}");
    assert_eq!(app.status().state, TelegramState::Connecting);
    assert!(app.core.snapshot().settings.telegram.enabled);
    let _ = crypt.let_go.lock().unwrap().send(());
    app.core.shutdown().await.unwrap();
}
