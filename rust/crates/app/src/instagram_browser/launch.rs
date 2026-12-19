//! Starting Chrome or Edge with a fresh temporary profile and attaching to it over the DevTools protocol; tearing it
//! down so that neither the browser nor its profile outlives the page.
//!
//! The browser is started through `core::media::process::spawn_tool_tied`: on Windows it goes into a Job Object
//! that kills every process of the browser when TurboDL closes it or exits (crashes included); on Unix it leads its
//! own process group, and on Linux it also gets SIGKILL when TurboDL dies. What a crash still leaves (the profile
//! folder; on macOS the browser too) is cleared by `sweep_profiles` at the next start. chromiumoxide's own launcher
//! isn't used: it passes `--enable-automation` (the page sees `navigator.webdriver`, the window shows an infobar) and
//! hands the process over only after the browser has started its helpers.
//!
//! Accepted exposure: the DevTools protocol is reached over `--remote-debugging-port=0`, a random port on
//! 127.0.0.1 open while the browser runs (its number is also in the profile's `DevToolsActivePort`). Any local
//! process, another user's on a shared machine included, could attach meanwhile and read the page's cookies, the
//! Instagram session among them. `--remote-debugging-pipe` would avoid that, but chromiumoxide 0.9 connects only to
//! a WebSocket address (`Connection::connect` takes a `ws://` URL; it has no pipe transport), so the port stays: it
//! is local only, open only while a hidden page or the sign-in window runs, and reaches a throwaway profile.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chromiumoxide::Browser;
use chromiumoxide::handler::HandlerConfig;
use futures_util::StreamExt;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use turbodl_core::media::process::{ToolProcess, spawn_tool_tied};

/// How long the browser may take to start listening (about 1 s as a rule): shorter than the finder's 12 s, so a
/// browser that never starts reaches the user as such. The app's limit; tests may give a longer one.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a killed browser is waited for before its profile is removed.
const EXIT_WAIT: Duration = Duration::from_secs(5);
/// How long removing the profile is retried (Windows keeps a dead browser's files locked for a moment, longer under
/// load).
const REMOVE_WAIT: Duration = Duration::from_secs(10);

/// The name every temporary profile folder starts with.
pub(crate) const PROFILE_PREFIX: &str = "turbodl-browser-";

/// How the browser is started.
pub(crate) struct Launch<'a> {
    pub executable: &'a Path,
    /// Headless (new mode), or a window the user sees.
    pub headless: bool,
    pub window: (u32, u32),
    /// Visible only: the page the window opens on, in an app window (no tabs, no address bar).
    pub app: Option<&'a str>,
    /// Whether the pages use the browser's cache.
    pub cache: bool,
    /// The folder the temporary profile is made in (made when missing).
    pub profiles: &'a Path,
    /// Counts the browser from its profile's making to its removal.
    pub running: &'a RunningBrowsers,
    /// How long it may take to open its DevTools port: [`START_TIMEOUT`] in the app.
    pub start_limit: Duration,
}

/// How many browsers started here are running or still being torn down, from the making of their profile folder
/// to its removal (clones count together). The quit waits for none to be left (for a while: see `AppCore`'s
/// shutdown), so a teardown under way on a blocking thread isn't cut short when the runtime goes.
#[derive(Clone)]
pub struct RunningBrowsers(Arc<watch::Sender<usize>>);

impl Default for RunningBrowsers {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }
}

impl RunningBrowsers {
    /// Counts one browser until the returned guard is dropped.
    pub fn count(&self) -> Counted {
        self.0.send_modify(|n| *n += 1);
        Counted(self.0.clone())
    }

    /// How many are counted now.
    pub fn now(&self) -> usize {
        *self.0.borrow()
    }

    /// Resolves once none is counted.
    pub fn none_left(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut count = self.0.subscribe();
        async move {
            let _ = count.wait_for(|n| *n == 0).await;
        }
    }
}

/// One browser counted by [`RunningBrowsers`] until this is dropped.
pub struct Counted(Arc<watch::Sender<usize>>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// A running browser with its own temporary profile. Dropping it kills the browser (and every process it started)
/// and removes the profile, and blocks while it does: up to `EXIT_WAIT` + `REMOVE_WAIT` (15 s) in the worst case,
/// usually a few hundred milliseconds. Never drop it on the UI thread or a runtime's worker: `launch` hands it over
/// in an [`OffThread`], and `CdpPage::close_async` drops it on a blocking thread.
pub(crate) struct Chrome {
    pub browser: Browser,
    process: ToolProcess,
    profile: PathBuf,
    /// Cancelled once the DevTools connection is gone (the browser closed or crashed).
    gone: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    /// Let go once the profile is removed (fields drop after `drop`).
    _counted: Counted,
}

impl Chrome {
    pub fn pid(&self) -> Option<u32> {
        self.process.child.id()
    }

    pub fn profile(&self) -> &Path {
        &self.profile
    }

    /// Cancelled once the browser's DevTools connection is gone.
    pub fn gone(&self) -> CancellationToken {
        self.gone.clone()
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.process.kill_tree();
        let deadline = Instant::now() + EXIT_WAIT;
        while matches!(self.process.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        remove_profile(&self.profile);
    }
}

/// Removes a profile folder, retrying while a dead browser's files are still locked.
fn remove_profile(dir: &Path) {
    let deadline = Instant::now() + REMOVE_WAIT;
    loop {
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => return,
        }
    }
}

/// The browser's switches: a fresh profile, nothing of the user's, no extensions, sync, first-run pages or
/// automation marks; muted; every permission prompt denied.
fn arguments(o: &Launch, profile: &Path) -> Vec<String> {
    let mut args = vec![
        "--remote-debugging-port=0".to_string(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-extensions".into(),
        "--disable-component-extensions-with-background-pages".into(),
        "--disable-background-networking".into(),
        "--disable-sync".into(),
        "--disable-default-apps".into(),
        "--disable-breakpad".into(),
        "--disable-features=Translate,MediaRouter,OptimizationHints".into(),
        "--metrics-recording-only".into(),
        "--password-store=basic".into(),
        "--use-mock-keychain".into(),
        // with a DevTools port open, the page would see `navigator.webdriver` (also in the visible window)
        "--disable-blink-features=AutomationControlled".into(),
        "--mute-audio".into(),
        "--deny-permission-prompts".into(),
        "--disable-notifications".into(),
        // the hidden page keeps working while nothing shows it (TS `backgroundThrottling: false`)
        "--disable-background-timer-throttling".into(),
        "--disable-renderer-backgrounding".into(),
        "--disable-backgrounding-occluded-windows".into(),
        format!("--window-size={},{}", o.window.0, o.window.1),
    ];
    if o.headless {
        args.push("--headless=new".into());
        args.push("--hide-scrollbars".into());
        args.push("about:blank".into());
    } else {
        args.push(format!("--app={}", o.app.unwrap_or("about:blank")));
    }
    args
}

/// The DevTools address the browser prints once it listens.
async fn devtools_address(
    stderr: impl AsyncRead + Unpin,
) -> Option<(String, impl AsyncRead + Unpin)> {
    let mut lines = BufReader::new(stderr);
    let mut line = String::new();
    loop {
        line.clear();
        if lines.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        if let Some(at) = line.find("ws://") {
            let address = line[at..].trim().to_string();
            return Some((address, lines));
        }
    }
}

/// Reads a pipe to its end, so a talkative browser never blocks on a full one.
fn drain(reader: Option<impl AsyncRead + Unpin + Send + 'static>) -> Option<JoinHandle<()>> {
    let mut reader = reader?;
    Some(tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        while matches!(reader.read(&mut buf).await, Ok(n) if n > 0) {}
    }))
}

/// A profile folder removed when dropped (its count let go after), until the started browser takes them over.
struct Pending {
    dir: Option<PathBuf>,
    counted: Option<Counted>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            remove_profile(&dir);
        }
    }
}

/// Holds what is slow to drop (a browser to kill and wait for, its profile to remove) and drops it on a blocking
/// thread when a runtime is around, never on a runtime's worker; outside a runtime it drops where it is. `take`
/// hands it back to be kept.
pub(crate) struct OffThread<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> OffThread<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Some(value))
    }

    pub(crate) fn take(mut self) -> T {
        self.0.take().expect("taken once")
    }
}

impl<T: Send + 'static> std::ops::Deref for OffThread<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("not taken")
    }
}

impl<T: Send + 'static> Drop for OffThread<T> {
    fn drop(&mut self) {
        let Some(value) = self.0.take() else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(move || drop(value));
            }
            Err(_) => drop(value),
        }
    }
}

/// Starts the browser with a fresh temporary profile and attaches to it. Called from async code only (a runtime
/// worker): on Linux the browser's parent-death signal follows the thread that started it, and a `spawn_blocking`
/// thread may end while the browser runs (T10: keep page loads and sign-ins on tasks, never inside
/// `spawn_blocking`). The profile is removed again when this
/// fails or is dropped before it is done (the browser, if it started, is killed first), off the runtime's workers.
/// The browser comes in an [`OffThread`]: dropped, it is torn down on a blocking thread; counted in `o.running`
/// until its profile is removed.
pub(crate) async fn launch(o: &Launch<'_>) -> Result<OffThread<Chrome>, String> {
    // never while the start sweep looks for browsers to kill and profiles to remove
    super::sweep::START_SWEEP.passed().await;
    let failed = |e: std::io::Error| format!("Couldn't make a browser profile: {e}");
    std::fs::create_dir_all(o.profiles).map_err(failed)?;
    let counted = o.running.count();
    let profile = tempfile::Builder::new()
        .prefix(PROFILE_PREFIX)
        .tempdir_in(o.profiles)
        .map_err(failed)?
        .keep();
    let pending = OffThread::new(Pending {
        dir: Some(profile.clone()),
        counted: Some(counted),
    });
    let (browser, process, gone, tasks) = start(o, &profile).await?;
    let mut pending = pending.take();
    pending.dir = None;
    let counted = pending.counted.take().expect("counted until taken over");
    Ok(OffThread::new(Chrome {
        browser,
        process,
        profile,
        gone,
        tasks,
        _counted: counted,
    }))
}

/// How the connection drives each page: certificates checked as any browser checks them (chromiumoxide's default
/// would tell every page to ignore certificate errors), the window's own size, the cache as asked.
fn handler_config(cache: bool) -> HandlerConfig {
    HandlerConfig {
        ignore_https_errors: false,
        viewport: None,
        cache_enabled: cache,
        ..HandlerConfig::default()
    }
}

type Started = (Browser, ToolProcess, CancellationToken, Vec<JoinHandle<()>>);

async fn start(o: &Launch<'_>, profile: &Path) -> Result<Started, String> {
    let failed = |e: &dyn std::fmt::Display| format!("Couldn't start the browser: {e}");
    let mut process =
        spawn_tool_tied(o.executable, arguments(o, profile), &[], None).map_err(|e| failed(&e))?;
    let stderr = process.child.stderr.take();
    let mut tasks: Vec<JoinHandle<()>> = drain(process.child.stdout.take()).into_iter().collect();
    let listening = match stderr {
        Some(stderr) => tokio::time::timeout(o.start_limit, devtools_address(stderr))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let Some((address, rest)) = listening else {
        tasks.iter().for_each(JoinHandle::abort);
        process.kill_tree();
        let _ = tokio::time::timeout(EXIT_WAIT, process.child.wait()).await;
        return Err(failed(&"it didn't open its DevTools port"));
    };
    tasks.extend(drain(Some(rest)));
    let config = handler_config(o.cache);
    let (browser, mut handler) = match Browser::connect_with_config(address, config).await {
        Ok(connected) => connected,
        Err(e) => {
            tasks.iter().for_each(JoinHandle::abort);
            process.kill_tree();
            let _ = tokio::time::timeout(EXIT_WAIT, process.child.wait()).await;
            return Err(failed(&e));
        }
    };
    let gone = CancellationToken::new();
    let on_gone = gone.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(event) = handler.next().await {
            if event.is_err() {
                break;
            }
        }
        on_gone.cancel();
    }));
    Ok((browser, process, gone, tasks))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Says on which thread it was dropped.
    struct Probe(std::sync::mpsc::Sender<std::thread::ThreadId>);

    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.0.send(std::thread::current().id());
        }
    }

    #[test]
    fn a_slow_drop_leaves_the_runtimes_threads_alone() {
        let (tx, rx) = std::sync::mpsc::channel();
        // outside a runtime: dropped where it is
        drop(OffThread::new(Probe(tx.clone())));
        assert_eq!(rx.recv().unwrap(), std::thread::current().id());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let worker = runtime.block_on(async {
            drop(OffThread::new(Probe(tx.clone())));
            std::thread::current().id()
        });
        let dropped_on = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(dropped_on, worker);
        // taken out, it is the caller's to drop
        let kept = runtime.block_on(async {
            let probe = OffThread::new(Probe(tx)).take();
            drop(probe);
            std::thread::current().id()
        });
        assert_eq!(rx.recv().unwrap(), kept);
    }

    /// A launch that fails after making its profile (no browser at that path) removes the profile off the
    /// runtime's workers and lets go of its count once the profile is gone.
    #[test]
    fn a_failed_launch_removes_its_profile_and_is_counted_until_then() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let running = RunningBrowsers::default();
        let missing = dir.path().join("no-such-browser.exe");
        runtime.block_on(async {
            let launched = launch(&Launch {
                executable: &missing,
                headless: true,
                window: (800, 600),
                app: None,
                cache: false,
                profiles: dir.path(),
                running: &running,
                start_limit: START_TIMEOUT,
            })
            .await;
            assert!(launched.is_err());
            tokio::time::timeout(Duration::from_secs(20), running.none_left())
                .await
                .expect("the failed launch's profile was never removed");
        });
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(running.now(), 0);
    }

    #[test]
    fn counts_each_browser_until_its_guard_goes() {
        let running = RunningBrowsers::default();
        let other = running.clone();
        let (a, b) = (running.count(), other.count());
        assert_eq!(running.now(), 2);
        drop(a);
        assert_eq!(other.now(), 1);
        drop(b);
        assert_eq!(running.now(), 0);
    }

    #[test]
    fn pages_never_ignore_certificate_errors() {
        for cache in [true, false] {
            let config = handler_config(cache);
            assert!(!config.ignore_https_errors);
            assert!(config.viewport.is_none());
            assert_eq!(config.cache_enabled, cache);
            assert!(!config.request_intercept);
        }
    }
}
