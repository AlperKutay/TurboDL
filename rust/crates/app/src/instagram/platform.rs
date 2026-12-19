//! What the app reads Instagram with (TS `InstagramDeps` in `controller.ts`, and its concrete Electron wiring in
//! `index.ts`): pages, sign-in, the session's encryption, the agent, the REST transport, the collections page, the
//! CDN fetch, the clocks. [`BrowserPlatform`] is the app's (the installed Chrome or Edge, the OS keyring, the
//! engine's HTTP client); [`NoInstagram`] reads nothing (tests that don't need Instagram, as TS `NO_INSTAGRAM`); the
//! demo (`super::demo`) stands in for Instagram in tests and end-to-end runs.
//!
//! `AppCore::start` asks each method once and builds the Instagram services from the answers; nothing here may start
//! a browser while it is asked (the start-sweep gate opens only after `start`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::HttpClient;
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::{HttpMediaFetch, MediaFetch, SourceError};
use turbodl_core::instagram::collections::CollectionsOptions;
use turbodl_core::instagram::driver::SignInWindow;
use turbodl_core::instagram::finder::{FindOutcome, FinderOptions};
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::pacer::{PaceClock, SystemClock};
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_feed::{ProfileFeedOptions, signed_out_state};
use turbodl_core::instagram::profile_pages::{FeedPages, ProfilePages, ProfileSource};
use turbodl_core::instagram::reports::ReportWriter;
use turbodl_core::instagram::saved::{SavedCollection, SavedError, SavedErrorKind, SavedPage};
use turbodl_core::instagram::saved_client::{EngineGet, HttpGet};
use turbodl_core::instagram::saved_service::{CollectionsSource, PageCollections, SignOutHook};
use turbodl_core::instagram::session::Crypt;
use turbodl_core::instagram::signed_out::operation_ids;
use turbodl_core::instagram::tagged_feed::{TaggedFeedOptions, TaggedSource};
use turbodl_core::jobs::job_record::JobClock;
use turbodl_core::model::BrowserCookie;

use super::pictures::{HttpPictures, PictureFetch};
use crate::instagram_browser::{
    BrowserOptions, CdpBrowser, RunningBrowsers, START_TIMEOUT, profiles_root,
};
use crate::session_crypt::KeyringCrypt;

/// Instagram's pages, sign-in and session as the app reads them (TS `InstagramDeps`). Each method is asked once, as
/// the app starts; the defaults are the TS controller's (the engine's HTTP client, the CDN fetch, timers, no hidden
/// pages to clear on sign-out, no collections page).
pub trait InstagramPlatform: Send + Sync {
    /// Profile and tagged pages, and the finder for posts, stories and highlights (TS `find`, `openProfile`,
    /// `openTagged`). The finder answers `Failed` with the reason when no page could be opened (no browser).
    fn pages(&self) -> Arc<dyn ProfilePages>;
    /// Instagram's sign-in in a window the user sees (TS `signIn`).
    fn sign_in_window(&self) -> Arc<dyn SignInWindow>;
    /// The session's encryption; `available() == false` keeps the session in memory only.
    fn crypt(&self) -> Arc<dyn Crypt>;
    /// The user agent Instagram's REST calls and its CDN see (TS `agent`); empty sends none.
    fn agent(&self) -> Agent {
        Agent::default()
    }
    /// Saved's REST transport (TS `get`).
    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(EngineGet(HttpClient::new()))
    }
    /// The account's collections from its saved page (TS `collections`); none by default.
    fn collections(&self) -> Arc<dyn CollectionsSource> {
        Arc::new(NoCollections)
    }
    /// Backups: one photo or video to disk (TS `fetch`).
    fn fetch(&self) -> Arc<dyn MediaFetch> {
        Arc::new(HttpMediaFetch(HttpClient::new()))
    }
    /// The screens' pictures: covers, thumbnails, the large preview (the renderer's `<img>` in TS).
    fn pictures(&self) -> Arc<dyn PictureFetch> {
        Arc::new(HttpPictures(HttpClient::new()))
    }
    /// The pace's clock and waits (TS `wait`, and `now` as the pacer reads it).
    fn clock(&self) -> Arc<dyn PaceClock> {
        Arc::new(SystemClock::new())
    }
    /// Epoch ms (TS `now`, as the Profiles list, the jobs and the profile list read it; the pace has its own clock).
    fn wall_clock(&self) -> JobClock {
        Arc::new(epoch_ms)
    }
    /// Forgets the session in what the hidden pages keep (TS `signOut`).
    fn sign_out(&self) -> SignOutHook {
        Arc::new(|| async {}.boxed())
    }
    /// End-to-end and demo runs only: the session the app starts with (TS `index.ts` takes `DEMO_COOKIE`).
    fn start_session(&self) -> Option<Vec<BrowserCookie>> {
        None
    }
    /// The browsers the platform started that are running or still being torn down; the quit waits (for a while)
    /// for none to be left. None by default (no browser of its own).
    fn running_browsers(&self) -> RunningBrowsers {
        RunningBrowsers::default()
    }
}

/// Now, in ms since the epoch.
pub fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// No system store: the session is kept in memory only (TS without `safeStorage`).
pub struct MemoryCrypt;

impl Crypt for MemoryCrypt {
    fn available(&self) -> bool {
        false
    }

    fn encrypt(&self, _plain: &[u8]) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other("No system encryption"))
    }

    fn decrypt(&self, _sealed: &[u8]) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other("No system encryption"))
    }
}

/// The saved page lists no collections.
pub struct NoCollections;

#[async_trait]
impl CollectionsSource for NoCollections {
    async fn collections(
        &self,
        _username: &str,
        _cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        Ok(None)
    }
}

/// Without Instagram: no profile ever loads (TS `NO_PROFILE`).
struct NoProfile;

fn bad_answer() -> SourceError {
    Box::new(SavedError::new(SavedErrorKind::BadAnswer))
}

#[async_trait]
impl ProfileSource for NoProfile {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        Err(bad_answer())
    }

    fn highlights(&self) -> Vec<Highlight> {
        Vec::new()
    }

    fn limited(&self) -> bool {
        false
    }

    fn tray_cursor(&self) -> Option<String> {
        None
    }

    async fn page(
        &self,
        _cursor: Option<&str>,
        _cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        Err(bad_answer())
    }

    async fn more_highlights(
        &self,
        _cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        Ok(None)
    }

    fn close(&self) {}
}

/// Without Instagram: no tagged page is ever read (TS `NO_TAGGED_PAGE`).
struct NoTagged;

#[async_trait]
impl TaggedSource for NoTagged {
    async fn load(&self) -> Result<(), SourceError> {
        Err(bad_answer())
    }

    async fn page(
        &self,
        _cursor: Option<&str>,
        _cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SavedError> {
        Err(SavedError::new(SavedErrorKind::BadAnswer))
    }

    fn close(&self) {}
}

/// Without Instagram: every page shows nothing.
struct NoPages;

#[async_trait]
impl ProfilePages for NoPages {
    fn open(&self, _username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        Arc::new(NoProfile)
    }

    fn open_tagged(&self, _username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource> {
        Arc::new(NoTagged)
    }

    async fn find(
        &self,
        _link: &InstagramLink,
        _cookies: Vec<BrowserCookie>,
        _cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        FindOutcome::Nothing
    }
}

/// What `NoInstagram`'s transports answer: nothing reaches the network.
pub const NOT_READ: &str = "Instagram isn't read in this run.";

/// Without Instagram: no request goes out.
struct Refuses;

#[async_trait]
impl HttpGet for Refuses {
    async fn get(
        &self,
        _url: &str,
        _headers: &turbodl_core::engine::http::Headers,
        _cancel: &CancellationToken,
    ) -> Result<
        turbodl_core::instagram::saved_client::HttpAnswer,
        turbodl_core::engine::http::EngineError,
    > {
        Err(turbodl_core::engine::http::EngineError::Other(
            NOT_READ.into(),
        ))
    }
}

#[async_trait]
impl MediaFetch for Refuses {
    async fn fetch(
        &self,
        _url: &str,
        _file: &Path,
        _headers: &turbodl_core::engine::http::Headers,
        _progress: &(dyn Fn(f64) + Send + Sync),
        _cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        Err(NOT_READ.into())
    }
}

#[async_trait]
impl PictureFetch for Refuses {
    async fn picture(
        &self,
        _url: &str,
        _headers: &turbodl_core::engine::http::Headers,
        _cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String> {
        Err(NOT_READ.into())
    }
}

/// Without Instagram: the sign-in window is closed at once.
struct NoSignIn;

#[async_trait]
impl SignInWindow for NoSignIn {
    async fn sign_in(
        &self,
        _at: Option<&str>,
        _cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String> {
        Ok(None)
    }
}

/// Reads nothing of Instagram (TS `NO_INSTAGRAM`): links find nothing, sign-in gives nothing, the session stays in
/// memory, and no request reaches the network (Saved's REST calls, the CDN fetches and the screens' pictures fail with
/// [`NOT_READ`]).
/// What `StartOptions` holds unless the app (or a test) brings a platform.
pub struct NoInstagram;

impl InstagramPlatform for NoInstagram {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        Arc::new(NoPages)
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        Arc::new(NoSignIn)
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        Arc::new(MemoryCrypt)
    }

    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(Refuses)
    }

    fn fetch(&self) -> Arc<dyn MediaFetch> {
        Arc::new(Refuses)
    }

    fn pictures(&self) -> Arc<dyn PictureFetch> {
        Arc::new(Refuses)
    }
}

/// How the app's platform runs.
pub struct BrowserPlatformOptions {
    /// The app's data folder: the browsers' temporary profiles and the tagged pages' reports go under it.
    pub data_dir: PathBuf,
    /// The session's key in the OS keyring. Off in test and dev runs (`TURBODL_USER_DATA`): the keyring entry is
    /// per OS user, not per data folder, so such a run's sign-out would forget the installed app's key.
    pub keyring: bool,
    /// End-to-end runs only (`TURBODL_INSTAGRAM_SITE`): the origin of a stand-in for Instagram the pages load from.
    pub test_site: Option<String>,
    /// `TURBODL_INSTAGRAM_REPORTS`: what a post's page held when nothing was found on it, for debugging.
    pub reports_dir: Option<PathBuf>,
}

/// The app's Instagram (TS `index.ts`): hidden pages and the sign-in window in the installed Chrome or Edge (one
/// [`CdpBrowser`] for the whole run, so its once-per-run rescan and the signed-out ids are shared by every page),
/// the session sealed with a key in the OS keyring, the engine's HTTP client for the REST calls and the CDN.
pub struct BrowserPlatform {
    browser: CdpBrowser,
    pages: Arc<dyn ProfilePages>,
    collections: Arc<dyn CollectionsSource>,
    crypt: Arc<dyn Crypt>,
    client: HttpClient,
    agent: Agent,
    test_site: bool,
}

impl BrowserPlatform {
    /// Starts nothing: a browser runs only when a page, the sign-in window or the agent is first needed.
    pub fn new(o: BrowserPlatformOptions) -> Self {
        let browser = CdpBrowser::new(BrowserOptions {
            executable: None,
            test_site: o.test_site.clone(),
            ids: operation_ids(),
            profiles: profiles_root(&o.data_dir),
            headless_sign_in: false,
            start_limit: START_TIMEOUT,
        });
        let site = o
            .test_site
            .clone()
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| "https://www.instagram.com".to_string());
        let finder_report = o.reports_dir.map(|dir| {
            let writer = ReportWriter::new(dir, "-instagram.json").keep(usize::MAX);
            Arc::new(move |url: &str, documents: &[String]| writer.write(url, documents))
                as turbodl_core::instagram::reading::Report
        });
        // always: nobody has seen the tagged page's answers yet (TS `taggedReport`, the newest five)
        let tagged_report = {
            let writer = ReportWriter::new(tagged_reports(&o.data_dir), "-tagged.json");
            Arc::new(move |url: &str, documents: &[String]| writer.write(url, documents))
                as turbodl_core::instagram::reading::Report
        };
        let pages = Arc::new(FeedPages {
            pages: Arc::new(browser.clone()),
            profile: ProfileFeedOptions {
                site: site.clone(),
                // the browser's own signed-out ids: one store and one rescan per run
                signed_out: signed_out_state(),
                ..ProfileFeedOptions::default()
            },
            tagged: TaggedFeedOptions {
                site: site.clone(),
                report: Some(tagged_report),
                ..TaggedFeedOptions::default()
            },
            finder: FinderOptions {
                site: site.clone(),
                report: finder_report,
                ..FinderOptions::default()
            },
        });
        let collections = Arc::new(PageCollections {
            pages: Arc::new(browser.clone()),
            options: CollectionsOptions {
                site,
                ..CollectionsOptions::default()
            },
        });
        let crypt: Arc<dyn Crypt> = if o.keyring {
            Arc::new(KeyringCrypt::new())
        } else {
            Arc::new(MemoryCrypt)
        };
        // the browser's agent, asked when Instagram is first asked something (never at start: it may start one)
        let agent = Agent::from_browser(
            Arc::new({
                let browser = browser.clone();
                move || {
                    let browser = browser.clone();
                    async move { browser.user_agent().await }.boxed()
                }
            }),
            // a backup's CDN fetches can't wait for it: what a page (the profile's, say) told is theirs
            Arc::new({
                let browser = browser.clone();
                move || browser.known_user_agent()
            }),
        );
        Self {
            browser,
            pages,
            collections,
            crypt,
            client: HttpClient::new(),
            agent,
            test_site: o.test_site.is_some(),
        }
    }
}

/// What a run reads Instagram with (TS `index.ts`), decided before anything is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunPlan {
    /// Test runs only: the demo (`TURBODL_INSTAGRAM_DEMO_BASE`), signed in unless `TURBODL_INSTAGRAM_DEMO_SIGNED_OUT=1`.
    Demo { base: String, signed_out: bool },
    /// The installed Chrome or Edge; the OS keyring when `keyring`, a stand-in site in test runs only.
    Browser {
        keyring: bool,
        test_site: Option<String>,
        reports_dir: Option<PathBuf>,
    },
}

/// The plan of a run: the installed Chrome or Edge and the OS keyring. A test run (`TURBODL_USER_DATA`, `test_run`)
/// never uses the keyring (its entry is per OS user, not per data folder: such a run's sign-out would forget the
/// installed app's key) and may stand Instagram in with the demo (`TURBODL_INSTAGRAM_DEMO_BASE`) or point the pages
/// at a stand-in site (`TURBODL_INSTAGRAM_SITE`); a normal run ignores both. `TURBODL_INSTAGRAM_REPORTS` keeps what
/// a post's page held when nothing was found. `var` reads the environment; an empty value is none.
pub fn run_plan(test_run: bool, var: impl Fn(&str) -> Option<String>) -> RunPlan {
    let var = |name: &str| var(name).filter(|v| !v.is_empty());
    if test_run && let Some(base) = var("TURBODL_INSTAGRAM_DEMO_BASE") {
        return RunPlan::Demo {
            base,
            signed_out: var("TURBODL_INSTAGRAM_DEMO_SIGNED_OUT").as_deref() == Some("1"),
        };
    }
    RunPlan::Browser {
        keyring: !test_run,
        test_site: if test_run {
            var("TURBODL_INSTAGRAM_SITE")
        } else {
            None
        },
        reports_dir: var("TURBODL_INSTAGRAM_REPORTS").map(PathBuf::from),
    }
}

impl RunPlan {
    /// What to say at start when the session is kept in memory only because this is a test run.
    pub fn memory_only_note(&self) -> Option<&'static str> {
        match self {
            RunPlan::Browser { keyring: true, .. } => None,
            _ => Some(
                "A test run (TURBODL_USER_DATA): the Instagram session is kept in memory only, never in the system keyring.",
            ),
        }
    }

    /// The platform the plan says (only a normal run's holds the keyring).
    pub fn platform(self, data_dir: &Path) -> Arc<dyn InstagramPlatform> {
        match self {
            RunPlan::Demo { base, signed_out } => {
                Arc::new(super::demo::DemoPlatform::new(&base, signed_out))
            }
            RunPlan::Browser {
                keyring,
                test_site,
                reports_dir,
            } => Arc::new(BrowserPlatform::new(BrowserPlatformOptions {
                data_dir: data_dir.to_path_buf(),
                keyring,
                test_site,
                reports_dir,
            })),
        }
    }
}

/// `<data dir>/instagram-reports`: the tagged pages' reports.
fn tagged_reports(data_dir: &Path) -> PathBuf {
    data_dir.join("instagram-reports")
}

impl InstagramPlatform for BrowserPlatform {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        self.pages.clone()
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        Arc::new(self.browser.clone())
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        self.crypt.clone()
    }

    fn agent(&self) -> Agent {
        self.agent.clone()
    }

    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(EngineGet(self.client.clone()))
    }

    fn collections(&self) -> Arc<dyn CollectionsSource> {
        self.collections.clone()
    }

    fn fetch(&self) -> Arc<dyn MediaFetch> {
        Arc::new(HttpMediaFetch(self.client.clone()))
    }

    fn pictures(&self) -> Arc<dyn PictureFetch> {
        Arc::new(HttpPictures(self.client.clone()))
    }

    /// Nothing to clear here: unlike the TS's one shared partition, each hidden page runs in a browser with a
    /// temporary profile of its own, which keeps that page's cookies until the page closes (the profile is deleted
    /// with it). The app lets go of the pages opened with the session at sign-out, right after this hook
    /// (`ProfileService::reopen_signed_out`; a stopped backup's page when it ends; a single read's when it is done).
    fn sign_out(&self) -> SignOutHook {
        Arc::new(|| async {}.boxed())
    }

    /// Against a stand-in site, the app starts signed in (TS `index.ts`).
    fn start_session(&self) -> Option<Vec<BrowserCookie>> {
        self.test_site.then(|| vec![super::demo::demo_cookie()])
    }

    /// Every page's, sign-in window's and agent's browser of the one `CdpBrowser`.
    fn running_browsers(&self) -> RunningBrowsers {
        self.browser.running()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with(test_run: bool, vars: &[(&str, &str)]) -> RunPlan {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        run_plan(test_run, move |name| {
            vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
    }

    /// Only test runs' platforms are built here: a normal run's holds the OS keyring, which tests never touch.
    fn test_run_with(vars: &[(&str, &str)]) -> Arc<dyn InstagramPlatform> {
        let dir = tempfile::tempdir().unwrap();
        plan_with(true, vars).platform(dir.path())
    }

    /// The plan alone (no keyring built): a normal run keeps the session in the keyring and reads Instagram itself,
    /// whatever test variables are set; a test run never uses the keyring, and says so.
    #[test]
    fn only_a_normal_run_plans_the_keyring() {
        let all = [
            ("TURBODL_INSTAGRAM_DEMO_BASE", "http://127.0.0.1:9"),
            ("TURBODL_INSTAGRAM_SITE", "http://127.0.0.1:8"),
            ("TURBODL_INSTAGRAM_REPORTS", "reports"),
        ];
        let normal = plan_with(false, &all);
        assert_eq!(
            normal,
            RunPlan::Browser {
                keyring: true,
                test_site: None,
                reports_dir: Some(PathBuf::from("reports")),
            }
        );
        assert_eq!(normal.memory_only_note(), None);
        assert_eq!(
            plan_with(true, &all[1..]),
            RunPlan::Browser {
                keyring: false,
                test_site: Some("http://127.0.0.1:8".into()),
                reports_dir: Some(PathBuf::from("reports")),
            }
        );
        let demo = plan_with(true, &all);
        assert_eq!(
            demo,
            RunPlan::Demo {
                base: "http://127.0.0.1:9".into(),
                signed_out: false,
            }
        );
        assert!(demo.memory_only_note().is_some());
        assert!(plan_with(true, &[]).memory_only_note().is_some());
    }

    /// Without Instagram nothing reaches the network: no test can ever ask instagram.com anything.
    #[tokio::test]
    async fn without_instagram_nothing_is_asked_of_the_network() {
        let get = NoInstagram.get();
        let asked = get
            .get(
                "https://www.instagram.com/api/v1/feed/saved/posts/",
                &Default::default(),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(asked.unwrap_err().to_string(), NOT_READ);
        let dir = tempfile::tempdir().unwrap();
        let fetched = NoInstagram
            .fetch()
            .fetch(
                "https://scontent.cdninstagram.com/a.jpg",
                &dir.path().join("a.jpg"),
                &Default::default(),
                &|_| {},
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(fetched.unwrap_err().to_string(), NOT_READ);
        assert!(!dir.path().join("a.jpg").exists());
    }

    #[test]
    fn a_test_run_keeps_the_session_in_memory_whatever_it_reads_instagram_with() {
        let browser = test_run_with(&[]);
        assert!(!browser.crypt().available());
        assert_eq!(browser.start_session(), None);
        // against a stand-in site, signed in from the start
        let site = test_run_with(&[("TURBODL_INSTAGRAM_SITE", "http://127.0.0.1:9")]);
        assert!(!site.crypt().available());
        assert_eq!(
            site.start_session(),
            Some(vec![super::super::demo::demo_cookie()])
        );
        // the demo, signed in unless asked not to be
        let demo = test_run_with(&[("TURBODL_INSTAGRAM_DEMO_BASE", "http://127.0.0.1:9")]);
        assert!(!demo.crypt().available());
        assert!(demo.start_session().is_some());
        let signed_out = test_run_with(&[
            ("TURBODL_INSTAGRAM_DEMO_BASE", "http://127.0.0.1:9"),
            ("TURBODL_INSTAGRAM_DEMO_SIGNED_OUT", "1"),
        ]);
        assert_eq!(signed_out.start_session(), None);
        // an empty value is none
        let empty = test_run_with(&[("TURBODL_INSTAGRAM_DEMO_BASE", "")]);
        assert_eq!(empty.start_session(), None);
    }
}
