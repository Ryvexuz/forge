//! MathWorks "Basic Spectral Analysis", noisy-signal section, run from
//! `examples/basic_spectral_analysis.book`, and the v2 language it needs.
use std::f64::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};

use matrix_lang::{Dialect, EvalError, Figure, Matrix, Notebook, NotebookDocument};

const NAMES: [&str; 8] = ["fs", "t", "x", "n", "f", "power", "f0", "power0"];
const NOISE: &str = "  + 2.5*randn(size(t));                  % Gaussian noise;";

fn book_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/basic_spectral_analysis.book")
}

fn run_book() -> NotebookDocument {
    let mut doc = NotebookDocument::load(&book_path()).unwrap();
    doc.run().unwrap();
    doc
}

/// A new, empty directory under Cargo's test scratch space.
fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("spectral-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn data<'a>(doc: &'a NotebookDocument, name: &str) -> &'a [f64] {
    &doc.value(name).unwrap_or_else(|| panic!("no {name}")).data
}

/// Indices of the `count` largest values, in index order.
fn largest(values: &[f64], count: usize) -> Vec<usize> {
    let mut order: Vec<_> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[b].total_cmp(&values[a]));
    order.truncate(count);
    order.sort_unstable();
    order
}

/// The book's signal cell with the noise term removed.
fn without_noise(doc: &mut NotebookDocument) {
    let text = doc.write();
    let cell = text
        .split("%% signal\n")
        .nth(1)
        .unwrap()
        .split("%% spectrum")
        .next()
        .unwrap();
    assert!(cell.contains(NOISE));
    doc.edit("signal", &cell.replace(NOISE, "  ;")).unwrap();
}

#[test]
fn tutorial_statements_run_as_written() {
    let doc = run_book();
    assert_eq!(doc.dialect(), Dialect::V2);
    for name in ["t", "x", "f", "power", "f0", "power0"] {
        let value = doc.value(name).unwrap();
        assert_eq!((value.rows, value.cols), (1, 1000), "{name}");
    }
    assert_eq!(data(&doc, "n"), [1000.0]);
    let t = data(&doc, "t");
    assert_eq!((t[0], t[1], t[999]), (0.0, 0.01, 10.0 - 0.01));
    assert_eq!(data(&doc, "f")[150], 15.0);
    assert_eq!(data(&doc, "f")[400], 40.0);
    assert_eq!(data(&doc, "f0")[0], -50.0);
    assert_eq!(data(&doc, "f0")[500], 0.0);
    // Complex results are only reachable as complex.
    for name in ["y", "y0"] {
        assert!(doc.value(name).is_none(), "{name}");
        let z = doc.complex_value(name).unwrap();
        assert_eq!((z.re.rows, z.re.cols, z.im.cols), (1, 1000, 1000));
    }
}

#[test]
fn noise_free_power_matches_the_closed_form() {
    let mut doc = NotebookDocument::load(&book_path()).unwrap();
    without_noise(&mut doc);
    doc.run().unwrap();
    for (k, x) in data(&doc, "x").iter().enumerate() {
        let t = data(&doc, "t")[k];
        let expected = 1.3 * (TAU * 15.0 * t).sin() + 1.7 * (TAU * 40.0 * (t - 2.0)).sin();
        assert!((x - expected).abs() < 1e-12, "{k}: {x} {expected}");
    }
    // A sine of amplitude A on an exact bin has |Y| = A n / 2.
    let power = data(&doc, "power");
    for (bins, amplitude) in [([150, 850], 1.3_f64), ([400, 600], 1.7)] {
        for bin in bins {
            let expected = amplitude * amplitude * 1000.0 / 4.0;
            assert!(
                (power[bin] - expected).abs() < 1e-9,
                "{bin}: {}",
                power[bin]
            );
        }
    }
    for (bin, value) in power.iter().enumerate() {
        if ![150, 400, 600, 850].contains(&bin) {
            assert!(value.abs() < 1e-18, "leakage at {bin}: {value}");
        }
    }
    fs::write(
        temp_dir("noise-free").join("values.csv"),
        doc.outputs_csv().unwrap(),
    )
    .unwrap();
}

#[test]
fn noisy_spectrum_peaks_symmetry_and_parseval() {
    let doc = run_book();
    let (x, power) = (data(&doc, "x"), data(&doc, "power"));
    // One-sided, the two largest peaks are exactly 15 and 40 Hz.
    let peaks: [usize; 2] = largest(&power[..=500], 2).try_into().unwrap();
    assert_eq!(peaks, [150, 400]);
    assert_eq!(at(peaks, data(&doc, "f")), [15.0, 40.0]);

    let (f0, power0) = (data(&doc, "f0"), data(&doc, "power0"));
    for k in 1..500 {
        let (low, high) = (power0[500 - k], power0[500 + k]);
        assert!(
            (low - high).abs() <= 1e-9 * high.max(1.0),
            "{k}: {low} {high}"
        );
        assert_eq!(f0[500 - k], -f0[500 + k]);
    }
    let peaks: [usize; 4] = largest(power0, 4).try_into().unwrap();
    assert_eq!(at(peaks, f0), [-40.0, -15.0, 15.0, 40.0]);
    for k in 0..1000 {
        assert_eq!(power0[k], power[(k + 500) % 1000]);
    }

    let time: f64 = x.iter().map(|v| v * v).sum();
    let frequency: f64 = power.iter().sum();
    assert!(
        (time - frequency).abs() < 1e-11 * time,
        "{time} {frequency}"
    );

    // The noise really is there, with about the scripted spread of 2.5.
    let noise: Vec<f64> = x
        .iter()
        .zip(data(&doc, "t"))
        .map(|(x, &t)| x - 1.3 * (TAU * 15.0 * t).sin() - 1.7 * (TAU * 40.0 * (t - 2.0)).sin())
        .collect();
    let mean = noise.iter().sum::<f64>() / 1000.0;
    let spread = (noise.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 999.0).sqrt();
    assert!(
        mean.abs() < 0.25 && (2.3..2.7).contains(&spread),
        "{mean} {spread}"
    );
}

/// Values of `axis` at the chosen indices.
fn at<const N: usize>(indices: [usize; N], axis: &[f64]) -> [f64; N] {
    indices.map(|i| axis[i])
}

#[test]
fn reruns_and_save_reload_are_identical() {
    let mut doc = run_book();
    let csv = doc.outputs_csv().unwrap();
    assert!(csv.contains("\ny.re,1,1000,") && csv.contains("\ny.im,1,1000,"));
    let plots: Vec<_> = ["spectrum", "centered"]
        .map(|cell| doc.plot(cell).unwrap().clone())
        .into();
    doc.run().unwrap();
    assert_eq!(doc.outputs_csv().unwrap(), csv);

    let original = fs::read_to_string(book_path()).unwrap();
    assert_eq!(doc.write(), original);
    let dir = temp_dir("reload");
    let copy = dir.join("copy.book");
    doc.save(&copy).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), original);
    let mut loaded = NotebookDocument::load(&copy).unwrap();
    assert_eq!(loaded.dialect(), Dialect::V2);
    assert!(loaded.value("x").is_none() && loaded.figure("spectrum").is_none());
    loaded.run().unwrap();
    assert_eq!(loaded.outputs_csv().unwrap(), csv);
    for name in NAMES {
        assert_eq!(loaded.value(name), doc.value(name), "{name}");
    }
    for name in ["y", "y0"] {
        assert_eq!(loaded.complex_value(name), doc.complex_value(name));
    }
    for (cell, plot) in ["spectrum", "centered"].into_iter().zip(&plots) {
        assert_eq!(loaded.plot(cell).unwrap(), plot);
        assert_eq!(loaded.figure(cell), doc.figure(cell));
    }

    // rng('default') restarts the sequence; without it the sequence moves on.
    let mut nb = Notebook::with_dialect(131_072, Dialect::V2);
    nb.run_cell("a = randn(1, 5); b = randn(1, 5); rng('default'); c = randn(1, 5)")
        .unwrap();
    assert_eq!(nb.vars["a"], nb.vars["c"]);
    assert_ne!(nb.vars["a"], nb.vars["b"]);
    // A failed script does not consume samples.
    assert!(nb.run_cell("d = randn(1, 5); e = missing").is_err());
    nb.run_cell("f = randn(1, 5)").unwrap();
    assert_eq!(nb.vars["f"], nb.vars["b"]);
}

/// Pixels of an RGBA plot that differ from the background inside a rectangle.
fn ink(rgba: &[u8], x: std::ops::Range<usize>, y: std::ops::Range<usize>) -> usize {
    y.flat_map(|row| x.clone().map(move |col| (row * 400 + col) * 4))
        .filter(|&at| rgba[at..at + 3] != [0x11, 0x18, 0x22])
        .count()
}

#[test]
fn both_figures_render_with_labels() {
    let mut doc = run_book();
    let dir = temp_dir("plots");
    assert_eq!(doc.plots().count(), 2);
    for (cell, x_name, y_name) in [("spectrum", "f", "power"), ("centered", "f0", "power0")] {
        let figure = doc.figure(cell).unwrap();
        assert_eq!(
            figure,
            &Figure {
                x: data(&doc, x_name).to_vec(),
                y: data(&doc, y_name).to_vec(),
                x_label: "Frequency".into(),
                y_label: "Power".into(),
            }
        );
        let plot = doc.plot(cell).unwrap();
        assert_eq!((plot.width, plot.height), (400, 180));
        for id in ["data", "xticks", "yticks", "xlabel", "ylabel"] {
            assert!(plot.svg.contains(&format!("id=\"{id}\"")), "{cell} {id}");
        }
        // x label under the tick labels, y label along the left edge.
        assert!(ink(&plot.rgba, 100..300, 169..178) > 50, "{cell} x label");
        assert!(ink(&plot.rgba, 3..12, 40..120) > 30, "{cell} y label");
        fs::write(dir.join(format!("{cell}.svg")), &plot.svg).unwrap();
        fs::write(dir.join(format!("{cell}.rgba")), &plot.rgba).unwrap();
    }
    // Sample inspection picks the sample under a pixel column.
    let figure = doc.figure("spectrum").unwrap();
    assert_eq!(figure.nearest_sample(0), 0);
    assert_eq!(figure.nearest_sample(399), 999);
    let labelled = doc.plot("centered").unwrap().clone();

    doc.edit(
        "centered",
        "y0 = fftshift(y); f0 = (-n/2:n/2-1)*(fs/n); power0 = abs(y0).^2/n\nplot(f0,power0)\n",
    )
    .unwrap();
    doc.run().unwrap();
    let bare = doc.plot("centered").unwrap();
    assert!(!bare.svg.contains("label"));
    assert_eq!(ink(&bare.rgba, 100..300, 169..178), 0);
    assert_eq!(ink(&bare.rgba, 3..12, 40..120), 0);
    // Only the labels changed.
    for row in 0..166 {
        let range = (row * 400 + 14) * 4..(row + 1) * 400 * 4;
        assert_eq!(labelled.rgba[range.clone()], bare.rgba[range], "row {row}");
    }
}

fn v2(script: &str) -> Result<Notebook, EvalError> {
    let mut nb = Notebook::with_dialect(131_072, Dialect::V2);
    nb.run_cell(script)?;
    Ok(nb)
}

fn row(script: &str) -> Vec<f64> {
    let nb = v2(script).unwrap_or_else(|e| panic!("{script}: {e}"));
    nb.vars["a"].data.clone()
}

fn fails(script: &str, reason: &str) {
    match v2(script) {
        Ok(_) => panic!("{script} ran"),
        Err(e) => assert!(e.to_string().contains(reason), "{script}: {e}"),
    }
}

#[test]
fn ranges_have_matlab_endpoints() {
    assert_eq!(row("a = 1:5"), [1., 2., 3., 4., 5.]);
    assert_eq!(row("a = 1:2:6"), [1., 3., 5.]);
    assert_eq!(row("a = 3:3"), [3.]);
    assert_eq!(row("a = 1:-0.25:0"), [1., 0.75, 0.5, 0.25, 0.]);
    // Repeated addition would overshoot 0.3 and drop it.
    let tenths = row("a = 0:0.1:0.3");
    assert_eq!((tenths.len(), tenths[3]), (4, 0.3));
    assert_eq!(row("a = 0:0.1:1").len(), 11);
    assert_eq!(row("a = 0:1/100:10-1/100").len(), 1000);
    assert_eq!(row("a = (0:3)*2"), [0., 2., 4., 6.]);
    assert_eq!(row("a = -2:2-1"), [-2., -1., 0., 1.]);
    assert_eq!(row("a = [0:2 5]"), [0., 1., 2., 5.]);
    assert_eq!(row("b = 10:10:50; a = b(2:3)"), [20., 30.]);

    for empty in ["a = 5:1", "a = 1:0:2", "a = 0:-1:5", "a = 0:1:-1"] {
        fails(empty, "empty");
    }
    fails("a = 0:1e-9:1", "max_elements");
    fails("a = -1e308:1:1e308", "max_elements");
    fails("a = 1:131073", "max_elements");
    fails("a = [1 2]:3", "scalar");
    fails("a = 1:2:3:4", "trailing");
    fails("a = 1:", "unexpected end");
    let mut small = Notebook::with_dialect(4, Dialect::V2);
    assert!(small.run_cell("a = 1:5").is_err());
    assert!(small.run_cell("a = 1:4").is_ok());
}

#[test]
fn comments_continuation_and_quotes() {
    assert_eq!(row("a = 1 % b = 2; c = 3"), [1.]);
    assert_eq!(row("% nothing\na = 1 # also"), [1.]);
    assert_eq!(row("a = 1 ... ignored % text\n  + 2"), [3.]);
    assert_eq!(row("a = [1 2 ...\n 3]"), [1., 2., 3.]);
    assert_eq!(row("a = [1 2]'; a = [a' a']"), [1., 2., 1., 2.]);
    assert_eq!(row("b = [1 2]; a = b.'"), [1., 2.]);
    let nb = v2("plot(1:2, 1:2); xlabel('100% ; it''s') % done").unwrap();
    assert_eq!(nb.figure().unwrap().x_label, "100% ; it's");

    fails("a = 1 ...", "past the end");
    fails("plot(1:2, 1:2); xlabel('open)", "unterminated");
    fails("a = 'text'", "strings are only");
    fails("a = [1 'x']", "strings are only");
    fails("% only a comment\n$", "unexpected char");
}

#[test]
fn sizes_shifts_and_random_numbers() {
    assert_eq!(row("a = size([1 2 3; 4 5 6])"), [2., 3.]);
    assert_eq!(
        row("b = zeros(2, 3); a = [size(b, 1) size(b, 2) size(b, 3)]"),
        [2., 3., 1.]
    );
    assert_eq!(row("a = length(zeros(2, 7))"), [7.]);
    assert_eq!(row("a = length(fft(1:6))"), [6.]);
    assert_eq!(row("a = fftshift(1:5)"), [4., 5., 1., 2., 3.]);
    assert_eq!(row("a = fftshift(1:4)"), [3., 4., 1., 2.]);
    assert_eq!(row("a = fftshift([1 2; 3 4])"), [4., 3., 2., 1.]);
    assert_eq!(row("a = abs(fft([1 0 0 0]))"), [1., 1., 1., 1.]);
    assert_eq!(row("a = real(fft([1 2 3 4]))"), [10., -2., -2., -2.]);
    assert_eq!(row("a = imag(fft([1 2 3 4]))"), [0., 2., 0., -2.]);
    let column = v2("a = abs(fft([1; 2; 3]))").unwrap();
    assert_eq!((column.vars["a"].rows, column.vars["a"].cols), (3, 1));
    let shapes = v2("a = randn(2, 3); b = randn([3 2]); c = randn(2); d = randn()").unwrap();
    for (name, shape) in [("a", (2, 3)), ("b", (3, 2)), ("c", (2, 2)), ("d", (1, 1))] {
        let m: &Matrix = &shapes.vars[name];
        assert_eq!((m.rows, m.cols), shape, "{name}");
    }
    // Assigning a real value replaces a complex one and back.
    let mut nb = v2("z = fft([1 2])").unwrap();
    assert!(nb.complex("z").is_some() && !nb.vars.contains_key("z"));
    nb.run_cell("z = 1").unwrap();
    assert!(nb.complex("z").is_none() && nb.vars.contains_key("z"));
    nb.run_cell("z = fft([1 2]); w = z").unwrap();
    assert_eq!(nb.complex("w"), nb.complex("z"));
    assert!(!nb.vars.contains_key("z"));

    for bad in [
        "a = randn(0)",
        "a = randn(-1)",
        "a = randn(2.5)",
        "a = size(1, 0)",
    ] {
        fails(bad, "invalid");
    }
    fails("a = randn(1000000000)", "max_elements");
    fails("a = randn(1, 2, 3)", "dimension");
    fails("rng(1)", "only rng('default')");
    fails("rng('shuffle')", "only rng('default')");
    fails("a = zeros(1, 1); b = fft(zeros(1, 100000))", "max_elements");
    // Complex values count twice against the element budget.
    let mut small = Notebook::with_dialect(6, Dialect::V2);
    assert!(small.run_cell("a = fft([1 2 3])").is_ok());
    assert!(small.run_cell("b = 1").is_err());
    fails(&["a = randn(1, 100000)"; 700].join("; "), "work limit");
}

#[test]
fn operations_without_complex_support_refuse() {
    for use_of_y in [
        "a = y + 1",
        "a = 1 - y",
        "a = -y",
        "a = y * 2",
        "a = y .* y",
        "a = y / 2",
        "a = y .^ 2",
        "a = y'",
        "a = y(1)",
        "a = [y 1]",
        "a = mean(y)",
        "a = sin(y)",
        "a = norm(y)",
        "a = max(y)",
        "a = fft(y)",
        "a = fft_mag(y)",
        "a = ifft_real(y)",
        "a = y:3",
        "plot(y, y)",
        "z = 1:4; a = z(y)",
    ] {
        fails(&format!("y = fft([1 2 3 4]); {use_of_y}"), "complex");
    }
}

#[test]
fn plot_commands_reject_bad_requests() {
    fails("plot(1:3, 1:4)", "same length");
    fails("plot(1, 1)", "2 to 4096");
    fails("plot(1:4097, 1:4097)", "2 to 4096");
    fails("plot([1 2; 3 4], [1 2; 3 4])", "vectors");
    fails("plot(1:3)", "plot takes x and y");
    fails("plot(1:3, 1:3, 1:3)", "plot takes x and y");
    fails("plot(1:2, 1:2); plot(1:2, 1:2)", "one plot");
    fails("xlabel('a')", "needs a plot");
    fails("plot(1:2, 1:2); xlabel(3)", "one string");
    fails("plot(1:2, 1:2); ylabel('abcdefghijklmnopqrstuvwx')", "23");

    for (body, reason) in [
        ("%% a plot=q\nq=1:3\nplot(q, q)", "either"),
        ("%% a plot=q\nq=fft([1 2])", "complex"),
        ("%% a\n% only words", "no statements"),
        (
            "%% a\nx=1:4096\nplot(x,x)\n%% b\nplot(x,x)\n%% c\nplot(x,x)",
            "point limit",
        ),
        ("%% a\nplot([-1e308 1e308], [1 2])", "plot range"),
    ] {
        let mut doc =
            NotebookDocument::parse(&format!("schema=matrix-notebook-v2\n{body}\n")).unwrap();
        let err = doc.run().unwrap_err();
        assert!(err.contains(reason), "{body}: {err}");
        assert!(doc.plots().count() == 0 && doc.outputs_csv().is_none());
    }
    // Flat, huge and tiny data still get an axis.
    for script in [
        "plot([0 1], [5 5])",
        "plot([1e300 2e300], [-1e-300 1e-300])",
        "plot([3 3], [0 1])",
    ] {
        let mut doc =
            NotebookDocument::parse(&format!("schema=matrix-notebook-v2\n%% a\n{script}\n"))
                .unwrap();
        doc.run().unwrap_or_else(|e| panic!("{script}: {e}"));
        assert!(doc.plot("a").is_some());
    }
}

#[test]
fn v1_keeps_its_language() {
    for new_syntax in [
        "a = 1 % comment",
        "a = 1 ...\n + 2",
        "a = 1:3",
        "rng('default')",
        "a = fftshift(1)",
        "a = randn(1, 1)",
        "a = length([1 2])",
        "plot([1 2], [1 2])",
    ] {
        assert!(
            Notebook::new(64).run_cell(new_syntax).is_err(),
            "{new_syntax}"
        );
    }
    let mut nb = Notebook::new(64);
    let packed = nb.run_cell("fft([1 2 3 4])").unwrap().unwrap();
    assert_eq!((packed.rows, packed.cols), (2, 4));
    // v2 builtin names stay ordinary variables.
    nb.run_cell("length = [4 5]; size = 2; a = length(size)")
        .unwrap();
    assert_eq!(nb.vars["a"].data, [5.]);
    let mut doc = NotebookDocument::parse("schema=matrix-notebook-v1\n%% a\ny = randn\n").unwrap();
    let randn = Matrix::scalar(3.0);
    doc.run_with_inputs(&[("randn", &randn)]).unwrap();
    assert_eq!(data(&doc, "y"), [3.0]);
    let mut doc = NotebookDocument::parse("schema=matrix-notebook-v2\n%% a\ny = 1\n").unwrap();
    assert!(doc.run_with_inputs(&[("randn", &randn)]).is_err());
}
