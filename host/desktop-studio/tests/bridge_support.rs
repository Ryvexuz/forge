#[path = "../src/bridge_support.rs"]
mod bridge_support;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bridge_support::{
    BridgeSupportError, MAX_NAME_LEN, PlotBounds, PlotCanvas, atomic_write, atomic_write_with,
    ensure_output_dir, escape_json_str, is_windows_reserved_name, json_number, json_quoted,
    push_json_quoted, resolve_child_path, validate_name, validate_name_with_max_len,
    validate_output_dir,
};
use foundation::json::{JsonValue, parse_json};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("forge_bridge_support_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn validate_name_rejects_traversal_separators_controls_and_reserved() {
    let rejected = [
        "",
        ".",
        "..",
        "a..b",
        ".hidden",
        "trail.",
        "trail ",
        "a/b",
        "a\\b",
        "C:evil",
        "report.json:stream",
        "a<b",
        "a>b",
        "a\"b",
        "a|b",
        "a?b",
        "a*b",
        "foo\0bar",
        "foo\nbar",
        "foo\tbar",
        "foo\x7fbar",
        "CON",
        "con",
        "PRN",
        "AUX",
        "NUL",
        "CONIN$",
        "conin$.txt",
        "CONOUT$",
        "conout$.json",
        "nul.json",
        "CON.txt",
        "COM0",
        "com0.bin",
        "COM1",
        "com9.bin",
        "LPT0",
        "lpt0.txt",
        "LPT1",
        "lpt9.txt",
        "COM\u{b9}",
        "com\u{b2}.bin",
        "COM\u{b3}",
        "LPT\u{b9}",
        "lpt\u{b2}.txt",
        "LPT\u{b3}",
        "CON. ",
        "com1 .json",
        "aux.",
        "prn ",
    ];
    for name in rejected {
        assert!(
            matches!(validate_name(name), Err(BridgeSupportError::InvalidName(_))),
            "expected InvalidName for {name:?}, got {:?}",
            validate_name(name)
        );
    }

    for reserved in [
        "CON",
        "PRN",
        "AUX",
        "NUL",
        "CONIN$",
        "conout$",
        "nul.json",
        "lpt9.txt",
        "com5 .tar.gz",
        "COM0",
        "LPT0",
        "COM\u{b9}",
        "com\u{b2}.part",
        "COM\u{b3}",
        "LPT\u{b9}",
        "LPT\u{b2}",
        "lpt\u{b3}.log",
        "con\t.txt",
    ] {
        assert!(
            is_windows_reserved_name(reserved),
            "expected reserved for {reserved:?}"
        );
    }
    assert!(!is_windows_reserved_name("COM10"));
    assert!(!is_windows_reserved_name("LPT10"));
    assert!(!is_windows_reserved_name("console"));
    assert!(!is_windows_reserved_name("null_value"));

    let max_ok = "a".repeat(MAX_NAME_LEN);
    let too_long = "a".repeat(MAX_NAME_LEN + 1);
    assert!(validate_name(&max_ok).is_ok());
    assert!(validate_name(&too_long).is_err());
    assert!(validate_name_with_max_len("abcd", 3).is_err());
    assert!(validate_name_with_max_len("abc", 3).is_ok());

    for valid in [
        "report.json",
        "my_run-01",
        "COM10",
        "LPT10",
        "a.b",
        "console",
    ] {
        assert!(validate_name(valid).is_ok(), "expected valid for {valid:?}");
    }
}

#[test]
fn output_dir_validation_and_child_containment() {
    let tmp = TempDir::new("outdir");
    let nested = tmp.path().join("a").join("b");
    assert!(!nested.exists());

    // Non-creating validation allows missing subdirectories under valid prefixes.
    let validated = validate_output_dir(&nested).expect("validate missing nested dir");
    assert_eq!(validated, nested);
    assert!(!nested.exists());

    // Creating validation creates the directory hierarchy.
    let ensured = ensure_output_dir(&nested).expect("ensure nested dir");
    assert_eq!(ensured, nested);
    assert!(nested.is_dir());

    // Parent traversal and empty/control paths rejected.
    assert!(validate_output_dir(Path::new("")).is_err());
    assert!(validate_output_dir(&tmp.path().join("..").join("escape")).is_err());
    assert!(ensure_output_dir(&tmp.path().join("a\nb")).is_err());

    // Existing regular file rejected where directory is expected.
    let file_path = tmp.path().join("not_a_dir");
    fs::write(&file_path, b"data").expect("write file");
    assert!(validate_output_dir(&file_path).is_err());
    assert!(ensure_output_dir(&file_path.join("child")).is_err());

    // Child path resolution accepts safe relative paths and rejects escapes.
    let ok_child =
        resolve_child_path(&nested, Path::new("plots/curve.png")).expect("valid child path");
    assert_eq!(ok_child, nested.join("plots").join("curve.png"));
    assert!(ok_child.starts_with(&nested));

    let bad_children = [
        Path::new(""),
        Path::new("."),
        Path::new(".."),
        Path::new("../outside.txt"),
        Path::new("sub/../outside.txt"),
        Path::new("CON.txt"),
        Path::new("sub/nul.json"),
        Path::new("sub/conin$.txt"),
        Path::new("sub/COM0.bin"),
        Path::new("sub/LPT\u{b2}.log"),
        Path::new("sub/a\\b.txt"),
        Path::new("C:evil"),
        Path::new("report.json:stream"),
        Path::new("sub/a*b.txt"),
    ];
    for child in bad_children {
        assert!(
            resolve_child_path(&nested, child).is_err(),
            "expected error for child {child:?}"
        );
    }
    assert!(resolve_child_path(&nested, tmp.path()).is_err());

    // Existing non-directory intermediate path rejected.
    assert!(resolve_child_path(tmp.path(), Path::new("not_a_dir/x.txt")).is_err());
}

#[cfg(unix)]
#[test]
fn unix_refuses_symlinks_in_dirs_children_and_atomic_write() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink");
    let real_dir = tmp.path().join("real");
    fs::create_dir_all(&real_dir).expect("create real dir");
    let real_file = real_dir.join("target.txt");
    fs::write(&real_file, b"secret").expect("write real file");

    let link_dir = tmp.path().join("link_dir");
    symlink(&real_dir, &link_dir).expect("create dir symlink");

    assert!(validate_output_dir(&link_dir).is_err());
    assert!(ensure_output_dir(&link_dir).is_err());
    assert!(ensure_output_dir(&link_dir.join("sub")).is_err());

    let link_file = tmp.path().join("link_file.txt");
    symlink(&real_file, &link_file).expect("create file symlink");

    assert!(resolve_child_path(tmp.path(), Path::new("link_file.txt")).is_err());
    assert!(atomic_write(&link_file, b"overwrite").is_err());
    assert_eq!(fs::read(&real_file).expect("read target"), b"secret");
}

#[test]
fn atomic_write_succeeds_and_cleans_up_on_interrupted_or_unwritable_write() {
    let tmp = TempDir::new("atomic");
    let dest = tmp.path().join("manifest.json");

    // Initial write creates the file and leaves no stray temp files.
    atomic_write(&dest, b"{\"v\":1}\n").expect("initial atomic write");
    assert_eq!(fs::read(&dest).expect("read v1"), b"{\"v\":1}\n");
    assert_eq!(dir_entries(tmp.path()), vec!["manifest.json"]);

    // Subsequent write replaces cleanly.
    atomic_write(&dest, b"{\"v\":2}\n").expect("second atomic write");
    assert_eq!(fs::read(&dest).expect("read v2"), b"{\"v\":2}\n");
    assert_eq!(dir_entries(tmp.path()), vec!["manifest.json"]);

    // Interrupted write leaves original destination untouched with no stray temp file.
    let err = atomic_write_with(&dest, |f| {
        f.write_all(b"partial-corrupt-data")?;
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "simulated crash",
        ))
    });
    assert!(err.is_err());
    assert_eq!(fs::read(&dest).expect("read intact v2"), b"{\"v\":2}\n");
    assert_eq!(dir_entries(tmp.path()), vec!["manifest.json"]);

    // Writing onto an existing directory fails cleanly with no stray temp file.
    let subdir = tmp.path().join("subdir");
    fs::create_dir(&subdir).expect("create subdir");
    assert!(atomic_write(&subdir, b"nope").is_err());
    assert_eq!(dir_entries(tmp.path()), vec!["manifest.json", "subdir"]);

    // Missing parent directory fails cleanly.
    let missing_parent = tmp.path().join("missing").join("out.txt");
    assert!(atomic_write(&missing_parent, b"nope").is_err());
}

#[test]
fn json_string_helpers_round_trip_via_foundation_json() {
    let samples = [
        "",
        "plain ascii 123",
        "quote \" backslash \\ slash /",
        "controls \x08 \x0c \n \r \t \x00 \x01 \x1f",
        "unicode café 日本語 🚀",
    ];
    for s in samples {
        let quoted = json_quoted(s);
        let parsed = parse_json(&quoted).expect("parse json_quoted");
        assert_eq!(parsed, JsonValue::String(s.to_string()));

        let escaped = escape_json_str(s);
        assert_eq!(format!("\"{escaped}\""), quoted);

        let mut buf = String::from("{\"k\":");
        push_json_quoted(&mut buf, s);
        buf.push('}');
        let obj = parse_json(&buf).expect("parse object");
        assert_eq!(obj.get("k").and_then(JsonValue::as_str), Some(s));
    }

    assert_eq!(json_number(-0.0), "0.0");
    assert_eq!(json_number(42.0), "42.0");
    assert_eq!(json_number(3.5), "3.5");
    assert_eq!(json_number(f64::NAN), "null");
    assert_eq!(json_number(f64::INFINITY), "null");
}

#[test]
fn plot_canvas_draws_axes_polyline_points_and_exports_ppm_and_png() {
    assert!(PlotCanvas::new(0, 10, [0, 0, 0, 255]).is_err());
    assert!(PlotCanvas::new(10, 0, [0, 0, 0, 255]).is_err());

    let bg = [245, 245, 240, 255];
    let grid = [210, 210, 205, 255];
    let axis = [40, 40, 40, 255];
    let line = [200, 30, 30, 255];
    let pt_color = [20, 90, 210, 255];

    let mut canvas = PlotCanvas::new(64, 48, bg).expect("create canvas");
    assert_eq!(canvas.width(), 64);
    assert_eq!(canvas.height(), 48);
    assert_eq!(canvas.pixel(0, 0), Some(bg));
    assert_eq!(canvas.pixel(64, 0), None);

    let margin = 6;
    canvas.draw_axes_and_grid(margin, 4, 4, grid, axis);
    // Axes intersect at bottom-left of plot area: (margin, height - 1 - margin).
    assert_eq!(canvas.pixel(6, 41), Some(axis));
    assert_eq!(canvas.pixel(6, 6), Some(axis));
    assert_eq!(canvas.pixel(57, 41), Some(axis));

    let series = [(0.0, 0.0), (1.0, 0.5), (2.0, 1.0)];
    let bounds = PlotBounds::from_points(&series).expect("compute bounds");
    assert!(bounds.is_valid());
    canvas.draw_polyline(&series, bounds, margin, line);
    // Midpoint (1.0, 0.5) maps to (6 + round(0.5*51), 41 - round(0.5*35)) = (32, 23).
    assert_eq!(canvas.pixel(32, 23), Some(line));

    let markers = [(0.0, 0.0), (2.0, 1.0)];
    canvas.draw_points(&markers, bounds, margin, 2, pt_color);
    assert_eq!(canvas.pixel(6, 41), Some(pt_color));
    assert_eq!(canvas.pixel(57, 6), Some(pt_color));

    // Constant-axis and empty/non-finite bounds handling.
    let single = PlotBounds::from_points(&[(5.0, 7.0)]).expect("single point bounds");
    assert!(single.is_valid());
    assert!(PlotBounds::from_points(&[]).is_none());
    assert!(PlotBounds::from_points(&[(f64::NAN, 1.0)]).is_none());

    // Isolated finite point surrounded by NaN is still plotted.
    let mut iso = PlotCanvas::new(16, 16, bg).expect("iso canvas");
    iso.draw_polyline(
        &[(0.0, 0.0), (f64::NAN, f64::NAN), (1.0, 1.0)],
        PlotBounds {
            x_min: 0.0,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 1.0,
        },
        2,
        line,
    );
    assert_eq!(iso.pixel(2, 13), Some(line));
    assert_eq!(iso.pixel(13, 2), Some(line));

    // PPM export check.
    let ppm = canvas.to_ppm_bytes();
    let header = b"P6\n64 48\n255\n";
    assert!(ppm.starts_with(header));
    assert_eq!(ppm.len(), header.len() + 64 * 48 * 3);
    assert_eq!(canvas.rgb_bytes().len(), 64 * 48 * 3);

    // PNG export check.
    let png = canvas.to_png_bytes().expect("encode png");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.len() > 24);
}

#[test]
fn plot_canvas_clips_finite_outliers_and_handles_large_flat_bounds() {
    let bg = [0, 0, 0, 255];
    let fg = [255, 80, 40, 255];
    let bounds = PlotBounds {
        x_min: 0.0,
        x_max: 1.0,
        y_min: 0.0,
        y_max: 1.0,
    };
    let margin = 4;

    // Horizontal segment crossing the plot area from huge outliers clips to plot rect.
    let mut horiz = PlotCanvas::new(32, 32, bg).expect("canvas");
    horiz.draw_polyline(&[(-1e30, 0.5), (1e30, 0.5)], bounds, margin, fg);
    // Mid-height pixel on left/right edges of plot rect (4..=27) is drawn.
    // y = 27 - round(0.5 * 23) = 27 - 12 = 15.
    assert_eq!(horiz.pixel(4, 15), Some(fg));
    assert_eq!(horiz.pixel(27, 15), Some(fg));
    // Margin stays untouched.
    assert_eq!(horiz.pixel(3, 15), Some(bg));
    assert_eq!(horiz.pixel(28, 15), Some(bg));

    // Diagonal segment from huge outliers clips corner-to-corner inside plot rect.
    let mut diag = PlotCanvas::new(32, 32, bg).expect("canvas");
    diag.draw_polyline(&[(-1e30, -1e30), (1e30, 1e30)], bounds, margin, fg);
    assert_eq!(diag.pixel(4, 27), Some(fg));
    assert_eq!(diag.pixel(27, 4), Some(fg));
    assert_eq!(diag.pixel(3, 28), Some(bg));
    assert_eq!(diag.pixel(28, 3), Some(bg));

    // Segment ending at f64::MAX clips to right edge without overflow.
    let mut max_seg = PlotCanvas::new(32, 32, bg).expect("canvas");
    max_seg.draw_polyline(&[(0.5, 0.5), (f64::MAX, 0.5)], bounds, margin, fg);
    assert_eq!(max_seg.pixel(16, 15), Some(fg));
    assert_eq!(max_seg.pixel(27, 15), Some(fg));
    assert_eq!(max_seg.pixel(28, 15), Some(bg));

    // Off-rect outliers (including 1e7 that would otherwise walk millions of pixels)
    // and isolated outlier points leave the canvas unchanged.
    let mut empty = PlotCanvas::new(32, 32, bg).expect("canvas");
    empty.draw_polyline(&[(1e7, 0.5), (2e7, 0.5)], bounds, margin, fg);
    empty.draw_polyline(&[(-1e30, 2.0), (1e30, 2.0)], bounds, margin, fg);
    empty.draw_polyline(
        &[(f64::NAN, 0.0), (1e30, 1e30), (f64::NAN, 0.0)],
        bounds,
        margin,
        fg,
    );
    empty.draw_points(
        &[(1e30, 1e30), (-1e30, 0.5), (1e7, 1e7), (f64::MAX, f64::MIN)],
        bounds,
        margin,
        3,
        fg,
    );
    empty.draw_points(&[(1e30, 0.5)], bounds, margin, i32::MAX, fg);
    assert!(empty.rgba().as_chunks::<4>().0.iter().all(|&px| px == bg));

    // Large-magnitude flat axes produce valid, finite bounds.
    for v in [1e17, -1e17, 1e308, -1e308, f64::MAX, -f64::MAX] {
        let flat = PlotBounds::from_points(&[(v, v)]).expect("flat bounds");
        assert!(flat.is_valid(), "expected valid bounds for {v:e}: {flat:?}");
        assert!(flat.x_min <= v && v <= flat.x_max);
        assert!(flat.y_min <= v && v <= flat.y_max);
    }
}
