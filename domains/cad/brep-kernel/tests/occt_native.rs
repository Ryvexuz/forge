use std::f64::consts::PI;
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use brep_kernel::config::{BrepConfig, discover_broadsword_root};
use brep_kernel::occt_native::{
    OcctShape, StepWriteSchema, StepWriteUnit, occt_clear_diagnostics, occt_last_diagnostics,
    occt_version,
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
