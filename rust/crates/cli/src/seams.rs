//! What the command takes from the process it runs in, so tests can stand in for it (TS `CliIo`): the clock, Ctrl+C,
//! starting the app and reading a secret.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use turbodl_core::api::ApiLaunch;

use crate::secret::SecretError;

/// Starts the app from `api.json`'s `launch`, detached; an `io::ErrorKind::NotFound` means its program is gone.
pub type Spawn = dyn Fn(&ApiLaunch) -> io::Result<()> + Send + Sync;

/// Reads a text file (UTF-8).
pub type ReadFile = dyn Fn(&std::path::Path) -> io::Result<String> + Send + Sync;

/// Reads a secret (TS `CliIo.readSecret`): on a terminal it asks with the prompt on stderr and reads a line without
/// echoing it; piped, it reads stdin to its end. [`SecretError::Interrupted`] on Ctrl+C while typing.
pub type ReadSecret = dyn Fn(&str) -> BoxFuture<'static, Result<String, SecretError>> + Send + Sync;

/// The command's clock.
pub trait Clock: Send + Sync {
    /// Milliseconds; only differences count.
    fn now(&self) -> u64;
    /// Milliseconds since 1970 by the system's clock: what the app's own times (a pairing code's end) compare with.
    fn epoch_ms(&self) -> i64;
    /// Waits `ms`.
    fn sleep(&self, ms: u64) -> BoxFuture<'static, ()>;
}

/// The real clock: time since it was made, which a change of the system's clock doesn't move.
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn epoch_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            })
    }

    fn sleep(&self, ms: u64) -> BoxFuture<'static, ()> {
        tokio::time::sleep(Duration::from_millis(ms)).boxed()
    }
}

type Handler = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Handlers {
    next: u64,
    list: Vec<(u64, Handler)>,
}

/// Ctrl+C: the presses go to whoever listens now (TS `onInterrupt`).
#[derive(Clone, Default)]
pub struct Interrupts(Arc<Mutex<Handlers>>);

/// Listens to Ctrl+C until dropped.
pub struct Listening {
    interrupts: Interrupts,
    key: u64,
}

impl Interrupts {
    fn handlers(&self) -> std::sync::MutexGuard<'_, Handlers> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Calls `handler` on every press until the returned guard is dropped.
    pub fn on(&self, handler: impl Fn() + Send + Sync + 'static) -> Listening {
        let mut handlers = self.handlers();
        let key = handlers.next;
        handlers.next += 1;
        handlers.list.push((key, Arc::new(handler)));
        Listening {
            interrupts: self.clone(),
            key,
        }
    }

    /// A press: every listener is told. False when nobody listens (the process then stops at once).
    pub fn press(&self) -> bool {
        let handlers: Vec<Handler> = self
            .handlers()
            .list
            .iter()
            .map(|(_, h)| h.clone())
            .collect();
        for handler in &handlers {
            handler();
        }
        !handlers.is_empty()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.interrupts
            .handlers()
            .list
            .retain(|(key, _)| *key != self.key);
    }
}
