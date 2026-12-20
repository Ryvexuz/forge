use debugger_profiler::addr_range_map::{AddrRangeMap, RangeError};

/// Deterministic xorshift64* generator so the random tests are reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn map(ranges: &[(u64, u64, &'static str)]) -> AddrRangeMap<&'static str> {
    let mut m = AddrRangeMap::new();
    for &(s, e, v) in ranges {
        m.insert(s, e, v).expect("valid fixture range");
    }
    m
}

fn snapshot<T: Clone>(m: &AddrRangeMap<T>) -> Vec<(u64, u64, T)> {
    m.iter().map(|(s, e, v)| (s, e, v.clone())).collect()
}

fn assert_invariants<T>(m: &AddrRangeMap<T>) {
    let v: Vec<_> = m.iter().collect();
    assert_eq!(v.len(), m.len());
    assert_eq!(m.is_empty(), v.is_empty());
    for (s, e, _) in &v {
        assert!(s < e, "non-empty range");
    }
    for w in v.windows(2) {
        assert!(w[0].1 <= w[1].0, "sorted and disjoint");
    }
}

#[test]
fn empty_map() {
    let m: AddrRangeMap<u32> = AddrRangeMap::new();
    assert!(m.is_empty());
    assert_eq!(m.len(), 0);
    assert_eq!(m.lookup(0), None);
    assert_eq!(m.lookup(u64::MAX), None);
    assert_eq!(m.lookup_with_offset(42), None);
    assert!(m.range_query(0, u64::MAX).is_empty());
    assert_eq!(m.gaps(10, 20), vec![(10, 20)]);
    assert_eq!(m.iter().count(), 0);
    let d: AddrRangeMap<u32> = AddrRangeMap::default();
    assert_eq!(d, m);
}

#[test]
fn single_range_hit_and_miss() {
    let m = map(&[(0x1000, 0x2000, "main")]);
    assert_eq!(m.lookup(0x1800), Some((0x1000, 0x2000, &"main")));
    assert_eq!(m.lookup(0x0fff), None);
    assert_eq!(m.lookup(0x2001), None);
    assert_eq!(m.lookup(0), None);
}

#[test]
fn boundaries_start_hits_end_misses() {
    let m = map(&[(0x1000, 0x2000, "f")]);
    assert_eq!(m.lookup(0x1000), Some((0x1000, 0x2000, &"f")));
    assert_eq!(m.lookup(0x1fff), Some((0x1000, 0x2000, &"f")));
    assert_eq!(m.lookup(0x2000), None);
}

#[test]
fn address_zero_range() {
    let m = map(&[(0, 1, "zero")]);
    assert_eq!(m.lookup(0), Some((0, 1, &"zero")));
    assert_eq!(m.lookup(1), None);
    assert_eq!(m.lookup_with_offset(0), Some((&"zero", 0)));
}

#[test]
fn adjacent_ranges_allowed() {
    let m = map(&[(10, 20, "a"), (20, 30, "b"), (0, 10, "z")]);
    assert_eq!(m.len(), 3);
    assert_eq!(m.lookup(19), Some((10, 20, &"a")));
    assert_eq!(m.lookup(20), Some((20, 30, &"b")));
    assert_eq!(m.lookup(9), Some((0, 10, &"z")));
    assert_eq!(m.lookup(10), Some((10, 20, &"a")));
    assert_eq!(m.lookup(30), None);
    assert_invariants(&m);
}

#[test]
fn overlap_from_left() {
    let mut m = map(&[(100, 200, "x")]);
    assert_eq!(
        m.insert(50, 101, "y"),
        Err(RangeError::Overlap {
            existing_start: 100,
            existing_end: 200,
            start: 50,
            end: 101
        })
    );
}

#[test]
fn overlap_from_right() {
    let mut m = map(&[(100, 200, "x")]);
    assert_eq!(
        m.insert(199, 300, "y"),
        Err(RangeError::Overlap {
            existing_start: 100,
            existing_end: 200,
            start: 199,
            end: 300
        })
    );
}

#[test]
fn overlap_containing() {
    let mut m = map(&[(100, 200, "x")]);
    assert_eq!(
        m.insert(0, 1000, "y"),
        Err(RangeError::Overlap {
            existing_start: 100,
            existing_end: 200,
            start: 0,
            end: 1000
        })
    );
}

#[test]
fn overlap_contained() {
    let mut m = map(&[(100, 200, "x")]);
    assert_eq!(
        m.insert(150, 160, "y"),
        Err(RangeError::Overlap {
            existing_start: 100,
            existing_end: 200,
            start: 150,
            end: 160
        })
    );
}

#[test]
fn overlap_duplicate_start() {
    let mut m = map(&[(100, 200, "x")]);
    for (s, e) in [(100, 200), (100, 101), (100, 500)] {
        assert_eq!(
            m.insert(s, e, "y"),
            Err(RangeError::Overlap {
                existing_start: 100,
                existing_end: 200,
                start: s,
                end: e
            })
        );
    }
}

#[test]
fn overlap_spanning_gap_between_two() {
    let mut m = map(&[(0, 10, "a"), (20, 30, "b")]);
    assert!(matches!(
        m.insert(5, 25, "c"),
        Err(RangeError::Overlap { .. })
    ));
    assert!(matches!(
        m.insert(15, 25, "c"),
        Err(RangeError::Overlap {
            existing_start: 20,
            ..
        })
    ));
    // Exactly filling the gap is fine.
    m.insert(10, 20, "c").expect("fills gap exactly");
    assert_eq!(m.gaps(0, 30), vec![]);
}

#[test]
fn empty_and_inverted_rejected() {
    let mut m: AddrRangeMap<u8> = AddrRangeMap::new();
    assert_eq!(m.insert(5, 5, 0), Err(RangeError::Empty { start: 5 }));
    assert_eq!(
        m.insert(9, 3, 0),
        Err(RangeError::Inverted { start: 9, end: 3 })
    );
    assert_eq!(
        m.insert(u64::MAX, 0, 0),
        Err(RangeError::Inverted {
            start: u64::MAX,
            end: 0
        })
    );
    assert_eq!(
        m.insert(u64::MAX, u64::MAX, 0),
        Err(RangeError::Empty { start: u64::MAX })
    );
    assert!(m.is_empty());
}

#[test]
fn failed_insert_leaves_state_intact() {
    let mut m = map(&[(0, 10, "a"), (20, 30, "b"), (40, 50, "c")]);
    let before = snapshot(&m);
    let bad = [
        (5, 15),
        (15, 25),
        (25, 45),
        (0, 100),
        (45, 46),
        (7, 7),
        (9, 1),
    ];
    for (s, e) in bad {
        assert!(m.insert(s, e, "bad").is_err(), "[{s}, {e}) must fail");
        assert_eq!(snapshot(&m), before, "unchanged after [{s}, {e})");
    }
    assert_invariants(&m);
}

#[test]
fn from_unsorted_sorts() {
    let m = AddrRangeMap::from_unsorted(vec![
        (300, 400, "c"),
        (0, 100, "a"),
        (100, 200, "b"),
        (u64::MAX - 1, u64::MAX, "z"),
    ])
    .expect("disjoint");
    let starts: Vec<u64> = m.iter().map(|(s, _, _)| s).collect();
    assert_eq!(starts, vec![0, 100, 300, u64::MAX - 1]);
    assert_eq!(m.lookup(150), Some((100, 200, &"b")));
    assert_invariants(&m);
}

#[test]
fn from_unsorted_detects_overlap() {
    let r = AddrRangeMap::from_unsorted(vec![(50, 150, "b"), (300, 400, "c"), (0, 100, "a")]);
    assert_eq!(
        r,
        Err(RangeError::Overlap {
            existing_start: 0,
            existing_end: 100,
            start: 50,
            end: 150
        })
    );
    let dup = AddrRangeMap::from_unsorted(vec![(10, 20, 1), (10, 20, 2)]);
    assert!(matches!(dup, Err(RangeError::Overlap { .. })));
}

#[test]
fn from_unsorted_rejects_empty_and_inverted() {
    assert_eq!(
        AddrRangeMap::from_unsorted(vec![(0, 10, ()), (20, 20, ())]),
        Err(RangeError::Empty { start: 20 })
    );
    assert_eq!(
        AddrRangeMap::from_unsorted(vec![(30, 25, ()), (0, 10, ())]),
        Err(RangeError::Inverted { start: 30, end: 25 })
    );
    let empty: AddrRangeMap<()> = AddrRangeMap::from_unsorted(Vec::new()).expect("empty ok");
    assert!(empty.is_empty());
}

#[test]
fn lookup_with_offset_reports_offset() {
    let m = map(&[(0x4000, 0x4100, "foo"), (0x4100, 0x4180, "bar")]);
    assert_eq!(m.lookup_with_offset(0x4000), Some((&"foo", 0)));
    assert_eq!(m.lookup_with_offset(0x40ff), Some((&"foo", 0xff)));
    assert_eq!(m.lookup_with_offset(0x4100), Some((&"bar", 0)));
    assert_eq!(m.lookup_with_offset(0x4123), Some((&"bar", 0x23)));
    assert_eq!(m.lookup_with_offset(0x4180), None);
}

#[test]
fn range_query_partial() {
    let m = map(&[(0, 10, "a"), (20, 30, "b"), (40, 50, "c")]);
    assert_eq!(m.range_query(5, 25), vec![(0, 10, &"a"), (20, 30, &"b")]);
    assert_eq!(m.range_query(29, 41), vec![(20, 30, &"b"), (40, 50, &"c")]);
    assert_eq!(m.range_query(9, 10), vec![(0, 10, &"a")]);
}

#[test]
fn range_query_full() {
    let m = map(&[(0, 10, "a"), (20, 30, "b"), (40, 50, "c")]);
    let all = vec![(0, 10, &"a"), (20, 30, &"b"), (40, 50, &"c")];
    assert_eq!(m.range_query(0, 50), all);
    assert_eq!(m.range_query(0, u64::MAX), all);
}

#[test]
fn range_query_none() {
    let m = map(&[(0, 10, "a"), (20, 30, "b")]);
    assert!(m.range_query(10, 20).is_empty(), "exactly the gap");
    assert!(m.range_query(30, 100).is_empty(), "after");
    assert!(m.range_query(25, 25).is_empty(), "empty query");
    assert!(m.range_query(25, 5).is_empty(), "inverted query");
}

#[test]
fn gaps_between_before_after() {
    let m = map(&[(10, 20, "a"), (30, 40, "b")]);
    assert_eq!(m.gaps(0, 50), vec![(0, 10), (20, 30), (40, 50)]);
    assert_eq!(m.gaps(0, 15), vec![(0, 10)], "before");
    assert_eq!(m.gaps(15, 35), vec![(20, 30)], "between");
    assert_eq!(m.gaps(35, 60), vec![(40, 60)], "after");
    assert_eq!(m.gaps(12, 18), vec![], "inside one range");
    assert_eq!(m.gaps(5, 5), vec![], "empty query");
    assert_eq!(m.gaps(50, 5), vec![], "inverted query");
}

#[test]
fn gaps_none_when_fully_covered() {
    let m = map(&[(0, 10, "a"), (10, 20, "b"), (20, 30, "c")]);
    assert_eq!(m.gaps(0, 30), vec![]);
    assert_eq!(m.gaps(5, 25), vec![]);
    let full = map(&[(0, u64::MAX, "all")]);
    assert_eq!(full.gaps(0, u64::MAX), vec![]);
}

#[test]
fn u64_max_boundary() {
    let mut m = map(&[(u64::MAX - 16, u64::MAX, "top")]);
    assert_eq!(
        m.lookup(u64::MAX - 1),
        Some((u64::MAX - 16, u64::MAX, &"top"))
    );
    assert_eq!(m.lookup_with_offset(u64::MAX - 1), Some((&"top", 15)));
    assert_eq!(m.lookup(u64::MAX), None, "end is exclusive");
    assert_eq!(
        m.range_query(u64::MAX - 1, u64::MAX),
        vec![(u64::MAX - 16, u64::MAX, &"top")]
    );
    assert_eq!(
        m.gaps(u64::MAX - 32, u64::MAX),
        vec![(u64::MAX - 32, u64::MAX - 16)]
    );
    assert!(matches!(
        m.insert(u64::MAX - 1, u64::MAX, "x"),
        Err(RangeError::Overlap { .. })
    ));
    m.insert(0, u64::MAX - 16, "rest")
        .expect("adjacent below top");
    assert_eq!(m.gaps(0, u64::MAX), vec![]);
    assert_eq!(m.lookup(0), Some((0, u64::MAX - 16, &"rest")));
    assert_invariants(&m);
}

#[test]
fn iteration_order_ascending() {
    let mut m = AddrRangeMap::new();
    for (i, s) in [500u64, 100, 900, 300, 700].into_iter().enumerate() {
        m.insert(s, s + 50, i).expect("disjoint");
    }
    let order: Vec<(u64, u64, usize)> = m.iter().map(|(s, e, v)| (s, e, *v)).collect();
    assert_eq!(
        order,
        vec![
            (100, 150, 1),
            (300, 350, 3),
            (500, 550, 0),
            (700, 750, 4),
            (900, 950, 2)
        ]
    );
}

#[test]
fn error_display_mentions_ranges() {
    let e = RangeError::Overlap {
        existing_start: 0x10,
        existing_end: 0x20,
        start: 0x18,
        end: 0x30,
    };
    let text = e.to_string();
    assert!(text.contains("0x18") && text.contains("0x20"), "{text}");
    assert!(RangeError::Empty { start: 1 }.to_string().contains("empty"));
    assert!(
        RangeError::Inverted { start: 2, end: 1 }
            .to_string()
            .contains("inverted")
    );
}

fn linear_lookup(v: &[(u64, u64, u32)], addr: u64) -> Option<(u64, u64, u32)> {
    v.iter().copied().find(|&(s, e, _)| s <= addr && addr < e)
}

fn linear_overlaps(v: &[(u64, u64, u32)], start: u64, end: u64) -> bool {
    v.iter().any(|&(s, e, _)| s < end && start < e)
}

#[test]
fn random_10k_lookup_matches_linear_scan() {
    let mut rng = Rng(0x5EED_A11D_0BAD_F00D);
    // Disjoint ranges with random gaps (including zero, i.e. adjacency).
    let mut ranges = Vec::with_capacity(10_000);
    let mut cursor = 0u64;
    for i in 0..10_000u32 {
        cursor += rng.below(64);
        let len = 1 + rng.below(256);
        ranges.push((cursor, cursor + len, i));
        cursor += len;
    }
    // Fisher-Yates shuffle so from_unsorted has real sorting to do.
    let mut shuffled = ranges.clone();
    for i in (1..shuffled.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        shuffled.swap(i, j);
    }
    let m = AddrRangeMap::from_unsorted(shuffled).expect("disjoint by construction");
    assert_eq!(m.len(), 10_000);
    assert_invariants(&m);

    let top = cursor + 128;
    for _ in 0..20_000 {
        let addr = rng.below(top);
        let got = m.lookup(addr).map(|(s, e, v)| (s, e, *v));
        assert_eq!(got, linear_lookup(&ranges, addr), "addr {addr}");
        let off = m.lookup_with_offset(addr).map(|(v, o)| (*v, o));
        assert_eq!(off, got.map(|(s, _, v)| (v, addr - s)));
    }
    // Every boundary: start hits, end hits only if an adjacent range begins.
    for &(s, e, v) in &ranges {
        assert_eq!(m.lookup(s).map(|(_, _, x)| *x), Some(v));
        assert_eq!(
            m.lookup(e).map(|(_, _, x)| *x),
            linear_lookup(&ranges, e).map(|r| r.2)
        );
    }
    // Range queries and gaps agree with a linear scan.
    for _ in 0..200 {
        let a = rng.below(top);
        let b = rng.below(top);
        let (lo, hi) = (a.min(b), a.max(b));
        let got: Vec<u32> = m.range_query(lo, hi).iter().map(|r| *r.2).collect();
        let want: Vec<u32> = ranges
            .iter()
            .filter(|&&(s, e, _)| s < hi && lo < e)
            .map(|r| r.2)
            .collect();
        assert_eq!(got, want, "range_query [{lo}, {hi})");
        let covered: u64 = m
            .range_query(lo, hi)
            .iter()
            .map(|&(s, e, _)| e.min(hi) - s.max(lo))
            .sum();
        let gap_total: u64 = m.gaps(lo, hi).iter().map(|&(s, e)| e - s).sum();
        assert_eq!(covered + gap_total, hi - lo, "coverage [{lo}, {hi})");
    }
}

#[test]
fn random_inserts_match_linear_model() {
    let mut rng = Rng(0xC0FF_EE00_1234_5678);
    let mut m = AddrRangeMap::new();
    let mut model: Vec<(u64, u64, u32)> = Vec::new();
    for i in 0..5_000u32 {
        let start = rng.below(1_000_000);
        let end = start
            .saturating_add(rng.below(400))
            .saturating_sub(rng.below(4));
        let expect_ok = start < end && !linear_overlaps(&model, start, end);
        let before = m.len();
        let res = m.insert(start, end, i);
        assert_eq!(res.is_ok(), expect_ok, "insert [{start}, {end})");
        if expect_ok {
            model.push((start, end, i));
        } else {
            assert_eq!(m.len(), before);
        }
    }
    model.sort_unstable();
    let got: Vec<(u64, u64, u32)> = m.iter().map(|(s, e, v)| (s, e, *v)).collect();
    assert_eq!(got, model);
    assert_invariants(&m);
}
