//! Segment planning, splitting and validation. Segments are keyed by their `start`,
//! which is stable: a split only shrinks the left segment's `end`.

use crate::consts::MIN_SEGMENT_SIZE;
use crate::model::Segment;

pub fn plan_segments(size: u64, connections: usize) -> Vec<Segment> {
    if size == 0 {
        return Vec::new();
    }
    let by_size = usize::try_from(size / MIN_SEGMENT_SIZE).unwrap_or(usize::MAX);
    let count = connections.min(by_size).max(1) as u64;
    let base = size / count;
    (0..count)
        .map(|i| {
            let start = i * base;
            let end = if i == count - 1 {
                size - 1
            } else {
                start + base - 1
            };
            Segment {
                start,
                end,
                received: 0,
            }
        })
        .collect()
}

pub fn segment_len(s: &Segment) -> u64 {
    s.end.saturating_add(1).saturating_sub(s.start)
}

pub fn is_segment_done(s: &Segment) -> bool {
    s.received >= segment_len(s)
}

pub fn total_received(segments: &[Segment]) -> u64 {
    segments
        .iter()
        .map(|s| s.received.min(segment_len(s)))
        .sum()
}

/// Split the active segment with the most bytes left. `active_starts` are the `start`s
/// of the segments with a running worker; `position(start)` is the next byte that
/// worker will write (including bytes currently being written). Shrinks the chosen
/// segment and returns the new right-hand half; the caller adds it with
/// [`insert_segment`].
pub fn split_largest(
    segments: &mut [Segment],
    active_starts: &[u64],
    position: impl Fn(u64) -> u64,
    min_remaining: u64,
) -> Option<Segment> {
    let mut best: Option<(usize, u64, u64)> = None; // (index, position, bytes left)
    for &start in active_starts {
        let Some(index) = segments.iter().position(|s| s.start == start) else {
            continue;
        };
        let pos = position(start);
        let left = segments[index].end.saturating_add(1).saturating_sub(pos);
        // At least 2 bytes must be left so the halves are both non-empty (mid > pos).
        if left >= min_remaining.max(2) && best.is_none_or(|(_, _, best_left)| left > best_left) {
            best = Some((index, pos, left));
        }
    }
    let (index, pos, left) = best?;
    let mid = pos + left / 2;
    let right = Segment {
        start: mid,
        end: segments[index].end,
        received: 0,
    };
    segments[index].end = mid - 1;
    Some(right)
}

pub fn insert_segment(segments: &mut Vec<Segment>, seg: Segment) {
    match segments.iter().position(|s| s.start > seg.start) {
        Some(index) => segments.insert(index, seg),
        None => segments.push(seg),
    }
}

/// Ordered, contiguous, covering `[0, size)` with sane counters.
pub fn segments_valid(segments: &[Segment], size: u64) -> bool {
    if segments.is_empty() {
        return false;
    }
    let mut expected = 0;
    for s in segments {
        if s.start != expected || s.end < s.start || s.received > segment_len(s) {
            return false;
        }
        let Some(next) = s.end.checked_add(1) else {
            return false;
        };
        expected = next;
    }
    expected == size
}
