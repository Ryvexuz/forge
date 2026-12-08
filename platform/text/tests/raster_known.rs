use std::collections::HashMap;
use std::path::Path;

use text::raster::{RasterCmd, rasterize_coverage};

fn parse_cmds(raw: &str) -> Vec<RasterCmd> {
    raw.split(';')
        .map(|part| {
            let toks: Vec<&str> = part.split_ascii_whitespace().collect();
            match toks[0] {
                "M" => RasterCmd::MoveTo(toks[1].parse().unwrap(), toks[2].parse().unwrap()),
                "L" => RasterCmd::LineTo(toks[1].parse().unwrap(), toks[2].parse().unwrap()),
                "Q" => RasterCmd::QuadTo(
                    toks[1].parse().unwrap(),
                    toks[2].parse().unwrap(),
                    toks[3].parse().unwrap(),
                    toks[4].parse().unwrap(),
                ),
                "C" => RasterCmd::CubicTo(
                    toks[1].parse().unwrap(),
                    toks[2].parse().unwrap(),
                    toks[3].parse().unwrap(),
                    toks[4].parse().unwrap(),
                    toks[5].parse().unwrap(),
                    toks[6].parse().unwrap(),
                ),
                "Z" => RasterCmd::Close,
                other => panic!("unknown raster cmd {other}"),
            }
        })
        .collect()
}

fn run_raster_case(case_name: &str) {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(manifest.join("tests/fixtures/raster_shapes.txt")).unwrap();
    let mut found = false;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Parse key=val pairs preserving spaces inside cmds= by splitting on known keys or using first token.
        let mut kv: HashMap<&str, &str> = HashMap::new();
        for tok in line.split_ascii_whitespace() {
            if let Some((k, v)) = tok.split_once('=') {
                kv.insert(k, v);
            }
        }
        let _ = kv;

        if !line.starts_with(&format!("case={case_name} ")) {
            continue;
        }
        found = true;
        let w_idx = line.find("width=").unwrap();
        let h_idx = line.find("height=").unwrap();
        let cmds_idx = line.find("cmds=").unwrap();
        let chk_idx = line.find("check=").unwrap();

        let w: usize = line[w_idx + 6..h_idx].trim().parse().unwrap();
        let h: usize = line[h_idx + 7..cmds_idx].trim().parse().unwrap();
        let cmds_str = line[cmds_idx + 5..chk_idx].trim();
        let chk_str = line[chk_idx + 6..].trim();

        let cmds = parse_cmds(cmds_str);
        let cov = rasterize_coverage(&cmds, w, h);
        for item in chk_str.split(';') {
            let (coord_s, exp_s) = item.split_once(':').unwrap();
            let (xs, ys) = coord_s.split_once(',').unwrap();
            let x: usize = xs.parse().unwrap();
            let y: usize = ys.parse().unwrap();
            let exp: u8 = exp_s.parse().unwrap();
            let got = cov[y * w + x];
            assert_eq!(
                got, exp,
                "case {case_name} pixel ({x},{y}) expected {exp}, got {got}"
            );
        }
    }
    assert!(found, "missing raster case {case_name}");
}

#[test]
fn raster_square_known_coverage() {
    run_raster_case("square_aligned");
    run_raster_case("square_half_pixel");
}

#[test]
fn raster_triangle_known_coverage() {
    run_raster_case("triangle_right");
}

#[test]
fn raster_curves_and_canvas_clipping_are_deterministic() {
    let cmds = vec![
        RasterCmd::MoveTo(-2.0, 2.0),
        RasterCmd::QuadTo(4.0, -1.0, 10.0, 4.0),
        RasterCmd::CubicTo(10.0, 8.0, 4.0, 9.0, -2.0, 6.0),
        RasterCmd::Close,
    ];
    let a = rasterize_coverage(&cmds, 8, 8);
    let b = rasterize_coverage(&cmds, 8, 8);
    assert_eq!(a, b);
    assert!(a.contains(&255));
    assert_eq!(a[0], 0);
}
