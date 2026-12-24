use adaptive_geom::{BiomePropKind, SceneryPropKind, SourceMesh};
use game_runtime::play::{PlayableGame, builtin_campaign_levels};
use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel};

// Baseline source triangle counts recorded before W33-props (from W31-final-images HUD):
//   Stage 1 Alpine:   15,808
//   Stage 2 Forest:   20,272
//   Stage 3 Volcanic: 14,272
const BASELINE_STAGE_TRIS: [usize; 3] = [15_808, 20_272, 14_272];

#[test]
fn campaign_stages_respect_triangle_budget_and_preserve_colliders() {
    let levels = builtin_campaign_levels();
    assert_eq!(levels.len(), 3);

    let expected_prop_coords: [([f32; 2], f32); 6] = [
        ([-8.5, 9.5], 0.3),
        ([11.5, -6.5], 1.1),
        ([-15.0, -4.5], 2.0),
        ([8.5, 15.0], 0.8),
        ([-4.0, -16.0], 1.7),
        ([21.0, 6.0], 2.6),
    ];
    let expected_dims: [(BiomePropKind, f32, f32, usize); 3] = [
        (BiomePropKind::AlpinePine, 1.05, 6.5, 4),
        (BiomePropKind::RedwoodTrunkCanopy, 1.20, 12.5, 6),
        (BiomePropKind::BasaltPillar, 1.35, 4.2, 6),
    ];

    for (stage_idx, level) in levels.iter().enumerate() {
        let game = PlayableGame::from_level(Some(level), false);
        let (kind, radius, height, prop_count) = expected_dims[stage_idx];

        assert_eq!(
            game.props.len(),
            prop_count,
            "stage {} colliding prop count changed",
            stage_idx + 1
        );
        for (i, prop) in game.props.iter().enumerate() {
            let ([px, pz], yaw) = expected_prop_coords[i];
            assert_eq!(prop.kind, kind);
            assert!((prop.pos[0] - px).abs() < 1e-5);
            assert!((prop.pos[2] - pz).abs() < 1e-5);
            assert!((prop.yaw - yaw).abs() < 1e-5);
            assert!((prop.radius - radius).abs() < 1e-5);
            assert!((prop.height - height).abs() < 1e-5);
        }

        // Triangle budget: at or below 3x today's source triangle count.
        let budget = BASELINE_STAGE_TRIS[stage_idx] * 3;
        assert!(
            game.dag.source_tri_count <= budget,
            "stage {} ({:?}) exceeded 3x triangle budget: {} > {} (baseline {})",
            stage_idx + 1,
            level.biome,
            game.dag.source_tri_count,
            budget,
            BASELINE_STAGE_TRIS[stage_idx]
        );
        assert!(
            game.dag.source_tri_count > BASELINE_STAGE_TRIS[stage_idx],
            "stage {} ({:?}) expected richer scenery mesh detail than baseline {}",
            stage_idx + 1,
            level.biome,
            BASELINE_STAGE_TRIS[stage_idx]
        );

        // Determinism: building the same stage twice yields identical cluster counts and vertices.
        let repeat = PlayableGame::from_level(Some(level), false);
        assert_eq!(game.dag.source_tri_count, repeat.dag.source_tri_count);
        assert_eq!(game.dag.clusters.len(), repeat.dag.clusters.len());
    }
}

#[test]
fn visible_trunks_and_basalt_clusters_match_colliders() {
    // At player chest/torso height (0.5m..1.8m), the visible trunk / column cluster
    // radial extent should match the gameplay collider radius closely.
    let checks: [(SceneryPropKind, f32, f32, f32); 3] = [
        // Alpine conifer: trunk + lower bough skirt surrounds the 1.05m collider.
        (SceneryPropKind::AlpineConifer, 0.25, 2.25, 1.05),
        // Redwood: solid fluted trunk closely matches its 1.20m collider at chest height.
        (SceneryPropKind::RedwoodTall, 0.85, 1.40, 1.20),
        // Basalt cluster: interlocking hex columns span roughly the 1.35m collider.
        (SceneryPropKind::BasaltCluster, 1.00, 1.65, 1.35),
    ];

    for (kind, min_r, max_r, collider_r) in checks {
        for seed in [1_u64, 7, 42, 99, 256] {
            let mesh = SourceMesh::scenery_prop(kind, seed);
            let mut chest_max_r = 0.0_f32;
            for &[x, y, z] in &mesh.positions {
                if (0.5..=1.8).contains(&y) {
                    chest_max_r = chest_max_r.max(x.hypot(z));
                }
            }
            assert!(
                chest_max_r >= min_r && chest_max_r <= max_r,
                "{kind:?} seed={seed}: chest-height max radius {chest_max_r:.3}m out of [{min_r}, {max_r}] (collider={collider_r}m)"
            );
        }
    }
}

#[test]
fn props_ground_their_bases_on_sloped_terrain() {
    // Build a steeply sloped DEM (~30% grade rising along +X) for every biome and verify
    // that the placed prop clusters have base vertices grounded below the downhill slope
    // while rising well above the terrain surface.
    let dem_asc = "\
ncols 5
nrows 5
xllcorner 0.0
yllcorner 0.0
cellsize 24.0
NODATA_value -9999
0.0 10.0 20.0 30.0 40.0
0.0 10.0 20.0 30.0 40.0
0.0 10.0 20.0 30.0 40.0
0.0 10.0 20.0 30.0 40.0
0.0 10.0 20.0 30.0 40.0
";
    for biome in [LevelBiome::Alpine, LevelBiome::Forest, LevelBiome::Volcanic] {
        let mut lvl = PlayableLevel::from_esri_ascii_dem("slope_grounding", dem_asc, 96.0, 24.0)
            .expect("parse sloped DEM");
        lvl.biome = biome;
        lvl.player_spawn = [0.0, 0.0, 0.0];
        lvl.entities.push(LevelEntity {
            id: 10,
            name: "sloped_prop".to_string(),
            kind: LevelEntityKind::Prop,
            pos: [6.0, 0.0, -4.0],
            yaw: 0.7,
            speed: 0.0,
        });

        let game = PlayableGame::from_level(Some(&lvl), false);
        let center_ground = game.terrain_height_at(6.0, -4.0);
        // Downhill edge at -1.35m along -X is lower than center_ground on this ramp.
        let downhill_ground = game.terrain_height_at(6.0 - 1.35, -4.0);
        assert!(
            downhill_ground < center_ground - 0.25,
            "expected meaningful slope under prop: downhill={downhill_ground:.2} vs center={center_ground:.2}"
        );

        // Inspect decoded level-0 ClusterDag vertices near the prop's XZ column.
        let mut min_prop_y = f32::INFINITY;
        let mut max_prop_y = f32::NEG_INFINITY;
        for &cid in &game.dag.levels[0].cluster_ids {
            let c = &game.dag.clusters[cid];
            for vi in 0..c.verts_q.len() {
                let p = c.decode_vertex_pos(vi);
                let d_xz = (p[0] - 6.0).hypot(p[2] - (-4.0));
                if d_xz <= 1.6 {
                    let g_y = game.terrain_height_at(p[0], p[2]);
                    // Exclude vertices right on the terrain sheet itself.
                    if (p[1] - g_y).abs() > 0.02 {
                        min_prop_y = min_prop_y.min(p[1]);
                        max_prop_y = max_prop_y.max(p[1]);
                    }
                }
            }
        }
        assert!(
            min_prop_y < downhill_ground,
            "{biome:?}: prop base ({min_prop_y:.3}) must sink below downhill terrain ({downhill_ground:.3})"
        );
        assert!(
            max_prop_y > center_ground + 2.5,
            "{biome:?}: prop crown ({max_prop_y:.3}) must rise cleanly above center terrain ({center_ground:.3})"
        );
    }
}
