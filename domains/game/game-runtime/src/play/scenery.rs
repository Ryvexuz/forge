//! Grounded biome scenery placement for playable levels.
//!
//! Places colliding `LevelEntityKind::Prop` meshes with slope-aware grounding
//! and scatters non-colliding biome ground cover (snow-capped boulders, ferns,
//! fallen logs, scoria, cracked basalt slabs) directly into the level's
//! `ClusterDag` so both the CPU and GPU renderers consume the same meshes.

use adaptive_geom::{BiomePropKind, SceneryPropKind, SourceMesh};
use foundation::rng::SplitMix64;
use live_link::level::{LevelBiome, LevelEntityKind, PlayableLevel};

use super::{
    BiomeTheme, TERRAIN_GRID_N, cross3, norm3, prop_dimensions, sample_heights_at_extent,
};

/// Builds the combined scenery `SourceMesh` (colliding props + non-colliding
/// biome ground cover when not in `habit` mode) grounded onto `terrain_heights`.
pub(super) fn build_level_props(
    level: Option<&PlayableLevel>,
    theme: &BiomeTheme,
    terrain_heights: &[f32],
    world_extent: (f32, f32),
    habit: bool,
) -> SourceMesh {
    let mut out = SourceMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        colors: Vec::new(),
        indices: Vec::new(),
        is_foliage: false,
    };

    let mut clear_zones: Vec<([f32; 2], f32)> = Vec::new();
    let (prop_radius, _) = prop_dimensions(theme.prop_kind);

    if let Some(lvl) = level {
        clear_zones.push(([lvl.player_spawn[0], lvl.player_spawn[2]], 3.6));
        for e in &lvl.entities {
            match e.kind {
                LevelEntityKind::PlayerSpawn => {
                    clear_zones.push(([e.pos[0], e.pos[2]], 3.6));
                }
                LevelEntityKind::Crystal => {
                    clear_zones.push(([e.pos[0], e.pos[2]], 2.8));
                }
                LevelEntityKind::PatrolDrone => {
                    clear_zones.push(([e.pos[0], e.pos[2]], 2.4));
                }
                LevelEntityKind::Prop => {
                    clear_zones.push(([e.pos[0], e.pos[2]], prop_radius + 1.3));
                    let seed = e.id.max(1) ^ theme.canopy_seed.rotate_left(13);
                    let prop_src = SourceMesh::scenery_prop_for_biome(theme.prop_kind, seed);
                    let foot_r = collider_footprint_radius(theme.prop_kind);
                    let base_y = grounded_base_y(
                        terrain_heights,
                        world_extent,
                        e.pos[0],
                        e.pos[2],
                        foot_r,
                        0.06,
                    );
                    append_vertical_prop(
                        &mut out,
                        &prop_src,
                        [e.pos[0], base_y, e.pos[2]],
                        e.yaw,
                        1.0,
                    );
                }
            }
        }
    } else {
        clear_zones.push(([0.0, 0.0], 3.6));
    }

    if !habit {
        scatter_biome_ground_props(
            &mut out,
            level,
            theme,
            terrain_heights,
            world_extent,
            &clear_zones,
        );
    }

    out
}

fn collider_footprint_radius(kind: BiomePropKind) -> f32 {
    match kind {
        BiomePropKind::AlpinePine => 0.65,
        BiomePropKind::RedwoodTrunkCanopy => 1.25,
        BiomePropKind::BasaltPillar => 1.35,
    }
}

/// Samples the terrain across the prop's base footprint and sinks slightly on slopes
/// so no edge of the prop's base ever floats above the ground.
pub(super) fn grounded_base_y(
    terrain_heights: &[f32],
    world_extent: (f32, f32),
    x: f32,
    z: f32,
    foot_radius: f32,
    extra_sink: f32,
) -> f32 {
    let center_y = sample_heights_at_extent(terrain_heights, world_extent.0, world_extent.1, x, z);
    let mut min_y = center_y;
    if foot_radius > 1e-3 {
        for i in 0..8 {
            let ang = (i as f32 / 8.0) * std::f32::consts::TAU;
            let sx = x + foot_radius * ang.cos();
            let sz = z + foot_radius * ang.sin();
            min_y = min_y.min(sample_heights_at_extent(
                terrain_heights,
                world_extent.0,
                world_extent.1,
                sx,
                sz,
            ));
        }
    }
    min_y - extra_sink
}

fn terrain_normal_from_heights(
    terrain_heights: &[f32],
    world_extent: (f32, f32),
    x: f32,
    z: f32,
) -> [f32; 3] {
    let eps_x = (world_extent.0 / TERRAIN_GRID_N as f32) * 0.5;
    let eps_z = (world_extent.1 / TERRAIN_GRID_N as f32) * 0.5;
    let hl =
        sample_heights_at_extent(terrain_heights, world_extent.0, world_extent.1, x - eps_x, z);
    let hr =
        sample_heights_at_extent(terrain_heights, world_extent.0, world_extent.1, x + eps_x, z);
    let hd =
        sample_heights_at_extent(terrain_heights, world_extent.0, world_extent.1, x, z - eps_z);
    let hu =
        sample_heights_at_extent(terrain_heights, world_extent.0, world_extent.1, x, z + eps_z);
    norm3(
        [(hl - hr) / (2.0 * eps_x), 1.0, (hd - hu) / (2.0 * eps_z)],
        [0.0, 1.0, 0.0],
    )
}

/// Appends a vertical prop rotated around `+Y` by `yaw` and scaled uniformly.
fn append_vertical_prop(
    dst: &mut SourceMesh,
    src: &SourceMesh,
    origin: [f32; 3],
    yaw: f32,
    scale: f32,
) {
    let base_v = dst.positions.len() as u32;
    let (sy, cy) = yaw.sin_cos();
    dst.positions.reserve(src.positions.len());
    dst.normals.reserve(src.normals.len());
    dst.colors.reserve(src.colors.len());
    dst.indices.reserve(src.indices.len());

    for &p in &src.positions {
        let rx = (p[0] * cy - p[2] * sy) * scale;
        let rz = (p[0] * sy + p[2] * cy) * scale;
        dst.positions
            .push([origin[0] + rx, origin[1] + p[1] * scale, origin[2] + rz]);
    }
    for &n in &src.normals {
        let rx = n[0] * cy - n[2] * sy;
        let rz = n[0] * sy + n[2] * cy;
        dst.normals.push(norm3([rx, n[1], rz], [0.0, 1.0, 0.0]));
    }
    dst.colors.extend_from_slice(&src.colors);
    for &[a, b, c] in &src.indices {
        dst.indices.push([base_v + a, base_v + b, base_v + c]);
    }
}

/// Appends a prop whose local frame `(local_x, local_y, local_z)` is aligned to an
/// orthonormal world basis `(bx, by, bz)` (e.g., slope-aligned fallen log or cracked slab).
fn append_oriented_prop(
    dst: &mut SourceMesh,
    src: &SourceMesh,
    origin: [f32; 3],
    bx: [f32; 3],
    by: [f32; 3],
    bz: [f32; 3],
    scale: f32,
) {
    let base_v = dst.positions.len() as u32;
    dst.positions.reserve(src.positions.len());
    dst.normals.reserve(src.normals.len());
    dst.colors.reserve(src.colors.len());
    dst.indices.reserve(src.indices.len());

    for &p in &src.positions {
        let sx = p[0] * scale;
        let sy = p[1] * scale;
        let sz = p[2] * scale;
        dst.positions.push([
            origin[0] + bx[0] * sx + by[0] * sy + bz[0] * sz,
            origin[1] + bx[1] * sx + by[1] * sy + bz[1] * sz,
            origin[2] + bx[2] * sx + by[2] * sy + bz[2] * sz,
        ]);
    }
    for &n in &src.normals {
        dst.normals.push(norm3(
            [
                bx[0] * n[0] + by[0] * n[1] + bz[0] * n[2],
                bx[1] * n[0] + by[1] * n[1] + bz[1] * n[2],
                bx[2] * n[0] + by[2] * n[1] + bz[2] * n[2],
            ],
            [0.0, 1.0, 0.0],
        ));
    }
    dst.colors.extend_from_slice(&src.colors);
    for &[a, b, c] in &src.indices {
        dst.indices.push([base_v + a, base_v + b, base_v + c]);
    }
}

/// Builds a right-handed basis aligned to `up` (blended toward world `+Y` by `1 - align_weight`)
/// rotated horizontally by `yaw`.
fn slope_basis(
    up_terrain: [f32; 3],
    yaw: f32,
    align_weight: f32,
) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let by = norm3(
        [
            up_terrain[0] * align_weight,
            up_terrain[1] * align_weight + (1.0 - align_weight),
            up_terrain[2] * align_weight,
        ],
        [0.0, 1.0, 0.0],
    );
    let (sy, cy) = yaw.sin_cos();
    let ref_x = [cy, 0.0, sy];
    let dot_xy = ref_x[0] * by[0] + ref_x[2] * by[2];
    let bx = norm3(
        [
            ref_x[0] - by[0] * dot_xy,
            -by[1] * dot_xy,
            ref_x[2] - by[2] * dot_xy,
        ],
        [1.0, 0.0, 0.0],
    );
    let bz = norm3(cross3(bx, by), [0.0, 0.0, 1.0]);
    (bx, by, bz)
}

fn is_clear(x: f32, z: f32, extra_r: f32, clear_zones: &[([f32; 2], f32)]) -> bool {
    for &([cx, cz], cr) in clear_zones {
        let min_d = cr + extra_r;
        let dx = x - cx;
        let dz = z - cz;
        if dx * dx + dz * dz < min_d * min_d {
            return false;
        }
    }
    true
}

fn scatter_biome_ground_props(
    out: &mut SourceMesh,
    level: Option<&PlayableLevel>,
    theme: &BiomeTheme,
    terrain_heights: &[f32],
    world_extent: (f32, f32),
    clear_zones: &[([f32; 2], f32)],
) {
    let name_salt = level.map_or(0_u64, |l| {
        l.name.bytes().fold(0xCBF2_9CE4_8422_2325_u64, |acc, b| {
            (acc ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3)
        })
    });
    let mut rng = SplitMix64::new(theme.canopy_seed ^ name_salt ^ 0x5C3E_4E21_8A9B_7741);
    let mut placed: Vec<([f32; 2], f32)> = clear_zones.to_vec();
    let bounds = (
        (world_extent.0 * 0.5 - 4.5).max(0.0),
        (world_extent.1 * 0.5 - 4.5).max(0.0),
    );

    match theme.biome {
        LevelBiome::Alpine => {
            // Angular granite boulders with snow caps across the alpine ridges and mid-ground.
            scatter_kind(
                out,
                &mut rng,
                terrain_heights,
                world_extent,
                &mut placed,
                bounds,
                34,
                SceneryPropKind::AlpineBoulder,
                (0.75, 1.55),
                0.35,
                0.55,
                0.95,
                0.14,
                0.28,
            );
        }
        LevelBiome::Forest => {
            // Lush 3D fern clusters across the sunlit forest floor.
            scatter_kind(
                out,
                &mut rng,
                terrain_heights,
                world_extent,
                &mut placed,
                bounds,
                40,
                SceneryPropKind::ForestFern,
                (0.85, 1.35),
                0.55,
                0.25,
                0.55,
                0.05,
                0.40,
            );
            // Weathered, mossy fallen logs aligned along the ground slope.
            scatter_fallen_logs(
                out,
                &mut rng,
                terrain_heights,
                world_extent,
                &mut placed,
                bounds,
                12,
            );
        }
        LevelBiome::Volcanic => {
            // Jagged vesicular scoria outcrops.
            scatter_kind(
                out,
                &mut rng,
                terrain_heights,
                world_extent,
                &mut placed,
                bounds,
                28,
                SceneryPropKind::VolcanicScoria,
                (0.80, 1.45),
                0.38,
                0.45,
                0.85,
                0.12,
                0.30,
            );
            // Wide fractured basalt crust slabs hugging the caldera slope.
            scatter_kind(
                out,
                &mut rng,
                terrain_heights,
                world_extent,
                &mut placed,
                bounds,
                22,
                SceneryPropKind::VolcanicSlab,
                (0.85, 1.40),
                0.55,
                0.65,
                1.15,
                0.06,
                0.85,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scatter_kind(
    out: &mut SourceMesh,
    rng: &mut SplitMix64,
    terrain_heights: &[f32],
    world_extent: (f32, f32),
    placed: &mut Vec<([f32; 2], f32)>,
    bounds: (f32, f32),
    target_count: usize,
    kind: SceneryPropKind,
    scale_range: (f32, f32),
    min_ny: f32,
    spacing_r: f32,
    foot_r: f32,
    extra_sink: f32,
    slope_align: f32,
) {
    let mut spawned = 0usize;
    let max_attempts = target_count * 10;
    for _ in 0..max_attempts {
        if spawned >= target_count {
            break;
        }
        // Bias ~45% of scatter into the inner 28m playfield so the hero camera sees rich detail immediately.
        let (rx_limit, rz_limit) = if spawned % 9 < 4 {
            (26.0_f32.min(bounds.0), 26.0_f32.min(bounds.1))
        } else {
            bounds
        };
        let x = rng.range_f64(-f64::from(rx_limit), f64::from(rx_limit)) as f32;
        let z = rng.range_f64(-f64::from(rz_limit), f64::from(rz_limit)) as f32;
        if !is_clear(x, z, spacing_r, placed) {
            continue;
        }
        let n = terrain_normal_from_heights(terrain_heights, world_extent, x, z);
        if n[1] < min_ny {
            continue;
        }
        let scale = rng.range_f64(f64::from(scale_range.0), f64::from(scale_range.1)) as f32;
        let yaw = rng.range_f64(0.0, f64::from(std::f32::consts::TAU)) as f32;
        let seed = rng.next_u64();
        let mesh = SourceMesh::scenery_prop(kind, seed);
        let base_y = grounded_base_y(
            terrain_heights,
            world_extent,
            x,
            z,
            foot_r * scale,
            extra_sink * scale,
        );
        let (bx, by, bz) = slope_basis(n, yaw, slope_align);
        append_oriented_prop(out, &mesh, [x, base_y, z], bx, by, bz, scale);
        placed.push(([x, z], spacing_r * scale + 0.6));
        spawned += 1;
    }
}

fn scatter_fallen_logs(
    out: &mut SourceMesh,
    rng: &mut SplitMix64,
    terrain_heights: &[f32],
    world_extent: (f32, f32),
    placed: &mut Vec<([f32; 2], f32)>,
    bounds: (f32, f32),
    target_count: usize,
) {
    let mut spawned = 0usize;
    let max_attempts = target_count * 14;
    for _ in 0..max_attempts {
        if spawned >= target_count {
            break;
        }
        let (rx_limit, rz_limit) = if spawned < target_count / 2 {
            (28.0_f32.min(bounds.0), 28.0_f32.min(bounds.1))
        } else {
            bounds
        };
        let x = rng.range_f64(-f64::from(rx_limit), f64::from(rx_limit)) as f32;
        let z = rng.range_f64(-f64::from(rz_limit), f64::from(rz_limit)) as f32;
        if !is_clear(x, z, 1.9, placed) {
            continue;
        }
        let n = terrain_normal_from_heights(terrain_heights, world_extent, x, z);
        if n[1] < 0.62 {
            continue;
        }
        let yaw = rng.range_f64(0.0, f64::from(std::f32::consts::TAU)) as f32;
        let (sy, cy) = yaw.sin_cos();
        let half_span = 1.45_f32;
        let h_neg = sample_heights_at_extent(
            terrain_heights,
            world_extent.0,
            world_extent.1,
            x - cy * half_span,
            z - sy * half_span,
        );
        let h_mid = sample_heights_at_extent(terrain_heights, world_extent.0, world_extent.1, x, z);
        let h_pos = sample_heights_at_extent(
            terrain_heights,
            world_extent.0,
            world_extent.1,
            x + cy * half_span,
            z + sy * half_span,
        );

        // Align log's local +X axis along the terrain chord from -half_span to +half_span.
        let bx = norm3(
            [2.0 * half_span * cy, h_pos - h_neg, 2.0 * half_span * sy],
            [cy, 0.0, sy],
        );
        let bz = norm3(cross3(bx, n), [-sy, 0.0, cy]);
        let by = norm3(cross3(bz, bx), [0.0, 1.0, 0.0]);

        // Sink slightly below the lowest of center/end heights so neither end ever hovers.
        let chord_mid = 0.5 * (h_neg + h_pos);
        let anchor_y = chord_mid.min(h_mid) - 0.14;
        let scale = rng.range_f64(0.85, 1.20) as f32;
        let seed = rng.next_u64();
        let mesh = SourceMesh::scenery_prop(SceneryPropKind::FallenLog, seed);
        append_oriented_prop(out, &mesh, [x, anchor_y, z], bx, by, bz, scale);
        placed.push(([x, z], 2.2 * scale));
        spawned += 1;
    }
}
