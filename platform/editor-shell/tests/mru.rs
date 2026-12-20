//! Integration tests for `editor_shell::mru`.

use editor_shell::mru::{
    FORMAT_VERSION, MAX_CAPACITY, MAX_KEY_BYTES, MIN_CAPACITY, MruEntry, MruError, MruList,
    normalize_key,
};

fn keys(list: &MruList) -> Vec<&str> {
    list.iter().map(|e| e.key.as_str()).collect()
}

#[test]
fn insert_order_newest_first() {
    let mut list = MruList::new(5).expect("valid capacity");
    list.touch("a", "A", 1).unwrap();
    list.touch("b", "B", 2).unwrap();
    list.touch("c", "C", 3).unwrap();

    assert_eq!(list.len(), 3);
    assert!(!list.is_empty());
    assert_eq!(list.capacity(), 5);
    assert_eq!(list.pinned_count(), 0);
    assert_eq!(list.unpinned_count(), 3);
    assert_eq!(keys(&list), vec!["c", "b", "a"]);
    assert_eq!(
        list.entries,
        vec![
            MruEntry {
                key: "c".into(),
                label: "C".into(),
                pinned: false,
                last_used: 3,
            },
            MruEntry {
                key: "b".into(),
                label: "B".into(),
                pinned: false,
                last_used: 2,
            },
            MruEntry {
                key: "a".into(),
                label: "A".into(),
                pinned: false,
                last_used: 1,
            },
        ]
    );
}

#[test]
fn retouch_moves_to_front_and_updates_label_and_timestamp() {
    let mut list = MruList::new(5).unwrap();
    list.touch("a", "A1", 10).unwrap();
    list.touch("b", "B1", 20).unwrap();
    list.touch("c", "C1", 30).unwrap();

    list.touch("a", "A2", 40).unwrap();

    assert_eq!(keys(&list), vec!["a", "c", "b"]);
    let a = list.get("a").expect("a present");
    assert_eq!(a.label, "A2");
    assert_eq!(a.last_used, 40);
}

#[test]
fn older_timestamp_still_moves_to_front() {
    let mut list = MruList::new(4).unwrap();
    list.touch("first", "First", 100).unwrap();
    list.touch("second", "Second", 200).unwrap();
    list.touch("third", "Third", 50).unwrap();
    assert_eq!(keys(&list), vec!["third", "second", "first"]);

    list.touch("first", "First updated", 10).unwrap();
    assert_eq!(keys(&list), vec!["first", "third", "second"]);
    assert_eq!(list.get("first").unwrap().last_used, 10);
    assert_eq!(list.get("first").unwrap().label, "First updated");
}

#[test]
fn eviction_drops_oldest_unpinned() {
    let mut list = MruList::new(3).unwrap();
    list.touch("a", "A", 1).unwrap();
    list.touch("b", "B", 2).unwrap();
    list.touch("c", "C", 3).unwrap();
    // Refresh "a" so "b" becomes the oldest unpinned.
    list.touch("a", "A", 4).unwrap();
    list.touch("d", "D", 5).unwrap();

    assert_eq!(keys(&list), vec!["d", "a", "c"]);
    assert!(list.get("b").is_none());
}

#[test]
fn pinned_survives_eviction_and_stays_in_pin_order() {
    let mut list = MruList::new(2).unwrap();
    list.touch("p1", "P1", 1).unwrap();
    list.touch("p2", "P2", 2).unwrap();
    assert!(list.pin("p1").unwrap());
    assert!(list.pin("p2").unwrap());

    list.touch("u1", "U1", 3).unwrap();
    list.touch("u2", "U2", 4).unwrap();
    list.touch("u3", "U3", 5).unwrap();
    list.touch("u4", "U4", 6).unwrap();

    assert_eq!(list.pinned_count(), 2);
    assert_eq!(list.unpinned_count(), 2);
    assert_eq!(keys(&list), vec!["p1", "p2", "u4", "u3"]);
    assert!(list.get("u1").is_none());
    assert!(list.get("u2").is_none());
}

#[test]
fn pin_when_full_does_not_evict() {
    let mut list = MruList::new(2).unwrap();
    list.touch("a", "A", 1).unwrap();
    list.touch("b", "B", 2).unwrap();
    assert_eq!(list.len(), 2);

    // Pin while unpinned count equals capacity.
    assert!(list.pin("a").unwrap());
    assert_eq!(list.pinned_count(), 1);
    assert_eq!(list.unpinned_count(), 1);
    assert_eq!(keys(&list), vec!["a", "b"]);

    // Fill unpinned again and pin a second entry.
    list.touch("c", "C", 3).unwrap();
    assert!(list.pin("b").unwrap());
    assert_eq!(list.pinned_count(), 2);
    assert_eq!(list.unpinned_count(), 1);

    // Fill unpinned to capacity even when pinned count already equals capacity.
    list.touch("d", "D", 4).unwrap();
    assert!(list.pin("c").unwrap());
    assert_eq!(list.pinned_count(), 3);
    assert_eq!(list.unpinned_count(), 1);
    assert_eq!(keys(&list), vec!["a", "b", "c", "d"]);
}

#[test]
fn pin_missing_and_already_pinned_are_noops() {
    let mut list = MruList::new(3).unwrap();
    list.touch("a", "A", 1).unwrap();
    list.touch("b", "B", 2).unwrap();

    assert!(!list.pin("missing").unwrap());
    assert!(list.pin("a").unwrap());
    assert!(list.pin("b").unwrap());
    // Re-pinning "a" must not move it behind "b".
    assert!(!list.pin("a").unwrap());
    assert_eq!(keys(&list), vec!["a", "b"]);

    assert!(!list.unpin("missing").unwrap());
}

#[test]
fn touch_pinned_updates_in_place_without_changing_pin_order() {
    let mut list = MruList::new(3).unwrap();
    list.touch("p1", "P1", 1).unwrap();
    list.touch("p2", "P2", 2).unwrap();
    list.pin("p1").unwrap();
    list.pin("p2").unwrap();

    list.touch("p1", "P1-renamed", 99).unwrap();
    assert_eq!(keys(&list), vec!["p1", "p2"]);
    let p1 = list.get("p1").unwrap();
    assert!(p1.pinned);
    assert_eq!(p1.label, "P1-renamed");
    assert_eq!(p1.last_used, 99);
}

#[test]
fn unpin_restores_to_unpinned_with_deterministic_key_tiebreak() {
    let mut list = MruList::new(5).unwrap();
    list.touch("m", "M", 20).unwrap();
    list.touch("b", "B", 20).unwrap();
    list.touch("z", "Z", 20).unwrap();
    list.touch("older", "Older", 5).unwrap();
    list.touch("newer", "Newer", 50).unwrap();

    list.pin("b").unwrap();
    list.pin("z").unwrap();
    list.pin("older").unwrap();

    // Unpinning "b" places it before "m" (same timestamp 20, "b" < "m").
    assert!(list.unpin("b").unwrap());
    assert!(!list.unpin("b").unwrap());
    assert_eq!(keys(&list), vec!["z", "older", "newer", "b", "m"]);

    // Unpinning "z" places it after "m" (same timestamp 20, "m" < "z").
    assert!(list.unpin("z").unwrap());
    assert_eq!(keys(&list), vec!["older", "newer", "b", "m", "z"]);

    // Unpinning "older" places it at the end (timestamp 5).
    assert!(list.unpin("older").unwrap());
    assert_eq!(keys(&list), vec!["newer", "b", "m", "z", "older"]);
}

#[test]
fn unpin_when_full_enforces_capacity() {
    let mut list = MruList::new(2).unwrap();
    list.touch("p", "P", 100).unwrap();
    list.pin("p").unwrap();
    list.touch("a", "A", 10).unwrap();
    list.touch("b", "B", 20).unwrap();

    assert!(list.unpin("p").unwrap());
    assert_eq!(list.pinned_count(), 0);
    assert_eq!(list.unpinned_count(), 2);
    assert_eq!(keys(&list), vec!["p", "b"]);
    assert!(list.get("a").is_none());
}

#[test]
fn clear_unpinned_preserves_pinned() {
    let mut list = MruList::new(5).unwrap();
    list.touch("p1", "P1", 1).unwrap();
    list.touch("u1", "U1", 2).unwrap();
    list.touch("p2", "P2", 3).unwrap();
    list.touch("u2", "U2", 4).unwrap();
    list.pin("p1").unwrap();
    list.pin("p2").unwrap();

    assert_eq!(list.clear_unpinned(), 2);
    assert_eq!(keys(&list), vec!["p1", "p2"]);
    assert_eq!(list.clear_unpinned(), 0);
}

#[test]
fn normalization_equivalence_windows_and_posix() {
    let expected = "c:/a/b";
    let variants = [
        r"C:\a\b",
        r"c:\a\b\",
        r"C:\\a\\\b\\",
        "C:/a/b",
        "c:/a//b/",
        "C:/a///b///",
        r"c:\a/b\",
    ];
    for v in variants {
        assert_eq!(normalize_key(v).unwrap(), expected, "variant {v:?}");
    }

    let mut list = MruList::new(5).unwrap();
    list.touch(r"C:\a\b", "First", 1).unwrap();
    list.touch("c:/a//b/", "Second", 2).unwrap();
    assert_eq!(list.len(), 1);
    let entry = list.get(r"C:\a\b\").expect("equivalent lookup");
    assert_eq!(entry.key, "c:/a/b");
    assert_eq!(entry.label, "Second");
    assert_eq!(entry.last_used, 2);
    assert!(list.pin("c:/a/b").unwrap());
    assert!(list.unpin(r"C:\a\b\").unwrap());
}

#[test]
fn normalization_edge_cases_roots_and_schemes() {
    assert_eq!(normalize_key("/").unwrap(), "/");
    assert_eq!(normalize_key("///").unwrap(), "/");
    assert_eq!(normalize_key(r"\\").unwrap(), "/");
    assert_eq!(normalize_key(r"C:\").unwrap(), "c:/");
    assert_eq!(normalize_key("C:///").unwrap(), "c:/");
    assert_eq!(normalize_key("D:").unwrap(), "d:");
    assert_eq!(normalize_key("A:item").unwrap(), "A:item");
    assert_eq!(
        normalize_key("S3://bucket//key/").unwrap(),
        "S3:/bucket/key"
    );
    assert_eq!(normalize_key("relative/path/").unwrap(), "relative/path");
}

#[test]
fn remove_existing_and_missing_key() {
    let mut list = MruList::new(4).unwrap();
    list.touch(r"C:\docs\a.txt", "A", 1).unwrap();
    list.touch(r"C:\docs\b.txt", "B", 2).unwrap();

    assert!(list.remove("c:/docs/missing.txt").is_none());
    assert!(list.remove("").is_none());
    assert!(list.remove("bad\nkey").is_none());
    assert_eq!(list.len(), 2);

    let removed = list.remove("c:/docs/a.txt").expect("a removed");
    assert_eq!(removed.key, "c:/docs/a.txt");
    assert_eq!(removed.label, "A");
    assert_eq!(keys(&list), vec!["c:/docs/b.txt"]);
}

#[test]
fn prefix_search_ascii_case_insensitive_and_display_order() {
    let mut list = MruList::new(10).unwrap();
    list.touch(r"C:\Projects\Forge\a.rs", "A", 1).unwrap();
    list.touch(r"C:\Projects\Other\b.rs", "B", 2).unwrap();
    list.touch(r"D:\Notes\todo.md", "Todo", 3).unwrap();
    list.touch(r"c:/projects/forge/z.rs", "Z", 4).unwrap();
    assert!(list.pin(r"C:\Projects\Forge\a.rs").unwrap());

    let found: Vec<&str> = list
        .find_by_prefix("C:/PROJECTS/FORGE")
        .into_iter()
        .map(|e| e.key.as_str())
        .collect();
    // Pinned "a.rs" precedes unpinned "z.rs".
    assert_eq!(
        found,
        vec!["c:/Projects/Forge/a.rs", "c:/projects/forge/z.rs"]
    );

    let all: Vec<&str> = list
        .find_by_prefix("")
        .into_iter()
        .map(|e| e.key.as_str())
        .collect();
    assert_eq!(all.len(), 4);

    assert!(list.find_by_prefix("z:/none").is_empty());
}

#[test]
fn prefix_search_slash_boundary_and_invalid_prefix() {
    let mut list = MruList::new(5).unwrap();
    list.touch("c:/proj/main.rs", "Main", 1).unwrap();
    list.touch("c:/proj2/lib.rs", "Lib", 2).unwrap();
    list.touch("c:/café/menu.txt", "Menu", 3).unwrap();

    let found: Vec<&str> = list
        .find_by_prefix(r"C:\PROJ\")
        .into_iter()
        .map(|e| e.key.as_str())
        .collect();
    assert_eq!(found, vec!["c:/proj/main.rs"]);

    // Non-ASCII bytes remain exact (case-insensitive matching is ASCII-only).
    assert_eq!(list.find_by_prefix("C:/CAFÉ").len(), 0);
    assert_eq!(list.find_by_prefix("C:/CAFé").len(), 1);

    // Control characters fail closed with empty results.
    assert!(list.find_by_prefix("c:/\0").is_empty());
    assert!(list.find_by_prefix("c:/\n").is_empty());
}

#[test]
fn text_round_trip_with_tabs_newlines_backslashes_and_unicode() {
    let mut list = MruList::new(10).unwrap();
    list.touch("c:/a/one", "Tab\there\nNewline\r\nEnd", 10)
        .unwrap();
    list.touch("c:/a/two", r"Literal \t \n \r \\ slashes", 20)
        .unwrap();
    list.touch("c:/a/three", "", 30).unwrap();
    list.touch("c:/a/four", "Ctrl\x00\x07\x1f\x7f & Café", 40)
        .unwrap();
    list.pin("c:/a/one").unwrap();

    let text = list.to_text();
    assert!(text.starts_with(&format!("{FORMAT_VERSION}\n")));
    assert!(text.contains(r"Tab\there\nNewline\r\nEnd"));
    assert!(text.contains(r"Literal \\t \\n \\r \\\\ slashes"));
    assert!(text.contains(r"\x00\x07\x1f\x7f"));
    assert_eq!(text.lines().count(), 5);

    let (loaded, truncated) = MruList::from_text(&text, 10).unwrap();
    assert_eq!(truncated, 0);
    assert_eq!(loaded, list);
    assert_eq!(loaded.to_text(), text);
}

#[test]
fn text_round_trip_preserves_non_monotonic_timestamps_and_pin_order() {
    let mut list = MruList::new(5).unwrap();
    list.touch("p2", "P2", 999).unwrap();
    list.touch("p1", "P1", 1).unwrap();
    list.pin("p2").unwrap();
    list.pin("p1").unwrap();
    list.touch("u1", "U1", 500).unwrap();
    list.touch("u2", "U2", 5).unwrap();

    let text = list.to_text();
    let (loaded, truncated) = MruList::from_text(&text, 5).unwrap();
    assert_eq!(truncated, 0);
    assert_eq!(loaded, list);
    assert_eq!(keys(&loaded), vec!["p2", "p1", "u2", "u1"]);
}

#[test]
fn text_round_trip_empty_list_and_crlf_input() {
    let empty = MruList::new(3).unwrap();
    let text = empty.to_text();
    assert_eq!(text, "v1\n");

    let (loaded, truncated) = MruList::from_text(&text, 3).unwrap();
    assert_eq!(truncated, 0);
    assert_eq!(loaded, empty);

    let (loaded_no_nl, truncated) = MruList::from_text("v1", 3).unwrap();
    assert_eq!(truncated, 0);
    assert_eq!(loaded_no_nl, empty);

    let crlf = "v1\r\nc:/a\tLabel A\t1\t10\r\nc:/b\tLabel B\t0\t20\r\n";
    let (loaded_crlf, truncated) = MruList::from_text(crlf, 5).unwrap();
    assert_eq!(truncated, 0);
    assert_eq!(keys(&loaded_crlf), vec!["c:/a", "c:/b"]);
}

#[test]
fn from_text_rejects_missing_and_unknown_version() {
    assert_eq!(MruList::from_text("", 5), Err(MruError::MissingHeader));
    assert_eq!(
        MruList::from_text("v2\n", 5),
        Err(MruError::UnsupportedVersion("v2".into()))
    );
    assert_eq!(
        MruList::from_text("v0\nc:/a\tA\t0\t1\n", 5),
        Err(MruError::UnsupportedVersion("v0".into()))
    );
    assert_eq!(
        MruList::from_text("v1 extra\n", 5),
        Err(MruError::UnsupportedVersion("v1 extra".into()))
    );
}

#[test]
fn from_text_rejects_malformed_lines_and_bad_escapes() {
    let cases = [
        "v1\nonly_one_field\n",
        "v1\na\tb\t0\n",
        "v1\na\tb\t0\t1\textra\n",
        "v1\na\tb\t2\t1\n",
        "v1\na\tb\ttrue\t1\n",
        "v1\na\tb\t0\t-1\n",
        "v1\na\tb\t0\t+1\n",
        "v1\na\tb\t0\tnotanumber\n",
        "v1\na\tb\t0\t99999999999999999999999999\n",
        "v1\n\na\tb\t0\t1\n",
        "v1\na\tb\t0\t1\n\n",
        "v1\na\ttrailing\\\t0\t1\n",
        "v1\na\tbad\\qescape\t0\t1\n",
        "v1\na\tbad\\x2g\t0\t1\n",
        "v1\na\tbad\\x41\t0\t1\n",
        "v1\na\tembedded\rcr\t0\t1\n",
        "v1\rheader\n",
    ];
    for case in cases {
        let err = MruList::from_text(case, 5).expect_err(&format!("should reject {case:?}"));
        assert!(
            matches!(err, MruError::MalformedLine { .. }),
            "expected MalformedLine for {case:?}, got {err:?}"
        );
    }
}

#[test]
fn from_text_rejects_control_chars_in_keys_raw_and_escaped() {
    let cases = [
        "v1\na\\nb\tLabel\t0\t1\n",
        "v1\na\\tb\tLabel\t0\t1\n",
        "v1\na\\rb\tLabel\t0\t1\n",
        "v1\na\\x00b\tLabel\t0\t1\n",
        "v1\na\\x1fb\tLabel\t0\t1\n",
        "v1\na\\x7fb\tLabel\t0\t1\n",
        "v1\na\x00b\tLabel\t0\t1\n",
        "v1\na\u{0085}b\tLabel\t0\t1\n",
    ];
    for case in cases {
        assert_eq!(
            MruList::from_text(case, 5),
            Err(MruError::ControlCharInKey),
            "case {case:?}"
        );
    }
}

#[test]
fn from_text_rejects_duplicate_normalized_keys() {
    let text = "v1\nC:\\\\a\\\\b\tFirst\t0\t1\nc:/a/b/\tSecond\t0\t2\n";
    assert_eq!(
        MruList::from_text(text, 5),
        Err(MruError::DuplicateKey {
            line: 3,
            key: "c:/a/b".into(),
        })
    );
}

#[test]
fn from_text_truncates_over_capacity_unpinned_and_preserves_pinned() {
    let text = concat!(
        "v1\n",
        "u1\tU1\t0\t10\n",
        "p1\tP1\t1\t1\n",
        "u2\tU2\t0\t20\n",
        "p2\tP2\t1\t2\n",
        "u3\tU3\t0\t30\n",
        "p3\tP3\t1\t3\n",
        "u4\tU4\t0\t40\n",
    );
    let (loaded, truncated) = MruList::from_text(text, 2).unwrap();
    assert_eq!(truncated, 2);
    assert_eq!(loaded.pinned_count(), 3);
    assert_eq!(loaded.unpinned_count(), 2);
    assert_eq!(keys(&loaded), vec!["p1", "p2", "p3", "u1", "u2"]);
}

#[test]
fn capacity_bounds_validation() {
    assert_eq!(
        MruList::new(0),
        Err(MruError::InvalidCapacity { capacity: 0 })
    );
    assert_eq!(
        MruList::new(MAX_CAPACITY + 1),
        Err(MruError::InvalidCapacity {
            capacity: MAX_CAPACITY + 1,
        })
    );
    assert_eq!(
        MruList::from_text("v1\n", 0),
        Err(MruError::InvalidCapacity { capacity: 0 })
    );
    assert_eq!(
        MruList::from_text("v1\n", MAX_CAPACITY + 1),
        Err(MruError::InvalidCapacity {
            capacity: MAX_CAPACITY + 1,
        })
    );

    let min = MruList::new(MIN_CAPACITY).unwrap();
    assert_eq!(min.capacity(), MIN_CAPACITY);
    let max = MruList::new(MAX_CAPACITY).unwrap();
    assert_eq!(max.capacity(), MAX_CAPACITY);
}

#[test]
fn key_validation_empty_too_long_and_control_chars() {
    let mut list = MruList::new(5).unwrap();

    assert_eq!(list.touch("", "Empty", 1), Err(MruError::EmptyKey));
    assert_eq!(normalize_key(""), Err(MruError::EmptyKey));

    let exact_max = "a".repeat(MAX_KEY_BYTES);
    assert!(list.touch(&exact_max, "Max", 2).is_ok());
    assert_eq!(list.len(), 1);

    let too_long = "a".repeat(MAX_KEY_BYTES + 1);
    assert_eq!(
        list.touch(&too_long, "TooLong", 3),
        Err(MruError::KeyTooLong {
            len: MAX_KEY_BYTES + 1,
            max: MAX_KEY_BYTES,
        })
    );
    // Failed validation must not mutate existing entries.
    assert_eq!(list.len(), 1);

    for bad in ["a\0b", "a\tb", "a\nb", "a\rb", "a\x1fb", "a\x7fb"] {
        assert_eq!(
            list.touch(bad, "Bad", 4),
            Err(MruError::ControlCharInKey),
            "bad key {bad:?}"
        );
        assert_eq!(
            list.pin(bad),
            Err(MruError::ControlCharInKey),
            "bad pin key {bad:?}"
        );
        assert_eq!(
            list.unpin(bad),
            Err(MruError::ControlCharInKey),
            "bad unpin key {bad:?}"
        );
    }
    assert_eq!(list.len(), 1);
}

#[test]
fn error_display_messages_are_non_empty() {
    let errors = [
        MruError::InvalidCapacity { capacity: 0 },
        MruError::EmptyKey,
        MruError::KeyTooLong {
            len: 5000,
            max: MAX_KEY_BYTES,
        },
        MruError::ControlCharInKey,
        MruError::MissingHeader,
        MruError::UnsupportedVersion("v9".into()),
        MruError::MalformedLine {
            line: 2,
            detail: "bad field".into(),
        },
        MruError::DuplicateKey {
            line: 3,
            key: "c:/a".into(),
        },
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
    }
}
