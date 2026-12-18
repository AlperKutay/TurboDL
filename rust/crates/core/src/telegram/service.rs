//! The Telegram bot's life in the app (TS `telegram/service.ts`): its token, its pairing code, and one bot at a time
//! that runs while it is on (or a pairing waits for its code) and a token is there.
//!
//! - Lifecycle changes (a token set, an apply after a settings change, the quit) run one after another in a serial
//!   section, each on a task of its own once its turn came, so a caller that stops waiting never cuts one short. A
//!   bot that goes is stopped and awaited before the next starts: there is never more than one long poll.
//! - Nothing here waits on Telegram, and the token is read on a blocking thread for at most [`READ_TIMEOUT`]
//!   (`token_store.rs`): [`TelegramService::start`] never holds up the app's start.
//! - The settings are the app's ([`ServiceHost`]). They are written outside the serial section, then applied: the
//!   app's settings change applies them too, so a save inside the section would wait on itself. A paired chat is
//!   saved on a task of its own: the bot's loop reports it and must not wait for anything that waits for the loop.
//! - The bot reports through a host of its own that knows which bot it serves: a report from a bot that has gone is
//!   ignored (except that any bot reaching Telegram counts as having taken up what the last run left open).
//! - The status never holds the token; every log line and error is scrubbed of it.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use super::bot::{BotApp, BotClock, BotHost, BotOptions, BotReport, SystemClock, TelegramBot};
use super::bot_api::{BotApi, scrub};
use super::panic_message;
use super::state::BotStateFile;
use super::token_store::{LoadedToken, READ_TIMEOUT, TokenStore};
use super::types::{
    PAIRING_MS, TelegramPairResult, TelegramPairing, TelegramState, TelegramStatus,
    TokenChangeError, chat_id_problem,
};
use crate::consts::QUITTING;
use crate::instagram::json::js_trim;
use crate::instagram::profile_list::ProfileListView;
use crate::instagram::session::Crypt;
use crate::settings::TelegramSettings;
use crate::store::JsonStore;

pub const BAD_TOKEN: &str = "That doesn't look like a bot token from @BotFather.";
pub const NO_TOKEN: &str = "Save the bot token first.";
pub const UNREADABLE: &str = "TurboDL couldn't read the saved bot token. Save it again.";

/// How long the bot state file's saves wait before writing (TS `JsonStore`'s default).
pub const STATE_DEBOUNCE: Duration = Duration::from_millis(300);

/// What @BotFather hands out (TS `TOKEN_FORMAT`, `/^\d{3,20}:[A-Za-z0-9_-]{20,100}$/`): the bot's number, a colon
/// and a secret, in ASCII.
pub fn is_bot_token(text: &str) -> bool {
    let Some((id, secret)) = text.split_once(':') else {
        return false;
    };
    (3..=20).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_digit())
        && (20..=100).contains(&secret.len())
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A change to the bot's settings: only the fields that are `Some` change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TelegramChange {
    pub enabled: Option<bool>,
    pub chat_id: Option<Option<u64>>,
}

impl TelegramChange {
    /// `settings` with this change.
    pub fn applied_to(self, settings: TelegramSettings) -> TelegramSettings {
        TelegramSettings {
            enabled: self.enabled.unwrap_or(settings.enabled),
            chat_id: self.chat_id.unwrap_or(settings.chat_id),
        }
    }
}

/// What the service needs of the app (TS `TelegramServiceDeps`' callbacks).
pub trait ServiceHost: Send + Sync {
    /// The bot's settings as they are now (cheap: the bot reads the chat for every update).
    fn settings(&self) -> TelegramSettings;
    /// Merges the change into the settings and saves them, as a settings change from the window does. Never called
    /// inside the serial section.
    fn save_settings(&self, change: TelegramChange) -> BoxFuture<'static, Result<(), String>>;
    /// The status changed.
    fn status(&self, status: TelegramStatus);
    /// A line for the app's log, already scrubbed of the token.
    fn log(&self, text: &str);
}

pub struct ServiceOptions {
    /// Where the token files and `telegram-state.json` go.
    pub user_data_dir: PathBuf,
    /// The system's encryption for the token file; one that isn't available keeps a plain file.
    pub crypt: Arc<dyn Crypt>,
    /// The Bot API's address. There is no default: only the app's start names Telegram's own.
    pub api_base: String,
    pub host: Arc<dyn ServiceHost>,
    pub app: Arc<dyn BotApp>,
    /// The clock of the pairing and the bots (their waits too).
    pub clock: Arc<dyn BotClock>,
    /// How long a token read may take.
    pub read_timeout: Duration,
    pub state_debounce: Duration,
}

impl ServiceOptions {
    /// The options with the system clock, [`READ_TIMEOUT`] and [`STATE_DEBOUNCE`].
    pub fn new(
        user_data_dir: impl Into<PathBuf>,
        crypt: Arc<dyn Crypt>,
        api_base: &str,
        host: Arc<dyn ServiceHost>,
        app: Arc<dyn BotApp>,
    ) -> Self {
        Self {
            user_data_dir: user_data_dir.into(),
            crypt,
            api_base: api_base.to_string(),
            host,
            app,
            clock: Arc::new(SystemClock),
            read_timeout: READ_TIMEOUT,
            state_debounce: STATE_DEBOUNCE,
        }
    }
}

/// The bot that runs, the token it runs with, and which bot it is.
struct Running {
    bot: Arc<TelegramBot>,
    token: String,
    generation: u64,
}

struct Pairing {
    pairing: TelegramPairing,
    generation: u64,
    /// Ends the pairing's timer.
    timer: CancellationToken,
}

struct State {
    token: Option<String>,
    /// A token file is there, but it couldn't be read.
    unreadable: bool,
    /// The saved token is known (read, or set since).
    loaded: bool,
    /// Bumped by `set_token`: a read that started before it must not undo it.
    token_version: u64,
    bot: Option<Running>,
    /// The bot's own state while it runs, and the error that goes with it.
    bot_state: TelegramState,
    bot_error: Option<String>,
    /// The bot's @name, as getMe said, for the token it was said for.
    bot_name: Option<(String, String)>,
    pairing: Option<Pairing>,
    /// When the last pairing succeeded.
    paired_at: Option<i64>,
    /// The paired chat's settings change while the app saves it, numbered: until the save returns, the service
    /// counts it as made (TS assigns the settings at once), so the bot isn't stopped and the chat isn't ignored.
    pending: Option<(u64, TelegramChange)>,
    /// Numbers the bots and the pairings.
    generations: u64,
}

struct Shared {
    host: Arc<dyn ServiceHost>,
    app: Arc<dyn BotApp>,
    clock: Arc<dyn BotClock>,
    api_base: String,
    tokens: TokenStore,
    /// The bot's state file, kept by every bot in turn.
    store: Arc<JsonStore<BotStateFile>>,
    handle: Handle,
    /// Lifecycle changes, one after another.
    serial: Arc<tokio::sync::Mutex<()>>,
    /// Short: never held across an await or a call into a bot.
    state: Mutex<State>,
    /// A status is made and told under it, so an older one never lands after a newer one.
    publishing: Mutex<()>,
    started: AtomicBool,
    closed: AtomicBool,
    /// A bot reached Telegram in this run of the app, and so took up what the last run left open (a bot reports ok
    /// as it recovers). Until then every new bot may tell of a restart: one turned off or refused before it got there
    /// told nothing.
    recovered: AtomicBool,
    me: Weak<Shared>,
}

/// The Telegram bot's life in the app; see the module's doc.
pub struct TelegramService {
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A six-digit code from the system's randomness (TS `randomInt(0, 1_000_000)`), without a bias.
fn pairing_code() -> String {
    // the largest multiple of a million a u32 holds
    const LIMIT: u32 = 4_294_000_000;
    let n = loop {
        match getrandom::u32() {
            Ok(n) if n < LIMIT => break n % 1_000_000,
            Ok(_) => continue,
            // the system's randomness failed (never seen in practice): the process's own
            Err(_) => break fastrand::u32(0..1_000_000),
        }
    };
    format!("{n:06}")
}

impl TelegramService {
    /// The service, its bot not running yet ([`TelegramService::start`]). Call inside the tokio runtime the bots run
    /// on.
    pub fn new(o: ServiceOptions) -> Self {
        let tokens = TokenStore::new(&o.user_data_dir, o.crypt).with_timeout(o.read_timeout);
        let store = Arc::new(JsonStore::new(
            o.user_data_dir.join("telegram-state.json"),
            o.state_debounce,
        ));
        let shared = Arc::new_cyclic(|me| Shared {
            host: o.host,
            app: o.app,
            clock: o.clock,
            api_base: o.api_base,
            tokens,
            store,
            handle: Handle::current(),
            serial: Arc::new(tokio::sync::Mutex::new(())),
            state: Mutex::new(State {
                token: None,
                unreadable: false,
                loaded: false,
                token_version: 0,
                bot: None,
                bot_state: TelegramState::Connecting,
                bot_error: None,
                bot_name: None,
                pairing: None,
                paired_at: None,
                pending: None,
                generations: 0,
            }),
            publishing: Mutex::new(()),
            started: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            recovered: AtomicBool::new(false),
            me: me.clone(),
        });
        Self { shared }
    }

    /// Reads the token (never longer than the read timeout), then runs the bot if it should run. Once; never after
    /// [`TelegramService::stop`].
    pub async fn start(&self) {
        let s = &self.shared;
        if s.closed.load(Ordering::SeqCst) || s.started.swap(true, Ordering::SeqCst) {
            return;
        }
        s.read_token().await;
        s.state().loaded = true;
        // not apply(): the token was just read, a second try now would only wait on the keyring again
        let _ = s.serial(|s| async move { s.reconcile().await }).await;
    }

    /// After a settings change: starts, stops or keeps the bot. A token that couldn't be read is read again first
    /// when the bot should run (the keyring may have been unlocked since, as at a login after the app started).
    pub async fn apply(&self) {
        self.shared.apply().await;
    }

    pub fn status(&self) -> TelegramStatus {
        self.shared.status()
    }

    /// Saves the token (trimmed; None removes it) and runs the bot on it: the old one goes first. A change that
    /// failed (it panicked) is [`TokenChangeError::Failed`] with its text, as TS's rejected promise.
    pub async fn set_token(&self, token: Option<&str>) -> Result<(), TokenChangeError> {
        let value = token.map(|t| js_trim(t).to_string());
        if value.as_deref().is_some_and(|v| !is_bot_token(v)) {
            return Err(TokenChangeError::Refused(BAD_TOKEN.to_string()));
        }
        // the failure's text goes to the API and the command line: without the new token, the saved one or the
        // running bot's, before or after
        let mut tokens: Vec<String> = value.iter().cloned().collect();
        tokens.extend(self.shared.tokens_in_use());
        self.shared
            .serial_scrubbed(tokens, |s| async move { s.set_token(value).await })
            .await
            .map_err(TokenChangeError::Failed)
            .and_then(|saved| saved.map_err(TokenChangeError::Refused))
    }

    /// Binds the chat (None: unbinds it); a chat bound by hand ends the pairing.
    pub async fn set_chat(&self, chat_id: Option<i64>) -> Result<(), String> {
        let chat_id = match chat_id {
            None => None,
            Some(id) => {
                if let Some(problem) = chat_id_problem(&Value::from(id)) {
                    return Err(problem.to_string());
                }
                self.shared.end_pairing();
                Some(u64::try_from(id).map_err(|_| super::types::CHAT_ID_PROBLEM.to_string())?)
            }
        };
        self.shared
            .save(TelegramChange {
                chat_id: Some(chat_id),
                ..TelegramChange::default()
            })
            .await
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.shared
            .save(TelegramChange {
                enabled: Some(enabled),
                ..TelegramChange::default()
            })
            .await
    }

    /// A code the chat to bind sends the bot (`/start <code>`), valid for 10 minutes; the bot runs meanwhile.
    pub async fn pair(&self) -> TelegramPairResult {
        let s = &self.shared;
        let refused = |error: &str| TelegramPairResult::Refused {
            error: error.to_string(),
        };
        if s.is_closed() {
            return refused(QUITTING);
        }
        // a pairing wants the bot to run: a token that couldn't be read gets another try
        if s.state().unreadable {
            let _ = s.serial(|s| async move { s.retry_token(true).await }).await;
        }
        if s.is_closed() {
            return refused(QUITTING);
        }
        let pairing = {
            let mut state = s.state();
            // a quit that began since the check above: no pairing after it (`stop` marks itself closed first)
            if s.is_closed() {
                return refused(QUITTING);
            }
            if state.unreadable {
                return refused(UNREADABLE);
            }
            if state.token.is_none() {
                return refused(NO_TOKEN);
            }
            let pairing = TelegramPairing {
                code: pairing_code(),
                expires_at: s.clock.now() + PAIRING_MS,
            };
            end_pairing(&mut state);
            state.generations += 1;
            let generation = state.generations;
            let timer = CancellationToken::new();
            state.pairing = Some(Pairing {
                pairing: pairing.clone(),
                generation,
                timer: timer.clone(),
            });
            let (clock, me) = (s.clock.clone(), s.me.clone());
            s.handle.spawn(async move {
                clock.wait(PAIRING_MS as u64, timer.clone()).await;
                if timer.is_cancelled() {
                    return;
                }
                if let Some(s) = me.upgrade() {
                    s.pairing_ran_out(generation).await;
                }
            });
            pairing
        };
        s.apply().await;
        TelegramPairResult::Paired {
            bot: s.name(),
            pairing,
        }
    }

    /// The profile list changed (the app's list hook): the running bot follows it.
    pub fn list_changed(&self, list: Option<ProfileListView>) {
        if let Some(bot) = self.shared.bot() {
            bot.list_changed(list);
        }
    }

    /// Something to tell the chat about the list (the app's notify hook).
    pub fn list_notice(&self, text: &str) {
        if let Some(bot) = self.shared.bot() {
            bot.list_notice(text);
        }
    }

    /// Stops the bot for good (the app quits); nothing starts after it. The running bot lets go of the app at once
    /// (its jobs, its outbox, its poll), even while a lifecycle change is still running: the quit that goes on right
    /// after (and ends the running jobs) never reaches it. Its stop then takes its turn in the serial section, and goes
    /// on even if the caller stops waiting.
    pub async fn stop(&self) {
        let s = &self.shared;
        s.closed.store(true, Ordering::SeqCst);
        s.end_pairing();
        if let Some(bot) = s.bot() {
            // the stop's first steps happen as it is first polled; the rest is the serial section's stop below
            let _ = bot.stop().now_or_never();
        }
        let s = s.clone();
        let stop = s
            .handle
            .clone()
            .spawn(async move { s.serial(|s| async move { s.stop_bot().await }).await.ok() });
        let _ = stop.await;
    }
}

fn end_pairing(state: &mut State) {
    if let Some(pairing) = state.pairing.take() {
        pairing.timer.cancel();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// The saved token and the running bot's.
    fn tokens_in_use(&self) -> Vec<String> {
        let state = self.state();
        [
            state.token.clone(),
            state.bot.as_ref().map(|running| running.token.clone()),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn bot(&self) -> Option<Arc<TelegramBot>> {
        self.state().bot.as_ref().map(|running| running.bot.clone())
    }

    /// Runs `work` after every change before it, on a task of its own once its turn came; the panic's text when it
    /// panicked (logged).
    async fn serial<T, F, Fut>(self: &Arc<Self>, work: F) -> Result<T, String>
    where
        F: FnOnce(Arc<Shared>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.serial_scrubbed(Vec::new(), work).await
    }

    /// [`Shared::serial`], with a panic's text (logged and returned) scrubbed of `tokens` too, besides the saved and
    /// the running bot's then: a token change names the old and the new token, which the state may no longer hold.
    async fn serial_scrubbed<T, F, Fut>(
        self: &Arc<Self>,
        mut tokens: Vec<String>,
        work: F,
    ) -> Result<T, String>
    where
        F: FnOnce(Arc<Shared>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let turn = self.serial.clone().lock_owned().await;
        let work = work(self.clone());
        let task = self.handle.spawn(async move {
            let _one_at_a_time = turn;
            work.await
        });
        match task.await {
            Ok(done) => Ok(done),
            Err(err) => {
                let why = if err.is_panic() {
                    panic_message(&*err.into_panic())
                } else {
                    err.to_string()
                };
                tokens.extend(self.tokens_in_use());
                let why = tokens.iter().fold(why, |why, token| scrub(&why, token));
                self.log(&format!("lifecycle change failed: {why}"));
                Err(why)
            }
        }
    }

    async fn apply(self: &Arc<Self>) {
        let _ = self
            .serial(|s| async move {
                s.retry_token(false).await;
                s.reconcile().await;
            })
            .await;
    }

    /// In the serial section: the token saved, then the bot on it.
    async fn set_token(self: &Arc<Self>, value: Option<String>) -> Result<(), String> {
        let saved = {
            let (tokens, value) = (self.tokens.clone(), value.clone());
            tokio::task::spawn_blocking(move || tokens.save(value.as_deref()))
                .await
                .map_err(|err| err.to_string())
                .and_then(|saved| saved.map_err(|err| err.to_string()))
        };
        if let Err(err) = saved {
            let err = match &value {
                Some(token) => scrub(&err, token),
                None => err,
            };
            return Err(format!("TurboDL couldn't save the token: {err}"));
        }
        {
            let mut state = self.state();
            state.token_version += 1;
            state.token = value.clone();
            state.unreadable = false;
            state.loaded = true;
            if value.is_none() {
                end_pairing(&mut state);
            }
        }
        // a new token is a new bot (one that was refused gets another try with it): the old one goes first
        self.stop_bot().await;
        self.reconcile().await;
        Ok(())
    }

    /// A settings change, then the bot as the settings now want it.
    async fn save(self: &Arc<Self>, change: TelegramChange) -> Result<(), String> {
        if let Err(err) = self.host.save_settings(change).await {
            return Err(format!("TurboDL couldn't save the settings: {err}"));
        }
        self.apply().await;
        Ok(())
    }

    /// The app's settings, with the paired chat's change while it is being saved. The pending change is read first
    /// (a save that lands in between then shows in the app's settings), and the app's settings never under the state
    /// lock.
    fn settings(&self) -> TelegramSettings {
        let pending = self.state().pending.map(|(_, change)| change);
        let settings = self.host.settings();
        match pending {
            Some(change) => change.applied_to(settings),
            None => settings,
        }
    }

    fn status(&self) -> TelegramStatus {
        let settings = self.settings();
        let now = self.clock.now();
        let state = self.state();
        let pairing = active(&state, now).cloned();
        let current = if state.unreadable {
            TelegramState::TokenUnreadable
        } else if !state.loaded {
            if settings.enabled || pairing.is_some() {
                TelegramState::Connecting
            } else {
                TelegramState::Off
            }
        } else if state.token.is_none() {
            TelegramState::NoToken
        } else if state.bot.is_some() {
            state.bot_state
        } else {
            TelegramState::Off
        };
        let error = state
            .bot
            .as_ref()
            .and(state.bot_error.as_deref())
            .filter(|error| !error.is_empty())
            .map(|error| scrubbed(&state, error));
        TelegramStatus {
            state: current,
            token_set: state.token.is_some() || state.unreadable,
            bot: name(&state),
            chat_id: settings.chat_id,
            enabled: settings.enabled,
            pairing,
            paired_at: state.paired_at,
            error,
        }
    }

    /// The bot should run: it is on, or a pairing waits for its code.
    fn wanted(&self) -> bool {
        let enabled = self.settings().enabled;
        enabled || self.active_pairing().is_some()
    }

    fn name(&self) -> Option<String> {
        name(&self.state())
    }

    fn active_pairing(&self) -> Option<TelegramPairing> {
        let now = self.clock.now();
        active(&self.state(), now).cloned()
    }

    fn end_pairing(&self) {
        end_pairing(&mut self.state());
    }

    async fn pairing_ran_out(self: &Arc<Self>, generation: u64) {
        {
            let mut state = self.state();
            if state.pairing.as_ref().map(|p| p.generation) != Some(generation) {
                return;
            }
            end_pairing(&mut state);
        }
        self.apply().await;
    }

    /// The chat that sent the code is bound and the bot stays on; the code is used up. Called on the bot's loop: the
    /// settings are saved on a task of their own.
    fn paired(&self, chat_id: u64) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let change = TelegramChange {
            enabled: Some(true),
            chat_id: Some(Some(chat_id)),
        };
        let number = {
            let mut state = self.state();
            state.paired_at = Some(self.clock.now());
            end_pairing(&mut state);
            state.generations += 1;
            state.pending = Some((state.generations, change));
            state.generations
        };
        self.handle.spawn(async move {
            // the change counts at once; the bot keeps running for the chat it now answers
            let saved = me.host.save_settings(change).await;
            {
                let mut state = me.state();
                if state.pending.is_some_and(|(n, _)| n == number) {
                    state.pending = None;
                }
            }
            if let Err(err) = saved {
                me.log(&format!("could not save the paired chat: {err}"));
            }
            // saved or not, the bot as the settings now want it
            me.apply().await;
        });
    }

    /// A bot's report: any bot reaching Telegram took up what the last run left open; only the running bot's state
    /// is shown.
    fn bot_status(&self, generation: u64, token: &str, current: TelegramState, report: BotReport) {
        if current == TelegramState::Ok {
            self.recovered.store(true, Ordering::SeqCst);
        }
        {
            let mut state = self.state();
            if state.bot.as_ref().map(|r| r.generation) != Some(generation) {
                return;
            }
            state.bot_state = current;
            state.bot_error = report.error;
            if let Some(bot) = report.bot {
                state.bot_name = Some((token.to_string(), bot));
            }
        }
        self.publish();
    }

    /// Reads the saved token (never longer than the read timeout); a token set meanwhile is newer than the one read.
    async fn read_token(&self) {
        let version = self.state().token_version;
        let loaded = self.tokens.load().await;
        let unreadable = {
            let mut state = self.state();
            if version != state.token_version {
                return;
            }
            state.token = match &loaded {
                Some(LoadedToken::Token(token)) => Some(token.clone()),
                _ => None,
            };
            state.unreadable = loaded == Some(LoadedToken::Unreadable);
            state.unreadable
        };
        if unreadable {
            self.log("the saved bot token couldn't be read");
        }
    }

    /// In the serial section only: a token that couldn't be read is read again when the bot should run (or will, for
    /// a pairing).
    async fn retry_token(&self, for_pairing: bool) {
        {
            let state = self.state();
            if !state.unreadable || self.is_closed() || !state.loaded {
                return;
            }
        }
        if !(for_pairing || self.wanted()) {
            return;
        }
        self.read_token().await;
        if !self.state().unreadable {
            self.log("the saved bot token could be read this time");
        }
    }

    /// In the serial section only: the bot as the token and settings want it, then the status.
    async fn reconcile(self: &Arc<Self>) {
        let wanted = self.wanted();
        let (token, stale) = {
            let state = self.state();
            let token = if self.is_closed() || !state.loaded || !wanted {
                None
            } else {
                state.token.clone()
            };
            let stale = state
                .bot
                .as_ref()
                .is_some_and(|running| Some(&running.token) != token.as_ref());
            (token, stale)
        };
        if stale {
            self.stop_bot().await;
        }
        let idle = self.state().bot.is_none();
        // a quit that began meanwhile (it may have let go of the old bot already) starts nothing
        if let Some(token) = token
            && idle
            && !self.is_closed()
        {
            self.start_bot(token);
        }
        self.publish();
    }

    /// In the serial section only: a bot on `token`, built and started at once.
    fn start_bot(&self, token: String) {
        let generation = {
            let mut state = self.state();
            state.generations += 1;
            state.generations
        };
        let bot = Arc::new(TelegramBot::new(BotOptions {
            api: Arc::new(BotApi::new(&token, &self.api_base)),
            app: self.app.clone(),
            host: Arc::new(BotSide {
                service: self.me.clone(),
                generation,
                token: token.clone(),
            }),
            owner: None,
            store: self.store.clone(),
            after_app_start: !self.recovered.load(Ordering::SeqCst),
            clock: self.clock.clone(),
        }));
        {
            let mut state = self.state();
            state.bot = Some(Running {
                bot: bot.clone(),
                token,
                generation,
            });
            state.bot_state = TelegramState::Connecting;
            state.bot_error = None;
        }
        bot.start();
    }

    /// In the serial section only: the running bot stops, and is awaited.
    async fn stop_bot(&self) {
        let running = {
            let mut state = self.state();
            state.bot_error = None;
            state.bot.take()
        };
        if let Some(running) = running {
            running.bot.stop().await;
        }
    }

    fn publish(&self) {
        let _in_order = lock(&self.publishing);
        let status = self.status();
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.host.status(status))) {
            self.log(&format!(
                "status callback failed: {}",
                panic_message(&*panic)
            ));
        }
    }

    fn log(&self, text: &str) {
        let text = scrubbed(&self.state(), text);
        // a broken logger must not stop the bot
        let _ = catch_unwind(AssertUnwindSafe(|| self.host.log(&text)));
    }
}

/// `text` without the saved token or the running bot's.
fn scrubbed(state: &State, text: &str) -> String {
    let mut clean = text.to_string();
    let tokens = [
        state.token.as_deref(),
        state.bot.as_ref().map(|running| running.token.as_str()),
    ];
    for token in tokens.into_iter().flatten() {
        clean = scrub(&clean, token);
    }
    clean
}

fn name(state: &State) -> Option<String> {
    state
        .bot_name
        .as_ref()
        .filter(|(token, _)| state.token.as_ref() == Some(token))
        .map(|(_, name)| name.clone())
}

fn active(state: &State, now: i64) -> Option<&TelegramPairing> {
    state
        .pairing
        .as_ref()
        .map(|p| &p.pairing)
        .filter(|pairing| now < pairing.expires_at)
}

/// What one bot sees of the service: the bound chat, the pairing, and where it reports.
struct BotSide {
    service: Weak<Shared>,
    generation: u64,
    token: String,
}

impl BotHost for BotSide {
    fn chat_id(&self) -> Option<u64> {
        // cheap: the bot reads it under its own locks
        self.service.upgrade()?.settings().chat_id
    }

    fn pairing(&self) -> Option<TelegramPairing> {
        self.service.upgrade()?.active_pairing()
    }

    fn paired(&self, chat_id: u64) {
        let Some(service) = self.service.upgrade() else {
            return;
        };
        let current = service.state().bot.as_ref().map(|r| r.generation) == Some(self.generation);
        if current {
            service.paired(chat_id);
        }
    }

    fn status(&self, state: TelegramState, report: BotReport) {
        if let Some(service) = self.service.upgrade() {
            service.bot_status(self.generation, &self.token, state, report);
        }
    }

    fn log(&self, text: &str) {
        if let Some(service) = self.service.upgrade() {
            service.log(text);
        }
    }
}
