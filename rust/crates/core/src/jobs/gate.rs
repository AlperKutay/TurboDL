//! A few places shared in arrival order (TS `jobs/gate.ts`): the web jobs hold one while they probe a link and ask
//! yt-dlp or a stream's playlist about it.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// At most `size` holders at once; the others wait for a place in arrival order. Clones are the same gate.
#[derive(Clone)]
pub struct Gate {
    places: Arc<Semaphore>,
}

/// A place taken: let go when dropped (once, as the TS release that later calls leave alone).
pub struct GatePlace {
    _place: OwnedSemaphorePermit,
}

impl Gate {
    pub fn new(size: usize) -> Self {
        Self {
            places: Arc::new(Semaphore::new(size)),
        }
    }

    /// Waits for a place; `None`, taking none, when `cancel` fires first (at once when it has already fired, even
    /// with a place free).
    pub async fn take(&self, cancel: &CancellationToken) -> Option<GatePlace> {
        if cancel.is_cancelled() {
            return None;
        }
        // tokio's semaphore is fair: places go in the order they were asked for, and a wait dropped leaves the queue
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            place = self.places.clone().acquire_owned() => place.ok().map(|place| GatePlace { _place: place }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::time::Duration;

    use futures_util::FutureExt;

    use super::*;

    /// A bounded wait: what never ends fails the test rather than hanging it.
    async fn finish<T>(work: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), work)
            .await
            .expect("it didn't end")
    }

    #[tokio::test]
    async fn hands_out_its_places_in_arrival_order() {
        let gate = Gate::new(1);
        let never = CancellationToken::new();
        let first = gate.take(&never).await.unwrap();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let waits: Vec<_> = (0..3)
            .map(|i| {
                let (gate, never, order) = (gate.clone(), never.clone(), order.clone());
                tokio::spawn(async move {
                    let place = gate.take(&never).await.unwrap();
                    order.lock().unwrap().push(i);
                    tokio::task::yield_now().await;
                    drop(place);
                })
            })
            .collect();
        // a while for the waits to queue: the semaphore doesn't tell how many wait
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(order.lock().unwrap().is_empty());
        drop(first);
        for wait in waits {
            finish(wait).await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), [0, 1, 2]);
    }

    #[tokio::test]
    async fn a_wait_called_off_takes_no_place_and_leaves_the_queue() {
        let gate = Gate::new(1);
        let never = CancellationToken::new();
        let held = gate.take(&never).await.unwrap();
        let called_off = CancellationToken::new();
        let waiting = tokio::spawn({
            let (gate, called_off) = (gate.clone(), called_off.clone());
            async move { gate.take(&called_off).await.is_none() }
        });
        // a while for the wait to queue: the semaphore doesn't tell how many wait
        tokio::time::sleep(Duration::from_millis(20)).await;
        called_off.cancel();
        assert!(finish(waiting).await.unwrap());
        drop(held);
        // the place it would have had is free
        assert!(gate.take(&never).now_or_never().flatten().is_some());
    }

    #[tokio::test]
    async fn takes_no_place_once_called_off_even_with_one_free() {
        let gate = Gate::new(3);
        let called_off = CancellationToken::new();
        called_off.cancel();
        assert!(gate.take(&called_off).await.is_none());
        let never = CancellationToken::new();
        let places: Vec<_> = futures_util::future::join_all((0..3).map(|_| gate.take(&never)))
            .await
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(places.len(), 3);
    }

    #[tokio::test]
    async fn lets_go_of_a_place_whose_holder_panicked() {
        let gate = Gate::new(1);
        let holder = tokio::spawn({
            let gate = gate.clone();
            async move {
                let _place = gate.take(&CancellationToken::new()).await.unwrap();
                panic!("the holder fails");
            }
        });
        assert!(finish(holder).await.unwrap_err().is_panic());
        assert!(
            gate.take(&CancellationToken::new())
                .now_or_never()
                .flatten()
                .is_some()
        );
    }
}
