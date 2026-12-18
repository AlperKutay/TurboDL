//! The bot's life in the app (TS `test/telegram/service.test.ts`), against the fake Telegram and local stand-ins: a
//! server that never answers, one that answers with the address it was sent to, and a front that holds every
//! connection until it is told to pass them on to the fake.

mod telegram_rig;

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::session::Crypt;
use turbodl_core::settings::TelegramSettings;
use turbodl_core::telegram::bot::{BotClock, SystemClock};
use turbodl_core::telegram::service::{
    ServiceHost, ServiceOptions, TelegramChange, TelegramService, is_bot_token,
};
use turbodl_core::telegram::texts::{PAIRED, RESTARTED_LINK};
use turbodl_core::telegram::token_store::{LoadedToken, READ_TIMEOUT, TokenStore};
use turbodl_core::telegram::types::{
    PAIRING_MS, TelegramPairResult, TelegramPairing, TelegramState, TelegramStatus,
    TokenChangeError,
};
use turbodl_testkit::fake_telegram::{FAKE_BOT_ID, FAKE_BOT_NAME, FAKE_TOKEN, FakeTelegram};
use turbodl_testkit::{HandlerAnswer, TestServer};

use telegram_rig::{FakeApp, OWNER};

const CHAT: u64 = OWNER as u64;
/// Tokens in @BotFather's format: digits, a colon, 20 or more of [A-Za-z0-9_-].
const TOKEN_A: &str = "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const TOKEN_B: &str = "654321:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
const BAD_FORMAT: &str = "That doesn't look like a bot token from @BotFather.";
const WAIT: Duration = Duration::from_secs(5);

// ---- the system's encryption --------------------------------------------------------------------------------------

/// The system can't encrypt: the token goes to the plain file.
struct Plain;

impl Crypt for Plain {
    fn available(&self) -> bool {
        false
    }

    fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("unused"))
    }

    fn decrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("unused"))
    }
}

#[derive(Clone, Copy)]
enum Answer {
    Locked,
    Hang,
}

/// The system encrypts ("enc:" + the text), with a keyring that answers each read in turn: `Locked` refuses, `Hang`
/// never answers (until the test lets it go); once the list is used up it decrypts.
struct Keyring {
    answers: Vec<Answer>,
    reads: AtomicUsize,
    release: Mutex<mpsc::Receiver<()>>,
    let_go: Mutex<mpsc::Sender<()>>,
}

impl Keyring {
    fn new(answers: &[Answer]) -> Arc<Self> {
        let (let_go, release) = mpsc::channel();
        Arc::new(Self {
            answers: answers.to_vec(),
            reads: AtomicUsize::new(0),
            release: Mutex::new(release),
            let_go: Mutex::new(let_go),
        })
    }

    fn encrypting() -> Arc<Self> {
        Self::new(&[])
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// A read that hangs ends.
    fn let_go(&self) {
        let _ = self.let_go.lock().unwrap().send(());
    }
}

impl Crypt for Keyring {
    fn available(&self) -> bool {
        true
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok([b"enc:".as_slice(), plain].concat())
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let read = self.reads.fetch_add(1, Ordering::SeqCst);
        match self.answers.get(read) {
            Some(Answer::Locked) => Err(io::Error::other("The keyring is locked")),
            Some(Answer::Hang) => {
                let _ = self
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30));
                Err(io::Error::other("let go"))
            }
            None => Ok(sealed[4..].to_vec()),
        }
    }
}

/// The system encrypts, but a save hangs in the keyring until the test lets it go; reads decrypt.
struct HungSave {
    saving: AtomicBool,
    release: Mutex<mpsc::Receiver<()>>,
    let_go: Mutex<mpsc::Sender<()>>,
}

impl HungSave {
    fn new() -> Arc<Self> {
        let (let_go, release) = mpsc::channel();
        Arc::new(Self {
            saving: AtomicBool::new(false),
            release: Mutex::new(release),
            let_go: Mutex::new(let_go),
        })
    }

    fn let_go(&self) {
        let _ = self.let_go.lock().unwrap().send(());
    }
}

impl Crypt for HungSave {
    fn available(&self) -> bool {
        true
    }

    fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        self.saving.store(true, Ordering::SeqCst);
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
        Err(io::Error::other("the keyring gave up"))
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        Ok(sealed[4..].to_vec())
    }
}

// ---- the app ------------------------------------------------------------------------------------------------------

/// The app's side: its settings, what the service told it, and how it saves (merged at once, as the controller does;
/// or as the app does it, one change at a time with the bot applied inside).
struct Host {
    settings: Mutex<TelegramSettings>,
    statuses: Mutex<Vec<TelegramStatus>>,
    logs: Mutex<Vec<String>>,
    /// Set: saving works as the app's settings change, which holds `updating` and applies the service inside.
    service: OnceLock<Weak<TelegramService>>,
    updating: tokio::sync::Mutex<()>,
    /// Set: reading the settings panics with this (a broken app).
    broken: Mutex<Option<String>>,
    me: Weak<Host>,
}

impl Host {
    fn new() -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            settings: Mutex::new(TelegramSettings {
                enabled: true,
                chat_id: Some(CHAT),
            }),
            statuses: Mutex::default(),
            logs: Mutex::default(),
            service: OnceLock::new(),
            updating: tokio::sync::Mutex::new(()),
            broken: Mutex::new(None),
            me: me.clone(),
        })
    }

    fn set(&self, enabled: bool, chat_id: Option<u64>) {
        *self.settings.lock().unwrap() = TelegramSettings { enabled, chat_id };
    }

    fn now(&self) -> TelegramSettings {
        *self.settings.lock().unwrap()
    }

    fn last(&self) -> TelegramStatus {
        self.statuses
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a status")
    }

    fn states(&self) -> Vec<TelegramState> {
        self.statuses
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.state)
            .collect()
    }

    fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }
}

impl ServiceHost for Host {
    fn settings(&self) -> TelegramSettings {
        let broken = self.broken.lock().unwrap().clone();
        if let Some(why) = broken {
            panic!("{why}");
        }
        self.now()
    }

    fn save_settings(&self, change: TelegramChange) -> BoxFuture<'static, Result<(), String>> {
        let host = self.me.upgrade().expect("the host");
        Box::pin(async move {
            let Some(service) = host.service.get().and_then(Weak::upgrade) else {
                let mut settings = host.settings.lock().unwrap();
                *settings = change.applied_to(*settings);
                return Ok(());
            };
            let _one_at_a_time = host.updating.lock().await;
            let (before, after) = {
                let mut settings = host.settings.lock().unwrap();
                let before = *settings;
                *settings = change.applied_to(before);
                (before, *settings)
            };
            if before != after {
                service.apply().await;
            }
            Ok(())
        })
    }

    fn status(&self, status: TelegramStatus) {
        self.statuses.lock().unwrap().push(status);
    }

    fn log(&self, text: &str) {
        self.logs.lock().unwrap().push(text.to_string());
    }
}

// ---- clocks -------------------------------------------------------------------------------------------------------

/// Time moves only when the test moves it.
struct ManualClock {
    now: watch::Sender<i64>,
}

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: watch::Sender::new(SystemClock.now()),
        })
    }

    fn advance(&self, ms: i64) {
        self.now.send_modify(|now| *now += ms);
    }
}

impl BotClock for ManualClock {
    fn now(&self) -> i64 {
        *self.now.borrow()
    }

    fn wait(&self, ms: u64, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        let mut now = self.now.subscribe();
        let deadline = *now.borrow() + ms as i64;
        Box::pin(async move {
            tokio::select! {
                _ = now.wait_for(|now| *now >= deadline) => {}
                _ = cancel.cancelled() => {}
            }
        })
    }
}

/// 10 s further at every read (the outbox's gaps never hold a test up); the waits are real.
struct JumpingClock {
    now: AtomicI64,
}

impl BotClock for JumpingClock {
    fn now(&self) -> i64 {
        self.now.fetch_add(10_000, Ordering::SeqCst) + 10_000
    }

    fn wait(&self, ms: u64, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        SystemClock.wait(ms, cancel)
    }
}

// ---- stand-ins for Telegram ---------------------------------------------------------------------------------------

/// Accepts connections and never answers; counts them, and how many are still open.
struct Hung {
    url: String,
    accepted: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
}

async fn hung() -> Hung {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let open = Arc::new(AtomicUsize::new(0));
    tokio::spawn({
        let (accepted, open) = (accepted.clone(), open.clone());
        async move {
            while let Ok((stream, _)) = listener.accept().await {
                accepted.fetch_add(1, Ordering::SeqCst);
                open.fetch_add(1, Ordering::SeqCst);
                let open = open.clone();
                tokio::spawn(async move {
                    hold(stream).await;
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        }
    });
    Hung {
        url,
        accepted,
        open,
    }
}

/// Reads until the client goes.
async fn hold(mut stream: TcpStream) {
    let mut buf = [0u8; 4096];
    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
}

/// Holds every connection until `reachable`, then passes new ones on to `to`; counts the connections.
struct Switchable {
    url: String,
    reachable: Arc<AtomicBool>,
    attempts: Arc<AtomicUsize>,
}

async fn switchable(to: SocketAddr) -> Switchable {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let reachable = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    tokio::spawn({
        let (reachable, attempts) = (reachable.clone(), attempts.clone());
        async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                attempts.fetch_add(1, Ordering::SeqCst);
                let pass = reachable.load(Ordering::SeqCst);
                tokio::spawn(async move {
                    if !pass {
                        return hold(stream).await;
                    }
                    if let Ok(mut fake) = TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut stream, &mut fake).await;
                    }
                });
            }
        }
    });
    Switchable {
        url,
        reachable,
        attempts,
    }
}

fn fake_addr(fake: &FakeTelegram) -> SocketAddr {
    fake.url().trim_start_matches("http://").parse().unwrap()
}

// ---- the rig ------------------------------------------------------------------------------------------------------

struct Rig {
    fake: FakeTelegram,
    dir: tempfile::TempDir,
    host: Arc<Host>,
    services: Mutex<Vec<Arc<TelegramService>>>,
}

impl Rig {
    async fn new() -> Self {
        let fake = FakeTelegram::start().await;
        fake.accept_token(TOKEN_A);
        fake.accept_token(TOKEN_B);
        Self {
            fake,
            dir: tempfile::tempdir().unwrap(),
            host: Host::new(),
            services: Mutex::default(),
        }
    }

    fn options(&self) -> ServiceOptions {
        ServiceOptions::new(
            self.dir.path(),
            Arc::new(Plain),
            self.fake.url(),
            self.host.clone(),
            FakeApp::new(),
        )
    }

    fn service(&self) -> Arc<TelegramService> {
        self.service_with(|_| {})
    }

    fn service_with(&self, change: impl FnOnce(&mut ServiceOptions)) -> Arc<TelegramService> {
        let mut options = self.options();
        change(&mut options);
        let service = Arc::new(TelegramService::new(options));
        self.services.lock().unwrap().push(service.clone());
        service
    }

    fn save_token(&self, token: &str, crypt: Arc<dyn Crypt>) {
        TokenStore::new(self.dir.path(), crypt)
            .save(Some(token))
            .unwrap();
    }

    fn file_exists(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }

    /// The getUpdates calls the fake got after the first `from` calls.
    fn polls_after(&self, from: usize) -> Vec<String> {
        self.fake.calls()[from..]
            .iter()
            .filter(|c| c.method == "getUpdates")
            .map(|c| c.token.clone())
            .collect()
    }

    fn polls(&self) -> usize {
        self.polls_after(0).len()
    }

    async fn finish(self) {
        let services = std::mem::take(&mut *self.services.lock().unwrap());
        for service in services {
            service.stop().await;
        }
        self.fake.close().await;
    }
}

async fn until(what: &str, pred: impl Fn() -> bool) {
    let end = Instant::now() + WAIT;
    while !pred() {
        assert!(Instant::now() < end, "until timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn status(
    state: TelegramState,
    token_set: bool,
    bot: Option<&str>,
    chat_id: Option<u64>,
    enabled: bool,
) -> TelegramStatus {
    TelegramStatus {
        state,
        token_set,
        bot: bot.map(str::to_string),
        chat_id,
        enabled,
        pairing: None,
        paired_at: None,
        error: None,
    }
}

fn paired(result: TelegramPairResult) -> (Option<String>, TelegramPairing) {
    match result {
        TelegramPairResult::Paired { bot, pairing } => (bot, pairing),
        TelegramPairResult::Refused { error } => panic!("refused: {error}"),
    }
}

fn refused(error: &str) -> TelegramPairResult {
    TelegramPairResult::Refused {
        error: error.to_string(),
    }
}

fn is_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())
}

// ---- the cases ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn no_token_is_no_token_and_starts_nothing() {
    let rig = Rig::new().await;
    let service = rig.service();
    service.start().await;
    assert_eq!(
        service.status(),
        status(TelegramState::NoToken, false, None, Some(CHAT), true)
    );
    assert_eq!(rig.host.last(), service.status());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.fake.calls(), vec![]);
    rig.finish().await;
}

#[tokio::test]
async fn token_and_enabled_starts_the_bot() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    until("ok", || service.status().state == TelegramState::Ok).await;
    assert_eq!(
        service.status(),
        status(
            TelegramState::Ok,
            true,
            Some(FAKE_BOT_NAME),
            Some(CHAT),
            true
        )
    );
    assert!(rig.host.states().contains(&TelegramState::Connecting));
    rig.fake
        .wait_for(|f| f.calls().iter().any(|c| c.method == "getUpdates"), WAIT)
        .await;
    rig.finish().await;
}

#[tokio::test]
async fn replacing_the_token_leaves_one_loop_on_the_new_token() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    // a getUpdates is held by the fake
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    assert_eq!(service.set_token(Some(TOKEN_B)).await, Ok(()));
    let after = rig.fake.calls().len();
    // two polls on the new token: an update ends the first at once
    until("a poll", || !rig.polls_after(after).is_empty()).await;
    rig.fake.text(99, "from a stranger");
    until("two polls", || rig.polls_after(after).len() >= 2).await;
    let polls = rig.polls_after(after);
    assert!(polls.iter().all(|token| token == TOKEN_B), "{polls:?}");
    assert_eq!(rig.fake.max_open_polls(), 1);
    assert_eq!(
        TokenStore::new(rig.dir.path(), Arc::new(Plain))
            .load()
            .await,
        Some(LoadedToken::Token(TOKEN_B.to_string()))
    );
    // the chat stays bound across tokens
    let now = service.status();
    assert_eq!(
        (now.state, now.token_set, now.chat_id),
        (TelegramState::Ok, true, Some(CHAT))
    );
    rig.finish().await;
}

#[tokio::test]
async fn turning_it_off_stops_polling() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    assert_eq!(service.set_enabled(false).await, Ok(()));
    assert!(!rig.host.now().enabled);
    let now = service.status();
    assert_eq!(
        (now.state, now.enabled, now.token_set),
        (TelegramState::Off, false, true)
    );
    // the stopped bot's poll is gone (the fake hears its connection close)
    rig.fake.wait_for(|f| f.open_polls() == 0, WAIT).await;
    let requests = rig.fake.calls().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.fake.calls().len(), requests);
    rig.finish().await;
}

#[tokio::test]
async fn removing_the_token_stops_the_bot_and_forgets_it() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    until("ok", || service.status().state == TelegramState::Ok).await;
    assert_eq!(service.set_token(None).await, Ok(()));
    assert_eq!(
        service.status(),
        status(TelegramState::NoToken, false, None, Some(CHAT), true)
    );
    rig.fake.wait_for(|f| f.open_polls() == 0, WAIT).await;
    assert!(!rig.file_exists("telegram-token"));
    assert!(!rig.file_exists("telegram-token.bin"));
    rig.finish().await;
}

#[tokio::test]
async fn pair_needs_a_token() {
    let rig = Rig::new().await;
    let service = rig.service();
    service.start().await;
    assert_eq!(service.pair().await, refused("Save the bot token first."));
    assert_eq!(service.status().pairing, None);
    rig.finish().await;
}

#[tokio::test]
async fn pairing_binds_turns_the_bot_on_and_clears_the_code() {
    let rig = Rig::new().await;
    rig.host.set(false, None);
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    assert_eq!(service.status().state, TelegramState::Off);
    assert_eq!(rig.fake.calls(), vec![]);
    let before = SystemClock.now();
    let (_, pairing) = paired(service.pair().await);
    assert!(is_code(&pairing.code), "{}", pairing.code);
    assert!(pairing.expires_at >= before + PAIRING_MS);
    assert!(pairing.expires_at <= SystemClock.now() + PAIRING_MS);
    assert_eq!(service.status().pairing, Some(pairing.clone()));
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    rig.fake.text(OWNER, &format!("/start {}", pairing.code));
    until("bound", || rig.host.now().chat_id == Some(CHAT)).await;
    assert!(rig.host.now().enabled);
    until("ok", || service.status().state == TelegramState::Ok).await;
    let now = service.status();
    assert_eq!(
        (now.state, now.chat_id, now.enabled, now.bot.as_deref()),
        (TelegramState::Ok, Some(CHAT), true, Some(FAKE_BOT_NAME))
    );
    assert_eq!(now.pairing, None);
    let paired_at = now.paired_at.expect("pairedAt");
    assert!(paired_at >= before && paired_at <= SystemClock.now());
    // a new code does not take the last pairing back
    paired(service.pair().await);
    assert!(service.status().paired_at.is_some_and(|at| at >= before));
    rig.fake
        .wait_for(|f| f.sent(Some(OWNER)).len() == 1, WAIT)
        .await;
    assert!(rig.fake.sent(Some(OWNER))[0].text.starts_with(PAIRED));
    // the bot goes on answering: the owner's /help is answered
    rig.fake.text(OWNER, "/help");
    rig.fake
        .wait_for(|f| f.sent(Some(OWNER)).len() == 2, WAIT)
        .await;
    rig.finish().await;
}

#[tokio::test]
async fn a_pairing_code_runs_out_after_10_minutes() {
    let rig = Rig::new().await;
    rig.host.set(false, None);
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let telegram = hung().await;
    let clock = ManualClock::new();
    let service = rig.service_with(|o| {
        o.api_base = telegram.url.clone();
        o.clock = clock.clone();
    });
    service.start().await;
    let (_, pairing) = paired(service.pair().await);
    let now = service.status();
    assert_eq!(now.state, TelegramState::Connecting);
    assert_eq!(now.pairing, Some(pairing));
    clock.advance(PAIRING_MS - 1000);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(service.status().pairing.is_some());
    clock.advance(1000);
    until("ran out", || {
        let now = service.status();
        now.pairing.is_none() && now.state == TelegramState::Off
    })
    .await;
    // the bot that ran for the pairing has stopped: every request it made was called off
    assert!(telegram.accepted.load(Ordering::SeqCst) > 0);
    until("called off", || telegram.open.load(Ordering::SeqCst) == 0).await;
    until("told", || rig.host.last().state == TelegramState::Off).await;
    assert_eq!(rig.host.last().pairing, None);
    rig.finish().await;
}

#[tokio::test]
async fn the_fake_telegrams_own_token_is_one_the_app_takes() {
    assert!(is_bot_token(FAKE_TOKEN));
    let own = FakeTelegram::start().await;
    assert_eq!(own.token(), FAKE_TOKEN);
    own.close().await;
}

#[tokio::test]
async fn a_bad_token_format_is_refused() {
    let rig = Rig::new().await;
    let service = rig.service();
    service.start().await;
    let spaced = format!("{TOKEN_A} x");
    for token in [
        "not a token",
        "12:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "123456:short",
        spaced.as_str(),
        "123456:AAAAAAAAAAAAAAAAAAAAAAAA/AAAA",
        // JS `\d` is ASCII only
        "١٢٣٤٥٦:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAé",
        "",
    ] {
        assert_eq!(
            service.set_token(Some(token)).await,
            Err(TokenChangeError::Refused(BAD_FORMAT.to_string())),
            "{token}"
        );
    }
    assert!(!rig.file_exists("telegram-token"));
    assert!(!service.status().token_set);
    rig.finish().await;
}

#[tokio::test]
async fn a_token_is_trimmed_before_it_is_checked_and_saved() {
    let rig = Rig::new().await;
    rig.host.set(false, Some(CHAT));
    let service = rig.service();
    service.start().await;
    assert_eq!(
        service.set_token(Some(&format!("  {TOKEN_A}\n"))).await,
        Ok(())
    );
    assert_eq!(
        std::fs::read_to_string(rig.dir.path().join("telegram-token")).unwrap(),
        TOKEN_A
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_token_change_that_fails_is_a_failure_not_a_refusal() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    until("ok", || service.status().state == TelegramState::Ok).await;
    // a failure whose text names the token that ran and the new one: neither is shown
    *rig.host.broken.lock().unwrap() = Some(format!("the settings broke at {TOKEN_A} {TOKEN_B}"));
    let failed = service.set_token(Some(TOKEN_B)).await;
    *rig.host.broken.lock().unwrap() = None;
    assert_eq!(
        failed,
        Err(TokenChangeError::Failed(
            "the settings broke at <token> <token>".to_string()
        ))
    );
    assert!(
        rig.host.logs().contains(
            &"lifecycle change failed: the settings broke at <token> <token>".to_string()
        ),
        "{:?}",
        rig.host.logs()
    );
    assert!(
        rig.host
            .logs()
            .iter()
            .all(|line| !line.contains(TOKEN_A) && !line.contains(TOKEN_B)),
        "{:?}",
        rig.host.logs()
    );
    // the lifecycle goes on
    service.apply().await;
    until("ok", || service.status().state == TelegramState::Ok).await;
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_id_is_checked() {
    let rig = Rig::new().await;
    let service = rig.service();
    service.start().await;
    assert_eq!(
        service.set_chat(Some(-5)).await,
        Err("A chat id is a whole number above 0.".to_string())
    );
    assert_eq!(rig.host.now().chat_id, Some(CHAT));
    assert_eq!(service.set_chat(Some(42)).await, Ok(()));
    assert_eq!(service.status().chat_id, Some(42));
    assert_eq!(service.set_chat(None).await, Ok(()));
    assert_eq!(rig.host.now().chat_id, None);
    rig.finish().await;
}

#[tokio::test]
async fn the_status_never_holds_the_token() {
    let rig = Rig::new().await;
    // Telegram's answer repeats the address it was sent to, token and all
    let leaky = TestServer::start().await;
    let address = leaky.url(&format!("/bot{TOKEN_A}/getMe"));
    leaky.set_handler(&format!("/bot{TOKEN_A}/getMe"), move |_| HandlerAnswer {
        status: Some(401),
        data: json!({"ok": false, "error_code": 401, "description": format!("Unauthorized: {address}")})
            .to_string()
            .into_bytes(),
        content_type: Some("application/json".to_string()),
    });
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service_with(|o| o.api_base = leaky.url(""));
    service.start().await;
    until("rejected", || {
        service.status().state == TelegramState::TokenRejected
    })
    .await;
    let error = service.status().error.expect("an error");
    assert!(error.contains("Unauthorized"), "{error}");
    let told = [
        serde_json::to_string(&service.status()).unwrap(),
        serde_json::to_string(&*rig.host.statuses.lock().unwrap()).unwrap(),
        rig.host.logs().join("\n"),
        format!("{:?}", rig.host.now()),
    ];
    for text in told {
        assert!(!text.contains(TOKEN_A), "{text}");
    }
    rig.finish().await;
    leaky.close().await;
}

#[tokio::test]
async fn start_never_waits_on_telegram() {
    let rig = Rig::new().await;
    let crypt = Keyring::encrypting();
    rig.save_token(TOKEN_A, crypt.clone());
    let telegram = hung().await;
    let service = rig.service_with(|o| {
        o.crypt = crypt.clone();
        o.api_base = telegram.url.clone();
    });
    tokio::time::timeout(Duration::from_secs(1), service.start())
        .await
        .expect("start waited");
    // the token was read, and the bot is still waiting for Telegram
    let now = service.status();
    assert_eq!(
        (now.state, now.token_set),
        (TelegramState::Connecting, true)
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_token_that_couldnt_be_read_is_read_again_once_the_bot_should_run() {
    let rig = Rig::new().await;
    rig.host.set(false, Some(CHAT));
    // the keyring is locked when the app starts, and unlocked later (a login after the app started)
    let crypt = Keyring::new(&[Answer::Locked]);
    rig.save_token(TOKEN_A, crypt.clone());
    let service = rig.service_with(|o| o.crypt = crypt.clone());
    service.start().await;
    assert_eq!(
        service.status(),
        status(
            TelegramState::TokenUnreadable,
            true,
            None,
            Some(CHAT),
            false
        )
    );
    assert_eq!(crypt.reads(), 1);

    // the bot is off: nothing to read the token for
    service.apply().await;
    assert_eq!(crypt.reads(), 1);

    assert_eq!(service.set_enabled(true).await, Ok(()));
    assert_eq!(crypt.reads(), 2);
    until("ok", || service.status().state == TelegramState::Ok).await;
    assert_eq!(
        service.status(),
        status(
            TelegramState::Ok,
            true,
            Some(FAKE_BOT_NAME),
            Some(CHAT),
            true
        )
    );
    assert!(!rig.host.logs().join("\n").contains(TOKEN_A));
    assert!(
        rig.host
            .logs()
            .contains(&"the saved bot token could be read this time".to_string())
    );
    rig.finish().await;
}

#[tokio::test]
async fn apply_reads_an_unreadable_token_again_when_the_bot_is_on() {
    let rig = Rig::new().await;
    let crypt = Keyring::new(&[Answer::Locked, Answer::Locked]);
    rig.save_token(TOKEN_A, crypt.clone());
    let service = rig.service_with(|o| o.crypt = crypt.clone());
    service.start().await;
    assert_eq!(service.status().state, TelegramState::TokenUnreadable);
    assert!(
        rig.host
            .logs()
            .contains(&"the saved bot token couldn't be read".to_string())
    );
    // still locked
    service.apply().await;
    assert_eq!(crypt.reads(), 2);
    assert_eq!(service.status().state, TelegramState::TokenUnreadable);
    assert_eq!(rig.host.last().state, TelegramState::TokenUnreadable);
    service.apply().await;
    assert_eq!(crypt.reads(), 3);
    until("ok", || service.status().state == TelegramState::Ok).await;
    rig.finish().await;
}

#[tokio::test]
async fn pairing_reads_an_unreadable_token_again() {
    let rig = Rig::new().await;
    rig.host.set(false, None);
    let crypt = Keyring::new(&[Answer::Locked, Answer::Locked]);
    rig.save_token(TOKEN_A, crypt.clone());
    let service = rig.service_with(|o| o.crypt = crypt.clone());
    service.start().await;
    assert_eq!(
        service.pair().await,
        refused("TurboDL couldn't read the saved bot token. Save it again.")
    );
    assert_eq!(crypt.reads(), 2);
    let now = service.status();
    assert_eq!(
        (now.state, now.token_set, now.pairing),
        (TelegramState::TokenUnreadable, true, None)
    );

    let (_, pairing) = paired(service.pair().await);
    assert!(is_code(&pairing.code));
    assert_eq!(crypt.reads(), 3);
    until("ok", || service.status().state == TelegramState::Ok).await;
    let now = service.status();
    assert_eq!(now.pairing.map(|p| p.code), Some(pairing.code));
    assert!(now.token_set);
    assert_eq!(now.bot.as_deref(), Some(FAKE_BOT_NAME));
    rig.finish().await;
}

#[tokio::test(start_paused = true)]
async fn reading_the_token_again_waits_no_longer_than_the_first_read() {
    let rig = Rig::new().await;
    let crypt = Keyring::new(&[Answer::Locked, Answer::Hang]);
    rig.save_token(TOKEN_A, crypt.clone());
    let service = rig.service_with(|o| o.crypt = crypt.clone());
    service.start().await;
    let apply = tokio::spawn({
        let service = service.clone();
        async move { service.apply().await }
    });
    // a running blocking read keeps paused time from moving on its own: the test moves it
    settle().await;
    tokio::time::advance(READ_TIMEOUT - Duration::from_millis(100)).await;
    settle().await;
    assert!(!apply.is_finished());
    tokio::time::advance(Duration::from_millis(200)).await;
    settle().await;
    assert!(apply.is_finished());
    apply.await.unwrap();
    assert_eq!(service.status().state, TelegramState::TokenUnreadable);
    crypt.let_go();
    rig.finish().await;
}

/// Lets the runtime's ready tasks run.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn only_the_first_bot_that_reaches_telegram_since_the_app_started_tells_of_a_restart() {
    let rig = Rig::new().await;
    let state = |job_id: &str| {
        json!({
            "botId": FAKE_BOT_ID,
            "offset": 0,
            // a download that got under way: it goes on in the app after the restart
            "jobs": [{"jobId": job_id, "chatId": OWNER, "messageId": 1, "kind": "file", "label": "a.zip", "started": true}],
            "list": null,
        })
        .to_string()
    };
    let state_file = rig.dir.path().join("telegram-state.json");
    std::fs::write(&state_file, state("lost-in-restart")).unwrap();
    rig.save_token(TOKEN_A, Arc::new(Plain));
    // Telegram can't be reached until `reachable`
    let front = switchable(fake_addr(&rig.fake)).await;
    let service = rig.service_with(|o| {
        o.api_base = front.url.clone();
        // 10 s further at every read: the outbox's gaps never hold the test up
        o.clock = Arc::new(JumpingClock {
            now: AtomicI64::new(SystemClock.now()),
        });
    });
    service.start().await;
    // the first bot never gets an answer, and is turned off: what the last run left open is still to tell
    until("an attempt", || front.attempts.load(Ordering::SeqCst) > 0).await;
    service.set_enabled(false).await.unwrap();
    assert_eq!(rig.fake.sent(Some(OWNER)), vec![]);
    front.reachable.store(true, Ordering::SeqCst);
    service.set_enabled(true).await.unwrap();
    rig.fake
        .wait_for(
            |f| f.sent(Some(OWNER)).iter().any(|m| m.text == RESTARTED_LINK),
            WAIT,
        )
        .await;
    service.set_enabled(false).await.unwrap();
    // a job left open by a bot of this app run: the app let go of it, nothing to tell
    std::fs::write(&state_file, state("ended-this-run")).unwrap();
    let sent = rig.fake.sent(Some(OWNER)).len();
    let polls = rig.polls();
    service.set_enabled(true).await.unwrap();
    until("a poll", || rig.polls() > polls).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.fake.sent(Some(OWNER)).len(), sent);
    rig.finish().await;
}

#[tokio::test]
async fn pairing_while_the_apps_settings_change_runs_completes() {
    let rig = Rig::new().await;
    rig.host.set(false, None);
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    // saving works as the app's: one change at a time, the service applied inside
    rig.host.service.set(Arc::downgrade(&service)).ok().unwrap();
    service.start().await;
    let (_, pairing) = paired(service.pair().await);
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    // a settings change holds the app's lock as the code comes in; another lifecycle change waits behind it
    let held = rig.host.updating.lock().await;
    rig.fake.text(OWNER, &format!("/start {}", pairing.code));
    rig.fake
        .wait_for(|f| f.sent(Some(OWNER)).len() == 1, WAIT)
        .await;
    let toggled = tokio::spawn({
        let service = service.clone();
        async move { service.set_chat(Some(OWNER)).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(held);
    tokio::time::timeout(WAIT, toggled)
        .await
        .expect("the settings change waited for ever")
        .unwrap()
        .unwrap();
    until("bound and on", || {
        rig.host.now()
            == TelegramSettings {
                enabled: true,
                chat_id: Some(CHAT),
            }
    })
    .await;
    until("ok", || service.status().state == TelegramState::Ok).await;
    // and the lifecycle goes on: off stops the bot
    tokio::time::timeout(WAIT, service.set_enabled(false))
        .await
        .expect("turning it off waited for ever")
        .unwrap();
    assert_eq!(service.status().state, TelegramState::Off);
    rig.finish().await;
}

#[tokio::test]
async fn a_paired_chat_counts_at_once_while_its_save_waits() {
    let rig = Rig::new().await;
    rig.host.set(false, None);
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    rig.host.service.set(Arc::downgrade(&service)).ok().unwrap();
    service.start().await;
    let (_, pairing) = paired(service.pair().await);
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    // the app's settings are busy: the paired chat's save waits behind them
    let held = rig.host.updating.lock().await;
    rig.fake.text(OWNER, &format!("/start {}", pairing.code));
    rig.fake
        .wait_for(|f| f.sent(Some(OWNER)).len() == 1, WAIT)
        .await;
    assert_eq!(rig.host.now().chat_id, None);
    // the chat is bound and the bot on, as far as the service is concerned (TS assigns the settings at once)
    let now = service.status();
    assert_eq!((now.chat_id, now.enabled), (Some(CHAT), true));
    // an apply meanwhile keeps the bot, and the owner is answered
    tokio::time::timeout(WAIT, service.apply())
        .await
        .expect("apply waited for ever");
    assert_eq!(rig.fake.open_polls(), 1);
    rig.fake.text(OWNER, "/help");
    rig.fake
        .wait_for(|f| f.sent(Some(OWNER)).len() == 2, WAIT)
        .await;
    drop(held);
    until("saved", || {
        rig.host.now()
            == TelegramSettings {
                enabled: true,
                chat_id: Some(CHAT),
            }
    })
    .await;
    assert_eq!(service.status().state, TelegramState::Ok);
    assert_eq!(rig.fake.max_open_polls(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn turning_it_off_and_on_during_a_poll_leaves_one_loop() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    // a getUpdates is held by the fake
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    // off and at once on again, while that poll is held; then both at the same time
    assert_eq!(service.set_enabled(false).await, Ok(()));
    assert_eq!(service.set_enabled(true).await, Ok(()));
    let (off, on) = tokio::join!(service.set_enabled(false), service.set_enabled(true));
    assert_eq!((off, on), (Ok(()), Ok(())));
    service.apply().await;
    let after = rig.fake.calls().len();
    until("polling", || service.status().state == TelegramState::Ok).await;
    // two polls after the changes: an update ends the first at once
    rig.fake.text(99, "from a stranger");
    until("two polls", || rig.polls_after(after).len() >= 2).await;
    assert!(rig.host.now().enabled);
    assert_eq!(rig.fake.max_open_polls(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn the_quit_stops_the_bot_and_nothing_starts_after_it() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Arc::new(Plain));
    let service = rig.service();
    service.start().await;
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    service.stop().await;
    rig.fake.wait_for(|f| f.open_polls() == 0, WAIT).await;
    assert_eq!(service.pair().await, refused("TurboDL is quitting."));
    service.apply().await;
    assert_eq!(service.set_enabled(true).await, Ok(()));
    let calls = rig.fake.calls().len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.fake.calls().len(), calls);
    assert_eq!(service.status().state, TelegramState::Off);
    rig.finish().await;
}

#[tokio::test]
async fn the_quit_lets_go_of_the_bot_at_once_while_a_lifecycle_change_hangs() {
    let rig = Rig::new().await;
    rig.save_token(TOKEN_A, Keyring::encrypting());
    let crypt = HungSave::new();
    let service = rig.service_with(|o| o.crypt = crypt.clone());
    service.start().await;
    rig.fake.wait_for(|f| f.open_polls() == 1, WAIT).await;
    // a new token's save hangs in the keyring, holding the lifecycle up
    let saving = tokio::spawn({
        let service = service.clone();
        async move { service.set_token(Some(TOKEN_B)).await }
    });
    until("saving", || crypt.saving.load(Ordering::SeqCst)).await;
    // the app's quit gives up waiting for the bot after a moment, and goes on
    assert!(
        tokio::time::timeout(Duration::from_millis(300), service.stop())
            .await
            .is_err()
    );
    // the bot let go at once: it polls no more (a poll the fake held would have ended within a second)
    let polls = rig.polls();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(rig.polls(), polls);
    crypt.let_go();
    let saved = tokio::time::timeout(WAIT, saving).await.unwrap().unwrap();
    assert_eq!(
        saved,
        Err(TokenChangeError::Refused(
            "TurboDL couldn't save the token: the keyring gave up".to_string()
        ))
    );
    assert_eq!(service.status().state, TelegramState::Off);
    rig.finish().await;
}
