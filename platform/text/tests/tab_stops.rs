use std::collections::BTreeSet;
use text::tab_stops::{TabError, TabStops, byte_to_column, column_to_byte, expand_tabs};

fn char_boundaries(s: &str) -> Vec<usize> {
    s.char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(s.len()))
        .collect()
}

#[test]
fn uniform_width_4_basics() {
    let stops = TabStops::Uniform(4);
    assert_eq!(expand_tabs("\tx", &stops).unwrap(), "    x");
    assert_eq!(expand_tabs("a\tb", &stops).unwrap(), "a   b");
    assert_eq!(expand_tabs("ab\tc", &stops).unwrap(), "ab  c");
    assert_eq!(expand_tabs("abc\td", &stops).unwrap(), "abc d");
    assert_eq!(expand_tabs("a\tbc\td", &stops).unwrap(), "a   bc  d");
}

#[test]
fn uniform_width_8_basics() {
    let stops = TabStops::Uniform(8);
    assert_eq!(expand_tabs("\tx", &stops).unwrap(), "        x");
    assert_eq!(expand_tabs("hi\tthere", &stops).unwrap(), "hi      there");
    assert_eq!(expand_tabs("1234567\t8", &stops).unwrap(), "1234567 8");
}

#[test]
fn uniform_width_1_maps_tab_to_single_space() {
    let stops = TabStops::Uniform(1);
    assert_eq!(expand_tabs("\t", &stops).unwrap(), " ");
    assert_eq!(expand_tabs("a\tb\tc", &stops).unwrap(), "a b c");
    assert_eq!(stops.next_stop(0).unwrap(), 1);
    assert_eq!(stops.next_stop(42).unwrap(), 43);
}

#[test]
fn tab_at_stop_boundary_advances_full_width() {
    let s4 = TabStops::Uniform(4);
    assert_eq!(s4.next_stop(4).unwrap(), 8);
    assert_eq!(expand_tabs("abcd\te", &s4).unwrap(), "abcd    e");
    assert_eq!(expand_tabs("abcdefgh\ti", &s4).unwrap(), "abcdefgh    i");

    let s8 = TabStops::Uniform(8);
    assert_eq!(s8.next_stop(8).unwrap(), 16);
    assert_eq!(
        expand_tabs("12345678\t9", &s8).unwrap(),
        "12345678        9"
    );

    let custom = TabStops::Custom {
        stops: vec![3, 7],
        then_every: 5,
    };
    assert_eq!(custom.next_stop(3).unwrap(), 7);
    assert_eq!(custom.next_stop(7).unwrap(), 12);
    assert_eq!(custom.next_stop(12).unwrap(), 17);
}

#[test]
fn consecutive_tabs_advance_one_stop_each() {
    let s4 = TabStops::Uniform(4);
    assert_eq!(expand_tabs("\t\t\t", &s4).unwrap(), "            ");
    assert_eq!(expand_tabs("a\t\tb", &s4).unwrap(), "a       b");
    assert_eq!(byte_to_column("a\t\tb", 2, &s4).unwrap(), 4);
    assert_eq!(byte_to_column("a\t\tb", 3, &s4).unwrap(), 8);
    assert_eq!(byte_to_column("a\t\tb", 4, &s4).unwrap(), 9);
}

#[test]
fn tab_after_multibyte_chars_counts_scalars() {
    let s4 = TabStops::Uniform(4);
    // 'é' is 2 bytes (1 scalar), '日' is 3 bytes (1 scalar), '😀' is 4 bytes (1 scalar).
    let line = "é日😀\t!";
    let tab_byte = "é日😀".len();
    assert_eq!(tab_byte, 9);
    assert_eq!(byte_to_column(line, tab_byte, &s4).unwrap(), 3);
    assert_eq!(byte_to_column(line, tab_byte + 1, &s4).unwrap(), 4);
    assert_eq!(expand_tabs(line, &s4).unwrap(), "é日😀 !");
}

#[test]
fn custom_stops_then_uniform_continuation() {
    let stops = TabStops::Custom {
        stops: vec![2, 5, 10],
        then_every: 4,
    };
    let expected = [
        (0, 2),
        (1, 2),
        (2, 5),
        (4, 5),
        (5, 10),
        (9, 10),
        (10, 14),
        (11, 14),
        (13, 14),
        (14, 18),
        (18, 22),
    ];
    for (col, want) in expected {
        assert_eq!(stops.next_stop(col).unwrap(), want, "col={col}");
    }

    // "a" -> col 1, \t -> 2 (1 sp); "bcd" -> 5, \t -> 10 (5 sp); \t -> 14 (4 sp); \t -> 18 (4 sp); "z" -> 19
    let line = "a\tbcd\t\t\tz";
    let expanded = expand_tabs(line, &stops).unwrap();
    assert_eq!(expanded, "a bcd             z");
    assert_eq!(expanded.chars().count(), 19);
}

#[test]
fn custom_empty_stops_behaves_like_uniform_continuation() {
    let custom = TabStops::Custom {
        stops: vec![],
        then_every: 4,
    };
    let uniform = TabStops::Uniform(4);
    assert!(custom.validate().is_ok());

    for col in 0..=25 {
        assert_eq!(custom.next_stop(col), uniform.next_stop(col));
    }

    let line = "\ta\tbb\tccc\tdddd\t";
    assert_eq!(
        expand_tabs(line, &custom).unwrap(),
        expand_tabs(line, &uniform).unwrap()
    );
}

#[test]
fn next_stop_large_columns_and_overflow() {
    let s4 = TabStops::Uniform(4);
    assert_eq!(s4.next_stop(u32::MAX - 4).unwrap(), u32::MAX - 3);
    assert_eq!(s4.next_stop(u32::MAX - 3), Err(TabError::ColumnOutOfRange));
    assert_eq!(s4.next_stop(u32::MAX), Err(TabError::ColumnOutOfRange));

    let s1 = TabStops::Uniform(1);
    assert_eq!(s1.next_stop(u32::MAX - 1).unwrap(), u32::MAX);
    assert_eq!(s1.next_stop(u32::MAX), Err(TabError::ColumnOutOfRange));

    let smax = TabStops::Uniform(u32::MAX);
    assert_eq!(smax.next_stop(0).unwrap(), u32::MAX);
    assert_eq!(smax.next_stop(u32::MAX - 1).unwrap(), u32::MAX);
    assert_eq!(smax.next_stop(u32::MAX), Err(TabError::ColumnOutOfRange));

    let custom = TabStops::Custom {
        stops: vec![2, 10],
        then_every: 4,
    };
    // Largest stop `10 + 4k <= u32::MAX` is `4294967294 = u32::MAX - 1`.
    assert_eq!(custom.next_stop(u32::MAX - 6).unwrap(), u32::MAX - 5);
    assert_eq!(custom.next_stop(u32::MAX - 5).unwrap(), u32::MAX - 1);
    assert_eq!(custom.next_stop(u32::MAX - 2).unwrap(), u32::MAX - 1);
    assert_eq!(
        custom.next_stop(u32::MAX - 1),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(custom.next_stop(u32::MAX), Err(TabError::ColumnOutOfRange));

    let custom_max_step = TabStops::Custom {
        stops: vec![10],
        then_every: u32::MAX,
    };
    assert_eq!(
        custom_max_step.next_stop(10),
        Err(TabError::ColumnOutOfRange)
    );
}

#[test]
fn tab_overflow_errors_in_mapping_and_expansion() {
    let stops = TabStops::Uniform(u32::MAX);
    assert_eq!(byte_to_column("\t\t", 0, &stops), Ok(0));
    assert_eq!(byte_to_column("\t\t", 1, &stops), Ok(u32::MAX));
    assert_eq!(
        byte_to_column("\t\t", 2, &stops),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(column_to_byte("\t\t", 0, &stops), Ok(0));
    assert_eq!(column_to_byte("\t\t", 1, &stops), Ok(0));
    assert_eq!(column_to_byte("\t\t", u32::MAX, &stops), Ok(1));
    assert_eq!(expand_tabs("\t\t", &stops), Err(TabError::ColumnOutOfRange));
}

#[test]
fn expansion_length_equals_byte_to_column_at_end() {
    let configs = [
        TabStops::Uniform(1),
        TabStops::Uniform(3),
        TabStops::Uniform(4),
        TabStops::Uniform(8),
        TabStops::Custom {
            stops: vec![1, 4, 5, 12],
            then_every: 6,
        },
        TabStops::Custom {
            stops: vec![],
            then_every: 5,
        },
    ];
    let lines = [
        "",
        "plain",
        "\t",
        "\t\t\t",
        "a\tb\tc",
        "é\t日\t😀\t!",
        "1234\t5678\t9",
        "foo\r\tbar",
    ];
    for stops in &configs {
        for line in &lines {
            let expanded = expand_tabs(line, stops).unwrap();
            let end_col = byte_to_column(line, line.len(), stops).unwrap();
            assert_eq!(
                expanded.chars().count(),
                end_col as usize,
                "stops={stops:?}, line={line:?}"
            );
        }
    }
}

#[test]
fn round_trip_byte_column_sweep() {
    let configs = [
        TabStops::Uniform(4),
        TabStops::Uniform(8),
        TabStops::Custom {
            stops: vec![2, 5, 11],
            then_every: 3,
        },
    ];
    let lines = [
        "",
        "abc",
        "\t",
        "\t\ta\t",
        "αβ\tγδε\t日本語\t🚀🎉\tend",
        "lead\r\tmid\t\ttail",
    ];
    for stops in &configs {
        for line in &lines {
            let mut prev_col = None;
            for b in char_boundaries(line) {
                let col = byte_to_column(line, b, stops).unwrap();
                if let Some(prev) = prev_col {
                    assert!(col > prev, "columns must strictly increase across chars");
                }
                let round_tripped = column_to_byte(line, col, stops).unwrap();
                assert_eq!(
                    round_tripped, b,
                    "round-trip failed for stops={stops:?}, line={line:?}, b={b}, col={col}"
                );
                prev_col = Some(col);
            }
        }
    }
}

#[test]
fn column_inside_tab_span_maps_to_tab_byte() {
    let stops = TabStops::Uniform(4);
    let line = "a\tb\tc";
    // 'a' at byte 0 (col 0)
    // '\t' at byte 1 (cols 1..4)
    // 'b' at byte 2 (col 4)
    // '\t' at byte 3 (cols 5..8)
    // 'c' at byte 4 (col 8)
    // end at byte 5 (col 9)
    assert_eq!(column_to_byte(line, 0, &stops), Ok(0));
    for c in 1..4 {
        assert_eq!(column_to_byte(line, c, &stops), Ok(1), "col={c}");
    }
    assert_eq!(column_to_byte(line, 4, &stops), Ok(2));
    for c in 5..8 {
        assert_eq!(column_to_byte(line, c, &stops), Ok(3), "col={c}");
    }
    assert_eq!(column_to_byte(line, 8, &stops), Ok(4));
    assert_eq!(column_to_byte(line, 9, &stops), Ok(5));
}

#[test]
fn column_past_end_returns_error() {
    let stops = TabStops::Uniform(4);
    assert_eq!(
        column_to_byte("", 1, &stops),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(
        column_to_byte("abc", 4, &stops),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(
        column_to_byte("a\tb", 6, &stops),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(
        column_to_byte("\t", 5, &stops),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(
        column_to_byte("a\tb", u32::MAX, &stops),
        Err(TabError::ColumnOutOfRange)
    );
}

#[test]
fn non_char_boundary_and_out_of_bounds_bytes_error() {
    let stops = TabStops::Uniform(4);
    let line = "é日😀";
    // 'é': 0..2, '日': 2..5, '😀': 5..9
    for bad in [1, 3, 4, 6, 7, 8, 10, usize::MAX] {
        assert_eq!(
            byte_to_column(line, bad, &stops),
            Err(TabError::NotCharBoundary),
            "byte={bad}"
        );
    }
    assert_eq!(
        byte_to_column("", 1, &stops),
        Err(TabError::NotCharBoundary)
    );
}

#[test]
fn newline_returns_error_everywhere() {
    let stops = TabStops::Uniform(4);
    for line in ["\n", "a\nb", "abc\n", "\na\tb", "a\t\r\n"] {
        assert_eq!(expand_tabs(line, &stops), Err(TabError::Newline));
        assert_eq!(byte_to_column(line, 0, &stops), Err(TabError::Newline));
        assert_eq!(column_to_byte(line, 0, &stops), Err(TabError::Newline));
    }
}

#[test]
fn carriage_return_is_regular_single_column_char() {
    let stops = TabStops::Uniform(4);
    let line = "a\r\tb";
    assert_eq!(expand_tabs(line, &stops).unwrap(), "a\r  b");
    assert_eq!(byte_to_column(line, 1, &stops), Ok(1));
    assert_eq!(byte_to_column(line, 2, &stops), Ok(2));
    assert_eq!(byte_to_column(line, 3, &stops), Ok(4));
    assert_eq!(column_to_byte(line, 1, &stops), Ok(1));
    assert_eq!(column_to_byte(line, 3, &stops), Ok(2));
    assert_eq!(column_to_byte(line, 4, &stops), Ok(3));
}

#[test]
fn validation_errors_cover_all_invalid_configs() {
    let cases = [
        (TabStops::Uniform(0), TabError::ZeroWidth),
        (
            TabStops::Custom {
                stops: vec![4, 8],
                then_every: 0,
            },
            TabError::ZeroWidth,
        ),
        (
            TabStops::Custom {
                stops: vec![],
                then_every: 0,
            },
            TabError::ZeroWidth,
        ),
        (
            TabStops::Custom {
                stops: vec![0, 4],
                then_every: 4,
            },
            TabError::ZeroStop,
        ),
        (
            TabStops::Custom {
                stops: vec![4, 0],
                then_every: 4,
            },
            TabError::ZeroStop,
        ),
        (
            TabStops::Custom {
                stops: vec![4, 4, 8],
                then_every: 4,
            },
            TabError::DuplicateStop,
        ),
        (
            TabStops::Custom {
                stops: vec![8, 4],
                then_every: 4,
            },
            TabError::UnsortedStops,
        ),
        (
            TabStops::Custom {
                stops: vec![2, 9, 5],
                then_every: 4,
            },
            TabError::UnsortedStops,
        ),
    ];

    for (stops, expected) in cases {
        assert_eq!(stops.validate(), Err(expected), "{stops:?}");
        assert_eq!(stops.next_stop(0), Err(expected), "{stops:?}");
        assert_eq!(expand_tabs("a\tb", &stops), Err(expected), "{stops:?}");
        assert_eq!(
            byte_to_column("a\tb", 0, &stops),
            Err(expected),
            "{stops:?}"
        );
        assert_eq!(
            column_to_byte("a\tb", 0, &stops),
            Err(expected),
            "{stops:?}"
        );
    }
}

#[test]
fn empty_line_behavior() {
    let stops = TabStops::Uniform(4);
    assert_eq!(expand_tabs("", &stops).unwrap(), "");
    assert_eq!(byte_to_column("", 0, &stops).unwrap(), 0);
    assert_eq!(column_to_byte("", 0, &stops).unwrap(), 0);
    assert_eq!(
        column_to_byte("", 1, &stops),
        Err(TabError::ColumnOutOfRange)
    );
    assert_eq!(
        byte_to_column("", 1, &stops),
        Err(TabError::NotCharBoundary)
    );
}

#[test]
fn tab_free_and_expanded_lines_are_idempotent() {
    let stops = TabStops::Custom {
        stops: vec![3, 7, 15],
        then_every: 4,
    };
    let tab_free = ["", "hello world", "   spaces only   ", "é日😀\r!"];
    for line in tab_free {
        let once = expand_tabs(line, &stops).unwrap();
        assert_eq!(once, line);
        let twice = expand_tabs(&once, &stops).unwrap();
        assert_eq!(twice, line);
    }

    let with_tabs = "\ta\tbb\t\t日本語\t!";
    let once = expand_tabs(with_tabs, &stops).unwrap();
    let twice = expand_tabs(&once, &stops).unwrap();
    assert_eq!(twice, once);
}

#[test]
fn determinism_across_repeated_calls() {
    let stops = TabStops::Custom {
        stops: vec![2, 6, 11],
        then_every: 5,
    };
    let line = "α\tβγ\t\tδ😀\tε";
    let baseline_expanded = expand_tabs(line, &stops).unwrap();
    let baseline_cols: Vec<u32> = char_boundaries(line)
        .into_iter()
        .map(|b| byte_to_column(line, b, &stops).unwrap())
        .collect();
    let end_col = *baseline_cols.last().unwrap();
    let baseline_bytes: Vec<usize> = (0..=end_col)
        .map(|c| column_to_byte(line, c, &stops).unwrap())
        .collect();

    for _ in 0..10 {
        assert_eq!(expand_tabs(line, &stops).unwrap(), baseline_expanded);
        let cols: Vec<u32> = char_boundaries(line)
            .into_iter()
            .map(|b| byte_to_column(line, b, &stops).unwrap())
            .collect();
        assert_eq!(cols, baseline_cols);
        let bytes: Vec<usize> = (0..=end_col)
            .map(|c| column_to_byte(line, c, &stops).unwrap())
            .collect();
        assert_eq!(bytes, baseline_bytes);
    }
}

#[test]
fn error_display_messages_are_nonempty_and_distinct() {
    let variants = [
        TabError::ZeroWidth,
        TabError::UnsortedStops,
        TabError::DuplicateStop,
        TabError::ZeroStop,
        TabError::ColumnOutOfRange,
        TabError::NotCharBoundary,
        TabError::Newline,
    ];
    let mut messages = BTreeSet::new();
    for err in variants {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        assert!(messages.insert(msg), "duplicate Display text for {err:?}");
    }
}
