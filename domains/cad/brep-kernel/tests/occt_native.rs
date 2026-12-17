use std::f64::consts::PI;
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use brep_kernel::config::{BrepConfig, discover_broadsword_root};
use brep_kernel::occt_native::{
    OcctEdgeCurve, OcctPlane, OcctPointState, OcctProfile2D, OcctProfileLoop2D,
    OcctProfileSegment2D, OcctShape, OcctSurfaceKind, StepWriteSchema, StepWriteUnit,
    occt_clear_diagnostics, occt_last_diagnostics, occt_version,
};
#[cfg(target_os = "linux")]
use brep_kernel::occt_native::{loaded_bin_dir, resolve_occt_bin_dir};
use mesh_kernel::halfedge::Mesh;

fn assert_close(label: &str, measured: f64, expected: f64, abs_tol: f64, rel_tol: f64) {
    let diff = (measured - expected).abs();
    let budget = abs_tol.max(rel_tol * expected.abs());
    assert!(
        diff <= budget,
        "{label}: measured={measured:.12} expected={expected:.12} diff={diff:.6e} > budget={budget:.6e}"
    );
}

fn signed_mesh_volume(mesh: &Mesh) -> f64 {
    let (verts, tris) = mesh.to_triangles();
    let mut sum6 = 0.0_f64;
    for &[i0, i1, i2] in &tris {
        let a = verts[i0];
        let b = verts[i1];
        let c = verts[i2];
        sum6 += a.dot(b.cross(c));
    }
    sum6 / 6.0
}

fn build_flanged_bracket() -> OcctShape {
    let base = OcctShape::box_at_mm([0.0, 0.0, 0.0], [80.0, 60.0, 10.0]).expect("base box");
    let rib = OcctShape::box_at_mm([0.0, 0.0, 10.0], [12.0, 60.0, 40.0]).expect("rib box");
    let fused = base.fuse(&rib, true).expect("fuse base and rib");
    let bore = OcctShape::cylinder_mm([46.0, 30.0, -5.0], [0.0, 0.0, 1.0], 8.0, 20.0)
        .expect("bore cylinder");
    fused.cut(&bore, true).expect("cut bore through bracket")
}

#[test]
fn occt_version_and_step_fixtures_import_units_and_fail_closed() {
    let ver = occt_version().expect("OCCT DLL must be built and loadable");
    assert_eq!(ver.major, 8);
    assert_eq!(ver.minor, 0);
    assert_eq!(ver.maintenance, 2);
    assert_eq!(ver.full, "8.0.2");
    println!("occt_version={}", ver.full);

    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg =
        BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel broadsword.toml");
    let fixture_dir = cfg
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");

    // 1. box-mm.step
    let box_mm_bytes = fs::read(fixture_dir.join("box-mm.step")).expect("read box-mm.step");
    let box_mm = OcctShape::from_step_bytes(&box_mm_bytes, true).expect("import box-mm.step");
    assert_eq!(box_mm.root_count, 1);
    assert!(box_mm.shape.is_valid().unwrap());
    let mp_mm = box_mm.shape.mass_properties().unwrap();
    assert_close("box-mm volume", mp_mm.volume_mm3, 24_000.0, 1e-4, 1e-6);
    assert_close("box-mm area", mp_mm.surface_area_mm2, 5_200.0, 1e-4, 1e-6);
    for &val in &mp_mm.bbox_min {
        assert_close("box-mm bbox_min", val, 0.0, 1e-5, 1e-6);
    }
    assert_close("box-mm bbox_max[0]", mp_mm.bbox_max[0], 20.0, 1e-5, 1e-6);
    assert_close("box-mm bbox_max[1]", mp_mm.bbox_max[1], 30.0, 1e-5, 1e-6);
    assert_close("box-mm bbox_max[2]", mp_mm.bbox_max[2], 40.0, 1e-5, 1e-6);

    // 2. box-m.step (0.02 x 0.03 x 0.04 m -> converted by OCCT to 20 x 30 x 40 mm)
    let box_m_bytes = fs::read(fixture_dir.join("box-m.step")).expect("read box-m.step");
    let box_m = OcctShape::from_step_bytes(&box_m_bytes, true).expect("import box-m.step");
    assert_eq!(box_m.root_count, 1);
    assert!(box_m.shape.is_valid().unwrap());
    let mp_m = box_m.shape.mass_properties().unwrap();
    assert_close(
        "box-m volume (converted to mm3)",
        mp_m.volume_mm3,
        24_000.0,
        1e-4,
        1e-6,
    );
    assert_close(
        "box-m area (converted to mm2)",
        mp_m.surface_area_mm2,
        5_200.0,
        1e-4,
        1e-6,
    );
    assert_close("box-m bbox_max[0]", mp_m.bbox_max[0], 20.0, 1e-5, 1e-6);
    assert_close("box-m bbox_max[1]", mp_m.bbox_max[1], 30.0, 1e-5, 1e-6);
    assert_close("box-m bbox_max[2]", mp_m.bbox_max[2], 40.0, 1e-5, 1e-6);
    println!(
        "box-m file_unit=`{}` -> converted volume={:.6} mm3",
        box_m.file_unit, mp_m.volume_mm3
    );

    // 3. curved-solid.step (quarter cylinder R=10, H=20)
    let curved_bytes =
        fs::read(fixture_dir.join("curved-solid.step")).expect("read curved-solid.step");
    let curved = OcctShape::from_step_bytes(&curved_bytes, true).expect("import curved-solid.step");
    assert!(curved.shape.is_valid().unwrap());
    let mp_curved = curved.shape.mass_properties().unwrap();
    assert_close(
        "curved-solid volume",
        mp_curved.volume_mm3,
        500.0 * PI,
        1e-4,
        1e-6,
    );
    assert_close(
        "curved-solid area",
        mp_curved.surface_area_mm2,
        400.0 + 150.0 * PI,
        1e-4,
        1e-6,
    );

    // 4. open-shell.step must fail closed when requiring a closed solid
    let open_bytes = fs::read(fixture_dir.join("open-shell.step")).expect("read open-shell.step");
    assert!(
        OcctShape::from_step_bytes(&open_bytes, true).is_err(),
        "open-shell.step must fail closed when require_closed_solid=true"
    );
    let open_shape = OcctShape::from_step_bytes(&open_bytes, false)
        .expect("open-shell.step loads as open shell");
    let open_counts = open_shape.shape.counts().unwrap();
    assert_eq!(open_counts.solids, 0);
    assert!(!open_counts.is_closed_solid);

    // 5. malformed.step & empty buffer must fail closed
    let malformed_bytes =
        fs::read(fixture_dir.join("malformed.step")).expect("read malformed.step");
    assert!(
        OcctShape::from_step_bytes(&malformed_bytes, false).is_err(),
        "malformed.step must fail closed"
    );
    assert!(OcctShape::from_step_bytes(b"", false).is_err());
}

#[test]
fn occt_booleans_fillets_chamfer_and_over_radius_safety() {
    // 1. Fuse + Cut analytical verification on flanged bracket
    let base = OcctShape::box_at_mm([0.0, 0.0, 0.0], [80.0, 60.0, 10.0]).unwrap();
    let rib = OcctShape::box_at_mm([0.0, 0.0, 10.0], [12.0, 60.0, 40.0]).unwrap();
    let fused = base.fuse(&rib, true).unwrap();
    assert!(fused.is_valid().unwrap());
    let fused_mp = fused.mass_properties().unwrap();
    let exp_fused_vol = 80.0 * 60.0 * 10.0 + 12.0 * 60.0 * 40.0;
    let exp_fused_area = 2.0 * (80.0 * 60.0 + 80.0 * 10.0 + 60.0 * 10.0)
        + 2.0 * (12.0 * 60.0 + 12.0 * 40.0 + 60.0 * 40.0)
        - 2.0 * (12.0 * 60.0);
    assert_close(
        "fused volume",
        fused_mp.volume_mm3,
        exp_fused_vol,
        1e-4,
        1e-6,
    );
    assert_close(
        "fused area",
        fused_mp.surface_area_mm2,
        exp_fused_area,
        1e-4,
        1e-6,
    );

    let r_hole = 8.0;
    let bore = OcctShape::cylinder_mm([46.0, 30.0, -5.0], [0.0, 0.0, 1.0], r_hole, 20.0).unwrap();
    let bracket = fused.cut(&bore, true).unwrap();
    assert!(bracket.is_valid().unwrap());
    let bracket_mp = bracket.mass_properties().unwrap();
    let exp_bracket_vol = exp_fused_vol - PI * r_hole * r_hole * 10.0;
    let exp_bracket_area = exp_fused_area - 2.0 * PI * r_hole * r_hole + 2.0 * PI * r_hole * 10.0;
    assert_close(
        "bracket volume",
        bracket_mp.volume_mm3,
        exp_bracket_vol,
        1e-4,
        1e-6,
    );
    assert_close(
        "bracket area",
        bracket_mp.surface_area_mm2,
        exp_bracket_area,
        1e-4,
        1e-6,
    );

    // 2. Boolean Common verification
    let b1 = OcctShape::box_mm(20.0, 30.0, 40.0).unwrap();
    let b2 = OcctShape::box_at_mm([5.0, 10.0, 15.0], [25.0, 25.0, 30.0]).unwrap();
    let common = b1.common(&b2, true).unwrap();
    assert!(common.is_valid().unwrap());
    let common_mp = common.mass_properties().unwrap();
    assert_close(
        "common volume",
        common_mp.volume_mm3,
        15.0 * 20.0 * 25.0,
        1e-4,
        1e-6,
    );
    assert_close(
        "common area",
        common_mp.surface_area_mm2,
        2.0 * (15.0 * 20.0 + 15.0 * 25.0 + 20.0 * 25.0),
        1e-4,
        1e-6,
    );

    // 3. Single-edge Fillet by midpoint on 20x30x40 box
    let a = 20.0_f64;
    let b = 30.0_f64;
    let l = 40.0_f64;
    let r = 2.0_f64;
    let filleted = b1
        .fillet_edge_by_midpoint([a, b, 0.5 * l], 1e-4, r)
        .expect("single-edge fillet");
    assert!(filleted.is_valid().unwrap());
    let fil_mp = filleted.mass_properties().unwrap();
    let exp_fil_vol = a * b * l - (1.0 - PI / 4.0) * r * r * l;
    let exp_fil_area =
        2.0 * (a * b + a * l + b * l) + (PI / 2.0 - 2.0) * r * l - 2.0 * (1.0 - PI / 4.0) * r * r;
    assert_close(
        "single-edge fillet volume",
        fil_mp.volume_mm3,
        exp_fil_vol,
        1e-4,
        1e-6,
    );
    assert_close(
        "single-edge fillet area",
        fil_mp.surface_area_mm2,
        exp_fil_area,
        1e-4,
        1e-6,
    );

    // 4. Single-edge Chamfer by midpoint on 20x30x40 box
    let d = 3.0_f64;
    let chamfered = b1
        .chamfer_edge_by_midpoint([a, 0.0, 0.5 * l], 1e-4, d)
        .expect("single-edge chamfer");
    assert!(chamfered.is_valid().unwrap());
    let ch_mp = chamfered.mass_properties().unwrap();
    let exp_ch_vol = a * b * l - 0.5 * d * d * l;
    let exp_ch_area = 2.0 * (a * b + a * l + b * l) - 2.0 * d * l + 2.0_f64.sqrt() * d * l - d * d;
    assert_close("chamfer volume", ch_mp.volume_mm3, exp_ch_vol, 1e-4, 1e-6);
    assert_close(
        "chamfer area",
        ch_mp.surface_area_mm2,
        exp_ch_area,
        1e-4,
        1e-6,
    );

    // 5. All-edges fillet
    let all_fil = b1.fillet_all_edges(1.5).expect("fillet all edges");
    assert!(all_fil.is_valid().unwrap());
    assert!(all_fil.counts().unwrap().faces > 6);
    assert!(all_fil.mass_properties().unwrap().volume_mm3 < a * b * l);

    // 6. Over-radius fillet must return Err and leave input shape completely untouched
    let pre_counts = b1.counts().unwrap();
    let pre_mp = b1.mass_properties().unwrap();
    let bad_fil = b1.fillet_edge_by_midpoint([a, b, 0.5 * l], 1e-4, 25.0);
    assert!(
        bad_fil.is_err(),
        "over-radius fillet r=25 on 20mm box must fail"
    );
    assert!(b1.is_valid().unwrap());
    assert_eq!(b1.counts().unwrap(), pre_counts);
    assert_eq!(b1.mass_properties().unwrap(), pre_mp);
}

#[test]
fn occt_tessellation_into_mesh_kernel_is_watertight_with_consistent_winding() {
    let bracket = build_flanged_bracket();
    let box_shape = OcctShape::box_mm(20.0, 30.0, 40.0).unwrap();
    let filleted = box_shape
        .fillet_edge_by_midpoint([20.0, 30.0, 20.0], 1e-4, 2.0)
        .unwrap();
    let cyl = OcctShape::cylinder_mm([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 12.0, 25.0).unwrap();
    let sphere = OcctShape::sphere_mm([0.0, 0.0, 0.0], 15.0).unwrap();

    let cases: [(&str, &OcctShape, i128, f64); 5] = [
        ("box", &box_shape, 2, 0.05),
        ("filleted_box", &filleted, 2, 0.02),
        ("cylinder", &cyl, 2, 0.02),
        ("sphere", &sphere, 2, 0.05),
        ("flanged_bracket_genus1", &bracket, 0, 0.05),
    ];

    for (name, shape, expected_euler, defl) in cases {
        let brep_mp = shape.mass_properties().unwrap();
        let tess = shape
            .tessellate(defl, 0.3, true, 1e-7)
            .unwrap_or_else(|e| panic!("tessellate {name} failed: {e}"));
        assert!(!tess.vertices.is_empty());
        assert!(!tess.triangles.is_empty());
        assert_eq!(tess.triangles.len(), tess.face_ids.len());
        for v in &tess.vertices {
            assert!(v.x.is_finite() && v.y.is_finite() && v.z.is_finite());
        }
        for n in &tess.normals {
            assert!(n.x.is_finite() && n.y.is_finite() && n.z.is_finite());
            assert!((n.length() - 1.0).abs() < 1e-6, "{name}: non-unit normal");
        }

        let mesh = tess
            .to_halfedge_mesh()
            .unwrap_or_else(|e| panic!("Mesh::from_triangles {name} failed: {e}"));
        assert!(
            mesh.is_watertight(),
            "{name}: halfedge mesh must be watertight (V={}, F={})",
            mesh.vertices.len(),
            mesh.faces.len()
        );
        assert_eq!(
            mesh.euler_characteristic(),
            expected_euler,
            "{name}: unexpected Euler characteristic"
        );

        let mesh_vol = signed_mesh_volume(&mesh);
        assert!(
            mesh_vol > 0.0,
            "{name}: signed mesh volume {mesh_vol} must be positive (consistent outward CCW winding)"
        );
        // Mesh approximation under chordal deflection `defl` approaches B-rep volume closely.
        let rel_vol_err = (mesh_vol - brep_mp.volume_mm3).abs() / brep_mp.volume_mm3;
        assert!(
            rel_vol_err < 0.02,
            "{name}: mesh_vol={mesh_vol:.3} diverges from brep_vol={:.3} (rel={rel_vol_err:.4})",
            brep_mp.volume_mm3
        );
        println!(
            "tess[{name}]: verts={} tris={} faces={} watertight={} euler={} mesh_vol={:.3} brep_vol={:.3}",
            mesh.vertices.len(),
            mesh.faces.len(),
            tess.face_count,
            mesh.is_watertight(),
            mesh.euler_characteristic(),
            mesh_vol,
            brep_mp.volume_mm3
        );
    }
}

#[test]
fn occt_step_roundtrip_and_benchmarks() {
    occt_clear_diagnostics().unwrap();

    let t0 = Instant::now();
    let base = OcctShape::box_at_mm([0.0, 0.0, 0.0], [80.0, 60.0, 10.0]).unwrap();
    let rib = OcctShape::box_at_mm([0.0, 0.0, 10.0], [12.0, 60.0, 40.0]).unwrap();
    let t_fuse0 = Instant::now();
    let fused = base.fuse(&rib, true).unwrap();
    let fuse_ms = t_fuse0.elapsed().as_secs_f64() * 1000.0;

    let bore = OcctShape::cylinder_mm([46.0, 30.0, -5.0], [0.0, 0.0, 1.0], 8.0, 20.0).unwrap();
    let t_cut0 = Instant::now();
    let bracket = fused.cut(&bore, true).unwrap();
    let cut_ms = t_cut0.elapsed().as_secs_f64() * 1000.0;

    let t_fil0 = Instant::now();
    let filleted = bracket
        .fillet_edge_by_midpoint([80.0, 30.0, 10.0], 1e-3, 2.0)
        .unwrap();
    let fillet_ms = t_fil0.elapsed().as_secs_f64() * 1000.0;

    assert!(filleted.is_valid().unwrap());
    let orig_counts = filleted.counts().unwrap();
    let orig_mp = filleted.mass_properties().unwrap();

    // Benchmark tessellation + halfedge conversion
    let t_tess0 = Instant::now();
    let tess = filleted.tessellate(0.05, 0.3, true, 1e-7).unwrap();
    let mesh = tess.to_halfedge_mesh().unwrap();
    let tess_ms = t_tess0.elapsed().as_secs_f64() * 1000.0;
    assert!(mesh.is_watertight());

    // STEP AP214 write -> fresh re-import round-trip (in-memory & scratch file)
    let t_step0 = Instant::now();
    let ap214_bytes = filleted
        .to_step_bytes(StepWriteSchema::Ap214Is, StepWriteUnit::Mm)
        .unwrap();
    let ap214_text = String::from_utf8(ap214_bytes.clone()).expect("STEP AP214 UTF-8");
    assert!(ap214_text.contains("AUTOMOTIVE_DESIGN"));
    let reimported = OcctShape::from_step_bytes(&ap214_bytes, true).unwrap();
    let step_rt_ms = t_step0.elapsed().as_secs_f64() * 1000.0;

    assert!(reimported.shape.is_valid().unwrap());
    let re_counts = reimported.shape.counts().unwrap();
    let re_mp = reimported.shape.mass_properties().unwrap();
    assert_eq!(re_counts.solids, 1);
    assert_eq!(re_counts.faces, orig_counts.faces);
    assert!(re_counts.is_closed_solid);
    assert_close(
        "AP214 roundtrip volume",
        re_mp.volume_mm3,
        orig_mp.volume_mm3,
        1e-4,
        1e-6,
    );
    assert_close(
        "AP214 roundtrip area",
        re_mp.surface_area_mm2,
        orig_mp.surface_area_mm2,
        1e-4,
        1e-6,
    );
    for i in 0..3 {
        assert_close(
            "AP214 roundtrip bbox_min",
            re_mp.bbox_min[i],
            orig_mp.bbox_min[i],
            1e-5,
            1e-6,
        );
        assert_close(
            "AP214 roundtrip bbox_max",
            re_mp.bbox_max[i],
            orig_mp.bbox_max[i],
            1e-5,
            1e-6,
        );
    }

    // STEP AP203 write -> fresh re-import round-trip via file in scratch/
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = BrepConfig::load_from_crate_dir(&crate_dir).unwrap();
    let root = discover_broadsword_root(&crate_dir, cfg.max_root_search_levels).unwrap();
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let step_path =
        root.scratch_dir
            .join(format!("occt_rt_{}_{}.step", std::process::id(), unique));
    fs::create_dir_all(&root.scratch_dir).unwrap();

    filleted
        .to_step_file(&step_path, StepWriteSchema::Ap203, StepWriteUnit::Mm)
        .unwrap();
    let file_bytes = fs::read(&step_path).unwrap();
    let file_text = String::from_utf8_lossy(&file_bytes);
    assert!(file_text.contains("CONFIG_CONTROL_DESIGN"));
    let re_ap203 = OcctShape::from_step_file(&step_path, true).unwrap();
    let _ = fs::remove_file(&step_path);

    let re203_counts = re_ap203.shape.counts().unwrap();
    let re203_mp = re_ap203.shape.mass_properties().unwrap();
    assert_eq!(re203_counts.faces, orig_counts.faces);
    assert_close(
        "AP203 roundtrip volume",
        re203_mp.volume_mm3,
        orig_mp.volume_mm3,
        1e-4,
        1e-6,
    );

    let diag = occt_last_diagnostics().unwrap();
    let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "bench_occt: fuse_ms={fuse_ms:.3} cut_ms={cut_ms:.3} fillet_ms={fillet_ms:.3} tess_ms={tess_ms:.3} (verts={}, tris={}) step_rt_ms={step_rt_ms:.3} (bytes={}) total_ms={total_ms:.3} diag_bytes={}",
        mesh.vertices.len(),
        mesh.faces.len(),
        ap214_bytes.len(),
        diag.len()
    );
}

#[cfg(target_os = "linux")]
struct TempTestDir {
    path: PathBuf,
}

#[cfg(target_os = "linux")]
impl TempTestDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "broadsword_brep_occt_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

#[cfg(target_os = "linux")]
impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(target_os = "linux")]
fn expected_linux_bridge(lib_dir: &Path) -> PathBuf {
    let sdk_root = lib_dir.parent().expect("OCCT lib_dir has SDK root parent");
    foundation::native::resolve_bridge_dir(
        sdk_root,
        "occt",
        Some("FORGE_OCCT_BRIDGE_DIR"),
        option_env!("CARGO_MANIFEST_DIR"),
    )
    .expect("resolve OCCT Linux bridge dir")
    .join("libocct_c_bridge.so")
}

#[cfg(target_os = "linux")]
#[test]
fn linux_maps_the_selected_occt_runtime_and_bridge() {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let ver = occt_version().expect("OCCT bridge must load on Linux");
    assert_eq!((ver.major, ver.minor, ver.maintenance), (8, 0, 2));

    let lib_dir = loaded_bin_dir()
        .expect("loaded OCCT bin_dir")
        .canonicalize()
        .unwrap();
    let bridge = expected_linux_bridge(&lib_dir).canonicalize().unwrap();
    let maps = fs::read("/proc/self/maps").unwrap();
    let paths: BTreeSet<_> = maps
        .split(|&byte| byte == b'\n')
        .filter_map(|line| {
            let start = line.iter().position(|&b| b == b'/')?;
            Some(Path::new(OsStr::from_bytes(&line[start..])))
        })
        .collect();
    assert!(
        paths.contains(bridge.as_path()),
        "missing mapping for {}",
        bridge.display()
    );
    // The relocation test requires this pass signal because --exact can succeed with zero tests.
    println!("Mapped {}", bridge.display());

    let tk_libs: Vec<_> = paths
        .into_iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.as_bytes().starts_with(b"libTK"))
        })
        .collect();
    assert!(
        tk_libs.len() >= 18,
        "expected at least 18 dynamically linked OCCT libraries, found {}: {tk_libs:?}",
        tk_libs.len()
    );
    for tk in &tk_libs {
        assert!(
            tk.starts_with(&lib_dir),
            "OCCT library {} was not loaded from selected SDK lib dir {}",
            tk.display(),
            lib_dir.display()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_default_bridge_follows_relocated_native_root() {
    use std::process::Command;

    const RELOCATED_LIBS: &[&str] = &[
        "libTKernel.so.8.0",
        "libTKMath.so.8.0",
        "libTKG2d.so.8.0",
        "libTKG3d.so.8.0",
        "libTKGeomBase.so.8.0",
        "libTKBRep.so.8.0",
        "libTKGeomAlgo.so.8.0",
        "libTKTopAlgo.so.8.0",
        "libTKPrim.so.8.0",
        "libTKBO.so.8.0",
        "libTKBool.so.8.0",
        "libTKShHealing.so.8.0",
        "libTKFillet.so.8.0",
        "libTKOffset.so.8.0",
        "libTKMesh.so.8.0",
        "libTKXSBase.so.8.0",
        "libTKDE.so.8.0",
        "libTKDESTEP.so.8.0",
        "libTKXCAF.so.8.0",
        "libTKLCAF.so.8.0",
        "libTKVCAF.so.8.0",
        "libTKV3d.so.8.0",
        "libTKService.so.8.0",
        "libTKCAF.so.8.0",
        "libTKCDF.so.8.0",
        "libTKHLR.so.8.0",
        "libfontconfig.so.1",
        "libfreetype.so.6",
        "libexpat.so.1",
        "libz.so.1",
    ];

    let tmp = TempTestDir::new("relocated");
    let native = tmp.path.join("shared/native");
    let sdk = native.join("occt-8.0.2");
    let sdk_lib = sdk.join("lib");
    let sdk_res = sdk.join("share/opencascade/resources");
    let bridges = native.join("bridges/occt");
    fs::create_dir_all(&sdk_lib).unwrap();
    fs::create_dir_all(&sdk_res).unwrap();
    fs::create_dir_all(&bridges).unwrap();

    let source_lib = resolve_occt_bin_dir().unwrap();
    for name in RELOCATED_LIBS {
        let src = source_lib.join(name);
        if src.exists() {
            fs::copy(&src, sdk_lib.join(name)).unwrap();
        }
    }
    let src_bridge = expected_linux_bridge(&source_lib);
    fs::copy(&src_bridge, bridges.join("libocct_c_bridge.so")).unwrap();

    // Each child process gets a fresh OnceLock loader cache and an independent environment.
    for root in [&native, &tmp.path] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "linux_maps_the_selected_occt_runtime_and_bridge",
                "--nocapture",
            ])
            .env_remove("FORGE_OCCT_DIR")
            .env_remove("BROADSWORD_OCCT_DIR")
            .env_remove("FORGE_OCCT_BRIDGE_DIR")
            .env("FORGE_NATIVE_ROOT", root)
            .output()
            .unwrap();
        let expected = bridges.join("libocct_c_bridge.so").canonicalize().unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .contains(&format!("Mapped {}", expected.display())),
            "failed to load OCCT under {}: {output:?}",
            root.display()
        );
    }
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn binary_stl_signed_volume(stl: &[u8]) -> f64 {
    assert!(stl.len() >= 84, "binary STL too short");
    let tri_count = u32::from_le_bytes([stl[80], stl[81], stl[82], stl[83]]) as usize;
    assert_eq!(stl.len(), 84 + tri_count * 50, "binary STL size mismatch");
    let read_f32 = |off: usize| -> f64 {
        f32::from_le_bytes([stl[off], stl[off + 1], stl[off + 2], stl[off + 3]]) as f64
    };
    let mut sum6 = 0.0_f64;
    for t in 0..tri_count {
        let base = 84 + t * 50 + 12; // skip 12-byte normal
        let a = [read_f32(base), read_f32(base + 4), read_f32(base + 8)];
        let b = [
            read_f32(base + 12),
            read_f32(base + 16),
            read_f32(base + 20),
        ];
        let c = [
            read_f32(base + 24),
            read_f32(base + 28),
            read_f32(base + 32),
        ];
        let bc = cross3(b, c);
        sum6 += a[0] * bc[0] + a[1] * bc[1] + a[2] * bc[2];
    }
    sum6 / 6.0
}

#[test]
fn occt_prism_polygon_circle_arcs_and_holes() {
    // 1. Non-convex L-shaped polygon extruded in +Z and -Z
    let l_pts = [
        [0.0, 0.0],
        [40.0, 0.0],
        [40.0, 12.0],
        [12.0, 12.0],
        [12.0, 30.0],
        [0.0, 30.0],
    ];
    let l_area = 40.0 * 12.0 + 12.0 * 18.0; // 696 mm^2
    let l_plus = OcctShape::prism_polygon(&OcctPlane::xy(), &l_pts, 15.0).expect("L prism +Z");
    assert!(l_plus.is_valid().unwrap());
    assert!(l_plus.counts().unwrap().is_closed_solid);
    let mp_plus = l_plus.mass_properties().unwrap();
    assert_close(
        "L prism +Z volume",
        mp_plus.volume_mm3,
        l_area * 15.0,
        1e-4,
        1e-6,
    );
    assert_close("L prism +Z zmin", mp_plus.bbox_min[2], 0.0, 1e-5, 1e-6);
    assert_close("L prism +Z zmax", mp_plus.bbox_max[2], 15.0, 1e-5, 1e-6);

    // Negative direction extrusion must still yield positive volume and valid closed solid
    let l_minus =
        OcctShape::prism_polygon(&OcctPlane::xy_at_z(10.0), &l_pts, -10.0).expect("L prism -Z");
    assert!(l_minus.is_valid().unwrap());
    assert!(l_minus.counts().unwrap().is_closed_solid);
    let mp_minus = l_minus.mass_properties().unwrap();
    assert_close(
        "L prism -Z volume",
        mp_minus.volume_mm3,
        l_area * 10.0,
        1e-4,
        1e-6,
    );
    assert_close("L prism -Z zmin", mp_minus.bbox_min[2], 0.0, 1e-5, 1e-6);
    assert_close("L prism -Z zmax", mp_minus.bbox_max[2], 10.0, 1e-5, 1e-6);

    // 2. Circular profile extruded along Y on XZ plane
    let circ_profile = OcctProfile2D::new(
        OcctPlane::xz(),
        OcctProfileLoop2D::circle([10.0, 5.0], 7.5).unwrap(),
    );
    let cyl_prism =
        OcctShape::prism_profile(&circ_profile, [0.0, 20.0, 0.0]).expect("circle prism");
    assert!(cyl_prism.is_valid().unwrap());
    assert!(cyl_prism.counts().unwrap().is_closed_solid);
    let mp_cyl = cyl_prism.mass_properties().unwrap();
    assert_close(
        "circle prism volume",
        mp_cyl.volume_mm3,
        PI * 7.5 * 7.5 * 20.0,
        1e-4,
        1e-6,
    );

    // 3. Arc-segmented stadium/slot profile (2 lines + 2 semicircles)
    let r = 8.0;
    let half_l = 15.0;
    let slot_loop = OcctProfileLoop2D::from_segments(vec![
        OcctProfileSegment2D::Line {
            start: [-half_l, -r],
            end: [half_l, -r],
        },
        OcctProfileSegment2D::arc_center([half_l, 0.0], r, -PI * 0.5, PI).unwrap(),
        OcctProfileSegment2D::Line {
            start: [half_l, r],
            end: [-half_l, r],
        },
        OcctProfileSegment2D::arc_center([-half_l, 0.0], r, PI * 0.5, PI).unwrap(),
    ])
    .unwrap();
    let slot = OcctShape::prism_profile(
        &OcctProfile2D::new(OcctPlane::xy(), slot_loop),
        [0.0, 0.0, 6.0],
    )
    .expect("slot prism");
    assert!(slot.is_valid().unwrap());
    let slot_area = (2.0 * half_l) * (2.0 * r) + PI * r * r;
    assert_close(
        "slot prism volume",
        slot.mass_properties().unwrap().volume_mm3,
        slot_area * 6.0,
        1e-4,
        1e-6,
    );

    // 4. Rectangular flange with 3 inner circular hole loops extruded in one prism
    let outer = OcctProfileLoop2D::rectangle([0.0, 0.0], [100.0, 60.0]).unwrap();
    let holes = vec![
        OcctProfileLoop2D::circle([50.0, 30.0], 10.0).unwrap(),
        OcctProfileLoop2D::circle([15.0, 30.0], 4.0).unwrap(),
        OcctProfileLoop2D::circle([85.0, 30.0], 4.0).unwrap(),
    ];
    let plate = OcctShape::prism_profile(
        &OcctProfile2D::with_holes(OcctPlane::xy(), outer, holes),
        [0.0, 0.0, 8.0],
    )
    .expect("holed plate prism");
    assert!(plate.is_valid().unwrap());
    assert!(plate.counts().unwrap().is_closed_solid);
    let exp_plate_vol = (100.0 * 60.0 - PI * (10.0 * 10.0 + 2.0 * 4.0 * 4.0)) * 8.0;
    assert_close(
        "holed plate volume",
        plate.mass_properties().unwrap().volume_mm3,
        exp_plate_vol,
        1e-4,
        1e-6,
    );

    // 5. Fail-closed checks: open wire & in-plane extrusion vector must fail
    let open_loop = OcctProfileLoop2D::from_segments(vec![
        OcctProfileSegment2D::Line {
            start: [0.0, 0.0],
            end: [10.0, 0.0],
        },
        OcctProfileSegment2D::Line {
            start: [10.0, 0.0],
            end: [10.0, 10.0],
        },
    ])
    .unwrap();
    assert!(
        OcctShape::prism_profile(
            &OcctProfile2D::new(OcctPlane::xy(), open_loop),
            [0.0, 0.0, 5.0]
        )
        .is_err()
    );
    let rect = OcctProfileLoop2D::rectangle([0.0, 0.0], [10.0, 10.0]).unwrap();
    assert!(
        OcctShape::prism_profile(&OcctProfile2D::new(OcctPlane::xy(), rect), [10.0, 0.0, 0.0])
            .is_err()
    );
}

#[test]
fn occt_revol_full_360_and_partial_angles() {
    // 1. Full 360 deg washer: rectangle r in [10, 25], z in [0, 12] on XZ plane revolved around Z
    let xz_plane = OcctPlane::new([0.0, 0.0, 0.0], [0.0, -1.0, 0.0], [1.0, 0.0, 0.0]).unwrap();
    let washer_rect = OcctProfileLoop2D::rectangle([10.0, 0.0], [25.0, 12.0]).unwrap();
    let washer_profile = OcctProfile2D::new(xz_plane, washer_rect);

    let full_washer =
        OcctShape::revol_profile(&washer_profile, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 2.0 * PI)
            .expect("full 360 revol washer");
    assert!(full_washer.is_valid().unwrap());
    assert!(full_washer.counts().unwrap().is_closed_solid);
    let exp_washer_vol = PI * (25.0 * 25.0 - 10.0 * 10.0) * 12.0;
    assert_close(
        "full 360 washer volume",
        full_washer.mass_properties().unwrap().volume_mm3,
        exp_washer_vol,
        1e-3,
        1e-6,
    );

    // 2. Partial 90 deg revolve of the same profile -> 1/4 volume
    let quarter_washer =
        OcctShape::revol_profile(&washer_profile, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.5 * PI)
            .expect("partial 90 deg revol");
    assert!(quarter_washer.is_valid().unwrap());
    assert!(quarter_washer.counts().unwrap().is_closed_solid);
    assert_close(
        "90 deg revol volume",
        quarter_washer.mass_properties().unwrap().volume_mm3,
        0.25 * exp_washer_vol,
        1e-3,
        1e-6,
    );

    // 3. Full 360 deg circular profile -> torus with Pappus volume 2 * PI^2 * R * r^2
    let major_r = 20.0;
    let minor_r = 5.0;
    let torus_profile = OcctProfile2D::new(
        xz_plane,
        OcctProfileLoop2D::circle([major_r, 0.0], minor_r).unwrap(),
    );
    let torus =
        OcctShape::revol_profile(&torus_profile, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 2.0 * PI)
            .expect("full 360 torus revol");
    assert!(torus.is_valid().unwrap());
    assert!(torus.counts().unwrap().is_closed_solid);
    let exp_torus_vol = 2.0 * PI * PI * major_r * minor_r * minor_r;
    assert_close(
        "torus revol volume",
        torus.mass_properties().unwrap().volume_mm3,
        exp_torus_vol,
        1e-3,
        1e-6,
    );

    // 4. Invalid angles fail closed
    assert!(
        OcctShape::revol_profile(&washer_profile, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0).is_err()
    );
    assert!(
        OcctShape::revol_profile(&washer_profile, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 3.0 * PI)
            .is_err()
    );
}

#[test]
fn occt_flanged_bracket_boss_bore_fillet_queries_and_stl_step_roundtrip() {
    // Build a realistic multi-feature flanged bracket:
    // - Base flange 100 x 60 x 10 mm (prism)
    // - Circular boss R=22, H=18 on top face at (50, 30, 10) (prism + fuse)
    // - Central through-bore R=10 at (50, 30) (cut)
    // - Four mounting holes R=4 at corners (15, 15), (85, 15), (15, 45), (85, 45) (cut)
    // - Circular boss-to-flange fillet R=3 selected deterministically via inspect_edges + fillet_edges_by_indices
    let flange = OcctShape::prism_profile(
        &OcctProfile2D::new(
            OcctPlane::xy(),
            OcctProfileLoop2D::rectangle([0.0, 0.0], [100.0, 60.0]).unwrap(),
        ),
        [0.0, 0.0, 10.0],
    )
    .expect("base flange prism");
    let boss = OcctShape::prism_profile(
        &OcctProfile2D::new(
            OcctPlane::xy_at_z(10.0),
            OcctProfileLoop2D::circle([50.0, 30.0], 22.0).unwrap(),
        ),
        [0.0, 0.0, 18.0],
    )
    .expect("boss prism");
    let mut part = flange.fuse(&boss, true).expect("fuse flange and boss");

    let bore = OcctShape::cylinder_mm([50.0, 30.0, -2.0], [0.0, 0.0, 1.0], 10.0, 34.0).unwrap();
    part = part.cut(&bore, true).expect("cut central bore");

    for [hx, hy] in [[15.0, 15.0], [85.0, 15.0], [15.0, 45.0], [85.0, 45.0]] {
        let hole = OcctShape::cylinder_mm([hx, hy, -2.0], [0.0, 0.0, 1.0], 4.0, 16.0).unwrap();
        part = part.cut(&hole, true).expect("cut mounting hole");
    }

    // Find the circular boss-to-flange intersection edge (center=(50,30,10), radius=22) deterministically
    let pre_edges = part.inspect_edges(0.05).expect("inspect pre-fillet edges");
    let boss_base_edges: Vec<u32> = pre_edges
        .iter()
        .filter_map(|e| match e.curve {
            OcctEdgeCurve::Circle {
                center,
                radius,
                is_full,
                ..
            } if is_full
                && (center[0] - 50.0).abs() < 1e-4
                && (center[1] - 30.0).abs() < 1e-4
                && (center[2] - 10.0).abs() < 1e-4
                && (radius - 22.0).abs() < 1e-4 =>
            {
                Some(e.edge_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        boss_base_edges.len(),
        1,
        "expected exactly one circular boss-to-flange base edge"
    );

    let filleted = part
        .fillet_edges_by_indices(&boss_base_edges, 3.0)
        .expect("fillet circular boss-to-flange edge by index");
    assert!(filleted.is_valid().unwrap());
    assert!(filleted.counts().unwrap().is_closed_solid);
    let fil_mp = filleted.mass_properties().unwrap();
    let pre_mp = part.mass_properties().unwrap();
    // Concave boss-to-flange fillet ADDS material volume!
    assert!(
        fil_mp.volume_mm3 > pre_mp.volume_mm3,
        "concave boss-to-flange fillet must add volume ({} > {})",
        fil_mp.volume_mm3,
        pre_mp.volume_mm3
    );

    // Verify inspect_faces: internal holes, outer boss, planar top/bottom, toroidal fillet
    let faces = filleted.inspect_faces().expect("inspect_faces");
    assert_eq!(faces.len() as u32, filleted.counts().unwrap().faces);

    let internal_holes: Vec<_> = faces
        .iter()
        .filter(|f| {
            matches!(
                f.surface,
                OcctSurfaceKind::Cylinder {
                    is_internal: true,
                    ..
                }
            ) && f.is_full_cylinder_revolution()
        })
        .collect();
    assert_eq!(
        internal_holes.len(),
        5,
        "expected 5 full internal cylindrical holes (1 bore + 4 mounting holes), found {}",
        internal_holes.len()
    );
    let bore_faces = internal_holes
        .iter()
        .filter(|f| matches!(f.surface, OcctSurfaceKind::Cylinder { radius, .. } if (radius - 10.0).abs() < 1e-6))
        .count();
    let mount_faces = internal_holes
        .iter()
        .filter(|f| matches!(f.surface, OcctSurfaceKind::Cylinder { radius, .. } if (radius - 4.0).abs() < 1e-6))
        .count();
    assert_eq!(bore_faces, 1);
    assert_eq!(mount_faces, 4);

    let outer_boss_faces = faces
        .iter()
        .filter(|f| {
            matches!(
                f.surface,
                OcctSurfaceKind::Cylinder {
                    radius,
                    is_internal: false,
                    ..
                } if (radius - 22.0).abs() < 1e-6
            )
        })
        .count();
    assert_eq!(outer_boss_faces, 1);

    let has_torus_fillet = faces.iter().any(|f| {
        matches!(
            f.surface,
            OcctSurfaceKind::Torus {
                minor_radius,
                is_internal: true,
                ..
            } if (minor_radius - 3.0).abs() < 1e-5
        )
    });
    assert!(
        has_torus_fillet,
        "expected internal toroidal fillet face R=3"
    );

    let has_top_boss_plane = faces.iter().any(|f| {
        matches!(
            f.surface,
            OcctSurfaceKind::Plane { origin, normal }
                if (normal[2] - 1.0).abs() < 1e-6 && (origin[2] - 28.0).abs() < 1e-5
        )
    });
    let has_bottom_plane = faces.iter().any(|f| {
        matches!(
            f.surface,
            OcctSurfaceKind::Plane { origin, normal }
                if (normal[2] + 1.0).abs() < 1e-6 && origin[2].abs() < 1e-5
        )
    });
    assert!(has_top_boss_plane && has_bottom_plane);

    // Verify inspect_edges analytic circle parameterization accuracy (<1e-12 mm)
    let edges = filleted.inspect_edges(0.05).expect("inspect_edges");
    let circle_edges: Vec<_> = edges
        .iter()
        .filter(|e| matches!(e.curve, OcctEdgeCurve::Circle { .. }))
        .collect();
    assert!(
        circle_edges.len() >= 12,
        "expected >= 12 analytic circle edges on bracket, found {}",
        circle_edges.len()
    );
    for e in &edges {
        for &fid in &e.adjacent_face_ids {
            assert!((fid as usize) < faces.len());
        }
        if let OcctEdgeCurve::Circle {
            center,
            normal,
            x_axis,
            radius,
            start_angle,
            end_angle,
            ..
        } = e.curve
        {
            assert!(end_angle > start_angle);
            let y_axis = cross3(normal, x_axis);
            let t_mid = 0.5 * (start_angle + end_angle);
            let eval_mid = [
                center[0] + radius * (t_mid.cos() * x_axis[0] + t_mid.sin() * y_axis[0]),
                center[1] + radius * (t_mid.cos() * x_axis[1] + t_mid.sin() * y_axis[1]),
                center[2] + radius * (t_mid.cos() * x_axis[2] + t_mid.sin() * y_axis[2]),
            ];
            let err = ((eval_mid[0] - e.midpoint[0]).powi(2)
                + (eval_mid[1] - e.midpoint[1]).powi(2)
                + (eval_mid[2] - e.midpoint[2]).powi(2))
            .sqrt();
            assert!(
                err < 1e-10,
                "analytic circle midpoint mismatch: err={err:.3e}"
            );
        }
    }

    // Verify exact point classification (CAM gouge checking foundation)
    let states = filleted
        .classify_points(
            &[
                [5.0, 5.0, 5.0],    // inside flange
                [50.0, 45.0, 20.0], // inside boss ring (r=15 between 10 and 22)
                [50.0, 30.0, 14.0], // outside: inside central bore!
                [15.0, 15.0, 5.0],  // outside: inside mounting hole!
                [50.0, 30.0, 40.0], // outside: above part
                [5.0, 5.0, 0.0],    // on bottom boundary
            ],
            1e-6,
        )
        .expect("classify_points");
    assert_eq!(
        states,
        vec![
            OcctPointState::Inside,
            OcctPointState::Inside,
            OcctPointState::Outside,
            OcctPointState::Outside,
            OcctPointState::Outside,
            OcctPointState::OnBoundary,
        ]
    );
    assert_eq!(
        filleted.classify_point([50.0, 30.0, 14.0], 1e-6).unwrap(),
        OcctPointState::Outside
    );

    // Verify translate & rotate preserve volume and move bbox accurately
    let moved = filleted.translate([10.0, -5.0, 2.0]).expect("translate");
    let moved_mp = moved.mass_properties().unwrap();
    assert_close(
        "translated volume",
        moved_mp.volume_mm3,
        fil_mp.volume_mm3,
        1e-4,
        1e-6,
    );
    assert_close(
        "translated bbox_min[0]",
        moved_mp.bbox_min[0],
        10.0,
        1e-5,
        1e-6,
    );
    assert_close(
        "translated bbox_min[1]",
        moved_mp.bbox_min[1],
        -5.0,
        1e-5,
        1e-6,
    );
    assert_close(
        "translated bbox_min[2]",
        moved_mp.bbox_min[2],
        2.0,
        1e-5,
        1e-6,
    );

    let rotated = filleted
        .rotate([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.5 * PI)
        .expect("rotate");
    let rot_mp = rotated.mass_properties().unwrap();
    assert_close(
        "rotated volume",
        rot_mp.volume_mm3,
        fil_mp.volume_mm3,
        1e-4,
        1e-6,
    );
    assert_close("rotated bbox_min[0]", rot_mp.bbox_min[0], -60.0, 1e-5, 1e-6);
    assert_close("rotated bbox_max[1]", rot_mp.bbox_max[1], 100.0, 1e-5, 1e-6);

    // Verify tessellation signed volume, binary STL volume, and STEP AP214 round-trip all agree!
    let tess = filleted
        .tessellate(0.02, 0.15, true, 1e-7)
        .expect("tessellate");
    let tess_vol = tess.signed_volume_mm3();
    let stl_bytes = tess.to_binary_stl();
    let stl_vol = binary_stl_signed_volume(&stl_bytes);
    assert_close(
        "tess vs B-rep volume",
        tess_vol,
        fil_mp.volume_mm3,
        1.0,
        5e-3,
    );
    assert_close("STL vs tess volume", stl_vol, tess_vol, 1e-2, 1e-4);

    let step_bytes = filleted
        .to_step_bytes(StepWriteSchema::Ap214Is, StepWriteUnit::Mm)
        .expect("export STEP AP214");
    let reimported = OcctShape::from_step_bytes(&step_bytes, true).expect("reimport STEP AP214");
    assert_close(
        "STEP roundtrip volume",
        reimported.shape.mass_properties().unwrap().volume_mm3,
        fil_mp.volume_mm3,
        1e-3,
        1e-6,
    );
}

#[test]
fn occt_multi_edge_fillet_and_chamfer_by_midpoints_and_indices() {
    let box_shape = OcctShape::box_mm(30.0, 40.0, 20.0).unwrap();
    let edges = box_shape.inspect_edges(0.05).unwrap();
    assert_eq!(edges.len(), 12);

    // Multi-edge fillet by midpoints (two vertical corners at x=30)
    let fil_mid = box_shape
        .fillet_edges_by_midpoints(&[[30.0, 0.0, 10.0], [30.0, 40.0, 10.0]], 1e-4, 2.5)
        .expect("fillet 2 edges by midpoints");
    assert!(fil_mid.is_valid().unwrap());
    let exp_fil_vol = 30.0 * 40.0 * 20.0 - 2.0 * (1.0 - PI / 4.0) * 2.5 * 2.5 * 20.0;
    assert_close(
        "multi-edge midpoint fillet volume",
        fil_mid.mass_properties().unwrap().volume_mm3,
        exp_fil_vol,
        1e-4,
        1e-6,
    );

    // Multi-edge chamfer by midpoints (two vertical corners at x=0)
    let ch_mid = box_shape
        .chamfer_edges_by_midpoints(&[[0.0, 0.0, 10.0], [0.0, 40.0, 10.0]], 1e-4, 2.0)
        .expect("chamfer 2 edges by midpoints");
    assert!(ch_mid.is_valid().unwrap());
    let exp_ch_vol = 30.0 * 40.0 * 20.0 - 2.0 * 0.5 * 2.0 * 2.0 * 20.0;
    assert_close(
        "multi-edge midpoint chamfer volume",
        ch_mid.mass_properties().unwrap().volume_mm3,
        exp_ch_vol,
        1e-4,
        1e-6,
    );

    // Multi-edge chamfer by indices (same two vertical corners at x=0)
    let x0_vert_ids: Vec<u32> = edges
        .iter()
        .filter(|e| e.midpoint[0].abs() < 1e-5 && (e.midpoint[2] - 10.0).abs() < 1e-5)
        .map(|e| e.edge_id)
        .collect();
    assert_eq!(x0_vert_ids.len(), 2);
    let ch_idx = box_shape
        .chamfer_edges_by_indices(&x0_vert_ids, 2.0)
        .expect("chamfer 2 edges by indices");
    assert!(ch_idx.is_valid().unwrap());
    assert_close(
        "multi-edge index chamfer volume",
        ch_idx.mass_properties().unwrap().volume_mm3,
        exp_ch_vol,
        1e-4,
        1e-6,
    );
}
