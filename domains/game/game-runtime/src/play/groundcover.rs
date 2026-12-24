//! Low vegetation and scree in the near field. Seed each patch in world
//! space so turning the camera or revisiting a stage cannot reshuffle it.
use super::{CamBasis, LevelBiome, PlayableGame, Projected, project_triangle};
use foundation::rng::SplitMix64;

pub(super) fn scatter(game: &PlayableGame, cam: &CamBasis, out: &mut Vec<Projected>) {
    let theme = &game.biome_theme;
    let (base, tip) = match theme.biome {
        LevelBiome::Forest => ([0.06, 0.14, 0.055], [0.58, 0.72, 0.20]),
        LevelBiome::Alpine => ([0.18, 0.22, 0.28], [0.86, 0.92, 0.98]),
        LevelBiome::Volcanic => ([0.11, 0.06, 0.07], [0.44, 0.24, 0.18]),
    };
    let density = match theme.biome {
        LevelBiome::Forest => 0.48,
        LevelBiome::Alpine => 0.11,
        LevelBiome::Volcanic => 0.22,
    };
    let (world_x, world_z) = game.terrain_world_extent();
    let ext_x = (world_x * 0.5) as i32;
    let ext_z = (world_z * 0.5) as i32;
    let range =
        |p: f32, ext: i32| (p.floor() as i32 - 22).max(-ext)..(p.floor() as i32 + 23).min(ext);
    for iz in range(cam.eye[2], ext_z) {
        for ix in range(cam.eye[0], ext_x) {
            let key = ((iz as u32 as u64) << 32) | ix as u32 as u64;
            let mut rng = SplitMix64::new(theme.canopy_seed ^ key);
            if rng.range_f64(0., 1.) > density {
                continue;
            }
            let x = ix as f32 + rng.range_f64(0.18, 0.82) as f32;
            let z = iz as f32 + rng.range_f64(0.18, 0.82) as f32;
            let y = game.terrain_height_at(x, z);
            let [cx, cy, cz] = cam.to_cam([x, y, z]);
            if cz < 0.5
                || cx.abs() > cz * cam.cx / cam.proj_scale + 1.
                || cy.abs() > cz * cam.cy / cam.proj_scale + 1.
            {
                continue;
            }
            let dist = (cx * cx + cy * cy + cz * cz).sqrt();
            let fade = ((22. - dist) / 8.).clamp(0., 1.) * ((dist - 1.) / 2.).clamp(0., 1.);
            if fade == 0. {
                continue;
            }
            let scale = fade * rng.range_f64(0.55, 1.25) as f32;
            let roll = rng.range_f64(0., 1.);
            let tint = rng.range_f64(0.68, 1.0) as f32;
            let light = tip.map(|v| v * tint);
            let mut emit = |verts, colors| project_triangle(cam, verts, colors, |t| out.push(t));

            if theme.biome == LevelBiome::Forest && roll < 0.62 {
                // Grass tuft
                for _ in 0..5 {
                    let lean = rng.range_f64(-0.18, 0.18) as f32 * scale;
                    let gx = x + lean * 0.6;
                    let gz = z + rng.range_f64(-0.11, 0.11) as f32 * scale;
                    let gy = game.terrain_height_at(gx, gz);
                    let h = rng.range_f64(0.13, 0.38) as f32 * scale;
                    let r = 0.036 * scale;
                    emit(
                        [
                            [gx - r, gy - r, gz - r],
                            [gx + r, gy - r, gz + r],
                            [gx + lean, gy + h, gz],
                        ],
                        [base, base, light],
                    );
                }
            } else if theme.biome == LevelBiome::Forest && roll < 0.88 {
                // Arching forest mini-fern rosette
                let fronds = 4;
                let base_ang = rng.range_f64(0., f64::from(std::f32::consts::TAU)) as f32;
                let fern_tip = [0.28 * tint, 0.56 * tint, 0.14 * tint];
                for f in 0..fronds {
                    let a = base_ang
                        + (f as f32 / fronds as f32) * std::f32::consts::TAU
                        + rng.range_f64(-0.25, 0.25) as f32;
                    let (sa, ca) = a.sin_cos();
                    let len = rng.range_f64(0.24, 0.44) as f32 * scale;
                    let w = len * 0.24;
                    let h = len * 0.52;
                    let root = [x, y - 0.03 * scale, z];
                    let mid_l = [
                        x + ca * len * 0.55 - sa * w,
                        y + h,
                        z + sa * len * 0.55 + ca * w,
                    ];
                    let mid_r = [
                        x + ca * len * 0.55 + sa * w,
                        y + h,
                        z + sa * len * 0.55 - ca * w,
                    ];
                    let tip_p = [
                        x + ca * len,
                        game.terrain_height_at(x + ca * len, z + sa * len) + h * 0.45,
                        z + sa * len,
                    ];
                    emit([root, mid_l, mid_r], [base, fern_tip, fern_tip]);
                    emit([mid_l, tip_p, mid_r], [fern_tip, light, fern_tip]);
                }
            } else {
                // Angular grounded stone/scoria/snow-capped scree chunk
                let r = scale
                    * match theme.biome {
                        LevelBiome::Alpine => rng.range_f64(0.14, 0.34) as f32,
                        LevelBiome::Volcanic => rng.range_f64(0.14, 0.32) as f32,
                        LevelBiome::Forest => rng.range_f64(0.10, 0.24) as f32,
                    };
                let yaw = rng.range_f64(0., f64::from(std::f32::consts::TAU)) as f32;
                let (sy, cy) = yaw.sin_cos();
                let rot = |lx: f32, lz: f32| [x + lx * cy - lz * sy, z + lx * sy + lz * cy];
                let ring_xz = [
                    rot(-r, -r * 0.2),
                    rot(r * 0.15, -r * 0.82),
                    rot(r * 0.95, r * 0.12),
                    rot(-r * 0.18, r * 0.80),
                ];
                let ring =
                    ring_xz.map(|[ax, az]| [ax, game.terrain_height_at(ax, az) - r * 0.24, az]);
                let apex = [
                    x + r * 0.18 * cy,
                    y + r * rng.range_f64(0.55, 0.85) as f32,
                    z + r * 0.18 * sy,
                ];
                let snow_cap = theme.biome == LevelBiome::Alpine;
                for i in 0..4 {
                    let face_k = [0.58, 0.78, 1.0, 0.72][i];
                    let side_c = if snow_cap && i == 2 {
                        light
                    } else if snow_cap {
                        [0.34 * face_k, 0.38 * face_k, 0.45 * face_k]
                    } else {
                        light.map(|v| v * face_k)
                    };
                    let top_c = if snow_cap { light } else { side_c };
                    emit([ring[i], ring[(i + 1) % 4], apex], [base, side_c, top_c]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patches_are_repeatable_and_track_terrain_edits() {
        let mut game = PlayableGame::new();
        let cam = CamBasis::from_camera(&game.camera_view(640, 360), 640, 360);
        let points = |game: &PlayableGame| {
            let mut tris = Vec::new();
            scatter(game, &cam, &mut tris);
            tris.into_iter().map(|t| t.points).collect::<Vec<_>>()
        };
        let first = points(&game);
        assert!(!first.is_empty());
        assert_eq!(points(&game), first);
        for y in &mut game.terrain_heights {
            *y += 1.;
        }
        assert_ne!(points(&game), first);
    }
}
