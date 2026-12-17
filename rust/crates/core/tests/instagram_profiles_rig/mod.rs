//! Instagram's profile pages stood in for, for the profile service's tests (TS `test/fixtures/instagram-fakes.ts`
//! `fakeProfiles` and `fakeSignedOut`, and the controller's wiring of the service): a clock that moves only when it
//! waits, profile, tagged and post pages that answer what they are told, a CDN that writes a byte, and the real
//! pacer, read slot, backup slot, ledgers and Profiles list in a temp folder.

#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::thread::ThreadId;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::Headers;
use turbodl_core::instagram::backup::{BackupState, BackupView, MediaFetch, SourceError};
use turbodl_core::instagram::backups::{Backups, BackupsDeps};
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::lane::{InstagramLane, LaneDeps};
use turbodl_core::instagram::ledger::LedgerStore;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind, PostDetails};
use turbodl_core::instagram::pacer::{InstagramPacer, PaceClock};
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_index::ProfileIndex;
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::profile_service::{ProfileService, ProfileServiceDeps};
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedPage, SavedPost};
use turbodl_core::instagram::saved_service::SharedSession;
use turbodl_core::instagram::session::{Crypt, InstagramSession};
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::model::BrowserCookie;

pub const CDN: &str = "https://cdn.test/ig";
pub const SLOW_DOWN: &str = "Instagram asked TurboDL to slow down. Try again in a few minutes.";
pub const MINUTES_2: u64 = 2 * 60_000;

// --- the clock ---

type WaitHook = Arc<dyn Fn(u64) + Send + Sync>;

/// A clock that moves only when it waits (TS `wait: now += ms`); `on_wait` hears each wait first.
#[derive(Default)]
pub struct Clock {
    now: Mutex<u64>,
    pub waits: Mutex<Vec<u64>>,
    on_wait: Mutex<Option<WaitHook>>,
}

impl Clock {
    pub fn advance(&self, ms: u64) {
        *self.now.lock().unwrap() += ms;
    }

    pub fn on_wait(&self, hook: impl Fn(u64) + Send + Sync + 'static) {
        *self.on_wait.lock().unwrap() = Some(Arc::new(hook));
    }
}

#[async_trait]
impl PaceClock for Clock {
    fn now(&self) -> u64 {
        *self.now.lock().unwrap()
    }

    async fn wait(&self, ms: u64, _cancel: Option<&CancellationToken>) {
        let hook = self.on_wait.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(ms);
        }
        self.waits.lock().unwrap().push(ms);
        self.advance(ms);
    }
}

// --- the site ---

/// One profile of `Site::Profiles` (TS `fakeProfiles`): its pages of posts, its highlights (one unless given), its
/// tagged page's pages (one empty page unless given; an error kind is what loading it fails with).
#[derive(Clone)]
pub struct ProfileSpec {
    pub profile: InstagramProfile,
    pub pages: Vec<Vec<SavedPost>>,
    pub highlights: Option<Vec<Highlight>>,
    pub tagged: Result<Vec<Vec<SavedPost>>, SavedErrorKind>,
}

impl ProfileSpec {
    pub fn new(profile: InstagramProfile, pages: Vec<Vec<SavedPost>>) -> Self {
        Self {
            profile,
            pages,
            highlights: None,
            tagged: Ok(vec![vec![]]),
        }
    }
}

/// Profiles seen signed in (each its own), or one public profile seen signed out (TS `fakeSignedOut`): covers only
/// (`listing`, page by page), its tray page by page.
#[derive(Clone)]
pub enum Site {
    Profiles(HashMap<String, ProfileSpec>),
    SignedOut {
        profile: InstagramProfile,
        listing: Vec<Vec<SavedPost>>,
        tray: Vec<Vec<Highlight>>,
    },
}

/// What happened, in order.
#[derive(Default)]
pub struct Log {
    /// profile pages opened: username, the names of the cookies it was opened with, the clock's time
    pub opened: Vec<(String, Vec<String>, u64)>,
    pub closed: Vec<String>,
    /// the threads pages were closed on
    pub close_threads: Vec<ThreadId>,
    /// each page of posts asked for: whose (`<username>/tagged` for a tagged page), the cursor, the clock's time
    pub asked: Vec<(String, Option<String>, u64)>,
    /// each post or highlight page read, by code or id, with the clock's time
    pub read: Vec<(String, u64)>,
    /// the clock's time at each further page of a tray
    pub tray_asked: Vec<u64>,
    pub tagged_opened: Vec<String>,
    /// the clock's time at each tagged page opened
    pub tagged_opened_at: Vec<u64>,
    pub tagged_closed: Vec<String>,
}

type FindHook = Arc<dyn Fn(&InstagramLink, FindOutcome) -> FindOutcome + Send + Sync>;
type PageHook = Arc<dyn Fn(Option<&str>) + Send + Sync>;

/// Changes to how the pages answer, as the TS tests wrap the fakes' deps.
#[derive(Default)]
pub struct Tweaks {
    /// every profile page's load fails with this
    pub profile_fails: Option<SavedErrorKind>,
    /// every profile page's load fails with this plain error (no browser, say)
    pub profile_error: Option<String>,
    /// every next page (a cursor) fails with this, asked of nobody
    pub next_pages_fail: Option<SavedErrorKind>,
    /// the pages answer these by cursor (`""` for the first) after asking the site's own page, giving up after
    /// 10 pages (TS `cursored`)
    pub cursored: Option<HashMap<String, SavedPage>>,
    /// runs as a cursored page is fetched, before it answers
    pub answering: Option<PageHook>,
    /// what a look at a link's page found, from what the site's page showed
    pub find: Option<FindHook>,
    /// every profile page's load waits for this to open
    pub profile_gate: Option<watch::Receiver<bool>>,
    /// every page's close (profile and tagged) blocks its thread until this opens, as a browser's teardown may
    pub close_gate: Option<CloseGate>,
    /// what loading a profile's page fails with, by its username and the number of the page opened (from 1)
    pub profile_fails_on: Option<OpenHook<Option<SavedErrorKind>>>,
    /// what loading a profile's page waits for, by its username and the number of the page opened (from 1)
    pub profile_gate_on: Option<OpenHook<Option<watch::Receiver<bool>>>>,
    /// runs as a tagged page loads, by the number of the tagged page opened (from 1)
    pub tagged_load: Option<Arc<dyn Fn(usize) -> BoxFuture<'static, ()> + Send + Sync>>,
    /// Post pages never answer until their read is called off (a list still reading; TS `hanging`): each is
    /// logged as read, then holds.
    pub posts_hang: bool,
}

/// What a page answers, by its username and the number of the page opened (from 1).
pub type OpenHook<T> = Arc<dyn Fn(&str, usize) -> T + Send + Sync>;

/// Holds page closes until opened.
#[derive(Clone, Default)]
pub struct CloseGate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl CloseGate {
    pub fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    fn pass(&self) {
        let mut open = self.0.0.lock().unwrap();
        while !*open {
            open = self.0.1.wait(open).unwrap();
        }
    }
}

impl Shared {
    /// Blocks while the close gate is shut.
    fn closing(&self) {
        let gate = self.tweaks().close_gate.clone();
        if let Some(gate) = gate {
            gate.pass();
        }
    }
}

pub struct Shared {
    pub clock: Arc<Clock>,
    pub site: Site,
    /// what each post's or highlight's page shows, by code or id; nothing when not there
    pub shown: Mutex<HashMap<String, FindOutcome>>,
    pub log: Mutex<Log>,
    pub tweaks: Mutex<Tweaks>,
    /// post and highlight pages being read now, and the most read at once
    reading: AtomicUsize,
    pub most: AtomicUsize,
}

impl Shared {
    pub fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap()
    }

    pub fn tweaks(&self) -> MutexGuard<'_, Tweaks> {
        self.tweaks.lock().unwrap()
    }

    fn now(&self) -> u64 {
        self.clock.now()
    }
}

/// The pages (TS `InstagramDeps.openProfile`, `openTagged`, `find`).
#[derive(Clone)]
pub struct Fake(pub Arc<Shared>);

impl Fake {
    pub fn new(clock: Arc<Clock>, site: Site) -> Self {
        Self(Arc::new(Shared {
            clock,
            site,
            shown: Mutex::default(),
            log: Mutex::default(),
            tweaks: Mutex::default(),
            reading: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
        }))
    }

    pub fn show(&self, key: &str, outcome: FindOutcome) {
        self.0
            .shown
            .lock()
            .unwrap()
            .insert(key.to_string(), outcome);
    }

    pub fn tweaks(&self) -> MutexGuard<'_, Tweaks> {
        self.0.tweaks()
    }

    pub fn log(&self) -> MutexGuard<'_, Log> {
        self.0.log()
    }

    pub fn opened(&self) -> Vec<String> {
        self.log().opened.iter().map(|o| o.0.clone()).collect()
    }

    pub fn opened_with(&self) -> Vec<(String, Vec<String>)> {
        self.log()
            .opened
            .iter()
            .map(|o| (o.0.clone(), o.1.clone()))
            .collect()
    }

    pub fn opened_at(&self) -> Vec<u64> {
        self.log().opened.iter().map(|o| o.2).collect()
    }

    pub fn closed(&self) -> Vec<String> {
        self.log().closed.clone()
    }

    pub fn read(&self) -> Vec<String> {
        self.log().read.iter().map(|r| r.0.clone()).collect()
    }

    pub fn read_at(&self) -> Vec<u64> {
        self.log().read.iter().map(|r| r.1).collect()
    }

    pub fn asked_cursors(&self) -> Vec<Option<String>> {
        self.log().asked.iter().map(|a| a.1.clone()).collect()
    }

    /// The clock's times of the pages asked with a cursor.
    pub fn next_pages_at(&self) -> Vec<u64> {
        self.log()
            .asked
            .iter()
            .filter(|a| a.1.is_some())
            .map(|a| a.2)
            .collect()
    }

    pub fn tray_asked(&self) -> Vec<u64> {
        self.log().tray_asked.clone()
    }
}

#[async_trait]
impl ProfilePages for Fake {
    fn open(&self, username: &str, cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        let shared = &self.0;
        shared.log().opened.push((
            username.to_string(),
            cookies.iter().map(|c| c.name.clone()).collect(),
            shared.now(),
        ));
        let number = shared.log().opened.len();
        Arc::new(FakeSource {
            shared: shared.clone(),
            number,
            username: username.to_string(),
            shown: Mutex::new(0),
            closed: AtomicBool::new(false),
        })
    }

    fn open_tagged(&self, username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource> {
        {
            let mut log = self.0.log();
            log.tagged_opened.push(username.to_string());
            log.tagged_opened_at.push(self.0.now());
        }
        let number = self.0.log().tagged_opened.len();
        Arc::new(FakeTagged {
            shared: self.0.clone(),
            number,
            username: username.to_string(),
        })
    }

    async fn find(
        &self,
        link: &InstagramLink,
        _cookies: Vec<BrowserCookie>,
        cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        let shared = &self.0;
        let key = match link {
            InstagramLink::Post { code } => code.clone(),
            InstagramLink::Highlight { id } => id.clone(),
            _ => "other".to_string(),
        };
        shared.log().read.push((key.clone(), shared.now()));
        if matches!(link, InstagramLink::Post { .. }) && shared.tweaks().posts_hang {
            match cancel {
                Some(cancel) => cancel.cancelled().await,
                None => std::future::pending().await,
            }
            return FindOutcome::Failed("Cancelled.".into());
        }
        let reading = shared.reading.fetch_add(1, Ordering::SeqCst) + 1;
        shared.most.fetch_max(reading, Ordering::SeqCst);
        // another read could start now, were the reads not one at a time
        tokio::task::yield_now().await;
        shared.reading.fetch_sub(1, Ordering::SeqCst);
        let found = shared
            .shown
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .unwrap_or(FindOutcome::Nothing);
        let hook = shared.tweaks().find.clone();
        match hook {
            Some(hook) => hook(link, found),
            None => found,
        }
    }
}

struct FakeSource {
    shared: Arc<Shared>,
    /// the number of the page opened, from 1
    number: usize,
    username: String,
    /// the tray's pages shown so far, past the first
    shown: Mutex<usize>,
    /// a page read once it was closed fails loudly
    closed: AtomicBool,
}

/// What a closed page answers.
pub const CLOSED_PAGE: &str = "This page was closed.";

impl FakeSource {
    fn spec(&self) -> Option<ProfileSpec> {
        match &self.shared.site {
            Site::Profiles(profiles) => profiles.get(&self.username).cloned(),
            Site::SignedOut { .. } => None,
        }
    }

    /// The site's own page at `cursor`.
    fn own_page(&self, cursor: Option<&str>) -> SavedPage {
        let shared = &self.shared;
        shared.log().asked.push((
            self.username.clone(),
            cursor.map(str::to_string),
            shared.now(),
        ));
        // as the TS `Number(cursor)`: a cursor that is no number is no page
        let Some(k) = cursor.map_or(Some(0), |c| c.parse::<usize>().ok()) else {
            return SavedPage {
                posts: vec![],
                next: None,
            };
        };
        let pages = match &shared.site {
            Site::Profiles(_) => self.spec().map(|s| s.pages).unwrap_or_default(),
            Site::SignedOut { listing, .. } => listing.clone(),
        };
        SavedPage {
            posts: pages.get(k).cloned().unwrap_or_default(),
            next: (k + 1 < pages.len()).then(|| (k + 1).to_string()),
        }
    }
}

#[async_trait]
impl ProfileSource for FakeSource {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        let gate = self.shared.tweaks().profile_gate.clone();
        if let Some(mut gate) = gate {
            let _ = gate.wait_for(|open| *open).await;
        }
        let failure = self.shared.tweaks().profile_error.clone();
        if let Some(message) = failure {
            return Err(message.into());
        }
        if let Some(kind) = self.shared.tweaks().profile_fails {
            return Err(Box::new(SavedError::new(kind)));
        }
        let (gate_on, fails_on) = {
            let tweaks = self.shared.tweaks();
            (
                tweaks.profile_gate_on.clone(),
                tweaks.profile_fails_on.clone(),
            )
        };
        if let Some(mut gate) = gate_on.and_then(|hook| hook(&self.username, self.number)) {
            let _ = gate.wait_for(|open| *open).await;
        }
        if let Some(kind) = fails_on.and_then(|hook| hook(&self.username, self.number)) {
            return Err(Box::new(SavedError::new(kind)));
        }
        match &self.shared.site {
            Site::Profiles(_) => self
                .spec()
                .map(|s| s.profile)
                .ok_or_else(|| Box::new(SavedError::new(SavedErrorKind::BadAnswer)) as SourceError),
            Site::SignedOut { profile, .. } => Ok(profile.clone()),
        }
    }

    fn highlights(&self) -> Vec<Highlight> {
        match &self.shared.site {
            Site::Profiles(_) => self
                .spec()
                .and_then(|s| s.highlights)
                .unwrap_or_else(|| vec![highlight("17900000000000002", "Summer")]),
            Site::SignedOut { tray, .. } => {
                let shown = *self.shown.lock().unwrap();
                tray.iter().take(shown + 1).flatten().cloned().collect()
            }
        }
    }

    fn limited(&self) -> bool {
        matches!(self.shared.site, Site::SignedOut { .. })
    }

    fn tray_cursor(&self) -> Option<String> {
        match &self.shared.site {
            Site::Profiles(_) => None,
            Site::SignedOut { tray, .. } => {
                let shown = *self.shown.lock().unwrap();
                (shown + 1 < tray.len()).then(|| (shown + 1).to_string())
            }
        }
    }

    async fn page(
        &self,
        cursor: Option<&str>,
        _cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(CLOSED_PAGE.into());
        }
        let (fails, cursored, answering) = {
            let tweaks = self.shared.tweaks();
            (
                tweaks.next_pages_fail,
                tweaks.cursored.clone(),
                tweaks.answering.clone(),
            )
        };
        if let (Some(kind), Some(_)) = (fails, cursor) {
            return Err(Box::new(SavedError::new(kind)));
        }
        let page = self.own_page(cursor);
        let Some(cursored) = cursored else {
            return Ok(page);
        };
        if self.shared.log().asked.len() > 10 {
            return Err("Asked too many pages.".into());
        }
        if let Some(answering) = answering {
            answering(cursor);
        }
        Ok(cursored
            .get(cursor.unwrap_or(""))
            .cloned()
            .unwrap_or(SavedPage {
                posts: vec![],
                next: None,
            }))
    }

    async fn more_highlights(
        &self,
        _cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(CLOSED_PAGE.into());
        }
        let Site::SignedOut { tray, .. } = &self.shared.site else {
            return Ok(None);
        };
        let mut shown = self.shown.lock().unwrap();
        if *shown + 1 >= tray.len() {
            return Ok(None);
        }
        self.shared.log().tray_asked.push(self.shared.now());
        *shown += 1;
        Ok(Some(tray[*shown].clone()))
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        {
            let mut log = self.shared.log();
            log.closed.push(self.username.clone());
            log.close_threads.push(std::thread::current().id());
        }
        self.shared.closing();
    }
}

struct FakeTagged {
    shared: Arc<Shared>,
    /// the number of the tagged page opened, from 1
    number: usize,
    username: String,
}

impl FakeTagged {
    fn tagged(&self) -> Result<Vec<Vec<SavedPost>>, SavedErrorKind> {
        match &self.shared.site {
            Site::Profiles(profiles) => profiles
                .get(&self.username)
                .map_or(Ok(vec![vec![]]), |s| s.tagged.clone()),
            // signed out, Instagram's tagged page is its sign-in page
            Site::SignedOut { .. } => Err(SavedErrorKind::SignedOut),
        }
    }
}

#[async_trait]
impl TaggedSource for FakeTagged {
    async fn load(&self) -> Result<(), SourceError> {
        let hook = self.shared.tweaks().tagged_load.clone();
        if let Some(hook) = hook {
            hook(self.number).await;
        }
        self.tagged()
            .map(|_| ())
            .map_err(|kind| Box::new(SavedError::new(kind)) as SourceError)
    }

    async fn page(
        &self,
        cursor: Option<&str>,
        _cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SavedError> {
        let tagged = self.tagged().map_err(SavedError::new)?;
        let shared = &self.shared;
        shared.log().asked.push((
            format!("{}/tagged", self.username),
            cursor.map(str::to_string),
            shared.now(),
        ));
        let k = cursor.map_or(0, |c| c.parse::<usize>().unwrap());
        Ok(SavedPage {
            posts: tagged.get(k).cloned().unwrap_or_default(),
            next: (k + 1 < tagged.len()).then(|| (k + 1).to_string()),
        })
    }

    fn close(&self) {
        self.shared.log().tagged_closed.push(self.username.clone());
        self.shared.closing();
    }
}

// --- the CDN ---

/// Writes one byte a file; with a gate, holds every fetch until the gate opens (or its backup stops).
#[derive(Default)]
pub struct FakeCdn {
    pub fetched: Mutex<Vec<String>>,
    gate: Mutex<Option<watch::Receiver<bool>>>,
    /// a held fetch ends only when the gate opens, its backup stopped or not (an item still being written)
    stubborn: AtomicBool,
    /// a fetch of an address ending so fails: the file is gone
    pub fails_ending: Mutex<Option<String>>,
}

impl FakeCdn {
    /// Holds every fetch from now on; the sender opens the gate.
    pub fn hold(&self) -> watch::Sender<bool> {
        let (open, gate) = watch::channel(false);
        *self.gate.lock().unwrap() = Some(gate);
        open
    }

    /// As `hold`, and a stopped backup's fetch still waits for the gate: the backup doesn't settle until then.
    pub fn hold_stubbornly(&self) -> watch::Sender<bool> {
        self.stubborn.store(true, Ordering::SeqCst);
        self.hold()
    }

    pub fn fetched(&self) -> Vec<String> {
        self.fetched.lock().unwrap().clone()
    }
}

#[async_trait]
impl MediaFetch for FakeCdn {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        _headers: &Headers,
        _progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        self.fetched.lock().unwrap().push(url.to_string());
        let fails = self.fails_ending.lock().unwrap().clone();
        if fails.is_some_and(|end| url.ends_with(&end)) {
            return Err("The file is gone.".into());
        }
        let gate = self.gate.lock().unwrap().clone();
        if let Some(mut gate) = gate {
            if self.stubborn.load(Ordering::SeqCst) {
                let _ = gate.wait_for(|open| *open).await;
                return Err("Cancelled.".into());
            }
            tokio::select! {
                _ = gate.wait_for(|open| *open) => {}
                () = cancel.cancelled() => return Err("Cancelled.".into()),
            }
        }
        fs::write(file, "x").unwrap();
        Ok(())
    }
}

// --- the session ---

/// No system store: the session is kept in memory only.
struct NoStore;

impl Crypt for NoStore {
    fn available(&self) -> bool {
        false
    }
    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        Ok(sealed.to_vec())
    }
}

pub fn cookie(name: &str, value: &str) -> BrowserCookie {
    BrowserCookie {
        domain: ".instagram.com".into(),
        host_only: false,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: name.into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }
}

/// The cookies a sign-in to Instagram leaves.
pub fn session_jar() -> Vec<BrowserCookie> {
    vec![cookie("sessionid", "s"), cookie("csrftoken", "c")]
}

// --- data ---

pub fn highlight(id: &str, title: &str) -> Highlight {
    Highlight {
        id: id.into(),
        title: title.into(),
        cover: None,
    }
}

pub fn image(url: &str, media_id: &str) -> InstagramItem {
    InstagramItem {
        kind: InstagramMediaKind::Image,
        url: url.into(),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: Some(media_id.into()),
        shared: None,
        owner: None,
    }
}

/// A CDN picture named `id`, its media id `id`.
pub fn story(id: &str) -> InstagramItem {
    image(&format!("{CDN}/{id}.jpg"), id)
}

/// A post known only by its cover, as a profile's page shows it signed out (TS `signedOutCover`).
pub fn signed_out_cover(id: &str, code: &str) -> SavedPost {
    SavedPost {
        id: id.into(),
        code: Some(code.into()),
        cover: Some(format!("https://cdn.example/{id}.jpg")),
        items: vec![],
        pinned: None,
        unread: Some(true),
        media_type: Some(8),
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

/// A post with these items, as a signed-in feed lists it.
pub fn post(id: &str, items: Vec<InstagramItem>) -> SavedPost {
    SavedPost {
        id: id.into(),
        code: None,
        cover: Some(format!("{CDN}/{id}.jpg")),
        items,
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

/// A post of one CDN picture, its media id its own id.
pub fn photo_post(id: &str) -> SavedPost {
    post(id, vec![story(id)])
}

/// A page's items, found.
pub fn items(items: Vec<InstagramItem>) -> FindOutcome {
    FindOutcome::Items {
        items,
        details: None,
    }
}

/// A page's items with what it says of its post.
pub fn detailed(items: Vec<InstagramItem>, details: PostDetails) -> FindOutcome {
    FindOutcome::Items {
        items,
        details: Some(details),
    }
}

/// sample.user as signed-out visitors see it: public, not followed (TS `PUBLIC_PROFILE`).
pub fn public_profile() -> InstagramProfile {
    InstagramProfile {
        id: "5100000000000000001".into(),
        username: "sample.user".into(),
        full_name: "Sample User".into(),
        is_private: false,
        following: false,
        picture: None,
        post_count: None,
    }
}

/// sample.user seen signed out: one page of p1/C1 and p2/C2, one highlight (TS `fakeSignedOut` defaults).
pub fn signed_out_site() -> Site {
    Site::SignedOut {
        profile: public_profile(),
        listing: vec![vec![
            signed_out_cover("p1", "C1"),
            signed_out_cover("p2", "C2"),
        ]],
        tray: vec![vec![highlight("17900000000000002", "Summer")]],
    }
}

pub fn profiles(specs: Vec<ProfileSpec>) -> Site {
    Site::Profiles(
        specs
            .into_iter()
            .map(|s| (s.profile.username.clone(), s))
            .collect(),
    )
}

// --- the rig ---

/// Someone else hearing the backups' views (the app's screens).
pub type BackupHook = Arc<Mutex<Option<Arc<dyn Fn(&BackupView) + Send + Sync>>>>;

pub struct Rig {
    pub service: ProfileService,
    pub fake: Fake,
    pub clock: Arc<Clock>,
    pub pacer: Arc<InstagramPacer>,
    pub lane: InstagramLane,
    pub backups: Backups,
    pub session: SharedSession,
    pub cdn: Arc<FakeCdn>,
    pub views: Arc<Mutex<Vec<BackupView>>>,
    /// hears every view the backups report, after `views`
    pub on_backup: BackupHook,
    pub by_account: Arc<AtomicBool>,
    pub user_data: PathBuf,
    pub downloads: PathBuf,
    _root: tempfile::TempDir,
}

/// The service over `site`, signed out, its files in a temp folder.
pub fn rig(site: Site) -> Rig {
    let root = tempfile::tempdir().unwrap();
    let user_data = root.path().join("user");
    let downloads = root.path().join("dl");
    fs::create_dir_all(&user_data).unwrap();
    let clock = Arc::new(Clock::default());
    let pacer = Arc::new(InstagramPacer::new(clock.clone()));
    let views: Arc<Mutex<Vec<BackupView>>> = Arc::default();
    let on_backup: BackupHook = Arc::default();
    let cdn = Arc::new(FakeCdn::default());
    let ledgers = LedgerStore::new(user_data.join("instagram-backups"));
    let held = {
        let pacer = pacer.clone();
        Arc::new(move || pacer.held())
    };
    let backups = Backups::new(BackupsDeps {
        ledgers: Arc::new(ledgers.clone()),
        fetch: cdn.clone(),
        clock: clock.clone(),
        headers: Arc::new(Headers::new),
        held: held.clone(),
        on_backup: Arc::new({
            let (views, on_backup) = (views.clone(), on_backup.clone());
            move |view: &BackupView| {
                views.lock().unwrap().push(view.clone());
                let hook = on_backup.lock().unwrap().clone();
                if let Some(hook) = hook {
                    hook(view);
                }
            }
        }),
    });
    let lane = InstagramLane::new(LaneDeps {
        clock: clock.clone(),
        random: Arc::new(|| 0.5),
        held,
        settled: Arc::new({
            let backups = backups.clone();
            move || backups.settled().boxed()
        }),
    });
    let session: SharedSession = Arc::new(RwLock::new(InstagramSession::new(
        user_data.join("instagram-session.bin"),
        Arc::new(NoStore),
    )));
    let fake = Fake::new(clock.clone(), site);
    let by_account = Arc::new(AtomicBool::new(true));
    let service = ProfileService::new(ProfileServiceDeps {
        session: session.clone(),
        pages: Arc::new(fake.clone()),
        by_account: Arc::new({
            let by_account = by_account.clone();
            move || by_account.load(Ordering::SeqCst)
        }),
        pacer: pacer.clone(),
        backups: backups.clone(),
        index: ProfileIndex::new(user_data.join("instagram-profiles.json"), ledgers),
        base_dir: Arc::new({
            let downloads = downloads.clone();
            move || downloads.clone()
        }),
        now: Arc::new({
            let clock = clock.clone();
            move || clock.now() as i64
        }),
        lane: lane.clone(),
    });
    Rig {
        service,
        fake,
        clock,
        pacer,
        lane,
        backups,
        session,
        cdn,
        views,
        on_backup,
        by_account,
        user_data,
        downloads,
        _root: root,
    }
}

impl Rig {
    /// Holds every page close from now on (each blocks its thread); the gate lets them end.
    pub fn hold_closes(&self) -> CloseGate {
        let gate = CloseGate::default();
        self.fake.tweaks().close_gate = Some(gate.clone());
        gate
    }

    pub fn sign_in(&self) {
        self.sign_in_with(&session_jar());
    }

    pub fn sign_in_with(&self, jar: &[BrowserCookie]) {
        assert!(self.session.write().unwrap().take(jar).unwrap());
    }

    /// The pages closed so far, once every close under way is done.
    pub async fn closed(&self) -> Vec<String> {
        self.service.pages_closed().await;
        self.fake.closed()
    }

    /// The backup's last view once it no longer runs (and the pages it let go of are closed).
    pub async fn backup_ends(&self) -> BackupView {
        for _ in 0..400 {
            if let Some(view) = self.backups.view()
                && view.state != BackupState::Running
            {
                // its end is seen by the service too
                tokio::time::sleep(Duration::from_millis(5)).await;
                self.service.pages_closed().await;
                return view;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the backup didn't end: {:?}", self.backups.view());
    }

    /// Lets the service's own tasks (a backup's end seen) run.
    pub async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.service.pages_closed().await;
    }

    pub fn dl(&self, parts: &[&str]) -> PathBuf {
        parts
            .iter()
            .fold(self.downloads.clone(), |p, part| p.join(part))
    }

    /// The files in a downloads folder, sorted.
    pub fn files(&self, parts: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dl(parts))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    pub fn ledger_exists(&self, id: &str) -> bool {
        self.user_data
            .join("instagram-backups")
            .join(format!("{id}.json"))
            .exists()
    }
}
