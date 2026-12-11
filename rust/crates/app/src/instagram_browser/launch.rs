//! Starting Chrome or Edge with a fresh temporary profile and attaching to it over the DevTools protocol; tearing it
//! down so that neither the browser nor its profile outlives the page.
//!
//! The browser is started through `core::media::process::spawn_tool_tied`: on Windows it goes into a Job Object
//! that kills every process of the browser when TurboDL closes it or exits (crashes included); on Unix it leads its
//! own process group, and on Linux it also gets SIGKILL when TurboDL dies. What a crash still leaves (the profile
//! folder; on macOS the browser too) is cleared by `sweep_profiles` at the next start. chromiumoxide's own launcher isn't used: it passes `--enable-automation` (the page sees
//! `navigator.webdriver`, the window shows an infobar) and hands the process over only after the browser has started
//! its helpers.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chromiumoxide::Browser;
use chromiumoxide::handler::HandlerConfig;
use futures_util::StreamExt;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use turbodl_core::media::process::{ToolProcess, spawn_tool_tied};

/// How long the browser may take to start listening (about 1 s as a rule): shorter than the finder's 12 s, so a
/// browser that never starts reaches the user as such.
const START_TIMEOUT: Duration = Duration::from_secs(10);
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
}

/// A running browser with its own temporary profile. Dropping it kills the browser (and every process it started)
/// and removes the profile, and blocks while it does: up to `EXIT_WAIT` + `REMOVE_WAIT` (15 s) in the worst case,
/// usually a few hundred milliseconds. Never drop it on the UI thread; from async code, `CdpPage::close_async` does
/// the same on a blocking thread.
pub(crate) struct Chrome {
    pub browser: Browser,
    process: ToolProcess,
    profile: PathBuf,
    /// Cancelled once the DevTools connection is gone (the browser closed or crashed).
    gone: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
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

/// A profile folder removed when dropped, until the started browser takes it over.
struct Pending(Option<PathBuf>);

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            remove_profile(&dir);
        }
    }
}

/// Starts the browser with a fresh temporary profile and attaches to it. Called from async code only (a runtime
/// worker): on Linux the browser's parent-death signal follows the thread that started it, and a `spawn_blocking`
/// thread may end while the browser runs (T10: keep page loads and sign-ins on tasks, never inside
/// `spawn_blocking`). The profile is removed again when this
/// fails or is dropped before it is done (the browser, if it started, is killed first).
pub(crate) async fn launch(o: &Launch<'_>) -> Result<Chrome, String> {
    // never while the start sweep looks for browsers to kill and profiles to remove
    super::sweep::START_SWEEP.passed().await;
    let failed = |e: std::io::Error| format!("Couldn't make a browser profile: {e}");
    std::fs::create_dir_all(o.profiles).map_err(failed)?;
    let profile = tempfile::Builder::new()
        .prefix(PROFILE_PREFIX)
        .tempdir_in(o.profiles)
        .map_err(failed)?
        .keep();
    let mut pending = Pending(Some(profile.clone()));
    let (browser, process, gone, tasks) = start(o, &profile).await?;
    pending.0 = None;
    Ok(Chrome {
        browser,
        process,
        profile,
        gone,
        tasks,
    })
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
        Some(stderr) => tokio::time::timeout(START_TIMEOUT, devtools_address(stderr))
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
