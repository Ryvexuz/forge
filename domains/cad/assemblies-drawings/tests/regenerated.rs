use assemblies_drawings::{
    AsmError, DxfEntity, MateId, PartId, Se3, ViewKind, parse_dxf_r12,
    regenerated::{CapMate, ExtrusionPart, RegeneratedDrawing},
    verify_dxf_round_trip,
};
use parametric_cad::{model::FeatureId, settings::ParametricConfig, transaction::PartSession};
use std::path::Path;

fn session(name: &str) -> PartSession {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../parametric-cad");
    let cfg = ParametricConfig::load_from_crate_dir(&root).unwrap();
    let data =
        std::fs::read_to_string(root.join("tests/fixtures").join(format!("{name}.case"))).unwrap();
    let (_, doc) = data.split_once("--- PCAD_V1 ---").unwrap();
    PartSession::load_from_str(doc.trim_start(), cfg).unwrap()
}

fn parts(sources: &[PartSession]) -> Vec<ExtrusionPart<'_>> {
    sources
        .iter()
        .enumerate()
        .map(|(i, session)| ExtrusionPart {
            id: PartId(i as u64 + 1),
            name: "Plate",
            session,
            feature: FeatureId(2),
            grounded: i == 0,
            initial_pose: Se3 {
                translation: [0., 0., i as f64 * 41.],
                ..Se3::identity()
            },
        })
        .collect()
}

fn mates(n: u64) -> Vec<CapMate> {
    (1..n)
        .map(|i| CapMate {
            id: MateId(i),
            from: PartId(i),
            to: PartId(i + 1),
            gap_mm: 1.0,
        })
        .collect()
}

fn build(sources: &[PartSession], joints: &[CapMate]) -> Result<RegeneratedDrawing, AsmError> {
    RegeneratedDrawing::build(
        &parts(sources),
        joints,
        &[ViewKind::Front, ViewKind::Right, ViewKind::Top],
        "Spaced plates",
    )
}

fn inspect(sources: &[PartSession], joints: &[CapMate], delta: f64) -> RegeneratedDrawing {
    let drawing = build(sources, joints).unwrap();
    let solved = drawing.solved();
    assert_eq!(solved.equation_count, 54);
    assert!(solved.residual_inf < 1e-9);
    for i in 0..10 {
        let pose = solved.poses[&PartId(i + 1)];
        let z = i as f64 * 41. + if i >= 4 { delta } else { 0. };
        for (actual, expected) in pose.translation.iter().zip([0., 0., z]) {
            assert!(
                (actual - expected).abs() < 1e-7,
                "part {i} {actual} vs {expected}"
            );
        }
    }
    let text = drawing.export_current(&parts(sources), joints).unwrap();
    let report = verify_dxf_round_trip(drawing.sheet(), &text, 1e-7).unwrap();
    assert_eq!(report.dimension_count, 6);
    let mut dimensions = vec![];
    for entity in parse_dxf_r12(&text).unwrap().entities {
        if let DxfEntity::Dimension {
            p1_x,
            p1_y,
            p2_x,
            p2_y,
            measurement,
            text_override,
            ..
        } = entity
        {
            let length = (p2_x - p1_x).hypot(p2_y - p1_y);
            assert!((length - measurement).abs() < 1e-7);
            assert_eq!(text_override, format!("{measurement:.2}"));
            dimensions.push(measurement);
        }
    }
    dimensions.sort_by(f64::total_cmp);
    for (actual, expected) in
        dimensions
            .into_iter()
            .zip([20., 20., 30., 30., 409. + delta, 409. + delta])
    {
        assert!(
            (actual - expected).abs() < 1e-7,
            "dimension {actual} vs {expected}"
        );
    }
    drawing
}

#[test]
fn ten_parts_rebind_caps_and_reject_stale_drawing() {
    let mut sources: Vec<_> = (0..10).map(|_| session("prism")).collect();
    let joints = mates(10);
    let original = inspect(&sources, &joints, 0.);
    sources[3].edit_dimension(FeatureId(2), "h", 47.5).unwrap();
    assert!(
        original
            .export_current(&parts(&sources), &joints)
            .unwrap_err()
            .to_string()
            .contains("stale")
    );
    sources[3] = sources[3].save_and_reopen().unwrap();
    let edited = inspect(&sources, &joints, 7.5);
    assert!(sources[3].edit_dimension(FeatureId(2), "h", -1.0).is_err());
    edited.export_current(&parts(&sources), &joints).unwrap();
    sources[3].undo().unwrap();
    assert!(original.export_current(&parts(&sources), &joints).is_err());
    inspect(&sources, &joints, 0.);
}

#[test]
fn edited_width_reopens_and_recenters_the_next_plate() {
    let mut sources = [session("prism"), session("prism")];
    let joints = mates(2);
    let old = build(&sources, &joints).unwrap();
    sources[0].edit_dimension(FeatureId(1), "w", 26.5).unwrap();
    sources[0].edit_dimension(FeatureId(2), "h", 33.25).unwrap();
    sources[0] = sources[0].save_and_reopen().unwrap();
    let new = build(&sources, &joints).unwrap();
    let pos = new.solved().poses[&PartId(2)].translation;
    for (actual, expected) in pos.into_iter().zip([3.25, 0., 34.25]) {
        assert!((actual - expected).abs() < 1e-7);
    }
    let dxf = new.export_current(&parts(&sources), &joints).unwrap();
    assert!(parse_dxf_r12(&dxf).unwrap().entities.iter().any(|entity| {
        matches!(entity, DxfEntity::Dimension { measurement, .. } if (measurement - 26.5).abs() < 1e-7)
    }));
    assert!(
        old.export_current(&parts(&sources), &joints)
            .unwrap_err()
            .to_string()
            .contains("stale")
    );
}

#[test]
fn skewed_extrusion_cannot_be_replaced_with_its_bounds() {
    let prism = session("prism");
    let text = prism.save_to_string().unwrap();
    let before = text.split("  CONSTRAINT").next().unwrap();
    let after = text.split_once("FEATURE id=2").unwrap().1;
    let skewed = format!(
        "{}  CONSTRAINT kind=FIXED point=0 x=0 y=0\n  CONSTRAINT kind=FIXED point=1 x=20 y=0\n  CONSTRAINT kind=FIXED point=2 x=20.01 y=30\n  CONSTRAINT kind=FIXED point=3 x=0 y=30\nFEATURE id=2{after}",
        before.replace("constraints=7", "constraints=4")
    );
    let part = PartSession::load_from_str(&skewed, prism.config().clone()).unwrap();
    assert!(matches!(
        build(&[part], &[]),
        Err(AsmError::InvalidInput { detail, .. }) if detail.contains("axis-aligned")
    ));
}

#[test]
fn mismatched_references_and_conflicting_mates_fail() {
    let mut sources = [session("prism"), session("prism")];
    let mut joints = mates(2);
    let old = build(&sources, &joints).unwrap();
    let mut wrong = parts(&sources);
    wrong[1].feature = FeatureId(1);
    assert!(old.export_current(&wrong, &joints).is_err());
    joints[0].gap_mm = 2.0;
    assert!(old.export_current(&parts(&sources), &joints).is_err());
    joints.push(CapMate {
        id: MateId(2),
        gap_mm: 3.,
        ..joints[0]
    });
    assert!(matches!(
        build(&sources, &joints),
        Err(AsmError::OverConstrained { .. })
    ));
    sources[1] = session("cylinder");
    assert!(matches!(
        build(&sources, &mates(2)),
        Err(AsmError::InvalidInput { .. })
    ));
}
