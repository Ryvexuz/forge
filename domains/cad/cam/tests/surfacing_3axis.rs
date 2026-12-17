//! GAP3-05: 3-axis ball-nose surfacing (parallel raster + waterline), RS-274 XYZ
//! export, and fail-closed backplot verification against the target surface mesh.

use std::sync::OnceLock;

use cam::{
    BackplotConfig, CamError, ContourSide, CuttingParams, Operation, Polygon2D, StockSpec,
    SurfaceBackplotConfig, SurfaceIndex, SurfaceMesh, SurfaceStrategy, ToolMove, ToolProfile,
    ToolSpec, Toolpath, analyze_surface_gcode, ball_nose_stepover_for_scallop, export_gcode_rs274,
    generate_toolpath, parse_gcode_rs274, simulate_and_verify_gcode,
    simulate_and_verify_surface_gcode,
};

const HALF: f64 = 15.0;
/// Dome tessellation: 0.375 mm cells, fine enough that facet creases in the concave
/// fillet leave under 0.005 mm of rest material for the 3 mm ball.
const DOME_GRID: usize = 80;
/// Block tessellation: 0.75 mm cells.
const BLOCK_GRID: usize = 40;
const SCALLOP: f64 = 0.02;
const TOL: f64 = 0.005;

// Spherical dome (radius 10, centre z = -4) blended into the z = 0 plate by a concave
// fillet of radius 4 (> ball radius 3, so every point is reachable by the ball).
const DOME_RS: f64 = 10.0;
const DOME_C0: f64 = -4.0;
const DOME_RF: f64 = 4.0;

fn dome_z(x: f64, y: f64) -> f64 {
    let rho = x.hypot(y);
    let rho_f = ((DOME_RS + DOME_RF).powi(2) - (DOME_RF - DOME_C0).powi(2)).sqrt();
    let rho_t = rho_f * DOME_RS / (DOME_RS + DOME_RF);
    if rho <= rho_t {
        DOME_C0 + (DOME_RS * DOME_RS - rho * rho).sqrt()
    } else if rho < rho_f {
        DOME_RF - (DOME_RF * DOME_RF - (rho - rho_f).powi(2)).max(0.0).sqrt()
    } else {
        0.0
    }
}

// Rounded-rectangle block (10 x 6 core): convex top-edge fillet of radius 3, then a
// concave base fillet of radius 4 down to the plate. Height 7, rounded corners.
fn block_z(x: f64, y: f64) -> f64 {
    let (a, b, rc, rb) = (5.0, 3.0, 3.0, 4.0);
    let dd = (x.abs() - a).max(0.0).hypot((y.abs() - b).max(0.0));
    if dd <= rc {
        rb + (rc * rc - dd * dd).sqrt()
    } else if dd < rc + rb {
        rb - (rb * rb - (dd - rc - rb).powi(2)).max(0.0).sqrt()
    } else {
        0.0
    }
}

/// Tessellated heightfield on `[-half, half]^2` with `n x n` cells (two triangles each).
fn heightfield(half: f64, n: usize, f: impl Fn(f64, f64) -> f64) -> SurfaceMesh {
    let step = 2.0 * half / n as f64;
    let mut vertices = Vec::new();
    for j in 0..=n {
        for i in 0..=n {
            let x = -half + step * i as f64;
            let y = -half + step * j as f64;
            vertices.push([x, y, f(x, y)]);
        }
    }
    let w = (n + 1) as u32;
    let mut triangles = Vec::new();
    for j in 0..n as u32 {
        for i in 0..n as u32 {
            let v00 = j * w + i;
            let v10 = v00 + 1;
            let v01 = v00 + w;
            let v11 = v01 + 1;
            triangles.push([v00, v10, v11]);
            triangles.push([v00, v11, v01]);
        }
    }
    SurfaceMesh::new(vertices, triangles).unwrap()
}

/// Independent mesh height lookup for a `heightfield` mesh (same triangulation).
fn heightfield_z_and_nz(mesh: &SurfaceMesh, half: f64, n: usize, x: f64, y: f64) -> (f64, f64) {
    let step = 2.0 * half / n as f64;
    let i = (((x + half) / step).floor() as usize).min(n - 1);
    let j = (((y + half) / step).floor() as usize).min(n - 1);
    let w = n + 1;
    let v = |ii: usize, jj: usize| mesh.vertices[jj * w + ii];
    let (p00, p10, p01, p11) = (v(i, j), v(i + 1, j), v(i, j + 1), v(i + 1, j + 1));
    let u = (x - p00[0]) / step;
    let t = (y - p00[1]) / step;
    // Lower triangle (v00, v10, v11) when u >= t, else (v00, v11, v01).
    let (a, b, c) = if u >= t {
        (p00, p10, p11)
    } else {
        (p00, p11, p01)
    };
    let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let nrm = [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ];
    let len = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
    let nz = (nrm[2] / len).abs();
    // Plane through a with normal nrm: z = a.z - (nx (x - ax) + ny (y - ay)) / nz.
    let z = a[2] - (nrm[0] * (x - a[0]) + nrm[1] * (y - a[1])) / nrm[2];
    (z, nz)
}

fn stock() -> StockSpec {
    StockSpec::new(-HALF, HALF, -HALF, HALF, 8.0, -5.0).unwrap()
}

fn ball() -> ToolSpec {
    ToolSpec::ball_nose(1, 6.0, 30.0).unwrap()
}

fn params() -> CuttingParams {
    CuttingParams {
        stepover_mm: 6.0,
        stepdown_mm: 2.0,
        safe_z_mm: 20.0,
        feed_xy_mm_min: 1200.0,
        feed_z_mm_min: 300.0,
        spindle_rpm: 10_000,
        lead_in_radius_mm: 0.0,
    }
}

fn surface_op(mesh: &SurfaceMesh, strategy: SurfaceStrategy) -> Operation {
    Operation::Surface3Axis {
        mesh: mesh.clone(),
        strategy,
        scallop_height_mm: SCALLOP,
        tolerance_mm: TOL,
    }
}

fn dome_mesh() -> &'static SurfaceMesh {
    static M: OnceLock<SurfaceMesh> = OnceLock::new();
    M.get_or_init(|| heightfield(HALF, DOME_GRID, dome_z))
}

fn block_mesh() -> &'static SurfaceMesh {
    static M: OnceLock<SurfaceMesh> = OnceLock::new();
    M.get_or_init(|| heightfield(HALF, BLOCK_GRID, block_z))
}

fn generate(mesh: &SurfaceMesh, strategy: SurfaceStrategy) -> (Toolpath, String) {
    let tp = generate_toolpath(&stock(), &ball(), &params(), &[surface_op(mesh, strategy)])
        .expect("surface toolpath generation");
    let nc = export_gcode_rs274(&tp).expect("RS-274 export");
    (tp, nc)
}

fn dome_raster() -> &'static (Toolpath, String) {
    static P: OnceLock<(Toolpath, String)> = OnceLock::new();
    P.get_or_init(|| generate(dome_mesh(), SurfaceStrategy::ParallelRaster))
}

/// (previous position, target, is_rapid) for every positioned move.
fn segments(moves: &[ToolMove]) -> Vec<([f64; 3], [f64; 3], bool)> {
    let mut out = Vec::new();
    let mut cur: Option<[f64; 3]> = None;
    for m in moves {
        let (t, rapid) = match *m {
            ToolMove::Rapid { x, y, z } => ([x, y, z], true),
            ToolMove::Linear { x, y, z, .. } => ([x, y, z], false),
            _ => continue,
        };
        out.push((cur.unwrap_or(t), t, rapid));
        cur = Some(t);
    }
    out
}

/// Checks the RS-274 round trip and returns the number of 3-axis contouring G01 moves
/// (Z interpolated simultaneously with XY motion).
fn check_rs274_round_trip(tp: &Toolpath, nc: &str) -> usize {
    let parsed = parse_gcode_rs274(nc).expect("exported G-code parses");
    assert!(parsed.metric_mm && parsed.absolute_mode && parsed.has_program_end);
    assert_eq!(parsed.spindle_rpm, Some(10_000));
    let src: Vec<_> = tp
        .moves
        .iter()
        .filter(|m| matches!(m, ToolMove::Rapid { .. } | ToolMove::Linear { .. }))
        .collect();
    let back: Vec<_> = parsed
        .moves
        .iter()
        .filter(|m| matches!(m, ToolMove::Rapid { .. } | ToolMove::Linear { .. }))
        .collect();
    assert_eq!(src.len(), back.len(), "move count survives the round trip");
    for (a, b) in src.iter().zip(&back) {
        match (a, b) {
            (
                ToolMove::Linear { x, y, z, feed },
                ToolMove::Linear {
                    x: x2,
                    y: y2,
                    z: z2,
                    feed: f2,
                },
            ) => {
                assert!((x - x2).abs() <= 5e-6 && (y - y2).abs() <= 5e-6 && (z - z2).abs() <= 5e-6);
                assert!((feed - f2).abs() <= 5e-4);
            }
            (
                ToolMove::Rapid { x, y, z },
                ToolMove::Rapid {
                    x: x2,
                    y: y2,
                    z: z2,
                },
            ) => {
                assert!((x - x2).abs() <= 5e-6 && (y - y2).abs() <= 5e-6 && (z - z2).abs() <= 5e-6);
            }
            _ => panic!("move kind changed in round trip: {a:?} vs {b:?}"),
        }
    }
    let xyz_lines = nc
        .lines()
        .filter(|l| l.starts_with("G01 X") && l.contains(" Y") && l.contains(" Z"))
        .count();
    assert_eq!(
        xyz_lines,
        back.iter()
            .filter(|m| matches!(m, ToolMove::Linear { .. }))
            .count()
    );
    segments(&parsed.moves)
        .iter()
        .filter(|(a, b, rapid)| {
            !rapid && (a[2] - b[2]).abs() > 1e-6 && (a[0] - b[0]).hypot(a[1] - b[1]) > 1e-6
        })
        .count()
}

fn assert_clean(label: &str, nc: &str, mesh: &SurfaceMesh) -> cam::SurfaceBackplotReport {
    let cfg = SurfaceBackplotConfig::default();
    let rep = analyze_surface_gcode(nc, &stock(), &ball(), mesh, &cfg).unwrap();
    println!(
        "{label}: cut={} rapid={} contact={} samples={} gouges={} crashes={} \
         max_gouge={:.6} max_surface_error={:.6} at {:?} min_tip={:.4}",
        rep.cut_move_count,
        rep.rapid_move_count,
        rep.contact_move_count,
        rep.samples_checked,
        rep.gouge_count,
        rep.rapid_crash_count,
        rep.max_gouge_mm,
        rep.max_surface_error_mm,
        rep.max_surface_error_at,
        rep.min_tip_z_mm
    );
    let verified = simulate_and_verify_surface_gcode(nc, &stock(), &ball(), mesh, &cfg)
        .unwrap_or_else(|e| panic!("{label}: verification failed: {e}"));
    assert_eq!(verified, rep);
    assert_eq!(rep.gouge_count, 0, "{label}");
    assert_eq!(rep.rapid_crash_count, 0, "{label}");
    assert!(
        rep.max_surface_error_mm < 0.02,
        "{label}: {}",
        rep.max_surface_error_mm
    );
    assert!(rep.max_gouge_mm <= cfg.gouge_tol_mm, "{label}");
    rep
}

#[test]
fn scallop_stepover_formula_and_tool_profiles() {
    // s = 2 * sqrt(h * (2R - h))
    for (r, h) in [(3.0, 0.01), (3.0, 0.02), (5.0, 0.1), (1.0, 0.999)] {
        let s = ball_nose_stepover_for_scallop(r, h).unwrap();
        assert!((s - 2.0 * (h * (2.0 * r - h)).sqrt()).abs() < 1e-12);
        // Inverse: the flat-surface scallop of stepover s is exactly h.
        let back = r - (r * r - 0.25 * s * s).sqrt();
        assert!((back - h).abs() < 1e-9);
    }
    for (r, h) in [(3.0, 0.0), (3.0, -0.1), (3.0, 3.0), (3.0, 4.0), (0.0, 0.1)] {
        assert!(matches!(
            ball_nose_stepover_for_scallop(r, h),
            Err(CamError::InvalidInput { .. })
        ));
    }
    assert!(matches!(
        ball_nose_stepover_for_scallop(3.0, f64::NAN),
        Err(CamError::NonFinite { .. })
    ));

    let flat = ToolSpec::new(1, 6.0, 25.0).unwrap();
    assert_eq!(flat.profile, ToolProfile::FlatEndMill);
    assert_eq!(ToolProfile::default(), ToolProfile::FlatEndMill);
    let b = ToolSpec::ball_nose(2, 6.0, 25.0).unwrap();
    assert_eq!(b.profile, ToolProfile::BallNose);
    assert_eq!(b.tool_number, 2);
    assert_eq!(
        flat.clone().with_profile(ToolProfile::BallNose).profile,
        ToolProfile::BallNose
    );
    assert!(ToolSpec::ball_nose(0, 6.0, 25.0).is_err());
    assert!(ToolSpec::ball_nose(1, f64::NAN, 25.0).is_err());
}

#[test]
fn drop_cutter_radius_offset_matches_analytic_sphere_and_brute_force() {
    // Fine cap of the dome sphere: vertices on the sphere, so the mesh is inscribed.
    let cap = heightfield(5.0, 50, |x, y| {
        DOME_C0 + (DOME_RS * DOME_RS - x * x - y * y).sqrt()
    });
    let idx = SurfaceIndex::new(&cap).unwrap();
    let ball = ball();
    let flat = ToolSpec::new(1, 6.0, 30.0).unwrap();
    let r = ball.radius_mm();
    let mut worst_ball = 0.0_f64;
    let mut worst_flat = 0.0_f64;
    for &(x, y) in &[
        (0.0, 0.0),
        (0.7, -0.3),
        (1.2, 0.9),
        (-1.5, 0.4),
        (0.0, 1.9),
        (1.4, 1.4),
    ] {
        let rho = f64::hypot(x, y);
        // Ball centre rides on the sphere offset by R: tip = c0 + sqrt((Rs+R)^2 - rho^2) - R.
        let exact = DOME_C0 + ((DOME_RS + r).powi(2) - rho * rho).sqrt() - r;
        let dc = idx.drop_cutter_tip_z(&ball, x, y).unwrap();
        assert!(
            dc <= exact + 1e-9,
            "inscribed mesh cannot lift the ball above the sphere"
        );
        worst_ball = worst_ball.max(exact - dc);
        // The ball touches the mesh exactly: centre-to-mesh distance equals R.
        let d = idx.distance_to_point([x, y, dc + r], 2.0 * r).unwrap();
        assert!((d - r).abs() < 1e-9, "ball contact distance {d}");

        // Flat end: highest sphere point under the disc of radius R.
        let rim = (rho - r).max(0.0);
        let exact_flat = DOME_C0 + (DOME_RS * DOME_RS - rim * rim).sqrt();
        let dcf = idx.drop_cutter_tip_z(&flat, x, y).unwrap();
        assert!(dcf <= exact_flat + 1e-9);
        worst_flat = worst_flat.max(exact_flat - dcf);
    }
    println!("drop-cutter vs analytic sphere: ball {worst_ball:.6} mm, flat {worst_flat:.6} mm");
    assert!(worst_ball < 0.003, "ball-nose offset error {worst_ball}");
    assert!(worst_flat < 0.003, "flat-end error {worst_flat}");

    // Brute force on the filleted dome mesh: sample every triangle densely and take the
    // highest ball-centre height over all sample points. The drop-cutter is exact, so it
    // must lie on or above that bound (no penetration of any sample), and close to it.
    let mesh = dome_mesh();
    let idx = SurfaceIndex::new(mesh).unwrap();
    let m = 12;
    let mut worst = 0.0_f64;
    for &(x, y) in &[
        (0.0, 0.0),
        (6.3, 2.1),
        (-8.7, -3.2),
        (10.5, 0.4),
        (3.3, -11.9),
        (14.0, 14.0),
    ] {
        let mut brute = f64::NEG_INFINITY;
        for t in &mesh.triangles {
            let p = t.map(|i| mesh.vertices[i as usize]);
            for a in 0..=m {
                for b in 0..=(m - a) {
                    let (u, v) = (a as f64 / m as f64, b as f64 / m as f64);
                    let w = 1.0 - u - v;
                    let q: [f64; 3] =
                        std::array::from_fn(|k| w * p[0][k] + u * p[1][k] + v * p[2][k]);
                    let d2 = (q[0] - x).powi(2) + (q[1] - y).powi(2);
                    if d2 <= r * r {
                        brute = brute.max(q[2] + (r * r - d2).sqrt() - r);
                    }
                }
            }
        }
        let dc = idx.drop_cutter_tip_z(&ball, x, y).unwrap();
        assert!(
            dc >= brute - 1e-9,
            "drop-cutter {dc} below sampled contact {brute}"
        );
        worst = worst.max(dc - brute);
    }
    println!("drop-cutter vs brute-force sampled contact: max excess {worst:.6} mm");
    assert!(
        worst < 0.01,
        "drop-cutter {worst} mm above dense sampled contact"
    );
}

#[test]
fn parallel_raster_dome_ball_nose_exports_rs274_and_verifies_clean() {
    let (tp, nc) = dome_raster();
    let xyz = check_rs274_round_trip(tp, nc);
    println!(
        "dome raster: {} moves, {xyz} 3-axis XYZ G01 moves",
        tp.moves.len()
    );
    assert!(
        xyz > 500,
        "raster over a dome must be genuinely 3-axis ({xyz})"
    );
    // Coverage: the cutting moves span the whole stock XY region.
    let cut: Vec<_> = segments(&tp.moves)
        .into_iter()
        .filter(|s| !s.2)
        .map(|s| s.1)
        .collect();
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in &cut {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    assert!(lo[0] <= -HALF + 1e-9 && hi[0] >= HALF - 1e-9);
    assert!(lo[1] <= -HALF + 1e-9 && hi[1] >= HALF - 1e-9);
    // Dome top is z = 6; the ball tip reaches it at the apex.
    assert!((hi[2] - 6.0).abs() < 0.01, "apex tip z {}", hi[2]);
    let rep = assert_clean("dome raster", nc, dome_mesh());
    assert!(rep.contact_move_count > 1000);
}

#[test]
fn waterline_dome_ball_nose_verifies_clean() {
    let (tp, nc) = generate(dome_mesh(), SurfaceStrategy::Waterline);
    check_rs274_round_trip(&tp, &nc);
    let idx = SurfaceIndex::new(dome_mesh()).unwrap();
    let levels = check_waterline_levels(&tp, &idx);
    println!(
        "dome waterline: {} moves, {levels} Z levels",
        tp.moves.len()
    );
    // Dome tip height spans 0..6 with dz = s(h - tol) ~ 0.6 mm.
    assert!(levels >= 8, "{levels}");
    assert_clean("dome waterline", &nc, dome_mesh());
}

#[test]
fn parallel_raster_filleted_block_verifies_clean() {
    let (tp, nc) = generate(block_mesh(), SurfaceStrategy::ParallelRaster);
    let xyz = check_rs274_round_trip(&tp, &nc);
    println!(
        "block raster: {} moves, {xyz} 3-axis XYZ G01 moves",
        tp.moves.len()
    );
    assert!(xyz > 200);
    assert_clean("block raster", &nc, block_mesh());
}

#[test]
fn waterline_filleted_block_verifies_clean() {
    let (tp, nc) = generate(block_mesh(), SurfaceStrategy::Waterline);
    check_rs274_round_trip(&tp, &nc);
    let idx = SurfaceIndex::new(block_mesh()).unwrap();
    let levels = check_waterline_levels(&tp, &idx);
    println!(
        "block waterline: {} moves, {levels} Z levels",
        tp.moves.len()
    );
    assert!(levels >= 10, "{levels}");
    assert_clean("block waterline", &nc, block_mesh());
}

/// Every contour move stays at one Z level, on the air side of the drop-cutter surface.
/// Returns the number of distinct levels.
fn check_waterline_levels(tp: &Toolpath, idx: &SurfaceIndex) -> usize {
    let tool = ball();
    let mut levels: Vec<f64> = Vec::new();
    for (a, b, rapid) in segments(&tp.moves) {
        if rapid || (a[0] == b[0] && a[1] == b[1]) {
            continue; // rapids and vertical plunges
        }
        assert!((a[2] - b[2]).abs() < 1e-12, "contour move changes Z");
        let dc = idx.drop_cutter_tip_z(&tool, b[0], b[1]).unwrap();
        assert!(
            dc <= b[2] + 1e-9,
            "contour point below drop-cutter surface: {dc} > {}",
            b[2]
        );
        if levels.iter().all(|l| (l - b[2]).abs() > 1e-9) {
            levels.push(b[2]);
        }
    }
    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let dz = sorted.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
    let s = ball_nose_stepover_for_scallop(3.0, SCALLOP - TOL).unwrap();
    assert!(
        dz <= s + 1e-9,
        "waterline Z step {dz} exceeds scallop step {s}"
    );
    levels.len()
}

#[test]
fn raster_scallop_height_is_within_requested_bound() {
    // Independent measurement: z-buffer of the swept ball envelope from the exported
    // G-code over a strip crossing plate, concave fillet, sphere flank and apex.
    let (_, nc) = dome_raster();
    let parsed = parse_gcode_rs274(nc).unwrap();
    let mesh = dome_mesh();
    let r = 3.0;
    let (wx0, wx1, wy0, wy1, g) = (-1.0, 1.0, -14.5, 14.5, 0.05);
    let nx = ((wx1 - wx0) / g) as usize + 1;
    let ny = ((wy1 - wy0) / g) as usize + 1;
    let mut env = vec![f64::INFINITY; nx * ny];
    for (a, b, rapid) in segments(&parsed.moves) {
        if rapid {
            continue;
        }
        let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt();
        let n = (len / 0.05).ceil().max(1.0) as usize;
        for s in 0..=n {
            let t = s as f64 / n as f64;
            let p: [f64; 3] = std::array::from_fn(|k| a[k] + t * (b[k] - a[k]));
            if p[0] < wx0 - r || p[0] > wx1 + r || p[1] < wy0 - r || p[1] > wy1 + r {
                continue;
            }
            for j in 0..ny {
                let y = wy0 + g * j as f64;
                let dy = y - p[1];
                if dy.abs() > r {
                    continue;
                }
                for i in 0..nx {
                    let x = wx0 + g * i as f64;
                    let d2 = (x - p[0]).powi(2) + dy * dy;
                    if d2 <= r * r {
                        let z = p[2] + r - (r * r - d2).sqrt();
                        let c = &mut env[j * nx + i];
                        if z < *c {
                            *c = z;
                        }
                    }
                }
            }
        }
    }
    let mut worst = 0.0_f64;
    let mut worst_flat = 0.0_f64;
    let mut worst_curved = 0.0_f64;
    for j in 0..ny {
        let y = wy0 + g * j as f64;
        for i in 0..nx {
            let x = wx0 + g * i as f64;
            let e = env[j * nx + i];
            assert!(e.is_finite(), "strip point ({x}, {y}) never machined");
            let (zs, nz) = heightfield_z_and_nz(mesh, HALF, DOME_GRID, x, y);
            // Vertical residual converted to normal (scallop) height.
            let residual = (e - zs) * nz;
            assert!(
                residual > -0.01,
                "envelope below surface at ({x}, {y}): {residual}"
            );
            worst = worst.max(residual);
            if y.abs() > 12.0 {
                worst_flat = worst_flat.max(residual);
            } else {
                worst_curved = worst_curved.max(residual);
            }
        }
    }
    println!(
        "measured scallop: max {worst:.5} mm (plate {worst_flat:.5}, curved {worst_curved:.5}), bound {SCALLOP}"
    );
    assert!(
        worst <= SCALLOP,
        "measured scallop {worst} exceeds bound {SCALLOP}"
    );
    // The measurement is meaningful: on the plate the cusp sits close to the budget
    // h - tol = 0.015 mm, not at zero.
    assert!(
        worst_flat > 0.01,
        "plate scallop {worst_flat} implausibly small"
    );
}

/// Replaces the Z word of `line` by `z`.
fn with_z(line: &str, z: f64) -> String {
    line.split(' ')
        .map(|w| {
            if w.starts_with('Z') {
                format!("Z{z:.5}")
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn word(line: &str, letter: char) -> f64 {
    line.split(' ')
        .find_map(|w| w.strip_prefix(letter))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn planted_gouge_in_exported_gcode_fails_closed() {
    let (_, nc) = dome_raster();
    let lines: Vec<&str> = nc.lines().collect();
    // A cutting move on the dome flank, well inside the program.
    let target = (lines.len() / 2..lines.len())
        .find(|&i| {
            let l = lines[i];
            l.starts_with("G01 ")
                && lines[i - 1].starts_with("G01 ")
                && word(l, 'Z') > 3.0
                && word(l, 'Z') < 5.0
        })
        .expect("a G01 move on the dome flank");
    let z = word(lines[target], 'Z');
    let mut edited: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    edited[target] = with_z(lines[target], z - 0.3);
    let bad = edited.join("\n") + "\n";
    assert!(
        parse_gcode_rs274(&bad).is_ok(),
        "planted program stays valid RS-274"
    );

    let cfg = SurfaceBackplotConfig::default();
    let rep = analyze_surface_gcode(&bad, &stock(), &ball(), dome_mesh(), &cfg).unwrap();
    println!(
        "planted gouge: gouges={} max_gouge={:.4} at {:?}",
        rep.gouge_count, rep.max_gouge_mm, rep.first_gouge
    );
    assert!(rep.gouge_count >= 1);
    // 0.3 mm vertical on a flank of up to ~45 degrees is >= ~0.2 mm normal penetration.
    assert!(rep.max_gouge_mm > 0.15, "{}", rep.max_gouge_mm);
    let err =
        simulate_and_verify_surface_gcode(&bad, &stock(), &ball(), dome_mesh(), &cfg).unwrap_err();
    match err {
        CamError::GougeDetected { excess_mm, .. } => assert!(excess_mm > 0.15),
        other => panic!("expected GougeDetected, got {other}"),
    }
}

#[test]
fn planted_rapid_crashes_fail_closed() {
    let (_, nc) = dome_raster();
    let cfg = SurfaceBackplotConfig::default();
    let lines: Vec<&str> = nc.lines().collect();

    // 1. Turn the first feed plunge into a rapid straight into the stock.
    let plunge = (1..lines.len())
        .find(|&i| lines[i].starts_with("G01 ") && lines[i - 1].starts_with("G00 "))
        .unwrap();
    let l = lines[plunge];
    let rapid_plunge = format!(
        "G00 X{:.5} Y{:.5} Z{:.5}",
        word(l, 'X'),
        word(l, 'Y'),
        word(l, 'Z')
    );
    let mut edited: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    edited[plunge] = rapid_plunge;
    edited.insert(plunge + 1, l.to_string());
    let bad = edited.join("\n") + "\n";
    let rep = analyze_surface_gcode(&bad, &stock(), &ball(), dome_mesh(), &cfg).unwrap();
    println!(
        "rapid plunge: crashes={} at {:?}",
        rep.rapid_crash_count, rep.first_rapid_crash
    );
    assert!(rep.rapid_crash_count >= 1);
    assert!(matches!(
        simulate_and_verify_surface_gcode(&bad, &stock(), &ball(), dome_mesh(), &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));

    // 2. A low rapid traverse straight through the dome after the cut finished.
    let end = lines.iter().rposition(|l| l.starts_with("G00 ")).unwrap();
    let mut edited: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    edited.insert(end + 1, "G00 X-14.00000 Y0.00000 Z20.00000".to_string());
    edited.insert(end + 2, "G00 X-14.00000 Y0.00000 Z3.00000".to_string());
    edited.insert(end + 3, "G00 X14.00000 Y0.00000 Z3.00000".to_string());
    let bad = edited.join("\n") + "\n";
    let rep = analyze_surface_gcode(&bad, &stock(), &ball(), dome_mesh(), &cfg).unwrap();
    assert!(rep.rapid_crash_count >= 1);
    assert!(
        rep.max_gouge_mm > 1.0,
        "rapid through the dome penetrates it"
    );
    assert!(matches!(
        simulate_and_verify_surface_gcode(&bad, &stock(), &ball(), dome_mesh(), &cfg),
        Err(CamError::RapidCrashDetected { .. })
    ));
}

fn handmade_toolpath(tool: &ToolSpec, pts: &[[f64; 3]]) -> Toolpath {
    let mut moves = vec![
        ToolMove::SpindleOn { rpm: 10_000 },
        ToolMove::Rapid {
            x: pts[0][0],
            y: pts[0][1],
            z: 20.0,
        },
    ];
    for (i, p) in pts.iter().enumerate() {
        moves.push(ToolMove::Linear {
            x: p[0],
            y: p[1],
            z: p[2],
            feed: if i == 0 { 300.0 } else { 1200.0 },
        });
    }
    let last = pts[pts.len() - 1];
    moves.push(ToolMove::Rapid {
        x: last[0],
        y: last[1],
        z: 20.0,
    });
    moves.push(ToolMove::SpindleOff);
    moves.push(ToolMove::ProgramEnd);
    Toolpath {
        tool: tool.clone(),
        stock: stock(),
        safe_z_mm: 20.0,
        operations: Vec::new(),
        moves,
    }
}

#[test]
fn constructed_dipping_paths_fail_closed_for_ball_and_flat_tools() {
    let mesh = dome_mesh();
    let idx = SurfaceIndex::new(mesh).unwrap();
    let cfg = SurfaceBackplotConfig::default();
    for tool in [ball(), ToolSpec::new(1, 6.0, 30.0).unwrap()] {
        // Exact drop-cutter path across the dome along y = 0.
        let mut pts: Vec<[f64; 3]> = (0..=560)
            .map(|i| {
                let x = -14.0 + 0.05 * i as f64;
                [x, 0.0, idx.drop_cutter_tip_z(&tool, x, 0.0).unwrap()]
            })
            .collect();
        let nc = export_gcode_rs274(&handmade_toolpath(&tool, &pts)).unwrap();
        let rep = simulate_and_verify_surface_gcode(&nc, &stock(), &tool, mesh, &cfg)
            .unwrap_or_else(|e| panic!("{:?} exact path rejected: {e}", tool.profile));
        assert_eq!(rep.gouge_count, 0);
        assert!(rep.contact_move_count > 500);
        assert!(rep.max_surface_error_mm < 0.02);

        // The same path dipping 0.1 mm into the dome flank at one point.
        let k = pts.iter().position(|p| p[0] >= 5.0).unwrap();
        pts[k][2] -= 0.1;
        let nc = export_gcode_rs274(&handmade_toolpath(&tool, &pts)).unwrap();
        let rep = analyze_surface_gcode(&nc, &stock(), &tool, mesh, &cfg).unwrap();
        assert!(rep.gouge_count >= 1, "{:?}", tool.profile);
        assert!(rep.max_gouge_mm > 0.05);
        assert!(matches!(
            simulate_and_verify_surface_gcode(&nc, &stock(), &tool, mesh, &cfg),
            Err(CamError::GougeDetected { .. })
        ));

        // A path hovering 0.5 mm above the surface never touches it: no contact moves,
        // so verification refuses to certify it.
        let air: Vec<[f64; 3]> = pts.iter().map(|p| [p[0], p[1], p[2] + 0.6]).collect();
        let nc = export_gcode_rs274(&handmade_toolpath(&tool, &air)).unwrap();
        assert!(matches!(
            simulate_and_verify_surface_gcode(&nc, &stock(), &tool, mesh, &cfg),
            Err(CamError::VerificationFailed { .. })
        ));
    }
}

#[test]
fn invalid_surface_inputs_error_cleanly() {
    let tri = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    assert!(matches!(
        SurfaceMesh::new(vec![], vec![]),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        SurfaceMesh::new(tri.clone(), vec![]),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        SurfaceMesh::new(
            vec![[0.0, 0.0, f64::NAN], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 2]]
        ),
        Err(CamError::NonFinite { .. })
    ));
    assert!(matches!(
        SurfaceMesh::new(
            vec![[0.0, 0.0, f64::INFINITY], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 2]]
        ),
        Err(CamError::NonFinite { .. })
    ));
    assert!(matches!(
        SurfaceMesh::new(
            vec![[0.0, 0.0, 1e9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 2]]
        ),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        SurfaceMesh::new(tri.clone(), vec![[0, 1, 3]]),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        SurfaceMesh::new(tri.clone(), vec![[0, 1, 1]]),
        Err(CamError::InvalidInput { .. })
    ));
    // Vertical triangle: no XY projected area.
    assert!(matches!(
        SurfaceMesh::new(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            vec![[0, 1, 2]]
        ),
        Err(CamError::InvalidInput { .. })
    ));
    // A mesh assembled without the checked constructor is still validated downstream.
    let raw = SurfaceMesh {
        vertices: vec![[0.0, 0.0, f64::NAN], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        triangles: vec![[0, 1, 2]],
    };
    assert!(matches!(
        SurfaceIndex::new(&raw),
        Err(CamError::NonFinite { .. })
    ));

    let mesh = dome_mesh();
    let gen_with = |tool: &ToolSpec, p: &CuttingParams, op: Operation| {
        generate_toolpath(&stock(), tool, p, &[op])
    };
    let op = |h: f64, tol: f64| Operation::Surface3Axis {
        mesh: mesh.clone(),
        strategy: SurfaceStrategy::ParallelRaster,
        scallop_height_mm: h,
        tolerance_mm: tol,
    };
    // Flat end mill is rejected: scallop bound and offset are ball-nose geometry.
    let flat = ToolSpec::new(1, 6.0, 30.0).unwrap();
    assert!(matches!(
        gen_with(
            &flat,
            &params(),
            surface_op(mesh, SurfaceStrategy::ParallelRaster)
        ),
        Err(CamError::InvalidInput { .. })
    ));
    for (h, tol) in [
        (0.0, 0.001),
        (-0.1, 0.001),
        (3.0, 0.001),
        (5.0, 0.001),
        (0.02, 0.02),
        (0.02, 0.05),
        (0.02, 1e-6),
    ] {
        assert!(
            matches!(
                gen_with(&ball(), &params(), op(h, tol)),
                Err(CamError::InvalidInput { .. })
            ),
            "h={h} tol={tol}"
        );
    }
    assert!(matches!(
        gen_with(&ball(), &params(), op(f64::NAN, 0.001)),
        Err(CamError::NonFinite { .. })
    ));
    assert!(matches!(
        gen_with(&ball(), &params(), op(0.02, f64::INFINITY)),
        Err(CamError::NonFinite { .. })
    ));
    // Stepover larger than the tool diameter.
    let mut p = params();
    p.stepover_mm = 6.5;
    assert!(matches!(
        gen_with(
            &ball(),
            &p,
            surface_op(mesh, SurfaceStrategy::ParallelRaster)
        ),
        Err(CamError::InvalidInput { .. })
    ));
    // Empty / corrupt mesh inside the operation.
    assert!(matches!(
        gen_with(
            &ball(),
            &params(),
            surface_op(&SurfaceMesh::default(), SurfaceStrategy::Waterline)
        ),
        Err(CamError::InvalidInput { .. })
    ));
    assert!(matches!(
        gen_with(
            &ball(),
            &params(),
            surface_op(&raw, SurfaceStrategy::Waterline)
        ),
        Err(CamError::NonFinite { .. })
    ));
    // Mesh poking above the stock top, or lying outside the stock XY.
    let tall = heightfield(HALF, 4, |_, _| 9.0);
    assert!(matches!(
        gen_with(
            &ball(),
            &params(),
            surface_op(&tall, SurfaceStrategy::ParallelRaster)
        ),
        Err(CamError::InvalidInput { .. })
    ));
    let mut far = heightfield(2.0, 2, |_, _| 1.0);
    for v in &mut far.vertices {
        v[0] += 100.0;
    }
    assert!(matches!(
        gen_with(
            &ball(),
            &params(),
            surface_op(&far, SurfaceStrategy::ParallelRaster)
        ),
        Err(CamError::InvalidInput { .. })
    ));
    // Flutes shorter than the cut depth (stock top 8 to plate 0).
    let short = ToolSpec::ball_nose(1, 6.0, 2.0).unwrap();
    assert!(matches!(
        gen_with(
            &short,
            &params(),
            surface_op(mesh, SurfaceStrategy::Waterline)
        ),
        Err(CamError::InvalidInput { .. })
    ));

    // Verifier configuration and unsupported moves.
    let (_, nc) = dome_raster();
    for cfg in [
        SurfaceBackplotConfig {
            sample_step_mm: 0.0,
            ..Default::default()
        },
        SurfaceBackplotConfig {
            gouge_tol_mm: -1.0,
            ..Default::default()
        },
        SurfaceBackplotConfig {
            cell_mm: 0.0,
            ..Default::default()
        },
        SurfaceBackplotConfig {
            max_surface_error_mm: 0.0,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            analyze_surface_gcode(nc, &stock(), &ball(), mesh, &cfg),
            Err(CamError::InvalidInput { .. })
        ));
    }
    let nan_cfg = SurfaceBackplotConfig {
        sample_step_mm: f64::NAN,
        ..Default::default()
    };
    assert!(matches!(
        analyze_surface_gcode(nc, &stock(), &ball(), mesh, &nan_cfg),
        Err(CamError::NonFinite { .. })
    ));
    let tiny_cells = SurfaceBackplotConfig {
        cell_mm: 1e-3,
        ..Default::default()
    };
    assert!(matches!(
        analyze_surface_gcode(nc, &stock(), &ball(), mesh, &tiny_cells),
        Err(CamError::ResourceLimit { .. })
    ));
    assert!(matches!(
        analyze_surface_gcode(
            nc,
            &stock(),
            &ball(),
            &SurfaceMesh::default(),
            &Default::default()
        ),
        Err(CamError::InvalidInput { .. })
    ));
    let mut arc = handmade_toolpath(&ball(), &[[-5.0, 0.0, 7.0], [5.0, 0.0, 7.0]]);
    arc.moves.insert(
        4,
        ToolMove::ArcCw {
            x: -5.0,
            y: 0.0,
            z: 7.0,
            i: -5.0,
            j: 0.0,
            feed: 1200.0,
        },
    );
    let arc_nc = export_gcode_rs274(&arc).unwrap();
    assert!(matches!(
        analyze_surface_gcode(&arc_nc, &stock(), &ball(), mesh, &Default::default()),
        Err(CamError::InvalidInput { .. })
    ));
}

#[test]
fn legacy_2p5d_backplot_rejects_surface_ops_and_ball_nose_tools() {
    let (_, nc) = dome_raster();
    let cfg = BackplotConfig::default();
    let flat = ToolSpec::new(1, 6.0, 30.0).unwrap();
    // Surface ops must go through the mesh verifier, never the flat 2.5D heightmap.
    assert!(matches!(
        simulate_and_verify_gcode(
            nc,
            &stock(),
            &flat,
            &[surface_op(dome_mesh(), SurfaceStrategy::ParallelRaster)],
            &cfg
        ),
        Err(CamError::InvalidInput { .. })
    ));
    // A ball-nose tool is not silently verified with the flat-bottom model.
    let stock2 = StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -20.0).unwrap();
    let ops = [Operation::Contour2D {
        profile: Polygon2D::rect(20.0, 20.0, 60.0, 50.0).unwrap(),
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -3.0,
    }];
    let p = CuttingParams {
        safe_z_mm: 5.0,
        stepover_mm: 2.5,
        ..params()
    };
    let tp = generate_toolpath(&stock2, &flat, &p, &ops).unwrap();
    let nc2 = export_gcode_rs274(&tp).unwrap();
    assert!(simulate_and_verify_gcode(&nc2, &stock2, &flat, &ops, &cfg).is_ok());
    assert!(matches!(
        simulate_and_verify_gcode(&nc2, &stock2, &ball(), &ops, &cfg),
        Err(CamError::InvalidInput { .. })
    ));
}

/// Real tessellated B-rep: an OCCT box boss fused onto a plate (plate wider than the
/// stock), with every edge filleted at 2 mm, tessellated by OCCT and surfaced with both
/// strategies. The 2 mm concave base fillet is tighter than the 3 mm ball, so it is
/// rest material; gouge and surface-error checks still apply everywhere.
fn occt_filleted_boss_mesh() -> &'static SurfaceMesh {
    use brep_kernel::occt_native::OcctShape;
    static M: OnceLock<SurfaceMesh> = OnceLock::new();
    M.get_or_init(|| {
        let plate = OcctShape::box_at_mm([-20.0, -20.0, -5.0], [40.0, 40.0, 5.0]).unwrap();
        let boss = OcctShape::box_at_mm([-6.0, -4.0, 0.0], [12.0, 8.0, 6.0]).unwrap();
        let part = plate
            .fuse(&boss, false)
            .unwrap()
            .fillet_all_edges(2.0)
            .unwrap();
        assert!(part.is_valid().unwrap(), "filleted OCCT part must be valid");
        // 0.02 mm chordal deflection keeps the debug-build test fast (~6.5k triangles).
        let tess = part.tessellate(0.02, 0.2, false, 1e-6).unwrap();
        SurfaceMesh::from_occt_tessellation(&tess).unwrap()
    })
}

#[test]
fn occt_filleted_brep_tessellation_raster_and_waterline_verify_clean() {
    let mesh = occt_filleted_boss_mesh();
    let (lo, hi) = mesh.bounds();
    assert!((hi[2] - 6.0).abs() < 1e-6 && (lo[2] + 5.0).abs() < 1e-6);
    let idx = SurfaceIndex::new(mesh).unwrap();
    // Flat boss top and plate are reached exactly; the convex fillet lowers the tip.
    let top = idx.drop_cutter_tip_z(&ball(), 0.0, 0.0).unwrap();
    assert!((top - 6.0).abs() < 1e-6, "boss top tip {top}");
    let plate = idx.drop_cutter_tip_z(&ball(), 13.0, 13.0).unwrap();
    assert!(plate.abs() < 1e-6, "plate tip {plate}");
    let shoulder = idx.drop_cutter_tip_z(&ball(), 6.0, 0.0).unwrap();
    assert!(
        shoulder < 6.0 && shoulder > 0.0,
        "fillet shoulder tip {shoulder}"
    );

    let (tp, nc) = generate(mesh, SurfaceStrategy::ParallelRaster);
    let xyz = check_rs274_round_trip(&tp, &nc);
    assert!(xyz > 100, "raster over the B-rep must be 3-axis ({xyz})");
    assert_clean("occt brep raster", &nc, mesh);

    let (tp_w, nc_w) = generate(mesh, SurfaceStrategy::Waterline);
    check_rs274_round_trip(&tp_w, &nc_w);
    let levels = check_waterline_levels(&tp_w, &idx);
    assert!(levels >= 2, "waterline levels {levels}");
    assert_clean("occt brep waterline", &nc_w, mesh);

    // A planted dip into the boss top fails closed against the B-rep mesh.
    let lines: Vec<&str> = nc.lines().collect();
    let target = (1..lines.len())
        .find(|&i| {
            lines[i].starts_with("G01 ")
                && lines[i - 1].starts_with("G01 ")
                && (word(lines[i], 'Z') - 6.0).abs() < 1e-6
                && word(lines[i], 'X').abs() < 3.0
        })
        .expect("a G01 move on the boss top");
    let mut edited: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    edited[target] = with_z(lines[target], 5.7);
    let bad = edited.join("\n") + "\n";
    let err = simulate_and_verify_surface_gcode(
        &bad,
        &stock(),
        &ball(),
        mesh,
        &SurfaceBackplotConfig::default(),
    )
    .unwrap_err();
    assert!(
        matches!(err, CamError::GougeDetected { .. }),
        "expected GougeDetected, got {err}"
    );
}

/// GAP3-05b: a 3-axis ball nose is a ball plus a vertical shank. A `G01` that runs more
/// than `R` underneath an open mesh keeps the ball centre farther than `R` from every
/// triangle, but the shank above it cuts straight through the surface.
#[test]
fn shank_cutting_under_an_open_mesh_fails_closed() {
    // Plate at z = 5 over [-10, 10]^2, open everywhere else.
    let plate = SurfaceMesh::new(
        vec![
            [-10.0, -10.0, 5.0],
            [10.0, -10.0, 5.0],
            [10.0, 10.0, 5.0],
            [-10.0, 10.0, 5.0],
        ],
        vec![[0, 1, 2], [0, 2, 3]],
    )
    .unwrap();
    let tool = ball();
    let cfg = SurfaceBackplotConfig::default();
    // Contact pass: enter beside the plate at tip z = 5 and ride across its top.
    let ride = [
        [13.0, 0.0, 5.0],
        [10.0, 0.0, 5.0],
        [5.0, 0.0, 5.0],
        [0.0, 0.0, 5.0],
        [-5.0, 0.0, 5.0],
    ];
    let nc = export_gcode_rs274(&handmade_toolpath(&tool, &ride)).unwrap();
    let rep = simulate_and_verify_surface_gcode(&nc, &stock(), &tool, &plate, &cfg)
        .expect("plate contact pass verifies clean");
    assert!(rep.contact_move_count >= 3);

    // Plunge beside the plate to tip z = -2 (ball centre 4 mm below the plate), cut
    // under it, climb back up beside it and finish with the same contact pass.
    let mut pts = vec![[-13.0, 0.0, -2.0], [13.0, 0.0, -2.0]];
    pts.extend_from_slice(&ride);
    // The ball alone never comes within R of the plate on the undercut.
    let idx = SurfaceIndex::new(&plate).unwrap();
    for i in 0..=26 {
        let x = -13.0 + i as f64;
        let d = idx.distance_to_point([x, 0.0, 1.0], 10.0).unwrap();
        assert!(d >= 4.0 - 1e-9, "x={x} d={d}");
    }
    let nc = export_gcode_rs274(&handmade_toolpath(&tool, &pts)).unwrap();
    let rep = analyze_surface_gcode(&nc, &stock(), &tool, &plate, &cfg).unwrap();
    assert_eq!(rep.gouge_count, 1, "{rep:?}");
    let g = rep.first_gouge.unwrap();
    assert!(g[0].abs() <= 10.0 + 3.0 && g[2] < 0.0, "{g:?}");
    assert!(
        (rep.max_gouge_mm - 3.0).abs() < 1e-9,
        "{}",
        rep.max_gouge_mm
    );
    assert!(matches!(
        simulate_and_verify_surface_gcode(&nc, &stock(), &tool, &plate, &cfg),
        Err(CamError::GougeDetected { .. })
    ));
}

#[test]
fn surface_verifier_rejects_bad_flute_length_and_coarse_cells() {
    let (_, nc) = dome_raster();
    let mesh = dome_mesh();
    let mut tool = ball();
    for flute in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        tool.flute_length_mm = flute;
        assert!(matches!(
            analyze_surface_gcode(nc, &stock(), &tool, mesh, &Default::default()),
            Err(CamError::InvalidInput { .. })
        ));
    }
    // A 3 mm radius footprint can sit between the centres of 4.5 mm material cells.
    let coarse = SurfaceBackplotConfig {
        cell_mm: 4.5,
        ..Default::default()
    };
    assert!(matches!(
        analyze_surface_gcode(nc, &stock(), &ball(), mesh, &coarse),
        Err(CamError::InvalidInput { .. })
    ));
}
