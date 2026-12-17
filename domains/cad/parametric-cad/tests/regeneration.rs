mod support;

use parametric_cad::model::FeatureId;
use parametric_cad::transaction::PartSession;
use support::oracle::{load_and_verify_inventory, verify_session_against_oracle};
use support::{load_case_fixture, load_config, session_from_case_with_history};

#[test]
fn dimension_edit_regenerates_whole_part() {
    let (crate_dir, config) = load_config();
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let inventory = load_and_verify_inventory(&fixture_dir, &config).expect("load inventory");

    for fname in ["prism.case", "cylinder.case", "mixed.case"] {
        let cf = load_case_fixture(&fixture_dir, fname, &config).expect("load case fixture");
        let mut session =
            session_from_case_with_history(&cf, &config).expect("build baseline session");

        // 1. Verify baseline observables against expected.tsv
        verify_session_against_oracle(&session, &cf.case_id, "baseline", &inventory)
            .unwrap_or_else(|e| panic!("{} baseline failed oracle: {e:?}", cf.case_id));

        let base_rev = session.revision();
        let base_vol = session
            .final_solid()
            .unwrap()
            .mass_properties()
            .unwrap()
            .volume_mm3;

        // 2. Edit driving master dimension
        session
            .edit_dimension(
                FeatureId(cf.edit_feature_id),
                &cf.edit_dim_name,
                cf.edited_dim_mm,
            )
            .expect("edit driving dimension");

        let edit_rev = session.revision();
        assert!(edit_rev > base_rev);
        for node in &session.document().features {
            assert_eq!(
                session.feature_revisions()[&node.id],
                edit_rev,
                "{}: feature {} revision was not updated after whole-part edit",
                cf.case_id,
                node.id.0
            );
        }

        // 3. Verify edited intermediate & final solids against expected.tsv
        verify_session_against_oracle(&session, &cf.case_id, "edited", &inventory)
            .unwrap_or_else(|e| panic!("{} edited failed oracle: {e:?}", cf.case_id));

        let edit_mp = session.final_solid().unwrap().mass_properties().unwrap();

        // 4. Secondary consistency check: clean rebuild from scratch matches incremental edit
        let mut clean = PartSession::from_document(
            session.document().clone(),
            session.history().clone(),
            config.clone(),
        )
        .expect("clean rebuild from document");
        clean.regenerate_all().expect("regenerate_all");
        let clean_mp = clean.final_solid().unwrap().mass_properties().unwrap();
        assert!((clean_mp.volume_mm3 - edit_mp.volume_mm3).abs() <= 1e-10);
        assert!((clean_mp.surface_area_mm2 - edit_mp.surface_area_mm2).abs() <= 1e-10);

        println!(
            "regeneration[{}]: base_vol={:.6} -> edit_vol={:.6} area={:.6} (all {} features at rev={})",
            cf.case_id,
            base_vol,
            edit_mp.volume_mm3,
            edit_mp.surface_area_mm2,
            session.document().features.len(),
            edit_rev
        );
    }
}

mod constrained {
    //! GAP3-05 / C02: `constraint-sketch` driven regeneration on the native B-rep path.

    use std::f64::consts::PI;

    use parametric_cad::history::Command;
    use parametric_cad::model::{
        ConstrainedSketchSpec, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode,
        GeometricConstraint, RevolveSpec, SketchPlane, SketchPoint, SketchSegment,
    };
    use parametric_cad::transaction::PartSession;

    use super::support::load_config;

    fn closed_loop(points: &[(u32, f64, f64)]) -> (Vec<SketchPoint>, Vec<SketchSegment>) {
        let pts = points
            .iter()
            .map(|&(id, x, y)| SketchPoint { id, x, y })
            .collect();
        let segs = (0..points.len())
            .map(|i| SketchSegment {
                id: i as u32,
                start: points[i].0,
                end: points[(i + 1) % points.len()].0,
            })
            .collect();
        (pts, segs)
    }

    fn dim(p1: u32, p2: u32, value_mm: f64, name: &str) -> GeometricConstraint {
        GeometricConstraint::Distance {
            p1,
            p2,
            value_mm,
            dim_name: Some(name.into()),
        }
    }

    /// L-profile: flange `w` x 10, web 12 thick, 60 tall (perturbed starting guess).
    fn l_profile(w: f64) -> ConstrainedSketchSpec {
        use GeometricConstraint::*;
        let (points, segments) = closed_loop(&[
            (0, 0.4, 0.3),
            (1, w - 2.0, -0.5),
            (2, w + 1.0, 9.0),
            (3, 11.0, 11.0),
            (4, 12.5, 61.0),
            (5, 0.5, 59.0),
        ]);
        ConstrainedSketchSpec {
            plane: SketchPlane::XY,
            points,
            segments,
            constraints: vec![
                Fix {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                Horizontal { segment: 0 },
                Vertical { segment: 1 },
                Parallel {
                    segment_a: 2,
                    segment_b: 0,
                },
                Vertical { segment: 3 },
                Parallel {
                    segment_a: 4,
                    segment_b: 2,
                },
                Perpendicular {
                    segment_a: 5,
                    segment_b: 4,
                },
                dim(0, 1, w, "flange_w"),
                dim(1, 2, 10.0, "flange_t"),
                dim(4, 5, 12.0, "web_t"),
                dim(5, 0, 60.0, "height"),
            ],
        }
    }

    /// Revolve profile on XZ touching the axis: radius `r`, height `h`.
    fn rect_profile(r: f64, h: f64) -> ConstrainedSketchSpec {
        use GeometricConstraint::*;
        let (points, segments) = closed_loop(&[
            (0, 0.0, 0.0),
            (1, r + 1.0, 0.5),
            (2, r - 0.5, h + 1.0),
            (3, 0.3, h),
        ]);
        ConstrainedSketchSpec {
            plane: SketchPlane::XZ,
            points,
            segments,
            constraints: vec![
                Fix {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                Horizontal { segment: 0 },
                Vertical { segment: 1 },
                Parallel {
                    segment_a: 2,
                    segment_b: 0,
                },
                Perpendicular {
                    segment_a: 3,
                    segment_b: 2,
                },
                dim(0, 1, r, "rev_r"),
                dim(1, 2, h, "rev_h"),
            ],
        }
    }

    fn l_volume(w: f64) -> f64 {
        (w * 10.0 + 50.0 * 12.0) * 40.0
    }

    fn volume(session: &PartSession, id: u64) -> f64 {
        session
            .solid(FeatureId(id))
            .expect("solid")
            .mass_properties()
            .unwrap()
            .volume_mm3
    }

    #[test]
    fn constrained_sketch_dimension_edit_regenerates_native_extrude_and_revolve() {
        let (_crate_dir, config) = load_config();
        let mut session = PartSession::new(config.clone()).unwrap();
        let features = [
            FeatureKind::ConstrainedSketch(l_profile(80.0)),
            FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: 40.0,
                height_dim_name: Some("depth".into()),
                direction_sign: 1,
            }),
            FeatureKind::ConstrainedSketch(rect_profile(15.0, 25.0)),
            FeatureKind::Revolve(RevolveSpec {
                sketch: FeatureId(3),
                axis_origin: [0.0, 0.0],
                axis_dir: [0.0, 1.0],
                angle_deg: 360.0,
            }),
        ];
        for (i, kind) in features.into_iter().enumerate() {
            session
                .apply_command(Command::AddFeature(FeatureNode {
                    id: FeatureId(i as u64 + 1),
                    kind,
                }))
                .expect("add feature");
        }
        assert!((volume(&session, 2) - l_volume(80.0)).abs() <= 1e-7);
        assert!((volume(&session, 4) - PI * 15.0 * 15.0 * 25.0).abs() <= 1e-7);
        let solved = &session.solved_sketches()[&FeatureId(1)];
        let expected = [
            [0.0, 0.0],
            [80.0, 0.0],
            [80.0, 10.0],
            [12.0, 10.0],
            [12.0, 60.0],
            [0.0, 60.0],
        ];
        assert_eq!(solved.profile_ccw.len(), expected.len());
        for (got, want) in solved.profile_ccw.iter().zip(expected) {
            assert!(
                (got[0] - want[0]).abs() < 1e-9 && (got[1] - want[1]).abs() < 1e-9,
                "solved vertex {got:?} != {want:?}"
            );
        }

        // One driving dimension regenerates the downstream extrude only.
        let base_rev = session.revision();
        session
            .edit_dimension(FeatureId(1), "flange_w", 100.0)
            .expect("edit flange_w");
        let rev = session.revision();
        assert_eq!(rev, base_rev + 1);
        assert_eq!(session.feature_revisions()[&FeatureId(1)], rev);
        assert_eq!(session.feature_revisions()[&FeatureId(2)], rev);
        assert!(session.feature_revisions()[&FeatureId(4)] < rev);
        assert!((volume(&session, 2) - l_volume(100.0)).abs() <= 1e-7);
        let bounds = session.solid(FeatureId(2)).unwrap().bounds().unwrap();
        assert!((bounds.max[0] - 100.0).abs() <= 1e-9);

        // And one on the revolve profile regenerates the revolve.
        session
            .edit_dimension(FeatureId(3), "rev_r", 20.0)
            .expect("edit rev_r");
        assert!((volume(&session, 4) - PI * 20.0 * 20.0 * 25.0).abs() <= 1e-7);

        // Over-constraining the L profile fails atomically on the native path too.
        let snapshot = session.save_to_string().unwrap();
        let err = session
            .apply_command(Command::AddSketchConstraint {
                feature_id: FeatureId(1),
                constraint: GeometricConstraint::Horizontal { segment: 4 },
            })
            .unwrap_err();
        assert!(err.to_string().contains("over-constrained"), "{err}");
        assert_eq!(session.save_to_string().unwrap(), snapshot);
        assert!((volume(&session, 2) - l_volume(100.0)).abs() <= 1e-7);
        assert_eq!(
            session
                .last_failed_proposal()
                .unwrap()
                .first_failing_feature,
            Some(FeatureId(1))
        );

        // A clean rebuild and a save/reopen reproduce the incremental result.
        let mut clean = PartSession::from_document(
            session.document().clone(),
            session.history().clone(),
            config,
        )
        .unwrap();
        clean.regenerate_all().unwrap();
        assert_eq!(volume(&clean, 2), volume(&session, 2));
        assert_eq!(volume(&clean, 4), volume(&session, 4));
        let reopened = session.save_and_reopen().unwrap();
        assert_eq!(reopened.save_to_string().unwrap(), snapshot);
    }
}
