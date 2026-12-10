use turbodl_core::consts::MIN_SEGMENT_SIZE as MB;
use turbodl_core::engine::segments::*;
use turbodl_core::model::Segment;

fn seg(start: u64, end: u64, received: u64) -> Segment {
    Segment {
        start,
        end,
        received,
    }
}

#[test]
fn plan_splits_evenly_and_covers_the_whole_file() {
    let size = 10 * MB + 7;
    let segs = plan_segments(size, 8);
    assert_eq!(segs.len(), 8);
    assert_eq!(segs[0].start, 0);
    assert_eq!(segs[7].end, size - 1);
    assert!(segments_valid(&segs, size));
}

#[test]
fn plan_never_makes_segments_smaller_than_1_mb() {
    assert_eq!(plan_segments(2 * MB + MB / 2, 8).len(), 2);
    assert_eq!(plan_segments(500 * 1024, 8).len(), 1);
    assert!(plan_segments(0, 8).is_empty());
}

#[test]
fn split_halves_the_remaining_part_of_the_busiest_segment() {
    let mut segs = vec![seg(0, 9 * MB - 1, MB)];
    let right = split_largest(&mut segs, &[0], |s| s + MB, 2 * MB);
    assert_eq!(right, Some(seg(5 * MB, 9 * MB - 1, 0)));
    assert_eq!(segs[0].end, 5 * MB - 1);
}

#[test]
fn split_counts_in_flight_bytes_through_the_position_callback() {
    let mut segs = vec![seg(0, 9 * MB - 1, MB)];
    let right = split_largest(&mut segs, &[0], |s| s + MB + 1000, 2 * MB).unwrap();
    assert_eq!(right.start, MB + 1000 + (8 * MB - 1000) / 2);
}

#[test]
fn split_picks_the_segment_with_the_most_bytes_left() {
    let mut segs = vec![seg(0, 4 * MB - 1, 0), seg(4 * MB, 12 * MB - 1, 0)];
    let right = split_largest(&mut segs, &[0, 4 * MB], |s| s, 2 * MB).unwrap();
    assert_eq!(right.start, 8 * MB);
    assert_eq!(segs[1].end, 8 * MB - 1);
    assert_eq!(segs[0].end, 4 * MB - 1);
}

#[test]
fn split_refuses_small_remainders() {
    let mut segs = vec![seg(0, 3 * MB - 1, 2 * MB)];
    assert_eq!(split_largest(&mut segs, &[0], |s| s + 2 * MB, 2 * MB), None);
    assert_eq!(segs[0].end, 3 * MB - 1);
}

#[test]
fn split_ignores_inactive_segments_and_ties_go_to_the_first() {
    let mut segs = vec![
        seg(0, 4 * MB - 1, 0),
        seg(4 * MB, 8 * MB - 1, 0),
        seg(8 * MB, 20 * MB - 1, 0),
    ];
    let right = split_largest(&mut segs, &[0, 4 * MB], |s| s, 2 * MB).unwrap();
    assert_eq!(right.start, 2 * MB);
    assert_eq!(segs[0].end, 2 * MB - 1);
    assert_eq!(segs[2].end, 20 * MB - 1);
}

#[test]
fn inserts_by_start_and_validates_coverage() {
    let mut segs = vec![seg(0, 9, 10), seg(20, 29, 0)];
    insert_segment(&mut segs, seg(10, 19, 3));
    assert_eq!(
        segs.iter().map(|s| s.start).collect::<Vec<_>>(),
        [0, 10, 20]
    );
    assert!(segments_valid(&segs, 30));
    assert!(!segments_valid(&segs, 31));
    assert!(!segments_valid(&[seg(0, 9, 11)], 10));
    assert!(!segments_valid(&[], 10));
    assert_eq!(total_received(&segs), 13);
    assert!(is_segment_done(&segs[0]));
    assert!(!is_segment_done(&segs[1]));
}

#[test]
fn corrupted_segments_do_not_panic() {
    let bad = seg(10, 5, 3);
    assert_eq!(segment_len(&bad), 0);
    assert!(is_segment_done(&bad));
    assert_eq!(total_received(&[bad]), 0);
    assert!(!segments_valid(&[bad], 10));
    assert!(!segments_valid(&[seg(0, u64::MAX, 0)], u64::MAX));
}

#[test]
fn split_never_chooses_an_empty_or_one_byte_remainder() {
    // zero bytes left (position == end + 1) and position beyond the end
    let mut segs = vec![seg(0, 9, 10)];
    assert_eq!(split_largest(&mut segs, &[0], |_| 10, 0), None);
    assert_eq!(split_largest(&mut segs, &[0], |_| 50, 0), None);
    // one byte left, min_remaining 0 and 1
    let mut segs = vec![seg(0, 9, 9)];
    assert_eq!(split_largest(&mut segs, &[0], |_| 9, 0), None);
    assert_eq!(split_largest(&mut segs, &[0], |_| 9, 1), None);
    assert_eq!(segs[0].end, 9);
    // a zero-left segment loses to a segment with bytes left
    let mut segs = vec![seg(0, 9, 10), seg(10, 19, 0)];
    let right = split_largest(&mut segs, &[0, 10], |_| 10, 0).unwrap();
    assert_eq!(right.start, 15);
    assert_eq!(segs[1].end, 14);
}

#[test]
fn split_with_two_bytes_left_and_min_zero_leaves_both_halves_non_empty() {
    let mut segs = vec![seg(0, 9, 8)];
    let right = split_largest(&mut segs, &[0], |_| 8, 0).unwrap();
    assert_eq!(right, seg(9, 9, 0));
    assert_eq!(segs[0].end, 8);
    // a size-0-like segment at the start of the file
    let mut segs = vec![seg(0, 0, 0)];
    assert_eq!(split_largest(&mut segs, &[0], |_| 0, 0), None);
}

#[test]
fn split_does_not_overflow_at_u64_max() {
    let mut segs = vec![seg(0, u64::MAX, 0)];
    assert!(split_largest(&mut segs, &[0], |_| u64::MAX, 0).is_none());
}
