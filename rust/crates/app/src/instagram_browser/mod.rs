//! Instagram's pages in the installed Chrome or Edge, driven over the DevTools protocol (TS `page.ts` and
//! `signin.ts`, which used Electron's own Chromium): hidden pages read headless, the sign-in page in a window the
//! user sees. Every browser started here gets a fresh temporary profile under the app's own
//! `<data dir>/browser-profiles` that is removed with it (and by `sweep_profiles` at the next start when TurboDL
//! was killed); the user's own browser profile is never touched.

mod cookies;
mod launch;
pub mod locate;
mod page;
mod signin;
mod sweep;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use turbodl_core::instagram::driver::{PageFactory, PagingMatcher, ProfileDriver, SignInWindow};
use turbodl_core::instagram::partition::is_instagram_address;
use turbodl_core::instagram::signed_out::{OperationIds, operation_ids};
use turbodl_core::model::BrowserCookie;
use url::Url;

pub use launch::{Counted, RunningBrowsers, START_TIMEOUT};
pub use page::CdpPage;
pub use signin::NO_WINDOW;
pub use sweep::{sweep_at_start, sweep_profiles};

/// Where the app's browsers keep their temporary profiles: `<data dir>/browser-profiles`.
pub fn profiles_root(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-profiles")
}

/// Where the pages may go: Instagram, and in end-to-end tests a stand-in for it (TS `allowTestSite`).
#[derive(Debug, Clone, Default)]
pub(crate) struct Site {
    /// The stand-in's origin (`http://127.0.0.1:<port>`).
    test: Option<Url>,
}

impl Site {
    #[cfg(test)]
    pub(crate) fn instagram() -> Self {
        Self::default()
    }

    pub(crate) fn with_test_site(address: Option<&str>) -> Self {
        Self {
            test: address.and_then(|a| Url::parse(a).ok()),
        }
    }

    /// Instagram's addresses (and the stand-in's).
    pub(crate) fn allowed(&self, address: &str) -> bool {
        if is_instagram_address(address) {
            return true;
        }
        let (Some(test), Ok(url)) = (&self.test, Url::parse(address)) else {
            return false;
        };
        url.origin() == test.origin()
    }

    /// A cookie domain of Instagram's (or of the stand-in's host): `instagram.com` or under it, a leading dot
    /// allowed.
    pub(crate) fn cookie_domain(&self, domain: &str) -> bool {
        let domain = domain.trim_start_matches('.').to_ascii_lowercase();
        domain == "instagram.com"
            || domain.ends_with(".instagram.com")
            || self
                .test
                .as_ref()
                .and_then(|t| t.host_str())
                .is_some_and(|host| host == domain)
    }

    /// The scheme a cookie of `host` is set with: the stand-in's own, https everywhere else.
    pub(crate) fn scheme_for(&self, host: &str) -> &str {
        match &self.test {
            Some(t) if t.host_str() == Some(host) => t.scheme(),
            _ => "https",
        }
    }

    /// Where pages are loaded from: Instagram or the stand-in.
    pub(crate) fn base(&self) -> String {
        match &self.test {
            Some(t) => t.origin().ascii_serialization(),
            None => "https://www.instagram.com".into(),
        }
    }
}

/// How the browser is found and run. There is no `Default`: the profiles' folder is always named (a test can't make
/// its browsers' profiles in the app's real data folder by forgetting it); [`Self::new`] fills in the rest.
pub struct BrowserOptions {
    /// The browser to run; the installed Chrome or Edge when unset.
    pub executable: Option<PathBuf>,
    /// End-to-end tests only: the origin of a stand-in for Instagram the pages may load too.
    pub test_site: Option<String>,
    /// Where the scanned signed-out query ids go (the app's one store unless a test brings its own).
    pub ids: &'static OperationIds,
    /// Where the temporary browser profiles are made: `profiles_root(<the app's data dir>)` in the app; tests bring
    /// a temp folder of their own.
    pub profiles: PathBuf,
    /// Tests only: the sign-in page in a headless browser instead of a window.
    pub headless_sign_in: bool,
    /// How long a browser may take to start: [`START_TIMEOUT`]; tests that start many at once on a loaded machine
    /// give it longer.
    pub start_limit: Duration,
}

impl BrowserOptions {
    /// The installed browser, Instagram alone, the app's query ids and a sign-in window, with the temporary
    /// profiles made in `profiles`.
    pub fn new(profiles: PathBuf) -> Self {
        Self {
            executable: None,
            test_site: None,
            ids: operation_ids(),
            profiles,
            headless_sign_in: false,
            start_limit: START_TIMEOUT,
        }
    }
}

/// What every page and sign-in window of one `CdpBrowser` share.
pub(crate) struct Shared {
    pub executable: Option<PathBuf>,
    pub site: Site,
    pub ids: &'static OperationIds,
    pub profiles: PathBuf,
    pub headless_sign_in: bool,
    pub start_limit: Duration,
    /// A page's scripts were fetched again for the signed-out queries' ids: once per `CdpBrowser`, so once per run
    /// as long as the app shares one `CdpBrowser` (TS: once per app run).
    pub rescanned: AtomicBool,
    /// Every browser started for it, counted until torn down.
    pub running: RunningBrowsers,
    /// The browser's user agent without what marks it as headless, once a page has run.
    pub user_agent: Mutex<Option<String>>,
}

impl Shared {
    /// The browser to run.
    pub(crate) fn executable(&self) -> Result<PathBuf, String> {
        executable_or_why(self.executable.clone(), locate::find_browser)
    }
}

/// The browser set, else the installed one, else why there is none ([`locate::NO_BROWSER`]).
fn executable_or_why(
    set: Option<PathBuf>,
    installed: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, String> {
    set.or_else(installed)
        .ok_or_else(|| locate::NO_BROWSER.to_string())
}

/// Opens hidden Instagram pages and the sign-in window in the installed Chrome or Edge. The app makes one per run
/// and shares it (clones share it too): the signed-out scripts' rescan and the user agent are kept per instance.
#[derive(Clone)]
pub struct CdpBrowser {
    shared: Arc<Shared>,
}

impl CdpBrowser {
    pub fn new(o: BrowserOptions) -> Self {
        Self {
            shared: Arc::new(Shared {
                executable: o.executable,
                site: Site::with_test_site(o.test_site.as_deref()),
                ids: o.ids,
                profiles: o.profiles,
                headless_sign_in: o.headless_sign_in,
                start_limit: o.start_limit,
                rescanned: AtomicBool::new(false),
                running: RunningBrowsers::default(),
                user_agent: Mutex::new(None),
            }),
        }
    }

    /// A hidden page, as `open` gives it but with its browser's process in view (for tests).
    pub fn page(&self, cookies: &[BrowserCookie], paging: PagingMatcher) -> CdpPage {
        CdpPage::new(self.shared.clone(), cookies.to_vec(), paging)
    }

    /// The user agent the pages send, for Instagram's CDN to see the same browser: known once a page has loaded,
    /// asked of a short-lived headless browser otherwise.
    pub async fn user_agent(&self) -> Result<String, String> {
        if let Some(agent) = self.known_user_agent() {
            return Ok(agent);
        }
        page::browser_agent(&self.shared).await
    }

    /// The browsers it started that are running or still being torn down (pages, sign-in windows, the agent's).
    pub fn running(&self) -> RunningBrowsers {
        self.shared.running.clone()
    }

    /// The user agent a page of this browser already sent, if one ran; never starts a browser.
    pub fn known_user_agent(&self) -> Option<String> {
        self.shared
            .user_agent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl PageFactory for CdpBrowser {
    fn open(&self, cookies: &[BrowserCookie], paging: PagingMatcher) -> Box<dyn ProfileDriver> {
        Box::new(self.page(cookies, paging))
    }
}

#[async_trait]
impl SignInWindow for CdpBrowser {
    async fn sign_in(
        &self,
        at: Option<&str>,
        cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String> {
        signin::sign_in(&self.shared, at, cookies).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_no_browser_is_installed_in_the_words_the_profile_service_knows() {
        assert_eq!(
            executable_or_why(None, || None),
            Err(turbodl_core::instagram::driver::NO_BROWSER.to_string())
        );
        let set = PathBuf::from("set-browser");
        assert_eq!(
            executable_or_why(Some(set.clone()), || Some(PathBuf::from("installed"))),
            Ok(set)
        );
        assert_eq!(
            executable_or_why(None, || Some(PathBuf::from("installed"))),
            Ok(PathBuf::from("installed"))
        );
    }

    #[test]
    fn only_instagram_is_allowed_unless_a_stand_in_is_set() {
        let site = Site::instagram();
        assert!(site.allowed("https://www.instagram.com/p/x/"));
        assert!(!site.allowed("http://127.0.0.1:5000/p/x/"));
        assert!(!site.allowed("https://example.com/"));
        let site = Site::with_test_site(Some("http://127.0.0.1:5000/"));
        assert!(site.allowed("http://127.0.0.1:5000/p/x/"));
        assert!(!site.allowed("http://127.0.0.1:5001/p/x/"));
        assert!(!site.allowed("http://localhost:5000/p/x/"));
        assert!(site.allowed("https://www.instagram.com/"));
        assert_eq!(site.base(), "http://127.0.0.1:5000");
        assert_eq!(Site::instagram().base(), "https://www.instagram.com");
    }

    #[test]
    fn cookies_of_instagram_and_of_the_stand_in_count() {
        let site = Site::with_test_site(Some("http://127.0.0.1:5000"));
        assert!(site.cookie_domain(".instagram.com"));
        assert!(site.cookie_domain("www.instagram.com"));
        assert!(site.cookie_domain("127.0.0.1"));
        assert!(!site.cookie_domain("example.com"));
        assert!(site.cookie_domain("instagram.com"));
        assert!(site.cookie_domain("i.Instagram.com"));
        assert!(!site.cookie_domain("evilinstagram.com"));
        assert!(!site.cookie_domain(".evilinstagram.com"));
        assert!(!site.cookie_domain("instagram.com.evil.example"));
        assert!(!Site::instagram().cookie_domain("127.0.0.1"));
    }
}
