//! A saved analysis notebook run on a real block-sim scope trace.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use block_sim::{BlockDiagram, BlockKind, SimTrace};
use matrix_lang::NotebookDocument;
use sim_studio::{FaultTarget, StudioError, run_trace_notebook};

const BOOK: &str = "schema=matrix-notebook-v1
%% ramp plot=signal
avg = mean(signal)
expected = 2 * t
%% spectrum plot=mag
mag = fft_mag(signal)
back = ifft_real(fft(signal))
";
const SCOPE: usize = 2;
const DT: f64 = 1.0 / 256.0;

/// constant `input` -> integrator (initial 0) -> scope, 255 RK4 steps at 1/256 s.
fn ramp_trace(input: f64, steps: usize) -> SimTrace {
    let mut g = BlockDiagram::new(8);
    let c = g.add_block(BlockKind::Constant(input)).unwrap();
    let i = g
        .add_block(BlockKind::Integrator {
            input: c,
            init: 0.0,
        })
        .unwrap();
    assert_eq!(g.add_block(BlockKind::Scope { input: i }).unwrap(), SCOPE);
    g.simulate_rk4(DT, steps).unwrap()
}

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("sim-studio-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(doc: &mut NotebookDocument, trace: &SimTrace) -> Result<(), StudioError> {
    run_trace_notebook(doc, trace, SCOPE, "t", "signal")
}

fn values(doc: &NotebookDocument, name: &str) -> Vec<f64> {
    doc.value(name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .data
        .clone()
}

fn close(a: f64, b: f64, what: &str) {
    assert!((a - b).abs() < 1e-10, "{what}: {a} vs {b}");
}

/// Parse the long-format CSV back into `variable -> (row, col, value)` lists.
fn parse_csv(csv: &str) -> BTreeMap<String, Vec<(usize, usize, f64)>> {
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some("variable,row,col,value"));
    let mut out: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for line in lines {
        let f: Vec<_> = line.split(',').collect();
        assert_eq!(f.len(), 4, "{line}");
        out.entry(f[0].to_string()).or_default().push((
            f[1].parse().unwrap(),
            f[2].parse().unwrap(),
            f[3].parse().unwrap(),
        ));
    }
    out
}

/// Check one analysed run of a ramp with slope `slope`.
fn check_ramp(doc: &NotebookDocument, slope: f64) {
    let t = values(doc, "t");
    let signal = values(doc, "signal");
    assert_eq!(t.len(), 256);
    assert_eq!(signal.len(), 256);
    for (k, (&tk, &yk)) in t.iter().zip(&signal).enumerate() {
        close(tk, k as f64 * DT, "time");
        close(yk, slope * tk, "sample");
    }
    let mean = slope / 2.0 * 255.0 / 256.0;
    close(values(doc, "avg")[0], mean, "mean");
    let mag = values(doc, "mag");
    assert_eq!(mag.len(), 129);
    close(mag[0], mean, "DC bin");
    let back = values(doc, "back");
    assert_eq!(back.len(), signal.len(), "back");
    for (b, y) in back.iter().zip(&signal) {
        close(*b, *y, "ifft_real(fft(signal))");
    }
    // `expected = 2 * t` is the slope-2 reference computed in the notebook.
    let expected = values(doc, "expected");
    assert_eq!(expected.len(), t.len(), "expected");
    for (e, tk) in expected.iter().zip(&t) {
        close(*e, 2.0 * tk, "expected");
    }

    for cell in ["ramp", "spectrum"] {
        let plot = doc.plot(cell).unwrap();
        assert_eq!((plot.width, plot.height), (400, 180));
        assert_eq!(plot.rgba.len(), 400 * 180 * 4);
        assert!(plot.svg.starts_with("<svg") && plot.svg.contains("<polyline"));
        // The #38bdf8 line stands out from the #111822 background in blue.
        assert!(
            plot.rgba.chunks(4).any(|px| px[2] > 128),
            "{cell} has no line"
        );
    }
    // A rising ramp is drawn low on the left and high on the right.
    let lit = |x: usize| {
        (0..180)
            .filter(|&y| doc.plot("ramp").unwrap().rgba[(y * 400 + x) * 4 + 2] > 128)
            .collect::<Vec<_>>()
    };
    let (left, right) = (lit(60), lit(340));
    assert!(!left.is_empty() && !right.is_empty());
    assert!(right.iter().max() < left.iter().max(), "{left:?} {right:?}");

    let csv = parse_csv(&doc.outputs_csv().unwrap());
    assert_eq!(
        csv.keys().map(String::as_str).collect::<Vec<_>>(),
        ["avg", "back", "expected", "mag", "signal", "t"]
    );
    for (name, rows) in &csv {
        let data = values(doc, name);
        assert_eq!(rows.len(), data.len(), "{name}");
        for (k, &(r, c, v)) in rows.iter().enumerate() {
            assert_eq!((r, c), (1, k + 1), "{name}");
            assert_eq!(v.to_bits(), data[k].to_bits(), "{name}[{k}] round trip");
        }
    }
}

fn assert_no_outputs(doc: &NotebookDocument) {
    for name in ["t", "signal", "avg", "mag"] {
        assert!(doc.value(name).is_none(), "stale {name}");
    }
    assert!(doc.plot("ramp").is_none() && doc.plot("spectrum").is_none());
    assert_eq!(doc.values().count(), 0);
    assert!(doc.outputs_csv().is_none());
}

fn saved(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn saved_notebook_analyses_simulated_scope_traces() {
    let dir = TempDir::new("trace-notebook");
    let path = dir.0.join("ramp.book");
    NotebookDocument::parse(BOOK).unwrap().save(&path).unwrap();

    let two = ramp_trace(2.0, 255);
    assert_eq!(two.times.len(), 256);
    let mut doc = NotebookDocument::load(&path).unwrap();
    assert_no_outputs(&doc);
    run(&mut doc, &two).unwrap();
    check_ramp(&doc, 2.0);
    let csv_two = doc.outputs_csv().unwrap();

    // Same saved analysis on a second trace: input 4 doubles every value.
    let four = ramp_trace(4.0, 255);
    run(&mut doc, &four).unwrap();
    check_ramp(&doc, 4.0);
    let doubled = |name| {
        let a = parse_csv(&csv_two)[name].clone();
        let b = values(&doc, name);
        assert_eq!(a.len(), b.len(), "{name}");
        for ((_, _, x), y) in a.iter().zip(&b) {
            close(2.0 * x, *y, name);
        }
    };
    for name in ["signal", "avg", "mag", "back"] {
        doubled(name);
    }
    assert_eq!(doc.write(), BOOK);
    assert_eq!(saved(&path), BOOK);

    // A clean reload reproduces the outputs exactly.
    let mut reopened = NotebookDocument::load(&path).unwrap();
    assert_no_outputs(&reopened);
    run(&mut reopened, &four).unwrap();
    assert_eq!(reopened.outputs_csv(), doc.outputs_csv());
    assert_eq!(reopened.plot("ramp"), doc.plot("ramp"));
    assert_eq!(reopened.plot("spectrum"), doc.plot("spectrum"));
    assert_eq!(saved(&path), BOOK);
}

#[test]
fn rejects_bad_traces_without_stale_outputs() {
    let mut doc = NotebookDocument::parse(BOOK).unwrap();
    let good = ramp_trace(2.0, 255);
    let block_sim_err = |err: StudioError, want: &str| {
        assert!(
            matches!(&err, StudioError::ValidationFailure { target: FaultTarget::BlockSim, detail } if detail.contains(want)),
            "{err}"
        );
    };

    // Missing scope: a non-scope block and an absent block.
    for block in [1, 99] {
        run(&mut doc, &good).unwrap();
        let err = run_trace_notebook(&mut doc, &good, block, "t", "signal").unwrap_err();
        block_sim_err(err, "no scope block");
        assert_no_outputs(&doc);
    }

    // Unequal lengths.
    let mut short = good.clone();
    short.times.pop();
    run(&mut doc, &good).unwrap();
    block_sim_err(
        run(&mut doc, &short).unwrap_err(),
        "256 samples for 255 times",
    );
    assert_no_outputs(&doc);
    let mut short = good.clone();
    short.scope_samples[0].pop();
    run(&mut doc, &good).unwrap();
    block_sim_err(
        run(&mut doc, &short).unwrap_err(),
        "255 samples for 256 times",
    );
    assert_no_outputs(&doc);

    // Channel identity: a duplicated scope id is ambiguous, whichever channel
    // comes first.
    let four = ramp_trace(4.0, 255);
    for first in [0, 1] {
        let mut dup = good.clone();
        dup.scope_samples
            .insert(first, four.scope_samples[0].clone());
        assert!(dup.scope_samples.iter().all(|c| c[0].0 == SCOPE));
        run(&mut doc, &good).unwrap();
        block_sim_err(run(&mut doc, &dup).unwrap_err(), "scope 2 is ambiguous");
        assert_no_outputs(&doc);
    }
    // A second channel holding even one sample of the scope is also ambiguous.
    let mut stray = good.clone();
    stray.scope_samples.push(vec![(SCOPE, 0.0)]);
    run(&mut doc, &good).unwrap();
    block_sim_err(run(&mut doc, &stray).unwrap_err(), "ambiguous");
    assert_no_outputs(&doc);
    // Distinct scope ids still select their own channel.
    let mut other = good.clone();
    other.scope_samples.insert(
        0,
        four.scope_samples[0].iter().map(|&(_, v)| (7, v)).collect(),
    );
    run(&mut doc, &other).unwrap();
    check_ramp(&doc, 2.0);

    let mut mixed = good.clone();
    mixed.scope_samples[0][100].0 = 1;
    run(&mut doc, &good).unwrap();
    block_sim_err(run(&mut doc, &mixed).unwrap_err(), "mixes samples");
    assert_no_outputs(&doc);

    // Non-finite sample or time.
    for which in [0, 1] {
        let mut bad = good.clone();
        if which == 0 {
            bad.scope_samples[0][7].1 = f64::NAN;
        } else {
            bad.times[3] = f64::INFINITY;
        }
        run(&mut doc, &good).unwrap();
        block_sim_err(run(&mut doc, &bad).unwrap_err(), "non-finite");
        assert_no_outputs(&doc);
    }

    // Malformed time sequences: decreasing ([0, 1, 0.5]) and repeated times.
    let small = |times: Vec<f64>| SimTrace {
        scope_samples: vec![times.iter().map(|&t| (SCOPE, 2.0 * t)).collect()],
        times,
    };
    for (times, want) in [
        (
            vec![0.0, 1.0, 0.5],
            "not strictly increasing at sample 2: 1 then 0.5",
        ),
        (
            vec![0.0, 0.5, 0.5, 1.0],
            "not strictly increasing at sample 2: 0.5 then 0.5",
        ),
        (
            vec![1.0, 0.0],
            "not strictly increasing at sample 1: 1 then 0",
        ),
    ] {
        run(&mut doc, &good).unwrap();
        block_sim_err(run(&mut doc, &small(times)).unwrap_err(), want);
        assert_no_outputs(&doc);
    }
    // The same notebook runs on a short well-ordered trace.
    let short_ok = small(vec![0.0, 0.5, 1.0, 1.5]);
    run(&mut doc, &short_ok).unwrap();
    assert_eq!(values(&doc, "t"), [0.0, 0.5, 1.0, 1.5]);
    assert_eq!(values(&doc, "signal"), [0.0, 1.0, 2.0, 3.0]);
    // Late time disorder in a real trace.
    let mut late = good.clone();
    late.times[200] = late.times[198];
    run(&mut doc, &good).unwrap();
    block_sim_err(run(&mut doc, &late).unwrap_err(), "at sample 200");
    assert_no_outputs(&doc);

    // Cumulative budget: time and signal each fit, together they do not.
    // The trace is rejected by size before it is copied into matrices.
    let long = ramp_trace(2.0, 65_536);
    run(&mut doc, &good).unwrap();
    let err = run(&mut doc, &long).unwrap_err();
    assert_eq!(err.target(), Some(FaultTarget::MatrixLang));
    assert!(
        err.to_string()
            .contains("trace of 65537 samples: inputs exceed the element budget of 131072"),
        "{err}"
    );
    assert_no_outputs(&doc);

    // Evaluation failure: the notebook expects names the caller did not bind.
    run(&mut doc, &good).unwrap();
    let err = run_trace_notebook(&mut doc, &good, SCOPE, "time", "signal").unwrap_err();
    assert_eq!(err.target(), Some(FaultTarget::MatrixLang));
    assert!(
        err.to_string().contains("unknown symbol or function: t"),
        "{err}"
    );
    assert_no_outputs(&doc);

    // Evaluation failure in a later cell after an earlier cell succeeded.
    run(&mut doc, &good).unwrap();
    doc.edit("spectrum", "mag = fft_mag(missing)").unwrap();
    assert_no_outputs(&doc);
    run(&mut doc, &good).unwrap_err();
    assert_no_outputs(&doc);
}
