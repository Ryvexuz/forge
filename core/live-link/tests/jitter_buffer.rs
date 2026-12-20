//! Integration tests for `live_link::jitter_buffer`.

use live_link::jitter_buffer::{
    JitterBuffer, JitterConfig, JitterError, JitterStats, MAX_CAPACITY, PushOutcome, seq_less,
};

fn buffer(capacity: usize, max_hold: u16) -> JitterBuffer<u32> {
    JitterBuffer::new(JitterConfig { capacity, max_hold }).expect("valid config")
}

fn drain(buf: &mut JitterBuffer<u32>) -> Vec<(u16, u32)> {
    let mut out = Vec::new();
    while let Some(entry) = buf.pop_ready() {
        out.push(entry);
    }
    out
}

/// Small deterministic LCG (Numerical Recipes constants).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

fn shuffled_window(start: u16, count: usize, seed: u64) -> Vec<u16> {
    let mut seqs: Vec<u16> = (0..count)
        .map(|i| start.wrapping_add(u16::try_from(i).expect("count fits u16")))
        .collect();
    let mut rng = Lcg(seed);
    for i in (1..seqs.len()).rev() {
        let j = usize::try_from(rng.next() % (i as u64 + 1)).expect("index fits usize");
        seqs.swap(i, j);
    }
    seqs
}

/// Pushes `seqs` (payload = seq) and pops eagerly after every push, returning
/// the popped order. The first element is pushed first so it anchors the base.
fn run_permutation(start: u16, seqs: &[u16]) -> (Vec<u16>, JitterStats) {
    let mut buf = buffer(MAX_CAPACITY, 64);
    let mut out = Vec::new();
    // Anchor at `start` first so every permuted packet is at or ahead of it.
    assert_eq!(buf.push(start, u32::from(start)), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), Some((start, u32::from(start))));
    out.push(start);
    for &seq in seqs {
        let outcome = buf.push(seq, u32::from(seq));
        if seq == start {
            // Already popped right after anchoring.
            assert_eq!(outcome, PushOutcome::TooLate);
        } else {
            assert_eq!(outcome, PushOutcome::Accepted, "seq {seq}");
        }
        while let Some((s, payload)) = buf.pop_ready() {
            assert_eq!(u32::from(s), payload);
            out.push(s);
        }
    }
    (out, buf.stats())
}

#[test]
fn in_order_flow_pops_each_item_immediately() {
    let mut buf = buffer(8, 2);
    for seq in 100u16..110 {
        assert_eq!(buf.push(seq, u32::from(seq) * 10), PushOutcome::Accepted);
        assert_eq!(buf.pop_ready(), Some((seq, u32::from(seq) * 10)));
        assert!(buf.is_empty());
    }
    assert_eq!(buf.next_expected(), Some(110));
    assert_eq!(buf.stats().accepted, 10);
}

#[test]
fn single_swap_reorder_is_restored() {
    let mut buf = buffer(8, 2);
    assert_eq!(buf.push(0, 0), PushOutcome::Accepted);
    assert_eq!(buf.push(2, 2), PushOutcome::Accepted);
    assert_eq!(buf.push(1, 1), PushOutcome::Accepted);
    assert_eq!(drain(&mut buf), vec![(0, 0), (1, 1), (2, 2)]);
}

#[test]
fn gap_blocks_pop_until_filled() {
    let mut buf = buffer(8, 4);
    assert_eq!(buf.push(10, 10), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), Some((10, 10)));
    assert_eq!(buf.push(12, 12), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), None);
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.push(11, 11), PushOutcome::Accepted);
    assert_eq!(drain(&mut buf), vec![(11, 11), (12, 12)]);
}

#[test]
fn reverse_burst_after_anchor_drains_sorted() {
    let mut buf = buffer(16, 4);
    assert_eq!(buf.push(500, 500), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), Some((500, 500)));
    for seq in (501u16..=510).rev() {
        assert_eq!(buf.push(seq, u32::from(seq)), PushOutcome::Accepted);
    }
    assert_eq!(buf.len(), 10);
    let popped: Vec<u16> = drain(&mut buf).into_iter().map(|(s, _)| s).collect();
    assert_eq!(popped, (501u16..=510).collect::<Vec<_>>());
}

#[test]
fn duplicate_of_buffered_item_is_rejected_and_keeps_original() {
    let mut buf = buffer(8, 2);
    assert_eq!(buf.push(5, 1), PushOutcome::Accepted);
    assert_eq!(buf.push(5, 2), PushOutcome::Duplicate);
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.pop_ready(), Some((5, 1)));
    assert_eq!(buf.stats().duplicates, 1);
}

#[test]
fn late_packet_after_pop_is_too_late() {
    let mut buf = buffer(8, 2);
    buf.push(7, 7);
    assert_eq!(buf.pop_ready(), Some((7, 7)));
    assert_eq!(buf.push(7, 77), PushOutcome::TooLate);
    assert_eq!(buf.push(6, 6), PushOutcome::TooLate);
    assert_eq!(buf.pop_ready(), None);
    assert_eq!(buf.stats().late, 2);
}

#[test]
fn packet_before_anchor_is_too_late() {
    let mut buf = buffer(8, 2);
    assert_eq!(buf.push(1000, 0), PushOutcome::Accepted);
    assert_eq!(buf.push(999, 0), PushOutcome::TooLate);
    assert_eq!(
        buf.push(1000u16.wrapping_sub(32767), 0),
        PushOutcome::TooLate
    );
}

#[test]
fn wrap_at_65535_to_0_stays_in_order() {
    let mut buf = buffer(8, 2);
    let mut popped = Vec::new();
    for seq in [65533u16, 65534, 65535, 0, 1, 2] {
        assert_eq!(buf.push(seq, u32::from(seq)), PushOutcome::Accepted);
        popped.extend(drain(&mut buf).into_iter().map(|(s, _)| s));
    }
    assert_eq!(popped, vec![65533, 65534, 65535, 0, 1, 2]);
    assert_eq!(buf.next_expected(), Some(3));
    // 65535 is now behind 3 across the wrap.
    assert_eq!(buf.push(65535, 0), PushOutcome::TooLate);
}

#[test]
fn wrap_with_reorder_across_boundary() {
    let mut buf = buffer(8, 2);
    assert_eq!(buf.push(65534, 0), PushOutcome::Accepted);
    for seq in [1u16, 0, 65535, 2] {
        assert_eq!(buf.push(seq, u32::from(seq)), PushOutcome::Accepted);
    }
    let popped: Vec<u16> = drain(&mut buf).into_iter().map(|(s, _)| s).collect();
    assert_eq!(popped, vec![65534, 65535, 0, 1, 2]);
}

#[test]
fn seq_less_basic_and_wrap_ordering() {
    assert!(seq_less(1, 2));
    assert!(!seq_less(2, 1));
    assert!(!seq_less(5, 5));
    assert!(seq_less(65535, 0));
    assert!(!seq_less(0, 65535));
    assert!(seq_less(65000, 100));
}

#[test]
fn seq_less_edge_at_32768_is_unordered() {
    assert!(seq_less(0, 32767));
    assert!(!seq_less(32767, 0));
    assert!(!seq_less(0, 32768));
    assert!(!seq_less(32768, 0));
    assert!(!seq_less(100, 100u16.wrapping_add(32768)));
    assert!(!seq_less(100u16.wrapping_add(32768), 100));
    assert!(seq_less(32769, 0));
}

#[test]
fn distance_32768_ahead_fails_closed_and_32767_is_accepted() {
    let mut buf = buffer(MAX_CAPACITY, 2);
    assert_eq!(buf.push(10, 0), PushOutcome::Accepted);
    assert_eq!(
        buf.push(10u16.wrapping_add(32768), 1),
        PushOutcome::TooFarAhead
    );
    assert_eq!(
        buf.push(10u16.wrapping_add(32767), 2),
        PushOutcome::Accepted
    );
    assert_eq!(buf.push(10u16.wrapping_add(32769), 3), PushOutcome::TooLate);
    assert_eq!(buf.len(), 2);
}

#[test]
fn capacity_full_returns_too_far_ahead_without_eviction() {
    let mut buf = buffer(3, 8);
    assert_eq!(buf.push(0, 0), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), Some((0, 0)));
    for seq in [2u16, 3, 4] {
        assert_eq!(buf.push(seq, u32::from(seq)), PushOutcome::Accepted);
    }
    assert_eq!(buf.push(5, 5), PushOutcome::TooFarAhead);
    // Even the missing next-expected packet is refused rather than evicting data.
    assert_eq!(buf.push(1, 1), PushOutcome::TooFarAhead);
    // A duplicate of a held item is still classified as a duplicate.
    assert_eq!(buf.push(3, 33), PushOutcome::Duplicate);
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.stats().dropped_ahead, 2);
    // Full buffer allows skipping the gap even though max_hold (8) > capacity (3).
    assert_eq!(buf.force_advance(), Some(1));
    assert_eq!(drain(&mut buf), vec![(2, 2), (3, 3), (4, 4)]);
}

#[test]
fn zero_capacity_is_rejected() {
    let err = JitterBuffer::<u8>::new(JitterConfig {
        capacity: 0,
        max_hold: 1,
    })
    .unwrap_err();
    assert_eq!(err, JitterError::ZeroCapacity);
    assert!(!err.to_string().is_empty());
}

#[test]
fn zero_hold_is_rejected() {
    let err = JitterBuffer::<u8>::new(JitterConfig {
        capacity: 4,
        max_hold: 0,
    })
    .unwrap_err();
    assert_eq!(err, JitterError::ZeroHold);
}

#[test]
fn capacity_too_large_is_rejected_and_max_is_accepted() {
    let err = JitterBuffer::<u8>::new(JitterConfig {
        capacity: MAX_CAPACITY + 1,
        max_hold: 1,
    })
    .unwrap_err();
    assert_eq!(err, JitterError::CapacityTooLarge);
    let err = JitterBuffer::<u8>::new(JitterConfig {
        capacity: usize::MAX,
        max_hold: 1,
    })
    .unwrap_err();
    assert_eq!(err, JitterError::CapacityTooLarge);
    assert!(
        JitterBuffer::<u8>::new(JitterConfig {
            capacity: MAX_CAPACITY,
            max_hold: u16::MAX,
        })
        .is_ok()
    );
}

#[test]
fn force_advance_skips_gap_once_hold_reached() {
    let mut buf = buffer(16, 3);
    buf.push(20, 20);
    assert_eq!(buf.pop_ready(), Some((20, 20)));
    buf.push(22, 22);
    buf.push(23, 23);
    assert_eq!(buf.force_advance(), None, "only 2 of 3 later packets held");
    buf.push(24, 24);
    assert_eq!(buf.force_advance(), Some(21));
    assert_eq!(buf.next_expected(), Some(22));
    assert_eq!(drain(&mut buf), vec![(22, 22), (23, 23), (24, 24)]);
    assert_eq!(buf.stats().gaps_skipped, 1);
    // The skipped packet arriving afterwards is late.
    assert_eq!(buf.push(21, 21), PushOutcome::TooLate);
}

#[test]
fn force_advance_skips_one_sequence_per_call() {
    let mut buf = buffer(16, 2);
    buf.push(0, 0);
    buf.pop_ready();
    buf.push(3, 3);
    buf.push(4, 4);
    assert_eq!(buf.force_advance(), Some(1));
    assert_eq!(buf.pop_ready(), None);
    assert_eq!(buf.force_advance(), Some(2));
    assert_eq!(drain(&mut buf), vec![(3, 3), (4, 4)]);
    assert_eq!(buf.stats().gaps_skipped, 2);
}

#[test]
fn force_advance_noop_when_not_held_or_next_present() {
    let mut empty = buffer(8, 1);
    assert_eq!(empty.force_advance(), None, "unanchored buffer");

    let mut buf = buffer(8, 1);
    buf.push(5, 5);
    assert_eq!(buf.force_advance(), None, "next expected is present");
    assert_eq!(buf.pop_ready(), Some((5, 5)));
    assert_eq!(buf.force_advance(), None, "nothing held");
    assert_eq!(buf.next_expected(), Some(6));
    assert_eq!(buf.stats().gaps_skipped, 0);
}

#[test]
fn force_advance_across_wrap() {
    let mut buf = buffer(8, 1);
    buf.push(65535, 1);
    assert_eq!(buf.pop_ready(), Some((65535, 1)));
    buf.push(1, 2);
    assert_eq!(buf.force_advance(), Some(0));
    assert_eq!(buf.pop_ready(), Some((1, 2)));
}

#[test]
fn stats_counters_sum_to_total_pushes() {
    let mut buf = buffer(4, 2);
    let mut pushes = 0u64;
    let mut rng = Lcg(0xC0FFEE);
    for _ in 0..2000 {
        let seq = u16::try_from(rng.next() % 64).expect("fits");
        buf.push(seq, 0);
        pushes += 1;
        if rng.next().is_multiple_of(3) {
            buf.pop_ready();
        }
        if rng.next().is_multiple_of(5) {
            buf.force_advance();
        }
    }
    let stats = buf.stats();
    assert_eq!(stats.total_pushes(), pushes);
    assert_eq!(
        stats.accepted + stats.duplicates + stats.late + stats.dropped_ahead,
        pushes
    );
    assert!(stats.accepted > 0 && stats.late > 0 && stats.duplicates > 0);
}

#[test]
fn empty_pop_returns_none() {
    let mut buf = buffer(4, 1);
    assert_eq!(buf.pop_ready(), None);
    assert_eq!(buf.next_expected(), None);
    assert_eq!(buf.len(), 0);
    assert!(buf.is_empty());
    assert_eq!(buf.stats(), JitterStats::default());
}

#[test]
fn first_packet_anchors_base() {
    let mut buf = buffer(4, 1);
    assert_eq!(buf.push(40000, 9), PushOutcome::Accepted);
    assert_eq!(buf.next_expected(), Some(40000));
    assert_eq!(buf.push(40002, 11), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), Some((40000, 9)));
    assert_eq!(buf.next_expected(), Some(40001));
    assert_eq!(buf.pop_ready(), None);
}

#[test]
fn large_pseudo_random_permutation_yields_sorted_output() {
    let start = 60_000u16; // window wraps past 65535
    let count = 20_000usize;
    let seqs = shuffled_window(start, count, 0x5EED_1234);
    let (out, stats) = run_permutation(start, &seqs);
    let expected: Vec<u16> = (0..count)
        .map(|i| start.wrapping_add(u16::try_from(i).expect("fits")))
        .collect();
    assert_eq!(out, expected);
    assert_eq!(stats.accepted, count as u64);
    assert_eq!(stats.late, 1);
    assert_eq!(stats.duplicates, 0);
    assert_eq!(stats.total_pushes(), count as u64 + 1);
}

#[test]
fn popped_sequences_strictly_increase_with_no_duplicates() {
    let mut buf = buffer(32, 4);
    let mut rng = Lcg(42);
    let mut last_ext: Option<u64> = None;
    let mut ext_base = 0u64;
    let mut prev_wire: Option<u16> = None;
    let mut seq = 65_000u16;
    for _ in 0..5000 {
        // Mostly forward jitter with occasional duplicates and late packets.
        let jitter = u16::try_from(rng.next() % 12).expect("fits");
        buf.push(seq.wrapping_add(jitter).wrapping_sub(3), 0);
        seq = seq.wrapping_add(1);
        buf.force_advance();
        while let Some((s, _)) = buf.pop_ready() {
            if prev_wire.is_some_and(|p| s < p) {
                ext_base += 1 << 16;
            }
            let ext = ext_base + u64::from(s);
            if let Some(l) = last_ext {
                assert!(ext > l, "popped {ext} after {l}");
                assert!(seq_less((l & 0xFFFF) as u16, s));
            }
            last_ext = Some(ext);
            prev_wire = Some(s);
        }
    }
    assert!(last_ext.is_some());
}

#[test]
fn determinism_across_two_runs() {
    let seqs = shuffled_window(65_500, 3000, 0xDEAD_BEEF);
    let first = run_permutation(65_500, &seqs);
    let second = run_permutation(65_500, &seqs);
    assert_eq!(first, second);
    let mut a = buffer(5, 2);
    let mut b = buffer(5, 2);
    let mut trace_a = Vec::new();
    let mut trace_b = Vec::new();
    for (buf, trace) in [(&mut a, &mut trace_a), (&mut b, &mut trace_b)] {
        let mut rng = Lcg(7);
        for _ in 0..1000 {
            let seq = u16::try_from(rng.next() % 40).expect("fits");
            trace.push(format!("{:?}", buf.push(seq, u32::from(seq))));
            trace.push(format!("{:?}", buf.force_advance()));
            trace.push(format!("{:?}", buf.pop_ready()));
        }
        trace.push(format!("{:?}", buf.stats()));
    }
    assert_eq!(trace_a, trace_b);
}

#[test]
fn generic_payload_types_are_supported() {
    let mut buf: JitterBuffer<Vec<u8>> = JitterBuffer::new(JitterConfig {
        capacity: 4,
        max_hold: 1,
    })
    .expect("valid");
    assert_eq!(buf.push(1, vec![1, 2]), PushOutcome::Accepted);
    assert_eq!(buf.push(2, vec![3]), PushOutcome::Accepted);
    assert_eq!(buf.pop_ready(), Some((1, vec![1, 2])));
    assert_eq!(buf.pop_ready(), Some((2, vec![3])));
}
