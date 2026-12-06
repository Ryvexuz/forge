mod support;

use std::collections::BTreeSet;

use rigid_body::body::{BodyArena, BodyDesc, BodyId, BodyKindSpec, Shape, TransformedShape};
use rigid_body::broadphase::{SapBodyEntry, SapBroadphase};
use rigid_body::epa::epa_penetration;
use rigid_body::gjk::{GjkOutcome, GjkSimplex, gjk_distance_or_intersect, gjk_with_hint};
use rigid_body::{Aabb, PhysicsError, Quat, Transform, Vec3};

use support::reference::within_tolerance;
use support::{
    load_crate_settings, load_verified_fixture_bytes, parse_quat_csv, parse_sectioned_fixture,
    parse_vec3_csv,
};

fn brute_force_pairs(entries: &[SapBodyEntry]) -> Vec<(BodyId, BodyId)> {
    let mut out = Vec::new();
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            if entries[i].is_static && entries[j].is_static {
                continue;
            }
            if entries[i].aabb.overlaps(entries[j].aabb) {
                let pair = if entries[i].id <= entries[j].id {
                    (entries[i].id, entries[j].id)
                } else {
                    (entries[j].id, entries[i].id)
                };
                out.push(pair);
            }
        }
    }
    out.sort_unstable_by(|a, b| a.0.raw().cmp(&b.0.raw()).then_with(|| a.1.raw().cmp(&b.1.raw())));
    out.dedup();
    out
}

fn parse_bp_body(spec: &str, idx: u32, generation: u32) -> SapBodyEntry {
    let parts: Vec<&str> = spec.split(':').collect();
    assert_eq!(parts.len(), 3, "bad broadphase body spec '{spec}'");
    let is_static = match parts[0] {
        "static" => true,
        "dyn" => false,
        other => panic!("unknown body kind '{other}'"),
    };
    let pos = parse_vec3_csv(parts[1], "bp.pos").unwrap();
    let half = parse_vec3_csv(parts[2], "bp.half").unwrap();
    SapBodyEntry {
        id: BodyId::new(idx, generation),
        aabb: Aabb::from_center_half_extents(pos, half),
        is_static,
    }
}

fn assert_canonical_unique_pairs(pairs: &[(BodyId, BodyId)], expected: &[(BodyId, BodyId)], ctx: &str) {
    for (idx, &(a, b)) in pairs.iter().enumerate() {
        assert!(a < b, "{ctx}: pair {idx} not canonically ordered ({a:?}, {b:?})");
        if idx > 0 {
            let prev = pairs[idx - 1];
            assert!(
                (prev.0.raw(), prev.1.raw()) < (a.raw(), b.raw()),
                "{ctx}: pairs not strictly sorted/unique at {idx}"
            );
        }
    }
    let got_set: BTreeSet<(u64, u64)> = pairs.iter().map(|&(a, b)| (a.raw(), b.raw())).collect();
    for &(ea, eb) in expected {
        assert!(
            got_set.contains(&(ea.raw(), eb.raw())),
            "{ctx}: missing expected pair (0x{:x}, 0x{:x})",
            ea.raw(),
            eb.raw()
        );
    }
    assert_eq!(pairs, expected, "{ctx}: pair list mismatch");
}

#[test]
fn broadphase_matches_bruteforce() {
    let (crate_root, settings) = load_crate_settings();
    let bytes = load_verified_fixture_bytes(&crate_root, &settings, "broadphase.cases").unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let fixture = parse_sectioned_fixture(text, settings.rigid31_max_bodies).unwrap();

    let mut total_cases = 0usize;
    for (sec_name, map) in &fixture.sections {
        if !sec_name.starts_with("case:") {
            continue;
        }
        total_cases += 1;

        let mut arena = BodyArena::new(settings.rigid31_max_bodies);
        let mut sap = SapBroadphase::new(
            settings.rigid31_max_bodies,
            settings.rigid31_max_pairs,
            settings.rigid31_coord_abs_max,
        );

        let mut body_ids = Vec::new();
        for (idx, bspec) in map.get("bodies").unwrap().split(';').enumerate() {
            let entry = parse_bp_body(bspec, idx as u32, 1);
            let half = entry.aabb.half_extents();
            let pos = entry.aabb.center();
            let desc = if entry.is_static {
                BodyDesc::static_box(half, pos)
            } else {
                BodyDesc::dynamic_box(1.0, half, pos)
            };
            let id = arena.insert(&desc, &settings).unwrap();
            body_ids.push(Some(id));
        }

        // Initial query before any removal
        let init_entries: Vec<SapBodyEntry> = arena
            .iter()
            .map(|b| SapBodyEntry {
                id: b.id,
                aabb: b.world_aabb(settings.rigid31_coord_abs_max),
                is_static: b.kind.is_static(),
            })
            .collect();
        let init_sap = sap.query_arena(&arena).unwrap().to_vec();
        let init_bf = brute_force_pairs(&init_entries);
        assert_canonical_unique_pairs(&init_sap, &init_bf, sec_name);

        let rem_str = map.get("remove").unwrap();
        if rem_str != "none" {
            for idx_str in rem_str.split(',') {
                let idx: usize = idx_str.parse().unwrap();
                let dead_id = body_ids[idx].take().unwrap();
                arena.remove(dead_id).unwrap();
                assert!(matches!(
                    arena.get(dead_id),
                    Err(PhysicsError::StaleHandle { .. })
                ));
            }
        }

        let reins_str = map.get("reinsert").unwrap();
        if reins_str != "none" {
            for rspec in reins_str.split(';') {
                let entry = parse_bp_body(rspec, 0, 1);
                let half = entry.aabb.half_extents();
                let pos = entry.aabb.center();
                let desc = if entry.is_static {
                    BodyDesc::static_box(half, pos)
                } else {
                    BodyDesc::dynamic_box(1.0, half, pos)
                };
                let new_id = arena.insert(&desc, &settings).unwrap();
                body_ids.push(Some(new_id));
            }
        }

        let final_entries: Vec<SapBodyEntry> = arena
            .iter()
            .map(|b| SapBodyEntry {
                id: b.id,
                aabb: b.world_aabb(settings.rigid31_coord_abs_max),
                is_static: b.kind.is_static(),
            })
            .collect();
        let sap_pairs = sap.query_arena(&arena).unwrap().to_vec();
        let bf_pairs = brute_force_pairs(&final_entries);
        assert_canonical_unique_pairs(&sap_pairs, &bf_pairs, sec_name);

        let exp_str = map.get("expected_pairs").unwrap();
        let mut expected_from_fixture = Vec::new();
        if exp_str != "none" {
            for pair_tok in exp_str.split(';') {
                let (sa, sb) = pair_tok.split_once('-').unwrap();
                let ia: usize = sa.parse().unwrap();
                let ib: usize = sb.parse().unwrap();
                let ida = body_ids[ia].unwrap();
                let idb = body_ids[ib].unwrap();
                let p = if ida <= idb { (ida, idb) } else { (idb, ida) };
                expected_from_fixture.push(p);
            }
            expected_from_fixture.sort_unstable_by(|a, b| {
                a.0.raw().cmp(&b.0.raw()).then_with(|| a.1.raw().cmp(&b.1.raw()))
            });
        }
        assert_eq!(sap_pairs, expected_from_fixture, "{sec_name}: expected_pairs mismatch");
    }

    // Seeded property test across 10 seeds x 120 bodies with motion, removals, and negative coordinates
    let mut sap = SapBroadphase::new(
        settings.rigid31_max_bodies,
        settings.rigid31_max_pairs,
        settings.rigid31_coord_abs_max,
    );
    let mut seed: u64 = 0x5EED_3105_2026_1121;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let mut seeded_checks = 0usize;
    for _round in 0..10 {
        let mut arena = BodyArena::new(settings.rigid31_max_bodies);
        let mut ids = Vec::new();
        for i in 0..120 {
            let x = ((next_u64() % 2000) as f64 - 1000.0) * 0.05;
            let y = ((next_u64() % 2000) as f64 - 1000.0) * 0.05;
            let z = ((next_u64() % 2000) as f64 - 1000.0) * 0.05;
            let hx = 0.25 + ((next_u64() % 100) as f64) * 0.02;
            let hy = 0.25 + ((next_u64() % 100) as f64) * 0.02;
            let hz = 0.25 + ((next_u64() % 100) as f64) * 0.02;
            let desc = if i % 7 == 0 {
                BodyDesc::static_box(Vec3::new(hx, hy, hz), Vec3::new(x, y, z))
            } else {
                BodyDesc::dynamic_box(1.0, Vec3::new(hx, hy, hz), Vec3::new(x, y, z))
            };
            ids.push(arena.insert(&desc, &settings).unwrap());
        }
        for step in 0..5 {
            if step == 2 {
                for dead in ids.drain(0..20) {
                    arena.remove(dead).unwrap();
                }
                for _ in 0..15 {
                    let x = ((next_u64() % 400) as f64 - 200.0) * 0.1;
                    let desc = BodyDesc::dynamic_box(1.0, Vec3::splat(1.0), Vec3::new(x, 0.0, 0.0));
                    ids.push(arena.insert(&desc, &settings).unwrap());
                }
            } else {
                for body in arena.iter_mut() {
                    if body.kind.is_dynamic() {
                        body.position.x += ((next_u64() % 21) as f64 - 10.0) * 0.05;
                        body.position.y += ((next_u64() % 21) as f64 - 10.0) * 0.05;
                    }
                }
            }
            let entries: Vec<SapBodyEntry> = arena
                .iter()
                .map(|b| SapBodyEntry {
                    id: b.id,
                    aabb: b.world_aabb(settings.rigid31_coord_abs_max),
                    is_static: b.kind.is_static(),
                })
                .collect();
            let got = sap.query_arena(&arena).unwrap();
            let bf = brute_force_pairs(&entries);
            assert_canonical_unique_pairs(got, &bf, "seeded_property");
            seeded_checks += 1;
        }
    }

    // Also verify 1000-box stack column broadphase pair count (plane-box0 + 999 box-box = 1000)
    let mut stack_arena = BodyArena::new(settings.rigid31_max_bodies);
    stack_arena
        .insert(&BodyDesc::static_plane(Vec3::Y, 0.0), &settings)
        .unwrap();
    for i in 0..settings.rigid31_box_count {
        stack_arena
            .insert(
                &BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 0.5 + i as f64, 0.0)),
                &settings,
            )
            .unwrap();
    }
    let mut stack_sap = SapBroadphase::new(
        settings.rigid31_max_bodies,
        settings.rigid31_max_pairs,
        settings.rigid31_coord_abs_max,
    );
    let stack_pairs = stack_sap.query_arena(&stack_arena).unwrap();
    assert_eq!(stack_pairs.len(), settings.rigid31_box_count);

    println!(
        "r5 broadphase_matches_bruteforce: fixture_cases={total_cases} seeded_sweeps={seeded_checks} stack1000_pairs={}",
        stack_pairs.len()
    );
}

fn parse_convex_shape(spec: &str) -> Shape {
    if let Some(rest) = spec.strip_prefix("box:") {
        Shape::Box {
            half_extents: parse_vec3_csv(rest, "box.half_extents").unwrap(),
        }
    } else if let Some(rest) = spec.strip_prefix("tetra:") {
        let pts: Vec<&str> = rest.split(';').collect();
        assert_eq!(pts.len(), 4);
        Shape::Tetrahedron {
            vertices: [
                parse_vec3_csv(pts[0], "tetra.v0").unwrap(),
                parse_vec3_csv(pts[1], "tetra.v1").unwrap(),
                parse_vec3_csv(pts[2], "tetra.v2").unwrap(),
                parse_vec3_csv(pts[3], "tetra.v3").unwrap(),
            ],
        }
    } else {
        panic!("unknown shape spec '{spec}'");
    }
}

#[test]
fn gjk_matches_reference() {
    let (crate_root, settings) = load_crate_settings();
    let bytes = load_verified_fixture_bytes(&crate_root, &settings, "convex.ref").unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let fixture = parse_sectioned_fixture(text, settings.rigid31_max_bodies).unwrap();

    let atol = settings.rigid31_numeric_absolute_tolerance;
    let rtol = settings.rigid31_numeric_relative_tolerance;
    let mut checked = 0usize;

    for (sec_name, map) in &fixture.sections {
        if !sec_name.starts_with("case:") {
            continue;
        }
        let class = map.get("expected_class").unwrap().as_str();
        if class == "degenerate_epa" {
            continue;
        }

        let shape_a = parse_convex_shape(map.get("shape_a").unwrap());
        let pos_a = parse_vec3_csv(map.get("pos_a").unwrap(), "pos_a").unwrap();
        let quat_a = parse_quat_csv(map.get("quat_a").unwrap(), "quat_a").unwrap();
        let shape_b = parse_convex_shape(map.get("shape_b").unwrap());
        let pos_b = parse_vec3_csv(map.get("pos_b").unwrap(), "pos_b").unwrap();
        let quat_b = parse_quat_csv(map.get("quat_b").unwrap(), "quat_b").unwrap();

        let ta = TransformedShape::new(&shape_a, Transform::new(pos_a, quat_a));
        let tb = TransformedShape::new(&shape_b, Transform::new(pos_b, quat_b));

        let outcome = gjk_distance_or_intersect(
            &ta,
            &tb,
            settings.rigid31_numeric_absolute_tolerance,
            settings.rigid31_max_gjk_iterations,
        )
        .unwrap_or_else(|e| panic!("{sec_name}: GJK failed: {e}"));

        match class {
            "separated" => {
                let exp_dist: f64 = map.get("expected_distance").unwrap().parse().unwrap();
                let exp_n = parse_vec3_csv(map.get("expected_normal").unwrap(), "exp_n").unwrap();
                match outcome {
                    GjkOutcome::Separated {
                        distance,
                        closest_a,
                        closest_b,
                        normal,
                    } => {
                        assert!(
                            within_tolerance(distance, exp_dist, atol, rtol),
                            "{sec_name}: distance {distance} != {exp_dist}"
                        );
                        assert!(
                            within_tolerance((closest_b - closest_a).norm(), exp_dist, atol, rtol),
                            "{sec_name}: witness distance mismatch"
                        );
                        assert!(
                            (normal - exp_n).norm() <= 1e-9,
                            "{sec_name}: normal {normal:?} != {exp_n:?}"
                        );
                    }
                    other => panic!("{sec_name}: expected Separated, got {other:?}"),
                }
            }
            "touching" => {
                assert!(
                    matches!(outcome, GjkOutcome::Touching { .. }),
                    "{sec_name}: expected Touching, got {outcome:?}"
                );
            }
            "overlapping" => {
                assert!(
                    matches!(outcome, GjkOutcome::Intersecting { .. }),
                    "{sec_name}: expected Intersecting, got {outcome:?}"
                );
            }
            other => panic!("unexpected class '{other}'"),
        }
        checked += 1;
    }

    // General ConvexHull support check (octahedron vs box)
    let octa = Shape::ConvexHull {
        vertices: vec![
            Vec3::X,
            -Vec3::X,
            Vec3::Y,
            -Vec3::Y,
            Vec3::Z,
            -Vec3::Z,
        ],
    };
    let box_b = Shape::Box {
        half_extents: Vec3::splat(0.5),
    };
    let ta = TransformedShape::new(&octa, Transform::IDENTITY);
    let tb = TransformedShape::new(&box_b, Transform::new(Vec3::new(3.5, 0.0, 0.0), Quat::IDENTITY));
    match gjk_distance_or_intersect(&ta, &tb, atol, settings.rigid31_max_gjk_iterations).unwrap() {
        GjkOutcome::Separated { distance, .. } => {
            assert!(within_tolerance(distance, 2.0, atol, rtol));
        }
        other => panic!("octahedron GJK expected Separated(2.0), got {other:?}"),
    }

    // Iteration exhaustion named error
    let box_a = Shape::Box {
        half_extents: Vec3::ONE,
    };
    let box_rot = Shape::Box {
        half_extents: Vec3::ONE,
    };
    let t_a = TransformedShape::new(&box_a, Transform::IDENTITY);
    let t_b = TransformedShape::new(
        &box_rot,
        Transform::new(Vec3::new(5.0, 6.0, 0.0), Quat::new(0.8, 0.0, 0.0, 0.6)),
    );
    let exhaust = gjk_with_hint(&t_a, &t_b, Some(Vec3::Z), atol, 1);
    assert!(matches!(
        exhaust,
        Err(PhysicsError::GjkNonConvergence { iterations: 1 })
    ));

    println!("r6 gjk_matches_reference: checked_cases={checked} hull_ok=true exhaustion_error=GjkNonConvergence");
}

#[test]
fn epa_matches_reference() {
    let (crate_root, settings) = load_crate_settings();
    let bytes = load_verified_fixture_bytes(&crate_root, &settings, "convex.ref").unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let fixture = parse_sectioned_fixture(text, settings.rigid31_max_bodies).unwrap();

    let atol = settings.rigid31_numeric_absolute_tolerance;
    let rtol = settings.rigid31_numeric_relative_tolerance;
    let mut checked = 0usize;

    for (sec_name, map) in &fixture.sections {
        if !sec_name.starts_with("case:") {
            continue;
        }
        let class = map.get("expected_class").unwrap().as_str();
        let shape_a = parse_convex_shape(map.get("shape_a").unwrap());
        let pos_a = parse_vec3_csv(map.get("pos_a").unwrap(), "pos_a").unwrap();
        let quat_a = parse_quat_csv(map.get("quat_a").unwrap(), "quat_a").unwrap();
        let shape_b = parse_convex_shape(map.get("shape_b").unwrap());
        let pos_b = parse_vec3_csv(map.get("pos_b").unwrap(), "pos_b").unwrap();
        let quat_b = parse_quat_csv(map.get("quat_b").unwrap(), "quat_b").unwrap();

        if class == "degenerate_epa" {
            // 1. Validation layer rejects degenerate coplanar tetrahedron
            let bad_desc = BodyDesc {
                kind: BodyKindSpec::Dynamic {
                    mass: 1.0,
                    inertia_local: None,
                },
                shape: shape_a.clone(),
                position: pos_a,
                orientation: quat_a,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
                restitution: 0.0,
                friction: 0.5,
                active: true,
            };
            assert!(matches!(
                bad_desc.validate_to_body(BodyId::new(0, 1), &settings),
                Err(PhysicsError::InvalidBody { .. })
            ));

            // 2. Direct EPA on coplanar zero-volume Minkowski difference fails with EpaFailure
            let flat_ta = TransformedShape::new(&shape_a, Transform::new(pos_a, quat_a));
            let flat_tb = TransformedShape::new(&shape_a, Transform::new(Vec3::new(0.25, 0.25, 0.0), Quat::IDENTITY));
            let empty_simplex = GjkSimplex::empty();
            assert!(matches!(
                epa_penetration(
                    &flat_ta,
                    &flat_tb,
                    &empty_simplex,
                    settings.rigid31_max_epa_iterations,
                    settings.rigid31_max_epa_faces
                ),
                Err(PhysicsError::EpaFailure { .. })
            ));
            checked += 1;
            continue;
        }

        if class != "overlapping" {
            continue;
        }

        let ta = TransformedShape::new(&shape_a, Transform::new(pos_a, quat_a));
        let tb = TransformedShape::new(&shape_b, Transform::new(pos_b, quat_b));

        let GjkOutcome::Intersecting { simplex } = gjk_distance_or_intersect(
            &ta,
            &tb,
            atol,
            settings.rigid31_max_gjk_iterations,
        )
        .unwrap() else {
            panic!("{sec_name}: expected GJK Intersecting before EPA");
        };

        let contact = epa_penetration(
            &ta,
            &tb,
            &simplex,
            settings.rigid31_max_epa_iterations,
            settings.rigid31_max_epa_faces,
        )
        .unwrap_or_else(|e| panic!("{sec_name}: EPA failed: {e}"));

        let exp_depth: f64 = map.get("expected_depth").unwrap().parse().unwrap();
        let symmetric = map.get("symmetric").unwrap() == "true";
        let valid_normals: Vec<Vec3> = map
            .get("expected_normal")
            .unwrap()
            .split(';')
            .map(|s| parse_vec3_csv(s, "exp_normal").unwrap())
            .collect();

        assert!(
            within_tolerance(contact.depth, exp_depth, atol, rtol),
            "{sec_name}: EPA depth {} != {exp_depth}",
            contact.depth
        );
        assert!(
            (contact.normal.norm() - 1.0).abs() <= 1e-12,
            "{sec_name}: EPA normal not unit length"
        );
        let matches_valid_normal = valid_normals
            .iter()
            .any(|&n| (contact.normal - n).norm() <= 1e-9);
        assert!(
            matches_valid_normal,
            "{sec_name}: EPA normal {:?} did not match expected {:?} (symmetric={symmetric})",
            contact.normal,
            valid_normals
        );
        let witness_vec = contact.point_a - contact.point_b;
        assert!(
            within_tolerance(witness_vec.dot(contact.normal), contact.depth, 1e-9, 1e-9),
            "{sec_name}: witness points {:?} inconsistent with depth {}",
            witness_vec,
            contact.depth
        );

        checked += 1;
    }

    println!("r7 epa_matches_reference: checked_cases={checked} degeneracy_error=EpaFailure");
}
