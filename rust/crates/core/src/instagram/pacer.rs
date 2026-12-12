//! One pace for every request the account makes to Instagram (TS `pacer.ts`).

use std::error::Error;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::saved::{SavedError, SavedErrorKind};

/// ms between requests Instagram sees from the account: saved feeds and profile pages, the grids' and backups' alike.
const GAP: u64 = 1500;
/// ms nothing is asked after Instagram asked to slow down.
const HOLD: u64 = 2 * 60_000;

pub const SLOW_DOWN: &str = "Instagram asked TurboDL to slow down. Try again in a few minutes.";

/// The pacer's time: a clock in ms and a wait, both replaceable in tests.
#[async_trait]
pub trait PaceClock: Send + Sync {
    fn now(&self) -> u64;
    /// Waits `ms`, or until `cancel` fires.
    async fn wait(&self, ms: u64, cancel: Option<&CancellationToken>);
}

/// Tokio's clock (so tests can pause it), counted from when it was made.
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

#[async_trait]
impl PaceClock for SystemClock {
    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    async fn wait(&self, ms: u64, cancel: Option<&CancellationToken>) {
        let sleep = tokio::time::sleep(std::time::Duration::from_millis(ms));
        match cancel {
            Some(token) => {
                tokio::select! {
                    () = sleep => {}
                    () = token.cancelled() => {}
                }
            }
            None => sleep.await,
        }
    }
}

/// An error that tells whether Instagram asked to slow down: that error holds every request.
pub trait AsksToSlowDown {
    fn asks_to_slow_down(&self) -> bool;
}

impl AsksToSlowDown for SavedError {
    fn asks_to_slow_down(&self) -> bool {
        self.kind == SavedErrorKind::RateLimited
    }
}

/// A client's error (`saved_client::ClientError`): a slow-down when it is a `SavedError` saying so (the TS
/// `instanceof SavedError`).
impl AsksToSlowDown for Box<dyn Error + Send + Sync> {
    fn asks_to_slow_down(&self) -> bool {
        self.downcast_ref::<SavedError>()
            .is_some_and(AsksToSlowDown::asks_to_slow_down)
    }
}

#[derive(Default)]
struct Slots {
    next_at: u64,
    held_until: u64,
}

/// One pace for the whole account: every request gets its own slot 1.5 s after the one before, and Instagram asking
/// to slow down holds every request for 2 minutes, whichever screen or backup asks.
pub struct InstagramPacer {
    clock: Arc<dyn PaceClock>,
    slots: Mutex<Slots>,
}

impl InstagramPacer {
    pub fn new(clock: Arc<dyn PaceClock>) -> Self {
        Self {
            clock,
            slots: Mutex::new(Slots::default()),
        }
    }

    /// On Tokio's clock.
    pub fn system() -> Self {
        Self::new(Arc::new(SystemClock::new()))
    }

    /// The slots, also after a panic while they were held (nothing under the lock leaves them half-written).
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the next slot and waits for it (or until `cancel` fires).
    pub async fn pace(&self, cancel: Option<&CancellationToken>) {
        let now = self.clock.now();
        let wait = {
            let mut slots = self.slots();
            let at = now.max(slots.next_at);
            slots.next_at = at + GAP;
            at - now
        };
        if wait > 0 {
            self.clock.wait(wait, cancel).await;
        }
    }

    /// A request to Instagram; its "slow down" holds every other one.
    pub async fn ask<T, E: AsksToSlowDown>(
        &self,
        request: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let result = request.await;
        if let Err(err) = &result
            && err.asks_to_slow_down()
        {
            self.hold();
        }
        result
    }

    /// Holds every request for 2 minutes from now, as Instagram asking to slow down does (its login wall, say).
    pub fn hold(&self) {
        let now = self.clock.now();
        self.slots().held_until = now + HOLD;
    }

    pub fn held(&self) -> bool {
        let now = self.clock.now();
        now < self.slots().held_until
    }
}

/// A failed page for a grid: signed out, slow down, or the reason in words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FailedPage {
    SignedOut,
    RateLimited,
    Failed { message: String },
}

pub fn failed_page(err: &(dyn Error + 'static)) -> FailedPage {
    match err.downcast_ref::<SavedError>().map(|e| e.kind) {
        Some(SavedErrorKind::SignedOut) => FailedPage::SignedOut,
        Some(SavedErrorKind::RateLimited) => FailedPage::RateLimited,
        _ => FailedPage::Failed {
            message: failure_text(err),
        },
    }
}

pub fn failure_text(err: &(dyn Error + 'static)) -> String {
    match err.downcast_ref::<SavedError>() {
        Some(saved) if saved.kind == SavedErrorKind::Http => saved.to_string(),
        Some(_) => "Instagram's answer couldn't be read.".to_string(),
        None => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lock poisoned by a thread that panicked while holding it is used as it was, as every other lock of the
    /// Instagram services is.
    #[tokio::test(start_paused = true)]
    async fn keeps_pacing_after_a_panic_while_its_slots_were_held() {
        let pacer = Arc::new(InstagramPacer::system());
        let poisoner = pacer.clone();
        let _ = std::thread::spawn(move || {
            let _slots = poisoner.slots.lock().unwrap();
            panic!("poisoned on purpose");
        })
        .join();
        assert!(pacer.slots.is_poisoned());
        assert!(!pacer.held());
        pacer.pace(None).await;
        pacer.hold();
        assert!(pacer.held());
    }
}
