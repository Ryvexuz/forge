use desktop_studio::capability_pipeline::{
    check_fem_mesh, execute_real_fem_solve as solve, execute_real_fem_solve_with_spec as solve_part,
};
use desktop_studio::studio_shell::{
    SimStudioState, StudioAction, StudioId, StudioWorkspace, apply_studio_action,
    execute_studio_preset,
};
use foundation::json::{JsonValue, parse_json};
use live_link::{LiveDocument, MaterialSpec};
use std::collections::BTreeMap;

fn export(doc: &LiveDocument, uri: &str) -> BTreeMap<String, JsonValue> {
    let bytes = &doc.db.get_by_uri(uri).unwrap().payload;
    parse_json(std::str::from_utf8(bytes).unwrap())
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

#[test]
fn support_specific_beam_references_are_distinct_from_solid_response() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let c = solve(&mut sim, &mut doc).unwrap();
    let first = export(&doc, &c.asset_uri);
    sim.cycle_preset();
    let s = solve(&mut sim, &mut doc).unwrap();
    let second = export(&doc, &s.asset_uri);
    let ratio =
        second["natural_freq_hz"].as_f64().unwrap() / first["natural_freq_hz"].as_f64().unwrap();
    assert!(
        (ratio - (std::f64::consts::PI / 1.875104).powi(2)).abs() < 1e-4,
        "ratio {ratio}"
    );
    let tip = 12000.0 * 8.0 / (3.0 * 200e9 * 0.1 * 0.14_f64.powi(3) / 12.0);
    assert!((first["beam_tip_deflection_mm"].as_f64().unwrap() / (tip * 1000.) - 1.).abs() < 1e-5);
    assert_eq!(second["beam_tip_deflection_mm"], JsonValue::Null);
    assert!(
        (second["beam_midspan_deflection_mm"].as_f64().unwrap() / (tip * 1000. / 16.) - 1.).abs()
            < 1e-9
    );
    assert_eq!(
        second["beam_model"].as_str(),
        Some("simply_supported_analytical")
    );
    assert!(s.tet_max_deflection_m < c.tet_max_deflection_m);
    // Continuity with the 48 x 6 x 6 solution that fixed the full left edge.
    // The pin and roller reference is checked separately below.
    let refined_mean_m = 4.446_998_271_288_448e-4;
    assert!((s.loaded_mean_deflection_m / refined_mean_m - 1.).abs() < 0.01);
    assert!(s.loaded_mean_deflection_m < s.tet_max_deflection_m);
    sim.cycle_preset();
    let mixed = solve(&mut sim, &mut doc).unwrap();
    let data = export(&doc, &mixed.asset_uri);
    assert_eq!(data["preset"].as_str(), Some("COMBINED_CANTILEVER"));
    assert_eq!(
        data["force_n"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect::<Vec<_>>(),
        [-3000., -6000., 0.]
    );
    for key in [
        "natural_freq_hz",
        "beam_tip_deflection_mm",
        "beam_midspan_deflection_mm",
        "beam_model",
    ] {
        assert_eq!(data[key], JsonValue::Null);
    }
}

#[test]
fn headline_and_live_values_are_the_actual_tet_solution() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let r = solve(&mut sim, &mut doc).unwrap();
    assert_eq!(r.max_deflection_m, r.tet_max_deflection_m);
    assert!(sim.solver_label.contains("PREVIEW"));
    assert_eq!(
        sim.max_deflection_mm,
        (r.tet_max_deflection_m * 1000.) as f32
    );
    assert_eq!(
        doc.get_part("sim_cantilever")
            .unwrap()
            .fem
            .as_ref()
            .unwrap()
            .max_displacement_m,
        r.tet_max_deflection_m
    );
    let data = export(&doc, &r.asset_uri);
    assert_eq!(
        data["deflection_mm"].as_f64(),
        Some(r.tet_max_deflection_m * 1000.)
    );
    assert_eq!(data["stress_mpa"].as_f64(), Some(r.max_von_mises_pa / 1e6));
}

#[test]
fn preset_revisions_follow_stiffness_geometry_and_game_body() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let initial = solve(&mut sim, &mut doc).unwrap();
    let part = doc.get_part("sim_cantilever").unwrap();
    let version = doc.db.get(part.asset_id).unwrap().version;
    sim.adjust_stiffness(-100.);
    let softer = solve(&mut sim, &mut doc).unwrap();
    assert!((softer.tet_max_deflection_m / initial.tet_max_deflection_m - 2.).abs() < 1e-5);
    let part = doc.get_part("sim_cantilever").unwrap();
    assert_eq!(part.phys.material.youngs_modulus_pa, 1e11);
    assert!(doc.db.get(part.asset_id).unwrap().version > version);
    sim.length_m = 1.5;
    let shorter = solve(&mut sim, &mut doc).unwrap();
    let part = doc.get_part("sim_cantilever").unwrap();
    let data = export(&doc, &shorter.asset_uri);
    assert_eq!(part.dimensions_m, [1.5, 0.14, 0.1]);
    assert_eq!(data["part_revision"].as_u64(), Some(part.revision));
    assert_eq!(data["E_gpa"].as_f64(), Some(100.));
    assert_eq!(data["dims_m"].as_array().unwrap()[0].as_f64(), Some(1.5));
    let body = doc.spawn_game_body("sim_cantilever").unwrap();
    assert_eq!(body.half_extents_m, [0.75, 0.07, 0.05]);
    assert!((body.mass_kg - 164.85).abs() < 1e-10);
    assert_eq!(
        body.fem_safety_factor,
        Some(250e6 / shorter.max_von_mises_pa)
    );
}

#[test]
fn zero_load_preserves_zero_and_has_no_safety_ratio() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState {
        load_kn: 0.,
        ..Default::default()
    };
    let r = solve(&mut sim, &mut doc).unwrap();
    let data = export(&doc, &r.asset_uri);
    assert_eq!(r.max_von_mises_pa, 0.);
    assert_eq!(data["peak_position_m"], JsonValue::Null);
    assert_eq!(sim.relative_stress, Some([0.; 16]));
    let zero = check_fem_mesh(&mut sim, &mut doc)
        .unwrap()
        .refinement
        .unwrap();
    assert_eq!(zero.peak_position_m, None);
    assert_eq!(zero.peak_change_pct, None);
    assert_eq!(zero.rms_change_pct, None);
    assert_eq!(zero.rms_pa, 0.);
    assert_eq!(r.loaded_mean_deflection_m, 0.);
    assert_eq!(sim.max_stress_mpa, 0.);
    assert_eq!(data["mesh_convergence_verified"], JsonValue::Bool(false));
    assert_eq!(data["stress_mpa"].as_f64(), Some(0.));
    assert_eq!(data["sf"], JsonValue::Null);
    assert_eq!(
        doc.spawn_game_body("sim_cantilever")
            .unwrap()
            .fem_safety_factor,
        None
    );
}

#[test]
fn ratios_and_frequencies_are_not_display_clipped() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    for (id, strength) in [("weak", 1.), ("strong", 1e14)] {
        let mat = MaterialSpec {
            yield_strength_pa: strength,
            density_kg_m3: 7850e4,
            ..MaterialSpec::structural_steel()
        };
        let r = solve_part(&mut sim, &mut doc, id, [2., 0.14, 0.1], &mat).unwrap();
        let data = export(&doc, &r.asset_uri);
        let hz = data["natural_freq_hz"].as_f64().unwrap();
        assert!((hz - 0.28538328).abs() < 1e-6, "{hz}");
        assert_eq!(data["sf"].as_f64(), Some(strength / r.max_von_mises_pa));
        assert_eq!(
            doc.spawn_game_body(id).unwrap().fem_safety_factor,
            Some(strength / r.max_von_mises_pa)
        );
    }
}

#[test]
fn cad_mismatches_and_failed_publication_leave_prior_state_intact() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let dims = [2., 0.14, 0.1];
    let steel = MaterialSpec::structural_steel();
    let old = doc
        .publish_cad_part("part", dims, steel.clone(), 8, 12)
        .unwrap();
    let count = sim.solve_count;
    for (geometry, material) in [
        ([1., 0.14, 0.1], steel.clone()),
        (dims, MaterialSpec::aluminum_6061()),
    ] {
        assert!(solve_part(&mut sim, &mut doc, "part", geometry, &material).is_err());
        assert_eq!(doc.get_part("part"), Some(&old));
    }
    assert!(solve_part(&mut sim, &mut doc, " ", dims, &steel).is_err());
    assert_eq!(sim.solve_count, count);
    assert!(doc.db.get_by_uri("sim://fem/part_solution.json").is_none());
    let protected = doc
        .publish_cad_part("sim_cantilever", dims, steel.clone(), 8, 12)
        .unwrap();
    assert!(solve(&mut sim, &mut doc).is_err());
    assert_eq!(doc.get_part("sim_cantilever"), Some(&protected));
    let r = solve_part(&mut sim, &mut doc, "part", dims, &steel).unwrap();
    let previous = doc.get_part("part").unwrap().clone();
    let bytes = doc.db.get_by_uri(&r.asset_uri).unwrap().payload.clone();
    sim.load_kn = f32::NAN;
    assert!(solve_part(&mut sim, &mut doc, "part", dims, &steel).is_err());
    assert_eq!(doc.get_part("part"), Some(&previous));
    assert_eq!(doc.db.get_by_uri(&r.asset_uri).unwrap().payload, bytes);
}

#[test]
fn shell_solve_and_preview_cannot_replace_a_result_with_an_estimate() {
    let mut ws = StudioWorkspace::default();
    ws.interactive.sim.adjust_stiffness(-80.);
    let uri = apply_studio_action(&mut ws, StudioAction::SimRunSolve).unwrap();
    let part = ws
        .context
        .doc
        .get_part("sim_cantilever")
        .expect("shell must publish real FEM")
        .clone();
    let data = export(&ws.context.doc, &uri);
    assert_eq!(part.phys.material.youngs_modulus_pa, 120e9);
    assert_eq!(data["deflection_mm"], data["tet_max_deflection_mm"]);
    execute_studio_preset(&mut ws, StudioId::SimAnalysis).unwrap();
    assert_eq!(ws.context.doc.get_part("sim_cantilever"), Some(&part));
    assert_eq!(export(&ws.context.doc, &uri), data);
}

#[test]
fn cad_step_json_and_runtime_share_the_exact_source_revision() {
    use desktop_studio::capability_pipeline::{CadFemExportSpec, CapabilityPipeline};
    let out = foundation::native::resolve_scratch_dir(None)
        .join(format!("fem-publication-{}", std::process::id()));
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let preset = solve(&mut sim, &mut doc).unwrap();
    let original = export(&doc, &preset.asset_uri);
    let spec = CadFemExportSpec {
        part_id: "beam".into(),
        dims_mm: [241.125, 33.875, 46.625],
        tip_load_kn: 0.15,
        material: MaterialSpec {
            name: "Alloy \"A\"\n2026".into(),
            ..MaterialSpec::aluminum_6061()
        },
    };
    let pipeline = CapabilityPipeline::new();
    let report = pipeline.run_cad_fem_export(&mut doc, &spec, &out).unwrap();
    assert_ne!(report.fem_uri, preset.asset_uri);
    assert_eq!(export(&doc, &preset.asset_uri), original);
    let bytes = std::fs::read(out.join("fem_solution.json")).unwrap();
    assert_eq!(
        bytes.as_slice(),
        doc.db
            .get_by_uri(&report.fem_uri)
            .unwrap()
            .payload
            .as_slice()
    );
    let step = std::fs::read(out.join("beam.step")).unwrap();
    assert_eq!(
        step.as_slice(),
        doc.db
            .get_by_uri("cad://exports/beam.step")
            .unwrap()
            .payload
            .as_slice()
    );
    let data = export(&doc, &report.fem_uri);
    let part = doc.get_part("beam").unwrap();
    let dims = [241.125 * 0.001, 46.625 * 0.001, 33.875 * 0.001];
    assert_eq!(part.dimensions_m, dims);
    assert_eq!(part.phys.material, spec.material);
    assert_eq!(data["material"].as_str(), Some(spec.material.name.as_str()));
    assert_eq!(
        data["dims_m"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect::<Vec<_>>(),
        dims
    );
    assert_eq!(
        data["geometry_revision"].as_u64(),
        Some(part.geometry_revision)
    );
    assert_eq!(data["part_revision"].as_u64(), Some(part.revision));
    assert_eq!(
        data["deflection_mm"].as_f64(),
        Some(report.tet_max_deflection_m * 1000.)
    );
    let body = doc.spawn_game_body("beam").unwrap();
    assert_eq!(body.half_extents_m, dims.map(|v| v / 2.));
    assert_eq!(body.fem_safety_factor, data["sf"].as_f64());
    assert_eq!(
        data["max_abs_y_m"].as_f64(),
        Some(report.tet_max_deflection_m)
    );
    assert_eq!(
        data["max_von_mises_pa"].as_f64(),
        Some(report.max_von_mises_pa)
    );
    assert_eq!(
        data["youngs_modulus_pa"].as_f64(),
        Some(spec.material.youngs_modulus_pa)
    );
    let source = part.geometry_revision;
    let rev = part.revision;
    sim.load_kn = 0.3;
    let updated = solve_part(&mut sim, &mut doc, "beam", dims, &spec.material).unwrap();
    assert!((updated.max_deflection_m / report.max_deflection_m - 2.).abs() < 1e-6);
    let second = export(&doc, &report.fem_uri);
    assert_eq!(second["geometry_revision"].as_u64(), Some(source));
    assert_eq!(second["part_revision"].as_u64(), Some(rev + 1));
    let live = doc.db.get_by_uri("live://fem/beam").unwrap();
    assert_eq!(live.metadata["geometry_revision"], source.to_string());
    assert_eq!(live.metadata["part_revision"], (rev + 1).to_string());
    assert_eq!(
        live.metadata["safety_factor"].parse::<f64>().unwrap(),
        updated.safety_factor.unwrap()
    );
    assert_eq!(live.metadata["load_case"], "CANTILEVER_BEAM");
}

#[test]
fn invalid_inputs_do_not_replace_the_last_successful_export() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let r = solve(&mut sim, &mut doc).unwrap();
    let part = doc.get_part("sim_cantilever").unwrap().clone();
    let original = export(&doc, &r.asset_uri);
    let count = sim.solve_count;
    sim.preset_idx = 3;
    assert!(solve(&mut sim, &mut doc).is_err());
    sim.preset_idx = 0;
    sim.length_m = -1.;
    assert!(solve(&mut sim, &mut doc).is_err());
    sim.length_m = 2.;
    sim.stiffness_gpa = f32::INFINITY;
    assert!(solve(&mut sim, &mut doc).is_err());
    assert_eq!(sim.solve_count, count);
    assert_eq!(doc.get_part("sim_cantilever"), Some(&part));
    assert_eq!(export(&doc, &r.asset_uri), original);
}

#[test]
fn studio_solid_resolves_slender_cantilever_bending() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let r = solve(&mut sim, &mut doc).unwrap();
    let inertia = 0.1 * 0.14_f64.powi(3) / 12.0;
    let tip = 12_000.0 * 2.0_f64.powi(3) / (3.0 * 200e9 * inertia);
    let error = (r.tet_max_deflection_m / tip - 1.0).abs();
    println!(
        "solid={:.12e} beam={tip:.12e} relative_difference={error:.8}",
        r.tet_max_deflection_m
    );
    assert!(error < 0.01, "3D cantilever relative difference {error}");
    let data = export(&doc, &r.asset_uri);
    assert_eq!(data["element"].as_str(), Some("TET10"));
    assert_eq!(
        data["loaded_mean_deflection_m"].as_f64(),
        Some(r.loaded_mean_deflection_m)
    );
    assert!((r.loaded_mean_deflection_m / tip - 1.0).abs() < 0.01);
    assert!(r.loaded_mean_deflection_m < r.tet_max_deflection_m);
    assert_eq!(r.tet_count, 320);
    assert_eq!(r.dof_count, 2283);
    assert_eq!(data["mesh_convergence_verified"], JsonValue::Bool(false));
    assert_ne!(r.tet_max_deflection_m, r.beam_tip_deflection_m.unwrap());
}

#[test]
fn pin_and_roller_balance_the_load_without_fixing_the_whole_left_edge() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState {
        preset_idx: 1,
        ..Default::default()
    };
    let r = solve(&mut sim, &mut doc).unwrap();
    let data = export(&doc, &r.asset_uri);
    assert_eq!(data["support_model"].as_str(), Some("pin_roller"));
    assert_eq!(data["constrained_dofs"].as_u64(), Some(13));
    // Two vertical line supports, one axial and two lateral anchors.
    for key in ["left_reaction_n", "right_reaction_n"] {
        let reaction = data[key].as_array().unwrap();
        assert!(reaction[0].as_f64().unwrap().abs() < 1e-4);
        assert!((reaction[1].as_f64().unwrap() - 6000.).abs() < 1e-4);
        assert!(reaction[2].as_f64().unwrap().abs() < 1e-4);
    }
    assert!((r.loaded_mean_deflection_m / 4.447153696244827e-4 - 1.).abs() < 0.01);
}

#[test]
fn cantilever_peak_is_near_the_root_and_stress_is_independent_of_the_drawn_curve() {
    let mut sim = SimStudioState::default();
    let mut doc = LiveDocument::new();
    let r = solve(&mut sim, &mut doc).unwrap();
    let data = export(&doc, &r.asset_uri);
    let x = data["peak_position_m"].as_array().unwrap()[0]
        .as_f64()
        .unwrap();
    assert!(x <= sim.length_m as f64 / 8.);
    let rms = data["rms_von_mises_pa"].as_f64().unwrap();
    // Euler-Bernoulli nominal RMS for a rectangular cantilever under tip load.
    let nominal = 12000. * 2. / (0.1 * 0.14_f64.powi(2) / 6.) / 3.;
    assert!((rms / nominal - 1.).abs() < 0.02);
    let bins = data["stress_profile_pa"].as_array().unwrap();
    assert_eq!(bins.len(), 16);
    assert!(bins[0].as_f64().unwrap() > 5. * bins[15].as_f64().unwrap());
    assert!(sim.profile_y[0] < sim.profile_y[15]);
    let stress = sim.relative_stress.unwrap();
    // The independent vertex sweep places the peak one cell in from the clamp.
    assert_eq!(x, 0.125);
    assert_eq!(stress[1], 1.);
    for (&relative, bin) in stress.iter().zip(bins) {
        assert_eq!(
            relative,
            (bin.as_f64().unwrap() / r.max_von_mises_pa) as f32
        );
    }
    assert!(stress[15] < 0.2);
    let moment = data["reaction_moment_about_origin_nm"].as_array().unwrap();
    for (actual, expected) in moment.iter().zip([-600., 0., 24000.]) {
        assert!((actual.as_f64().unwrap() - expected).abs() < 1e-4);
    }
    assert_eq!(data["mesh_convergence_verified"], JsonValue::Bool(false));
}

#[test]
fn mesh_check_distinguishes_a_line_from_an_equal_force_strip() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState {
        preset_idx: 1,
        ..Default::default()
    };
    let line = check_fem_mesh(&mut sim, &mut doc).unwrap();
    let first = export(&doc, &line.asset_uri);
    assert_eq!(first["load_location"].as_str(), Some("top_midspan_line"));
    assert_eq!(first["strip_width_m"], JsonValue::Null);
    let fine = line.refinement.unwrap();
    assert_eq!(fine.cells, [32, 4, 4]);
    assert!((fine.peak_pa / 19.14155e6 - 1.).abs() < 1e-5);
    assert!((fine.rms_pa / 6.170547e6 - 1.).abs() < 1e-5);
    assert!(fine.peak_change_pct.unwrap() > 5.);
    assert!(fine.rms_change_pct.unwrap().abs() < 0.2);
    assert_eq!(fine.peak_position_m.unwrap()[1], 0.14);

    sim.supported_strip = true;
    sim.solve_fem();
    assert_eq!(sim.relative_stress, None);
    let analytic = sim.max_deflection_mm;
    let strip = check_fem_mesh(&mut sim, &mut doc).unwrap();
    let data = export(&doc, &strip.asset_uri);
    assert_eq!(data["geometry_revision"], first["geometry_revision"]);
    assert_eq!(
        data["part_revision"].as_u64().unwrap(),
        first["part_revision"].as_u64().unwrap() + 1
    );
    assert_eq!(data["load_location"].as_str(), Some("top_midspan_strip"));
    assert_eq!(data["strip_width_m"].as_f64(), Some(0.5));
    assert_eq!(data["force_n"], first["force_n"]);
    // Different footprints, same integrated force and centroid. Check the
    // doubled meshes as well as the two base publications.
    for study in [&first, &data] {
        let refined = study["refinement"].as_object().unwrap();
        for mesh in [study, refined] {
            for (field, target) in [
                ("applied_force_n", [0., -12000., 0.]),
                ("applied_moment_about_origin_nm", [600., 0., -12000.]),
                ("left_reaction_n", [0., 6000., 0.]),
                ("right_reaction_n", [0., 6000., 0.]),
                ("force_residual_n", [0.; 3]),
                ("moment_residual_nm", [0.; 3]),
            ] {
                let values = mesh[field].as_array().unwrap();
                assert_eq!(values.len(), 3);
                for (value, expected) in values.iter().zip(target) {
                    assert!((value.as_f64().unwrap() - expected).abs() < 1e-4, "{field}");
                }
            }
        }
    }
    for key in ["left_reaction_n", "right_reaction_n"] {
        assert!((data[key].as_array().unwrap()[1].as_f64().unwrap() - 6000.).abs() < 1e-4);
    }
    let moment = data["reaction_moment_about_origin_nm"].as_array().unwrap();
    for (actual, expected) in moment.iter().zip([-600., 0., 12000.]) {
        assert!((actual.as_f64().unwrap() - expected).abs() < 1e-4);
    }
    let beam = strip.beam_midspan_deflection_m.unwrap();
    assert!((beam / line.beam_midspan_deflection_m.unwrap() - 497. / 512.).abs() < 1e-10);
    assert!((analytic as f64 / (beam * 1000.) - 1.).abs() < 1e-5);
    assert!(strip.max_von_mises_pa < line.max_von_mises_pa);
    assert!((strip.loaded_mean_deflection_m / 4.1840375953373205e-4 - 1.).abs() < 0.01);
    let refined = data["refinement"].as_object().unwrap();
    assert!(refined["peak_change_pct"].as_f64().unwrap().abs() < 0.1);
    assert!(refined["rms_change_pct"].as_f64().unwrap().abs() < 0.2);
    assert_eq!(
        refined["peak_position_m"].as_array().unwrap()[1].as_f64(),
        Some(0.)
    );
    // Every refined change is below 0.2% with the peak on the same node.
    assert_eq!(data["mesh_convergence_verified"], JsonValue::Bool(true));
    assert_eq!(data["mesh_convergence_status"].as_str(), Some("converged"));

    sim.load_kn *= 2.;
    let doubled = solve(&mut sim, &mut doc).unwrap();
    assert!((doubled.rms_von_mises_pa / strip.rms_von_mises_pa - 2.).abs() < 1e-8);
    assert_eq!(
        export(&doc, &doubled.asset_uri)["refinement"],
        JsonValue::Null
    );
}
