//! What closes the profile service's pages away from the runtime's threads (a browser page's close may block a
//! while), and a guard that does what a dropped future leaves undone.

use std::sync::Arc;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::watch;

use super::profile_pages::ProfileSource;
use super::tagged_feed::TaggedSource;

/// Closes pages on the blocking threads (a browser page's close may block a while), counting those under way.
pub(crate) struct PageCloser {
    under_way: watch::Sender<usize>,
}

impl Default for PageCloser {
    fn default() -> Self {
        Self {
            under_way: watch::Sender::new(0),
        }
    }
}

/// Counts a close as done however it ends (a page whose close panics too).
struct Done(watch::Sender<usize>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

impl PageCloser {
    /// Starts `close` on a blocking thread (a thread of its own outside a runtime); the future ends with it, and
    /// dropping the future leaves it going.
    pub(crate) fn close(&self, close: impl FnOnce() + Send + 'static) -> BoxFuture<'static, ()> {
        self.under_way.send_modify(|n| *n += 1);
        let done = Done(self.under_way.clone());
        let run = move || {
            let _done = done;
            close();
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let closing = runtime.spawn_blocking(run);
                async move {
                    let _ = closing.await;
                }
                .boxed()
            }
            Err(_) => {
                let (closed, ended) = tokio::sync::oneshot::channel::<()>();
                std::thread::spawn(move || {
                    run();
                    let _ = closed.send(());
                });
                async move {
                    let _ = ended.await;
                }
                .boxed()
            }
        }
    }

    pub(crate) fn close_profile(&self, source: Arc<dyn ProfileSource>) -> BoxFuture<'static, ()> {
        self.close(move || source.close())
    }

    pub(crate) fn close_tagged(&self, source: Arc<dyn TaggedSource>) -> BoxFuture<'static, ()> {
        self.close(move || source.close())
    }

    /// Resolves once no close is under way.
    pub(crate) fn all_closed(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut count = self.under_way.subscribe();
        async move {
            let _ = count.wait_for(|n| *n == 0).await;
        }
    }
}

/// Runs its closure when dropped, unless disarmed: what a dropped future (the TS has none) leaves to be done, as a
/// page to close.
pub(crate) struct OnDrop(Option<Box<dyn FnOnce() + Send>>);

impl OnDrop {
    pub(crate) fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(f)))
    }

    pub(crate) fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for OnDrop {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}
