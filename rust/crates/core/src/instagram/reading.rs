//! What the page readers (finder, collections, profile and tagged feeds) share: a wait with a deadline and a way to
//! call it off (TS `within` in `finder.ts`), the page's load started without waiting for it, closing a page on every
//! path, and a load run once for every caller.
//!
//! Time is Tokio's, so tests run on a paused clock.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::backup::SourceError;
use super::driver::PageDriver;
use super::saved::SavedError;

/// What a page held when nothing readable was on it, for a debug dump: its address and its documents.
pub type Report = Arc<dyn Fn(&str, &[String]) + Send + Sync>;

/// What `work` gives, or `None` when `deadline` passes or `cancel` fires first (no deadline: only `cancel` ends
/// the wait early). Already called off: `None` without starting `work`.
pub async fn within<T>(
    work: impl Future<Output = T>,
    deadline: Option<Instant>,
    cancel: Option<&CancellationToken>,
) -> Option<T> {
    if is_cancelled(cancel) {
        return None;
    }
    let called_off = async {
        match cancel {
            Some(token) => token.cancelled().await,
            None => std::future::pending().await,
        }
    };
    let timer = async {
        match deadline {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        // work that is done wins over a deadline that passed meanwhile, as a settled promise does over a timer
        biased;
        value = work => Some(value),
        () = called_off => None,
        () = timer => None,
    }
}

pub fn is_cancelled(cancel: Option<&CancellationToken>) -> bool {
    cancel.is_some_and(CancellationToken::is_cancelled)
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// `ms` from now.
pub fn after(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

/// Why a page couldn't be opened, once its load has failed (no browser, it didn't start, no page): set at most once,
/// with the driver's message for the user.
pub type LoadFailure = Arc<OnceLock<String>>;

/// Starts loading `url` in `page` and doesn't wait for it (a load may never end: the readers look at the page while
/// it loads). The answer holds the load's message once it has failed.
///
/// The load runs on a runtime task of its own, never on the reader's thread nor a blocking one (on Linux the browser
/// it starts dies with the thread that started it). The reader yields once so the load begins before its first look,
/// as the TS call starts it at once.
pub async fn start_load<D: PageDriver + ?Sized + 'static>(
    page: Arc<D>,
    url: String,
) -> LoadFailure {
    let failed = LoadFailure::default();
    let failure = failed.clone();
    tokio::spawn(async move {
        if let Err(message) = page.load(&url).await {
            let _ = failure.set(message);
        }
    });
    tokio::task::yield_now().await;
    failed
}

/// Why the page couldn't be opened, read once the looks are over: the reader yields first, so a load that ended
/// during the last look has recorded why (as the TS `.catch` runs before the next check).
pub async fn failed_at_last(failed: &LoadFailure) -> Option<String> {
    tokio::task::yield_now().await;
    failed.get().cloned()
}

/// Closes a page when dropped, however the reading ends (done, or dropped midway). A page's close may block (a
/// browser killed, its profile removed): inside a runtime it goes to a blocking thread and nobody waits for it, so
/// an outcome or a cancel is never held up by the teardown; outside one it closes here.
pub struct Closing {
    page: Option<Arc<dyn PageDriver>>,
}

impl Closing {
    pub fn new(page: Arc<dyn PageDriver>) -> Self {
        Self { page: Some(page) }
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        let Some(page) = self.page.take() else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(move || page.close());
            }
            Err(_) => page.close(),
        }
    }
}

type Loading<T> = Shared<BoxFuture<'static, T>>;

/// A load run once for every caller (TS: a kept promise, dropped again when it fails). Callers that come while it
/// runs share its outcome; a failed load may be tried again by the next caller.
pub struct LoadOnce<T: Clone> {
    slot: Mutex<Option<Loading<T>>>,
}

impl<T: Clone> Default for LoadOnce<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new(None),
        }
    }
}

impl<V: Clone, E: Clone> LoadOnce<Result<V, E>> {
    /// The load's outcome; `start` makes the load when none ran yet or the last one failed.
    pub async fn get(
        &self,
        start: impl FnOnce() -> BoxFuture<'static, Result<V, E>>,
    ) -> Result<V, E> {
        let loading = {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            slot.get_or_insert_with(|| start().shared()).clone()
        };
        // the clone is polled to its end; the kept original stays comparable (`Shared::ptr_eq` is false once polled
        // to completion)
        let outcome = loading.clone().await;
        if outcome.is_err() {
            // a failed load may be tried again
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|kept| kept.ptr_eq(&loading)) {
                *slot = None;
            }
        }
        outcome
    }
}

/// Why a first load failed: Instagram's answer (signed out, nothing readable), or no page at all (no browser, say),
/// with the reason for the user. Cloned for every caller of a shared load; given out as a [`SourceError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoadError {
    Saved(SavedError),
    Failed(String),
}

impl LoadError {
    /// A `SavedError` boxed as it is (so `failed_page`/`push_back` find it), a reason as its text.
    pub(crate) fn into_source(self) -> SourceError {
        match self {
            Self::Saved(e) => Box::new(e),
            Self::Failed(message) => message.into(),
        }
    }
}

impl From<SavedError> for LoadError {
    fn from(e: SavedError) -> Self {
        Self::Saved(e)
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Saved(e) => e.fmt(f),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn gives_what_the_work_gives_in_time() {
        assert_eq!(within(async { 5 }, Some(after(10)), None).await, Some(5));
        assert_eq!(within(async { 5 }, None, None).await, Some(5));
    }

    #[tokio::test(start_paused = true)]
    async fn gives_nothing_once_the_deadline_passes() {
        let started = Instant::now();
        assert_eq!(
            within(std::future::pending::<()>(), Some(after(30)), None).await,
            None
        );
        assert_eq!(started.elapsed(), Duration::from_millis(30));
    }

    #[tokio::test(start_paused = true)]
    async fn work_done_wins_over_a_deadline_already_passed() {
        assert_eq!(
            within(
                async { 1 },
                Some(Instant::now() - Duration::from_millis(5)),
                None
            )
            .await,
            Some(1)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gives_nothing_when_called_off_and_doesnt_start_once_called_off() {
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        tokio::spawn(async move {
            sleep(20).await;
            token.cancel();
        });
        let started = Instant::now();
        assert_eq!(
            within(std::future::pending::<()>(), None, Some(&cancel)).await,
            None
        );
        assert_eq!(started.elapsed(), Duration::from_millis(20));
        let ran = std::sync::atomic::AtomicBool::new(false);
        let work = async { ran.store(true, std::sync::atomic::Ordering::SeqCst) };
        assert_eq!(within(work, None, Some(&cancel)).await, None);
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn shares_one_load_and_tries_a_failed_one_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let once: LoadOnce<Result<usize, String>> = LoadOnce::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let start = |fail: bool| {
            let runs = runs.clone();
            move || {
                async move {
                    sleep(10).await;
                    let n = runs.fetch_add(1, Ordering::SeqCst) + 1;
                    if fail {
                        Err(format!("failed {n}"))
                    } else {
                        Ok(n)
                    }
                }
                .boxed()
            }
        };
        let (a, b) = tokio::join!(once.get(start(true)), once.get(start(true)));
        assert_eq!((a, b), (Err("failed 1".into()), Err("failed 1".into())));
        assert_eq!(once.get(start(false)).await, Ok(2));
        assert_eq!(once.get(start(true)).await, Ok(2));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }
}
