//! Scenic geometry outside the playable heightfield. The inner loop shares
//! the actual edge samples, including sculpt edits, and never changes physics.
use super::{BiomeTheme, LevelBiome, SourceMesh, TERRAIN_GRID_N as N, WORLD_HALF, cross3, norm3};
use foundation::rng::SplitMix64;

const LOOP: usize = N * 4;

fn boundary(i: usize) -> usize {
    let t = i % N;
    let (x, z) = match i / N {
        0 => (t, 0),
        1 => (N, t),
        2 => (N - t, N),
        _ => (0, N - t),
    };
    z * (N + 1) + x
}

// Vary the transition bands in world space. A single flat threshold would
// paint a regular sawtooth line across the coarse collision grid.
pub(super) fn paint_terrain(terrain: &mut SourceMesh, theme: &BiomeTheme) {
    let (lo, hi) = terrain
        .positions
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
            (lo.min(p[1]), hi.max(p[1]))
        });
    let span = (hi - lo).max(1.);
    let smooth = |t: f32| {
        let a = t.clamp(0., 1.);
        a * a * (3. - 2. * a)
    };
    let mut rng = SplitMix64::new(theme.canopy_seed);
    for (([x, y, z], n), color) in terrain
        .positions
        .iter()
        .copied()
        .zip(&terrain.normals)
        .zip(&mut terrain.colors)
    {
        let slope = 1. - n[1].clamp(0., 1.);
        let grain = rng.range_f64(-1., 1.) as f32;
        let bands = (x * 0.38 + z * 0.51 + (z * 0.41).sin()).sin() * 0.5
            + (z * 0.82 - x * 0.16).cos() * 0.5;
        let altitude = (y - lo) / span + 0.07 * bands + 0.045 * grain;
        let (low, mid, high) = match theme.biome {
            LevelBiome::Alpine => ([0.13, 0.39, 0.26], [0.32, 0.37, 0.47], [0.91, 0.97, 1.0]),
            LevelBiome::Forest => ([0.055, 0.26, 0.19], [0.30, 0.46, 0.17], [0.64, 0.52, 0.24]),
            LevelBiome::Volcanic => ([0.82, 0.19, 0.035], [0.24, 0.13, 0.17], [0.34, 0.29, 0.36]),
        };
        let rock = smooth((altitude - 0.26) * 3.6).max(smooth(slope * 4.));
        let cap = smooth((altitude - 0.60) * 4.1) * (1. - smooth(slope * 3.));
        let variation = 1. + 0.09 * grain + 0.11 * bands;
        *color = std::array::from_fn(|k| {
            let base = low[k] + (mid[k] - low[k]) * rock;
            ((base + (high[k] - base) * cap) * variation).clamp(0., 1.)
        });
    }
}

pub(super) fn surroundings(terrain: &SourceMesh, theme: &BiomeTheme) -> SourceMesh {
    let mut mesh = SourceMesh {
        positions: Vec::new(),
        colors: Vec::new(),
        normals: Vec::new(),
        indices: Vec::new(),
        is_foliage: false,
    };
    let mut rng = SplitMix64::new(theme.canopy_seed);
    let relief = match theme.biome {
        LevelBiome::Alpine => 13.,
        LevelBiome::Forest => 9.,
        LevelBiome::Volcanic => 16.,
    };
    // A continuous foothill shelf, then two interleaved ridgelines.
    for (ring, radius) in [WORLD_HALF, WORLD_HALF + 7., WORLD_HALF + 10., 76., 111.]
        .into_iter()
        .enumerate()
    {
        for i in 0..LOOP {
            let j = boundary(i);
            let [x, y, z] = terrain.positions[j];
            let a = z.atan2(x) + ring as f32 * 0.73;
            let peak = 0.55
                + 0.22 * (5. * a).sin()
                + 0.13 * (11. * a).cos()
                + 0.07 * (23. * a).sin()
                + rng.range_f64(-0.08, 0.08) as f32;
            let rise = match ring {
                0 => 0.,
                1 => 1.2 * peak,
                2 => 1.7 * peak,
                3 => relief * 0.65 * peak,
                _ => relief * (0.35 + peak),
            };
            let scale = radius / WORLD_HALF;
            mesh.positions.push([x * scale, y + rise, z * scale]);
            let color = if ring < 3 {
                terrain.colors[j]
            } else {
                let snow = ((rise / relief - 0.62) * 4.).clamp(0., 1.);
                std::array::from_fn(|k| {
                    theme.terrain_mid_tint[k] * (1. - snow) + theme.terrain_high_tint[k] * snow
                })
            };
            mesh.colors.push(color);
            mesh.normals.push(if ring == 0 {
                terrain.normals[j]
            } else {
                [0.; 3]
            });
            if ring != 0 {
                let a = ((ring - 1) * LOOP + i) as u32;
                let b = ((ring - 1) * LOOP + (i + 1) % LOOP) as u32;
                let (c, d) = (a + LOOP as u32, b + LOOP as u32);
                mesh.indices.extend([[a, b, c], [c, b, d]]);
            }
        }
    }
    for &[a, b, c] in &mesh.indices {
        let p = mesh.positions[a as usize];
        let edge = |v: u32| std::array::from_fn(|k| mesh.positions[v as usize][k] - p[k]);
        let n = cross3(edge(b), edge(c));
        for i in [a, b, c].map(|v| v as usize) {
            if i >= LOOP {
                for (sum, v) in mesh.normals[i].iter_mut().zip(n) {
                    *sum += v;
                }
            }
        }
    }
    for n in &mut mesh.normals[LOOP..] {
        *n = norm3(*n, [0., 1., 0.]);
    }

    // Root each distant silhouette on a shelf edge. Keep the decorative
    // trees and basalt outside the area the player can walk through.
    for slot in 0..theme.canopy_trees {
        let i = ((slot as f64 + rng.next_f64_unit()) * LOOP as f64 / theme.canopy_trees as f64)
            as usize;
        let anchor = mesh.positions[LOOP + i];
        let scale = rng.range_f64(0.72, 1.45) as f32;
        // Bake a soft contact into the shelf around the exact root vertex.
        // This remains attached at any camera angle without a depth decal.
        for delta in -3_isize..=3 {
            let j = LOOP + (i as isize + delta).rem_euclid(LOOP as isize) as usize;
            let [x, _, z] = mesh.positions[j];
            let d2 = (x - anchor[0]).powi(2) + (z - anchor[2]).powi(2);
            let occlusion = 0.82 * (-d2 / (3.5 * scale * scale)).exp();
            mesh.colors[j] = mesh.colors[j].map(|c| c * (1. - occlusion));
        }
        let prop = SourceMesh::biome_prop(theme.prop_kind, rng.next_u64());
        let base = mesh.positions.len() as u32;
        for p in prop.positions {
            mesh.positions.push([
                anchor[0] + scale * p[0],
                anchor[1] + scale * p[1] - 0.3,
                anchor[2] + scale * p[2],
            ]);
        }
        mesh.normals.extend(prop.normals);
        mesh.colors.extend(
            prop.colors
                .into_iter()
                .map(|c| std::array::from_fn(|k| c[k] * theme.canopy_tint[k])),
        );
        mesh.indices.extend(
            prop.indices
                .into_iter()
                .map(|tri| tri.map(|idx| idx + base)),
        );
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenery_meets_the_authored_boundary_and_stays_outside_play() {
        let terrain = SourceMesh::terrain_grid(N, N, 2. * WORLD_HALF, 9.);
        for biome in [LevelBiome::Alpine, LevelBiome::Forest, LevelBiome::Volcanic] {
            let theme = BiomeTheme::from_biome(biome);
            let mesh = surroundings(&terrain, &theme);
            assert_eq!(mesh.positions, surroundings(&terrain, &theme).positions);
            for i in 0..LOOP {
                assert_eq!(mesh.positions[i], terrain.positions[boundary(i)]);
                assert_eq!(mesh.colors[i], terrain.colors[boundary(i)]);
            }
            assert!(mesh.normals[..5 * LOOP].iter().all(|n| n[1] > 0.));
            assert!(
                mesh.positions
                    .iter()
                    .all(|[x, _, z]| x.abs().max(z.abs()) >= WORLD_HALF)
            );
            assert_eq!(mesh.positions.len(), mesh.colors.len());
            assert_eq!(mesh.positions.len(), mesh.normals.len());
        }
    }
}
