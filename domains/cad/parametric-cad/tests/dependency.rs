mod support;

use std::collections::BTreeSet;

use brep_kernel::brep::TopoRole;
use parametric_cad::features::{resolve_semantic_edge, resolve_semantic_face};
use parametric_cad::history::Command;
use parametric_cad::model::{
    ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, FilletSpec, PartDocument, SemanticRef,
};
use parametric_cad::schedule::{
    dirty_descendants, evaluation_order, full_evaluation_order, validate_dag,
};
use parametric_cad::settings::ParametricError;
use parametric_cad::transaction::PartSession;
use support::{build_mixed_commands, load_config, rect_sketch_node};

#[test]
fn dependency_and_reference_contract() {
    let (_crate_dir, config) = load_config();

    // 1. Branching DAG dirty propagation & deterministic topological order
    // Branch A: 1 (sketch) -> 2 (extrude) -> 3 (fillet)
    // Branch B: 10 (sketch) -> 11 (extrude)
    let f1 = rect_sketch_node(1, 20.0, 30.0);
    let f2 = FeatureNode {
        id: FeatureId(2),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(1),
            base_solid: None,
            attach_face: None,
            height_mm: 40.0,
            height_dim_name: None,
            direction_sign: 1,
        }),
    };
    let f3 = FeatureNode {
        id: FeatureId(3),
        kind: FeatureKind::Fillet(FilletSpec {
            target_solid: FeatureId(2),
            edge: SemanticRef::EdgeBySharedFaces {
                face_a: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::SideWall(0),
                    local_id: 0,
                }),
                face_b: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::SideWall(1),
                    local_id: 1,
                }),
                tag: None,
            },
            radius_mm: 2.0,
        }),
    };
    let f10 = rect_sketch_node(10, 10.0, 12.0);
    let f11 = FeatureNode {
        id: FeatureId(11),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(10),
            base_solid: None,
            attach_face: None,
            height_mm: 15.0,
            height_dim_name: None,
            direction_sign: 1,
        }),
    };

    // Insert in reverse order to prove canonical topological sorting
    let doc = PartDocument {
        unit: "mm".into(),
        suppressed: Default::default(),
        revision: 0,
        features: vec![f3.clone(), f11.clone(), f2.clone(), f10.clone(), f1.clone()],
    };
    validate_dag(&doc, &config).expect("branching DAG valid");

    let dirty_a = dirty_descendants(&doc, &[FeatureId(1)]).unwrap();
    assert_eq!(
        dirty_a,
        BTreeSet::from([FeatureId(1), FeatureId(2), FeatureId(3)])
    );
    assert!(!dirty_a.contains(&FeatureId(10)));
    assert!(!dirty_a.contains(&FeatureId(11)));

    let order_a = evaluation_order(&doc, &dirty_a).unwrap();
    assert_eq!(order_a, vec![FeatureId(1), FeatureId(2), FeatureId(3)]);

    let full_order = full_evaluation_order(&doc).unwrap();
    assert_eq!(
        full_order,
        vec![
            FeatureId(1),
            FeatureId(2),
            FeatureId(3),
            FeatureId(10),
            FeatureId(11)
        ]
    );

    // Execute in PartSession and edit Branch A -> Branch B revisions MUST stay untouched
    let mut session = PartSession::new(config.clone()).unwrap();
    for node in [f1, f2, f3, f10, f11] {
        session.apply_command(Command::AddFeature(node)).unwrap();
    }
    let rev_10_before = session.feature_revisions()[&FeatureId(10)];
    let rev_11_before = session.feature_revisions()[&FeatureId(11)];

    session
        .edit_dimension(FeatureId(1), "w", 25.0)
        .expect("edit branch A width");
    let rev_after = session.revision();
    assert_eq!(session.feature_revisions()[&FeatureId(1)], rev_after);
    assert_eq!(session.feature_revisions()[&FeatureId(2)], rev_after);
    assert_eq!(session.feature_revisions()[&FeatureId(3)], rev_after);
    assert_eq!(session.feature_revisions()[&FeatureId(10)], rev_10_before);
    assert_eq!(session.feature_revisions()[&FeatureId(11)], rev_11_before);

    // 2. SemanticRef stability across dimension edits AND enumeration permutations
    let mut mixed = PartSession::new(config.clone()).unwrap();
    for cmd in build_mixed_commands(20.0) {
        mixed.apply_command(cmd).unwrap();
    }

    let cap_end_ref = SemanticRef::FaceByProvenance {
        owner_feature: FeatureId(2),
        role: TopoRole::CapEnd,
        local_id: 0,
    };
    let boss_fillet_edge_ref = SemanticRef::EdgeBySharedFaces {
        face_a: Box::new(SemanticRef::FaceByProvenance {
            owner_feature: FeatureId(4),
            role: TopoRole::BossWall(0),
            local_id: 0,
        }),
        face_b: Box::new(SemanticRef::FaceByProvenance {
            owner_feature: FeatureId(4),
            role: TopoRole::BossWall(1),
            local_id: 1,
        }),
        tag: None,
    };
    let boss_chamfer_edge_ref = SemanticRef::EdgeBySharedFaces {
        face_a: Box::new(SemanticRef::FaceByProvenance {
            owner_feature: FeatureId(4),
            role: TopoRole::BossWall(2),
            local_id: 2,
        }),
        face_b: Box::new(SemanticRef::FaceByProvenance {
            owner_feature: FeatureId(4),
            role: TopoRole::BossWall(3),
            local_id: 3,
        }),
        tag: None,
    };

    let solid4_base = mixed.solid(FeatureId(4)).unwrap();
    let expected_cap_id = resolve_semantic_face(solid4_base, &cap_end_ref, FeatureId(4))
        .unwrap()
        .face_id;
    let expected_fillet_eid =
        resolve_semantic_edge(solid4_base, &boss_fillet_edge_ref, FeatureId(5))
            .unwrap()
            .edge_id;
    let expected_chamfer_eid =
        resolve_semantic_edge(solid4_base, &boss_chamfer_edge_ref, FeatureId(6))
            .unwrap()
            .edge_id;

    // Permute internal face & edge vectors across multiple seeds -> MUST resolve identical IDs
    for seed in [1_u64, 42, 20261206] {
        let mut perm = solid4_base.clone();
        perm.permute_enumeration_for_test(seed);
        assert_eq!(
            resolve_semantic_face(&perm, &cap_end_ref, FeatureId(4))
                .unwrap()
                .face_id,
            expected_cap_id
        );
        assert_eq!(
            resolve_semantic_edge(&perm, &boss_fillet_edge_ref, FeatureId(5))
                .unwrap()
                .edge_id,
            expected_fillet_eid
        );
        assert_eq!(
            resolve_semantic_edge(&perm, &boss_chamfer_edge_ref, FeatureId(6))
                .unwrap()
                .edge_id,
            expected_chamfer_eid
        );
    }

    // Edit R2 = 20 -> 24 and verify semantic refs still resolve cleanly after regeneration
    mixed.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
    let solid4_edit = mixed.solid(FeatureId(4)).unwrap();
    assert!(resolve_semantic_face(solid4_edit, &cap_end_ref, FeatureId(4)).is_ok());
    assert!(resolve_semantic_edge(solid4_edit, &boss_fillet_edge_ref, FeatureId(5)).is_ok());
    assert!(resolve_semantic_edge(solid4_edit, &boss_chamfer_edge_ref, FeatureId(6)).is_ok());

    // 3. Explicit MissingReference and AmbiguousReference rejections
    let missing_face = SemanticRef::FaceByProvenance {
        owner_feature: FeatureId(4),
        role: TopoRole::BossWall(99),
        local_id: 99,
    };
    assert!(matches!(
        resolve_semantic_face(solid4_edit, &missing_face, FeatureId(7)),
        Err(ParametricError::MissingReference { feature_id: 7, .. })
    ));

    let missing_edge = SemanticRef::EdgeByProvenance {
        owner_feature: FeatureId(999),
        role: TopoRole::SideWall(0),
        local_id: 0,
    };
    assert!(matches!(
        resolve_semantic_edge(solid4_edit, &missing_edge, FeatureId(7)),
        Err(ParametricError::MissingReference { feature_id: 7, .. })
    ));

    // Construct a solid with duplicate SemanticTag on two faces -> AmbiguousReference
    let mut ambig_faces = solid4_edit.faces().to_vec();
    let first_tag = ambig_faces[0].tag;
    ambig_faces[1].tag = first_tag;
    let ambig_solid = brep_kernel::brep::Solid::from_parts(
        solid4_edit.id(),
        solid4_edit.generation(),
        solid4_edit.vertices().to_vec(),
        solid4_edit.edges().to_vec(),
        ambig_faces,
        mixed.brep_config(),
    )
    .unwrap();
    let dup_tag = first_tag.unwrap();
    let ambig_ref = SemanticRef::FaceByProvenance {
        owner_feature: FeatureId(dup_tag.feature_id),
        role: dup_tag.role,
        local_id: dup_tag.local_id,
    };
    assert!(matches!(
        resolve_semantic_face(&ambig_solid, &ambig_ref, FeatureId(8)),
        Err(ParametricError::AmbiguousReference {
            feature_id: 8,
            matches: 2,
            ..
        })
    ));

    println!("dependency: dirty propagation, permutation invariance, and Missing/Ambiguous rejections verified");
}
