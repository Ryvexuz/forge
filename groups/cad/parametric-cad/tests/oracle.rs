mod support;

use parametric_cad::history::Command;
use parametric_cad::model::{ExtrudeSpec, FeatureId, FeatureKind, FeatureNode};
use parametric_cad::transaction::PartSession;
use support::oracle::{
    OracleInventory, OracleRejection, load_and_verify_inventory, verify_session_against_oracle,
};
use support::{build_mixed_commands, load_case_fixture, load_config, rect_sketch_node, session_from_case_with_history};

#[test]
fn oracle_rejects_stale_and_wrong_parts() {
    let (crate_dir, config) = load_config();
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let inventory = load_and_verify_inventory(&fixture_dir, &config).expect("load inventory");

    // 0. Positive sanity check on edited mixed part
    let mixed_case = load_case_fixture(&fixture_dir, "mixed.case", &config).unwrap();
    let mut mixed_edited = session_from_case_with_history(&mixed_case, &config).unwrap();
    mixed_edited.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
    verify_session_against_oracle(&mixed_edited, "mixed", "edited", &inventory)
        .expect("valid edited mixed part must pass oracle");

    // 1. Stale baseline (R2=20.0 evaluated against "edited" R2=24.0 reference)
    let mixed_stale = session_from_case_with_history(&mixed_case, &config).unwrap();
    let stale_res = verify_session_against_oracle(&mixed_stale, "mixed", "edited", &inventory);
    assert!(
        matches!(stale_res, Err(OracleRejection::VolumeOutOfBudget { .. })),
        "stale baseline must be rejected, got {stale_res:?}"
    );
    println!("oracle negative[stale_baseline]: {stale_res:?}");

    // 2. Wrong units (1000x scaled prism: 20m x 30m x 40m evaluated as mm)
    let mut wrong_unit_session = PartSession::new(config.clone()).unwrap();
    wrong_unit_session
        .apply_command(Command::AddFeature(rect_sketch_node(1, 20.0 * 100.0, 30.0 * 100.0)))
        .unwrap();
    wrong_unit_session
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: 40.0 * 100.0,
                height_dim_name: Some("h".into()),
                direction_sign: 1,
            }),
        }))
        .unwrap();
    let unit_res =
        verify_session_against_oracle(&wrong_unit_session, "prism", "baseline", &inventory);
    assert!(
        matches!(
            unit_res,
            Err(OracleRejection::BoundsOutOfBudget { .. }
                | OracleRejection::VolumeOutOfBudget { .. })
        ),
        "1000x/100x scaled solid must be rejected, got {unit_res:?}"
    );
    println!("oracle negative[wrong_scale]: {unit_res:?}");

    // 3. Wrong-but-valid solid (e.g. prism with w=22.0 instead of 20.0)
    let mut wrong_dim = PartSession::new(config.clone()).unwrap();
    wrong_dim
        .apply_command(Command::AddFeature(rect_sketch_node(1, 22.0, 30.0)))
        .unwrap();
    wrong_dim
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: 40.0,
                height_dim_name: Some("h".into()),
                direction_sign: 1,
            }),
        }))
        .unwrap();
    let wrong_res = verify_session_against_oracle(&wrong_dim, "prism", "baseline", &inventory);
    assert!(
        matches!(
            wrong_res,
            Err(OracleRejection::BoundsOutOfBudget { .. }
                | OracleRejection::VolumeOutOfBudget { .. })
        ),
        "wrong-dimension solid must be rejected, got {wrong_res:?}"
    );
    println!("oracle negative[wrong_solid]: {wrong_res:?}");

    // 4. Omitted downstream feature (mixed part missing Chamfer feature 6)
    let mut omitted = PartSession::new(config.clone()).unwrap();
    for cmd in build_mixed_commands(20.0).into_iter().take(5) {
        omitted.apply_command(cmd).unwrap();
    }
    let omit_res = verify_session_against_oracle(&omitted, "mixed", "baseline", &inventory);
    assert!(
        matches!(omit_res, Err(OracleRejection::FeatureCountMismatch { .. })),
        "omitted downstream feature must be rejected, got {omit_res:?}"
    );
    println!("oracle negative[omitted_feature]: {omit_res:?}");

    // 5. Empty inventory rejection
    let empty_inv = OracleInventory {
        provenance: Vec::new(),
        expected: Vec::new(),
    };
    let empty_res = verify_session_against_oracle(&mixed_edited, "mixed", "edited", &empty_inv);
    assert!(
        matches!(empty_res, Err(OracleRejection::EmptyInventory)),
        "empty inventory must be rejected, got {empty_res:?}"
    );
    println!("oracle negative[empty_inventory]: {empty_res:?}");
}
