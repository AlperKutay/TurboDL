//! `AppCore`'s Instagram half (TS `controller.ts`: the constructor's Instagram wiring, `shutdown`'s Instagram steps,
//! and the commands built on them). The services are built once, as the app starts, from the
//! [`InstagramPlatform`]; what they tell the app (a backup's view, the screen's backup, the profile list) reaches the
//! core through a `Weak<AppCore>`, so no service keeps the core (or itself) alive.
//!
//! # Threads
//!
//! Keyring calls (loading the session, saving one taken, forgetting it) run on the blocking threads; nothing here
//! starts a browser while the app starts (a browser launch waits for the start sweep, which runs after `start`).
//! Jobs are created only on runtime tasks (their runner runs its first steps in `Jobs::create`).
//!
//! # Sign-out
//!
//! Every sign-out is `SavedService::sign_out`, whose hook ([`released_at_sign_out`]) lets go of the profile pages
//! opened with the session. A later sign-out path (the API's, the bot's) calls it and gets the pages' release with it.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use futures_util::FutureExt;
use turbodl_core::engine::http::Headers;
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::{BackupView, MediaFetch, SourceError};
use turbodl_core::instagram::backups::{Backups, BackupsDeps};
use turbodl_core::instagram::driver::SignInWindow;
use turbodl_core::instagram::lane::{InstagramLane, LaneDeps};
use turbodl_core::instagram::ledger::LedgerStore;
use turbodl_core::instagram::links::parse_instagram_link;
use turbodl_core::instagram::pacer::InstagramPacer;
use turbodl_core::instagram::profile_index::ProfileIndex;
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::instagram::profile_pages::ProfilePages;
use turbodl_core::instagram::profile_service::{ProfileService, ProfileServiceDeps};
use turbodl_core::instagram::saved_service::{
    InstagramAccount, SavedService, SavedServiceDeps, SessionGate, SharedSession, SignOutHook,
};
use turbodl_core::instagram::session::InstagramSession;
use turbodl_core::jobs::instagram_job::{InstagramJobDeps, run_instagram_job};
use turbodl_core::jobs::job_record::{JobOutcome, JobRecord};
use turbodl_core::jobs::list_jobs::{ListDeps, ProfileListFile};
use turbodl_core::jobs::model::JobReason;
use turbodl_core::jobs::profile_lists::ProfileLists;
use turbodl_core::jobs::registry::{Jobs, JobsOptions};
use turbodl_core::jobs::screen_job::{ScreenBackupView, ScreenBackups, ScreenBackupsDeps};
use turbodl_core::manager::DownloadManager;
use turbodl_core::model::BrowserCookie;

use super::instagram_picker::Pickers;
use super::{AppCore, CoreEvent, QUITTING, lock};
use crate::instagram::pictures::PictureFetch;
use crate::instagram::platform::InstagramPlatform;
use crate::instagram::view::{InstagramState, OpenRequest};
use crate::instagram_browser::RunningBrowsers;
use crate::settings_io::SharedSettings;

/// The session's file in the data folder: the Rust app's own sealed format (see `InstagramSession`), never the
/// Electron app's.
pub(crate) const SESSION_FILE: &str = "instagram-session.bin";
/// TS `shutdown`: how long the quit waits for the list to stop, and then for a backup's item in flight.
const QUIT_STEP: Duration = Duration::from_secs(3);
/// TS `runJob`: what a job of an address TurboDL doesn't read answers (this build runs Instagram's jobs only).
const NOT_INSTAGRAM: &str =
    "TurboDL opens Instagram posts, reels, stories, highlights, profiles and Saved.";

/// The session as loaded at start, off the runtime's threads (it may ask the keyring).
pub(crate) struct LoadedSession {
    session: InstagramSession,
    memory_only: bool,
    /// Why the kept session couldn't be read.
    note: Option<String>,
}

/// What the windows are told when the kept session couldn't be read at start.
fn unreadable_note(err: &io::Error) -> String {
    format!(
        "TurboDL couldn't read the kept Instagram session ({err}), so it starts signed out. Sign in to Instagram again."
    )
}

/// What the windows are told when a sign-in couldn't be kept in the keyring.
fn unsaved_note(err: &io::Error) -> String {
    format!(
        "TurboDL couldn't keep your Instagram sign-in in the system keyring ({err}): it lasts until TurboDL quits."
    )
}

/// Loads the kept session on the blocking threads. A session that can't be read (a lost key, a keyring that
/// failed for a moment, a damaged file) starts signed out, and says why on stderr.
pub(crate) async fn load_session(
    data_dir: &Path,
    platform: &dyn InstagramPlatform,
) -> LoadedSession {
    let crypt = platform.crypt();
    let mut session = InstagramSession::new(data_dir.join(SESSION_FILE), crypt.clone());
    let work = move || {
        // a lost key and a keyring that failed for a moment read alike: signed out, and the windows say why
        let note = session.load().err().map(|err| {
            let note = unreadable_note(&err);
            eprintln!("{note}");
            note
        });
        LoadedSession {
            memory_only: !crypt.available(),
            session,
            note,
        }
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(loaded) => loaded,
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}

/// What the Instagram services tell the core through.
type Core = Weak<AppCore>;

/// The app's Instagram parts (TS controller fields): the session and its writers' gate, the account's backup slot,
/// the Saved and profile services, the profile list and the screens' backups. The account's one pace and read slot
/// (lane), and the jobs, live in the services that use them.
pub(crate) struct Instagram {
    pub(crate) session: SharedSession,
    pub(crate) writer: SessionGate,
    /// Profile and tagged pages, and the picker's finder.
    pub(crate) pages: Arc<dyn ProfilePages>,
    pub(crate) sign_in_window: Arc<dyn SignInWindow>,
    /// What Instagram's CDN sees with the picker's downloads.
    pub(crate) agent: Agent,
    /// The screens' pictures (covers, thumbnails).
    pub(crate) pictures: Arc<dyn PictureFetch>,
    pub(crate) backups: Backups,
    pub(crate) saved: SavedService,
    pub(crate) profiles: ProfileService,
    pub(crate) screen: ScreenBackups,
    /// The jobs a list's profiles and the screens' profile backups run as (the API's too, later).
    pub(crate) jobs: Jobs,
    pub(crate) lists: ProfileLists,
    pub(crate) list_file: Arc<ProfileListFile>,
    /// What the windows show of the session, kept apart so the UI thread never waits on the session's lock.
    view: Arc<SessionView>,
    /// What each open picker was shown, where its page landed, and its read under way.
    pub(super) pickers: Mutex<Pickers>,
    /// The screen the last link asked for, until the main window takes it (TS `openRequest`).
    pub(super) open_request: Mutex<Option<OpenRequest>>,
    /// The platform's browsers running or being torn down, which the quit waits for.
    running: RunningBrowsers,
}

/// What [`Instagram::new`] is built from.
pub(crate) struct Wiring<'a> {
    pub me: Core,
    pub platform: &'a dyn InstagramPlatform,
    pub loaded: LoadedSession,
    pub data_dir: &'a Path,
    pub settings: SharedSettings,
    pub manager: Arc<DownloadManager>,
}

impl Instagram {
    /// TS controller constructor, Instagram's part. Must run on the runtime the core uses (the profile list's file
    /// is read here and its runs are spawned there).
    pub(crate) fn new(w: Wiring<'_>) -> Self {
        let Wiring {
            me,
            platform,
            loaded,
            data_dir,
            settings,
            manager,
        } = w;
        let signed_in = loaded.session.signed_in();
        let session: SharedSession = Arc::new(RwLock::new(loaded.session));
        let writer = SessionGate::default();
        let clock = platform.clock();
        let agent = platform.agent();
        let pacer = Arc::new(InstagramPacer::new(clock.clone()));
        let held = {
            let pacer = pacer.clone();
            Arc::new(move || pacer.held())
        };
        let ledgers = LedgerStore::new(data_dir.join("instagram-backups"));
        let backups = Backups::new(BackupsDeps {
            ledgers: Arc::new(ledgers.clone()),
            fetch: Arc::new(AgentFetch {
                fetch: platform.fetch(),
                agent: agent.clone(),
            }),
            clock: clock.clone(),
            headers: Arc::new({
                let agent = agent.clone();
                move || cdn_headers(&agent.known())
            }),
            held: held.clone(),
            on_backup: Arc::new({
                let me = me.clone();
                move |view: &BackupView| {
                    if let Some(core) = me.upgrade() {
                        core.instagram_backup_changed(view);
                    }
                }
            }),
        });
        let lane = InstagramLane::new(LaneDeps {
            clock: clock.clone(),
            random: Arc::new(fastrand::f64),
            held,
            // through the core, never the backups themselves: their last run's page source holds the lane
            settled: Arc::new({
                let me = me.clone();
                move || match me.upgrade() {
                    Some(core) => core.instagram.backups.settled().boxed(),
                    None => async {}.boxed(),
                }
            }),
        });
        let base_dir = {
            let settings = settings.clone();
            Arc::new(move || std::path::PathBuf::from(&lock(&settings).base_dir))
        };
        let now_ms = {
            let now = platform.wall_clock();
            Arc::new(move || now())
        };
        let saved = SavedService::new(SavedServiceDeps {
            session: session.clone(),
            writer: writer.clone(),
            agent: agent.clone(),
            get: platform.get(),
            collections: platform.collections(),
            sign_out: released_at_sign_out(platform.sign_out(), me.clone()),
            user_data_dir: data_dir.to_path_buf(),
            base_dir: base_dir.clone(),
            pacer: pacer.clone(),
            backups: backups.clone(),
        });
        let pages = platform.pages();
        let profiles = ProfileService::new(ProfileServiceDeps {
            session: session.clone(),
            pages: pages.clone(),
            by_account: Arc::new({
                let settings = settings.clone();
                move || lock(&settings).instagram_by_account
            }),
            pacer: pacer.clone(),
            backups: backups.clone(),
            index: ProfileIndex::new(data_dir.join("instagram-profiles.json"), ledgers),
            base_dir,
            now: now_ms.clone(),
            lane: lane.clone(),
        });
        let job_deps = InstagramJobDeps {
            session: session.clone(),
            find: Arc::new({
                let (pages, session) = (pages.clone(), session.clone());
                move |link, cancel| {
                    let pages = pages.clone();
                    let cookies = read(&session).cookies();
                    async move { pages.find(&link, cookies, Some(&cancel)).await }.boxed()
                }
            }),
            profiles: profiles.clone(),
            saved: saved.clone(),
            backups: backups.clone(),
            pacer: pacer.clone(),
            lane: lane.clone(),
            manager,
            settings: Arc::new({
                let settings = settings.clone();
                move || lock(&settings).clone()
            }),
            agent: agent.clone(),
        };
        let jobs = Jobs::new(JobsOptions {
            now: Some(now_ms.clone()),
            ..JobsOptions::new(Arc::new(move |job: JobRecord| {
                let deps = job_deps.clone();
                async move {
                    match parse_instagram_link(&job.request().url) {
                        Some(link) => run_instagram_job(job, link, deps).await,
                        None => job.end(JobOutcome::failed(JobReason::Unsupported, NOT_INSTAGRAM)),
                    }
                }
                .boxed()
            }))
        });
        let screen = ScreenBackups::new(ScreenBackupsDeps {
            jobs: jobs.clone(),
            backups: backups.clone(),
            lane: lane.clone(),
            session: session.clone(),
            profiles: profiles.clone(),
            saved: saved.clone(),
            tell: Arc::new({
                let me = me.clone();
                move |view: Option<&ScreenBackupView>| {
                    if let Some(core) = me.upgrade() {
                        core.screen_backup_told(view);
                    }
                }
            }),
        });
        let list_file = Arc::new(ProfileListFile::new(data_dir));
        // its waits hold nothing of the account's: no pace, no read slot, no backup slot
        let lists = ProfileLists::new(Arc::new(ListDeps {
            jobs: jobs.clone(),
            file: list_file.clone(),
            profiles: profiles.clone(),
            now: Some(now_ms),
            on_change: Arc::new({
                let me = me.clone();
                move |list: Option<&ProfileListView>| {
                    if let Some(core) = me.upgrade() {
                        core.profile_list_changed(list);
                    }
                }
            }),
            notify: Arc::new(move |text: &str| {
                if let Some(core) = me.upgrade() {
                    core.profile_list_notice(text);
                }
            }),
        }));
        Self {
            session,
            writer,
            pages,
            sign_in_window: platform.sign_in_window(),
            agent,
            pictures: platform.pictures(),
            backups,
            saved,
            profiles,
            screen,
            jobs,
            lists,
            list_file,
            view: Arc::new(SessionView {
                signed_in: AtomicBool::new(signed_in),
                memory_only: AtomicBool::new(loaded.memory_only),
                no_keyring: loaded.memory_only,
                note: Mutex::new(loaded.note),
            }),
            pickers: Mutex::default(),
            open_request: Mutex::default(),
            running: platform.running_browsers(),
        }
    }

    /// What the windows show of the session (never waits on the session's lock).
    pub(crate) fn state(&self) -> InstagramState {
        self.view.state()
    }

    /// TS `shutdown`'s Instagram steps, in its order: the list first (the profile it is at comes back as waiting,
    /// not as an outcome of the quit), then a backup's item in flight (it removes its temporary file), each for at
    /// most 3 s; then every page the profiles hold, and, for at most 3 s more, every teardown under way: the
    /// profiles' closes and every browser of the platform's still running or being torn down (a picker's or Saved's
    /// read called off by the quit, a sign-in window closed by it). A teardown still going after that is cut short
    /// when the runtime goes: its browser is killed (Windows' Job Object, Linux's parent-death signal), and a
    /// profile folder left behind is removed by the next start's sweep.
    pub(crate) async fn shut_down(&self) {
        let _ = tokio::time::timeout(QUIT_STEP, self.lists.stop()).await;
        let _ = tokio::time::timeout(QUIT_STEP, self.backups.stop()).await;
        self.profiles.close_all();
        let torn_down =
            futures_util::future::join(self.profiles.pages_closed(), self.running.none_left());
        let _ = tokio::time::timeout(QUIT_STEP, torn_down).await;
    }

    /// The list's last change on disk now (an unfinished list shows as stopped at the next start).
    pub(crate) fn flush_list(&self) -> io::Result<()> {
        self.list_file.flush()
    }
}

/// The backups' CDN fetches with the browser's agent. A run's headers are taken as it starts, when the agent may
/// not be known yet (after a restart Saved's collections come from their file, with no request that would ask
/// for it): each fetch asks for the agent first, in the run's own task, which may start a short headless browser
/// the first time (never while the app starts). One point for every start and Continue.
///
/// An agent that can't be had (no browser) is not kept: each fetch asks again (quickly: with no browser installed
/// nothing is started) and goes out with the Referer alone, as the cookie-less CDN allows. That is out of reach in a
/// real run today: a backup's posts come from a page the browser read (a profile) or from Saved's REST calls, which
/// need the agent first (`SavedClient` refuses without it), so a run that gets as far as its fetches had its agent;
/// only a browser removed during the run would get here.
struct AgentFetch {
    fetch: Arc<dyn MediaFetch>,
    agent: Agent,
}

#[async_trait::async_trait]
impl MediaFetch for AgentFetch {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        headers: &Headers,
        progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), SourceError> {
        let agent = tokio::select! {
            agent = self.agent.get() => agent,
            // stopped meanwhile: the fetch sees it at once
            () = cancel.cancelled() => String::new(),
        };
        if agent.is_empty() || headers.contains_key("User-Agent") {
            return self.fetch.fetch(url, file, headers, progress, cancel).await;
        }
        let mut headers = headers.clone();
        headers.insert("User-Agent".into(), agent);
        self.fetch
            .fetch(url, file, &headers, progress, cancel)
            .await
    }
}

/// Saved's sign-out hook: the platform's, then the profile pages opened with the session are let go
/// (`ProfileService::reopen_signed_out`; TS: the hidden pages' shared partition is cleared). Every sign-out goes
/// through `SavedService::sign_out`, so none can skip the pages, whoever calls it (the window now; the API and the
/// bot later). Reached through the core: the backups' last run may hold Saved's service, which holds this hook.
fn released_at_sign_out(platform: SignOutHook, me: Core) -> SignOutHook {
    Arc::new(move || {
        let cleared = platform();
        let me = me.clone();
        async move {
            cleared.await;
            if let Some(core) = me.upgrade() {
                core.instagram.profiles.reopen_signed_out();
            }
        }
        .boxed()
    })
}

/// What Instagram's CDN gets with every backup fetch (TS `Backups.deps.headers`): the agent once it is known.
fn cdn_headers(agent: &str) -> Headers {
    let mut headers = Headers::new();
    headers.insert("Referer".into(), "https://www.instagram.com/".into());
    if !agent.is_empty() {
        headers.insert("User-Agent".into(), agent.into());
    }
    headers
}

/// What the windows show of the session. A writer of the session (a sign-in, a sign-out) changes it before it
/// lets go of the writers' gate, so the state shown is the last writer's.
struct SessionView {
    signed_in: AtomicBool,
    /// No keyring at start, or the session kept couldn't be saved in it.
    memory_only: AtomicBool,
    /// No keyring at start: a session that is saved again is still kept in memory only.
    no_keyring: bool,
    /// What the windows should know about the kept session (`InstagramState::session_note`).
    note: Mutex<Option<String>>,
}

impl SessionView {
    /// Whether a session is kept; true when that changed.
    fn set_signed_in(&self, signed_in: bool) -> bool {
        self.signed_in.swap(signed_in, Ordering::SeqCst) != signed_in
    }

    /// The session kept now and how it is kept: `Ok` when it is in the keyring as far as there is one (or nothing
    /// is kept at all), `Err` with what to tell when it is in memory only; true when anything shown changed.
    fn set_kept(&self, signed_in: bool, kept: Result<(), String>) -> bool {
        let mut changed = self.set_signed_in(signed_in);
        let memory_only = self.no_keyring || kept.is_err();
        changed |= self.memory_only.swap(memory_only, Ordering::SeqCst) != memory_only;
        let note = kept.err();
        let mut shown = lock(&self.note);
        changed |= *shown != note;
        *shown = note;
        changed
    }

    fn state(&self) -> InstagramState {
        InstagramState {
            signed_in: self.signed_in.load(Ordering::SeqCst),
            memory_only: self.memory_only.load(Ordering::SeqCst),
            session_note: lock(&self.note).clone(),
        }
    }
}

/// The session, read (a writer holds it only while it saves).
pub(crate) fn read(session: &SharedSession) -> std::sync::RwLockReadGuard<'_, InstagramSession> {
    session.read().unwrap_or_else(|e| e.into_inner())
}

impl AppCore {
    /// Takes `jar`'s Instagram cookies as the session when they hold one (TS `instagramSession.take`): a sign-in's,
    /// or a browser's that came with a link. Saved on the blocking threads (the keyring may be asked) under the
    /// writers' gate, so it never lands between a sign-out's clear and its forgetting the key; the session's own
    /// lock is taken only to swap the cookies in once saved, so readers never wait for the keyring. A session that
    /// couldn't be saved is kept in memory all the same (said on stderr, and the windows are told it is
    /// memory-only). True when the jar held a session.
    pub(crate) async fn take_instagram_session(&self, jar: Vec<BrowserCookie>) -> bool {
        let (session, writer, view) = (
            self.instagram.session.clone(),
            self.instagram.writer.clone(),
            self.instagram.view.clone(),
        );
        let taken = self
            .blocking(move || {
                let _writer = writer.lock().unwrap_or_else(|e| e.into_inner());
                let Some(mine) = InstagramSession::session_in(&jar) else {
                    // a jar without a session changes nothing kept
                    return (false, false);
                };
                // sealed and written under the gate only: readers go on with the session as it was meanwhile
                let file = read(&session).writer();
                let saved = file.save(&mine).map_err(|err| {
                    let note = unsaved_note(&err);
                    eprintln!("{note}");
                    note
                });
                let signed_in = {
                    let mut session = session.write().unwrap_or_else(|e| e.into_inner());
                    session.set_cookies(mine);
                    session.signed_in()
                };
                // shown before the gate is let go: the last writer's state is the one shown
                (true, view.set_kept(signed_in, saved))
            })
            .await;
        let Ok((taken, changed)) = taken else {
            // the runtime is shutting down
            return false;
        };
        if changed {
            self.emit(CoreEvent::Instagram(self.instagram.state()));
        }
        taken
    }

    /// TS `instagramSignIn`: Instagram's own sign-in in a window, on the check page the picker `pending_id`'s page
    /// landed on if any (else the sign-in page); its cookies become the session, and a profile seen signed out on
    /// the screen is opened afresh with it. `Ok(false)` when the window was closed first (or its cookies held no
    /// session); `Err` with the reason when no window could be opened (no browser), or when the app quits meanwhile
    /// (the window closes then).
    pub async fn instagram_sign_in(&self, pending_id: Option<&str>) -> Result<bool, String> {
        let at = pending_id.and_then(|id| self.instagram.check_of(id));
        let cookies = read(&self.instagram.session).cookies();
        let window = self.instagram.sign_in_window.clone();
        let signed = tokio::select! {
            biased;
            () = self.quitting.cancelled() => return Err(QUITTING.to_string()),
            signed = window.sign_in(at.as_deref(), &cookies) => signed?,
        };
        let Some(jar) = signed else {
            return Ok(false);
        };
        if !self.take_instagram_session(jar).await {
            return Ok(false);
        }
        self.instagram.profiles.reopen_signed_in();
        Ok(true)
    }

    /// TS `instagramAccount`: whether a session is kept and, when Instagram says, the account's username (asked
    /// once per session). Asking Instagram needs the browser's agent: when no page of the browser ran yet, this may
    /// start a short headless browser to learn it, once per run (the TS knew its agent from the start).
    pub async fn instagram_account(&self) -> InstagramAccount {
        let account = self.instagram.saved.account_info().await;
        // a session that expired since it was taken shows as gone; read and shown under the writers' gate (on a
        // blocking thread: a writer holds it across a keyring call), so a sign-in or sign-out that ends meanwhile
        // stays the last writer shown
        let (session, writer, view) = (
            self.instagram.session.clone(),
            self.instagram.writer.clone(),
            self.instagram.view.clone(),
        );
        let changed = self
            .blocking(move || {
                let _writer = writer.lock().unwrap_or_else(|e| e.into_inner());
                view.set_signed_in(read(&session).signed_in())
            })
            .await
            .unwrap_or(false);
        if changed {
            self.emit(CoreEvent::Instagram(self.instagram.state()));
        }
        account
    }

    /// TS `instagramSignOut`: stops the backup going on (once its item in flight is dropped), forgets the session
    /// (memory, its file, and its key in the keyring, a sign-in waiting meanwhile), the account and what was served,
    /// and lets go of the hidden pages opened with it (Saved's sign-out hook, [`released_at_sign_out`]). Every step
    /// runs; `Err` says what couldn't be removed (a file, the key).
    pub async fn instagram_sign_out(&self) -> Result<(), String> {
        let cleared = self.instagram.saved.sign_out().await;
        let (session, writer, view) = (
            self.instagram.session.clone(),
            self.instagram.writer.clone(),
            self.instagram.view.clone(),
        );
        // shown under the gate: a sign-in that came after the sign-out is the last writer, and stays shown
        let changed = self
            .blocking(move || {
                let _writer = writer.lock().unwrap_or_else(|e| e.into_inner());
                if read(&session).signed_in() {
                    return false;
                }
                // nothing kept: nothing in memory only, nothing to say of it
                view.set_kept(false, Ok(()))
            })
            .await
            .unwrap_or(false);
        if changed {
            self.emit(CoreEvent::Instagram(self.instagram.state()));
        }
        cleared.map_err(|err| err.to_string())
    }

    /// Every view of the backup going on (the backups' `on_backup`, called with no lock of theirs held, in the
    /// order of the views): the screens' backup hears of it first (a backup that isn't its job's makes its ended
    /// one old news), then the windows (TS `onBackup`).
    fn instagram_backup_changed(&self, view: &BackupView) {
        self.instagram.screen.backup_changed(Some(view));
        self.emit(CoreEvent::InstagramBackup(Box::new(view.clone())));
    }

    /// The screens' backup changed (`ScreenBackups`' `tell`, called with its state locked: tells the windows, and
    /// never calls back into it).
    fn screen_backup_told(&self, view: Option<&ScreenBackupView>) {
        self.emit(CoreEvent::ScreenBackup(view.cloned().map(Box::new)));
    }

    /// The profile list changed (called with the list's lock released, in order; may read or stop the list, never
    /// start, continue or close it): the windows are told. The Telegram bot's `listChanged` belongs here too (its
    /// slice).
    fn profile_list_changed(&self, list: Option<&ProfileListView>) {
        self.emit(CoreEvent::ProfileList(list.cloned().map(Box::new)));
    }

    /// The list finished, or stopped by itself (same rules as `profile_list_changed`): the notify module shows it
    /// (never here: this runs under the list's tell lock). The Telegram bot's `listNotice` belongs here too (its
    /// slice).
    fn profile_list_notice(&self, text: &str) {
        self.emit(CoreEvent::ListNotice(text.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use turbodl_core::instagram::options::DEFAULT_SAVE_OPTIONS;
    use turbodl_core::instagram::profile_list::{ListState, ListWait};
    use turbodl_core::jobs::profile_lists::ListStart;
    use turbodl_testkit::{FileSpec, TestServer};

    use super::*;
    use crate::core::{AppPaths, NoOpener, StartOptions};
    use crate::instagram::demo::DemoPlatform;
    use crate::instagram::platform::NoInstagram;

    async fn start(root: &Path, platform: Arc<dyn InstagramPlatform>) -> Arc<AppCore> {
        let data = root.join("user");
        std::fs::create_dir_all(&data).unwrap();
        let settings = serde_json::json!({ "baseDir": root.join("dl").to_string_lossy() });
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        AppCore::start(
            AppPaths {
                data_dir: data,
                downloads_dir: root.join("Downloads"),
            },
            StartOptions {
                port: Some(0),
                opener: Arc::new(NoOpener),
                instagram: platform,
                ..StartOptions::default()
            },
        )
        .await
        .unwrap()
    }

    /// The files still being written (`.turbodl`) under `dir`.
    fn unfinished(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(unfinished(&path));
            } else if path.to_string_lossy().ends_with(".turbodl") {
                found.push(path);
            }
        }
        found
    }

    /// TS "writes the list's last change when the app quits": a change still waiting for its debounced write is on
    /// disk once the quit is done.
    #[tokio::test(flavor = "multi_thread")]
    async fn quitting_writes_the_profile_lists_last_change() {
        let root = tempfile::tempdir().unwrap();
        let core = start(root.path(), Arc::new(NoInstagram)).await;
        let lists = &core.instagram.lists;
        lists
            .begin(
                ListStart {
                    name: "friends.txt".into(),
                    usernames: vec!["someone".into()],
                    options: DEFAULT_SAVE_OPTIONS,
                    wait: ListWait { min: 1, max: 2 },
                },
                false,
            )
            .unwrap();
        let mut view = None;
        for _ in 0..500 {
            view = lists.view().filter(|l| l.state == ListState::Finished);
            if view.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let view = view.expect("the list didn't finish");
        core.shutdown().await.unwrap();
        let file = root.path().join("user").join("instagram-profile-list.json");
        let kept: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(kept, serde_json::to_value(&view).unwrap());
    }

    /// TS "waits, when quitting, for a backup's item in flight to be dropped": its temporary file is gone once the
    /// quit is done.
    #[tokio::test(flavor = "multi_thread")]
    async fn quitting_waits_for_a_backups_item_in_flight() {
        let server = TestServer::start().await;
        for n in 0..3 {
            server.set_file(
                &format!("/ig/{n}.png"),
                FileSpec {
                    content_type: Some("image/png".into()),
                    throttle_bytes_per_sec: Some(20_000),
                    ..FileSpec::new(vec![7u8; 400_000])
                },
            );
        }
        let root = tempfile::tempdir().unwrap();
        let demo = DemoPlatform::new(&server.url(""), false);
        let core = start(root.path(), Arc::new(demo)).await;
        core.instagram.saved.collections(true).await;
        let started = core.instagram.screen.start_saved_backup("demo-trips").await;
        assert!(started.is_ok(), "{started:?}");
        let dl = root.path().join("dl");
        for _ in 0..500 {
            if !unfinished(&dl).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!unfinished(&dl).is_empty(), "no item was in flight");
        core.shutdown().await.unwrap();
        assert_eq!(unfinished(&dl), Vec::<PathBuf>::new());
        assert!(!core.instagram.backups.is_running());
    }

    /// The CDN stood in for: every item is a few bytes, and the headers of each fetch are kept; held as long as
    /// anything holds the backups. `holds`: each fetch waits until its run is stopped.
    #[derive(Default)]
    struct Cdn {
        holds: bool,
        seen: Mutex<Vec<Headers>>,
        /// The core, set once it started: a held fetch, as its run is stopped, says how the list stood then.
        probe: std::sync::OnceLock<Weak<AppCore>>,
        /// The list's state each time a held fetch's run was stopped.
        list_at_stop: Mutex<Vec<Option<ListState>>>,
    }

    #[async_trait::async_trait]
    impl turbodl_core::instagram::backup::MediaFetch for Cdn {
        async fn fetch(
            &self,
            _url: &str,
            file: &Path,
            headers: &Headers,
            _progress: &(dyn Fn(f64) + Send + Sync),
            cancel: &tokio_util::sync::CancellationToken,
        ) -> Result<(), turbodl_core::instagram::backup::SourceError> {
            lock(&self.seen).push(headers.clone());
            if self.holds {
                cancel.cancelled().await;
                if let Some(core) = self.probe.get().and_then(Weak::upgrade) {
                    let state = core.instagram.lists.view().map(|l| l.state);
                    lock(&self.list_at_stop).push(state);
                }
                return Err("Cancelled.".into());
            }
            std::fs::write(file, b"item").map_err(Into::into)
        }
    }

    /// The demo's pages, saying which profiles were opened.
    struct Opened {
        pages: Arc<dyn ProfilePages>,
        names: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl ProfilePages for Opened {
        fn open(
            &self,
            username: &str,
            cookies: Vec<BrowserCookie>,
        ) -> Arc<dyn turbodl_core::instagram::profile_pages::ProfileSource> {
            lock(&self.names).push(username.to_string());
            self.pages.open(username, cookies)
        }

        fn open_tagged(
            &self,
            username: &str,
            cookies: Vec<BrowserCookie>,
        ) -> Arc<dyn turbodl_core::instagram::tagged_feed::TaggedSource> {
            self.pages.open_tagged(username, cookies)
        }

        async fn find(
            &self,
            link: &turbodl_core::instagram::links::InstagramLink,
            cookies: Vec<BrowserCookie>,
            cancel: Option<&tokio_util::sync::CancellationToken>,
        ) -> turbodl_core::instagram::finder::FindOutcome {
            self.pages.find(link, cookies, cancel).await
        }
    }

    /// The demo, its CDN, its opened pages and its agent shared with the test.
    struct CountedDemo {
        demo: DemoPlatform,
        cdn: Arc<Cdn>,
        pages: Arc<Opened>,
        agent: Agent,
    }

    impl CountedDemo {
        fn new(cdn: Arc<Cdn>, agent: Agent) -> Self {
            let demo = DemoPlatform::new("http://127.0.0.1:9", false);
            let pages = Arc::new(Opened {
                pages: demo.pages(),
                names: Mutex::default(),
            });
            Self {
                demo,
                cdn,
                pages,
                agent,
            }
        }
    }

    impl InstagramPlatform for CountedDemo {
        fn pages(&self) -> Arc<dyn ProfilePages> {
            self.pages.clone()
        }

        fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
            self.demo.sign_in_window()
        }

        fn crypt(&self) -> Arc<dyn turbodl_core::instagram::session::Crypt> {
            self.demo.crypt()
        }

        fn agent(&self) -> Agent {
            self.agent.clone()
        }

        // the demo's own answers: nothing here reaches the network
        fn get(&self) -> Box<dyn turbodl_core::instagram::saved_client::HttpGet> {
            self.demo.get()
        }

        fn collections(
            &self,
        ) -> Arc<dyn turbodl_core::instagram::saved_service::CollectionsSource> {
            self.demo.collections()
        }

        fn fetch(&self) -> Arc<dyn turbodl_core::instagram::backup::MediaFetch> {
            self.cdn.clone()
        }

        fn clock(&self) -> Arc<dyn turbodl_core::instagram::pacer::PaceClock> {
            self.demo.clock()
        }

        fn start_session(&self) -> Option<Vec<BrowserCookie>> {
            self.demo.start_session()
        }
    }

    /// The backup's view once it no longer runs.
    async fn backup_ends(core: &AppCore) -> BackupView {
        use turbodl_core::instagram::backup::BackupState;
        for _ in 0..500 {
            if let Some(view) = core
                .instagram
                .backups
                .view()
                .filter(|v| v.state != BackupState::Running)
            {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the backup didn't end: {:?}", core.instagram.backups.view());
    }

    const BOTH: [turbodl_core::instagram::media::InstagramMediaKind; 2] = [
        turbodl_core::instagram::media::InstagramMediaKind::Image,
        turbodl_core::instagram::media::InstagramMediaKind::Video,
    ];

    /// The carry's cycle (the lane's `settled`, the backups, the last run, its page source, the reads, the lane)
    /// can only form once a profile's backup ran: after one, quit and dropped, nothing holds the backups (whose
    /// deps hold the CDN).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_profile_backup_run_leaves_no_cycle_once_quit_and_dropped() {
        use turbodl_core::instagram::backup::BackupState;
        let root = tempfile::tempdir().unwrap();
        let cdn = Arc::new(Cdn::default());
        let platform = CountedDemo::new(cdn.clone(), Agent::default());
        let core = start(root.path(), Arc::new(platform)).await;
        let profiles = &core.instagram.profiles;
        profiles.load("demo.person").await;
        let started = profiles.start_backup("demo.person", &BOTH).await;
        assert!(started.is_ok(), "{started:?}");
        let view = backup_ends(&core).await;
        assert_eq!((view.state, view.done), (BackupState::Finished, 6));
        core.shutdown().await.unwrap();
        drop(core);
        for _ in 0..500 {
            if Arc::strong_count(&cdn) == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("still held {} times", Arc::strong_count(&cdn) - 1);
    }

    /// An agent that can't be had (no browser): every fetch goes out with the Referer alone, asked again each time,
    /// and the backup ends as it would with one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backup_without_an_agent_fetches_with_the_referer_alone() {
        use std::sync::atomic::AtomicUsize;
        use turbodl_core::instagram::backup::BackupState;
        let root = tempfile::tempdir().unwrap();
        let cdn = Arc::new(Cdn::default());
        let asked = Arc::new(AtomicUsize::new(0));
        let agent = Agent::resolved_by(Arc::new({
            let asked = asked.clone();
            move || {
                asked.fetch_add(1, Ordering::SeqCst);
                async { Err(turbodl_core::instagram::driver::NO_BROWSER.to_string()) }.boxed()
            }
        }));
        let core = start(root.path(), Arc::new(CountedDemo::new(cdn.clone(), agent))).await;
        let profiles = &core.instagram.profiles;
        profiles.load("demo.person").await;
        assert!(profiles.start_backup("demo.person", &BOTH).await.is_ok());
        let view = backup_ends(&core).await;
        assert_eq!((view.state, view.done), (BackupState::Finished, 6));
        let seen = lock(&cdn.seen).clone();
        assert_eq!(seen.len(), 6);
        for headers in seen {
            assert_eq!(
                headers,
                Headers::from([(
                    "Referer".to_string(),
                    "https://www.instagram.com/".to_string()
                )])
            );
        }
        assert_eq!(asked.load(Ordering::SeqCst), 6);
        core.shutdown().await.unwrap();
    }

    /// The browser's agent is asked in the run, before its first fetch: a run started before anything asked for it
    /// (after a restart, Saved's collections come from their file with no request) still shows the CDN the
    /// browser's agent, as the TS always did.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backup_started_before_the_agent_was_known_sends_it_to_the_cdn() {
        let root = tempfile::tempdir().unwrap();
        let cdn = Arc::new(Cdn::default());
        let agent = Agent::resolved_by(Arc::new(|| async { Ok("Browser/9".to_string()) }.boxed()));
        let platform = CountedDemo::new(cdn.clone(), agent.clone());
        let core = start(root.path(), Arc::new(platform)).await;
        let profiles = &core.instagram.profiles;
        profiles.load("demo.person").await;
        assert_eq!(agent.known(), "");
        assert!(profiles.start_backup("demo.person", &BOTH).await.is_ok());
        backup_ends(&core).await;
        let seen = lock(&cdn.seen).clone();
        assert_eq!(seen.len(), 6);
        for headers in seen {
            assert_eq!(
                headers.get("User-Agent").map(String::as_str),
                Some("Browser/9")
            );
            assert_eq!(
                headers.get("Referer").map(String::as_str),
                Some("https://www.instagram.com/")
            );
        }
        core.shutdown().await.unwrap();
    }

    /// TS "stops the list first when the app quits: the profile it was at runs again on Continue": a backup from
    /// the screen runs, the list's first profile waits its turn; quitting stops the list before the backup, so the
    /// backup's end lets no profile of the list start, and the profile it was at comes back as waiting.
    #[tokio::test(flavor = "multi_thread")]
    async fn quitting_stops_the_list_first_so_the_profile_it_was_at_runs_again_on_continue() {
        use turbodl_core::instagram::options::ProfileSaveOptions;
        let posts_only = ProfileSaveOptions {
            highlights: false,
            tagged: false,
            ..DEFAULT_SAVE_OPTIONS
        };
        let root = tempfile::tempdir().unwrap();
        let cdn = Arc::new(Cdn {
            holds: true,
            ..Cdn::default()
        });
        let platform = CountedDemo::new(cdn.clone(), Agent::default());
        let pages = platform.pages.clone();
        let core = start(root.path(), Arc::new(platform)).await;
        cdn.probe.set(Arc::downgrade(&core)).unwrap();
        let started = core
            .instagram
            .screen
            .start_profile_backup("demo.person", &posts_only)
            .await;
        assert!(started.is_ok(), "{started:?}");
        let lists = &core.instagram.lists;
        lists
            .begin(
                ListStart {
                    name: "friends.txt".into(),
                    usernames: vec!["demo.plain".into(), "demo.person".into()],
                    options: posts_only,
                    wait: ListWait { min: 0, max: 0 },
                },
                true,
            )
            .unwrap();
        // TS: the backup from the screen runs (its fetch held), the list's first profile waits its turn
        use turbodl_core::instagram::profile_list::ListRowState;
        let waiting_its_turn = || {
            lists.view().is_some_and(|l| {
                l.state == ListState::Running
                    && l.index == 0
                    && l.rows.iter().map(|r| r.state).collect::<Vec<_>>()
                        == [ListRowState::Running, ListRowState::Waiting]
            }) && !lock(&cdn.seen).is_empty()
        };
        let mut tries = 0;
        while !waiting_its_turn() {
            tries += 1;
            assert!(
                tries < 500,
                "the list's first profile never ran: {:?}",
                lists.view()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        core.shutdown().await.unwrap();
        // the list had stopped when the backup was: its stop came first
        assert_eq!(*lock(&cdn.list_at_stop), [Some(ListState::Stopped)]);
        let file = root.path().join("user").join("instagram-profile-list.json");
        let kept: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(kept["state"], "stopped");
        assert_eq!(kept["index"], 0);
        let rows: Vec<_> = kept["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["username"].clone(), r["state"].clone()))
            .collect();
        assert_eq!(
            rows,
            [
                ("demo.plain".into(), "waiting".into()),
                ("demo.person".into(), "waiting".into())
            ]
        );
        // no backup of the list's started while the app quit
        assert!(!lock(&pages.names).contains(&"demo.plain".to_string()));
    }
}
