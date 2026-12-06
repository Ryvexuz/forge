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
