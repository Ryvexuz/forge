//! Benchmark for `agent-api` hot paths: `GlobPattern::is_match`, `parse_json` /
//! `to_json_canonical`, and `json_patch::apply_patch`.

use std::hint::black_box;
use std::time::Instant;

use agent_api::glob_match::{GlobPattern, MatchOptions};
use agent_api::json::{parse_json, to_json_canonical};
use agent_api::json_patch::{apply_patch, parse_patch};

fn bench_fn<F: FnMut() -> usize>(name: &str, iters: usize, mut f: F) {
    black_box(f());
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0usize;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk = chk.wrapping_add(black_box(f()));
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let min = times_us[0];
    let med = times_us[iters / 2];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | max={max:8.1} us | chk={chk}");
}

fn main() {
    let pats: Vec<GlobPattern> = [
        "forge/**/render/*.read",
        "forge/domains/audio/*/process*",
        "forge/core/[a-z]*/**/*_check",
        "**/*.rs",
        "forge/host/desktop-studio/scene/**/node_??",
    ]
    .iter()
    .map(|p| GlobPattern::compile(p, MatchOptions::default()).unwrap())
    .collect();

    let paths: Vec<String> = (0..500usize)
        .map(|i| match i % 5 {
            0 => format!("forge/a/b/render/pass_{i}.read"),
            1 => format!("forge/domains/audio/dsp_{i}/process_block"),
            2 => format!("forge/core/reflect/sub/item_{i}_check"),
            3 => format!("domains/dev/code-editor/src/file_{i}.rs"),
            _ => format!("forge/host/desktop-studio/scene/g/h/node_{:02}", i % 99),
        })
        .collect();

    bench_fn("glob_is_match_2500x", 21, || {
        let mut hits = 0usize;
        for pat in &pats {
            for p in &paths {
                if pat.is_match(p) {
                    hits += 1;
                }
            }
        }
        hits
    });

    // Large JSON payload (~250 KB)
    let mut json_str = String::from("{\"items\":[");
    for i in 0..2_000usize {
        if i > 0 {
            json_str.push(',');
        }
        json_str.push_str(&format!(
            "{{\"id\":{i},\"name\":\"entity_{i}\",\"pos\":[{:.3},{:.3},{:.3}],\"active\":{},\"tags\":[\"mesh\",\"lod{}\"]}}",
            (i as f64) * 0.25,
            (i as f64) * -0.5,
            (i as f64) * 1.125,
            i % 2 == 0,
            i % 4
        ));
    }
    json_str.push_str("]}");

    bench_fn("json_parse_250kb", 15, || {
        parse_json(&json_str).unwrap().as_object().unwrap().len()
    });
    let val = parse_json(&json_str).unwrap();
    bench_fn("json_to_canonical_250kb", 15, || {
        to_json_canonical(&val).unwrap().len()
    });

    let patch_json = parse_json(
        r#"[
        {"op":"replace","path":"/items/500/name","value":"renamed_500"},
        {"op":"replace","path":"/items/1500/active","value":true},
        {"op":"add","path":"/items/1000/tags/-","value":"patched"}
    ]"#,
    )
    .unwrap();
    let patch = parse_patch(&patch_json).unwrap();
    bench_fn("json_apply_patch_2k_items", 15, || {
        let out = apply_patch(&val, &patch).unwrap();
        out.as_object().unwrap().len()
    });
}
