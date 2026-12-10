use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use turbodl_core::engine::speed::{SpeedMeter, estimate_eta};

fn fake_meter() -> (SpeedMeter, Arc<Mutex<Duration>>) {
    let base = Instant::now();
    let offset = Arc::new(Mutex::new(Duration::ZERO));
    let o = offset.clone();
    let meter = SpeedMeter::new(
        Duration::from_millis(5000),
        Box::new(move || base + *o.lock().unwrap()),
    );
    (meter, offset)
}

fn set(offset: &Arc<Mutex<Duration>>, ms: u64) {
    *offset.lock().unwrap() = Duration::from_millis(ms);
}

#[test]
fn averages_over_the_elapsed_time_at_least_one_second() {
    let (mut meter, t) = fake_meter();
    meter.add(1000);
    set(&t, 500);
    meter.add(1000);
    assert_eq!(meter.bytes_per_second(), 2000.0);
    set(&t, 2000);
    meter.add(2000);
    assert_eq!(meter.bytes_per_second(), 2000.0);
}

#[test]
fn forgets_samples_outside_the_window() {
    let (mut meter, t) = fake_meter();
    meter.add(10_000);
    set(&t, 6000);
    assert_eq!(meter.bytes_per_second(), 0.0);
}

#[test]
fn resets() {
    let (mut meter, _t) = fake_meter();
    meter.add(5000);
    meter.reset();
    assert_eq!(meter.bytes_per_second(), 0.0);
}

#[test]
fn default_meter_starts_at_zero() {
    assert_eq!(SpeedMeter::default().bytes_per_second(), 0.0);
}

#[test]
fn eta_divides_remaining_bytes_by_speed() {
    assert_eq!(estimate_eta(Some(1000), 100.0), Some(10.0));
    assert_eq!(estimate_eta(None, 100.0), None);
    assert_eq!(estimate_eta(Some(1000), 0.0), None);
}
