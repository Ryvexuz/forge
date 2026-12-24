//! Low vegetation and scree in the near field. Seed each patch in world
//! space so turning the camera or revisiting a stage cannot reshuffle it.
use super::{CamBasis, LevelBiome, PlayableGame, Projected, project_triangle};
use foundation::rng::SplitMix64;

pub(super) fn scatter(game: &PlayableGame, cam: &CamBasis, out: &mut Vec<Projected>) {
    let theme = &game.biome_theme;
    let (base, tip) = match theme.biome {
        LevelBiome::Forest => ([0.07, 0.14, 0.065], [0.68, 0.76, 0.23]),
        LevelBiome::Alpine => ([0.13, 0.20, 0.27], [0.74, 0.82, 0.88]),
        LevelBiome::Volcanic => ([0.095, 0.053, 0.075], [0.47, 0.31, 0.27]),
    };
    let density = match theme.biome {
        LevelBiome::Forest => 0.47,
        LevelBiome::Alpine => 0.085,
        LevelBiome::Volcanic => 0.19,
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
            let scale = fade * rng.range_f64(0.45, 1.2) as f32;
            let grass = theme.biome == LevelBiome::Forest && rng.range_f64(0., 1.) < 0.82;
            let tint = rng.range_f64(0.60, 1.) as f32;
            let light = tip.map(|v| v * tint);
            let mut emit = |verts, colors| project_triangle(cam, verts, colors, |t| out.push(t));
            if grass {
                for _ in 0..5 {
                    let lean = rng.range_f64(-0.18, 0.18) as f32 * scale;
                    let x = x + lean * 0.6;
                    let z = z + rng.range_f64(-0.11, 0.11) as f32 * scale;
                    let y = game.terrain_height_at(x, z);
                    let h = rng.range_f64(0.11, 0.36) as f32 * scale;
                    let r = 0.034 * scale;
                    emit(
                        [
                            [x - r, y - r, z - r],
                            [x + r, y - r, z + r],
                            [x + lean, y + h, z],
                        ],
                        [base, base, light],
                    );
                }
            } else {
                let r = scale * rng.range_f64(0.07, 0.22) as f32;
                let apex = [x + r * 0.25, y + r * 0.59, z];
                let ring = [[x - r, z], [x, z - r * 0.74], [x + r, z], [x, z + r * 0.74]]
                    .map(|[a, b]| [a, game.terrain_height_at(a, b) - r * 0.16, b]);
                for i in 0..4 {
                    let face = light.map(|v| v * [0.55, 0.76, 1., 0.72][i]);
                    emit([ring[i], ring[(i + 1) % 4], apex], [base, base, face]);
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
