//! The backup engine (TS `backup.test.ts`, and the backup slot's cases of `controller.test.ts`): fake listings, a
//! fake CDN and a recording clock, over real ledger files in a temp folder. Several runs of one test share the
//! folder, so a later run sees what an earlier one saved.

use std::collections::VecDeque;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use turbodl_core::disk::free_space;
use turbodl_core::engine::http::Headers;
use turbodl_core::instagram::backup::{
    BackupDeps, BackupKind, BackupRun, BackupState, BackupTarget, BackupView, Ledgers, MediaFetch,
    PageSource, PostReader,
};
use turbodl_core::instagram::backups::{
    Again, BACKUP_RUNNING, BackupPlan, BackupWatcher, Backups, BackupsDeps, StartReason,
    StartResult,
};
use turbodl_core::instagram::ledger::{BackupLedger, LedgerStore, PerKind};
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::pacer::{PaceClock, SLOW_DOWN, SystemClock};
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedPage, SavedPost};

type BoxError = Box<dyn Error + Send + Sync>;

const IMAGE: InstagramMediaKind = InstagramMediaKind::Image;
const VIDEO: InstagramMediaKind = InstagramMediaKind::Video;

fn item(id: &str, kind: InstagramMediaKind) -> InstagramItem {
    let ext = if kind == VIDEO { "mp4" } else { "jpg" };
    InstagramItem {
        kind,
        url: format!("https://cdn.example/{id}.{ext}"),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: Some(id.to_string()),
        shared: None,
        owner: None,
    }
}

fn photo(id: &str) -> InstagramItem {
    item(id, IMAGE)
}

fn video(id: &str) -> InstagramItem {
    item(id, VIDEO)
}

fn post(id: &str, items: Vec<InstagramItem>) -> SavedPost {
    SavedPost {
        id: id.to_string(),
        code: None,
        cover: Some(format!("https://cdn.example/{id}-cover.jpg")),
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

/// A post as a profile seen signed out lists it: its cover only.
fn cover(id: &str) -> SavedPost {
    SavedPost {
        code: Some(format!("C{id}")),
        unread: Some(true),
        ..post(id, vec![])
    }
}

/// A photo and a video, by the post's id: `Ai.jpg` and `Av.mp4` for post A.
fn both(id: &str) -> SavedPost {
    post(id, vec![photo(&format!("{id}i")), video(&format!("{id}v"))])
}

fn photo_of(id: &str) -> String {
    format!("https://cdn.example/{id}i.jpg")
}

fn video_of(id: &str) -> String {
    format!("https://cdn.example/{id}v.mp4")
}

fn url(name: &str) -> String {
    format!("https://cdn.example/{name}")
}

fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| (*s).to_string()).collect()
}

/// A ledger's done marks, the same for photos and videos.
fn done(ids: &[&str]) -> PerKind<Vec<String>> {
    PerKind {
        image: strings(ids),
        video: strings(ids),
    }
}

fn done_by_kind(image: &[&str], video: &[&str]) -> PerKind<Vec<String>> {
    PerKind {
        image: strings(image),
        video: strings(video),
    }
}

/// A ledger's end reached (or not), the same for photos and videos.
fn end(reached: bool) -> PerKind<bool> {
    PerKind {
        image: reached,
        video: reached,
    }
}

/// Posts 1 (a photo 11 and a video 12) and 2 on the first page, post 3 on the second.
fn pages() -> Vec<Vec<SavedPost>> {
    vec![
        vec![
            post("1", vec![photo("11"), video("12")]),
            post("2", vec![photo("2")]),
        ],
        vec![post("3", vec![photo("3")])],
    ]
}

/// Posts 1 and 2 on the first page, 3 on the second, known by their covers.
fn covers() -> Vec<Vec<SavedPost>> {
    vec![vec![cover("1"), cover("2")], vec![cover("3")]]
}

fn listing(n: usize) -> Vec<Vec<SavedPost>> {
    vec![
        (1..=n)
            .map(|k| post(&k.to_string(), vec![photo(&k.to_string())]))
            .collect(),
    ]
}

fn names(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

// ---- fakes ----

/// The listing: one page per cursor ("1", "2", …), or the push-back given for a page.
struct FakePages {
    pages: Vec<Vec<SavedPost>>,
    push_back: Option<(usize, SavedErrorKind)>,
    /// The page (by number) that fails with an error that is no push-back.
    broken: Option<usize>,
    /// The page the last one names as its next.
    loops_to: Option<usize>,
    /// The page (by number) whose read panics.
    panics: Option<usize>,
    asked: Arc<Mutex<Vec<Option<String>>>>,
    /// When each page was asked for.
    asked_at: Arc<Mutex<Vec<Instant>>>,
    log: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl PageSource for FakePages {
    async fn page(
        &self,
        cursor: Option<String>,
        _cancel: &CancellationToken,
    ) -> Result<SavedPage, BoxError> {
        self.asked.lock().unwrap().push(cursor.clone());
        self.asked_at.lock().unwrap().push(Instant::now());
        self.log
            .lock()
            .unwrap()
            .push(format!("page {}", cursor.as_deref().unwrap_or("-")));
        let k: usize = cursor.map_or(0, |c| c.parse().unwrap());
        if let Some((page, kind)) = self.push_back
            && page == k
        {
            return Err(Box::new(SavedError::new(kind)));
        }
        if self.broken == Some(k) {
            return Err("A page that couldn't be read.".into());
        }
        if self.panics == Some(k) {
            panic!("A page source's own trouble.");
        }
        Ok(SavedPage {
            posts: self.pages[k].clone(),
            next: if k + 1 < self.pages.len() {
                Some((k + 1).to_string())
            } else {
                assert!(self.asked.lock().unwrap().len() < 20, "it reads on forever");
                self.loops_to.map(|page| page.to_string())
            },
        })
    }
}

/// The CDN: writes "x"; `failing` addresses fail, `hang`'s first fetch never ends until called off (then takes
/// `cleanup` ms).
struct FakeFetch {
    fetched: Arc<Mutex<Vec<String>>>,
    failing: Vec<String>,
    hang: Option<String>,
    hung: AtomicBool,
    cleanup: u64,
    cleaned: Arc<Mutex<Vec<String>>>,
    hanging: Arc<Notify>,
    log: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl MediaFetch for FakeFetch {
    async fn fetch(
        &self,
        url: &str,
        file: &Path,
        _headers: &Headers,
        progress: &(dyn Fn(f64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), BoxError> {
        self.fetched.lock().unwrap().push(url.to_string());
        if self.hang.as_deref() == Some(url) && !self.hung.swap(true, Ordering::SeqCst) {
            self.hanging.notify_one();
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(self.cleanup)).await;
            self.cleaned.lock().unwrap().push(url.to_string());
            self.log.lock().unwrap().push(format!("cleaned {url}"));
            return Err("Cancelled.".into());
        }
        if self.failing.iter().any(|f| f == url) {
            return Err("boom".into());
        }
        progress(0.5);
        fs::write(file, "x").unwrap();
        Ok(())
    }
}

/// The run's time: every wait recorded and over at once; each look at the clock finds it 100 ms later.
#[derive(Default)]
struct RecordingClock {
    waits: Mutex<Vec<u64>>,
    ticks: AtomicU64,
}

#[async_trait]
impl PaceClock for RecordingClock {
    fn now(&self) -> u64 {
        self.ticks.fetch_add(100, Ordering::SeqCst) + 100
    }

    async fn wait(&self, ms: u64, _cancel: Option<&CancellationToken>) {
        self.waits.lock().unwrap().push(ms);
    }
}

/// The ledger files, counting the writes.
struct CountingLedgers {
    store: LedgerStore,
    saves: AtomicUsize,
}

impl Ledgers for CountingLedgers {
    fn load(&self, id: &str) -> BackupLedger {
        self.store.load(id)
    }

    fn save(&self, id: &str, ledger: &BackupLedger) -> io::Result<()> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        self.store.save(id, ledger)
    }
}

type ReadFn = Arc<dyn Fn(SavedPost) -> Result<SavedPost, BoxError> + Send + Sync>;

struct FakeReader {
    read: ReadFn,
    reads: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl PostReader for FakeReader {
    async fn read(
        &self,
        post: SavedPost,
        _cancel: &CancellationToken,
    ) -> Result<SavedPost, BoxError> {
        self.reads.lock().unwrap().push(post.id.clone());
        (self.read)(post)
    }
}

/// Reads a post from its own page as `own_page` shows it: `sign_in_only` ones are shown only to signed-in visitors,
/// `wall` ones land on the login wall.
fn reader(sign_in_only: &[&str], wall: &[&str]) -> ReadFn {
    let sign_in_only = strings(sign_in_only);
    let wall = strings(wall);
    Arc::new(move |p: SavedPost| {
        if wall.contains(&p.id) {
            return Err(Box::new(SavedError::new(SavedErrorKind::RateLimited)) as BoxError);
        }
        if sign_in_only.contains(&p.id) {
            return Ok(SavedPost {
                sign_in_only: Some(true),
                ..p
            });
        }
        let items = own_page(&p.id);
        Ok(if items.is_empty() {
            SavedPost { items: vec![], ..p }
        } else {
            SavedPost {
                items,
                unread: Some(false),
                ..p
            }
        })
    })
}

/// What each post's own page shows.
fn own_page(id: &str) -> Vec<InstagramItem> {
    match id {
        "1" => vec![photo("11"), video("12")],
        "2" => vec![photo("2")],
        "3" => vec![photo("3")],
        "4" => vec![photo("4")],
        _ => vec![],
    }
}

/// Reads every post as the given items show it.
fn read_with(f: impl Fn(&str) -> Vec<InstagramItem> + Send + Sync + 'static) -> ReadFn {
    Arc::new(move |p: SavedPost| {
        let items = f(&p.id);
        Ok(SavedPost {
            items,
            unread: Some(false),
            ..p
        })
    })
}

// ---- setup ----

struct Setup {
    pages: Vec<Vec<SavedPost>>,
    push_back: Option<(usize, SavedErrorKind)>,
    broken: Option<usize>,
    loops_to: Option<usize>,
    failing: Vec<String>,
    /// What an earlier run left.
    ledger: Option<BackupLedger>,
    hang: Option<String>,
    cleanup: u64,
    page_gap: Option<(u64, u64)>,
    /// What `random` answers, in turn (the last one stays).
    randoms: Vec<f64>,
    count: Option<u64>,
    id: String,
    kind: BackupKind,
    check_count: bool,
    read: Option<ReadFn>,
    kinds: Option<Vec<InstagramMediaKind>>,
    end_note: Option<&'static str>,
    panics: Option<usize>,
    /// Tokio's clock instead of the recording one: the gaps take their time (tests pause it).
    real_clock: bool,
    /// `on_change` panics after taking each view.
    panicking_views: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            pages: pages(),
            push_back: None,
            broken: None,
            loops_to: None,
            failing: vec![],
            ledger: None,
            hang: None,
            cleanup: 0,
            page_gap: None,
            randoms: vec![],
            count: Some(3),
            id: "102".into(),
            kind: BackupKind::Collection,
            check_count: false,
            read: None,
            kinds: None,
            end_note: None,
            panics: None,
            real_clock: false,
            panicking_views: false,
        }
    }
}

struct Rig {
    run: Arc<BackupRun>,
    asked: Arc<Mutex<Vec<Option<String>>>>,
    asked_at: Arc<Mutex<Vec<Instant>>>,
    reads: Arc<Mutex<Vec<String>>>,
    fetched: Arc<Mutex<Vec<String>>>,
    clock: Arc<RecordingClock>,
    views: Arc<Mutex<Vec<BackupView>>>,
    ledgers: Arc<CountingLedgers>,
    target: BackupTarget,
    cleaned: Arc<Mutex<Vec<String>>>,
    files: Arc<Mutex<Vec<(PathBuf, bool)>>>,
    hanging: Arc<Notify>,
}

impl Rig {
    fn asked(&self) -> Vec<Option<String>> {
        self.asked.lock().unwrap().clone()
    }

    fn reads(&self) -> Vec<String> {
        self.reads.lock().unwrap().clone()
    }

    fn fetched(&self) -> Vec<String> {
        self.fetched.lock().unwrap().clone()
    }

    fn waits(&self) -> Vec<u64> {
        self.clock.waits.lock().unwrap().clone()
    }

    fn ledger(&self) -> BackupLedger {
        self.ledgers.load(&self.target.id)
    }

    fn views(&self) -> Vec<BackupView> {
        self.views.lock().unwrap().clone()
    }

    /// Starts the run in its own task, and comes back once the hanging fetch is in flight.
    async fn start_until_hanging(&self) -> tokio::task::JoinHandle<()> {
        let run = self.run.clone();
        let handle = tokio::spawn(async move { run.start().await });
        self.hanging.notified().await;
        handle
    }
}

fn ledgers_in(root: &Path) -> LedgerStore {
    LedgerStore::new(root.join("ledgers"))
}

fn ledger_with(f: impl FnOnce(&mut BackupLedger)) -> BackupLedger {
    let mut ledger = BackupLedger::default();
    f(&mut ledger);
    ledger
}

fn setup(root: &Path, o: Setup) -> Rig {
    let ledgers = Arc::new(CountingLedgers {
        store: ledgers_in(root),
        saves: AtomicUsize::new(0),
    });
    if let Some(ledger) = &o.ledger {
        ledgers.store.save(&o.id, ledger).unwrap();
    }
    let log = Arc::new(Mutex::new(vec![]));
    let asked = Arc::new(Mutex::new(vec![]));
    let asked_at = Arc::new(Mutex::new(vec![]));
    let reads = Arc::new(Mutex::new(vec![]));
    let fetched = Arc::new(Mutex::new(vec![]));
    let cleaned = Arc::new(Mutex::new(vec![]));
    let views = Arc::new(Mutex::new(vec![]));
    let files = Arc::new(Mutex::new(vec![]));
    let hanging = Arc::new(Notify::new());
    let clock = Arc::new(RecordingClock::default());
    let target = BackupTarget {
        count: o.count,
        allows_early_stop: o.kind != BackupKind::Highlights,
        page_gap: o.page_gap,
        check_count: o.check_count,
        kinds: o.kinds.clone(),
        end_note: o.end_note.map(|note| {
            Arc::new(move || Some(note.to_string()))
                as Arc<dyn Fn() -> Option<String> + Send + Sync>
        }),
        ..BackupTarget::new(&o.id, o.kind, "Trips", root.join("Trips"))
    };
    let randoms = Mutex::new(VecDeque::from(o.randoms.clone()));
    let random = Arc::new(move || {
        let mut randoms = randoms.lock().unwrap();
        if randoms.len() > 1 {
            randoms.pop_front().unwrap()
        } else {
            randoms.front().copied().unwrap_or(0.5)
        }
    });
    let deps = BackupDeps {
        pages: Arc::new(FakePages {
            pages: o.pages,
            push_back: o.push_back,
            broken: o.broken,
            loops_to: o.loops_to,
            panics: o.panics,
            asked: asked.clone(),
            asked_at: asked_at.clone(),
            log: log.clone(),
        }),
        fetch: Arc::new(FakeFetch {
            fetched: fetched.clone(),
            failing: o.failing,
            hang: o.hang,
            hung: AtomicBool::new(false),
            cleanup: o.cleanup,
            cleaned: cleaned.clone(),
            hanging: hanging.clone(),
            log,
        }),
        ledgers: ledgers.clone(),
        clock: if o.real_clock {
            Arc::new(SystemClock::new())
        } else {
            clock.clone()
        },
        random: Some(random),
        headers: Headers::from([(
            "Referer".to_string(),
            "https://www.instagram.com/".to_string(),
        )]),
        on_file: Some({
            let files = files.clone();
            Arc::new(move |file: &Path, existing: bool| {
                files.lock().unwrap().push((file.to_path_buf(), existing));
            })
        }),
        read: o.read.map(|read| {
            Arc::new(FakeReader {
                read,
                reads: reads.clone(),
            }) as Arc<dyn PostReader>
        }),
    };
    let run = BackupRun::new(
        target.clone(),
        deps,
        Arc::new({
            let views = views.clone();
            let panicking = o.panicking_views;
            move |view: &BackupView| {
                views.lock().unwrap().push(view.clone());
                if panicking {
                    panic!("A screen's own trouble.");
                }
            }
        }),
    );
    Rig {
        run,
        asked,
        asked_at,
        reads,
        fetched,
        clock,
        views,
        ledgers,
        target,
        cleaned,
        files,
        hanging,
    }
}

fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("turbodl-backup-")
        .tempdir()
        .unwrap()
}

/// The view's counts: state, done, failed, left, saved.
#[track_caller]
fn assert_counts(view: &BackupView, state: BackupState, done: u64, failed: u64) {
    assert_eq!(view.state, state, "{view:?}");
    assert_eq!(view.done, done, "{view:?}");
    assert_eq!(view.failed, failed, "{view:?}");
}

fn ledger(
    saved: &[&str],
    failed_posts: &[&str],
    sign_in_posts: &[&str],
    done: PerKind<Vec<String>>,
    reached_end: PerKind<bool>,
    unfinished: bool,
) -> BackupLedger {
    BackupLedger {
        saved: strings(saved),
        failed_posts: strings(failed_posts),
        sign_in_posts: strings(sign_in_posts),
        done,
        reached_end,
        unfinished,
    }
}

// ---- BackupRun ----

#[tokio::test]
async fn saves_every_item_of_every_post_by_id_and_remembers_reaching_the_end() {
    let root = temp();
    let s = setup(root.path(), Setup::default());
    s.run.start().await;
    assert_eq!(names(&s.target.dir), ["11.jpg", "12.mp4", "2.jpg", "3.jpg"]);
    assert_eq!(
        s.ledger(),
        ledger(
            &["11", "12", "2", "3"],
            &[],
            &[],
            done(&["1", "2", "3"]),
            end(true),
            false
        )
    );
    let view = s.run.view();
    assert_counts(&view, BackupState::Finished, 3, 0);
    assert_eq!(view.left, Some(0));
    assert_eq!(view.saved, 4);
}

#[tokio::test]
async fn goes_on_where_an_earlier_run_stopped_without_saving_anything_twice() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            ledger: Some(ledger_with(|l| l.saved = strings(&["11", "12"]))),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.fetched(), [url("2.jpg"), url("3.jpg")]);
    let view = s.run.view();
    assert_counts(&view, BackupState::Finished, 3, 0);
    assert_eq!(view.saved, 2);
}

#[tokio::test]
async fn does_not_record_a_failed_item_counts_its_post_failed_and_tries_it_again_next_run() {
    let root = temp();
    let first = setup(
        root.path(),
        Setup {
            failing: vec![url("12.mp4")],
            ..Setup::default()
        },
    );
    first.run.start().await;
    let l = first.ledger();
    assert_eq!(l.saved, strings(&["11", "2", "3"]));
    assert_eq!(l.failed_posts, strings(&["1"]));
    assert_counts(&first.run.view(), BackupState::Finished, 2, 1);
    let second = setup(root.path(), Setup::default());
    second.run.start().await;
    assert_eq!(second.fetched(), [url("12.mp4")]);
    assert!(second.ledger().failed_posts.is_empty());
}

#[tokio::test]
async fn stops_at_a_page_already_saved_only_after_a_complete_pass_that_left_nothing_failed() {
    let all = ["11", "12", "2", "3"];
    let root = temp();
    let clean = setup(
        root.path(),
        Setup {
            ledger: Some(ledger(&all, &[], &[], done(&[]), end(true), false)),
            ..Setup::default()
        },
    );
    clean.run.start().await;
    assert_eq!(clean.asked(), [None]);
    assert_counts(&clean.run.view(), BackupState::Finished, 3, 0);
    for l in [
        ledger(&all, &[], &[], done(&[]), end(false), false),
        ledger(&all, &["9"], &[], done(&[]), end(true), false),
    ] {
        let root = temp();
        let again = setup(
            root.path(),
            Setup {
                ledger: Some(l),
                ..Setup::default()
            },
        );
        again.run.start().await;
        assert_eq!(again.asked(), [None, Some("1".into())]);
    }
}

#[tokio::test]
async fn stops_as_signed_out_when_the_session_dies_midway_keeping_what_it_saved() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            push_back: Some((1, SavedErrorKind::SignedOut)),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.run.view().state, BackupState::SignedOut);
    assert_eq!(
        s.ledger(),
        ledger(
            &["11", "12", "2"],
            &[],
            &[],
            done(&["1", "2"]),
            end(false),
            true
        )
    );
}

#[tokio::test]
async fn stops_at_once_when_instagram_asks_to_slow_down() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            push_back: Some((0, SavedErrorKind::RateLimited)),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.run.view().state, BackupState::RateLimited);
    assert!(s.fetched().is_empty());
}

#[tokio::test]
async fn fails_with_the_error_of_a_page_that_is_no_push_back_keeping_what_it_saved() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            broken: Some(1),
            ..Setup::default()
        },
    );
    s.run.start().await;
    let view = s.run.view();
    assert_eq!(view.state, BackupState::Failed);
    assert_eq!(view.error.as_deref(), Some("A page that couldn't be read."));
    let l = s.ledger();
    assert_eq!(l.saved, strings(&["11", "12", "2"]));
    assert!(l.unfinished);
}

const STALLED: &str = "Instagram kept answering the same posts; TurboDL stopped the backup.";

#[tokio::test]
async fn fails_when_the_listing_names_a_page_it_already_gave() {
    for back_to in [0, 1, 2] {
        let root = temp();
        let s = setup(
            root.path(),
            Setup {
                loops_to: Some(back_to),
                pages: vec![
                    vec![post("1", vec![photo("11")])],
                    vec![post("2", vec![photo("22")])],
                    vec![post("3", vec![photo("33")])],
                ],
                ..Setup::default()
            },
        );
        s.run.start().await;
        let view = s.run.view();
        assert_eq!(view.state, BackupState::Failed, "{back_to}");
        assert_eq!(view.error.as_deref(), Some(STALLED));
        // what it saved stays, and the end wasn't reached
        let l = s.ledger();
        assert_eq!(l.saved, strings(&["11", "22", "33"]));
        assert!(l.unfinished);
        assert_eq!(l.reached_end, end(false));
    }
}

/// New addresses, the same posts: only highlights may hold a post twice.
#[tokio::test]
async fn fails_when_a_further_page_brings_only_posts_it_already_listed() {
    let same = || vec![post("1", vec![photo("11")]), post("2", vec![photo("22")])];
    let pages = || vec![same(), same(), same(), same()];
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: pages(),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.run.view().state, BackupState::Failed);
    assert_eq!(s.run.view().error.as_deref(), Some(STALLED));
    assert_eq!(s.asked().len(), 2);

    let root = temp();
    let highlights = setup(
        root.path(),
        Setup {
            pages: pages(),
            kind: BackupKind::Highlights,
            ..Setup::default()
        },
    );
    highlights.run.start().await;
    assert_eq!(highlights.run.view().state, BackupState::Finished);
    assert_eq!(highlights.asked().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn drops_the_item_in_flight_when_stopped_no_file_not_recorded() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            hang: Some(url("12.mp4")),
            ..Setup::default()
        },
    );
    let running = s.start_until_hanging().await;
    let stopping = s.run.stop();
    drop(stopping);
    running.await.unwrap();
    assert_eq!(s.run.view().state, BackupState::Stopped);
    assert!(!s.target.dir.join("12.mp4").exists());
    assert_eq!(s.ledger().saved, strings(&["11"]));
    assert_eq!(s.views().last().unwrap().state, BackupState::Stopped);
}

#[tokio::test(start_paused = true)]
async fn stops_only_once_the_item_in_flight_has_been_dropped() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            hang: Some(url("12.mp4")),
            cleanup: 50,
            ..Setup::default()
        },
    );
    let _running = s.start_until_hanging().await;
    s.run.stop().await;
    assert_eq!(*s.cleaned.lock().unwrap(), [url("12.mp4")]);
    assert!(!s.run.is_running());
}

#[tokio::test]
async fn counts_a_file_already_on_disk_as_saved_without_fetching_it_again() {
    let root = temp();
    let s = setup(root.path(), Setup::default());
    fs::create_dir_all(&s.target.dir).unwrap();
    fs::write(s.target.dir.join("11.jpg"), "x").unwrap();
    s.run.start().await;
    assert!(!s.fetched().contains(&url("11.jpg")));
    assert!(s.ledger().saved.contains(&"11".to_string()));
}

#[tokio::test]
async fn reports_each_item_it_puts_in_the_folder_and_the_ones_already_there() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            failing: vec![url("12.mp4")],
            ..Setup::default()
        },
    );
    fs::create_dir_all(&s.target.dir).unwrap();
    fs::write(s.target.dir.join("11.jpg"), "x").unwrap();
    s.run.start().await;
    // 12 failed: nothing of it is in the folder
    assert_eq!(
        *s.files.lock().unwrap(),
        [
            (s.target.dir.join("11.jpg"), true),
            (s.target.dir.join("2.jpg"), false),
            (s.target.dir.join("3.jpg"), false),
        ]
    );
}

#[tokio::test]
async fn counts_a_post_that_shows_nothing_as_failed_tried_again_next_run_and_goes_on() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: vec![vec![
                post("1", vec![photo("11")]),
                post("9", vec![]),
                post("2", vec![photo("2")]),
            ]],
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_counts(&s.run.view(), BackupState::Finished, 2, 1);
    let l = s.ledger();
    assert_eq!(l.saved, strings(&["11", "2"]));
    assert_eq!(l.failed_posts, strings(&["9"]));
}

#[tokio::test]
async fn records_the_posts_an_older_ledger_knows_only_by_their_items_once_per_page() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: vec![vec![
                post("1", vec![photo("11")]),
                post("2", vec![photo("2")]),
                post("3", vec![photo("3")]),
                post("4", vec![photo("4")]),
                post("5", vec![photo("5")]),
            ]],
            count: Some(5),
            ledger: Some(ledger_with(|l| {
                l.saved = strings(&["11", "2", "3", "4", "5"]);
            })),
            ..Setup::default()
        },
    );
    s.run.start().await;
    let view = s.run.view();
    assert_counts(&view, BackupState::Finished, 5, 0);
    assert_eq!(view.saved, 0);
    // once for the page, once at the listing's end
    assert_eq!(s.ledgers.saves.load(Ordering::SeqCst), 2);
    assert_eq!(s.ledger().done, done(&["1", "2", "3", "4", "5"]));
}

#[tokio::test]
async fn waits_the_targets_own_gap_before_each_next_page() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            page_gap: Some((3000, 6000)),
            ledger: Some(ledger_with(|l| l.saved = strings(&["11", "12", "2"]))),
            ..Setup::default()
        },
    );
    s.run.start().await;
    // page 1 all saved before; page 2 after 3–6 s (4.5 s at 0.5); post 3 fetched → 2.25 s
    assert_eq!(s.waits(), [4500, 2250]);
}

#[tokio::test]
async fn draws_a_new_gap_before_each_next_page() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: vec![
                vec![post("1", vec![photo("11")])],
                vec![post("2", vec![photo("2")])],
                vec![post("3", vec![photo("3")])],
            ],
            page_gap: Some((3000, 6000)),
            randoms: vec![0.0, 1.0],
            ledger: Some(ledger_with(|l| l.saved = strings(&["11", "2", "3"]))),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.waits(), [3000, 6000]);
}

#[tokio::test]
async fn waits_between_posts_it_fetched_and_before_each_next_page_never_after_posts_already_done() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            ledger: Some(ledger_with(|l| l.saved = strings(&["2"]))),
            ..Setup::default()
        },
    );
    s.run.start().await;
    // post 1 fetched → 1.5–3 s (2.25 s at 0.5); post 2 done; page 2 → 2 s; post 3 fetched → 2.25 s
    assert_eq!(s.waits(), [2250, 2000, 2250]);
}

#[tokio::test(start_paused = true)]
async fn takes_its_time_on_the_clock_between_posts_and_pages() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            real_clock: true,
            ..Setup::default()
        },
    );
    s.run.start().await;
    let at = s.asked_at.lock().unwrap().clone();
    // posts 1 and 2 fetched (2.25 s after each), then 2 s before page 2
    assert_eq!(at[1] - at[0], Duration::from_millis(2250 + 2250 + 2000));
    assert_counts(&s.run.view(), BackupState::Finished, 3, 0);
}

#[tokio::test(start_paused = true)]
async fn stops_at_once_during_a_gap() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            real_clock: true,
            ..Setup::default()
        },
    );
    let running = tokio::spawn({
        let run = s.run.clone();
        async move { run.start().await }
    });
    // post 1 is fetched at once; the run waits 2.25 s before post 2
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.fetched(), [url("11.jpg"), url("12.mp4")]);
    let stopped_at = Instant::now();
    s.run.stop().await;
    assert_eq!(stopped_at.elapsed(), Duration::ZERO);
    running.await.unwrap();
    assert_eq!(s.run.view().state, BackupState::Stopped);
    assert_eq!(s.fetched(), [url("11.jpg"), url("12.mp4")]);
    assert!(s.ledger().unfinished);
}

#[tokio::test]
async fn reports_the_progress_and_cover_of_the_item_in_flight_and_clears_them_at_the_end() {
    let root = temp();
    let s = setup(root.path(), Setup::default());
    s.run.start().await;
    let views = s.views();
    assert!(views.iter().any(|v| v.state == BackupState::Running
        && v.progress == 0.5
        && v.cover.as_deref() == Some("https://cdn.example/1-cover.jpg")));
    let last = views.last().unwrap();
    assert_eq!(last.state, BackupState::Finished);
    assert_eq!(last.progress, 0.0);
    assert_eq!(last.cover, None);
}

#[tokio::test]
async fn ends_a_run_that_panicked_as_failed_and_can_start_again() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            panics: Some(1),
            ..Setup::default()
        },
    );
    s.run.start().await;
    let view = s.run.view();
    assert_eq!(view.state, BackupState::Failed);
    assert_eq!(view.error.as_deref(), Some("Unknown error."));
    assert!(!s.run.is_running());
    assert_eq!(s.ledger().saved, strings(&["11", "12", "2"]));
}

// ---- BackupRun over a profile seen signed out ----

#[tokio::test]
async fn reads_each_post_known_only_by_its_cover_from_its_own_page_and_saves_its_items() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &[])),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.reads(), ["1", "2", "3"]);
    assert_eq!(names(&s.target.dir), ["11.jpg", "12.mp4", "2.jpg", "3.jpg"]);
    assert_eq!(
        s.ledger(),
        ledger(
            &["11", "12", "2", "3"],
            &[],
            &[],
            done(&["1", "2", "3"]),
            end(true),
            false
        )
    );
    let view = s.run.view();
    assert_counts(&view, BackupState::Finished, 3, 0);
    assert_eq!(view.left, Some(0));
    assert_eq!(view.saved, 4);
}

#[tokio::test]
async fn says_while_it_runs_that_it_reads_each_post_from_its_own_page_and_never_otherwise() {
    let root = temp();
    let signed_out = setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &[])),
            ..Setup::default()
        },
    );
    signed_out.run.start().await;
    let views = signed_out.views();
    let running: Vec<_> = views
        .iter()
        .filter(|v| v.state == BackupState::Running)
        .collect();
    assert!(!running.is_empty());
    assert!(running.iter().all(|v| v.reading == Some(true)));
    assert_eq!(signed_out.run.view().reading, None);
    let signed_in = setup(
        root.path(),
        Setup {
            id: "103".into(),
            ..Setup::default()
        },
    );
    signed_in.run.start().await;
    assert!(signed_in.views().iter().all(|v| v.reading.is_none()));
}

#[tokio::test]
async fn reads_no_posts_page_on_a_re_run_of_a_finished_backup_and_stops_at_the_first_page() {
    let root = temp();
    let signed_out = || Setup {
        pages: covers(),
        read: Some(reader(&[], &[])),
        ..Setup::default()
    };
    setup(root.path(), signed_out()).run.start().await;
    let again = setup(root.path(), signed_out());
    again.run.start().await;
    assert!(again.reads().is_empty());
    assert_eq!(again.asked(), [None]);
    assert!(again.fetched().is_empty());
    let view = again.run.view();
    assert_counts(&view, BackupState::Finished, 3, 0);
    assert_eq!(view.saved, 0);
}

#[tokio::test]
async fn reads_only_the_new_posts_on_a_later_run_stopping_at_the_first_page_it_already_has() {
    let root = temp();
    setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &[])),
            ..Setup::default()
        },
    )
    .run
    .start()
    .await;
    let again = setup(
        root.path(),
        Setup {
            pages: vec![vec![cover("4"), cover("1")], vec![cover("2"), cover("3")]],
            read: Some(reader(&[], &[])),
            count: Some(4),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.reads(), ["4"]);
    assert_eq!(again.asked(), [None, Some("1".into())]);
    assert_eq!(again.fetched(), [url("4.jpg")]);
    let view = again.run.view();
    assert_counts(&view, BackupState::Finished, 4, 0);
    assert_eq!(view.left, Some(0));
}

#[tokio::test]
async fn knows_a_post_an_earlier_backup_saved_by_its_items_once_it_is_read() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &[])),
            ledger: Some(ledger(
                &["11", "12", "2", "3"],
                &[],
                &[],
                done(&[]),
                end(true),
                false,
            )),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.reads(), ["1", "2", "3"]);
    assert!(s.fetched().is_empty());
    assert_eq!(s.ledger().done, done(&["1", "2", "3"]));
}

#[tokio::test]
async fn skips_a_post_shown_only_to_signed_in_visitors_counted_not_failed_and_not_read_again() {
    let root = temp();
    let o = || Setup {
        pages: covers(),
        read: Some(reader(&["2"], &[])),
        ..Setup::default()
    };
    let first = setup(root.path(), o());
    first.run.start().await;
    assert_eq!(first.reads(), ["1", "2", "3"]);
    let view = first.run.view();
    assert_counts(&view, BackupState::Finished, 2, 0);
    assert_eq!(view.sign_in_only, Some(1));
    assert_eq!(view.left, Some(0));
    assert_eq!(
        first.ledger(),
        ledger(
            &["11", "12", "3"],
            &[],
            &["2"],
            done(&["1", "3"]),
            end(true),
            false
        )
    );
    // it doesn't keep the next run from stopping at the first page
    let again = setup(root.path(), o());
    again.run.start().await;
    assert!(again.reads().is_empty());
    assert_eq!(again.asked(), [None]);
    let view = again.run.view();
    assert_counts(&view, BackupState::Finished, 2, 0);
    assert_eq!(view.sign_in_only, Some(1));
    assert_eq!(view.left, Some(0));
}

#[tokio::test]
async fn still_counts_the_posts_left_for_a_sign_in_below_the_page_a_re_run_stops_at() {
    let root = temp();
    let o = || Setup {
        pages: covers(),
        read: Some(reader(&["3"], &[])),
        ..Setup::default()
    };
    setup(root.path(), o()).run.start().await;
    let again = setup(root.path(), o());
    again.run.start().await;
    assert_eq!(again.asked(), [None]);
    let view = again.run.view();
    assert_counts(&view, BackupState::Finished, 2, 0);
    assert_eq!(view.sign_in_only, Some(1));
    assert_eq!(view.left, Some(0));
}

#[tokio::test]
async fn saves_on_a_signed_in_run_the_posts_a_signed_out_run_left_for_a_sign_in() {
    let root = temp();
    setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&["3"], &[])),
            ..Setup::default()
        },
    )
    .run
    .start()
    .await;
    // signed in, the posts come with their items: nothing is read
    let signed_in = setup(root.path(), Setup::default());
    signed_in.run.start().await;
    assert_eq!(signed_in.asked(), [None, Some("1".into())]);
    assert_eq!(signed_in.fetched(), [url("3.jpg")]);
    let l = signed_in.ledger();
    assert!(l.failed_posts.is_empty());
    assert!(l.sign_in_posts.is_empty());
    assert_eq!(l.done, done(&["1", "2", "3"]));
    assert_eq!(l.reached_end, end(true));
    let view = signed_in.run.view();
    assert_counts(&view, BackupState::Finished, 3, 0);
    assert_eq!(view.left, Some(0));
    assert_eq!(view.sign_in_only, None);
}

#[tokio::test]
async fn stops_at_once_at_instagrams_login_wall_keeps_what_it_saved_and_goes_on_past_it_next_time()
{
    let root = temp();
    let walled = setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &["2"])),
            ..Setup::default()
        },
    );
    walled.run.start().await;
    assert_eq!(walled.run.view().state, BackupState::RateLimited);
    assert_eq!(walled.reads(), ["1", "2"]);
    assert_eq!(walled.asked(), [None]);
    assert_eq!(
        walled.ledger(),
        ledger(&["11", "12"], &[], &[], done(&["1"]), end(false), true)
    );
    let again = setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &[])),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.reads(), ["2", "3"]);
    assert_eq!(again.fetched(), [url("2.jpg"), url("3.jpg")]);
    assert_counts(&again.run.view(), BackupState::Finished, 3, 0);
}

#[tokio::test]
async fn counts_a_post_whose_own_page_shows_nothing_as_failed_and_reads_it_again_next_run() {
    let root = temp();
    let o = || Setup {
        pages: vec![vec![cover("1"), cover("9")]],
        read: Some(reader(&[], &[])),
        count: Some(2),
        ..Setup::default()
    };
    let first = setup(root.path(), o());
    first.run.start().await;
    assert_counts(&first.run.view(), BackupState::Finished, 1, 1);
    let l = first.ledger();
    assert_eq!(l.failed_posts, strings(&["9"]));
    assert_eq!(l.done, done(&["1"]));
    let again = setup(root.path(), o());
    again.run.start().await;
    assert_eq!(again.reads(), ["9"]);
}

#[tokio::test]
async fn reads_no_other_post_of_the_page_once_the_login_wall_answers() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: covers(),
            read: Some(reader(&[], &["1"])),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_counts(&s.run.view(), BackupState::RateLimited, 0, 0);
    assert_eq!(s.reads(), ["1"]);
    assert!(s.fetched().is_empty());
    assert_eq!(s.asked(), [None]);
    let l = s.ledger();
    assert!(l.failed_posts.is_empty());
    assert_eq!(l.done, done(&[]));
    assert_eq!(l.reached_end, end(false));
}

#[tokio::test]
async fn forgets_posts_left_for_a_sign_in_that_a_whole_listing_no_longer_shows_but_not_after_a_short_one()
 {
    let root = temp();
    let short = setup(
        root.path(),
        Setup {
            id: "short".into(),
            pages: listing(40),
            count: Some(100),
            check_count: true,
            ledger: Some(ledger_with(|l| l.sign_in_posts = strings(&["77"]))),
            ..Setup::default()
        },
    );
    short.run.start().await;
    assert_eq!(short.ledger().sign_in_posts, strings(&["77"]));
    let view = short.run.view();
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(view.sign_in_only, Some(1));
    assert_eq!(
        view.warning.as_deref(),
        Some("Instagram listed 40 of 100 posts.")
    );
    let whole = setup(
        root.path(),
        Setup {
            id: "whole".into(),
            pages: listing(95),
            count: Some(100),
            check_count: true,
            ledger: Some(ledger_with(|l| l.sign_in_posts = strings(&["777"]))),
            ..Setup::default()
        },
    );
    whole.run.start().await;
    assert!(whole.ledger().sign_in_posts.is_empty());
    assert_eq!(whole.run.view().sign_in_only, None);
}

#[tokio::test]
async fn trusts_the_listings_end_only_when_it_listed_nearly_every_post_instagram_counts() {
    let root = temp();
    let short = setup(
        root.path(),
        Setup {
            id: "short".into(),
            pages: listing(40),
            count: Some(100),
            check_count: true,
            ..Setup::default()
        },
    );
    short.run.start().await;
    let view = short.run.view();
    assert_counts(&view, BackupState::Finished, 40, 0);
    assert_eq!(
        view.warning.as_deref(),
        Some("Instagram listed 40 of 100 posts.")
    );
    assert_eq!(short.ledger().reached_end, end(false));
    let nearly = setup(
        root.path(),
        Setup {
            id: "nearly".into(),
            pages: listing(95),
            count: Some(100),
            check_count: true,
            ..Setup::default()
        },
    );
    nearly.run.start().await;
    let view = nearly.run.view();
    assert_counts(&view, BackupState::Finished, 95, 0);
    assert_eq!(view.warning, None);
    assert_eq!(nearly.ledger().reached_end, end(true));
    // without the check (signed in) the end is Instagram's word, as always
    let trusted = setup(
        root.path(),
        Setup {
            id: "trusted".into(),
            pages: listing(40),
            count: Some(100),
            ..Setup::default()
        },
    );
    trusted.run.start().await;
    assert_eq!(trusted.run.view().warning, None);
    assert_eq!(trusted.ledger().reached_end, end(true));
}

#[tokio::test]
async fn warns_with_the_targets_end_note_when_the_listing_ends_unless_it_ended_short() {
    const NOTE: &str = "Instagram stopped listing the tray early.";
    let root = temp();
    let noted = setup(
        root.path(),
        Setup {
            end_note: Some(NOTE),
            ..Setup::default()
        },
    );
    noted.run.start().await;
    assert_eq!(noted.run.view().warning.as_deref(), Some(NOTE));
    let short = setup(
        root.path(),
        Setup {
            id: "short".into(),
            pages: listing(40),
            count: Some(100),
            check_count: true,
            end_note: Some(NOTE),
            ..Setup::default()
        },
    );
    short.run.start().await;
    assert_eq!(
        short.run.view().warning.as_deref(),
        Some("Instagram listed 40 of 100 posts.")
    );
}

#[tokio::test]
async fn goes_through_every_highlight_on_every_run_a_highlight_is_never_done_by_its_id() {
    let root = temp();
    let first = setup(
        root.path(),
        Setup {
            kind: BackupKind::Highlights,
            pages: vec![vec![post("h1", vec![photo("s1")])]],
            count: Some(1),
            ..Setup::default()
        },
    );
    first.run.start().await;
    assert_eq!(first.ledger().done, done(&[]));
    let again = setup(
        root.path(),
        Setup {
            kind: BackupKind::Highlights,
            pages: vec![vec![post("h1", vec![photo("s1"), photo("s2")])]],
            count: Some(1),
            ledger: Some(ledger(&["s1"], &[], &[], done(&["h1"]), end(false), false)),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.fetched(), [url("s2.jpg")]);
    assert_counts(&again.run.view(), BackupState::Finished, 1, 0);
}

// ---- BackupRun and Continue ----

fn quiet_backups(ledgers: LedgerStore) -> Backups {
    Backups::new(BackupsDeps {
        ledgers: Arc::new(ledgers),
        fetch: Arc::new(FakeFetch {
            fetched: Arc::default(),
            failing: vec![],
            hang: None,
            hung: AtomicBool::new(false),
            cleanup: 0,
            cleaned: Arc::default(),
            hanging: Arc::default(),
            log: Arc::default(),
        }),
        clock: Arc::new(RecordingClock::default()),
        headers: Arc::new(Headers::new),
        held: Arc::new(|| false),
        on_backup: Arc::new(|_: &BackupView| {}),
    })
}

/// Whether a backup's confirmation offers to continue it, as its ledger says.
fn resumes(root: &Path, id: &str) -> bool {
    quiet_backups(ledgers_in(root))
        .plan(id, None, &[], root)
        .resumes
}

#[tokio::test]
async fn offers_no_continue_after_a_run_of_fewer_kinds_that_went_to_the_end() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    s.run.start().await;
    let l = s.ledger();
    assert_eq!(
        l.reached_end,
        PerKind {
            image: true,
            video: false
        }
    );
    assert!(!l.unfinished);
    assert!(!resumes(root.path(), "102"));
}

#[tokio::test(start_paused = true)]
async fn offers_continue_after_a_run_stopped_midway_even_when_an_earlier_run_went_to_the_end() {
    let root = temp();
    // posts 2 and 3 saved by a complete run; post 1 is new, and the run is stopped on its video
    let s = setup(
        root.path(),
        Setup {
            hang: Some(url("12.mp4")),
            ledger: Some(ledger(
                &["2", "3"],
                &[],
                &[],
                done(&["2", "3"]),
                end(true),
                false,
            )),
            ..Setup::default()
        },
    );
    let running = s.start_until_hanging().await;
    drop(s.run.stop());
    running.await.unwrap();
    let l = s.ledger();
    assert_eq!(l.saved, strings(&["2", "3", "11"]));
    assert_eq!(l.reached_end, end(true));
    assert!(l.unfinished);
    assert!(resumes(root.path(), "102"));
}

#[tokio::test]
async fn offers_no_continue_after_a_run_that_saved_new_posts_then_stopped_at_a_page_saved_before() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            ledger: Some(ledger(&["3"], &[], &[], done(&["3"]), end(true), false)),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.asked(), [None, Some("1".into())]);
    assert_eq!(s.fetched().len(), 3);
    assert_eq!(s.run.view().state, BackupState::Finished);
    assert!(!s.ledger().unfinished);
    assert!(!resumes(root.path(), "102"));
}

#[tokio::test]
async fn offers_no_continue_after_a_listing_that_ended_short() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: vec![vec![post("1", vec![photo("1")])]],
            count: Some(100),
            check_count: true,
            ..Setup::default()
        },
    );
    s.run.start().await;
    let l = s.ledger();
    assert_eq!(l.reached_end, end(false));
    assert!(!l.unfinished);
    assert!(!resumes(root.path(), "102"));
}

#[tokio::test(start_paused = true)]
async fn goes_through_every_page_after_a_run_stopped_before_the_listings_end_even_after_a_complete_pass()
 {
    let root = temp();
    setup(
        root.path(),
        Setup {
            pages: vec![vec![both("A")]],
            count: Some(1),
            ..Setup::default()
        },
    )
    .run
    .start()
    .await;
    // new posts N1 and N2 on top; the run is stopped while N2's photo is fetched
    let pages = || vec![vec![both("N1")], vec![both("N2")], vec![both("A")]];
    let stopped = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(3),
            hang: Some(photo_of("N2")),
            ..Setup::default()
        },
    );
    let running = stopped.start_until_hanging().await;
    drop(stopped.run.stop());
    running.await.unwrap();
    let l = stopped.ledger();
    assert_eq!(l.reached_end, end(true));
    assert!(l.unfinished);
    // N1's page is saved, but nothing says what is below it: the next run doesn't stop there
    let again = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(3),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.asked(), [None, Some("1".into()), Some("2".into())]);
    assert_eq!(again.fetched(), [photo_of("N2"), video_of("N2")]);
    assert_counts(&again.run.view(), BackupState::Finished, 3, 0);
    assert!(!again.ledger().unfinished);
}

#[tokio::test]
async fn offers_continue_after_a_run_instagram_slowed_down() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            push_back: Some((1, SavedErrorKind::RateLimited)),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.run.view().state, BackupState::RateLimited);
    assert!(s.ledger().unfinished);
    assert!(resumes(root.path(), "102"));
}

// ---- BackupRun saving chosen kinds of media ----

#[tokio::test]
async fn reads_a_ledger_written_before_kinds_were_kept() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: vec![vec![cover("1")], vec![cover("2")]],
            read: Some(reader(&[], &[])),
            count: Some(2),
            ..Setup::default()
        },
    );
    fs::create_dir_all(root.path().join("ledgers")).unwrap();
    fs::write(
        root.path().join("ledgers").join("102.json"),
        r#"{"saved":["11","12","2"],"donePosts":["1","2"],"reachedEnd":true,"failedPosts":[],"signInPosts":[]}"#,
    )
    .unwrap();
    assert_eq!(
        s.ledger(),
        ledger(
            &["11", "12", "2"],
            &[],
            &[],
            done(&["1", "2"]),
            end(true),
            false
        )
    );
    // photos and videos: its marks hold for both, so the first page already saved ends the run
    s.run.start().await;
    assert_eq!(s.asked(), [None]);
    assert!(s.reads().is_empty());
    assert!(s.fetched().is_empty());
    assert_counts(&s.run.view(), BackupState::Finished, 2, 0);
}

#[tokio::test]
async fn saves_only_the_wanted_kinds_of_a_carousel() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            pages: vec![vec![post("1", vec![photo("i1"), video("v1")])]],
            count: Some(1),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.fetched(), [url("i1.jpg")]);
    assert_eq!(names(&s.target.dir), ["i1.jpg"]);
    let l = s.ledger();
    assert_eq!(l.done, done_by_kind(&["1"], &[]));
    assert_eq!(l.saved, strings(&["i1"]));
    assert_eq!(
        l.reached_end,
        PerKind {
            image: true,
            video: false
        }
    );
    let view = s.run.view();
    assert_counts(&view, BackupState::Finished, 1, 0);
    assert_eq!(view.saved, 1);
}

#[tokio::test]
async fn counts_a_post_with_none_of_the_wanted_kinds_as_done() {
    let root = temp();
    // known by their covers; their own pages show a video each
    let o = || Setup {
        pages: vec![vec![cover("r1")], vec![cover("r2")]],
        read: Some(read_with(|id| vec![video(&format!("{id}v"))])),
        count: Some(2),
        kinds: Some(vec![IMAGE]),
        ..Setup::default()
    };
    let first = setup(root.path(), o());
    first.run.start().await;
    assert_eq!(first.reads(), ["r1", "r2"]);
    assert!(first.fetched().is_empty());
    let view = first.run.view();
    assert_counts(&view, BackupState::Finished, 2, 0);
    assert_eq!(view.saved, 0);
    let l = first.ledger();
    assert!(l.failed_posts.is_empty());
    assert_eq!(l.done, done_by_kind(&["r1", "r2"], &[]));
    // not read again: the next photos-only run stops at the first page
    let again = setup(root.path(), o());
    again.run.start().await;
    assert_eq!(again.asked(), [None]);
    assert!(again.reads().is_empty());
    assert!(again.fetched().is_empty());
    assert_counts(&again.run.view(), BackupState::Finished, 2, 0);
}

#[tokio::test]
async fn fills_in_a_kind_a_later_run_asks_for_after_a_run_without_it() {
    let root = temp();
    // a third page below B shows where a run stops: a run that went on would ask for it
    let first = setup(
        root.path(),
        Setup {
            pages: vec![vec![both("A")], vec![both("B")], vec![both("C")]],
            count: Some(3),
            kinds: Some(vec![IMAGE, VIDEO]),
            ..Setup::default()
        },
    );
    first.run.start().await;
    let view = first.run.view();
    assert_counts(&view, BackupState::Finished, 3, 0);
    assert_eq!(view.saved, 6);
    // a new post P on top; photos only
    let later = || vec![vec![both("P"), both("A")], vec![both("B")], vec![both("C")]];
    let photos = setup(
        root.path(),
        Setup {
            pages: later(),
            count: Some(4),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert_eq!(photos.fetched(), [photo_of("P")]);
    assert_eq!(photos.asked(), [None, Some("1".into())]);
    assert_eq!(
        photos.ledger().done,
        done_by_kind(&["A", "B", "C", "P"], &["A", "B", "C"])
    );
    // photos and videos again: P's video, nothing of A, B or C again; the photos-only run left P's video missing, so
    // this run goes through to the end (a complete pass with videos)
    let again = setup(
        root.path(),
        Setup {
            pages: later(),
            count: Some(4),
            kinds: Some(vec![IMAGE, VIDEO]),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.fetched(), [video_of("P")]);
    assert_eq!(again.asked(), [None, Some("1".into()), Some("2".into())]);
    assert_eq!(again.ledger().done, done(&["A", "B", "C", "P"]));
    let view = again.run.view();
    assert_counts(&view, BackupState::Finished, 4, 0);
    assert_eq!(view.saved, 1);
}

#[tokio::test]
async fn does_not_stop_above_a_post_a_run_of_fewer_kinds_left_a_kind_missing_in() {
    let root = temp();
    setup(
        root.path(),
        Setup {
            pages: vec![vec![both("A")], vec![both("B")]],
            count: Some(2),
            ..Setup::default()
        },
    )
    .run
    .start()
    .await;
    // photos only: X1 and X2, photos alone, on top; below them P, a photo and a video
    let pages = || {
        vec![
            vec![
                post("X1", vec![photo("X1i")]),
                post("X2", vec![photo("X2i")]),
            ],
            vec![both("P")],
            vec![both("A")],
            vec![both("B")],
        ]
    };
    let photos = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(5),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert_eq!(
        photos.fetched(),
        [photo_of("X1"), photo_of("X2"), photo_of("P")]
    );
    assert_eq!(
        photos.ledger().reached_end,
        PerKind {
            image: true,
            video: false
        }
    );
    // photos and videos: X1's page has nothing of P's kind left, but P's video is below it
    let again = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(5),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(
        again.asked(),
        [None, Some("1".into()), Some("2".into()), Some("3".into())]
    );
    assert_eq!(again.fetched(), [video_of("P")]);
    assert_eq!(again.ledger().reached_end, end(true));
    let view = again.run.view();
    assert_counts(&view, BackupState::Finished, 5, 0);
    assert_eq!(view.saved, 1);
}

#[tokio::test]
async fn does_not_stop_above_a_post_a_run_of_fewer_kinds_left_a_kind_missing_in_seen_signed_out() {
    let own = |id: &str| match id {
        "A" | "B" | "P" => both(id).items,
        "X1" => vec![photo("X1i")],
        "X2" => vec![photo("X2i")],
        _ => vec![],
    };
    let root = temp();
    setup(
        root.path(),
        Setup {
            pages: vec![vec![cover("A")], vec![cover("B")]],
            read: Some(read_with(own)),
            count: Some(2),
            ..Setup::default()
        },
    )
    .run
    .start()
    .await;
    let pages = || {
        vec![
            vec![cover("X1"), cover("X2")],
            vec![cover("P")],
            vec![cover("A")],
            vec![cover("B")],
        ]
    };
    let photos = setup(
        root.path(),
        Setup {
            pages: pages(),
            read: Some(read_with(own)),
            count: Some(5),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert_eq!(photos.reads(), ["X1", "X2", "P"]);
    assert_eq!(
        photos.fetched(),
        [photo_of("X1"), photo_of("X2"), photo_of("P")]
    );
    assert_eq!(
        photos.ledger().reached_end,
        PerKind {
            image: true,
            video: false
        }
    );
    let again = setup(
        root.path(),
        Setup {
            pages: pages(),
            read: Some(read_with(own)),
            count: Some(5),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(
        again.asked(),
        [None, Some("1".into()), Some("2".into()), Some("3".into())]
    );
    // A and B are known by their marks for both kinds; the others are read again
    assert_eq!(again.reads(), ["X1", "X2", "P"]);
    assert_eq!(again.fetched(), [video_of("P")]);
    assert_eq!(again.ledger().reached_end, end(true));
}

#[tokio::test]
async fn stops_early_for_a_kind_only_after_a_complete_pass_with_it() {
    let root = temp();
    // X, a photo alone on the first page, has nothing for a videos-only run: that page alone would look saved
    let pages = || {
        vec![
            vec![post("X", vec![photo("Xi")])],
            vec![both("P"), both("A")],
            vec![both("B")],
        ]
    };
    let photos = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(4),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert_counts(&photos.run.view(), BackupState::Finished, 4, 0);
    assert_eq!(
        photos.ledger().reached_end,
        PerKind {
            image: true,
            video: false
        }
    );
    let videos = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(4),
            kinds: Some(vec![VIDEO]),
            ..Setup::default()
        },
    );
    videos.run.start().await;
    assert_eq!(videos.asked(), [None, Some("1".into()), Some("2".into())]);
    assert_eq!(
        videos.fetched(),
        [video_of("P"), video_of("A"), video_of("B")]
    );
    assert_eq!(videos.ledger().reached_end, end(true));
    // after that pass, a videos-only run stops at the first page
    let again = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(4),
            kinds: Some(vec![VIDEO]),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.asked(), [None]);
    assert!(again.fetched().is_empty());
}

/// A page of new posts without the kind asked for is not a page saved before: what is new goes on below it.
#[tokio::test]
async fn goes_on_past_a_page_of_new_posts_of_the_other_kind() {
    let root = temp();
    let old = || vec![post("O", vec![video("Ov")])];
    let run = |pages: Vec<Vec<SavedPost>>, count| {
        setup(
            root.path(),
            Setup {
                pages,
                count: Some(count),
                kinds: Some(vec![VIDEO]),
                ..Setup::default()
            },
        )
    };
    run(vec![old()], 1).run.start().await;
    let newer = || {
        vec![
            vec![post("W", vec![video("Wv")])],
            vec![
                post("P1", vec![photo("P1i")]),
                post("P2", vec![photo("P2i")]),
            ],
            vec![post("V", vec![video("Vv")])],
            old(),
        ]
    };
    let second = run(newer(), 5);
    second.run.start().await;
    assert_counts(&second.run.view(), BackupState::Finished, 5, 0);
    assert_eq!(second.fetched(), [url("Wv.mp4"), url("Vv.mp4")]);
    // the photos are known by their marks now: the next run stops at the first page
    let third = run(newer(), 5);
    third.run.start().await;
    assert_eq!(third.asked(), [None]);
    assert!(third.fetched().is_empty());
}

#[tokio::test]
async fn still_retries_a_failed_posts_missing_kind_after_a_run_of_fewer_kinds_cleared_its_failure()
{
    let root = temp();
    let pages = || vec![vec![both("N")], vec![both("F")]];
    let first = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(2),
            failing: vec![video_of("F")],
            ..Setup::default()
        },
    );
    first.run.start().await;
    let l = first.ledger();
    assert_eq!(l.failed_posts, strings(&["F"]));
    assert_eq!(l.reached_end, end(true));
    // photos only: F's photo is saved, so F is done for photos and no longer failed
    let photos = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(2),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert!(photos.fetched().is_empty());
    let l = photos.ledger();
    assert!(l.failed_posts.is_empty());
    assert_eq!(l.done, done_by_kind(&["N", "F"], &["N"]));
    // photos and videos: F's video is still missing, so the run goes past N's page to fetch it
    let again = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(2),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.asked(), [None, Some("1".into())]);
    assert_eq!(again.fetched(), [video_of("F")]);
    let l = again.ledger();
    assert!(l.failed_posts.is_empty());
    assert_eq!(l.done, done(&["N", "F"]));
    assert_eq!(l.reached_end, end(true));
}

#[tokio::test]
async fn still_saves_a_sign_in_posts_missing_kind_after_a_signed_in_run_of_fewer_kinds_saved_the_rest()
 {
    let root = temp();
    // signed out, S is shown only to signed-in visitors
    let read: ReadFn = Arc::new(|p: SavedPost| {
        Ok(if p.id == "S" {
            SavedPost {
                sign_in_only: Some(true),
                ..p
            }
        } else {
            SavedPost {
                unread: Some(false),
                ..both(&p.id)
            }
        })
    });
    let first = setup(
        root.path(),
        Setup {
            pages: vec![vec![cover("N")], vec![cover("S")]],
            read: Some(read),
            count: Some(2),
            ..Setup::default()
        },
    );
    first.run.start().await;
    let l = first.ledger();
    assert_eq!(l.sign_in_posts, strings(&["S"]));
    assert_eq!(l.reached_end, end(true));
    // signed in, photos only: S's photo is saved, so S no longer waits for a sign-in
    let pages = || vec![vec![both("N")], vec![both("S")]];
    let photos = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(2),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert_eq!(photos.fetched(), [photo_of("S")]);
    let l = photos.ledger();
    assert!(l.sign_in_posts.is_empty());
    assert_eq!(l.done, done_by_kind(&["N", "S"], &["N"]));
    // signed in, photos and videos: S's video is still missing, so the run goes past N's page to fetch it
    let again = setup(
        root.path(),
        Setup {
            pages: pages(),
            count: Some(2),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert_eq!(again.asked(), [None, Some("1".into())]);
    assert_eq!(again.fetched(), [video_of("S")]);
    let l = again.ledger();
    assert!(l.sign_in_posts.is_empty());
    assert_eq!(l.done, done(&["N", "S"]));
    assert_eq!(l.reached_end, end(true));
}

#[tokio::test]
async fn saves_only_the_wanted_kinds_of_a_highlights_stories_and_the_others_on_a_later_run() {
    let root = temp();
    let pages = || vec![vec![post("h1", vec![photo("s1"), video("s2")])]];
    let photos = setup(
        root.path(),
        Setup {
            kind: BackupKind::Highlights,
            pages: pages(),
            count: Some(1),
            kinds: Some(vec![IMAGE]),
            ..Setup::default()
        },
    );
    photos.run.start().await;
    assert_eq!(photos.fetched(), [url("s1.jpg")]);
    assert_eq!(photos.ledger().done, done(&[]));
    let videos = setup(
        root.path(),
        Setup {
            kind: BackupKind::Highlights,
            pages: pages(),
            count: Some(1),
            kinds: Some(vec![VIDEO]),
            ..Setup::default()
        },
    );
    videos.run.start().await;
    assert_eq!(videos.fetched(), [url("s2.mp4")]);
    assert_counts(&videos.run.view(), BackupState::Finished, 1, 0);
}

// ---- ledgers the Electron app wrote ----

/// The ledger file as the Electron app writes it (`JSON.stringify`, its keys in this order).
fn ledger_file(root: &Path, id: &str) -> PathBuf {
    root.join("ledgers").join(format!("{id}.json"))
}

#[tokio::test]
async fn continues_a_backup_the_electron_app_stopped_midway_without_saving_anything_twice() {
    let root = temp();
    // an earlier complete pass saved posts 1 and 2; a later run saved M's photo, then was stopped on its video
    fs::create_dir_all(root.path().join("ledgers")).unwrap();
    fs::write(
        ledger_file(root.path(), "profile-5100000000000000001"),
        r#"{"saved":["11","12","2","Mi"],"failedPosts":[],"signInPosts":[],"done":{"image":["1","2"],"video":["1","2"]},"reachedEnd":{"image":true,"video":true},"unfinished":true}"#,
    )
    .unwrap();
    // a new post N came on top of M since
    let s = setup(
        root.path(),
        Setup {
            id: "profile-5100000000000000001".into(),
            kind: BackupKind::Profile,
            pages: vec![
                vec![both("N"), both("M")],
                vec![post("1", vec![photo("11"), video("12")])],
                vec![post("2", vec![photo("2")])],
            ],
            count: Some(4),
            ..Setup::default()
        },
    );
    s.run.start().await;
    // unfinished: through every page, fetching only what the ledger doesn't have
    assert_eq!(s.asked(), [None, Some("1".into()), Some("2".into())]);
    assert_eq!(s.fetched(), [photo_of("N"), video_of("N"), video_of("M")]);
    assert_counts(&s.run.view(), BackupState::Finished, 4, 0);
    assert_eq!(
        fs::read_to_string(ledger_file(root.path(), "profile-5100000000000000001")).unwrap(),
        r#"{"saved":["11","12","2","Mi","Ni","Nv","Mv"],"failedPosts":[],"signInPosts":[],"done":{"image":["1","2","N","M"],"video":["1","2","N","M"]},"reachedEnd":{"image":true,"video":true},"unfinished":false}"#
    );
    // the next run stops at the first page
    let again = setup(
        root.path(),
        Setup {
            id: "profile-5100000000000000001".into(),
            kind: BackupKind::Profile,
            pages: vec![vec![both("N"), both("M")]],
            count: Some(4),
            ..Setup::default()
        },
    );
    again.run.start().await;
    assert!(again.fetched().is_empty());
    assert_eq!(again.asked(), [None]);
}

#[tokio::test]
async fn continues_from_an_electron_ledger_of_the_oldest_shape_saving_only_what_is_new() {
    let root = temp();
    // before kinds and `unfinished` were kept: a stopped run (the end not reached) that saved post 1
    fs::create_dir_all(root.path().join("ledgers")).unwrap();
    fs::write(
        ledger_file(root.path(), "102"),
        r#"{"saved":["11","12"],"donePosts":["1"],"reachedEnd":false,"failedPosts":[]}"#,
    )
    .unwrap();
    assert!(resumes(root.path(), "102"));
    let s = setup(root.path(), Setup::default());
    s.run.start().await;
    assert_eq!(s.asked(), [None, Some("1".into())]);
    assert_eq!(s.fetched(), [url("2.jpg"), url("3.jpg")]);
    assert_eq!(
        fs::read_to_string(ledger_file(root.path(), "102")).unwrap(),
        r#"{"saved":["11","12","2","3"],"failedPosts":[],"signInPosts":[],"done":{"image":["1","2","3"],"video":["1","2","3"]},"reachedEnd":{"image":true,"video":true},"unfinished":false}"#
    );
}

// ---- views ----

#[test]
fn a_view_says_only_what_it_has_in_the_shape_the_screens_read() {
    let view = BackupView {
        target_id: "102".into(),
        kind: BackupKind::Highlights,
        name: "Trips".into(),
        state: BackupState::RateLimited,
        error: None,
        done: 2,
        failed: 1,
        left: None,
        saved: 3,
        cover: None,
        progress: 0.5,
        sign_in_only: None,
        warning: None,
        reading: None,
    };
    assert_eq!(
        serde_json::to_string(&view).unwrap(),
        r#"{"targetId":"102","kind":"highlights","name":"Trips","state":"rateLimited","done":2,"failed":1,"saved":3,"progress":0.5}"#
    );
    let full = BackupView {
        kind: BackupKind::Tagged,
        state: BackupState::SignedOut,
        error: Some("x".into()),
        left: Some(4),
        cover: Some("c".into()),
        sign_in_only: Some(1),
        warning: Some("w".into()),
        reading: Some(true),
        ..view
    };
    assert_eq!(
        serde_json::to_string(&full).unwrap(),
        r#"{"targetId":"102","kind":"tagged","name":"Trips","state":"signedOut","error":"x","done":2,"failed":1,"left":4,"saved":3,"cover":"c","progress":0.5,"signInOnly":1,"warning":"w","reading":true}"#
    );
    let back: BackupView = serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
    assert_eq!(back, full);
}

#[tokio::test]
async fn counts_what_is_left_from_instagrams_count_never_below_nothing() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            count: Some(1),
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_eq!(s.run.view().left, Some(0));
    let none = setup(
        root.path(),
        Setup {
            id: "none".into(),
            count: None,
            ..Setup::default()
        },
    );
    none.run.start().await;
    assert_eq!(none.run.view().left, None);
    assert_eq!(none.run.view().kind, BackupKind::Collection);
}

// ---- Backups: the account's one backup slot ----

struct Slot {
    backups: Backups,
    shown: Arc<Mutex<Vec<BackupView>>>,
    /// The screens panic after taking each view.
    screens_panic: Arc<AtomicBool>,
    held: Arc<Mutex<bool>>,
    fetched: Arc<Mutex<Vec<String>>>,
    cleaned: Arc<Mutex<Vec<String>>>,
    hanging: Arc<Notify>,
    log: Arc<Mutex<Vec<String>>>,
    root: PathBuf,
}

fn slot(root: &Path, hang: Option<String>, cleanup: u64) -> Slot {
    let shown = Arc::new(Mutex::new(vec![]));
    let screens_panic = Arc::new(AtomicBool::new(false));
    let held = Arc::new(Mutex::new(false));
    let fetched = Arc::new(Mutex::new(vec![]));
    let cleaned = Arc::new(Mutex::new(vec![]));
    let hanging = Arc::new(Notify::new());
    let log = Arc::new(Mutex::new(vec![]));
    let backups = Backups::new(BackupsDeps {
        ledgers: Arc::new(ledgers_in(root)),
        fetch: Arc::new(FakeFetch {
            fetched: fetched.clone(),
            failing: vec![],
            hang,
            hung: AtomicBool::new(false),
            cleanup,
            cleaned: cleaned.clone(),
            hanging: hanging.clone(),
            log: log.clone(),
        }),
        clock: Arc::new(RecordingClock::default()),
        headers: Arc::new(Headers::new),
        held: Arc::new({
            let held = held.clone();
            move || *held.lock().unwrap()
        }),
        on_backup: Arc::new({
            let shown = shown.clone();
            let screens_panic = screens_panic.clone();
            move |view: &BackupView| {
                shown.lock().unwrap().push(view.clone());
                if screens_panic.load(Ordering::SeqCst) {
                    panic!("A screen's own trouble.");
                }
            }
        }),
    });
    Slot {
        backups,
        shown,
        screens_panic,
        held,
        fetched,
        cleaned,
        hanging,
        log,
        root: root.to_path_buf(),
    }
}

impl Slot {
    fn target(&self, id: &str) -> BackupTarget {
        BackupTarget {
            count: Some(3),
            ..BackupTarget::new(id, BackupKind::Collection, "Trips", self.root.join("Trips"))
        }
    }

    fn pages(&self) -> Arc<dyn PageSource> {
        Arc::new(FakePages {
            pages: pages(),
            push_back: None,
            broken: None,
            loops_to: None,
            panics: None,
            asked: Arc::default(),
            asked_at: Arc::default(),
            log: self.log.clone(),
        })
    }

    async fn start(&self, id: &str) -> StartResult {
        self.start_with(id, nothing_again()).await
    }

    async fn start_with(&self, id: &str, again: Again) -> StartResult {
        self.backups
            .start(self.target(id), self.pages(), again, None)
            .await
    }

    /// Waits for the backup going on to end, and answers its last view.
    async fn ended(&self) -> BackupView {
        self.backups.settled().await;
        self.backups.view().unwrap()
    }
}

fn nothing_again() -> Again {
    Arc::new(|| async { StartResult::Ok }.boxed())
}

#[tokio::test(start_paused = true)]
async fn runs_one_backup_at_a_time() {
    let root = temp();
    let s = slot(root.path(), Some(url("12.mp4")), 0);
    assert_eq!(s.start("102").await, StartResult::Ok);
    assert!(s.backups.is_running());
    assert_eq!(
        s.start("103").await,
        StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
    );
    s.hanging.notified().await;
    s.backups.stop().await;
    assert!(!s.backups.is_running());
    assert_eq!(s.backups.view().unwrap().state, BackupState::Stopped);
    assert_eq!(s.backups.target().unwrap().id, "102");
}

#[tokio::test]
async fn starts_nothing_while_instagram_asked_to_slow_down() {
    let root = temp();
    let s = slot(root.path(), None, 0);
    *s.held.lock().unwrap() = true;
    assert_eq!(
        s.start("102").await,
        StartResult::refused(SLOW_DOWN, StartReason::RateLimited)
    );
    assert!(s.log.lock().unwrap().is_empty());
    assert!(!s.backups.is_running());
    assert!(s.backups.view().is_none());
}

#[tokio::test]
async fn tells_the_screens_every_view_of_the_backup_to_its_end() {
    let root = temp();
    let s = slot(root.path(), None, 0);
    assert_eq!(s.start("102").await, StartResult::Ok);
    let last = s.ended().await;
    assert_counts(&last, BackupState::Finished, 3, 0);
    let shown = s.shown.lock().unwrap().clone();
    assert_eq!(shown.first().unwrap().state, BackupState::Running);
    assert_eq!(shown.last().unwrap(), &last);
    assert_eq!(
        *s.fetched.lock().unwrap(),
        [url("11.jpg"), url("12.mp4"), url("2.jpg"), url("3.jpg")]
    );
}

#[tokio::test(start_paused = true)]
async fn starts_a_backup_only_once_a_stopped_one_recorded_its_last_item() {
    let root = temp();
    // the item in flight takes 50 ms to be dropped after the stop
    let s = slot(root.path(), Some(url("12.mp4")), 50);
    assert_eq!(s.start("102").await, StartResult::Ok);
    s.hanging.notified().await;
    drop(s.backups.stop());
    assert_eq!(s.start("102").await, StartResult::Ok);
    s.ended().await;
    let log = s.log.lock().unwrap().clone();
    // the first run's listing, its item dropped, then the second run's listing
    assert_eq!(
        log[..3],
        ["page -", "cleaned https://cdn.example/12.mp4", "page -"]
    );
    assert_eq!(*s.cleaned.lock().unwrap(), [url("12.mp4")]);
    // what the first run saved isn't fetched again
    assert_eq!(
        s.fetched
            .lock()
            .unwrap()
            .iter()
            .filter(|u| **u == url("11.jpg"))
            .count(),
        1
    );
}

#[tokio::test]
async fn continues_the_last_backup_whatever_it_backs_up() {
    let root = temp();
    let s = slot(root.path(), None, 0);
    assert_eq!(
        s.backups.continue_last().await,
        StartResult::failed("There is no backup to continue.")
    );
    let asked = Arc::new(AtomicUsize::new(0));
    let again: Again = Arc::new({
        let asked = asked.clone();
        move || {
            asked.fetch_add(1, Ordering::SeqCst);
            async { StartResult::refused(BACKUP_RUNNING, StartReason::Busy) }.boxed()
        }
    });
    assert_eq!(s.start_with("102", again).await, StartResult::Ok);
    s.ended().await;
    assert_eq!(
        s.backups.continue_last().await,
        StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[derive(Default)]
struct Watching {
    views: Mutex<Vec<BackupView>>,
    files: Mutex<Vec<(String, PathBuf, bool)>>,
}

impl BackupWatcher for Watching {
    fn view(&self, view: &BackupView) {
        self.views.lock().unwrap().push(view.clone());
    }

    fn file(&self, target_id: &str, file: &Path, existing: bool) {
        self.files
            .lock()
            .unwrap()
            .push((target_id.to_string(), file.to_path_buf(), existing));
    }
}

struct Failing;

impl BackupWatcher for Failing {
    fn view(&self, _view: &BackupView) {
        panic!("A watcher's own trouble.");
    }

    fn file(&self, _target_id: &str, _file: &Path, _existing: bool) {
        panic!("A watcher's own trouble.");
    }
}

#[tokio::test]
async fn tells_its_watchers_every_view_and_file_a_watcher_that_panics_breaking_nothing() {
    let root = temp();
    let s = slot(root.path(), None, 0);
    let dir = root.path().join("Trips");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("2.jpg"), "x").unwrap();
    let _failing = s.backups.watch(Arc::new(Failing));
    let watching = Arc::new(Watching::default());
    let stop = s.backups.watch(watching.clone());
    assert_eq!(s.start("102").await, StartResult::Ok);
    let last = s.ended().await;
    assert_counts(&last, BackupState::Finished, 3, 0);
    assert_eq!(last.saved, 3);
    let id = "102".to_string();
    assert_eq!(
        *watching.files.lock().unwrap(),
        [
            (id.clone(), dir.join("11.jpg"), false),
            (id.clone(), dir.join("12.mp4"), false),
            (id.clone(), dir.join("2.jpg"), true),
            (id.clone(), dir.join("3.jpg"), false),
        ]
    );
    // the same views the screens got
    let views = watching.views.lock().unwrap().clone();
    assert!(views.len() > 1);
    assert_eq!(views, *s.shown.lock().unwrap());
    let seen = views.len();
    stop();
    assert_eq!(s.start("103").await, StartResult::Ok);
    s.ended().await;
    assert_eq!(watching.views.lock().unwrap().len(), seen);
}

#[tokio::test]
async fn plans_a_backup_from_the_posts_loaded_so_far() {
    let root = temp();
    let s = slot(root.path(), None, 0);
    let sample = [
        post("3", vec![video("31"), photo("32")]),
        post("4", vec![video("41"), photo("42"), photo("43")]),
    ];
    let plan = s.backups.plan(
        "102",
        Some(10),
        &sample,
        &root.path().join("not").join("yet"),
    );
    assert_eq!(plan.count, Some(10));
    assert_eq!(
        plan.bytes,
        Some((10.0 * (2.0 * 8_000_000.0 + 3.0 * 600_000.0)) / 2.0)
    );
    assert!(plan.free_bytes.unwrap() > 0);
    assert!(!plan.large);
    assert!(!plan.resumes);
    // no count: no estimate; over 1,000 posts: large
    let unknown = s.backups.plan("102", None, &sample, root.path());
    assert_eq!((unknown.count, unknown.bytes), (None, None));
    assert!(s.backups.plan("102", Some(1001), &[], root.path()).large);
    assert!(!s.backups.plan("102", Some(1000), &[], root.path()).large);
    assert_eq!(
        s.backups.plan("102", Some(1001), &[], root.path()).bytes,
        None
    );
}

#[tokio::test]
async fn offers_continue_only_for_a_ledger_that_saved_something_and_did_not_finish() {
    let root = temp();
    let store = ledgers_in(root.path());
    store
        .save("a", &ledger(&["1"], &[], &[], done(&[]), end(false), true))
        .unwrap();
    store
        .save("b", &ledger(&[], &[], &[], done(&[]), end(false), true))
        .unwrap();
    store
        .save("c", &ledger(&["1"], &[], &[], done(&[]), end(true), false))
        .unwrap();
    assert!(resumes(root.path(), "a"));
    assert!(!resumes(root.path(), "b"));
    assert!(!resumes(root.path(), "c"));
    assert!(!resumes(root.path(), "missing"));
}

#[test]
fn a_plan_and_a_start_answer_in_the_shapes_the_screens_read() {
    let plan = BackupPlan {
        count: Some(10),
        bytes: Some(1.5),
        free_bytes: Some(7),
        large: false,
        resumes: true,
    };
    assert_eq!(
        serde_json::to_string(&plan).unwrap(),
        r#"{"count":10,"bytes":1.5,"freeBytes":7,"large":false,"resumes":true}"#
    );
    let bare = BackupPlan {
        count: None,
        bytes: None,
        free_bytes: None,
        large: false,
        resumes: false,
    };
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"large":false,"resumes":false}"#
    );
    assert_eq!(
        serde_json::to_string(&StartResult::Ok).unwrap(),
        r#"{"ok":true}"#
    );
    assert_eq!(
        serde_json::to_string(&StartResult::refused(BACKUP_RUNNING, StartReason::Busy)).unwrap(),
        r#"{"ok":false,"error":"A backup is already running.","reason":"busy"}"#
    );
    assert_eq!(
        serde_json::to_string(&StartResult::failed("There is no backup to continue.")).unwrap(),
        r#"{"ok":false,"error":"There is no backup to continue."}"#
    );
    for (reason, text) in [
        (StartReason::SignInRequired, "signInRequired"),
        (StartReason::Private, "private"),
        (StartReason::RateLimited, "rateLimited"),
        (StartReason::Busy, "busy"),
        (StartReason::Empty, "empty"),
        (StartReason::Unreadable, "unreadable"),
        (StartReason::Error, "error"),
    ] {
        assert_eq!(
            serde_json::to_value(StartResult::refused("e", reason)).unwrap()["reason"],
            text
        );
    }
    let back: StartResult =
        serde_json::from_str(r#"{"ok":false,"error":"e","reason":"empty"}"#).unwrap();
    assert_eq!(back, StartResult::refused("e", StartReason::Empty));
}

// ---- what the screens and sources may get wrong ----

#[tokio::test]
async fn a_run_whose_views_panic_still_runs_to_its_end_and_starts_again() {
    let root = temp();
    let s = setup(
        root.path(),
        Setup {
            panicking_views: true,
            ..Setup::default()
        },
    );
    s.run.start().await;
    assert_counts(&s.run.view(), BackupState::Finished, 3, 0);
    assert!(!s.run.is_running());
    assert_eq!(s.views().last().unwrap().state, BackupState::Finished);
    s.run.start().await;
    assert_eq!(s.run.view().state, BackupState::Finished);
}

#[tokio::test]
async fn a_slot_whose_screens_panic_still_ends_its_backup_and_starts_the_next() {
    let root = temp();
    let s = slot(root.path(), None, 0);
    s.screens_panic.store(true, Ordering::SeqCst);
    let watching = Arc::new(Watching::default());
    let _watch = s.backups.watch(watching.clone());
    assert_eq!(s.start("102").await, StartResult::Ok);
    assert_counts(&s.ended().await, BackupState::Finished, 3, 0);
    assert!(!s.backups.is_running());
    // the watchers still got every view
    assert_eq!(*watching.views.lock().unwrap(), *s.shown.lock().unwrap());
    assert_eq!(s.start("103").await, StartResult::Ok);
    assert_counts(&s.ended().await, BackupState::Finished, 3, 0);
    assert_eq!(s.backups.target().unwrap().id, "103");
}

#[tokio::test]
async fn hands_views_over_in_order_when_the_screens_stop_the_backup_from_a_view() {
    let root = temp();
    let shown = Arc::new(Mutex::new(Vec::<BackupView>::new()));
    let slot_of: Arc<OnceLock<Backups>> = Arc::new(OnceLock::new());
    let backups = Backups::new(BackupsDeps {
        ledgers: Arc::new(ledgers_in(root.path())),
        fetch: Arc::new(FakeFetch {
            fetched: Arc::default(),
            failing: vec![],
            hang: None,
            hung: AtomicBool::new(false),
            cleanup: 0,
            cleaned: Arc::default(),
            hanging: Arc::default(),
            log: Arc::default(),
        }),
        clock: Arc::new(RecordingClock::default()),
        headers: Arc::new(Headers::new),
        held: Arc::new(|| false),
        on_backup: Arc::new({
            let shown = shown.clone();
            let slot_of = slot_of.clone();
            move |view: &BackupView| {
                shown.lock().unwrap().push(view.clone());
                // the screen stops the backup the moment it shows running (a report from inside a report)
                if view.state == BackupState::Running {
                    drop(slot_of.get().unwrap().stop());
                }
            }
        }),
    });
    slot_of.set(backups.clone()).ok().unwrap();
    let target = BackupTarget {
        count: Some(3),
        ..BackupTarget::new(
            "102",
            BackupKind::Collection,
            "Trips",
            root.path().join("Trips"),
        )
    };
    let pages: Arc<dyn PageSource> = Arc::new(FakePages {
        pages: pages(),
        push_back: None,
        broken: None,
        loops_to: None,
        panics: None,
        asked: Arc::default(),
        asked_at: Arc::default(),
        log: Arc::default(),
    });
    assert_eq!(
        backups.start(target, pages, nothing_again(), None).await,
        StartResult::Ok
    );
    backups.settled().await;
    let shown = shown.lock().unwrap().clone();
    let states: Vec<_> = shown.iter().map(|v| v.state).collect();
    assert_eq!(states[0], BackupState::Running);
    assert!(
        states[1..].iter().all(|s| *s == BackupState::Stopped),
        "{states:?}"
    );
    assert_eq!(shown.last().unwrap(), &backups.view().unwrap());
    assert!(!backups.is_running());
}

#[derive(Debug)]
struct Wrapped(SavedError);

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "The page source failed.")
    }
}

impl Error for Wrapped {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

#[test]
fn knows_instagram_pushing_back_in_a_sources_error_itself_or_wrapped() {
    use turbodl_core::instagram::backup::push_back;
    let bare: BoxError = Box::new(SavedError::new(SavedErrorKind::SignedOut));
    assert_eq!(push_back(bare.as_ref()), Some(SavedErrorKind::SignedOut));
    let wrapped: BoxError = Box::new(Wrapped(SavedError::new(SavedErrorKind::RateLimited)));
    assert_eq!(
        push_back(wrapped.as_ref()),
        Some(SavedErrorKind::RateLimited)
    );
    // an HTTP error or an unreadable answer fails the run instead
    let http: BoxError = Box::new(Wrapped(SavedError::new(SavedErrorKind::Http)));
    assert_eq!(push_back(http.as_ref()), None);
    let other: BoxError = "boom".into();
    assert_eq!(push_back(other.as_ref()), None);
}

#[test]
fn finds_free_space_for_a_folder_still_to_come_relative_or_not() {
    let root = temp();
    assert!(free_space(&root.path().join("not").join("yet")).is_some());
    assert!(free_space(Path::new("turbodl-no-such-folder").join("deeper").as_path()).is_some());
}
