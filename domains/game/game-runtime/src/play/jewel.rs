//! Campaign pickups: a faceted jewel with an ink silhouette and a soft halo.
//! The cut fits the caster in `contact.rs`, so jewel and shadow move as one.
use super::{CamBasis, cross3, dot3, draw_world_triangle, norm3};
use std::f32::consts::{FRAC_PI_3, FRAC_PI_6};

/// Radius and height of the shoulder, girdle and lower rings, in metres.
const RINGS: [(f32, f32); 3] = [(0.46, 0.50), (0.62, 0.10), (0.42, -0.45)];
const HALF_HEIGHT: f32 = 1.05;
const CULET: usize = 19;

const INK: [f32; 3] = [0.01, 0.13, 0.25];
const DEEP: [f32; 3] = [0.01, 0.27, 0.46];
const BODY: [f32; 3] = [0.10, 0.86, 0.96];
const ICE: [f32; 3] = [0.80, 1.0, 1.0];

const HALO: [f32; 3] = [0.24, 0.92, 1.0];
const HALO_RADII: [f32; 2] = [1.12, 0.92];
const HALO_ALPHA: f32 = 0.40;

/// Vertical hover shared by the pickup and its contact shadow.
pub(super) fn bob(time: f32, id: usize) -> f32 {
    (time * 3.1 + id as f32 * 0.9).sin() * 0.22
}

fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

/// Apex, three staggered hexagonal rings and culet, around the origin.
pub(super) fn vertices(spin: f32) -> [[f32; 3]; 20] {
    let mut out = [[0.0; 3]; 20];
    out[0][1] = HALF_HEIGHT;
    out[CULET][1] = -HALF_HEIGHT;
    for (ring, (radius, y)) in RINGS.into_iter().enumerate() {
        let stagger = if ring == 1 { 0.0 } else { FRAC_PI_6 };
        for k in 0..6 {
            let (s, c) = (spin + stagger + k as f32 * FRAC_PI_3).sin_cos();
            out[1 + ring * 6 + k] = [radius * c, y, radius * s];
        }
    }
    out
}

/// The six facets of each sixth of the cut.
pub(super) fn facets() -> impl Iterator<Item = [usize; 3]> {
    (0..6).flat_map(|k| {
        let n = (k + 1) % 6;
        let [shoulder, girdle, lower] = [1, 7, 13];
        [
            [0, shoulder + k, shoulder + n],
            [shoulder + k, shoulder + n, girdle + n],
            [shoulder + k, girdle + k, girdle + n],
            [lower + k, girdle + k, girdle + n],
            [lower + k, lower + n, girdle + n],
            [CULET, lower + k, lower + n],
        ]
    })
}

/// Unit normal of a facet of the cut, which always encloses the origin.
pub(super) fn outward([a, b, c]: [[f32; 3]; 3]) -> [f32; 3] {
    let edge = |p: [f32; 3]| [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
    let n = norm3(cross3(edge(b), edge(c)), [0.0, 1.0, 0.0]);
    if dot3(n, a) < 0.0 { n.map(|v| -v) } else { n }
}

pub(super) fn draw(
    buf: &mut [u8],
    depth: &mut [f32],
    size: (usize, usize),
    cam: &CamBasis,
    center: [f32; 3],
    spin: f32,
    sun: [f32; 3],
) {
    let z = cam.to_cam(center)[2];
    if z <= -HALF_HEIGHT {
        return;
    }
    let verts = vertices(spin);
    let eye: [f32; 3] = std::array::from_fn(|k| cam.eye[k] - center[k]);
    let dist = dot3(eye, eye).sqrt();
    let half = norm3(
        std::array::from_fn(|k| sun[k] + eye[k] / dist.max(1e-3)),
        [0.0, 1.0, 0.0],
    );
    // Glints weaken with range, where a facet is only a few pixels wide.
    let glint = 0.85 / (1.0 + (dist / 24.0).powi(2));
    // The far side of a slightly larger cut leaves a rim about a pixel wide.
    let rim = 1.0 + (2.4 * z / cam.proj_scale).clamp(0.02, 0.14);
    for facet in facets() {
        let local = facet.map(|i| verts[i]);
        let n = outward(local);
        let faces_eye = |s: f32| dot3(n, eye) > s * dot3(n, local[0]);
        let world = |s: f32| local.map(|p| std::array::from_fn(|k| center[k] + p[k] * s));
        if !faces_eye(rim) {
            draw_world_triangle(buf, depth, size, cam, world(rim), [INK; 3], None);
        }
        if !faces_eye(1.0) {
            continue;
        }
        let lit = dot3(n, sun);
        // Light entering the far side brightens the facets facing away.
        let tone = 0.04 + 0.86 * lit.max(0.0) + 0.52 * lit.min(0.0).powi(2) + 0.10 * n[1].max(0.0);
        let graze = 1.0 - (dot3(n, eye) / dist.max(1e-3)).clamp(0.0, 1.0);
        let flash = dot3(n, half).max(0.0).powi(14) * glint;
        let colors = facet.map(|i| {
            // Bright points and a darker waist give each facet inner depth.
            let depth_tone = 0.22 * (verts[i][1].abs() / HALF_HEIGHT);
            let body = lerp(DEEP, BODY, (tone + depth_tone).min(1.0));
            lerp(body, ICE, (0.30 * graze * graze + flash).min(0.92))
        });
        draw_world_triangle(buf, depth, size, cam, world(1.0), colors, None);
    }
}

/// Tint what lies behind the jewel. Fade the halo out where a surface meets
/// it, leave nearer surfaces alone and never write depth.
pub(super) fn draw_halo(
    buf: &mut [u8],
    depth: &[f32],
    (w, h): (usize, usize),
    cam: &CamBasis,
    center: [f32; 3],
    phase: f32,
) {
    let c = cam.to_cam(center);
    // Fade out before the halo can wash over a camera passing the pickup.
    let near = ((c[2] - 1.5) / 2.0).clamp(0.0, 1.0);
    if near <= 0.0 {
        return;
    }
    let alpha = HALO_ALPHA * near * (0.86 + 0.14 * phase.sin()) / (1.0 + (c[2] / 40.0).powi(2));
    let (x, y, inv) = cam.project_cam(c);
    // Concentrate the glow at the crown, above the tapered lower tip.
    let y = y - 0.32 * inv * cam.proj_scale;
    let [rx, ry] = HALO_RADII.map(|r| r * inv * cam.proj_scale);
    let span = |mid: f32, r: f32, end: usize| {
        let edge = |v: f32| v.clamp(0.0, end as f32) as usize;
        edge((mid - r).floor())..edge((mid + r).ceil())
    };
    let columns = span(x, rx, w);
    for py in span(y, ry, h) {
        let dy = (py as f32 + 0.5 - y) / ry;
        for px in columns.clone() {
            let dx = (px as f32 + 0.5 - x) / rx;
            let fall = 1.0 - dx * dx - dy * dy;
            let i = py * w + px;
            // Zero inverse depth is open sky, which is behind everything.
            if fall <= 0.0 || depth[i] >= inv {
                continue;
            }
            let behind = if depth[i] > 0.0 {
                ((1.0 / depth[i] - c[2]) / 0.8).min(1.0)
            } else {
                1.0
            };
            let a = alpha * fall * fall * behind;
            let [r, g, b] = HALO;
            for (value, tint) in buf[i * 4..][..3].iter_mut().zip([b, g, r]) {
                let v = f32::from(*value);
                *value = (v + (tint * 255.0 - v) * a + 0.5) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PlayableGame, draw_octahedron};
    use super::*;
    use adaptive_geom::CameraView;
    use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel};
    use std::collections::{BTreeMap, BTreeSet};

    const SIZE: (usize, usize) = (240, 240);
    const PIXELS: usize = SIZE.0 * SIZE.1;
    const CENTER: [f32; 3] = [0.0, 0.0, -6.0];

    fn camera() -> CamBasis {
        let view = CameraView {
            eye: [0.0, 1.5, 0.0],
            forward: [0.0, -0.24, -0.97],
            fov_y_rad: 1.0,
            viewport_w: SIZE.0 as u32,
            viewport_h: SIZE.1 as u32,
            enable_frustum: false,
            enable_backface: false,
        };
        CamBasis::from_camera(&view, SIZE.0, SIZE.1)
    }

    fn sun() -> [f32; 3] {
        norm3([0.45, 0.85, 0.30], [0.0, 1.0, 0.0])
    }

    fn jewel(spin: f32) -> (Vec<u8>, Vec<f32>) {
        let (mut buf, mut depth) = (vec![0; PIXELS * 4], vec![0.0; PIXELS]);
        draw(&mut buf, &mut depth, SIZE, &camera(), CENTER, spin, sun());
        (buf, depth)
    }

    #[test]
    fn cut_is_closed_convex_and_inside_the_shadow_caster() {
        let verts = vertices(0.37);
        let mut edges = BTreeMap::new();
        for facet in facets() {
            let local = facet.map(|i| verts[i]);
            let n = outward(local);
            for (i, v) in verts.iter().enumerate() {
                if !facet.contains(&i) {
                    assert!(dot3(n, *v) < dot3(n, local[0]) - 1e-3, "{facet:?} {i}");
                }
            }
            for (a, b) in [(0, 1), (1, 2), (2, 0)] {
                let (a, b) = (facet[a], facet[b]);
                *edges.entry((a.min(b), a.max(b))).or_insert(0) += 1;
            }
        }
        assert_eq!(edges.len(), 54);
        assert!(edges.values().all(|&uses| uses == 2));
        assert!(verts.iter().all(|v| v[1].abs() <= 1.05));
        assert!(verts.iter().all(|v| v[0].hypot(v[2]) <= 0.6201));
    }

    #[test]
    fn facets_contrast_inside_a_dark_rim_and_glints_stay_restrained() {
        let luma =
            |p: &[u8]| 0.07 * f32::from(p[0]) + 0.72 * f32::from(p[1]) + 0.21 * f32::from(p[2]);
        let mut frames = BTreeSet::new();
        for step in 0..12 {
            let (buf, depth) = jewel(step as f32 * 0.09);
            let covered: Vec<f32> = buf
                .as_chunks::<4>()
                .0
                .iter()
                .zip(&depth)
                .filter(|(_, z)| **z > 0.0)
                .map(|(p, _)| luma(p))
                .collect();
            let share = |keep: &dyn Fn(f32) -> bool| {
                covered.iter().filter(|&&v| keep(v)).count() as f32 / covered.len() as f32
            };
            assert!(covered.len() > 1500, "{}", covered.len());
            assert!(share(&|v| v < 125.0) > 0.12, "no dark facets");
            assert!(share(&|v| v > 165.0) > 0.10, "no bright facets");
            assert!(share(&|v| v > 242.0) < 0.30, "washed out");
            // The outermost covered pixels of the waist are the ink rim.
            let row = SIZE.1 / 2 * SIZE.0;
            let ink = |x: usize| luma(&buf[(row + x) * 4..][..4]) < 40.0;
            let inside = |x: &usize| depth[row + x] > 0.0;
            assert!(ink((0..SIZE.0).find(inside).unwrap()));
            assert!(ink((0..SIZE.0).rfind(inside).unwrap()));
            frames.insert(buf);
        }
        assert_eq!(frames.len(), 12, "spin must move the facets");
    }

    #[test]
    fn halo_tints_only_what_is_behind_the_pickup() {
        let cam = camera();
        let z = cam.to_cam(CENTER)[2];
        let peak = |surface: f32| {
            let mut buf = vec![0; PIXELS * 4];
            draw_halo(&mut buf, &vec![surface; PIXELS], SIZE, &cam, CENTER, 0.0);
            let (x, y, _) = cam.project_cam(cam.to_cam(CENTER));
            assert_eq!(&buf[..4], &[0; 4], "halo leaves its footprint");
            buf[(y as usize * SIZE.0 + x as usize) * 4 + 1]
        };
        let (front, touching, wall, sky) = (
            peak(1.0 / (z - 0.1)),
            peak(1.0 / (z + 0.3)),
            peak(1.0 / (z + 4.0)),
            peak(0.0),
        );
        assert_eq!(front, 0);
        assert!(0 < touching && touching < wall);
        assert_eq!(wall, sky);
        assert!((50..=110).contains(&sky), "{sky}");
    }

    #[test]
    fn campaign_draws_jewels_and_habit_keeps_its_reference_crystals() {
        let mut level = PlayableLevel::new("Reference");
        level.player_spawn = [0.0, 0.0, 10.0];
        for (id, kind, z) in [
            (1, LevelEntityKind::PlayerSpawn, 10.0),
            (2, LevelEntityKind::Crystal, 0.0),
        ] {
            level.entities.push(LevelEntity {
                id,
                name: format!("node{id}"),
                kind,
                pos: [0.0, 0.0, z],
                yaw: 0.0,
                speed: 0.0,
            });
        }
        let cam = camera();
        let render = |mut game: PlayableGame| {
            game.crystals.truncate(1);
            game.crystals[0].pos = CENTER;
            game.elapsed_secs = 0.0;
            game.depth_buf = vec![0.0; PIXELS];
            let mut buf = vec![0; PIXELS * 4];
            game.draw_crystals(&mut buf, SIZE, &cam, sun());
            let drawn = (buf.clone(), game.depth_buf.clone());
            game.draw_crystal_halos(&mut buf, SIZE, &cam);
            assert!(game.depth_buf == drawn.1, "halo wrote depth");
            (drawn, buf)
        };

        let (mut buf, mut depth) = (vec![0; PIXELS * 4], vec![0.0; PIXELS]);
        for (lift, radius, height, outer, tip) in [
            (0.0, 0.62, 1.05, [0.24, 0.92, 1.0], [0.95, 0.98, 0.55]),
            (1.8, 0.16, 0.75, [0.40, 0.96, 1.0], [0.95, 1.0, 0.85]),
        ] {
            let at = [CENTER[0], CENTER[1] + lift, CENTER[2]];
            draw_octahedron(
                &mut buf,
                &mut depth,
                SIZE.0,
                SIZE.1,
                &cam,
                at,
                radius,
                height,
                0.0,
                outer,
                tip,
                sun(),
            );
        }
        let (habit, after) = render(PlayableGame::from_habit(&level).unwrap());
        assert!(habit == (buf, depth), "Habit crystals changed");
        assert!(after == habit.0, "Habit gained a halo");

        let (campaign, after) = render(PlayableGame::new());
        assert!(campaign == jewel(0.0));
        assert!(after != campaign.0);
    }
}
