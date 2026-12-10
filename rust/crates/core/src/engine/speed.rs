//! Moving-average speed meter and ETA estimate.

use std::time::{Duration, Instant};

struct Sample {
    t: Instant,
    bytes: u64,
}

/// Samples closer together than this are merged.
const MERGE_WITHIN: Duration = Duration::from_millis(100);
/// The average never spans less than this, so a first burst is not over-reported.
const MIN_SPAN: Duration = Duration::from_secs(1);

pub struct SpeedMeter {
    window: Duration,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    samples: Vec<Sample>,
    started: Option<Instant>,
}

impl SpeedMeter {
    pub fn new(window: Duration, now: Box<dyn Fn() -> Instant + Send + Sync>) -> Self {
        Self {
            window,
            now,
            samples: Vec::new(),
            started: None,
        }
    }

    pub fn add(&mut self, bytes: u64) {
        let t = (self.now)();
        self.started.get_or_insert(t);
        match self.samples.last_mut() {
            Some(last) if t.saturating_duration_since(last.t) < MERGE_WITHIN => {
                last.bytes += bytes;
            }
            _ => self.samples.push(Sample { t, bytes }),
        }
        self.prune(t);
    }

    pub fn bytes_per_second(&mut self) -> f64 {
        let t = (self.now)();
        self.prune(t);
        let Some(started) = self.started else {
            return 0.0;
        };
        if self.samples.is_empty() {
            return 0.0;
        }
        let total: u64 = self.samples.iter().map(|s| s.bytes).sum();
        let span = t
            .saturating_duration_since(started)
            .min(self.window)
            .max(MIN_SPAN);
        total as f64 / span.as_secs_f64()
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.started = None;
    }

    fn prune(&mut self, t: Instant) {
        let window = self.window;
        let stale = self
            .samples
            .iter()
            .take_while(|s| t.saturating_duration_since(s.t) > window)
            .count();
        self.samples.drain(..stale);
    }
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self::new(Duration::from_secs(5), Box::new(Instant::now))
    }
}

pub fn estimate_eta(remaining: Option<u64>, bytes_per_second: f64) -> Option<f64> {
    let remaining = remaining?;
    if bytes_per_second <= 0.0 {
        return None;
    }
    Some(remaining as f64 / bytes_per_second)
}
