use std::collections::BTreeSet;

use semantic_index::suffix_array::{MAX_TEXT_LEN, SuffixArray, SuffixArrayError, check_len};

/// Deterministic 64-bit LCG (Knuth MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn bytes(&mut self, len: usize, alphabet: u8) -> Vec<u8> {
        (0..len)
            .map(|_| b'a' + (self.next() % u64::from(alphabet)) as u8)
            .collect()
    }
}

fn build(text: &[u8]) -> SuffixArray {
    SuffixArray::build(text).expect("non-empty text builds")
}

fn naive_sa(text: &[u8]) -> Vec<u32> {
    let mut sa: Vec<u32> = (0..text.len() as u32).collect();
    sa.sort_by(|&a, &b| text[a as usize..].cmp(&text[b as usize..]));
    sa
}

fn naive_lcp(text: &[u8], sa: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; sa.len()];
    for i in 1..sa.len() {
        let a = &text[sa[i - 1] as usize..];
        let b = &text[sa[i] as usize..];
        out[i] = a.iter().zip(b).take_while(|(x, y)| x == y).count() as u32;
    }
    out
}

fn naive_find(text: &[u8], pattern: &[u8]) -> Vec<u32> {
    if pattern.is_empty() || pattern.len() > text.len() {
        return Vec::new();
    }
    (0..=text.len() - pattern.len())
        .filter(|&i| &text[i..i + pattern.len()] == pattern)
        .map(|i| i as u32)
        .collect()
}

fn brute_distinct(text: &[u8]) -> u64 {
    let mut set = BTreeSet::new();
    for i in 0..text.len() {
        for j in i + 1..=text.len() {
            set.insert(&text[i..j]);
        }
    }
    set.len() as u64
}

fn brute_lrs(text: &[u8]) -> Option<(u32, u32)> {
    for len in (1..text.len()).rev() {
        for start in 0..=text.len() - len {
            if naive_find(text, &text[start..start + len]).len() >= 2 {
                return Some((start as u32, len as u32));
            }
        }
    }
    None
}

fn assert_sorted_suffixes(text: &[u8], sa: &[u32]) {
    for w in sa.windows(2) {
        assert!(
            text[w[0] as usize..] < text[w[1] as usize..],
            "suffixes at {} and {} out of order",
            w[0],
            w[1]
        );
    }
}

#[test]
fn banana_golden() {
    let s = build(b"banana");
    assert_eq!(s.sa(), &[5, 3, 1, 0, 4, 2]);
    assert_eq!(s.lcp(), &[0, 1, 3, 0, 0, 2]);
}

#[test]
fn mississippi_golden() {
    let s = build(b"mississippi");
    assert_eq!(s.sa(), &[10, 7, 4, 1, 0, 9, 8, 6, 3, 5, 2]);
    assert_eq!(s.lcp(), &[0, 1, 1, 4, 0, 0, 1, 0, 2, 1, 3]);
    assert_eq!(s.find_all(b"ssi"), vec![2, 5]);
    assert_eq!(s.find_all(b"issi"), vec![1, 4]);
}

#[test]
fn single_byte_text() {
    let s = build(b"x");
    assert_eq!(s.sa(), &[0]);
    assert_eq!(s.lcp(), &[0]);
    assert_eq!(s.len(), 1);
    assert!(!s.is_empty());
    assert_eq!(s.find_all(b"x"), vec![0]);
    assert!(!s.contains(b"y"));
    assert_eq!(s.longest_repeated_substring(), None);
    assert_eq!(s.distinct_substring_count(), 1);
}

#[test]
fn all_identical_bytes() {
    let s = build(b"aaaa");
    assert_eq!(s.sa(), &[3, 2, 1, 0]);
    assert_eq!(s.lcp(), &[0, 1, 2, 3]);
    assert_eq!(s.longest_repeated_substring(), Some((0, 3)));
    assert_eq!(s.distinct_substring_count(), 4);
}

#[test]
fn sa_is_permutation() {
    let mut rng = Lcg(7);
    for len in [1usize, 2, 3, 17, 64, 257] {
        let text = rng.bytes(len, 3);
        let s = build(&text);
        let mut seen = s.sa().to_vec();
        seen.sort_unstable();
        let expected: Vec<u32> = (0..len as u32).collect();
        assert_eq!(seen, expected, "len {len}");
        assert_eq!(s.lcp().len(), len);
    }
}

#[test]
fn sorted_suffixes_and_lcp_match_naive_on_lcg_corpus() {
    let mut rng = Lcg(0x5eed);
    for round in 0..40 {
        let len = 1 + (rng.next() % 300) as usize;
        let alphabet = 1 + (round % 5) as u8;
        let text = rng.bytes(len, alphabet);
        let s = build(&text);
        assert_sorted_suffixes(&text, s.sa());
        let expected = naive_sa(&text);
        assert_eq!(s.sa(), expected.as_slice(), "round {round}");
        assert_eq!(s.lcp(), naive_lcp(&text, &expected).as_slice());
        assert_eq!(s.lcp()[0], 0);
    }
}

#[test]
fn find_all_matches_naive_on_random_patterns() {
    let mut rng = Lcg(42);
    let text = rng.bytes(2_000, 4);
    let s = build(&text);
    for _ in 0..50 {
        let plen = 1 + (rng.next() % 6) as usize;
        // Mix substrings of the text with fresh random patterns.
        let pattern = if rng.next().is_multiple_of(2) {
            let start = (rng.next() as usize) % (text.len() - plen);
            text[start..start + plen].to_vec()
        } else {
            rng.bytes(plen, 5)
        };
        assert_eq!(s.find_all(&pattern), naive_find(&text, &pattern));
    }
}

#[test]
fn find_all_returns_ascending_positions() {
    let mut rng = Lcg(99);
    let text = rng.bytes(500, 2);
    let s = build(&text);
    let hits = s.find_all(b"ab");
    assert!(!hits.is_empty());
    assert!(hits.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn count_and_contains_are_consistent() {
    let mut rng = Lcg(3);
    let text = rng.bytes(400, 3);
    let s = build(&text);
    for _ in 0..50 {
        let plen = 1 + (rng.next() % 5) as usize;
        let pattern = rng.bytes(plen, 4);
        let hits = s.find_all(&pattern);
        assert_eq!(s.count(&pattern), hits.len());
        assert_eq!(s.contains(&pattern), !hits.is_empty());
    }
}

#[test]
fn absent_pattern() {
    let s = build(b"banana");
    assert!(s.find_all(b"nab").is_empty());
    assert_eq!(s.count(b"z"), 0);
    assert!(!s.contains(b"bananas"));
    assert!(!s.contains(b"\x00"));
}

#[test]
fn pattern_longer_than_text() {
    let s = build(b"abc");
    assert!(s.find_all(b"abcd").is_empty());
    assert_eq!(s.count(b"abcabc"), 0);
    assert!(!s.contains(b"abcd"));
}

#[test]
fn empty_pattern_matches_nothing() {
    let s = build(b"banana");
    assert!(s.find_all(b"").is_empty());
    assert_eq!(s.count(b""), 0);
    assert!(!s.contains(b""));
}

#[test]
fn overlapping_matches() {
    let s = build(b"aaaa");
    assert_eq!(s.find_all(b"aa"), vec![0, 1, 2]);
    assert_eq!(s.find_all(b"aaaa"), vec![0]);
    assert_eq!(s.count(b"a"), 4);
}

#[test]
fn banana_queries() {
    let s = build(b"banana");
    assert_eq!(s.find_all(b"ana"), vec![1, 3]);
    assert_eq!(s.find_all(b"a"), vec![1, 3, 5]);
    assert_eq!(s.find_all(b"banana"), vec![0]);
    assert_eq!(s.count(b"na"), 2);
}

#[test]
fn longest_repeated_substring_banana() {
    assert_eq!(build(b"banana").longest_repeated_substring(), Some((1, 3)));
}

#[test]
fn longest_repeated_substring_no_repeat() {
    assert_eq!(build(b"abcdef").longest_repeated_substring(), None);
}

#[test]
fn longest_repeated_substring_ties_pick_smallest_start() {
    // "abxy" repeats at 0 and 4.
    let s = build(b"abxyabxy");
    assert_eq!(s.longest_repeated_substring(), Some((0, 4)));
    let s = build(b"qabzxyab xy");
    // Repeats of length 2: "ab" at 1/6 and "xy" at 4/9; smallest start is 1.
    assert_eq!(s.longest_repeated_substring(), Some((1, 2)));
}

#[test]
fn longest_repeated_substring_matches_brute_force() {
    let mut rng = Lcg(11);
    for _ in 0..30 {
        let len = 1 + (rng.next() % 40) as usize;
        let text = rng.bytes(len, 3);
        let s = build(&text);
        assert_eq!(
            s.longest_repeated_substring(),
            brute_lrs(&text),
            "text {:?}",
            String::from_utf8_lossy(&text)
        );
    }
}

#[test]
fn distinct_substring_counts() {
    assert_eq!(build(b"abc").distinct_substring_count(), 6);
    assert_eq!(build(b"aaa").distinct_substring_count(), 3);
    assert_eq!(build(b"banana").distinct_substring_count(), 15);
}

#[test]
fn distinct_substring_count_matches_btreeset() {
    let mut rng = Lcg(2024);
    for _ in 0..25 {
        let len = 1 + (rng.next() % 60) as usize;
        let text = rng.bytes(len, 3);
        assert_eq!(
            build(&text).distinct_substring_count(),
            brute_distinct(&text)
        );
    }
}

#[test]
fn binary_bytes_including_zero_and_ff() {
    let text: Vec<u8> = vec![0xFF, 0x00, 0xFF, 0x00, 0x00, 0xFF, 0x7F, 0x80, 0xFF];
    let s = build(&text);
    assert_eq!(s.sa(), naive_sa(&text).as_slice());
    assert_sorted_suffixes(&text, s.sa());
    assert_eq!(s.find_all(&[0xFF, 0x00]), vec![0, 2]);
    assert_eq!(s.find_all(&[0x00]), vec![1, 3, 4]);
    assert_eq!(s.find_all(&[0xFF]), vec![0, 2, 5, 8]);
    assert_eq!(s.distinct_substring_count(), brute_distinct(&text));

    let all: Vec<u8> = (0..=255u8).rev().chain(0..=255u8).collect();
    let s = build(&all);
    assert_eq!(s.sa(), naive_sa(&all).as_slice());
    assert_eq!(s.count(&[0x00, 0x00]), 1);
}

#[test]
fn empty_text_is_rejected() {
    assert_eq!(SuffixArray::build(b""), Err(SuffixArrayError::Empty));
    assert_eq!(check_len(0), Err(SuffixArrayError::Empty));
    assert!(!SuffixArrayError::Empty.to_string().is_empty());
}

#[test]
fn over_long_text_is_rejected() {
    assert_eq!(MAX_TEXT_LEN, u32::MAX as usize - 1);
    assert_eq!(check_len(MAX_TEXT_LEN), Ok(()));
    let err = check_len(MAX_TEXT_LEN + 1).unwrap_err();
    assert_eq!(
        err,
        SuffixArrayError::TooLong {
            len: MAX_TEXT_LEN + 1,
            max: MAX_TEXT_LEN
        }
    );
    assert!(err.to_string().contains("exceeds"));
}

#[test]
fn utf8_multibyte_text() {
    let text = "naïve café — naïve café ☕ 日本語日本".as_bytes();
    let s = build(text);
    assert_eq!(s.sa(), naive_sa(text).as_slice());
    assert_eq!(
        s.find_all("naïve".as_bytes()),
        naive_find(text, "naïve".as_bytes())
    );
    assert_eq!(s.count("日本".as_bytes()), 2);
    assert!(s.contains("☕".as_bytes()));
    assert!(!s.contains("ü".as_bytes()));
    assert_eq!(s.text(), text);
}

#[test]
fn build_is_deterministic() {
    let mut rng = Lcg(123);
    let text = rng.bytes(1_000, 3);
    let a = build(&text);
    let b = build(&text);
    assert_eq!(a, b);
    assert_eq!(a.sa(), b.sa());
    assert_eq!(a.lcp(), b.lcp());
}
