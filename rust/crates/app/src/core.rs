//! `AppCore`: the controller behind the window (port of the download, video and Instagram halves
//! of `apps/desktop/src/main/controller.ts` and the `ipc.ts` handlers the main window uses). It
//! owns the data-folder lock, the settings, the download manager, the extension bridge, the video
//! tools, the confirmations waiting in a window (downloads, video pages and Instagram pickers),
//! the scheduler and Instagram's session and services (`core/instagram.rs`, the picker and the
//! links that open Instagram's screens in `core/instagram_picker.rs`), and serves the local jobs
//! API through the bridge, writing `api.json` at every bind (`core/api.rs`). The UI talks to
//! nothing else.
//!
//! # Threads
//!
//! `AppCore` lives on a tokio runtime (it keeps a `Handle` to the one `start` ran on) and is
//! called from the UI thread, which has no runtime:
//!
//! - Quick commands (`snapshot`, `pause`, `resume`, `start_all`, `stop_all`, `refresh_url`,
//!   `get_pending`, `get_pending_media`, `get_pending_instagram`, `confirm_download`,
//!   `cancel_pending`, `is_known_url`, `take_open_request`, `cancel_countdown`) are plain
//!   methods: they take a lock, change memory and schedule their saves on the runtime. Callable
//!   from any thread. The snapshot's Instagram state is kept apart from the session, so it never
//!   waits for a keyring.
//! - Commands that wait on the network, the disk, yt-dlp, a keyring, Instagram's pages or the
//!   bridge (`add_url`, `remove`, `update_settings`, `open_file`, `show_in_folder`,
//!   `handle_media_request`, `probe_media_formats`, `probe_stream`, `confirm_media`,
//!   `find_instagram`, `confirm_instagram`, `instagram_sign_in`, `instagram_account`,
//!   `instagram_sign_out`, Saved's and the backup panel's commands in `core/instagram_saved.rs`,
//!   the Profiles section's and a profile's screen's in `core/instagram_profiles.rs`, the
//!   profile list's in `core/instagram_lists.rs`, the screens' pictures (`instagram_picture`),
//!   `shutdown`) are `async fn`s. The UI runs them with
//!   [`AppCore::spawn`], which returns at once with a [`Reply`] it can poll each frame
//!   (`try_take`) or drop (fire and forget).
//! - What changes on its own (download progress, completions, the bridge, settings, a new
//!   confirmation, the Instagram session, a link asking for an Instagram screen, the Instagram
//!   backup, the screens' profile job, the profile list and its notices) arrives as
//!   [`CoreEvent`]s from [`AppCore::subscribe`]. The waker set with [`AppCore::set_waker`] runs
//!   after every event and every finished spawned command, so the UI can request a repaint.
//!
//! # The UI's contract
//!
//! 1. Subscribe, then take the snapshot: an event sent between the two arrives as an event, so
//!    nothing falls through. (The bridge listens before `start` returns: an extension download
//!    can come in before anyone subscribed.)
//! 2. Open a confirmation window for every id in `Snapshot::pending`, then one per
//!    `PendingOpened`, of its kind (`get_pending`, `get_pending_media`, `get_pending_instagram`).
//! 3. On `OpenSaved` / `OpenProfile` show the main window and take the screen with
//!    `take_open_request`. A link may come before the window, and a `Resync` carries no
//!    `OpenSaved` / `OpenProfile` it replaced: `Snapshot::open_request` shows the screen still
//!    waiting (not taken), so the window shows itself for it then too (`UiState` does both).
//!    The screen's own first command takes it too (`saved_collections` a saved link's,
//!    `profile_load` of that profile a profile link's): once the screen acts on it, a later
//!    `Resync` no longer brings the window forward for it.
//! 4. A [`CoreEvent::Resync`] replaces everything the UI holds (downloads, settings, bridge,
//!    pending windows to open): it comes instead of events that were missed, because a receiver
//!    fell behind or the core itself missed manager events.
//!
//! # Quitting
//!
//! [`AppCore::shutdown`] first lets the commands the UI started with [`AppCore::spawn`] finish
//! (for at most [`StartOptions::quit_wait`]), so a delete clicked just before the window closed
//! still drops the download and its files before state.json is written: abandoned half-way, the
//! download would come back at the next start or its file would stay behind. Link checks and a
//! video page's probes (the tools download, yt-dlp, a playlist) are called off at once instead
//! (they answer `TurboDL is quitting.`, yt-dlp's tree is killed): nothing of theirs is saved. The
//! weekly yt-dlp update started with the app is called off too, and so are a picker's page read
//! (it answers `Gone`) and an open sign-in window (its browser closes); so are the Instagram
//! screens' long reads and a screen job's start or Continue (they answer `TurboDL is quitting.`). Then, as the TS quits, the
//! profile list stops (the profile it was at comes back as waiting), the Instagram backup's item
//! in flight is dropped (each for at most 3 s) and the profiles' pages close.
//! New `spawn`s from then on never run. A settings change still running then (e.g. stuck in a
//! bridge rebind) holds the quit no longer than `quit_wait` either. After that, commands do
//! nothing: `add_url` and extension requests answer `TurboDL is quitting.`, settings are neither
//! changed nor saved, the bridge never binds again.
//!
//! The Telegram bot (`core/telegram.rs`) stops first, before anything else of the quit (for at most 3 s, as TS): the
//! jobs the quit ends and the list it stops must not reach it, so its state file keeps them as going on, and the
//! next start tells the chat of the restart.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use turbodl_core::api::{ApiLaunch, api_token};
use turbodl_core::bridge::BridgeServer;
use turbodl_core::categories::{categorize, extension_from_mime, get_extension};
use turbodl_core::clipboard::clipboard_link;
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::engine::probe::{ProbeResult, probe};
use turbodl_core::filename::sanitize_filename;
use turbodl_core::instagram::backup::BackupView;
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::screen_job::ScreenBackupView;
use turbodl_core::manager::{DownloadManager, DownloadView, ManagerEvent, ManagerOptions, Mode};
use turbodl_core::media::cookies::{cookies_from_header, with_cookie_file};
use turbodl_core::media::new_download::{
    PageDownloadInput, StreamDownloadInput, StreamKind as NewStreamKind, page_download,
    stream_download,
};
use turbodl_core::media::resolve::{StreamKind, stream_options};
use turbodl_core::media::tools::{ToolManager, ToolOptions, ToolPaths};
use turbodl_core::media::ytdlp::{
    DEFAULT_FORMAT, format_options_from_info, login_hint, needs_login,
};
use turbodl_core::media::ytdlp_process::{MediaInfoOptions, YtdlpCommand, fetch_media_info};
use turbodl_core::model::{
    AfterAllAction, BridgeConfig, CaptureSource, Category, CountdownState, DecisionMode,
    DownloadKind, DownloadRecord, DownloadRequest, DownloadResponse, DownloadStatus, FormatsResult,
    MediaChoice, MediaDecision, MediaKind, MediaRequest, NewDownload, PendingMedia, StateFile,
    YtdlpOptions,
};
use turbodl_core::scheduler::{self, Clock, Scheduler, SchedulerOptions};
use turbodl_core::settings::{Settings, merge_settings};
use turbodl_core::store::JsonStore;
use turbodl_core::telegram::service::TelegramService;
use turbodl_core::telegram::types::TelegramStatus;

mod api;
pub(crate) use api::quitting_job;
mod instagram;
mod instagram_lists;
mod instagram_picker;
mod instagram_pictures;
mod instagram_profiles;
mod instagram_saved;
mod telegram;
pub use telegram::{NO_TELEGRAM_API, TelegramOptions};

use crate::autostart::LaunchAtLogin;
use crate::cli_install::{self, CliDeps, CliStatus};
use crate::controller::{
    BridgeAdapter, build_headers, category_dir, is_instagram_page, item_headers, without_cookie,
};
use crate::instagram::platform::{InstagramPlatform, NoInstagram};
use crate::instagram::view::{InstagramState, OpenRequest};
use crate::migrate::{self, ElectronSystem};
use crate::paths;
use crate::pending::{DownloadDecision, PendingDownload, PendingList};
use crate::power::{PowerAction, PowerRunner, RecordingPowerRunner};
use crate::settings_io::{SettingsFile, SharedSettings};
use crate::tasks;

pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const EVENT_CAPACITY: usize = 1024;
const INVALID_URL: &str = "Enter a valid http(s) address.";
/// TS `telegram/service.ts`: what a closed service answers.
pub(crate) const QUITTING: &str = turbodl_core::consts::QUITTING;
const NO_LONGER_EXISTS: &str = "This download no longer exists.";
const CANNOT_REFRESH: &str = "This download's link cannot be changed right now.";
const REQUEST_GONE: &str = "This request no longer exists.";
const NOT_A_STREAM: &str = "This item is not a stream.";
const MEDIA_NOT_FOUND: &str = "The selected media was not found.";
const WEB_PAGE: &str = "This address returns a web page instead of a file.";
const EXTENSION_NOT_FOUND: &str =
    "Extension files not found. Build the extension first with `pnpm build`.";
/// `RELEASES_URL`.
pub const RELEASES_URL: &str = "https://github.com/AlperKutay/TurboDL/releases/latest";
/// TS `shutdown`: how long the quit waits for the Telegram bot to stop.
const TELEGRAM_QUIT: Duration = Duration::from_secs(3);
/// TS `updateIfStale`'s default: yt-dlp is updated when it is older than a week.
const TOOLS_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where the app keeps its files and where downloads go by default.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub downloads_dir: PathBuf,
}

impl AppPaths {
    /// `$TURBODL_USER_DATA` or `<config dir>/TurboDL` (debug builds: `TurboDL-dev`), and the user's Downloads folder.
    pub fn from_env() -> Self {
        Self {
            data_dir: paths::user_data_dir(),
            downloads_dir: paths::downloads_dir(),
        }
    }
}

/// The settings a first start (no settings.json) takes: the Electron app's, or for an isolated run
/// ([`StartOptions::isolated`]) its own download folder and no clipboard watching.
fn first_start_settings(downloads_dir: &Path, isolated: bool) -> Settings {
    let defaults = Settings::defaults(downloads_dir);
    if !isolated {
        return defaults;
    }
    Settings {
        base_dir: downloads_dir
            .join(turbodl_core::user_data::DEV_DATA_DIR_NAME)
            .to_string_lossy()
            .into_owned(),
        watch_clipboard: false,
        ..defaults
    }
}

/// Opens files and folders in the system's apps (injectable so tests open nothing).
pub trait Opener: Send + Sync {
    /// Opens a file or folder with its default app.
    fn open(&self, path: &Path) -> Result<(), String>;
    /// Shows a file selected in its folder.
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

/// Explorer, Finder or the desktop's file manager, through the `opener` crate.
pub struct SystemOpener;

impl Opener for SystemOpener {
    fn open(&self, path: &Path) -> Result<(), String> {
        opener::open(path).map_err(|err| err.to_string())
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        opener::reveal(path).map_err(|err| err.to_string())
    }
}

/// Opens nothing: for tests that must never start Explorer, Finder or a file manager.
pub struct NoOpener;

impl Opener for NoOpener {
    fn open(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }

    fn reveal(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }
}

pub struct StartOptions {
    /// `--port`: the bridge port for this run instead of the settings' one (0 = any free port).
    pub port: Option<u16>,
    pub version: String,
    pub opener: Arc<dyn Opener>,
    /// How long `settings.json` and `state.json` saves wait before writing.
    pub save_debounce: Duration,
    /// How long `shutdown` waits for commands started with [`AppCore::spawn`] to finish, and
    /// then for a settings change still running (e.g. a bridge rebind).
    pub quit_wait: Duration,
    /// Turns launch at login on and off when the setting changes; `None` touches nothing (the
    /// default, so tests and `TURBODL_USER_DATA` runs never change the system's login items).
    pub launch_at_login: Option<Arc<dyn LaunchAtLogin>>,
    /// Not the installed app (a debug build or a test run; `main` sets it from
    /// [`crate::lifecycle::installed_run`]): a first start downloads into `<Downloads>/TurboDL-dev`
    /// and doesn't watch the clipboard, so it never shares the installed app's download folder
    /// (two apps' `<name>.turbodl` files) or answers its copied links. `false` (the default): the
    /// Electron app's defaults.
    pub isolated: bool,
    /// Test seam (TS `ytdlpCommand`): runs a stand-in instead of the downloaded yt-dlp.
    pub ytdlp_command: Option<YtdlpCommand>,
    /// The ffmpeg that joins tracks; `None`: the one next to the executable, if any.
    pub ffmpeg_path: Option<PathBuf>,
    /// Carries out the scheduler's after-all sleep and shutdown. The default only records them:
    /// the machine is never put to sleep or shut down unless `main` passes its real runner.
    pub power: Arc<dyn PowerRunner>,
    /// The scheduler's wall clock; the system's when `None`.
    pub scheduler_clock: Option<Clock>,
    /// How often the scheduler checks the clock.
    pub scheduler_interval: Duration,
    /// The after-all countdown's length in seconds; 60 when `None`.
    pub countdown_seconds: Option<u32>,
    /// Where "Install the browser extension" puts its copy (`TurboDL Extension` inside it); the
    /// user's Documents folder when `None`.
    pub documents_dir: Option<PathBuf>,
    /// The extension's files to copy; the build's own (see [`paths::extension_dir`]) when `None`.
    pub extension_dir: Option<PathBuf>,
    /// What Instagram is read with (TS `instagram`). The default reads nothing and keeps the session in memory
    /// (TS `NO_INSTAGRAM`): only `main` brings the real browser and the keyring, so tests never touch either.
    pub instagram: Arc<dyn InstagramPlatform>,
    /// How the API's clients start this app in the background, written to `api.json` (TS `launch`): `main` passes
    /// the app's own rules for this run; by default this executable, in the tray.
    pub launch: Option<ApiLaunch>,
    /// Puts the `turbodl` command on the PATH from Settings. `None` (the default) touches nothing and answers that
    /// the installed app has it: only `main` passes the system's, in an installed app.
    pub cli_install: Option<CliDeps>,
    /// How the Telegram bot reaches Telegram and keeps its token (TS `telegram`). `None` (the default, every test):
    /// the token in a plain file and an address where nothing answers ([`NO_TELEGRAM_API`]); only `main` passes
    /// Telegram's own and the keyring.
    pub telegram: Option<TelegramOptions>,
    /// Takes over an Electron TurboDL's data folder (`migrate`), and refuses the start while an Electron copy runs on
    /// it. `None` (the default, every test run and debug build): nothing is adopted or checked; only `main` passes
    /// the system's, in an installed app.
    pub migration: Option<Arc<dyn ElectronSystem>>,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            port: None,
            version: env!("CARGO_PKG_VERSION").to_string(),
            opener: Arc::new(SystemOpener),
            save_debounce: Duration::from_millis(250),
            quit_wait: Duration::from_secs(5),
            launch_at_login: None,
            isolated: false,
            ytdlp_command: None,
            ffmpeg_path: None,
            power: Arc::new(RecordingPowerRunner::default()),
            scheduler_clock: None,
            scheduler_interval: scheduler::TICK_INTERVAL,
            countdown_seconds: None,
            documents_dir: None,
            extension_dir: None,
            instagram: Arc::new(NoInstagram),
            launch: None,
            cli_install: None,
            telegram: None,
            migration: None,
        }
    }
}

/// Why the app can't start.
#[derive(Debug)]
pub enum StartError {
    /// The data folder can't be created or locked.
    DataDir(String),
    /// Another copy holds the data folder.
    AlreadyRunning,
    /// `state.json` could be neither read nor copied aside: a save would replace it.
    State(io::Error),
    /// An Electron TurboDL runs on the data folder.
    ElectronRunning,
    /// The Electron app's stores couldn't be kept before taking its folder over (what failed); nothing was changed.
    Takeover(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::DataDir(message) => f.write_str(message),
            StartError::AlreadyRunning => {
                f.write_str("TurboDL is already running with this data folder.")
            }
            StartError::State(err) => write!(f, "State file problem: {err}"),
            StartError::ElectronRunning => f.write_str(migrate::STILL_RUNNING),
            StartError::Takeover(err) => write!(
                f,
                "TurboDL couldn't keep a copy of the old TurboDL's files ({err}). Nothing was changed: close what \
                 uses them and start TurboDL again."
            ),
        }
    }
}

impl std::error::Error for StartError {}

/// Whether the extension can reach the app (TS `BridgeStatus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeStatus {
    pub ok: bool,
    pub port: u16,
    pub error: Option<String>,
}

/// Everything the window shows when it opens (TS `AppSnapshot`, this slice's part).
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub downloads: Vec<DownloadView>,
    pub settings: Settings,
    pub bridge: BridgeStatus,
    pub version: String,
    /// Downloads waiting for confirmation, oldest first: each needs its window.
    pub pending: Vec<String>,
    /// The scheduler's after-all countdown, while it runs.
    pub countdown: Option<CountdownState>,
    /// The Instagram session as the windows show it.
    pub instagram: InstagramState,
    /// The screen a link asked for, until the main window takes it (`take_open_request`): shown
    /// here, not taken, for a window opened (or resynced) after the link.
    pub open_request: Option<OpenRequest>,
    /// The Instagram backup going on, or the last one run (TS `instagramBackup`).
    pub instagram_backup: Option<BackupView>,
    /// The profile job "Back up this profile" started, as the screens show it until another
    /// backup starts after it ended (TS `screenBackup`).
    pub screen_backup: Option<ScreenBackupView>,
    /// The profile list (TS `profileList`), a list kept from before a restart included (stopped).
    /// A list's first profile starts on the list's own task an instant after it was started or
    /// continued: a snapshot taken right then shows that row still waiting, with no job yet.
    pub profile_list: Option<ProfileListView>,
    /// The Telegram bot's status (TS `telegram`); never the token.
    pub telegram: TelegramStatus,
}

/// What changed (TS `AppEvent`, this slice's part, plus `openPending`).
#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    /// Views of running and changed downloads.
    Downloads(Vec<DownloadView>),
    Removed(Vec<String>),
    Settings(Settings),
    Bridge(BridgeStatus),
    /// A download waits for confirmation: open its window (`get_pending` has it).
    PendingOpened(String),
    Completed(Box<DownloadView>),
    /// The after-all countdown went on a second, began (`Some`), or ended or was cancelled
    /// (`None`).
    Countdown(Option<CountdownState>),
    /// The Instagram session changed: a sign-in, a sign-out, or a browser's session taken with a link.
    Instagram(InstagramState),
    /// A saved link asks for the Saved section: show the main window (`take_open_request` has it).
    OpenSaved,
    /// A profile link asks for this profile in Profiles: show the main window (`take_open_request` has
    /// it).
    OpenProfile(String),
    /// A view of the Instagram backup going on (TS `instagramBackup`): every change, its progress
    /// included.
    InstagramBackup(Box<BackupView>),
    /// The screens' profile job changed, or was forgotten (TS `screenBackup`).
    ScreenBackup(Option<Box<ScreenBackupView>>),
    /// The profile list changed, or was closed (TS `profileList`).
    ProfileList(Option<Box<ProfileListView>>),
    /// The profile list finished, or stopped by itself: a notification's text, its title before
    /// the first `": "` (TS `notifyListFinished`). The notify module shows it.
    ListNotice(String),
    /// The Telegram bot's status changed (TS `telegram`).
    Telegram(TelegramStatus),
    /// Events were missed: this state replaces what the UI holds.
    Resync(Box<Snapshot>),
}

/// The UI's events (see the module's contract). Events a receiver fell behind on are dropped
/// and replaced by one [`CoreEvent::Resync`].
pub struct Events {
    rx: broadcast::Receiver<CoreEvent>,
    core: Weak<AppCore>,
}

impl Events {
    /// The next event if one is there (for the UI's frame).
    pub fn try_recv(&mut self) -> Option<CoreEvent> {
        match self.rx.try_recv() {
            Ok(event) => Some(event),
            Err(broadcast::error::TryRecvError::Lagged(_)) => self.resync(),
            Err(_) => None,
        }
    }

    /// The next event; `None` once the core is gone.
    pub async fn recv(&mut self) -> Option<CoreEvent> {
        match self.rx.recv().await {
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Lagged(_)) => self.resync(),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }

    fn resync(&mut self) -> Option<CoreEvent> {
        // the backlog is older than the snapshot below: listen from now on, then take it
        self.rx = self.rx.resubscribe();
        self.core.upgrade().map(|core| core.resync_event())
    }
}

/// What `open_file` / `show_in_folder` did. Like the Electron app they say nothing when there is
/// nothing to show: `ipc.ts` has no message for a missing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    File,
    Folder,
    Nothing,
}

/// The answer of a command run with [`AppCore::spawn`].
pub struct Reply<T> {
    rx: oneshot::Receiver<T>,
}

impl<T> Reply<T> {
    /// The answer once it is there; `None` before (and after it was taken).
    pub fn try_take(&mut self) -> Option<T> {
        self.rx.try_recv().ok()
    }

    /// `Some(answer)` once it is there, `Some(None)` once it never will be (the command panicked, or never ran);
    /// `None` while it runs.
    pub fn try_settle(&mut self) -> Option<Option<T>> {
        match self.rx.try_recv() {
            Ok(answer) => Some(Some(answer)),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(None),
        }
    }

    /// Blocks until the answer comes. Not for the UI thread, nor inside the runtime.
    pub fn wait(self) -> Option<T> {
        self.rx.blocking_recv().ok()
    }

    /// The answer, awaited (inside the runtime: the API's handlers); `None` when the command never ran (the quit
    /// began first). Dropping this future loses only the answer: the command runs on.
    pub async fn recv(self) -> Option<T> {
        self.rx.await.ok()
    }
}

type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct AppCore {
    handle: Handle,
    version: String,
    settings: SharedSettings,
    settings_file: SettingsFile,
    manager: Arc<DownloadManager>,
    client: HttpClient,
    /// yt-dlp and Deno in `<data dir>/tools`, shared with the download tasks.
    tools: ToolManager,
    ytdlp_command: Option<YtdlpCommand>,
    /// The weekly yt-dlp update started with the app.
    tool_update: Mutex<Option<JoinHandle<()>>>,
    pending: PendingList,
    opener: Arc<dyn Opener>,
    /// The running bridge; its lock also orders rebinds.
    bridge: tokio::sync::Mutex<Option<BridgeServer>>,
    bridge_status: Mutex<BridgeStatus>,
    /// One settings change at a time, bridge rebind included.
    updating: tokio::sync::Mutex<()>,
    /// Set by `shutdown` once the spawned commands are done: commands do nothing from then on.
    closed: AtomicBool,
    /// Cancelled when `shutdown` begins: link checks stop, new requests are refused.
    quitting: CancellationToken,
    /// The commands started with `spawn`; closed when `shutdown` begins.
    commands: TaskTracker,
    quit_wait: Duration,
    launch_at_login: Option<Arc<dyn LaunchAtLogin>>,
    /// Starts the "Download later" downloads by the clock and runs the after-all action.
    scheduler: Scheduler,
    power: Arc<dyn PowerRunner>,
    documents_dir: PathBuf,
    extension_dir: PathBuf,
    cli_install: Option<CliDeps>,
    /// Cancelled when something asks the app to quit ([`AppCore::request_quit`]).
    quit_request: CancellationToken,
    events: broadcast::Sender<CoreEvent>,
    waker: Mutex<Option<Waker>>,
    /// The text TurboDL last put on the clipboard itself, until something else is copied.
    own_clipboard_text: Mutex<Option<String>>,
    forwarder: Mutex<Option<JoinHandle<()>>>,
    /// Held until `shutdown` (or drop): two copies on one data folder would run the same downloads
    /// into the same files and overwrite each other's state.json.
    instance_lock: Mutex<Option<File>>,
    /// Instagram's session, services, jobs and profile list (`core/instagram.rs`).
    instagram: instagram::Instagram,
    /// The Telegram bot, its token and its pairing (`core/telegram.rs`); never awaited by the start.
    telegram: Arc<TelegramService>,
    /// Where `api.json` goes.
    data_dir: PathBuf,
    /// The token `api.json` holds, which the API asks for; there before the bridge first listens.
    api_token: String,
    /// How clients start this app, written to `api.json`.
    launch: ApiLaunch,
    me: Weak<AppCore>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Locks `<data dir>/turbodl.lock` for as long as the returned file lives.
fn lock_data_dir(dir: &Path) -> Result<File, StartError> {
    let file = std::fs::create_dir_all(dir)
        .and_then(|()| {
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("turbodl.lock"))
        })
        .map_err(|err| StartError::DataDir(format!("Cannot open the data folder: {err}")))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(StartError::AlreadyRunning),
        Err(TryLockError::Error(err)) => Err(StartError::DataDir(format!(
            "Cannot lock the data folder: {err}"
        ))),
    }
}

/// TS `HTTP_URL`: `/^https?:\/\//i`.
fn is_http_address(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The banner text for a bridge that couldn't bind (TS `startBridge`).
fn bridge_error(port: u16, err: &io::Error) -> String {
    if err.kind() == io::ErrorKind::AddrInUse {
        format!("Port {port} is used by another program. Choose another port in Settings.")
    } else {
        format!("Could not start the browser bridge: {err}")
    }
}

impl AppCore {
    /// Locks the data folder, loads settings and state, starts the manager and the bridge. Runs
    /// on the tokio runtime the core will use. A bridge that can't bind is not an error: the
    /// snapshot's `bridge` says why, as the banner does.
    pub async fn start(paths: AppPaths, options: StartOptions) -> Result<Arc<AppCore>, StartError> {
        let instance_lock = lock_data_dir(&paths.data_dir)?;
        // before anything reads the folder: an Electron copy on it stops the start, Electron's data is taken over
        let update_note = match &options.migration {
            Some(system) => migrate::adopt(
                &paths.data_dir,
                &options.version,
                system.as_ref(),
                chrono::Utc::now().timestamp_millis(),
            )
            .map_err(|refusal| match refusal {
                migrate::Refusal::ElectronRunning => StartError::ElectronRunning,
                migrate::Refusal::Backup(err) => StartError::Takeover(err),
            })?,
            None => None,
        };
        let settings_file = SettingsFile::new(
            &paths.data_dir,
            first_start_settings(&paths.downloads_dir, options.isolated),
            options.save_debounce,
        );
        let settings: SharedSettings = Arc::new(Mutex::new(settings_file.load()));
        let client = HttpClient::new();
        let ffmpeg_path = options.ffmpeg_path.clone().or_else(paths::ffmpeg_path);
        let tools = ToolManager::new(
            paths.data_dir.join("tools"),
            client.clone(),
            ToolOptions::for_host(ffmpeg_path.clone()),
        );
        let store = Arc::new(JsonStore::<StateFile>::new(
            paths.data_dir.join("state.json"),
            options.save_debounce,
        ));
        let manager = Arc::new(DownloadManager::new(ManagerOptions::new(
            store,
            {
                let settings = settings.clone();
                Arc::new(move || lock(&settings).clone())
            },
            {
                let tasks = tasks::TaskFactory::new(
                    settings.clone(),
                    client.clone(),
                    tools.clone(),
                    ffmpeg_path,
                    options.ytdlp_command.clone(),
                );
                Arc::new(move |record| tasks.create(record))
            },
        )));
        let manager_events = manager.subscribe();
        manager.init().map_err(StartError::State)?;
        let port = options.port.unwrap_or(lock(&settings).bridge_port);
        // TS `startBridge`: the API has its token before the bridge listens
        let api_token = api_token(&paths.data_dir).unwrap_or_else(|err| {
            eprintln!("Could not make the API's token: {err}");
            String::new()
        });
        let launch = options.launch.unwrap_or_else(|| ApiLaunch {
            file: std::env::current_exe()
                .map(|exe| exe.to_string_lossy().into_owned())
                .unwrap_or_default(),
            args: vec!["--hidden".to_string()],
        });
        let quitting = CancellationToken::new();
        let web = api::web_job_deps(api::WebParts {
            manager: manager.clone(),
            client: client.clone(),
            tools: tools.clone(),
            ytdlp_command: options.ytdlp_command.clone(),
            settings: settings.clone(),
            quitting: quitting.clone(),
        });
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let scheduler_clock = options.scheduler_clock;
        let countdown_seconds = options.countdown_seconds;
        let scheduler_interval = options.scheduler_interval;
        let platform = options.instagram;
        let telegram_options = options.telegram;
        // the kept session, read on the blocking threads (it may ask the keyring); TS reads it in the constructor
        let session =
            instagram::load_session(&paths.data_dir, platform.as_ref(), update_note).await;
        let core = Arc::new_cyclic(|me| AppCore {
            instagram: instagram::Instagram::new(instagram::Wiring {
                me: me.clone(),
                platform: platform.as_ref(),
                loaded: session,
                data_dir: &paths.data_dir,
                settings: settings.clone(),
                manager: manager.clone(),
                web,
            }),
            scheduler: new_scheduler(
                me.clone(),
                &manager,
                &settings,
                scheduler_clock,
                countdown_seconds,
            ),
            telegram: telegram::new_service(me.clone(), &paths.data_dir, telegram_options),
            handle: Handle::current(),
            version: options.version,
            settings,
            settings_file,
            manager,
            client,
            tools,
            ytdlp_command: options.ytdlp_command,
            tool_update: Mutex::new(None),
            pending: PendingList::default(),
            opener: options.opener,
            bridge: tokio::sync::Mutex::new(None),
            bridge_status: Mutex::new(BridgeStatus {
                ok: false,
                port,
                error: None,
            }),
            updating: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            quitting,
            commands: TaskTracker::new(),
            quit_wait: options.quit_wait,
            launch_at_login: options.launch_at_login,
            power: options.power,
            documents_dir: options.documents_dir.unwrap_or_else(paths::documents_dir),
            extension_dir: options.extension_dir.unwrap_or_else(paths::extension_dir),
            cli_install: options.cli_install,
            quit_request: CancellationToken::new(),
            events,
            waker: Mutex::new(None),
            own_clipboard_text: Mutex::new(None),
            forwarder: Mutex::new(None),
            instance_lock: Mutex::new(Some(instance_lock)),
            data_dir: paths.data_dir.clone(),
            api_token,
            launch,
            me: me.clone(),
        });
        *lock(&core.forwarder) = Some(tokio::spawn(forward_events(
            Arc::downgrade(&core),
            manager_events,
        )));
        // demo and stand-in runs start signed in (TS `index.ts`), before the bridge listens
        if let Some(jar) = platform.start_session() {
            core.take_instagram_session(jar).await;
        }
        // TS `init`: once, until the quit; its ticks read the settings as they are (and skip
        // while it is off), so a settings change never restarts it
        core.scheduler.start_every(scheduler_interval);
        // TS `init`: in the background, and called off when the app quits
        *lock(&core.tool_update) = Some({
            let tools = core.tools.clone();
            let quitting = core.quitting.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = tools.update_if_stale(TOOLS_MAX_AGE) => {}
                    () = quitting.cancelled() => {}
                }
            })
        });
        {
            let mut slot = core.bridge.lock().await;
            core.bind_bridge(&mut slot, port).await;
        }
        // TS `index.ts` on Linux: a moved or newer AppImage rewrites the entry
        if core
            .launch_at_login
            .as_ref()
            .is_some_and(|login| login.refresh_at_start())
        {
            let enabled = lock(&core.settings).launch_at_login;
            core.apply_launch_at_login(enabled).await;
        }
        // in the background: reading the token may wait on a keyring, and the bot on Telegram
        tokio::spawn({
            let telegram = core.telegram.clone();
            async move { telegram.start().await }
        });
        Ok(core)
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            downloads: self.manager.list(),
            settings: self.settings(),
            bridge: lock(&self.bridge_status).clone(),
            version: self.version.clone(),
            pending: self.pending.ids(),
            countdown: self.scheduler.countdown(),
            instagram: self.instagram.state(),
            open_request: lock(&self.instagram.open_request).clone(),
            instagram_backup: self.instagram.backups.view(),
            screen_backup: self.instagram.screen.view(),
            profile_list: self.instagram.lists.view(),
            telegram: self.telegram.status(),
        }
    }

    /// Subscribe before taking the snapshot (see the module's contract).
    pub fn subscribe(&self) -> Events {
        Events {
            rx: self.events.subscribe(),
            core: self.me.clone(),
        }
    }

    fn resync_event(&self) -> CoreEvent {
        CoreEvent::Resync(Box::new(self.snapshot()))
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Runs after every event and every finished spawned command (e.g. the UI's repaint).
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *lock(&self.waker) = Some(Arc::new(waker));
    }

    /// Runs `command` on the core's runtime and returns at once; the answer comes through the
    /// [`Reply`]. E.g. `core.spawn(move |c| async move { c.add_url(url).await })`. `shutdown`
    /// waits for it (see the module's "Quitting"); once the quit began, `command` never runs and
    /// the reply never comes.
    pub fn spawn<T, F, Fut>(self: &Arc<Self>, command: F) -> Reply<T>
    where
        F: FnOnce(Arc<AppCore>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        if self.commands.is_closed() {
            return Reply { rx };
        }
        let work = command(self.clone());
        let core = Arc::downgrade(self);
        self.commands.spawn_on(
            async move {
                let answer = work.await;
                let _ = tx.send(answer);
                if let Some(core) = core.upgrade() {
                    core.wake();
                }
            },
            &self.handle,
        );
        Reply { rx }
    }

    fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    fn emit(&self, event: CoreEvent) {
        // no receiver is fine: the window may not be open yet
        let _ = self.events.send(event);
        self.wake();
    }

    fn wake(&self) {
        let waker = lock(&self.waker).clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    /// What the extension asks for (TS `bridgeConfig`).
    pub fn bridge_config(&self) -> BridgeConfig {
        let s = self.settings();
        BridgeConfig {
            capture_enabled: s.capture_enabled,
            capture_extensions: s.capture_extensions,
            min_capture_size: s.min_capture_size,
        }
    }

    /// TS `handleDownloadRequest`: a post, reel, story or highlight opens the Instagram picker, a
    /// saved page Saved and a profile Profiles (each taking the extension's `cookieJar` as the
    /// session first); any other Instagram page is refused (never handed to yt-dlp). Any other
    /// link is probed, then asks for confirmation (always for manual and clipboard links, else
    /// when `confirmBeforeDownload`) or starts the download. A link that turns out to be a web page opens the video window, unless it came
    /// from an intercepted download or the clipboard (then the browser keeps it).
    pub async fn handle_download_request(&self, req: DownloadRequest) -> DownloadResponse {
        if self.quitting.is_cancelled() {
            return DownloadResponse::rejected(QUITTING);
        }
        // a post, reel, story or highlight opens the picker; a saved page Saved; a profile Profiles
        if self
            .open_instagram_link(&req.url, req.cookie_jar.clone())
            .await
        {
            return DownloadResponse::accepted();
        }
        if is_instagram_page(&req.url) {
            return DownloadResponse::rejected(instagram_picker::OPENS_INSTAGRAM);
        }
        let headers = build_headers(
            req.cookies.as_deref(),
            req.referrer.as_deref(),
            req.user_agent.as_deref(),
        );
        let probe_headers = headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let checked = tokio::select! {
            checked = probe(&self.client, &req.url, &probe_headers, PROBE_TIMEOUT) => checked,
            () = self.quitting.cancelled() => return DownloadResponse::rejected(QUITTING),
        };
        let info = match checked {
            Ok(info) => info,
            Err(err) => return DownloadResponse::rejected(err.describe()),
        };
        if info.mime.as_deref() == Some("text/html") {
            // Chrome got a file but a plain GET gets a page (POST-only or one-time link): leave
            // it to Chrome
            if matches!(
                req.source,
                CaptureSource::Intercept | CaptureSource::Clipboard
            ) {
                return DownloadResponse::rejected(WEB_PAGE);
            }
            return match self
                .handle_media_request(MediaRequest {
                    page_url: req.url,
                    title: String::new(),
                    items: Vec::new(),
                    cookies: req.cookies,
                    cookie_jar: req.cookie_jar,
                    referrer: req.referrer,
                    user_agent: req.user_agent,
                })
                .await
            {
                Ok(()) => DownloadResponse::accepted(),
                Err(reason) => DownloadResponse::rejected(reason),
            };
        }
        let name = req
            .filename
            .as_deref()
            .filter(|n| !n.is_empty())
            .or(info.filename.as_deref().filter(|n| !n.is_empty()))
            .unwrap_or("download");
        let filename = sanitize_filename(name);
        let category = categorize(&filename, info.mime.as_deref().or(req.mime.as_deref()));
        let settings = self.settings();
        let item = NewDownload {
            kind: DownloadKind::Http,
            url: req.url,
            page_url: None,
            filename,
            dir: category_dir(&settings.base_dir, category),
            category,
            size: info.size,
            resumable: info.resumable,
            headers,
            ytdlp: None,
            stream: None,
        };
        if self.quitting.is_cancelled() {
            // quit while the link was probed
            return DownloadResponse::rejected(QUITTING);
        }
        if matches!(req.source, CaptureSource::Manual | CaptureSource::Clipboard)
            || settings.confirm_before_download
        {
            let pending_id = self.pending.open(req.source, item);
            self.emit(CoreEvent::PendingOpened(pending_id));
        } else {
            let _rt = self.handle.enter();
            self.manager.add(item, Mode::Now);
        }
        DownloadResponse::accepted()
    }

    /// TS `addUrl`: the Add URL dialog. Always opens the confirmation window.
    pub async fn add_url(&self, url: String) -> Result<(), String> {
        let trimmed = url.trim();
        if !is_http_address(trimmed) {
            return Err(INVALID_URL.to_string());
        }
        let res = self
            .handle_download_request(DownloadRequest {
                url: trimmed.to_string(),
                referrer: None,
                cookies: None,
                user_agent: None,
                filename: None,
                file_size: None,
                mime: None,
                source: CaptureSource::Manual,
                cookie_jar: None,
            })
            .await;
        match res {
            DownloadResponse::Accepted => Ok(()),
            DownloadResponse::Rejected { reason } => Err(reason),
        }
    }

    pub fn pause(&self, ids: Vec<String>) {
        if self.is_closed() {
            return;
        }
        let _rt = self.handle.enter();
        self.manager.pause(&ids);
    }

    pub fn resume(&self, ids: Vec<String>) {
        if self.is_closed() {
            return;
        }
        let _rt = self.handle.enter();
        self.manager.resume(&ids);
    }

    /// Stops and drops the downloads and, with `delete_files`, their files.
    pub async fn remove(&self, ids: Vec<String>, delete_files: bool) {
        if self.is_closed() {
            return;
        }
        self.manager.remove(&ids, delete_files).await;
    }

    /// TS `refreshUrl`: points a stopped download at a new link and queues it again.
    pub fn refresh_url(&self, id: &str, url: &str) -> Result<(), String> {
        let trimmed = url.trim();
        if !is_http_address(trimmed) {
            return Err(INVALID_URL.to_string());
        }
        if self.is_closed() {
            return Err(CANNOT_REFRESH.to_string());
        }
        let _rt = self.handle.enter();
        if self.manager.refresh_url(id, trimmed) {
            Ok(())
        } else {
            Err(CANNOT_REFRESH.to_string())
        }
    }

    pub fn start_all(&self) {
        if self.is_closed() {
            return;
        }
        let _rt = self.handle.enter();
        self.manager.start_all();
    }

    pub fn stop_all(&self) {
        if self.is_closed() {
            return;
        }
        let _rt = self.handle.enter();
        self.manager.stop_all();
    }

    /// TS `updateSettings`: merges `patch` (camelCase keys, as in settings.json), saves the
    /// normalized result, rebinds the bridge when the port changed, turns launch at login on or
    /// off when that changed and lets the queue start what a higher `maxConcurrent` allows. A new
    /// `baseDir` applies to downloads proposed from now on.
    pub async fn update_settings(&self, patch: Value) -> Settings {
        let _one_at_a_time = self.updating.lock().await;
        if self.is_closed() {
            return self.settings();
        }
        let (previous, next) = {
            let mut current = lock(&self.settings);
            let previous = current.clone();
            let next = merge_settings(&previous, &patch, self.settings_file.defaults());
            *current = next.clone();
            (previous, next)
        };
        self.settings_file.save(&next);
        if previous.bridge_port != next.bridge_port {
            let mut slot = self.bridge.lock().await;
            self.bind_bridge(&mut slot, next.bridge_port).await;
        }
        if previous.launch_at_login != next.launch_at_login {
            self.apply_launch_at_login(next.launch_at_login).await;
        }
        self.manager.poke();
        self.emit(CoreEvent::Settings(next.clone()));
        // the bot as the settings now want it (on, off, another chat)
        if previous.telegram != next.telegram {
            self.telegram.apply().await;
        }
        next
    }

    /// The download confirmation `pending_id`; `None` when it is gone or of another kind.
    pub fn get_pending(&self, pending_id: &str) -> Option<PendingDownload> {
        self.pending.get_download(pending_id)
    }

    /// TS `confirmDownload`: adds the download with the chosen name, folder (blank keeps the
    /// proposed one) and mode; a name whose extension names a category takes that category.
    pub fn confirm_download(
        &self,
        pending_id: &str,
        decision: DownloadDecision,
    ) -> Result<(), String> {
        if self.is_closed() {
            return Err(NO_LONGER_EXISTS.to_string());
        }
        // only a download confirmation is taken: a media one stays for its own window (TS checks
        // `p.type` first)
        let pending = self
            .pending
            .take_download(pending_id)
            .ok_or_else(|| NO_LONGER_EXISTS.to_string())?;
        let filename = sanitize_filename(&decision.filename);
        let guessed = categorize(&filename, None);
        let dir = decision.dir.trim();
        let item = NewDownload {
            category: if guessed == Category::Other {
                pending.item.category
            } else {
                guessed
            },
            dir: if dir.is_empty() {
                pending.item.dir.clone()
            } else {
                dir.to_string()
            },
            filename,
            ..pending.item
        };
        let _rt = self.handle.enter();
        self.manager.add(item, decision.mode);
        Ok(())
    }

    /// TS `cancelPending`: the window closed without a choice, whatever its kind.
    pub fn cancel_pending(&self, pending_id: &str) {
        self.pending.take(pending_id);
        self.instagram.forget_picker(pending_id);
    }

    /// The video page confirmation `pending_id`; `None` when it is gone or of another kind.
    pub fn get_pending_media(&self, pending_id: &str) -> Option<PendingMedia> {
        self.pending.get_media(pending_id)
    }

    /// TS `handleMediaRequest`: a video page, and the media the extension saw on it, waits for
    /// the user's choice in the video window. Instagram's posts, reels, stories and highlights go
    /// to the Instagram picker, a saved page to Saved and a profile to Profiles (each taking the
    /// browser's session first); any other Instagram page goes to the video window without the
    /// browser's session, which yt-dlp must never get.
    pub async fn handle_media_request(&self, req: MediaRequest) -> Result<(), String> {
        if self.quitting.is_cancelled() {
            return Err(QUITTING.to_string());
        }
        if self
            .open_instagram_link(&req.page_url, req.cookie_jar.clone())
            .await
        {
            return Ok(());
        }
        let cookie_jar = if is_instagram_page(&req.page_url) {
            Vec::new()
        } else {
            req.cookie_jar.unwrap_or_default()
        };
        let headers = build_headers(
            req.cookies.as_deref(),
            req.referrer.as_deref().or(Some(&req.page_url)),
            req.user_agent.as_deref(),
        );
        let default_dir = category_dir(&self.settings().base_dir, Category::Video);
        let pending_id = self.pending.open_media(PendingMedia {
            pending_id: String::new(),
            page_url: req.page_url,
            title: req.title,
            items: req.items,
            headers,
            default_dir,
            cookie_jar,
            use_login: false,
        });
        self.emit(CoreEvent::PendingOpened(pending_id));
        Ok(())
    }

    /// TS `probeMediaFormats`: the page's title and qualities from yt-dlp (downloaded first if
    /// needed). yt-dlp gets the browser session only when it answered that the site wants a
    /// signed-in user, through a temporary cookie file deleted afterwards; the confirmation then
    /// keeps `use_login`, so the download gets the session too.
    pub async fn probe_media_formats(&self, pending_id: &str) -> FormatsResult {
        let Some(p) = self.pending.get_media(pending_id) else {
            return formats_error(REQUEST_GONE);
        };
        let paths = tokio::select! {
            biased;
            () = self.quitting.cancelled() => return formats_error(QUITTING),
            paths = self.tools.ensure() => paths,
        };
        let paths = match paths {
            Ok(paths) => paths,
            Err(err) => return formats_error(err),
        };
        let headers = without_cookie(&p.headers);
        let (info, use_login) = match self.media_info(&paths, &p.page_url, &headers, None).await {
            Ok(info) => (info, false),
            Err(EngineError::Aborted) => return formats_error(QUITTING),
            Err(err) => {
                let reason = err.describe();
                if !needs_login(&reason) {
                    return formats_error(reason);
                }
                if p.cookie_jar.is_empty() {
                    return formats_error(login_hint(&reason, false));
                }
                // the window may have closed during the first run: no session for a gone request
                if self.pending.get_media(pending_id).is_none() {
                    return formats_error(REQUEST_GONE);
                }
                // the site wants a signed-in user: only now hand yt-dlp the browser session
                let retried = with_cookie_file(Some(&p.cookie_jar), |file| {
                    self.media_info(&paths, &p.page_url, &headers, file)
                })
                .await;
                match retried {
                    Ok(Ok(info)) => (info, true),
                    Ok(Err(EngineError::Aborted)) => return formats_error(QUITTING),
                    Ok(Err(err)) => {
                        let again = err.describe();
                        return formats_error(if needs_login(&again) {
                            login_hint(&again, true)
                        } else {
                            again
                        });
                    }
                    Err(err) => return formats_error(err.to_string()),
                }
            }
        };
        let (title, options) = format_options_from_info(&info);
        self.pending.update_media(pending_id, |m| {
            m.title = title.clone();
            m.use_login = use_login;
        });
        FormatsResult::Ok {
            title,
            options,
            used_login: use_login,
        }
    }

    /// `yt-dlp -J` for `url`; called off when the quit begins (`EngineError::Aborted`).
    async fn media_info(
        &self,
        paths: &ToolPaths,
        url: &str,
        headers: &BTreeMap<String, String>,
        cookie_file: Option<PathBuf>,
    ) -> Result<Value, EngineError> {
        let options = MediaInfoOptions {
            command: self.ytdlp_command.clone(),
            cookie_file,
            ..MediaInfoOptions::default()
        };
        fetch_media_info(paths, url, headers, &options, &self.quitting).await
    }

    /// TS `probeStream`: the qualities of a captured HLS/DASH item, read by TurboDL itself (no
    /// yt-dlp), with the item's own cookies.
    pub async fn probe_stream(&self, pending_id: &str, index: usize) -> FormatsResult {
        let Some(p) = self.pending.get_media(pending_id) else {
            return formats_error(REQUEST_GONE);
        };
        let Some(media) = p.items.get(index) else {
            return formats_error(NOT_A_STREAM);
        };
        let kind = match media.kind {
            MediaKind::File => return formats_error(NOT_A_STREAM),
            MediaKind::Hls => StreamKind::Hls,
            MediaKind::Dash => StreamKind::Dash,
        };
        let headers: Headers = item_headers(&p.headers, media.cookies.as_deref())
            .into_iter()
            .collect();
        let read = tokio::select! {
            biased;
            () = self.quitting.cancelled() => return formats_error(QUITTING),
            read = stream_options(&self.client, kind, &media.url, &headers) => read,
        };
        match read {
            Ok(options) => FormatsResult::Ok {
                title: if p.title.is_empty() {
                    "video".to_string()
                } else {
                    p.title
                },
                options,
                used_login: false,
            },
            Err(err) => formats_error(err.describe()),
        }
    }

    /// TS `confirmMedia`: adds the chosen download. A page's quality is fetched by TurboDL's own
    /// engine from yt-dlp's addresses (with the browser session only if yt-dlp needed it); a
    /// captured file is probed and named after the page; a captured stream with a quality is read
    /// by TurboDL, without one it goes to yt-dlp. A failure leaves the confirmation open.
    pub async fn confirm_media(
        &self,
        pending_id: &str,
        choice: MediaChoice,
        decision: MediaDecision,
    ) -> Result<(), String> {
        if self.is_closed() {
            return Err(REQUEST_GONE.to_string());
        }
        let p = self
            .pending
            .get_media(pending_id)
            .ok_or_else(|| REQUEST_GONE.to_string())?;
        let dir = match decision.dir.trim() {
            "" => p.default_dir.clone(),
            dir => dir.to_string(),
        };
        let base = sanitize_filename(if p.title.is_empty() {
            "video"
        } else {
            &p.title
        });
        let item = match choice {
            MediaChoice::Format { option } => page_download(PageDownloadInput {
                page_url: p.page_url.clone(),
                title: p.title.clone(),
                option,
                dir,
                headers: without_cookie(&p.headers),
                cookies: p.use_login.then(|| p.cookie_jar.clone()),
            }),
            MediaChoice::Item { index, option } => {
                let media = p
                    .items
                    .get(index)
                    .ok_or_else(|| MEDIA_NOT_FOUND.to_string())?;
                let headers = item_headers(&p.headers, media.cookies.as_deref());
                match (media.kind, option) {
                    (MediaKind::File, _) => {
                        let info = self.probe_file(&media.url, &headers).await?;
                        let filename = format!("{base}.{}", media_file_extension(&info));
                        NewDownload {
                            kind: DownloadKind::Http,
                            url: media.url.clone(),
                            page_url: Some(p.page_url.clone()),
                            category: categorize(&filename, None),
                            filename,
                            dir,
                            size: info.size,
                            resumable: info.resumable,
                            headers,
                            ytdlp: None,
                            stream: None,
                        }
                    }
                    (kind, Some(option)) => stream_download(StreamDownloadInput {
                        url: media.url.clone(),
                        page_url: p.page_url.clone(),
                        kind: if kind == MediaKind::Hls {
                            NewStreamKind::Hls
                        } else {
                            NewStreamKind::Dash
                        },
                        title: p.title.clone(),
                        option,
                        dir,
                        headers,
                    }),
                    (_, None) => {
                        let cookies = cookies_from_header(media.cookies.as_deref(), &media.url);
                        NewDownload {
                            kind: DownloadKind::Ytdlp,
                            url: media.url.clone(),
                            page_url: Some(p.page_url.clone()),
                            filename: format!("{base}.mp4"),
                            dir,
                            category: Category::Video,
                            size: None,
                            resumable: false,
                            headers: without_cookie(&headers),
                            ytdlp: Some(YtdlpOptions {
                                format_selector: DEFAULT_FORMAT.to_string(),
                                audio_only: false,
                                cookies: (!cookies.is_empty()).then_some(cookies),
                                extra: Default::default(),
                            }),
                            stream: None,
                        }
                    }
                }
            }
        };
        if self.quitting.is_cancelled() {
            return Err(QUITTING.to_string());
        }
        // taken only now: a failure above leaves the window's confirmation in place, and of two
        // confirms at once only the first adds the download
        self.pending
            .take_media(pending_id)
            .ok_or_else(|| REQUEST_GONE.to_string())?;
        let _rt = self.handle.enter();
        self.manager.add(item, decision_mode(decision.mode));
        Ok(())
    }

    /// Probes a captured media file; called off when the quit begins.
    async fn probe_file(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<ProbeResult, String> {
        let headers: Headers = headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        tokio::select! {
            biased;
            () = self.quitting.cancelled() => Err(QUITTING.to_string()),
            checked = probe(&self.client, url, &headers, PROBE_TIMEOUT) => {
                checked.map_err(|err| err.describe())
            }
        }
    }

    /// TS `cancelCountdown`: the countdown overlay's Cancel. The after-all action doesn't run.
    pub fn cancel_countdown(&self) {
        self.scheduler.cancel_countdown();
    }

    /// True once something asked the app to quit ([`AppCore::request_quit`]).
    pub fn quit_requested(&self) -> bool {
        self.quit_request.is_cancelled()
    }

    /// Completes when something asks the app to quit ([`AppCore::request_quit`]): the window
    /// then quits as through the tray's Quit, a `--headless` run as on Ctrl-C.
    pub fn quit_request(&self) -> impl Future<Output = ()> + Send + 'static {
        self.quit_request.clone().cancelled_owned()
    }

    /// The after-all action, once its countdown ended: sleep and shutdown go to the power runner,
    /// quit to [`AppCore::request_quit`].
    fn run_after_all(&self, action: AfterAllAction) {
        if self.quitting.is_cancelled() {
            return;
        }
        match PowerAction::from_after_all(action) {
            Some(power) => self.power.run(power),
            None => self.request_quit(),
        }
    }

    /// Asks the app to quit as the tray's Quit does (TS `ui.quit()`): the scheduler's after-all quit,
    /// or a signal that ends the process (SIGTERM, a closed console). The waker runs too, so a window
    /// hidden in the tray sees it.
    pub fn request_quit(&self) {
        self.quit_request.cancel();
        self.wake();
    }

    /// TS `noteOwnClipboardText`: text TurboDL puts on the clipboard itself ("Copy link") must
    /// not come back as a new download.
    pub fn note_own_clipboard_text(&self, text: &str) {
        *lock(&self.own_clipboard_text) = Some(text.trim().to_string());
    }

    /// TS `handleClipboardText`: newly copied text that is a link to a listed file type, and not
    /// one already in the list, opens the confirmation window.
    pub async fn handle_clipboard_text(&self, text: &str) {
        {
            let mut own = lock(&self.own_clipboard_text);
            if own.as_deref() == Some(text.trim()) {
                return;
            }
            *own = None;
        }
        let settings = self.settings();
        if !settings.watch_clipboard {
            return;
        }
        let Some(url) = clipboard_link(text, &settings.capture_extensions) else {
            return;
        };
        if self.is_known_url(&url) {
            return;
        }
        let _ = self
            .handle_download_request(DownloadRequest {
                url,
                referrer: None,
                cookies: None,
                user_agent: None,
                filename: None,
                file_size: None,
                mime: None,
                source: CaptureSource::Clipboard,
                cookie_jar: None,
            })
            .await;
    }

    /// TS `isKnownUrl`: waiting for confirmation, or in the list and not completed.
    pub fn is_known_url(&self, url: &str) -> bool {
        self.pending.has_url(url)
            || self
                .manager
                .list()
                .iter()
                .any(|d| d.record.url == url && d.record.status != DownloadStatus::Completed)
    }

    /// `ipc.ts` `openFile`: opens a completed download's file if it still exists.
    pub async fn open_file(&self, id: &str) -> Result<Opened, String> {
        if self.is_closed() {
            return Ok(Opened::Nothing);
        }
        let Some(record) = self.manager.get(id) else {
            return Ok(Opened::Nothing);
        };
        let opener = self.opener.clone();
        self.blocking(move || match completed_file(&record) {
            Some(file) => opener.open(&file).map(|()| Opened::File),
            None => Ok(Opened::Nothing),
        })
        .await
        .and_then(|opened| opened)
    }

    /// `ipc.ts` `showInFolder`: selects the completed file in its folder; if it was moved or
    /// deleted (or isn't finished), opens its folder when that exists.
    pub async fn show_in_folder(&self, id: &str) -> Result<Opened, String> {
        if self.is_closed() {
            return Ok(Opened::Nothing);
        }
        let Some(record) = self.manager.get(id) else {
            return Ok(Opened::Nothing);
        };
        let opener = self.opener.clone();
        self.blocking(move || {
            if let Some(file) = completed_file(&record) {
                return opener.reveal(&file).map(|()| Opened::File);
            }
            let dir = Path::new(&record.dir);
            if dir.is_dir() {
                return opener.open(dir).map(|()| Opened::Folder);
            }
            Ok(Opened::Nothing)
        })
        .await
        .and_then(|opened| opened)
    }

    /// `controller.ts` `installExtension` and the IPC handler around it: replaces
    /// `<Documents>/TurboDL Extension` with a copy of the extension's files and opens that folder.
    /// Answers with the folder, for the steps that tell the user to load it in the browser.
    pub async fn install_extension(&self) -> Result<PathBuf, String> {
        let source = self.extension_dir.clone();
        let target = self.documents_dir.join("TurboDL Extension");
        let copy_to = target.clone();
        self.blocking(move || install_extension_files(&source, &copy_to))
            .await
            .and_then(|copied| copied)?;
        // `shell.openPath`'s answer is not looked at: the copy is there either way
        let opener = self.opener.clone();
        let folder = target.clone();
        let _ = self.blocking(move || opener.open(&folder)).await;
        Ok(target)
    }

    /// `ipc.ts` `openReleasesPage`: the releases page in the browser.
    pub async fn open_releases_page(&self) -> Result<(), String> {
        let opener = self.opener.clone();
        self.blocking(move || opener.open(Path::new(RELEASES_URL)))
            .await
            .and_then(|opened| opened)
    }

    /// Lets the spawned commands finish (see the module's "Quitting"), stops the profile list and
    /// the Instagram backup (each for at most 3 s) and closes the profiles' pages, stops the
    /// downloads (saved as queued, to start again with the app), writes state.json, settings.json
    /// and the profile list now, closes the bridge and frees the data folder. A second call does
    /// nothing.
    pub async fn shutdown(&self) -> io::Result<()> {
        // closing the tracker is atomic: only the first call goes on
        if !self.commands.close() {
            return Ok(());
        }
        // TS: the bot first, before the quit ends its jobs and the list stops: its state file keeps them as going on
        // (for the notices after the restart), and it sends no "Stopped" for them
        let _ = tokio::time::timeout(TELEGRAM_QUIT, self.telegram.stop()).await;
        self.quitting.cancel();
        // no after-all action while the app quits
        self.scheduler.stop();
        let _ = tokio::time::timeout(self.quit_wait, self.commands.wait()).await;
        self.closed.store(true, Ordering::SeqCst);
        // a settings change in flight finishes (and saves) before the flush below, unless it is
        // stuck (e.g. in a bridge rebind): the quit goes on without it after `quit_wait`. (A
        // change saves before it rebinds; after that its bridge closes at once, the stopped
        // manager ignores its poke and launch at login follows the setting it saved.)
        let deadline = tokio::time::Instant::now() + self.quit_wait;
        let _no_more_changes = tokio::time::timeout_at(deadline, self.updating.lock())
            .await
            .ok();
        // TS: the profile list, then a backup's item in flight, then the profiles' pages
        self.instagram.shut_down().await;
        let state = self.manager.shutdown().await;
        let settings = self.settings_file.flush();
        // an unfinished list shows as stopped when the app starts again
        if let Err(err) = self.instagram.flush_list() {
            eprintln!("Could not write the profile list: {err}");
        }
        // a free lock is taken even past the deadline (the lock is polled first); a rebind
        // stuck with it keeps the old bridge, which closes when the core is dropped
        if let Ok(mut slot) = tokio::time::timeout_at(deadline, self.bridge.lock()).await
            && let Some(mut bridge) = slot.take()
        {
            bridge.close().await;
        }
        if let Some(forwarder) = lock(&self.forwarder).take() {
            forwarder.abort();
        }
        lock(&self.instance_lock).take();
        state.and(settings)
    }

    /// [`Self::shutdown`] to its end, for a caller on a thread of its own (the window's), never on the runtime's.
    pub fn shutdown_blocking(&self) -> io::Result<()> {
        self.handle.block_on(self.shutdown())
    }

    /// TS `startBridge` / `restartBridge`: closes the running bridge, binds `port`, writes
    /// `api.json` (the port, or none and why) and tells the UI how it went.
    async fn bind_bridge(&self, slot: &mut Option<BridgeServer>, port: u16) {
        if let Some(mut old) = slot.take() {
            old.close().await;
        }
        if self.is_closed() {
            // the data folder may already be another copy's: never listen again
            return;
        }
        let handlers = Arc::new(BridgeAdapter::new(self.me.clone(), &self.version));
        let status = match BridgeServer::listen(handlers, port).await {
            Ok(mut server) if self.is_closed() => {
                // the quit began while it bound
                server.close().await;
                return;
            }
            Ok(server) => {
                let status = BridgeStatus {
                    ok: true,
                    port: server.port(),
                    error: None,
                };
                *slot = Some(server);
                status
            }
            Err(err) => BridgeStatus {
                ok: false,
                port,
                error: Some(bridge_error(port, &err)),
            },
        };
        *lock(&self.bridge_status) = status.clone();
        // before the UI hears of it (and before `start` returns): whoever sees the bind finds the file
        let port = status.ok.then_some(status.port);
        self.write_api_file(port, status.error.clone()).await;
        self.emit(CoreEvent::Bridge(status));
    }

    /// Turns launch at login on or off, off the runtime's threads. A failure is only logged, as
    /// TS does: the setting stays changed.
    async fn apply_launch_at_login(&self, enabled: bool) {
        let Some(login) = self.launch_at_login.clone() else {
            return;
        };
        let applied = self
            .blocking(move || login.apply(enabled).map_err(|err| err.to_string()))
            .await
            .and_then(|applied| applied);
        if let Err(err) = applied {
            eprintln!("Could not update the autostart entry: {err}");
        }
    }

    /// Settings' "Command line" (TS IPC `cliStatus`): whether `turbodl` is on the PATH; not supported without the
    /// system's install (see [`StartOptions::cli_install`]).
    pub async fn cli_status(&self) -> CliStatus {
        let Some(deps) = self.cli_install.clone() else {
            return CliStatus::default();
        };
        self.blocking(move || cli_install::cli_status(&deps))
            .await
            .unwrap_or_default()
    }

    /// Settings' "Install command line tool" (`install`) or "Remove", then the status afterwards (TS `changeCli`).
    pub async fn change_cli(&self, install: bool) -> (Result<(), String>, CliStatus) {
        let result = match self.cli_install.clone() {
            None => Err(cli_install::UNAVAILABLE.to_string()),
            Some(deps) => self
                .blocking(move || {
                    if install {
                        cli_install::install_cli(&deps)
                    } else {
                        cli_install::remove_cli(&deps)
                    }
                })
                .await
                .unwrap_or_else(|_| Err("Couldn't change the command line tool.".to_string())),
        };
        (result, self.cli_status().await)
    }

    /// Runs file-system and shell work off the runtime's worker threads. `Err` when the runtime
    /// shut down before it ran; a panic in `work` goes on in the caller.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, String> {
        match self.handle.spawn_blocking(work).await {
            Ok(value) => Ok(value),
            Err(err) => match err.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(err) => Err(err.to_string()),
            },
        }
    }

    /// Nothing runs or waits in the queue (when the manager says `Idle`).
    fn manager_is_idle(&self) -> bool {
        !self.manager.list().iter().any(|d| {
            matches!(
                d.record.status,
                DownloadStatus::Queued | DownloadStatus::Downloading
            )
        })
    }

    /// The view the manager would show for a record that just completed.
    fn completed_view(&self, record: DownloadRecord) -> DownloadView {
        if let Some(view) = self
            .manager
            .list()
            .into_iter()
            .find(|d| d.record.id == record.id)
        {
            return view;
        }
        // removed meanwhile: a view still carries no request headers or stream details
        DownloadView {
            record: DownloadRecord {
                headers: Default::default(),
                ytdlp: None,
                stream: None,
                extra: Default::default(),
                ..record
            },
            speed: 0.0,
            eta: None,
            connections: 0,
            note: None,
        }
    }
}

impl Drop for AppCore {
    fn drop(&mut self) {
        if let Some(forwarder) = lock(&self.forwarder).take() {
            forwarder.abort();
        }
        if let Some(update) = lock(&self.tool_update).take() {
            update.abort();
        }
    }
}

fn formats_error(error: impl Into<String>) -> FormatsResult {
    FormatsResult::Err {
        error: error.into(),
    }
}

fn decision_mode(mode: DecisionMode) -> Mode {
    match mode {
        DecisionMode::Now => Mode::Now,
        DecisionMode::Later => Mode::Later,
    }
}

/// A captured file's extension: the server's name for it, else its type, else `mp4`.
fn media_file_extension(info: &ProbeResult) -> String {
    let named = get_extension(info.filename.as_deref().unwrap_or(""));
    if !named.is_empty() {
        return named;
    }
    match extension_from_mime(info.mime.as_deref()) {
        "" => "mp4".to_string(),
        ext => ext.to_string(),
    }
}

/// The completed download's file, if it still exists (TS `filePath`).
fn completed_file(record: &DownloadRecord) -> Option<PathBuf> {
    if record.status != DownloadStatus::Completed {
        return None;
    }
    let file = Path::new(&record.dir).join(&record.filename);
    file.exists().then_some(file)
}

/// The scheduler of `core`: drives the manager, reads the scheduler settings as they are, tells
/// the UI about the countdown and runs the after-all action through the core.
fn new_scheduler(
    core: Weak<AppCore>,
    manager: &Arc<DownloadManager>,
    settings: &SharedSettings,
    now: Option<Clock>,
    countdown_seconds: Option<u32>,
) -> Scheduler {
    let settings = settings.clone();
    let on_countdown = core.clone();
    Scheduler::new(SchedulerOptions {
        target: manager.clone(),
        settings: Arc::new(move || lock(&settings).scheduler.clone()),
        run_action: Arc::new(move |action| {
            if let Some(core) = core.upgrade() {
                core.run_after_all(action);
            }
        }),
        on_countdown: Arc::new(move |state| {
            if let Some(core) = on_countdown.upgrade() {
                core.emit(CoreEvent::Countdown(state));
            }
        }),
        now,
        countdown_seconds,
    })
}

/// Turns the manager's events into the UI's. Holds the core weakly so it never keeps it alive.
async fn forward_events(core: Weak<AppCore>, mut events: broadcast::Receiver<ManagerEvent>) {
    loop {
        let event = events.recv().await;
        let Some(core) = core.upgrade() else {
            break;
        };
        let event = match event {
            Ok(ManagerEvent::Update(views)) => CoreEvent::Downloads(views),
            Ok(ManagerEvent::Removed(ids)) => CoreEvent::Removed(ids),
            Ok(ManagerEvent::Completed(record)) => {
                CoreEvent::Completed(Box::new(core.completed_view(*record)))
            }
            Ok(ManagerEvent::Idle) => {
                // here, not in the manager's own callback: the scheduler calls back into the
                // manager, which then holds no lock
                core.scheduler.on_idle();
                continue;
            }
            // manager events were missed: listen from now on, then send the whole state
            Err(broadcast::error::RecvError::Lagged(_)) => {
                events = events.resubscribe();
                // an Idle may be among them
                if core.manager_is_idle() {
                    core.scheduler.on_idle();
                }
                core.resync_event()
            }
            Err(broadcast::error::RecvError::Closed) => break,
        };
        core.emit(event);
    }
}

/// Replaces `target` with a copy of the folder `source`, which must hold a `manifest.json`.
fn install_extension_files(source: &Path, target: &Path) -> Result<PathBuf, String> {
    if !source.join("manifest.json").is_file() {
        return Err(EXTENSION_NOT_FOUND.to_string());
    }
    // never delete the files that are to be copied, nor copy a folder into itself (endlessly);
    // compared resolved (`..`, links, case on Windows), the paths themselves stay as given
    let (from, to) = (resolved(source), resolved(target));
    if from.starts_with(&to) {
        return Err("The extension folder is inside the folder it would replace.".to_string());
    }
    if to.starts_with(&from) {
        return Err("The folder it would replace is inside the extension folder.".to_string());
    }
    match std::fs::remove_dir_all(target) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.to_string()),
        _ => {}
    }
    copy_dir(source, target).map_err(|err| err.to_string())?;
    Ok(target.to_path_buf())
}

/// `path` resolved: its nearest existing ancestor canonicalized, then the rest (which doesn't
/// exist yet) as written, without `.` and `..` steps.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut base = path;
    loop {
        if let Ok(real) = base.canonicalize() {
            let mut out = real;
            for part in rest.into_iter().rev() {
                match part {
                    std::path::Component::ParentDir => {
                        out.pop();
                    }
                    std::path::Component::Normal(name) => out.push(name),
                    _ => {}
                }
            }
            return out;
        }
        let mut components = base.components();
        match components.next_back() {
            Some(last) => {
                rest.push(last);
                base = components.as_path();
            }
            // nothing of it exists (a relative path in a missing folder): as written
            None => return path.to_path_buf(),
        }
    }
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extension_at(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("manifest.json"), "{}").unwrap();
    }

    /// The source inside the folder it would replace, written so that only the resolved paths
    /// show it (a `..` step): the files to copy must not be deleted.
    #[test]
    fn install_extension_refuses_a_source_inside_the_target_however_it_is_written() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("Documents").join("TurboDL Extension");
        extension_at(&target.join("ext"));
        let source = root
            .path()
            .join("Documents")
            .join("other")
            .join("..")
            .join("TurboDL Extension")
            .join("ext");
        std::fs::create_dir_all(root.path().join("Documents").join("other")).unwrap();
        assert_eq!(
            install_extension_files(&source, &target).unwrap_err(),
            "The extension folder is inside the folder it would replace."
        );
        assert!(target.join("ext").join("manifest.json").exists());
    }

    /// The folder to replace inside the source (it doesn't exist yet): copying would never end.
    #[test]
    fn install_extension_refuses_a_target_inside_the_source() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("ext");
        extension_at(&source);
        let target = root
            .path()
            .join("x")
            .join("..")
            .join("ext")
            .join("sub")
            .join("TurboDL Extension");
        assert_eq!(
            install_extension_files(&source, &target).unwrap_err(),
            "The folder it would replace is inside the extension folder."
        );
        assert!(!source.join("sub").exists());
        assert!(source.join("manifest.json").exists());
    }

    #[test]
    fn install_extension_copies_between_unrelated_folders() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("ext");
        extension_at(&source);
        // a target whose parent doesn't exist yet
        let target = root.path().join("Documents").join("TurboDL Extension");
        assert_eq!(install_extension_files(&source, &target).unwrap(), target);
        assert!(target.join("manifest.json").exists());
    }

    #[test]
    fn http_addresses() {
        assert!(is_http_address("http://a"));
        assert!(is_http_address("HTTPS://a/b.zip"));
        assert!(!is_http_address("ftp://a"));
        assert!(!is_http_address("httpx://a"));
        assert!(!is_http_address("example.com"));
        assert!(!is_http_address(""));
    }

    /// A settings change stuck in a bridge rebind holds both the settings lock and the bridge's:
    /// the quit waits for them no longer than `quit_wait`, and still writes state and settings.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stuck_settings_change_holds_the_quit_no_longer_than_quit_wait() {
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("user");
        let core = AppCore::start(
            AppPaths {
                data_dir: data_dir.clone(),
                downloads_dir: root.path().join("Downloads"),
            },
            StartOptions {
                port: Some(0),
                // only the quit's flush writes
                save_debounce: Duration::from_secs(60),
                quit_wait: Duration::from_millis(300),
                opener: Arc::new(NoOpener),
                ..StartOptions::default()
            },
        )
        .await
        .unwrap();
        core.update_settings(serde_json::json!({ "maxConcurrent": 7 }))
            .await;
        let updating = core.updating.lock().await;
        let bridge = core.bridge.lock().await;
        let started = std::time::Instant::now();
        let quit = tokio::time::timeout(Duration::from_secs(5), core.shutdown()).await;
        let took = started.elapsed();
        assert!(quit.expect("the quit hung").is_ok());
        assert!(
            took >= Duration::from_millis(250) && took < Duration::from_secs(2),
            "quit took {took:?}"
        );
        let saved = std::fs::read_to_string(data_dir.join("settings.json")).unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["maxConcurrent"], 7);
        drop((updating, bridge));
    }

    #[test]
    fn an_install_never_deletes_the_folder_it_copies_from() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("TurboDL Extension");
        let source = target.join("nested");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("manifest.json"), "{}").unwrap();
        assert!(install_extension_files(&source, &target).is_err());
        assert!(install_extension_files(&target, &target).is_err());
        assert!(source.join("manifest.json").is_file());
    }

    #[test]
    fn bridge_errors_say_what_to_do() {
        let busy = io::Error::from(io::ErrorKind::AddrInUse);
        assert_eq!(
            bridge_error(47123, &busy),
            "Port 47123 is used by another program. Choose another port in Settings."
        );
        let other = io::Error::other("boom");
        assert_eq!(
            bridge_error(1, &other),
            "Could not start the browser bridge: boom"
        );
    }
}
