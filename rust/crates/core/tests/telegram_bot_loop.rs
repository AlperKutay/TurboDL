//! The bot loop (TS `test/telegram/bot-loop.test.ts`): polling, recovery, pairing, the gate and the state file,
//! against the fake Telegram on real sockets. The loop's own waits (backoff, conflict, 429) are injected: they are
//! recorded and end at once, or hold until the bot stops. The owner's updates go to a stub that answers `/help`,
//! echoes other texts and answers presses, so the gate is what keeps strangers out.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use turbodl_core::api::{ApiInfo, ParsedListRequest};
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::job_record::{JobListener, Unsubscribe};
use turbodl_core::jobs::model::{Job, JobRequest};
use turbodl_core::store::JsonStore;
use turbodl_core::telegram::bot::{
    BotApp, BotClock, BotDefaults, BotHost, BotLink, BotOptions, BotReport, HandleError,
    OwnerHandler, SystemClock, TelegramBot,
};
use turbodl_core::telegram::bot_api::BotApi;
use turbodl_core::telegram::gate::OwnerUpdate;
use turbodl_core::telegram::outbox::SendOpts;
use turbodl_core::telegram::state::{BotStateFile, EMPTY_STATE, OpenJob};
use turbodl_core::telegram::texts::{HELP, PAIRED};
use turbodl_core::telegram::types::{TelegramPairing, TelegramState};
use turbodl_testkit::fake_telegram::{FAKE_BOT_ID, FAKE_TOKEN, FakeCall, FakeTelegram};

use TelegramState::{Conflict, Connecting, Offline, TokenRejected};

/// `TelegramState::Ok` (the bare name is `Result`'s).
const OK: TelegramState = TelegramState::Ok;

const OWNER: i64 = 7;
const CODE: &str = "123456";
const WAIT: Duration = Duration::from_secs(5);

/// Reads the offset in a state file the moment an update is acted on (paired, or handed to the owner handling).
#[derive(Default)]
struct Probe {
    file: Mutex<Option<PathBuf>>,
    seen: Mutex<Vec<Option<i64>>>,
}

impl Probe {
    fn look(&self) {
        let Some(file) = self.file.lock().unwrap().clone() else {
            return;
        };
        let offset = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|state| state["offset"].as_i64());
        self.seen.lock().unwrap().push(offset);
    }

    fn seen(&self) -> Vec<Option<i64>> {
        self.seen.lock().unwrap().clone()
    }
}

/// The service's side: the bound chat, the pairing, and what the bot reports.
#[derive(Default)]
struct Host {
    chat_id: Mutex<Option<u64>>,
    pairing: Mutex<Option<TelegramPairing>>,
    paired: Mutex<Vec<u64>>,
    statuses: Mutex<Vec<(TelegramState, BotReport)>>,
    logs: Mutex<Vec<String>>,
    probe: Arc<Probe>,
    /// The next status call panics.
    broken_status: AtomicBool,
}

impl Host {
    fn states(&self) -> Vec<TelegramState> {
        self.statuses.lock().unwrap().iter().map(|s| s.0).collect()
    }

    fn statuses(&self) -> Vec<(TelegramState, BotReport)> {
        self.statuses.lock().unwrap().clone()
    }

    fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }
}

impl BotHost for Host {
    fn chat_id(&self) -> Option<u64> {
        *self.chat_id.lock().unwrap()
    }

    fn pairing(&self) -> Option<TelegramPairing> {
        self.pairing.lock().unwrap().clone()
    }

    fn paired(&self, chat_id: u64) {
        self.probe.look();
        self.paired.lock().unwrap().push(chat_id);
    }

    fn status(&self, state: TelegramState, report: BotReport) {
        if self.broken_status.swap(false, Ordering::SeqCst) {
            panic!("the status broke");
        }
        self.statuses.lock().unwrap().push((state, report));
    }

    fn log(&self, text: &str) {
        self.logs.lock().unwrap().push(text.to_string());
    }
}

/// The real time, and the loop's waits recorded: they end at once, or hold until the bot stops.
#[derive(Default)]
struct Clock {
    waits: Mutex<Vec<u64>>,
    hold: AtomicBool,
    /// A wait panics.
    broken: AtomicBool,
}

impl Clock {
    fn waits(&self) -> Vec<u64> {
        self.waits.lock().unwrap().clone()
    }
}

impl BotClock for Clock {
    fn now(&self) -> i64 {
        SystemClock.now()
    }

    fn wait(&self, ms: u64, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        self.waits.lock().unwrap().push(ms);
        if self.broken.load(Ordering::SeqCst) {
            panic!("the clock broke");
        }
        if self.hold.load(Ordering::SeqCst) {
            Box::pin(async move { cancel.cancelled().await })
        } else {
            Box::pin(async {})
        }
    }
}

/// The loop tests never reach the app.
struct NoApp;

#[async_trait]
impl BotApp for NoApp {
    async fn info(&self) -> ApiInfo {
        unreachable!("not used in the loop tests")
    }
    fn create_job(&self, _request: JobRequest) -> Result<Job, String> {
        unreachable!("not used in the loop tests")
    }
    fn job(&self, _id: &str) -> Option<Job> {
        None
    }
    fn cancel_job(&self, _id: &str) -> Option<Job> {
        None
    }
    fn follow(&self, _id: &str, _listener: JobListener) -> Option<(Job, Unsubscribe)> {
        None
    }
    fn list(&self) -> Option<ProfileListView> {
        None
    }
    async fn start_list(&self, _request: ParsedListRequest) -> Result<(), String> {
        unreachable!("not used in the loop tests")
    }
    async fn stop_list(&self) {
        unreachable!("not used in the loop tests")
    }
    async fn continue_list(&self) -> Result<(), String> {
        unreachable!("not used in the loop tests")
    }
    async fn close_list(&self) -> Result<(), String> {
        unreachable!("not used in the loop tests")
    }
    fn defaults(&self) -> BotDefaults {
        unreachable!("not used in the loop tests")
    }
}

/// Answers `/help` with the help, fails `/fail` with a text that holds the token, echoes other texts, and answers
/// presses: whatever passes the gate gets a reply.
struct EchoOwner {
    handled: Arc<Mutex<Vec<OwnerUpdate>>>,
    probe: Arc<Probe>,
}

#[async_trait]
impl OwnerHandler for EchoOwner {
    async fn handle(&mut self, update: OwnerUpdate, bot: &BotLink) -> Result<(), HandleError> {
        self.probe.look();
        self.handled.lock().unwrap().push(update.clone());
        match update {
            OwnerUpdate::Message(message) => {
                let text = message.text.unwrap_or_default();
                if text == "/fail" {
                    return Err(format!("could not reach /bot{FAKE_TOKEN}/getFile").into());
                }
                if text == "/panic" {
                    panic!("the owner handling broke");
                }
                if text == "/cancel" {
                    // what the owner handling is given to cancel its own calls with
                    bot.cancel().cancel();
                    return Ok(());
                }
                let reply = if text == "/help" {
                    HELP.to_string()
                } else {
                    format!("seen: {text}")
                };
                bot.send(message.chat.id, reply, SendOpts::default()).await;
            }
            OwnerUpdate::Press { id, .. } => {
                bot.api()
                    .answer_callback_query(&id, None, Some(&bot.cancel()))
                    .await?;
            }
        }
        Ok(())
    }
}

struct Rig {
    fake: FakeTelegram,
    dir: tempfile::TempDir,
    store: Arc<JsonStore<BotStateFile>>,
    host: Arc<Host>,
    clock: Arc<Clock>,
    handled: Arc<Mutex<Vec<OwnerUpdate>>>,
    bots: Mutex<Vec<Arc<TelegramBot>>>,
}

impl Rig {
    async fn new() -> Self {
        let fake = FakeTelegram::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(JsonStore::new(
            dir.path().join("telegram-state.json"),
            Duration::ZERO,
        ));
        let host = Arc::new(Host::default());
        *host.chat_id.lock().unwrap() = Some(OWNER as u64);
        Self {
            fake,
            dir,
            store,
            host,
            clock: Arc::new(Clock::default()),
            handled: Arc::default(),
            bots: Mutex::default(),
        }
    }

    /// The API on the fake, with short cut-offs.
    fn api(&self) -> BotApi {
        BotApi::new(FAKE_TOKEN, self.fake.url())
            .with_timeouts(Duration::from_secs(2), Duration::from_secs(1))
    }

    fn bot(&self) -> Arc<TelegramBot> {
        self.bot_with(self.api(), self.store.clone())
    }

    fn bot_with(&self, api: BotApi, store: Arc<JsonStore<BotStateFile>>) -> Arc<TelegramBot> {
        let bot = Arc::new(self.unkept_bot(api, store));
        self.bots.lock().unwrap().push(bot.clone());
        bot
    }

    /// A bot the rig doesn't stop at the end.
    fn unkept_bot(&self, api: BotApi, store: Arc<JsonStore<BotStateFile>>) -> TelegramBot {
        TelegramBot::new(BotOptions {
            api: Arc::new(api),
            app: Arc::new(NoApp),
            host: self.host.clone(),
            owner: Some(Box::new(EchoOwner {
                handled: self.handled.clone(),
                probe: self.host.probe.clone(),
            })),
            store,
            after_app_start: false,
            clock: self.clock.clone(),
        })
    }

    fn polls(&self) -> Vec<FakeCall> {
        polls(&self.fake.calls())
    }

    async fn until(&self, pred: impl Fn(&FakeTelegram) -> bool) {
        self.fake.wait_for(pred, WAIT).await;
    }

    /// Until a poll asks from `offset` on: every update below it was handled.
    async fn until_offset(&self, offset: i64) {
        self.until(|f| {
            polls(&f.calls())
                .iter()
                .any(|c| c.body["offset"].as_i64() >= Some(offset))
        })
        .await;
    }

    async fn finish(self) {
        let bots = std::mem::take(&mut *self.bots.lock().unwrap());
        for bot in bots {
            bot.stop().await;
        }
        self.fake.close().await;
    }
}

fn polls(calls: &[FakeCall]) -> Vec<FakeCall> {
    calls
        .iter()
        .filter(|c| c.method == "getUpdates")
        .cloned()
        .collect()
}

/// The bot's sends and press answers that went to this chat (TS `repliesTo`).
fn replies_to(fake: &FakeTelegram, chat_id: i64) -> Vec<FakeCall> {
    fake.calls()
        .into_iter()
        .filter(|c| {
            ["sendMessage", "answerCallbackQuery"].contains(&c.method.as_str())
                && (c.body["chat_id"] == json!(chat_id)
                    || c.body.get("callback_query_id").is_some())
        })
        .collect()
}

fn now_ms() -> i64 {
    SystemClock.now()
}

#[tokio::test]
async fn start_reports_ok_with_the_bots_name() {
    let rig = Rig::new().await;
    rig.bot().start();
    let host = rig.host.clone();
    rig.until(|_| host.states().contains(&OK)).await;
    let statuses = rig.host.statuses();
    assert_eq!(statuses[0].0, Connecting);
    let ok = statuses.iter().find(|s| s.0 == OK).unwrap();
    assert_eq!(ok.1.bot.as_deref(), Some("turbodl_test_bot"));
    rig.finish().await;
}

#[tokio::test]
async fn start_never_fails_and_reports_a_bad_connection() {
    let rig = Rig::new().await;
    rig.clock.hold.store(true, Ordering::SeqCst);
    let port = closed_port().await;
    let api = BotApi::new(FAKE_TOKEN, &format!("http://127.0.0.1:{port}"))
        .with_timeouts(Duration::from_millis(500), Duration::from_secs(1));
    let bot = rig.bot_with(api, rig.store.clone());
    bot.start();
    let host = rig.host.clone();
    // a refused connection takes about 2 s on Windows
    rig.fake
        .wait_for(
            |_| host.states().contains(&Offline),
            Duration::from_secs(10),
        )
        .await;
    let offline = rig.host.statuses().into_iter().find(|s| s.0 == Offline);
    assert!(
        offline
            .unwrap()
            .1
            .error
            .unwrap()
            .starts_with("Network error")
    );
    rig.finish().await;
}

#[tokio::test]
async fn commands_are_registered() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| f.calls().iter().any(|c| c.method == "setMyCommands"))
        .await;
    let call = rig
        .fake
        .calls()
        .into_iter()
        .find(|c| c.method == "setMyCommands")
        .unwrap();
    let commands: Vec<&str> = call.body["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["command"].as_str().unwrap())
        .collect();
    assert_eq!(commands, ["status", "stop", "list", "help"]);
    assert_eq!(
        call.body["commands"][0],
        json!({"command": "status", "description": "What is running"})
    );
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    let first = &rig.polls()[0].body;
    assert_eq!(first["offset"], json!(0));
    assert_eq!(first["timeout"], json!(50));
    rig.finish().await;
}

#[tokio::test]
async fn the_offset_survives_a_restart() {
    let rig = Rig::new().await;
    let first = rig.bot();
    first.start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    first.stop().await;
    let before = rig.fake.calls().len();
    rig.bot().start();
    // two polls of the new bot: the first one's answer (if any) was handled before the second went out
    rig.until(|f| polls(&f.calls()[before..]).len() >= 2).await;
    assert_eq!(rig.fake.sent(Some(OWNER)).len(), 1);
    // the handled update is 101: the new bot's first poll asks from 102
    let calls = rig.fake.calls();
    assert_eq!(polls(&calls[before..])[0].body["offset"], json!(102));
    rig.finish().await;
}

#[tokio::test]
async fn a_rejected_token_ends_the_loop_as_token_rejected() {
    let rig = Rig::new().await;
    let api = BotApi::new("1:wrong", rig.fake.url())
        .with_timeouts(Duration::from_secs(2), Duration::from_secs(1));
    let bot = rig.bot_with(api, rig.store.clone());
    bot.start();
    let host = rig.host.clone();
    rig.until(|_| host.states().contains(&TokenRejected)).await;
    let statuses = rig.host.statuses();
    let last = statuses.last().unwrap();
    assert_eq!(last.0, TokenRejected);
    assert!(last.1.error.as_deref().is_some_and(|e| !e.is_empty()));
    // the loop ended: no wait, and the bot stops at once
    assert!(rig.clock.waits().is_empty());
    let started = Instant::now();
    bot.stop().await;
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(rig.clock.waits().is_empty());
    assert_eq!(rig.host.states().last(), Some(&TokenRejected));
    rig.finish().await;
}

#[tokio::test]
async fn conflict_retries_every_30_s() {
    let rig = Rig::new().await;
    rig.fake.fail_next("getUpdates", 409, None);
    rig.fake.fail_next("getUpdates", 409, None);
    rig.bot().start();
    let host = rig.host.clone();
    rig.until(|_| {
        let states = host.states();
        states.contains(&Conflict) && states.last() == Some(&OK)
    })
    .await;
    assert_eq!(rig.clock.waits()[..2], [30_000, 30_000]);
    // a repeated conflict is told once
    assert_eq!(rig.host.states(), [Connecting, OK, Conflict, OK]);
    rig.finish().await;
}

#[tokio::test]
async fn a_rate_limit_waits_for_retry_after() {
    let rig = Rig::new().await;
    rig.fake.fail_next(
        "getUpdates",
        429,
        Some(json!({
            "ok": false, "error_code": 429, "description": "Too Many Requests",
            "parameters": {"retry_after": 7}
        })),
    );
    rig.bot().start();
    let clock = rig.clock.clone();
    rig.until(|f| !clock.waits().is_empty() && polls(&f.calls()).len() >= 2)
        .await;
    assert_eq!(rig.clock.waits()[0], 7000);
    // a rate limit is not a lost connection
    assert!(!rig.host.states().contains(&Offline));
    rig.finish().await;
}

#[tokio::test]
async fn network_failure_backs_off_and_recovers() {
    // TS refuses the first two fetches; here a front drops the first two connections, then passes the rest on
    let rig = Rig::new().await;
    let front = dropping_front(rig.fake.url(), 2).await;
    let api = BotApi::new(FAKE_TOKEN, &front)
        .with_timeouts(Duration::from_secs(2), Duration::from_secs(1));
    rig.bot_with(api, rig.store.clone()).start();
    let host = rig.host.clone();
    rig.until(|_| host.states().contains(&OK)).await;
    let states: Vec<_> = rig
        .host
        .states()
        .into_iter()
        .filter(|s| *s != Connecting)
        .collect();
    assert_eq!(states, [Offline, OK]);
    assert_eq!(rig.clock.waits()[..2], [5000, 10_000]);
    rig.finish().await;
}

#[tokio::test]
async fn the_backoff_doubles_up_to_a_minute_and_resets_after_a_success() {
    let rig = Rig::new().await;
    for _ in 0..6 {
        rig.fake.fail_next("getUpdates", 502, None);
    }
    rig.bot().start();
    let (clock, host) = (rig.clock.clone(), rig.host.clone());
    // six failures, then a poll gets through
    rig.until(|_| clock.waits().len() == 6 && host.states().last() == Some(&OK))
        .await;
    rig.fake.fail_next("getUpdates", 502, None);
    rig.until(|_| clock.waits().len() >= 7).await;
    assert_eq!(
        rig.clock.waits(),
        [5000, 10_000, 20_000, 40_000, 60_000, 60_000, 5000]
    );
    rig.finish().await;
}

#[tokio::test]
async fn pairing_binds_the_chat_that_sends_the_code() {
    let rig = Rig::new().await;
    *rig.host.chat_id.lock().unwrap() = None;
    *rig.host.pairing.lock().unwrap() = Some(TelegramPairing {
        code: CODE.to_string(),
        expires_at: now_ms() + 60_000,
    });
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, &format!("/start {CODE}"));
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(*rig.host.paired.lock().unwrap(), [OWNER as u64]);
    let sent = rig.fake.sent(Some(OWNER));
    assert!(sent[0].text.starts_with(PAIRED));
    assert!(sent[0].text.contains(HELP));
    assert_eq!(sent[0].text, format!("{PAIRED}\n\n{HELP}"));
    rig.finish().await;
}

#[tokio::test]
async fn a_wrong_or_expired_code_gets_no_reply() {
    let rig = Rig::new().await;
    *rig.host.chat_id.lock().unwrap() = None;
    *rig.host.pairing.lock().unwrap() = Some(TelegramPairing {
        code: CODE.to_string(),
        expires_at: now_ms() + 60_000,
    });
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    // a wrong code while the pairing is valid
    rig.fake.text(OWNER, "/start 999999");
    rig.until_offset(102).await;
    // the right code once it expired
    rig.host
        .pairing
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .expires_at = now_ms() - 1;
    rig.fake.text(OWNER, &format!("/start {CODE}"));
    rig.until_offset(103).await;
    assert!(rig.host.paired.lock().unwrap().is_empty());
    assert!(replies_to(&rig.fake, OWNER).is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn nothing_from_an_unbound_chat_gets_a_reply() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(99, "hello");
    rig.fake.text(99, "/status");
    rig.fake.text_in(99, "hi", "group");
    rig.fake.press(99, 5, "x");
    rig.until_offset(106).await;
    assert!(replies_to(&rig.fake, 99).is_empty());
    assert!(
        !rig.fake
            .calls()
            .iter()
            .any(|c| c.method == "answerCallbackQuery")
    );
    assert!(rig.fake.sent(None).is_empty());
    assert!(rig.handled.lock().unwrap().is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn the_owners_help_is_answered_with_the_help() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.fake.sent(Some(OWNER))[0].text, HELP);
    rig.finish().await;
}

#[tokio::test]
async fn the_owners_press_reaches_the_owner_handling() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.press(OWNER, 5, "x");
    rig.until(|f| f.calls().iter().any(|c| c.method == "answerCallbackQuery"))
        .await;
    let handled = rig.handled.lock().unwrap().clone();
    assert!(matches!(
        &handled[..],
        [OwnerUpdate::Press { chat_id: OWNER, message_id: 5, data, .. }] if data == "x"
    ));
    rig.finish().await;
}

#[tokio::test]
async fn a_new_bot_id_empties_the_state() {
    let rig = Rig::new().await;
    rig.store.save(BotStateFile {
        bot_id: Some(1),
        offset: 500,
        jobs: vec![OpenJob {
            job_id: "j".into(),
            chat_id: OWNER,
            message_id: 1,
            kind: "file".into(),
            label: "x".into(),
            ended: false,
            started: false,
        }],
        list: None,
    });
    rig.store.flush().unwrap();
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    assert_eq!(rig.polls()[0].body["offset"], json!(0));
    let saved = rig.store.load(|| EMPTY_STATE);
    assert_eq!(
        saved,
        BotStateFile {
            bot_id: Some(FAKE_BOT_ID),
            ..EMPTY_STATE
        }
    );
    rig.finish().await;
}

#[tokio::test]
async fn the_same_bot_keeps_its_state() {
    let rig = Rig::new().await;
    rig.store.save(BotStateFile {
        bot_id: Some(FAKE_BOT_ID),
        offset: 500,
        jobs: Vec::new(),
        list: None,
    });
    rig.store.flush().unwrap();
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    assert_eq!(rig.polls()[0].body["offset"], json!(500));
    rig.finish().await;
}

#[tokio::test]
async fn the_offset_is_on_disk_before_an_owner_update_is_handled() {
    let rig = Rig::new().await;
    let file = rig.dir.path().join("slow-state.json");
    // a debounce that never fires in the test: only an explicit flush writes the file
    let slow = Arc::new(JsonStore::new(&file, Duration::from_secs(60)));
    *rig.host.probe.file.lock().unwrap() = Some(file.clone());
    rig.bot_with(rig.api(), slow).start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    // read by the owner handling as it got the update
    assert_eq!(rig.host.probe.seen(), [Some(102)]);
    rig.finish().await;
}

#[tokio::test]
async fn the_offset_is_on_disk_before_a_chat_is_paired() {
    let rig = Rig::new().await;
    *rig.host.chat_id.lock().unwrap() = None;
    *rig.host.pairing.lock().unwrap() = Some(TelegramPairing {
        code: CODE.to_string(),
        expires_at: now_ms() + 60_000,
    });
    let file = rig.dir.path().join("slow-state.json");
    let slow = Arc::new(JsonStore::new(&file, Duration::from_secs(60)));
    *rig.host.probe.file.lock().unwrap() = Some(file.clone());
    rig.bot_with(rig.api(), slow).start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, &format!("/start {CODE}"));
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.host.probe.seen(), [Some(102)]);
    rig.finish().await;
}

#[tokio::test]
async fn a_failed_owner_update_is_logged_without_the_token() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/fail");
    let host = rig.host.clone();
    rig.until(|_| {
        host.logs()
            .iter()
            .any(|l| l.starts_with("update 101 failed"))
    })
    .await;
    let logs = rig.host.logs();
    assert!(
        logs.contains(&"update 101 failed: could not reach /bot<token>/getFile".to_string()),
        "{logs:?}"
    );
    assert!(logs.iter().all(|l| !l.contains(FAKE_TOKEN)), "{logs:?}");
    // the loop goes on
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    rig.finish().await;
}

#[tokio::test]
async fn an_unreadable_update_is_skipped_and_the_offset_moves_past_it() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    // a message without its chat: the typed update refuses it
    rig.fake
        .push(json!({"message": {"message_id": 1, "text": "/help"}}));
    // on its own in its batch: the next poll asks past it
    rig.until_offset(102).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.fake.sent(Some(OWNER))[0].text, HELP);
    rig.until_offset(103).await;
    let bot = rig.bots.lock().unwrap()[0].clone();
    bot.stop().await;
    let saved = rig.store.load(|| EMPTY_STATE);
    assert_eq!(saved.offset, 103);
    assert!(
        rig.host
            .logs()
            .iter()
            .any(|l| l.starts_with("update 101 failed: ")),
        "{:?}",
        rig.host.logs()
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_failing_set_my_commands_does_not_stop_the_polling() {
    let rig = Rig::new().await;
    rig.fake.fail_next("setMyCommands", 400, None);
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    assert_eq!(rig.host.states(), [Connecting, OK]);
    assert!(rig.host.logs().iter().any(|l| l.contains("commands")));
    rig.finish().await;
}

#[tokio::test]
async fn a_404_from_get_me_counts_as_a_rejected_token() {
    let rig = Rig::new().await;
    rig.fake.fail_next("getMe", 404, None);
    rig.bot().start();
    let host = rig.host.clone();
    rig.until(|_| host.states().contains(&TokenRejected)).await;
    assert_eq!(rig.host.states().last(), Some(&TokenRejected));
    assert!(rig.clock.waits().is_empty());
    // the loop has ended: stopping is at once, and it never polled
    let started = Instant::now();
    let bot = rig.bots.lock().unwrap()[0].clone();
    bot.stop().await;
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(rig.polls().is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn stopping_while_get_me_hangs_returns_at_once_and_reports_nothing_after() {
    let rig = Rig::new().await;
    let (url, accepted) = hung_server().await;
    let bot = rig.bot_with(BotApi::new(FAKE_TOKEN, &url), rig.store.clone());
    bot.start();
    rig.until(|_| accepted.load(Ordering::SeqCst) > 0).await;
    let seen = rig.host.statuses().len();
    let started = Instant::now();
    bot.stop().await;
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(rig.host.statuses().len(), seen);
    assert!(rig.fake.calls().is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn stop_ends_the_long_poll_at_once() {
    let rig = Rig::new().await;
    let bot = rig.bot();
    bot.start();
    rig.until(|f| f.open_polls() > 0).await;
    let started = Instant::now();
    bot.stop().await;
    assert!(started.elapsed() < Duration::from_millis(500));
    rig.until(|f| f.open_polls() == 0).await;
    rig.finish().await;
}

#[tokio::test]
async fn a_stopped_bot_sends_nothing_more() {
    let rig = Rig::new().await;
    let bot = rig.bot();
    bot.start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    bot.stop().await;
    let calls = rig.fake.calls().len();
    rig.fake.text(OWNER, "late");
    // nothing can come: the loop has ended and the outbox is closed; the pause only gives a stray call its chance
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.fake.calls().len(), calls);
    rig.finish().await;
}

#[tokio::test]
async fn stop_is_idempotent_and_flushes_the_state() {
    let rig = Rig::new().await;
    let file = rig.dir.path().join("slow-state.json");
    let slow = Arc::new(JsonStore::new(&file, Duration::from_secs(60)));
    let bot = rig.bot_with(rig.api(), slow);
    bot.start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    // an update from a stranger only rides the debounce
    rig.fake.text(99, "hello");
    rig.until_offset(102).await;
    bot.stop().await;
    bot.stop().await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["offset"], json!(102));
    rig.finish().await;
}

#[tokio::test]
async fn the_token_is_in_no_log_and_no_status() {
    // getMe answers; every other call loses its connection: a reqwest error in the log and in the status
    let secret = "99:secret-token-loop";
    let rig = Rig::new().await;
    rig.clock.hold.store(true, Ordering::SeqCst);
    let url = get_me_only_server().await;
    let api =
        BotApi::new(secret, &url).with_timeouts(Duration::from_secs(2), Duration::from_secs(1));
    rig.bot_with(api, rig.store.clone()).start();
    let host = rig.host.clone();
    rig.fake
        .wait_for(
            |_| host.states().contains(&Offline),
            Duration::from_secs(10),
        )
        .await;
    let logs = rig.host.logs();
    assert!(
        logs.iter()
            .any(|l| l.starts_with("could not register the commands: Network error")),
        "{logs:?}"
    );
    for text in logs.iter().chain(
        rig.host
            .statuses()
            .iter()
            .filter_map(|s| s.1.error.as_ref()),
    ) {
        assert!(!text.contains("secret-token-loop"), "{text}");
    }
    rig.finish().await;
}

/// A port nothing listens on (as the TS test): one bound and let go could be taken by another test meanwhile.
async fn closed_port() -> u16 {
    1
}

/// A server that takes connections and never answers; it counts them.
async fn hung_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            open.push(socket);
        }
    });
    (url, accepted)
}

/// A front for `target` that drops its first `drop` connections and passes the others on.
async fn dropping_front(target: &str, drop: usize) -> String {
    let target = target.trim_start_matches("http://").to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut dropped = 0;
        while let Ok((mut socket, _)) = listener.accept().await {
            if dropped < drop {
                dropped += 1;
                continue;
            }
            let target = target.clone();
            tokio::spawn(async move {
                if let Ok(mut upstream) = TcpStream::connect(&target).await {
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
                }
            });
        }
    });
    url
}

/// Reads one request: its path, after its headers and body.
async fn read_request(socket: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let length: usize = head
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0);
    while buf.len() < head_end + length {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    head.split_whitespace().nth(1).map(String::from)
}

/// Answers getMe as the fake bot; any other call loses its connection without an answer.
async fn get_me_only_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Some(path) = read_request(&mut socket).await else {
                    return;
                };
                if path.ends_with("/getMe") {
                    let body = json!({
                        "ok": true,
                        "result": {"id": FAKE_BOT_ID, "is_bot": true, "username": "turbodl_test_bot"}
                    })
                    .to_string();
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(answer.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            });
        }
    });
    url
}

#[tokio::test]
async fn an_owner_handling_that_panics_is_logged_and_the_loop_goes_on() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/panic");
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.fake.sent(Some(OWNER))[0].text, HELP);
    assert!(
        rig.host
            .logs()
            .contains(&"update 101 failed: the owner handling broke".to_string()),
        "{:?}",
        rig.host.logs()
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_status_callback_that_panics_is_logged_and_the_loop_goes_on() {
    let rig = Rig::new().await;
    rig.host.broken_status.store(true, Ordering::SeqCst);
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.host.states(), [OK]);
    assert!(
        rig.host
            .logs()
            .contains(&"status callback failed: the status broke".to_string()),
        "{:?}",
        rig.host.logs()
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_loop_that_dies_says_so_and_stop_still_returns() {
    let rig = Rig::new().await;
    rig.clock.broken.store(true, Ordering::SeqCst);
    rig.fake.fail_next("getMe", 502, None);
    let bot = rig.bot();
    bot.start();
    let host = rig.host.clone();
    rig.until(|_| host.logs().iter().any(|l| l.starts_with("bot loop ended")))
        .await;
    assert!(
        rig.host
            .logs()
            .contains(&"bot loop ended: the clock broke".to_string())
    );
    let started = Instant::now();
    bot.stop().await;
    assert!(started.elapsed() < Duration::from_millis(500));
    rig.finish().await;
}

#[tokio::test]
async fn the_owner_handling_cannot_cancel_the_bot() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.text(OWNER, "/cancel");
    // handled, and its batch done: the next poll is the bot's own
    rig.until_offset(102).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.fake.sent(Some(OWNER))[0].text, HELP);
    rig.finish().await;
}

#[tokio::test]
async fn an_update_id_written_as_a_float_still_moves_the_offset() {
    let rig = Rig::new().await;
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake.push_raw(json!({
        "update_id": 101.0,
        "message": {"message_id": 1, "chat": {"id": OWNER, "type": "private"}, "text": "/help"}
    }));
    rig.until_offset(102).await;
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    rig.finish().await;
}

#[tokio::test]
async fn a_batch_with_no_readable_id_is_not_fetched_again_at_once() {
    let rig = Rig::new().await;
    rig.clock.hold.store(true, Ordering::SeqCst);
    rig.bot().start();
    rig.until(|f| !polls(&f.calls()).is_empty()).await;
    rig.fake
        .push_raw(json!({"update_id": "x", "message": {"message_id": 1}}));
    let clock = rig.clock.clone();
    // the loop can't confirm it: it waits as after a network error rather than asking for it again and again
    rig.until(|_| clock.waits().contains(&5000)).await;
    let polls = rig.polls().len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.polls().len(), polls);
    rig.finish().await;
}

#[tokio::test]
async fn a_started_bot_that_is_dropped_stops() {
    let rig = Rig::new().await;
    let bot = rig.unkept_bot(rig.api(), rig.store.clone());
    bot.start();
    rig.until(|f| f.open_polls() > 0).await;
    drop(bot);
    rig.until(|f| f.open_polls() == 0).await;
    let polls = rig.polls().len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.polls().len(), polls);
    rig.finish().await;
}

#[tokio::test]
async fn starting_twice_or_after_stop_keeps_one_loop() {
    let rig = Rig::new().await;
    let bot = rig.bot();
    bot.start();
    bot.start();
    rig.until(|f| f.open_polls() > 0).await;
    rig.fake.text(OWNER, "/help");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    // a few polls later there was never more than one open at once
    rig.until_offset(102).await;
    assert_eq!(rig.fake.max_open_polls(), 1);
    bot.stop().await;
    let calls = rig.fake.calls().len();
    bot.start();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.fake.calls().len(), calls);
    assert_eq!(rig.fake.open_polls(), 0);
    rig.finish().await;
}
