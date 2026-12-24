//! Soft ground contacts for the CPU game renderer. Reconstruct the visible
//! receiver from inverse depth so a shadow can neither float nor write depth.
use super::{CamBasis, PLAYER_HEIGHT, PlayableGame, sample_heights_at};

impl PlayableGame {
    pub(super) fn shade_contacts(
        &self,
        buf: &mut [u8],
        w: usize,
        h: usize,
        cam: &CamBasis,
        sun: [f32; 3],
    ) {
        let horizontal = sun[0].hypot(sun[2]);
        let axis = [-sun[0] / horizontal, -sun[2] / horizontal];
        let shear = horizontal / sun[1];
        let mut casters = Vec::new();
        let mut shade = |pos: [f32; 3], height: f32, radius: f32, strength: f32| {
            let [x, y, z] = pos;
            let ground = self.terrain_height_at(x, z);
            let lift = (y - ground).max(0.);
            // Project a vertical caster along the same sun vector as the lit
            // geometry. Widen and soften the shadow as contact is lost.
            let width = radius + lift * 0.10;
            let half_length = width + height * 0.5 * shear;
            let offset = (lift + height * 0.5) * shear;
            let center = [x + axis[0] * offset, ground, z + axis[1] * offset];
            let reach = half_length + width * shear;
            let Some([x0, y0, x1, y1]) = bounds(cam, w, h, center, reach, width) else {
                return;
            };
            casters.push((
                [x0, y0, x1, y1],
                x,
                z,
                ground,
                lift,
                width,
                half_length,
                offset,
                radius,
                strength,
            ));
        };
        shade(self.player_pos, PLAYER_HEIGHT, 0.56, 0.65);
        for prop in &self.props {
            shade(prop.pos, prop.height, prop.radius * 1.55, 0.42);
        }
        for drone in &self.drones {
            let hover = (self.elapsed_secs * 4.2 + drone.id as f32 * 1.4).sin() * 0.12;
            let [x, y, z] = drone.pos;
            shade([x, y + hover - 0.30, z], 0.60, 0.90, 0.56);
        }
        for item in &self.crystals {
            if !item.collected {
                let bob = super::jewel::bob(self.elapsed_secs, item.id);
                shade(
                    [item.pos[0], item.pos[1] + bob - 1.05, item.pos[2]],
                    2.1,
                    0.59,
                    0.40,
                );
            }
        }
        let depth = &self.depth_buf;
        let terrain = &self.terrain_heights;
        let render = |first: usize, buf: &mut [u8]| {
            let end = first + buf.len() / (4 * w);
            for &(
                [x0, y0, x1, y1],
                x,
                z,
                ground,
                lift,
                width,
                half_length,
                offset,
                radius,
                strength,
            ) in &casters
            {
                for py in y0.max(first)..y1.min(end) {
                    let v = (cam.cy - (py as f32 + 0.5)) / cam.proj_scale;
                    for px in x0..x1 {
                        let idx = py * w + px;
                        let inv = depth[idx];
                        if inv <= 0. {
                            continue;
                        }
                        let u = (px as f32 + 0.5 - cam.cx) / cam.proj_scale;
                        let world = |k: usize| {
                            cam.eye[k] + (cam.forward[k] + cam.right[k] * u + cam.up[k] * v) / inv
                        };
                        let dy = world(1) - ground;
                        if dy.abs() >= width {
                            continue;
                        }
                        let dx = world(0) - x;
                        let dz = world(2) - z;
                        let along =
                            (dx * axis[0] + dz * axis[1] - offset + dy * shear) / half_length;
                        let across = (dx * axis[1] - dz * axis[0]) / width;
                        let distance = along * along + across * across;
                        if distance >= 1. {
                            continue;
                        }
                        // Reject nearer trunks, overhangs and other non-ground
                        // geometry. Allow small differences from DAG quantization.
                        let surface = sample_heights_at(terrain, x + dx, z + dz);
                        if (ground + dy - surface).abs() > 0.045 {
                            continue;
                        }
                        let penumbra = (1. - distance).clamp(0., 1.);
                        let cast = penumbra * penumbra * (3. - 2. * penumbra) * strength
                            / (1. + 0.38 * lift);
                        let contact =
                            (1. - (dx * dx + dz * dz + lift * lift) / (radius * radius)).max(0.);
                        let fade = 1. - (dy / width).powi(2);
                        let shade = (cast + (1. - cast) * 0.55 * contact * contact) * fade;
                        // Direct sun is occluded, cool sky fill remains.
                        for (value, weight) in buf[(idx - first * w) * 4..][..3]
                            .iter_mut()
                            .zip([0.64, 0.93, 1.0])
                        {
                            *value = (*value as f32 * (1. - shade * weight) + 0.5) as u8;
                        }
                    }
                }
            }
        };
        let rows = h.div_ceil(super::raster::workers(w, h));
        let mut bands = buf[..4 * w * h].chunks_mut(4 * w * rows);
        let top = bands.next().unwrap();
        if rows == h {
            render(0, top);
            return;
        }
        std::thread::scope(|scope| {
            for (i, band) in bands.enumerate() {
                scope.spawn(move || render((i + 1) * rows, band));
            }
            render(0, top);
        });
    }
}

// Conservative screen bounds for the projected footprint and local relief.
// A box crossing the eye plane cannot be bounded by its projected corners.
fn bounds(
    cam: &CamBasis,
    w: usize,
    h: usize,
    center: [f32; 3],
    reach: f32,
    relief: f32,
) -> Option<[usize; 4]> {
    let mut lo = [w as f32, h as f32];
    let mut hi = [0f32, 0f32];
    let mut include = |p| {
        let (x, y, _) = cam.project_cam(p);
        lo = [lo[0].min(x), lo[1].min(y)];
        hi = [hi[0].max(x), hi[1].max(y)];
    };
    // Clip all twelve edges at the same near plane as the receiver mesh.
    // A caster beside the eye can otherwise trigger a full-screen pass.
    let corners: [_; 8] = std::array::from_fn(|i| {
        let p = std::array::from_fn(|k| {
            let r = if k == 1 { relief } else { reach };
            center[k] + if i & (1 << k) == 0 { -r } else { r }
        });
        cam.to_cam(p)
    });
    for (i, &p) in corners.iter().enumerate() {
        if p[2] < super::Z_NEAR {
            continue;
        }
        include(p);
        for bit in [1, 2, 4] {
            let q = corners[i ^ bit];
            if q[2] < super::Z_NEAR {
                let t = (super::Z_NEAR - p[2]) / (q[2] - p[2]);
                include([
                    p[0] + (q[0] - p[0]) * t,
                    p[1] + (q[1] - p[1]) * t,
                    super::Z_NEAR,
                ]);
            }
        }
    }
    (hi[0] > lo[0] && hi[1] > lo[1]).then(|| {
        [
            lo[0] as usize,
            lo[1] as usize,
            (hi[0].ceil() as usize).min(w),
            (hi[1].ceil() as usize).min(h),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crossing_the_eye_plane_does_not_force_a_full_screen_pass() {
        let cam = CamBasis {
            eye: [0.; 3],
            forward: [0., 0., 1.],
            right: [1., 0., 0.],
            up: [0., 1., 0.],
            cx: 100.,
            cy: 100.,
            proj_scale: 100.,
        };
        assert_eq!(bounds(&cam, 200, 200, [5., 0., 0.], 1., 1.), None);
        assert_eq!(bounds(&cam, 200, 200, [0., 0., -1.], 1., 1.), None);
        let [left, top, right, bottom] = bounds(&cam, 200, 200, [1.25, 0., 0.], 1., 1.).unwrap();
        assert_eq!([left, top, right, bottom], [125, 0, 200, 200]);
    }
}
