//! GAP18-02: full entity replication codec, 8-way smoothed NavGrid, and input replay tape.

use asset_db::{AssetId, fnv1a_64};
use game_runtime::play::PlayableGame;
use game_runtime::replication::{DELTA_MAGIC, NAV_COST_CARDINAL, NAV_COST_DIAGONAL};
use game_runtime::win32_game::InputState;
use game_runtime::{
    FullStateDelta, GameRuntime, InputTape, NavGrid, RuntimeEntity, playable_game_checksum,
};

fn assert_same_runtime(a: &GameRuntime, b: &GameRuntime) {
    assert_eq!(a.tick, b.tick);
    assert_eq!(a.entities, b.entities);
    assert_eq!(a.state_checksum(), b.state_checksum());
}

/// Spawning on a clone reveals the private `next_id` without mutating the original.
fn next_spawn_id(rt: &GameRuntime) -> u64 {
    rt.clone()
        .spawn_entity("probe", [0.0; 3], [0.0; 3], 1.0, 0.5, None)
}

fn reseal(mut payload: Vec<u8>) -> Vec<u8> {
    let sum = fnv1a_64(&payload);
    payload.extend_from_slice(&sum.to_le_bytes());
    payload
}

#[test]
fn multi_step_spawn_move_despawn_replicates_exactly_over_the_wire() {
    let mut server = GameRuntime::default();
    let mut client = GameRuntime::default();
    server.spawn_entity("crate", [0.0, 5.0, 0.0], [1.0, 0.0, 0.0], 2.0, 0.4, None);
    server.spawn_entity(
        "barrel",
        [3.0, 1.0, 2.0],
        [0.0, 2.0, -1.0],
        5.0,
        0.2,
        Some(AssetId(42)),
    );
    server.spawn_entity("anchor", [9.0, 0.0, 9.0], [0.0; 3], 2.0e6, 0.0, None);

    let mut baseline = client.clone();
    let mut spawned_total = 3;
    let mut despawned_total = 0;
    for step in 0..12_u64 {
        server.step_fixed(1.0 / 60.0);
        if step % 3 == 0 {
            server.spawn_entity(
                format!("drop-{step}"),
                [step as f64, 4.0, 0.5],
                [0.0, -1.0, 0.25],
                1.5,
                0.6,
                Some(AssetId(100 + step)),
            );
            spawned_total += 1;
        }
        if step % 4 == 2 {
            let victim = *server.entities.keys().next().expect("entities left");
            let removed = server.despawn_entity(victim).expect("victim exists");
            assert_eq!(removed.id, victim);
            assert!(server.despawn_entity(victim).is_none());
            despawned_total += 1;
        }

        let delta = server.diff_full_delta(&baseline);
        assert_eq!(delta.base_tick, baseline.tick);
        assert_eq!(delta.tick, server.tick);
        assert_eq!(delta.target_checksum, server.state_checksum());
        assert!(delta.spawns.windows(2).all(|w| w[0].id < w[1].id));
        assert!(delta.updates.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(delta.despawns.windows(2).all(|w| w[0] < w[1]));

        let wire = delta.encode_bytes().expect("encode");
        assert_eq!(&wire[..DELTA_MAGIC.len()], DELTA_MAGIC);
        let decoded = FullStateDelta::decode_bytes(&wire).expect("decode");
        assert_eq!(decoded, delta);

        client.apply_full_delta(&decoded).expect("apply");
        assert_same_runtime(&client, &server);
        assert_eq!(next_spawn_id(&client), next_spawn_id(&server));
        baseline = server.clone();
    }
    assert_eq!(spawned_total, 7);
    assert_eq!(despawned_total, 3);
    assert_eq!(server.entities.len(), 4);

    // A delta from an empty baseline rebuilds a fresh client completely.
    let mut late = GameRuntime::default();
    let full = server.diff_full_delta(&GameRuntime::default());
    assert_eq!(full.spawns.len(), server.entities.len());
    assert!(full.updates.is_empty() && full.despawns.is_empty());
    late.apply_full_delta(&full).expect("late join");
    assert_same_runtime(&late, &server);
    assert_eq!(next_spawn_id(&late), next_spawn_id(&server));
}

#[test]
fn non_kinematic_change_replicates_as_replacement() {
    let mut server = GameRuntime::default();
    let id = server.spawn_entity(
        "bolt",
        [1.0, 2.0, 3.0],
        [0.0; 3],
        1.0,
        0.5,
        Some(AssetId(7)),
    );
    let baseline = server.clone();
    let mut client = server.clone();
    server.entities.get_mut(&id).unwrap().asset_version = 2;
    server.entities.get_mut(&id).unwrap().mass_kg = 3.25;

    let delta = server.diff_full_delta(&baseline);
    assert_eq!(delta.despawns, vec![id]);
    assert_eq!(delta.spawns.len(), 1);
    assert!(delta.updates.is_empty());
    client.apply_full_delta(&delta).expect("apply replacement");
    assert_eq!(client.entities[&id].asset_version, 2);
    assert_eq!(client.entities[&id].mass_kg, 3.25);
    assert_same_runtime(&client, &server);
}

fn seeded_pair() -> (GameRuntime, GameRuntime) {
    let mut server = GameRuntime::default();
    for i in 0..4 {
        server.spawn_entity(
            format!("e{i}"),
            [i as f64, 3.0, 0.0],
            [0.5, 0.0, 0.0],
            1.0,
            0.5,
            None,
        );
    }
    let client = server.clone();
    server.step_fixed(0.02);
    let first = *server.entities.keys().next().unwrap();
    server.despawn_entity(first);
    server.spawn_entity("late", [7.0, 7.0, 7.0], [0.0; 3], 1.0, 0.5, None);
    (server, client)
}

fn assert_rolled_back(client: &GameRuntime, before: &GameRuntime) {
    assert_same_runtime(client, before);
    assert_eq!(next_spawn_id(client), next_spawn_id(before));
}

#[test]
fn checksum_mismatch_rolls_back_atomically() {
    let (server, mut client) = seeded_pair();
    let before = client.clone();
    let mut delta = server.diff_full_delta(&before);
    assert!(!delta.spawns.is_empty() && !delta.despawns.is_empty() && !delta.updates.is_empty());
    delta.target_checksum ^= 1;
    let err = client.apply_full_delta(&delta).unwrap_err();
    assert!(err.contains("checksum mismatch"), "{err}");
    assert_rolled_back(&client, &before);

    // A wrong kinematic value is caught by the target checksum as well.
    let mut skewed = server.diff_full_delta(&before);
    skewed.updates[0].1[0] += 0.5;
    assert!(client.apply_full_delta(&skewed).is_err());
    assert_rolled_back(&client, &before);

    // The untouched delta still applies cleanly afterwards.
    client
        .apply_full_delta(&server.diff_full_delta(&before))
        .unwrap();
    assert_same_runtime(&client, &server);
}

#[test]
fn nan_and_inf_injection_is_rejected_without_side_effects() {
    let (server, mut client) = seeded_pair();
    let before = client.clone();
    let good = server.diff_full_delta(&before);

    let mut nan_update = good.clone();
    nan_update.updates[0].2[1] = f64::NAN;
    let err = client.apply_full_delta(&nan_update).unwrap_err();
    assert!(err.contains("non-finite"), "{err}");
    assert!(nan_update.encode_bytes().is_err());
    assert_rolled_back(&client, &before);

    let mut inf_spawn = good.clone();
    inf_spawn.spawns[0].pos[2] = f64::INFINITY;
    assert!(client.apply_full_delta(&inf_spawn).is_err());
    assert_rolled_back(&client, &before);
}

#[test]
fn partial_application_failures_roll_back() {
    let (server, mut client) = seeded_pair();
    let before = client.clone();
    let good = server.diff_full_delta(&before);

    // The valid despawn and spawns run before the unknown despawn fails, so a
    // rollback must restore them.
    let mut unknown_despawn = good.clone();
    unknown_despawn.despawns.push(9_999);
    assert!(
        client
            .apply_full_delta(&unknown_despawn)
            .unwrap_err()
            .contains("unknown")
    );
    assert_rolled_back(&client, &before);

    let mut unknown_update = good.clone();
    unknown_update.updates.push((8_888, [0.0; 3], [0.0; 3]));
    assert!(client.apply_full_delta(&unknown_update).is_err());
    assert_rolled_back(&client, &before);

    // Without updates the delta validates; the spawn onto a live ID then fails after
    // the despawn has already run.
    let mut existing_spawn = good.clone();
    existing_spawn.updates.clear();
    let mut clash = existing_spawn.spawns[0].clone();
    clash.id = *before.entities.keys().last().unwrap();
    existing_spawn.spawns.insert(0, clash);
    existing_spawn.validate().expect("structurally valid");
    let err = client.apply_full_delta(&existing_spawn).unwrap_err();
    assert!(err.contains("spawn of existing"), "{err}");
    assert_rolled_back(&client, &before);

    let mut dup = good.clone();
    dup.despawns.push(dup.despawns[0]);
    assert!(
        client
            .apply_full_delta(&dup)
            .unwrap_err()
            .contains("duplicate")
    );
    assert_rolled_back(&client, &before);

    let mut wrong_base = good.clone();
    wrong_base.base_tick += 1;
    assert!(
        client
            .apply_full_delta(&wrong_base)
            .unwrap_err()
            .contains("base tick")
    );
    assert_rolled_back(&client, &before);
}

#[test]
fn wire_codec_rejects_every_bit_flip_and_truncation() {
    let (server, client) = seeded_pair();
    let delta = server.diff_full_delta(&client);
    let wire = delta.encode_bytes().unwrap();
    assert_eq!(FullStateDelta::decode_bytes(&wire).unwrap(), delta);

    for i in 0..wire.len() {
        for bit in [0, 3, 7] {
            let mut bad = wire.clone();
            bad[i] ^= 1 << bit;
            assert!(
                FullStateDelta::decode_bytes(&bad).is_err(),
                "flip byte {i} bit {bit} accepted"
            );
        }
    }
    for len in 0..wire.len() {
        assert!(
            FullStateDelta::decode_bytes(&wire[..len]).is_err(),
            "truncation {len}"
        );
    }
    let mut extended = wire.clone();
    extended.push(0);
    assert!(FullStateDelta::decode_bytes(&extended).is_err());
}

#[test]
fn wire_codec_fails_closed_on_resealed_malformed_payloads() {
    let header = |payload: &mut Vec<u8>| {
        payload.extend_from_slice(DELTA_MAGIC);
        for v in [3_u64, 4, 0xdead_beef] {
            payload.extend_from_slice(&v.to_le_bytes());
        }
    };

    // Unknown record tag, with a correct checksum.
    let mut p = Vec::new();
    header(&mut p);
    p.push(9);
    p.push(0);
    let err = FullStateDelta::decode_bytes(&reseal(p)).unwrap_err();
    assert!(err.contains("unknown delta tag"), "{err}");

    // NaN position in an update record, with a correct checksum.
    let mut p = Vec::new();
    header(&mut p);
    p.push(2);
    p.extend_from_slice(&5_u64.to_le_bytes());
    for v in [f64::NAN, 0.0, 0.0, 0.0, 0.0, 0.0] {
        p.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    p.push(0);
    let err = FullStateDelta::decode_bytes(&reseal(p)).unwrap_err();
    assert!(err.contains("non-finite"), "{err}");

    // Missing end tag.
    let mut p = Vec::new();
    header(&mut p);
    assert!(FullStateDelta::decode_bytes(&reseal(p)).is_err());

    // Bad magic.
    let mut p = Vec::new();
    header(&mut p);
    p[8] = b'2';
    p.push(0);
    assert!(
        FullStateDelta::decode_bytes(&reseal(p))
            .unwrap_err()
            .contains("magic")
    );

    // A well-formed empty delta decodes.
    let mut p = Vec::new();
    header(&mut p);
    p.push(0);
    let empty = FullStateDelta::decode_bytes(&reseal(p)).unwrap();
    assert_eq!(
        (empty.base_tick, empty.tick, empty.target_checksum),
        (3, 4, 0xdead_beef)
    );
}

#[test]
fn spawn_records_round_trip_all_fields() {
    let ent = RuntimeEntity {
        id: 77,
        name: "ünïcode crate".into(),
        pos: [-0.0, 1.0e-300, 123.456],
        vel: [f64::MIN_POSITIVE, -2.5, 1.0e12],
        mass_kg: 0.0005,
        restitution: 0.75,
        asset_id: Some(AssetId(u64::MAX)),
        asset_version: 9,
        asset_hash: 0x0123_4567_89ab_cdef,
    };
    let delta = FullStateDelta {
        base_tick: 10,
        tick: 11,
        spawns: vec![ent],
        updates: vec![(3, [1.0, 2.0, 3.0], [4.0, 5.0, 6.0])],
        despawns: vec![1, 2],
        target_checksum: 99,
    };
    let back = FullStateDelta::decode_bytes(&delta.encode_bytes().unwrap()).unwrap();
    assert_eq!(back, delta);
    assert_eq!(back.spawns[0].pos[0].to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn navgrid_world_cell_round_trip() {
    let nav = NavGrid::new(12, 7, 0.5);
    for r in 0..nav.rows {
        for c in 0..nav.cols {
            let w = nav.cell_to_world((c, r)).unwrap();
            assert_eq!(w, [(c as f64 + 0.5) * 0.5, (r as f64 + 0.5) * 0.5]);
            assert_eq!(nav.world_to_cell(w), Some((c, r)));
            // Points just inside the cell's corners map back to it.
            let lo = [c as f64 * 0.5 + 1e-9, r as f64 * 0.5 + 1e-9];
            let hi = [(c + 1) as f64 * 0.5 - 1e-9, (r + 1) as f64 * 0.5 - 1e-9];
            assert_eq!(nav.world_to_cell(lo), Some((c, r)));
            assert_eq!(nav.world_to_cell(hi), Some((c, r)));
        }
    }
    assert_eq!(nav.world_to_cell([0.0, 0.0]), Some((0, 0)));
    assert_eq!(nav.world_to_cell([6.0, 0.0]), None);
    assert_eq!(nav.world_to_cell([0.0, 3.5]), None);
    assert_eq!(nav.world_to_cell([-1e-9, 1.0]), None);
    assert_eq!(nav.world_to_cell([f64::NAN, 1.0]), None);
    assert_eq!(nav.cell_to_world((12, 0)), None);
    assert_eq!(nav.cell_to_world((0, 7)), None);
    assert_eq!(NavGrid::new(4, 4, 0.0).world_to_cell([1.0, 1.0]), None);
}

fn assert_valid_8way(
    nav: &NavGrid,
    path: &[(usize, usize)],
    start: (usize, usize),
    goal: (usize, usize),
) {
    assert_eq!(path.first(), Some(&start));
    assert_eq!(path.last(), Some(&goal));
    for &(c, r) in path {
        assert!(!nav.is_blocked(c, r), "path enters blocked cell ({c},{r})");
    }
    for w in path.windows(2) {
        let (a, b) = (w[0], w[1]);
        let dc = a.0.abs_diff(b.0);
        let dr = a.1.abs_diff(b.1);
        assert!(
            dc <= 1 && dr <= 1 && dc + dr > 0,
            "non-adjacent step {a:?}->{b:?}"
        );
        if dc == 1 && dr == 1 {
            assert!(!nav.is_blocked(b.0, a.1), "corner cut at {a:?}->{b:?}");
            assert!(!nav.is_blocked(a.0, b.1), "corner cut at {a:?}->{b:?}");
        }
    }
}

/// Reference Dijkstra over the same 8-way no-corner-cut move set.
fn reference_cost(nav: &NavGrid, start: (usize, usize), goal: (usize, usize)) -> Option<u64> {
    let n = nav.cols * nav.rows;
    let mut dist = vec![u64::MAX; n];
    let mut done = vec![false; n];
    dist[start.1 * nav.cols + start.0] = 0;
    loop {
        let (mut best, mut bi) = (u64::MAX, usize::MAX);
        for i in 0..n {
            if !done[i] && dist[i] < best {
                best = dist[i];
                bi = i;
            }
        }
        if bi == usize::MAX {
            return None;
        }
        let (c, r) = (bi % nav.cols, bi / nav.cols);
        if (c, r) == goal {
            return Some(best);
        }
        done[bi] = true;
        for dc in -1_isize..=1 {
            for dr in -1_isize..=1 {
                if dc == 0 && dr == 0 {
                    continue;
                }
                let (nc, nr) = (c as isize + dc, r as isize + dr);
                if nc < 0 || nr < 0 || nav.is_blocked(nc as usize, nr as usize) {
                    continue;
                }
                let diag = dc != 0 && dr != 0;
                if diag && (nav.is_blocked(nc as usize, r) || nav.is_blocked(c, nr as usize)) {
                    continue;
                }
                let ni = nr as usize * nav.cols + nc as usize;
                let nd = best + if diag { 14 } else { 10 };
                if nd < dist[ni] {
                    dist[ni] = nd;
                }
            }
        }
    }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

fn random_grid(seed: u64, cols: usize, rows: usize, density_pct: u64) -> NavGrid {
    let mut rng = Lcg(seed);
    let mut nav = NavGrid::new(cols, rows, 1.0);
    for r in 0..rows {
        for c in 0..cols {
            if rng.next() % 100 < density_pct {
                nav.set_blocked(c, r, true);
            }
        }
    }
    nav
}

#[test]
fn astar_8way_is_optimal_and_never_cuts_corners() {
    assert_eq!((NAV_COST_CARDINAL, NAV_COST_DIAGONAL), (10, 14));
    let open = NavGrid::new(10, 10, 1.0);
    let p = open.astar_path_8way((0, 0), (7, 3)).unwrap();
    assert_valid_8way(&open, &p, (0, 0), (7, 3));
    assert_eq!(NavGrid::path_cost_8way(&p), Some(3 * 14 + 4 * 10));
    assert_eq!(p.len(), 8);
    assert_eq!(open.astar_path_8way((4, 4), (4, 4)), Some(vec![(4, 4)]));

    // Deterministic: repeated queries return the identical path.
    assert_eq!(open.astar_path_8way((0, 0), (7, 3)), Some(p));

    // Diagonal barrier: the two orthogonal neighbors of the diagonal are blocked, so
    // (0,0)->(1,1) is unreachable without cutting the corner.
    let mut pinch = NavGrid::new(3, 3, 1.0);
    pinch.set_blocked(1, 0, true);
    pinch.set_blocked(0, 1, true);
    assert_eq!(pinch.astar_path_8way((0, 0), (1, 1)), None);
    assert_eq!(pinch.astar_path((0, 0), (1, 1)), None);

    // One blocked orthogonal neighbor still forbids the diagonal, so the path detours.
    let mut half = NavGrid::new(3, 3, 1.0);
    half.set_blocked(1, 0, true);
    let p = half.astar_path_8way((0, 0), (1, 1)).unwrap();
    assert_eq!(p, vec![(0, 0), (0, 1), (1, 1)]);
    assert_eq!(NavGrid::path_cost_8way(&p), Some(20));

    // A diagonal wall of blocked cells cannot be slipped through.
    let mut wall = NavGrid::new(6, 6, 1.0);
    for i in 0..6 {
        wall.set_blocked(i, 5 - i, true);
    }
    assert_eq!(wall.astar_path_8way((0, 0), (5, 5)), None);

    assert_eq!(wall.astar_path_8way((0, 5), (0, 0)), None);
    assert_eq!(open.astar_path_8way((0, 0), (10, 0)), None);

    // Matches a reference Dijkstra on random mazes.
    for seed in 1..40 {
        let nav = random_grid(seed, 14, 11, 28);
        let start = (0, 0);
        let goal = (13, 10);
        let mut nav = nav;
        nav.set_blocked(start.0, start.1, false);
        nav.set_blocked(goal.0, goal.1, false);
        let got = nav.astar_path_8way(start, goal);
        let want = reference_cost(&nav, start, goal);
        match (&got, want) {
            (Some(path), Some(cost)) => {
                assert_valid_8way(&nav, path, start, goal);
                assert_eq!(NavGrid::path_cost_8way(path), Some(cost), "seed {seed}");
            }
            (None, None) => {}
            _ => panic!("seed {seed}: astar {got:?} vs reference {want:?}"),
        }
    }
}

/// Samples the segment between two cell centers in exact rational arithmetic and
/// reports whether every sample lies in a free cell. A sample exactly on a grid line
/// checks both neighbors, and one exactly on a grid corner checks all four cells. The
/// sample count is a multiple of `2 * d` for every span `d <= 12`, so every grid-line
/// and corner crossing on these small grids is sampled exactly.
fn segment_clear_by_sampling(nav: &NavGrid, a: (usize, usize), b: (usize, usize)) -> bool {
    const STEPS: i64 = 2 * 27_720; // 27_720 = lcm(1..=12)
    let den = 2 * STEPS;
    let cells = |num: i64| -> Vec<usize> {
        let q = (num / den) as usize;
        if num % den == 0 && q > 0 {
            vec![q - 1, q]
        } else {
            vec![q]
        }
    };
    let (ac, ar) = (a.0 as i64, a.1 as i64);
    let (dc, dr) = (b.0 as i64 - ac, b.1 as i64 - ar);
    for i in 0..=STEPS {
        // Coordinate = num / den, with cell centers at (2k + 1) / 2.
        let x = (2 * ac + 1) * STEPS + 2 * dc * i;
        let y = (2 * ar + 1) * STEPS + 2 * dr * i;
        for &cx in &cells(x) {
            for &cy in &cells(y) {
                if nav.is_blocked(cx, cy) {
                    return false;
                }
            }
        }
    }
    true
}

#[test]
fn line_of_sight_is_supercover_and_strict_at_corners() {
    let open = NavGrid::new(8, 8, 1.0);
    assert!(open.has_line_of_sight((0, 0), (7, 7)));
    assert!(open.has_line_of_sight((7, 2), (0, 5)));
    assert!(open.has_line_of_sight((3, 3), (3, 3)));
    assert!(!open.has_line_of_sight((0, 0), (8, 0)));

    // The exact diagonal passes through the corner at (1,1), so blocking either cell
    // beside that corner breaks sight.
    let mut corner = NavGrid::new(3, 3, 1.0);
    corner.set_blocked(1, 0, true);
    assert!(!corner.has_line_of_sight((0, 0), (2, 2)));
    assert!(!corner.has_line_of_sight((2, 2), (0, 0)));

    // A shallow line grazes cells that a thin Bresenham line would skip.
    let mut graze = NavGrid::new(4, 2, 1.0);
    graze.set_blocked(1, 1, true);
    assert!(!graze.has_line_of_sight((0, 0), (3, 1)));
    assert!(!graze.has_line_of_sight((3, 1), (0, 0)));
    graze.set_blocked(1, 1, false);
    graze.set_blocked(2, 1, true);
    assert!(!graze.has_line_of_sight((0, 0), (3, 1)));
    graze.set_blocked(2, 1, false);
    graze.set_blocked(1, 0, true);
    assert!(!graze.has_line_of_sight((0, 0), (3, 1)));
    graze.set_blocked(1, 0, false);
    graze.set_blocked(2, 0, true);
    assert!(!graze.has_line_of_sight((0, 0), (3, 1)));

    // Agrees with dense sampling of the segment on random grids, in both directions.
    for seed in 100..112 {
        let nav = random_grid(seed, 9, 9, 18);
        for a in [(0, 0), (4, 1), (8, 3), (2, 7)] {
            for b in [(8, 8), (1, 6), (5, 0), (7, 4), (0, 8)] {
                let los = nav.has_line_of_sight(a, b);
                assert_eq!(los, nav.has_line_of_sight(b, a), "asymmetric {a:?} {b:?}");
                assert_eq!(
                    los,
                    segment_clear_by_sampling(&nav, a, b),
                    "seed {seed} {a:?}->{b:?}"
                );
            }
        }
    }
}

#[test]
fn smoothed_paths_keep_endpoints_and_line_of_sight() {
    let open = NavGrid::new(10, 10, 1.0);
    let raw = open.astar_path_8way((0, 0), (9, 4)).unwrap();
    assert_eq!(open.smooth_path(&raw), vec![(0, 0), (9, 4)]);

    let mut room = NavGrid::new(12, 12, 1.0);
    for r in 0..10 {
        room.set_blocked(5, r, true);
    }
    for r in 3..12 {
        room.set_blocked(8, r, true);
    }
    let raw = room.astar_path_8way((1, 1), (11, 11)).unwrap();
    let smooth = room.smooth_path(&raw);
    assert_eq!(smooth.first(), Some(&(1, 1)));
    assert_eq!(smooth.last(), Some(&(11, 11)));
    assert!(smooth.len() >= 3 && smooth.len() < raw.len(), "{smooth:?}");
    for w in smooth.windows(2) {
        assert!(room.has_line_of_sight(w[0], w[1]), "{:?}->{:?}", w[0], w[1]);
        assert!(segment_clear_by_sampling(&room, w[0], w[1]));
    }
    assert_eq!(room.smooth_path(&raw[..1]), raw[..1].to_vec());
    assert!(room.smooth_path(&[]).is_empty());

    for seed in 200..230 {
        let mut nav = random_grid(seed, 16, 16, 25);
        nav.set_blocked(0, 0, false);
        nav.set_blocked(15, 15, false);
        let Some(raw) = nav.astar_path_8way((0, 0), (15, 15)) else {
            continue;
        };
        for w in raw.windows(2) {
            assert!(nav.has_line_of_sight(w[0], w[1]));
        }
        let smooth = nav.smooth_path(&raw);
        assert_eq!((smooth[0], *smooth.last().unwrap()), ((0, 0), (15, 15)));
        assert!(smooth.len() <= raw.len());
        for w in smooth.windows(2) {
            assert!(nav.has_line_of_sight(w[0], w[1]), "seed {seed}");
        }
    }
}

#[test]
fn find_world_path_returns_smoothed_cell_centers() {
    let mut nav = NavGrid::new(10, 10, 2.0);
    for r in 0..8 {
        nav.set_blocked(4, r, true);
    }
    let path = nav.find_world_path([1.2, 1.7], [19.0, 3.0]).unwrap();
    assert_eq!(path.first(), Some(&[1.0, 1.0]));
    assert_eq!(path.last(), Some(&[19.0, 3.0]));
    let cells: Vec<_> = path
        .iter()
        .map(|&p| nav.world_to_cell(p).unwrap())
        .collect();
    for w in cells.windows(2) {
        assert!(nav.has_line_of_sight(w[0], w[1]));
    }
    assert!(path.len() >= 3, "must route around the wall: {path:?}");
    assert_eq!(nav.find_world_path([-1.0, 0.0], [3.0, 3.0]), None);
    assert_eq!(
        nav.find_world_path([9.0, 1.0], [3.0, 3.0]),
        None,
        "start in wall"
    );
}

fn scripted_inputs() -> Vec<InputState> {
    (0..90)
        .map(|i| InputState {
            forward: i % 30 < 22,
            left: (20..35).contains(&i),
            right: (50..60).contains(&i),
            sprint: i % 4 == 0,
            jump: i == 15 || i == 61,
            cam_left: (70..75).contains(&i),
            mouse_dx: if i % 9 == 0 { 3.5 } else { 0.0 },
            mouse_dy: if i % 13 == 0 { -1.25 } else { 0.0 },
            ..InputState::default()
        })
        .collect()
}

#[test]
fn input_tape_replays_deterministically_and_detects_tampering() {
    let dt = 1.0 / 60.0;
    let mut recorder = PlayableGame::from_level(None, false);
    let seed = playable_game_checksum(&recorder);
    let tape = InputTape::record(&mut recorder, dt, scripted_inputs()).expect("record");
    assert_eq!(tape.seed_checksum, seed);
    assert_ne!(
        tape.expected_final_checksum, seed,
        "inputs must change the state"
    );
    assert_eq!(
        playable_game_checksum(&recorder),
        tape.expected_final_checksum
    );

    let text = tape.encode_text().unwrap();
    assert!(text.starts_with("BSWTAPE1\n"));
    let decoded = InputTape::decode_text(&text).unwrap();
    assert_eq!(decoded, tape);

    let mut replica = PlayableGame::from_level(None, false);
    let final_sum = decoded.verify_on_game(&mut replica).expect("replay");
    assert_eq!(final_sum, tape.expected_final_checksum);
    assert_eq!(replica.player_pos, recorder.player_pos);
    assert_eq!(replica.world.entities, recorder.world.entities);

    // The recorder has already advanced, so its start state no longer matches the tape.
    assert!(tape.verify_on_game(&mut recorder).is_err());

    // Any edited character fails the trailing checksum.
    let frame_line = text.find("\nf=").unwrap() + 3;
    let mut chars: Vec<u8> = text.clone().into_bytes();
    chars[frame_line + 3] = if chars[frame_line + 3] == b'0' {
        b'1'
    } else {
        b'0'
    };
    let tampered = String::from_utf8(chars).unwrap();
    assert!(
        InputTape::decode_text(&tampered)
            .unwrap_err()
            .contains("checksum")
    );
    for cut in [0, 9, text.len() / 2, text.len() - 1] {
        assert!(InputTape::decode_text(&text[..cut]).is_err(), "cut {cut}");
    }

    // A forged tape (edited frame, recomputed checksum) decodes but replay detects the desync.
    let mut forged = tape.clone();
    forged.frames[40].forward = !forged.frames[40].forward;
    forged.frames[40].jump = true;
    let forged = InputTape::decode_text(&forged.encode_text().unwrap()).unwrap();
    let mut victim = PlayableGame::from_level(None, false);
    let err = forged.verify_on_game(&mut victim).unwrap_err();
    assert!(err.contains("desync"), "{err}");

    // Invalid tapes are refused up front.
    let mut bad_dt = tape.clone();
    bad_dt.dt = f32::NAN;
    assert!(bad_dt.encode_text().is_err());
    let mut fresh = PlayableGame::from_level(None, false);
    assert!(bad_dt.verify_on_game(&mut fresh).is_err());
    let mut bad_mouse = scripted_inputs();
    bad_mouse[3].mouse_dx = f32::INFINITY;
    assert!(InputTape::record(&mut fresh, dt, bad_mouse).is_err());
}
