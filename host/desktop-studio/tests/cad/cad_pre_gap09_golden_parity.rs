//! Deterministic golden-parity tests asserting that EVERY pre-GAP-09 CAD Studio preset
//! and entry point produces byte-for-byte / SHA-256 identical outputs to baseline commit
//! `5f01d7dd^` (`426e00abc0450e8108b88831dc4286801cd28f12`), BOTH WITH and WITHOUT OCCT.

use adaptive_geom::{ParametricSolidKind, SourceMesh};
use asset_db::sha256_hex;
use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::{CadPreset, parse_binary_stl_metrics};
use desktop_studio::capability_pipeline::{
    execute_real_cad_cam_bundle, execute_real_cad_gcode, execute_real_cad_solid,
};
use desktop_studio::studio_shell::CadStudioState;
use live_link::{LiveDocument, MaterialSpec};

struct GoldenCase {
    label: &'static str,
    solid_kind_idx: usize,
    expected_name: &'static str,
    dims_m: [f32; 3],
    fillet_r_m: f32,
    // VisBuffer / SourceMesh
    vis_verts: usize,
    vis_tris: usize,
    vis_dag_clusters: usize,
    vis_mode_status: &'static str,
    // Binary STL
    stl_len: usize,
    stl_sha256: &'static str,
    stl_tris: usize,
    // Interactive STEP (export_step_and_publish -> live_link::export_parametric_step_ap214)
    int_step_len: usize,
    int_step_sha256: &'static str,
    // Interactive G-code (export_gcode_and_publish -> live_link::export_parametric_gcode)
    int_gcode_len: usize,
    int_gcode_sha256: &'static str,
    int_gcode_lines: usize,
    // Real CAM G-code (execute_real_cad_gcode)
    real_gcode_len: usize,
    real_gcode_sha256: &'static str,
    real_gcode_lines: usize,
    real_cut_moves: usize,
    real_rapid_moves: usize,
    // Real B-rep STEP (execute_real_cad_solid + execute_real_cad_cam_bundle): None => Err("unsupported fillet radius")
    real_solid: Option<GoldenRealSolid>,
}

struct GoldenRealSolid {
    step_len: usize,
    step_sha256: &'static str,
    face_count: usize,
    edge_count: usize,
    vertex_count: usize,
    cad_last_tri_count: usize,
    volume_m3: f64,
}

const DEFAULT_DIMS: [f32; 3] = [0.24, 0.14, 0.08];

const GOLDEN_CASES: &[GoldenCase] = &[
    GoldenCase {
        label: "preset_0_filleted_bracket_default",
        solid_kind_idx: 0,
        expected_name: "filleted_bracket",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.012,
        vis_verts: 294,
        vis_tris: 584,
        vis_dag_clusters: 11,
        vis_mode_status: "cad filleted_bracket -> GPU (584 tris)",
        stl_len: 29_284,
        stl_sha256: "ccbbc1ad15f065264db799a577c13592e1138301c58cf4636826da8ddca44ebc",
        stl_tris: 584,
        int_step_len: 8_499,
        int_step_sha256: "93d327059b842b766cda259bb8147b38f3a93e8eed1639b25ab5d3038b75c3d8",
        int_gcode_len: 1_682,
        int_gcode_sha256: "72c302979b99545a17515ea88fb8a3e3f2855e4cfd5eb2d2490ec3b2682c4dd8",
        int_gcode_lines: 81,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: Some(GoldenRealSolid {
            step_len: 8_371,
            step_sha256: "8f42a1d8e1d4e5c015bbd3ba17346f6baefd1ed41cdaa750d9b3354628ac3e65",
            face_count: 7,
            edge_count: 15,
            vertex_count: 10,
            cad_last_tri_count: 14,
            volume_m3: 0.002_683_673_518,
        }),
    },
    GoldenCase {
        label: "preset_1_flanged_plate",
        solid_kind_idx: 1,
        expected_name: "flanged_plate",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.012,
        vis_verts: 254,
        vis_tris: 504,
        vis_dag_clusters: 7,
        vis_mode_status: "cad flanged_plate -> GPU (504 tris)",
        stl_len: 25_284,
        stl_sha256: "ed7d95a5e64341b4219b8afda698cd8d81eb98a7240720253635d84f112b39ba",
        stl_tris: 504,
        int_step_len: 8_484,
        int_step_sha256: "305f6c42a1383f926d3c6f9e36bf507877a8d3c845640aa34a15c92b76cece79",
        int_gcode_len: 1_679,
        int_gcode_sha256: "5838707fc906a9fe0d8477bd4c7b8912b4dacb08536b27cfb1caf7c927b5f40a",
        int_gcode_lines: 81,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: Some(GoldenRealSolid {
            step_len: 8_371,
            step_sha256: "8f42a1d8e1d4e5c015bbd3ba17346f6baefd1ed41cdaa750d9b3354628ac3e65",
            face_count: 7,
            edge_count: 15,
            vertex_count: 10,
            cad_last_tri_count: 14,
            volume_m3: 0.002_683_673_518,
        }),
    },
    GoldenCase {
        label: "preset_2_chamfered_block",
        solid_kind_idx: 2,
        expected_name: "chamfered_block",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.012,
        vis_verts: 1_016,
        vis_tris: 2_028,
        vis_dag_clusters: 31,
        vis_mode_status: "cad chamfered_block -> GPU (2028 tris)",
        stl_len: 101_484,
        stl_sha256: "1195a54356a9e170c4781bfd207e1860db1393593797c6d369fedd72f9ce7ccb",
        stl_tris: 2_028,
        int_step_len: 8_494,
        int_step_sha256: "91847fba6b060cccf3ec8717d7024eb8a263f1f9046ce35f2930a53f97455f98",
        int_gcode_len: 1_681,
        int_gcode_sha256: "4f0e8fe80d88a1fe189cec6c9811a86b5d3c3d0cec2f68e085e7364611093600",
        int_gcode_lines: 81,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: Some(GoldenRealSolid {
            step_len: 8_371,
            step_sha256: "8f42a1d8e1d4e5c015bbd3ba17346f6baefd1ed41cdaa750d9b3354628ac3e65",
            face_count: 7,
            edge_count: 15,
            vertex_count: 10,
            cad_last_tri_count: 14,
            volume_m3: 0.002_683_673_518,
        }),
    },
    GoldenCase {
        label: "edge_fillet_0mm",
        solid_kind_idx: 0,
        expected_name: "filleted_bracket",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.0,
        vis_verts: 12,
        vis_tris: 20,
        vis_dag_clusters: 1,
        vis_mode_status: "cad filleted_bracket -> GPU (20 tris)",
        stl_len: 1_084,
        stl_sha256: "02b8f2d58c07e70bda21dc2dad68cae218a39c1eaab6905e17d72926f958e9a3",
        stl_tris: 20,
        int_step_len: 8_499,
        int_step_sha256: "adc5d4c5a560b9c7412ac83a11d7c80ea19d0ef2337a65debed6d26d245e7a8f",
        int_gcode_len: 1_110,
        int_gcode_sha256: "dfb1e3f01b8bd1aa8cfee25441ab158f42a7f389b989e05785e869a227e0c821",
        int_gcode_lines: 65,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: Some(GoldenRealSolid {
            step_len: 6_869,
            step_sha256: "91b3e7064471fca6843475aaa01d6259750666034891bcbb074400192d395951",
            face_count: 6,
            edge_count: 12,
            vertex_count: 8,
            cad_last_tri_count: 12,
            volume_m3: 0.002_687_999_891,
        }),
    },
    GoldenCase {
        label: "edge_fillet_0p005mm",
        solid_kind_idx: 0,
        expected_name: "filleted_bracket",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.000_005,
        vis_verts: 294,
        vis_tris: 584,
        vis_dag_clusters: 8,
        vis_mode_status: "cad filleted_bracket -> GPU (584 tris)",
        stl_len: 29_284,
        stl_sha256: "9e0b0033d766f68f2e6c1da7aa36cab758f50ba0fe20e9fabd8fc8cd415791c7",
        stl_tris: 584,
        int_step_len: 8_499,
        int_step_sha256: "4344499fce56c43fcaa6d53c930563a39c8429ef385b668f20e5ca3b907faa70",
        int_gcode_len: 1_110,
        int_gcode_sha256: "dfb1e3f01b8bd1aa8cfee25441ab158f42a7f389b989e05785e869a227e0c821",
        int_gcode_lines: 65,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: None,
    },
    GoldenCase {
        label: "edge_fillet_0p01mm",
        solid_kind_idx: 0,
        expected_name: "filleted_bracket",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.000_010,
        vis_verts: 294,
        vis_tris: 584,
        vis_dag_clusters: 8,
        vis_mode_status: "cad filleted_bracket -> GPU (584 tris)",
        stl_len: 29_284,
        stl_sha256: "a5219a2c965e6bdd2a48f5bf364d529227f25256cfebc1bd423f11eb0077cf74",
        stl_tris: 584,
        int_step_len: 8_499,
        int_step_sha256: "4bf6199cc875348936a099d13d8d746b0cea8b2875ed52d654254e8ca9209861",
        int_gcode_len: 1_110,
        int_gcode_sha256: "dfb1e3f01b8bd1aa8cfee25441ab158f42a7f389b989e05785e869a227e0c821",
        int_gcode_lines: 65,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: None,
    },
    GoldenCase {
        label: "edge_small_dims_10x10x5mm_fillet_0",
        solid_kind_idx: 0,
        expected_name: "filleted_bracket",
        dims_m: [0.010, 0.010, 0.005],
        fillet_r_m: 0.0,
        vis_verts: 12,
        vis_tris: 20,
        vis_dag_clusters: 1,
        vis_mode_status: "cad filleted_bracket -> GPU (20 tris)",
        stl_len: 1_084,
        stl_sha256: "4ec03977b8d48ccccb114d254bc3f88268a8e5a04188aa92438f6a7e7e90f2a6",
        stl_tris: 20,
        int_step_len: 8_499,
        int_step_sha256: "23554184a47e23749ffeed2b54e1634cf95d035d67f0fb2eb2a33b19e394d64b",
        int_gcode_len: 1_034,
        int_gcode_sha256: "bf65f2ef8583a006851e6609e3fc0c5d5910a8b2419fee885bb431744204f4b3",
        int_gcode_lines: 65,
        real_gcode_len: 812,
        real_gcode_sha256: "c06c267a8ad0d466f4ccac7185516a27ff293d8461cc42c8aebd9a3f26bc13c5",
        real_gcode_lines: 29,
        real_cut_moves: 14,
        real_rapid_moves: 5,
        real_solid: Some(GoldenRealSolid {
            step_len: 6_848,
            step_sha256: "d9c4fe2e953e76ce19ba678fbbc78e9b39601bd885dbba0eaa72d2c956055a8a",
            face_count: 6,
            edge_count: 12,
            vertex_count: 8,
            cad_last_tri_count: 12,
            volume_m3: 0.000_000_500_000,
        }),
    },
    GoldenCase {
        label: "edge_idx_3_wraps_to_0",
        solid_kind_idx: 3,
        expected_name: "filleted_bracket",
        dims_m: DEFAULT_DIMS,
        fillet_r_m: 0.012,
        vis_verts: 294,
        vis_tris: 584,
        vis_dag_clusters: 11,
        vis_mode_status: "cad filleted_bracket -> GPU (584 tris)",
        stl_len: 29_284,
        stl_sha256: "ccbbc1ad15f065264db799a577c13592e1138301c58cf4636826da8ddca44ebc",
        stl_tris: 584,
        int_step_len: 8_499,
        int_step_sha256: "93d327059b842b766cda259bb8147b38f3a93e8eed1639b25ab5d3038b75c3d8",
        int_gcode_len: 1_682,
        int_gcode_sha256: "72c302979b99545a17515ea88fb8a3e3f2855e4cfd5eb2d2490ec3b2682c4dd8",
        int_gcode_lines: 81,
        real_gcode_len: 8_998,
        real_gcode_sha256: "69d47a9c2dac6356ff738df8b28404090f9c1e25d9d03d9a75810a88f9b3eb40",
        real_gcode_lines: 209,
        real_cut_moves: 158,
        real_rapid_moves: 41,
        real_solid: Some(GoldenRealSolid {
            step_len: 8_371,
            step_sha256: "8f42a1d8e1d4e5c015bbd3ba17346f6baefd1ed41cdaa750d9b3354628ac3e65",
            face_count: 7,
            edge_count: 15,
            vertex_count: 10,
            cad_last_tri_count: 14,
            volume_m3: 0.002_683_673_518,
        }),
    },
];

#[test]
fn pre_gap09_cycle_and_index_wrapping_match_baseline() {
    let mut cad = CadStudioState::default();
    assert_eq!(cad.solid_kind_idx, 0);
    assert_eq!(cad.solid_name(), "filleted_bracket");

    let expected_cycle = [
        (1usize, "flanged_plate"),
        (2, "chamfered_block"),
        (0, "filleted_bracket"),
        (1, "flanged_plate"),
    ];
    for (exp_idx, exp_name) in expected_cycle {
        cad.cycle_solid();
        assert_eq!(cad.solid_kind_idx, exp_idx);
        assert_eq!(cad.solid_name(), exp_name);
    }

    let expected_wrap = [
        "filleted_bracket",
        "flanged_plate",
        "chamfered_block",
        "filleted_bracket",
        "flanged_plate",
        "chamfered_block",
    ];
    for (idx, exp_name) in expected_wrap.into_iter().enumerate() {
        let probe = CadStudioState {
            solid_kind_idx: idx,
            ..CadStudioState::default()
        };
        assert_eq!(probe.solid_name(), exp_name);
        assert_eq!(CadPreset::from_index(idx).name(), exp_name);
    }
}

#[test]
fn pre_gap09_all_presets_and_edge_cases_match_5f01d7dd_parent_goldens() {
    for case in GOLDEN_CASES {
        let label = case.label;
        let base_cad = CadStudioState {
            solid_kind_idx: case.solid_kind_idx,
            dims_m: case.dims_m,
            fillet_r_m: case.fillet_r_m,
            ..CadStudioState::default()
        };
        assert_eq!(base_cad.solid_name(), case.expected_name, "{label}");

        // 1. load_parametric_cad_to_visbuffer
        let kind = match case.solid_kind_idx % 3 {
            0 => ParametricSolidKind::FilletedBracket,
            1 => ParametricSolidKind::FlangedPlate,
            _ => ParametricSolidKind::ChamferedBlock,
        };
        let mesh = SourceMesh::parametric_solid(kind, case.dims_m, case.fillet_r_m, 6)
            .unwrap_or_else(|e| panic!("{label}: SourceMesh::parametric_solid failed: {e}"));
        assert_eq!(mesh.positions.len(), case.vis_verts, "{label}: vis_verts");
        assert_eq!(mesh.indices.len(), case.vis_tris, "{label}: vis_tris");

        let mut app = DesktopStudioApp::new();
        app.workspace.interactive.cad = base_cad.clone();
        app.load_parametric_cad_to_visbuffer()
            .unwrap_or_else(|e| panic!("{label}: load_parametric_cad_to_visbuffer failed: {e}"));
        assert_eq!(
            app.workspace.interactive.cad.last_tri_count, case.vis_tris,
            "{label}"
        );
        assert_eq!(app.mode_status, case.vis_mode_status, "{label}");
        let dag = app.imported_dag.as_ref().expect("imported_dag");
        assert_eq!(
            dag.clusters.len(),
            case.vis_dag_clusters,
            "{label}: dag clusters"
        );

        // 2. export_cad_stl_to_scratch
        let (stl_path, stl_len) = app
            .export_cad_stl_to_scratch()
            .unwrap_or_else(|e| panic!("{label}: export_cad_stl_to_scratch failed: {e}"));
        assert_eq!(stl_len, case.stl_len, "{label}: stl_len");
        let stl_bytes = std::fs::read(&stl_path).expect("read exported STL");
        let _ = std::fs::remove_file(&stl_path);
        assert_eq!(
            sha256_hex(&stl_bytes),
            case.stl_sha256,
            "{label}: stl sha256"
        );
        let (stl_tris, _, stl_min, stl_max) =
            parse_binary_stl_metrics(&stl_bytes).expect("parse STL");
        assert_eq!(stl_tris, case.stl_tris, "{label}: stl_tris");
        for axis in 0..3 {
            let ext = stl_max[axis] - stl_min[axis];
            assert!(
                (ext - f64::from(case.dims_m[axis])).abs() < 1e-4,
                "{label}: stl extent[{axis}]={ext} != {}",
                case.dims_m[axis]
            );
        }

        // 3. export_step_and_publish (interactive STEP AP214)
        let mut int_doc = LiveDocument::new();
        let mut int_cad = base_cad.clone();
        let (step_uri, int_step) = int_cad
            .export_step_and_publish(&mut int_doc)
            .unwrap_or_else(|e| panic!("{label}: export_step_and_publish failed: {e}"));
        assert_eq!(
            step_uri,
            format!("cad://exports/{}.step", case.expected_name),
            "{label}"
        );
        assert_eq!(int_step.len(), case.int_step_len, "{label}: int_step_len");
        assert_eq!(
            sha256_hex(int_step.as_bytes()),
            case.int_step_sha256,
            "{label}: int_step sha256"
        );
        assert!(
            int_step.contains(&format!("MANIFOLD_SOLID_BREP('{}'", case.expected_name)),
            "{label}: missing MANIFOLD_SOLID_BREP part name"
        );
        assert_eq!(int_cad.last_step_face_count, 6, "{label}");
        assert_eq!(int_cad.last_vert_count, 8, "{label}");
        assert_eq!(int_cad.last_tri_count, 12, "{label}");

        // 4. export_gcode_and_publish (interactive G-code)
        let (int_nc_uri, int_gcode) = int_cad
            .export_gcode_and_publish(&mut int_doc)
            .unwrap_or_else(|e| panic!("{label}: export_gcode_and_publish failed: {e}"));
        assert_eq!(
            int_nc_uri,
            format!("cad://cam/{}.nc", case.expected_name),
            "{label}"
        );
        assert_eq!(
            int_gcode.len(),
            case.int_gcode_len,
            "{label}: int_gcode_len"
        );
        assert_eq!(
            int_gcode.lines().count(),
            case.int_gcode_lines,
            "{label}: int_gcode_lines"
        );
        assert_eq!(
            sha256_hex(int_gcode.as_bytes()),
            case.int_gcode_sha256,
            "{label}: int_gcode sha256"
        );

        // 5. execute_real_cad_gcode
        let mut gcode_doc = LiveDocument::new();
        let mut gcode_cad = base_cad.clone();
        let (nc_uri, real_gcode, backplot) = execute_real_cad_gcode(&mut gcode_cad, &mut gcode_doc)
            .unwrap_or_else(|e| panic!("{label}: execute_real_cad_gcode failed: {e}"));
        assert_eq!(
            nc_uri,
            format!("cad://cam/{}.nc", case.expected_name),
            "{label}"
        );
        assert_eq!(
            real_gcode.len(),
            case.real_gcode_len,
            "{label}: real_gcode_len"
        );
        assert_eq!(
            real_gcode.lines().count(),
            case.real_gcode_lines,
            "{label}: real_gcode_lines"
        );
        assert_eq!(
            sha256_hex(real_gcode.as_bytes()),
            case.real_gcode_sha256,
            "{label}: real_gcode sha256"
        );
        assert_eq!(backplot.cut_move_count, case.real_cut_moves, "{label}");
        assert_eq!(backplot.rapid_move_count, case.real_rapid_moves, "{label}");
        assert_eq!(backplot.gouge_count, 0, "{label}");
        assert_eq!(backplot.rapid_crash_count, 0, "{label}");

        // 6 & 7. execute_real_cad_solid + execute_real_cad_cam_bundle
        let mut solid_doc = LiveDocument::new();
        let mut solid_cad = base_cad.clone();
        let mut bundle_doc = LiveDocument::new();
        let mut bundle_cad = base_cad.clone();
        match &case.real_solid {
            Some(exp) => {
                let res = execute_real_cad_solid(
                    &mut solid_cad,
                    &mut solid_doc,
                    MaterialSpec::aluminum_6061(),
                )
                .unwrap_or_else(|e| panic!("{label}: execute_real_cad_solid failed: {e}"));
                assert_eq!(res.part_id, case.expected_name, "{label}");
                assert_eq!(res.step_text.len(), exp.step_len, "{label}: real step_len");
                assert_eq!(
                    sha256_hex(res.step_text.as_bytes()),
                    exp.step_sha256,
                    "{label}: real step sha256"
                );
                assert_eq!(res.face_count, exp.face_count, "{label}");
                assert_eq!(res.edge_count, exp.edge_count, "{label}");
                assert_eq!(res.vertex_count, exp.vertex_count, "{label}");
                assert_eq!(solid_cad.last_tri_count, exp.cad_last_tri_count, "{label}");
                assert!((res.volume_m3 - exp.volume_m3).abs() < 1e-9, "{label}");

                let bundle = execute_real_cad_cam_bundle(
                    &mut bundle_cad,
                    &mut bundle_doc,
                    MaterialSpec::aluminum_6061(),
                )
                .unwrap_or_else(|e| panic!("{label}: execute_real_cad_cam_bundle failed: {e}"));
                assert_eq!(
                    sha256_hex(bundle.cad.step_text.as_bytes()),
                    exp.step_sha256,
                    "{label}: bundle step sha256"
                );
                assert_eq!(
                    sha256_hex(&bundle.stl_bytes),
                    case.stl_sha256,
                    "{label}: bundle stl sha256"
                );
                assert_eq!(
                    sha256_hex(bundle.gcode_text.as_bytes()),
                    case.real_gcode_sha256,
                    "{label}: bundle gcode sha256"
                );
            }
            None => {
                let err_solid = execute_real_cad_solid(
                    &mut solid_cad,
                    &mut solid_doc,
                    MaterialSpec::aluminum_6061(),
                )
                .expect_err("expected unsupported fillet radius error from execute_real_cad_solid");
                assert_eq!(err_solid, "unsupported fillet radius", "{label}");

                let err_bundle = execute_real_cad_cam_bundle(
                    &mut bundle_cad,
                    &mut bundle_doc,
                    MaterialSpec::aluminum_6061(),
                )
                .expect_err(
                    "expected unsupported fillet radius error from execute_real_cad_cam_bundle",
                );
                assert_eq!(err_bundle, "unsupported fillet radius", "{label}");
            }
        }
    }
}
