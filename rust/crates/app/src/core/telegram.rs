//! `AppCore`'s half of the Telegram bot (TS `controller.ts`: the `TelegramService` it makes, its `telegram*`
//! commands and the bot's app surface built from `apiHandlers()`).
//!
//! - The service is made with the core and started in the background: reading the token may wait on a keyring, and
//!   the bot on Telegram, so the app's start never waits for either.
//! - Its settings writes are the app's own settings changes ([`AppCore::update_settings`]), which apply the service
//!   again when the bot's settings changed. The bot's reads of the settings and of the app (the chat, the list, a
//!   job) are short locks of the app's, never one held while a bot stops.
//! - The bot's status reaches the windows as [`CoreEvent::Telegram`] and in the snapshot; it never holds the token.
//! - Test runs and [`StartOptions::default`](super::StartOptions) keep the token in a plain file and point the bot at
//!   [`NO_TELEGRAM_API`], where nothing answers: only `main` passes Telegram's own address and the keyring.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde_json::json;
use turbodl_core::api::{ApiInfo, ParsedListRequest};
use turbodl_core::instagram::options::ProfileSaveOptions;
use turbodl_core::instagram::profile_list::{ListWait, ProfileListView};
use turbodl_core::instagram::session::Crypt;
use turbodl_core::jobs::job_record::{JobListener, Unsubscribe};
use turbodl_core::jobs::model::{Job, JobRequest};
use turbodl_core::settings::{DEFAULT_TELEGRAM, TelegramSettings};
use turbodl_core::telegram::bot::{BotApp, BotDefaults};
use turbodl_core::telegram::service::{
    ServiceHost, ServiceOptions, TelegramChange, TelegramService,
};
use turbodl_core::telegram::types::{TelegramPairResult, TelegramStatus, TokenChangeError};

use super::{AppCore, CoreEvent, QUITTING, lock, quitting_job};
use crate::instagram::platform::MemoryCrypt;

/// Where the bot goes when no address was given (tests, `StartOptions::default`): a closed port on this machine, so
/// every call fails at once as not sent, and nothing ever reaches Telegram.
pub const NO_TELEGRAM_API: &str = "http://127.0.0.1:1";

/// How the bot reaches Telegram and keeps its token (TS `ControllerOptions.telegram`).
pub struct TelegramOptions {
    /// The system's encryption for the token file; one that isn't available keeps a plain file only the user reads.
    pub crypt: Arc<dyn Crypt>,
    /// The Bot API's address.
    pub api_base: String,
}

impl Default for TelegramOptions {
    fn default() -> Self {
        Self {
            crypt: Arc::new(MemoryCrypt),
            api_base: NO_TELEGRAM_API.to_string(),
        }
    }
}

/// The service, made inside the core's runtime with the core's own surfaces.
pub(super) fn new_service(
    me: Weak<AppCore>,
    data_dir: &std::path::Path,
    options: Option<TelegramOptions>,
) -> Arc<TelegramService> {
    let options = options.unwrap_or_default();
    Arc::new(TelegramService::new(ServiceOptions::new(
        data_dir,
        options.crypt,
        &options.api_base,
        Arc::new(Host { core: me.clone() }),
        Arc::new(App { core: me }),
    )))
}

/// The service's view of the app: its settings, its settings changes, its windows and its log.
struct Host {
    core: Weak<AppCore>,
}

impl ServiceHost for Host {
    fn settings(&self) -> TelegramSettings {
        self.core
            .upgrade()
            .map_or(DEFAULT_TELEGRAM, |core| lock(&core.settings).telegram)
    }

    fn save_settings(&self, change: TelegramChange) -> BoxFuture<'static, Result<(), String>> {
        let core = self.core.clone();
        Box::pin(async move {
            let core = core.upgrade().ok_or_else(|| QUITTING.to_string())?;
            // only the fields that change: the settings merge them into the bot's settings as they are when the
            // change gets its turn, so a change that waited never writes back a field another one set meanwhile
            let mut telegram = serde_json::Map::new();
            if let Some(enabled) = change.enabled {
                telegram.insert("enabled".into(), json!(enabled));
            }
            if let Some(chat_id) = change.chat_id {
                telegram.insert("chatId".into(), json!(chat_id));
            }
            core.update_settings(json!({ "telegram": telegram })).await;
            Ok(())
        })
    }

    fn status(&self, status: TelegramStatus) {
        if let Some(core) = self.core.upgrade() {
            core.emit(CoreEvent::Telegram(status));
        }
    }

    fn log(&self, text: &str) {
        eprintln!("Telegram: {text}");
    }
}

/// What the bot may ask of the app (TS `apiHandlers()` plus the settings' defaults). Called on the bot's tasks;
/// `list`, `job` and `follow` also under the bot's own locks, so they stay short reads.
struct App {
    core: Weak<AppCore>,
}

#[async_trait]
impl BotApp for App {
    async fn info(&self) -> ApiInfo {
        match self.core.upgrade() {
            Some(core) => core.api_info().await,
            None => ApiInfo {
                app: turbodl_core::consts::APP_ID.to_string(),
                version: String::new(),
                api: turbodl_core::api::API_VERSION,
                instagram: turbodl_core::api::InstagramLoginResult {
                    signed_in: false,
                    username: None,
                },
                features: turbodl_core::api::api_features(true),
            },
        }
    }

    fn create_job(&self, request: JobRequest) -> Result<Job, String> {
        Ok(match self.core.upgrade() {
            Some(core) => core.create_job(request),
            None => quitting_job(request),
        })
    }

    fn job(&self, id: &str) -> Option<Job> {
        self.core.upgrade()?.job(id)
    }

    fn cancel_job(&self, id: &str) -> Option<Job> {
        self.core.upgrade()?.cancel_job(id)
    }

    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)> {
        self.core.upgrade()?.follow_job(id, listener)
    }

    fn list(&self) -> Option<ProfileListView> {
        self.core.upgrade()?.profile_list()
    }

    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String> {
        let core = self.core.upgrade().ok_or_else(|| QUITTING.to_string())?;
        core.begin_profile_list(request).await
    }

    async fn stop_list(&self) {
        if let Some(core) = self.core.upgrade() {
            core.stop_profile_list().await;
        }
    }

    async fn continue_list(&self) -> Result<(), String> {
        let core = self.core.upgrade().ok_or_else(|| QUITTING.to_string())?;
        core.continue_profile_list().await
    }

    async fn close_list(&self) -> Result<(), String> {
        let core = self.core.upgrade().ok_or_else(|| QUITTING.to_string())?;
        core.close_profile_list().await
    }

    fn defaults(&self) -> BotDefaults {
        let settings = self.core.upgrade().map(|core| core.settings());
        let save = settings.as_ref().map(|s| s.instagram_save);
        let wait = settings.as_ref().map(|s| s.list_wait);
        BotDefaults {
            save: save.map_or(
                turbodl_core::instagram::options::DEFAULT_SAVE_OPTIONS,
                |s| ProfileSaveOptions {
                    posts: s.posts,
                    highlights: s.highlights,
                    tagged: s.tagged,
                    photos: s.photos,
                    videos: s.videos,
                },
            ),
            wait: wait.map_or(
                turbodl_core::instagram::profile_list::DEFAULT_LIST_WAIT,
                |w| ListWait {
                    min: w.min,
                    max: w.max,
                },
            ),
        }
    }
}

impl AppCore {
    /// The Telegram bot's status (TS `telegramStatus`); never the token.
    pub fn telegram_status(&self) -> TelegramStatus {
        self.telegram.status()
    }

    /// Saves the bot token (None removes it) and runs the bot on it (TS `telegramSetToken`).
    pub async fn telegram_set_token(&self, token: Option<String>) -> Result<(), TokenChangeError> {
        self.telegram.set_token(token.as_deref()).await
    }

    /// Binds the chat (None unbinds it; TS `telegramSetChat`).
    pub async fn telegram_set_chat(&self, chat_id: Option<i64>) -> Result<(), String> {
        self.telegram.set_chat(chat_id).await
    }

    /// Turns the bot on or off (TS `telegramSetEnabled`).
    pub async fn telegram_set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.telegram.set_enabled(enabled).await
    }

    /// A pairing code for the chat to send the bot (TS `telegramPair`).
    pub async fn telegram_pair(&self) -> TelegramPairResult {
        self.telegram.pair().await
    }
}
