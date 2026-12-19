use std::collections::BTreeMap;

use debugger_profiler::dap::{self, JsonValue};
use debugger_profiler::{CallTreeView, PerfImportStats, StackProfiler};

fn parse_object<'a>(val: &'a JsonValue, ctx: &str) -> &'a BTreeMap<String, JsonValue> {
    val.as_object()
        .unwrap_or_else(|| panic!("{ctx}: expected JSON object, got {val:?}"))
}

fn parse_array<'a>(val: &'a JsonValue, ctx: &str) -> &'a [JsonValue] {
    val.as_array()
        .unwrap_or_else(|| panic!("{ctx}: expected JSON array, got {val:?}"))
}

#[test]
fn perf_script_three_records_with_kernel_and_unknown_exact_folded_text() {
    let fixture = "\
# captured on test host
app_worker 1234/1235 [002] 100.123456:     250000 cpu-clock:
\tffffffff81001234 schedule+0x40 ([kernel.kallsyms])
\t000055aabbcc1122 worker_step+0x1a (/usr/bin/app_worker)
\t000055aabbcc0100 main+0x10 (/usr/bin/app_worker)

app_worker 1234/1235 [002] 100.223456: cpu-clock:
\t00007fff12345678 [unknown] ([unknown])
\t000055aabbcc1122 worker_step+0x24 (/usr/bin/app_worker)
\t000055aabbcc0100 main+0x10 (/usr/bin/app_worker)

app_worker 1234/1235 100.323456:     100000 cycles:
\tffffffff81001234 schedule+0x40 ([k])
\t000055aabbcc1122 worker_step+0x1a (/usr/bin/app_worker)
\t000055aabbcc0100 main+0x10 (/usr/bin/app_worker)
";

    let (profiler, stats) =
        StackProfiler::from_perf_script(fixture, 250).expect("valid perf script");

    assert_eq!(
        stats,
        PerfImportStats {
            samples: 3,
            skipped_empty: 0,
            max_depth: 3,
        }
    );
    assert_eq!(profiler.total_us, 750);

    let expected_folded = "\
main;worker_step;[unknown] 250
main;worker_step;schedule 500";
    assert_eq!(profiler.to_folded_text(), expected_folded);
}

#[test]
fn perf_script_comm_filter_keeps_only_matching_comm_including_multi_word() {
    let fixture = "\
other_proc 100/101 [000] 1.000001: 1000 cycles:
\t0000aaaa00000010 noise_fn+0x4 (/usr/bin/other_proc)

my worker proc 200/201 [001] 1.000002: 1000 cycles:
\t0000bbbb00000020 target_leaf+0x8 (/usr/bin/worker)
\t0000bbbb00000010 target_root+0x4 (/usr/bin/worker)

other_proc 100/101 [000] 1.000003: 1000 cycles:

my worker proc 200/202 [003] 1.000004: cycles:
\t0000bbbb00000030 target_only+0x10 (/usr/bin/worker)
";

    let (profiler, stats) =
        StackProfiler::from_perf_script_filtered(fixture, 100, Some("my worker proc"))
            .expect("filtered import succeeds");

    // Empty record belongs to `other_proc`, so it must not count in `skipped_empty`.
    assert_eq!(
        stats,
        PerfImportStats {
            samples: 2,
            skipped_empty: 0,
            max_depth: 2,
        }
    );
    assert_eq!(profiler.total_us, 200);
    assert_eq!(
        profiler.to_folded_text(),
        "target_only 100\ntarget_root;target_leaf 100"
    );

    let (empty_profiler, empty_stats) =
        StackProfiler::from_perf_script_filtered(fixture, 100, Some("nonexistent"))
            .expect("no-match filter succeeds");
    assert_eq!(empty_profiler.total_us, 0);
    assert_eq!(empty_profiler.to_folded_text(), "");
    assert_eq!(empty_stats, PerfImportStats::default());
}

#[test]
fn perf_script_sanitization_crlf_no_trailing_blank_and_empty_records() {
    // Uses CRLF, no trailing blank line at EOF, semicolons inside symbol names,
    // lowercase +0x and uppercase +0X offsets, [unknown], (deleted) / nested-paren DSO,
    // and two empty records (one mid-stream, one at EOF).
    let fixture = concat!(
        "svc 42/43 [000] 10.5: cycles:\r\n",
        "\r\n",
        "svc 42/43 [000] 10.6: cycles:\r\n",
        "\t0xdeadbeef [unknown] ([unknown])\r\n",
        "\t0x00001234 ns::foo;bar;baz+0X1AbC (/tmp/libfoo (1) (deleted))\r\n",
        "\t0x00000001 entry;point+0x20 (/usr/bin/svc)\r\n",
        "\r\n",
        "svc 42/43 [000] 10.7: cycles:"
    );

    let (profiler, stats) = StackProfiler::from_perf_script(fixture, 50).expect("import succeeds");

    assert_eq!(
        stats,
        PerfImportStats {
            samples: 1,
            skipped_empty: 2,
            max_depth: 3,
        }
    );
    assert_eq!(
        profiler.to_folded_text(),
        "entry:point;ns::foo:bar:baz;[unknown] 50"
    );
}

#[test]
fn perf_script_error_cases_include_line_numbers() {
    // 1. Zero weight rejected.
    let err = StackProfiler::from_perf_script("", 0).expect_err("zero weight must fail");
    assert!(err.contains("weight"), "unexpected error: {err}");

    // 2. Malformed headers on specific lines.
    let bad_headers: &[(&str, &str, &str)] = &[
        ("too few tokens", "# comment\nbadheader\n", "line 2"),
        (
            "missing colon on event",
            "\n\napp 1/2 [0] 1.0: cycles\n",
            "line 3",
        ),
        ("empty event name", "app 1/2 [0] 1.0: :\n", "line 1"),
        (
            "bad timestamp",
            "app 1/2 [0] not_a_time: cycles:\n",
            "line 1",
        ),
        ("bad pid/tid", "app abc/def [0] 1.0: cycles:\n", "line 1"),
        ("missing comm", "123/456 [0] 1.0: cycles:\n", "line 1"),
        (
            "indented frame before header",
            "\n\t0x1000 stray_frame+0x4 (/bin/app)\n",
            "line 2",
        ),
        (
            "missing blank line between records",
            "app 1/2 [0] 1.0: cycles:\n\t0x1000 leaf (/bin/app)\napp 1/2 [0] 2.0: cycles:\n",
            "line 3",
        ),
        (
            "bad frame address",
            "app 1/2 [0] 1.0: cycles:\n\tzzzz leaf (/bin/app)\n",
            "line 2",
        ),
        (
            "missing frame symbol",
            "app 1/2 [0] 1.0: cycles:\n\t0x1000\n",
            "line 2",
        ),
    ];

    for (label, input, expected_line) in bad_headers {
        let err = StackProfiler::from_perf_script(input, 10)
            .expect_err(&format!("expected error for {label}"));
        assert!(
            err.contains(expected_line),
            "case {label}: expected {expected_line:?} in error {err:?}"
        );
    }

    // 3. Overflowing and non-numeric period with line number.
    let overflow_period =
        "\napp 1/2 [0] 1.5: 18446744073709551616 cycles:\n\t0x1000 f (/bin/app)\n";
    let err = StackProfiler::from_perf_script(overflow_period, 10)
        .expect_err("period > u64::MAX must fail");
    assert!(err.contains("line 2"), "unexpected error: {err}");
    assert!(
        err.to_ascii_lowercase().contains("period")
            || err.to_ascii_lowercase().contains("overflow"),
        "unexpected error: {err}"
    );

    let non_numeric_period = "\n\napp 1/2 [0] 1.5: 12x cycles:\n\t0x1000 f (/bin/app)\n";
    let err = StackProfiler::from_perf_script(non_numeric_period, 10)
        .expect_err("non-numeric period must fail");
    assert!(err.contains("line 3"), "unexpected error: {err}");

    // 4. Depth limit: 1024 succeeds, 1025 fails with line number of frame 1025.
    let mut at_limit = String::from("app 1/2 [0] 1.0: cycles:\n");
    for i in 0..1024 {
        at_limit.push_str(&format!("\t{:x} f_{i}+0x0 (/bin/app)\n", 0x1000 + i));
    }
    let (_, stats) =
        StackProfiler::from_perf_script(&at_limit, 1).expect("1024 frames should succeed");
    assert_eq!(stats.max_depth, 1024);

    let mut over_limit = at_limit;
    over_limit.push_str("\t2000 f_overflow+0x0 (/bin/app)\n");
    let err = StackProfiler::from_perf_script(&over_limit, 1)
        .expect_err("1025 frames must exceed depth limit");
    assert!(err.contains("line 1026"), "unexpected error: {err}");
    assert!(
        err.to_ascii_lowercase().contains("depth"),
        "unexpected error: {err}"
    );

    // 5. Checked arithmetic overflow on weight accumulation (reports second header line).
    let overflow_weight = "\
app 1/2 [0] 1.0: cycles:
\t0x1000 f (/bin/app)

app 1/2 [0] 2.0: cycles:
\t0x1000 f (/bin/app)
";
    let err = StackProfiler::from_perf_script(overflow_weight, u64::MAX)
        .expect_err("accumulating 2 * u64::MAX must overflow");
    assert!(err.contains("line 4"), "unexpected error: {err}");
    assert!(
        err.to_ascii_lowercase().contains("overflow"),
        "unexpected error: {err}"
    );
}

#[test]
fn speedscope_json_round_trips_structure_deduplication_and_escaping() {
    let mut profiler = StackProfiler::new();
    let tricky_sym = "sym\"quote\\slash\nline\rret\ttab\u{08}\u{0c}\u{00}\u{1f}_é漢";
    let tricky_name = "prof \"A\" \\ B\n\t\u{01}";
    profiler.record_sample(&["main", "mid", "leaf_a"], 120);
    profiler.record_sample(&["main", "mid", tricky_sym], 80);
    profiler.record_sample(&["main", "other"], 50);

    let json = profiler.to_speedscope_json(tricky_name);
    let root_val = dap::parse_json(&json).expect("speedscope JSON must be valid RFC 8259");
    let root = parse_object(&root_val, "root");

    assert_eq!(
        root.get("$schema").and_then(JsonValue::as_str),
        Some("https://www.speedscope.app/file-format-schema.json")
    );
    assert_eq!(
        root.get("version").and_then(JsonValue::as_str),
        Some("0.0.1")
    );
    assert_eq!(
        root.get("activeProfileIndex").and_then(JsonValue::as_u64),
        Some(0)
    );

    let shared = parse_object(root.get("shared").expect("shared"), "shared");
    let frames = parse_array(
        shared.get("frames").expect("shared.frames"),
        "shared.frames",
    );
    let frame_names: Vec<&str> = frames
        .iter()
        .enumerate()
        .map(|(i, f)| {
            parse_object(f, &format!("shared.frames[{i}]"))
                .get("name")
                .and_then(JsonValue::as_str)
                .expect("frame name string")
        })
        .collect();

    // Unique frames: main, mid, leaf_a, tricky_sym, other -> 5 deduplicated entries.
    assert_eq!(frame_names.len(), 5);
    assert!(frame_names.contains(&tricky_sym));
    assert_eq!(
        frame_names.iter().filter(|&&n| n == "main").count(),
        1,
        "shared.frames must deduplicate repeated frames"
    );
    assert_eq!(
        frame_names.iter().filter(|&&n| n == "mid").count(),
        1,
        "shared.frames must deduplicate repeated frames"
    );

    let profiles = parse_array(root.get("profiles").expect("profiles"), "profiles");
    assert_eq!(profiles.len(), 1);
    let p0 = parse_object(&profiles[0], "profiles[0]");
    assert_eq!(p0.get("type").and_then(JsonValue::as_str), Some("sampled"));
    assert_eq!(
        p0.get("name").and_then(JsonValue::as_str),
        Some(tricky_name)
    );
    assert_eq!(
        p0.get("unit").and_then(JsonValue::as_str),
        Some("microseconds")
    );
    assert_eq!(p0.get("startValue").and_then(JsonValue::as_u64), Some(0));
    assert_eq!(
        p0.get("endValue").and_then(JsonValue::as_u64),
        Some(profiler.total_us)
    );

    let samples = parse_array(p0.get("samples").expect("samples"), "samples");
    let weights = parse_array(p0.get("weights").expect("weights"), "weights");
    assert_eq!(samples.len(), weights.len());
    assert_eq!(samples.len(), 3);

    let weight_sum: u64 = weights
        .iter()
        .map(|w| w.as_u64().expect("weight must be u64"))
        .sum();
    assert_eq!(weight_sum, profiler.total_us);

    // Reconstruct folded stacks from indices + weights and verify exact match.
    let mut reconstructed = StackProfiler::new();
    for (sample_val, weight_val) in samples.iter().zip(weights.iter()) {
        let stack: Vec<&str> = parse_array(sample_val, "sample")
            .iter()
            .map(|id_val| {
                let id = id_val.as_u64().expect("frame index u64") as usize;
                frame_names[id]
            })
            .collect();
        reconstructed.record_sample(&stack, weight_val.as_u64().expect("weight u64"));
    }
    assert_eq!(reconstructed.to_folded_text(), profiler.to_folded_text());
    assert_eq!(reconstructed.total_us, profiler.total_us);

    // Empty profiler still produces valid speedscope JSON.
    let empty_json = StackProfiler::new().to_speedscope_json("empty");
    let empty_val = dap::parse_json(&empty_json).expect("empty speedscope JSON valid");
    let empty_p0 = parse_object(
        &parse_array(
            parse_object(&empty_val, "empty root")
                .get("profiles")
                .expect("profiles"),
            "profiles",
        )[0],
        "empty profiles[0]",
    );
    assert_eq!(
        empty_p0.get("endValue").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert!(parse_array(empty_p0.get("samples").expect("samples"), "samples").is_empty());
    assert!(parse_array(empty_p0.get("weights").expect("weights"), "weights").is_empty());
}

#[test]
fn chrome_trace_json_emits_nested_sequential_x_events_with_escaping() {
    let mut profiler = StackProfiler::new();
    let tricky_sym = "leaf\"q\\s\n\r\t\u{08}\u{0c}\u{00}\u{1f}_é漢";
    profiler.record_sample(&["main", "work", "a"], 100);
    profiler.record_sample(&["main", "work", tricky_sym], 250);
    profiler.record_sample(&["main", "io"], 50);

    let json = profiler.to_chrome_trace_json();
    let root_val = dap::parse_json(&json).expect("chrome trace JSON must be valid RFC 8259");
    let root = parse_object(&root_val, "root");
    let events = parse_array(root.get("traceEvents").expect("traceEvents"), "traceEvents");
    // 3 stacks * 3, 3, 2 frames = 8 events.
    assert_eq!(events.len(), 8);

    // Group events by start timestamp `ts` to verify sequential stacks and parent>=child nesting.
    let mut groups: BTreeMap<u64, Vec<(&str, u64)>> = BTreeMap::new();
    for (idx, ev_val) in events.iter().enumerate() {
        let ev = parse_object(ev_val, &format!("traceEvents[{idx}]"));
        assert_eq!(ev.get("ph").and_then(JsonValue::as_str), Some("X"));
        let name = ev.get("name").and_then(JsonValue::as_str).expect("name");
        let ts = ev.get("ts").and_then(JsonValue::as_u64).expect("ts");
        let dur = ev.get("dur").and_then(JsonValue::as_u64).expect("dur");
        assert!(ev.get("pid").and_then(JsonValue::as_u64).is_some());
        assert!(ev.get("tid").and_then(JsonValue::as_u64).is_some());
        groups.entry(ts).or_default().push((name, dur));
    }

    assert_eq!(groups.len(), 3);

    // Verify sequential non-overlapping layout and containment matching parent >= child.
    let mut expected_ts = 0_u64;
    let mut observed_stacks: Vec<(Vec<&str>, u64)> = Vec::new();
    for (ts, stack_events) in groups {
        assert_eq!(ts, expected_ts, "stacks must be laid out sequentially");
        let parent_dur = stack_events[0].1;
        let parent_end = ts + parent_dur;
        for &(name, dur) in &stack_events[1..] {
            let child_end = ts + dur;
            assert!(
                parent_end >= child_end && parent_dur >= dur,
                "parent duration must contain child {name}"
            );
            assert_eq!(dur, parent_dur);
        }
        expected_ts += parent_dur;
        observed_stacks.push((
            stack_events.into_iter().map(|(n, _)| n).collect(),
            parent_dur,
        ));
    }
    assert_eq!(expected_ts, profiler.total_us);

    // BTreeMap folded order is lexicographic: main;io, main;work;a, main;work;<tricky>.
    assert_eq!(observed_stacks[0], (vec!["main", "io"], 50));
    assert_eq!(observed_stacks[1], (vec!["main", "work", "a"], 100));
    assert_eq!(observed_stacks[2], (vec!["main", "work", tricky_sym], 250));

    // Empty profiler produces valid empty traceEvents.
    let empty_json = StackProfiler::new().to_chrome_trace_json();
    let empty_val = dap::parse_json(&empty_json).expect("empty chrome trace valid");
    let empty_events = parse_array(
        parse_object(&empty_val, "empty root")
            .get("traceEvents")
            .expect("traceEvents"),
        "traceEvents",
    );
    assert!(empty_events.is_empty());
}

#[test]
fn call_tree_view_callers_callees_self_total_recursion_and_absent() {
    let mut profiler = StackProfiler::new();
    // Standard stacks
    profiler.record_sample(&["main", "parse", "lex"], 100);
    profiler.record_sample(&["main", "parse", "ast"], 200);
    profiler.record_sample(&["main", "parse"], 50);
    profiler.record_sample(&["driver", "parse", "lex"], 30);
    // Recursive stack: `rec` appears 3 times in a single stack (non-leaf and leaf).
    profiler.record_sample(&["main", "rec", "rec", "helper", "rec"], 400);
    // Recursive stack where `rec` calls `helper` and `rec` twice without being leaf.
    profiler.record_sample(&["main", "rec", "rec", "leaf"], 100);

    let parse_view = profiler.call_tree_view("parse");
    assert_eq!(parse_view.total_us, 380);
    assert_eq!(parse_view.self_us, 50);
    assert_eq!(
        parse_view.callers,
        BTreeMap::from([("driver".to_string(), 30), ("main".to_string(), 350)])
    );
    assert_eq!(
        parse_view.callees,
        BTreeMap::from([("ast".to_string(), 200), ("lex".to_string(), 130)])
    );

    // Recursive symbol: total_us MUST count each stack only ONCE (400 + 100 = 500, not 1400).
    let rec_view = profiler.call_tree_view("rec");
    assert_eq!(rec_view.total_us, 500);
    assert_eq!(rec_view.self_us, 400);
    assert_eq!(
        rec_view.callers,
        BTreeMap::from([
            ("helper".to_string(), 400),
            ("main".to_string(), 500),
            ("rec".to_string(), 500),
        ])
    );
    assert_eq!(
        rec_view.callees,
        BTreeMap::from([
            ("helper".to_string(), 400),
            ("leaf".to_string(), 100),
            ("rec".to_string(), 500),
        ])
    );

    // Absent symbol returns zeroed CallTreeView.
    assert_eq!(
        profiler.call_tree_view("does_not_exist"),
        CallTreeView::default()
    );
}

#[test]
fn perf_script_to_folded_text_round_trip_preserves_function_totals() {
    let fixture = "\
worker 500/501 [001] 50.100000: 10000 cycles:
\tffffffff81002222 do_syscall_64+0x12 ([kernel.kallsyms])
\t000055aa00002000 sys_write+0x8 (/lib/libc.so.6)
\t000055aa00001000 flush;buf+0x4 (/usr/bin/worker)

worker 500/501 [001] 50.200000: cycles:
\t00007fff00000000 [unknown] ([unknown])
\t000055aa00001000 flush;buf+0x4 (/usr/bin/worker)

worker 500/501 [002] 50.300000: 5000 cycles:
\tffffffff81002222 do_syscall_64+0x12 ([kernel.kallsyms])
\t000055aa00002000 sys_write+0x8 (/lib/libc.so.6)
\t000055aa00001000 flush;buf+0x4 (/usr/bin/worker)
";

    let (imported, stats) = StackProfiler::from_perf_script(fixture, 125).expect("import succeeds");
    assert_eq!(stats.samples, 3);
    assert_eq!(stats.skipped_empty, 0);
    assert_eq!(stats.max_depth, 3);

    let folded = imported.to_folded_text();
    let reparsed = StackProfiler::from_folded_text(&folded).expect("folded round-trip succeeds");

    assert_eq!(reparsed.total_us, imported.total_us);
    assert_eq!(reparsed.function_totals(), imported.function_totals());
    assert_eq!(reparsed.to_folded_text(), folded);
}
