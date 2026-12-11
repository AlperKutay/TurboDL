//! What the page readers (finder, collections, profile and tagged feeds) share: a wait with a deadline and a way to
//! call it off (TS `within` in `finder.ts`), the page's load started without waiting for it, closing a page on every
//! path, and a load run once for every caller.
//!
//! Time is Tokio's, so tests run on a paused clock.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::driver::PageDriver;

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

/// Starts loading `url` in `page` and doesn't wait for it (a load may never end: the readers look at the page while
/// it loads). The flag turns true once the load has failed (no page could be opened).
///
/// The load runs on a runtime task of its own, never on the reader's thread nor a blocking one (on Linux the browser
/// it starts dies with the thread that started it). The reader yields once so the load begins before its first look,
/// as the TS call starts it at once.
pub async fn start_load<D: PageDriver + ?Sized + 'static>(
    page: Arc<D>,
    url: String,
) -> Arc<AtomicBool> {
    let failed = Arc::new(AtomicBool::new(false));
    let flag = failed.clone();
    tokio::spawn(async move {
        if page.load(&url).await.is_err() {
            flag.store(true, Ordering::SeqCst);
        }
    });
    tokio::task::yield_now().await;
    failed
}

/// Closes a page however the reading ends: `close` when it ends, or on drop when the reading is dropped midway. A
/// page's close may block (a browser killed, its profile removed), so it runs on a blocking thread.
pub struct Closing {
    page: Option<Arc<dyn PageDriver>>,
}

impl Closing {
    pub fn new(page: Arc<dyn PageDriver>) -> Self {
        Self { page: Some(page) }
    }

    /// Closes the page; done once it is closed.
    pub async fn close(mut self) {
        if let Some(page) = self.page.take() {
            let closing = page.clone();
            if tokio::task::spawn_blocking(move || closing.close())
                .await
                .is_err()
            {
                // the runtime is going away: close it here
                page.close();
            }
        }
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
        let ran = AtomicBool::new(false);
        let work = async { ran.store(true, Ordering::SeqCst) };
        assert_eq!(within(work, None, Some(&cancel)).await, None);
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn shares_one_load_and_tries_a_failed_one_again() {
        use std::sync::atomic::AtomicUsize;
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
