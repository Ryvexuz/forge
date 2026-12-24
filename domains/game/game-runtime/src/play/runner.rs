//! The faceted explorer the player controls. Parts are stacked cross-sections
//! in runner space: `[right, up, forward]` metres from the feet.
//!
//! Only torso, pauldrons and gauntlets take the live hero material.
use super::{CamBasis, PlayableGame, RunnerMaterial, cross3, draw_quad, material, norm3};

type Quad = [[f32; 3]; 4];

pub(super) const SUIT: [f32; 3] = [0.16, 0.19, 0.26];
pub(super) const PLATE: [f32; 3] = [0.34, 0.39, 0.50];
const SHELL: [f32; 3] = [0.88, 0.92, 0.98];
const PACK: [f32; 3] = [0.95, 0.52, 0.18];
const ENERGY: [f32; 3] = [0.28, 0.96, 1.0];
pub(super) const BEACON: [f32; 3] = [1.0, 0.82, 0.30];

/// Horizontal cross-section: centre, half width and half depth.
#[derive(Clone, Copy)]
pub(super) struct Ring(pub [f32; 3], pub f32, pub f32);

#[derive(Clone, Copy)]
pub(super) enum Finish<'a> {
    /// Sun-lit flat colour.
    Lit([f32; 3]),
    /// Sun-lit live material, one full UV square per facet.
    Painted(&'a RunnerMaterial),
    /// Unshaded, so trim reads as powered on every side.
    Glow([f32; 3]),
}

/// Places runner-space solids in the world and hands each outward face to `emit`.
pub(super) struct Rig<F> {
    pub origin: [f32; 3],
    /// Sine and cosine of the yaw.
    pub facing: (f32, f32),
    pub emit: F,
}

impl<'a, F: FnMut(Quad, [f32; 3], Finish<'a>)> Rig<F> {
    fn world(&self, [x, y, f]: [f32; 3]) -> [f32; 3] {
        let (sy, cy) = self.facing;
        let [px, py, pz] = self.origin;
        [px + cy * x + sy * f, py + y, pz + sy * x - cy * f]
    }

    fn face(&mut self, local: Quad, finish: Finish<'a>) {
        let p = local.map(|v| self.world(v));
        let across: [f32; 3] = std::array::from_fn(|k| p[2][k] - p[0][k]);
        let other: [f32; 3] = std::array::from_fn(|k| p[3][k] - p[1][k]);
        let normal = norm3(cross3(across, other), [0., 1., 0.]);
        (self.emit)(p, normal, finish);
    }

    /// Closed eight-sided solid between two cross-sections, corners chamfered.
    pub(super) fn solid(&mut self, low: Ring, high: Ring, finish: Finish<'a>) {
        // Counter-clockwise from above, starting on the back left.
        let section = |Ring([x, y, f], w, d): Ring| {
            let c = w.min(d) * 0.45;
            [
                [-w + c, -d],
                [w - c, -d],
                [w, -d + c],
                [w, d - c],
                [w - c, d],
                [-w + c, d],
                [-w, d - c],
                [-w, -d + c],
            ]
            .map(|[dx, df]| [x + dx, y, f + df])
        };
        let (a, b) = (section(low), section(high));
        for i in 0..8 {
            let j = (i + 1) % 8;
            self.face([a[i], a[j], b[j], b[i]], finish);
        }
        for [i, j, k, l] in [[0, 1, 2, 3], [0, 3, 4, 7], [4, 5, 6, 7]] {
            self.face([b[i], b[j], b[k], b[l]], finish);
            self.face([a[l], a[k], a[j], a[i]], finish);
        }
    }
}

impl PlayableGame {
    pub(super) fn render_runner_avatar(
        &mut self,
        buf: &mut [u8],
        w: usize,
        h: usize,
        cam: &CamBasis,
        sun_dir: [f32; 3],
        armor: Option<&RunnerMaterial>,
    ) {
        let mut depth = std::mem::take(&mut self.depth_buf);
        self.runner_faces(armor, |p, normal, finish| {
            // A sun along the normal gives `draw_quad` full, unshaded colour.
            let (color, sun, texture) = match finish {
                Finish::Lit(color) => (color, sun_dir, None),
                Finish::Painted(texture) => (material::ARMOR, sun_dir, Some(texture)),
                Finish::Glow(color) => (color, normal, None),
            };
            draw_quad(buf, &mut depth, (w, h), cam, p, normal, color, sun, texture);
        });
        self.depth_buf = depth;
    }

    /// The posed runner as world-space faces, for either renderer.
    pub(super) fn runner_faces<'a>(
        &self,
        armor: Option<&'a RunnerMaterial>,
        emit: impl FnMut(Quad, [f32; 3], Finish<'a>),
    ) {
        let flash = self.invuln_timer > 0.0 && ((self.elapsed_secs * 18.0) as i32 % 2 == 0);
        let armor = match armor {
            _ if flash => Finish::Lit([1.0, 0.85, 0.35]),
            Some(live) => Finish::Painted(live),
            None => Finish::Lit(material::ARMOR),
        };
        let mut rig = Rig {
            origin: self.player_pos,
            facing: self.player_yaw.sin_cos(),
            emit,
        };

        // Gait fades out as the runner slows, so standing still is a neutral pose.
        let speed = self.player_vel[0].hypot(self.player_vel[2]);
        let amp = if self.grounded {
            (speed / 3.0).min(1.0)
        } else {
            0.0
        };
        let (swing_sin, swing_cos) = self.run_phase.sin_cos();
        let bob = 0.035 * swing_sin.abs() * amp;

        for side in [-1.0_f32, 1.0] {
            // Ankle and knee as [up, forward].
            let ([foot_y, foot_f], [knee_y, knee_f]) = if self.grounded {
                let swing = side * swing_sin * amp;
                let lift = (side * swing_cos).max(0.0) * amp;
                (
                    [0.02 + 0.16 * lift, 0.28 * swing],
                    [
                        0.42 + 0.07 * lift + bob * 0.5,
                        0.03 + 0.14 * swing + 0.10 * lift,
                    ],
                )
            } else if side > 0.0 {
                ([0.14, 0.22], [0.46, 0.20])
            } else {
                ([0.10, -0.22], [0.40, -0.03])
            };
            let ankle = [side * 0.17, foot_y + 0.12, foot_f];
            let knee = [side * 0.16, knee_y, knee_f];
            let hip = [side * 0.13, 0.76 + bob, 0.0];
            rig.solid(
                Ring(knee, 0.085, 0.095),
                Ring(hip, 0.11, 0.12),
                Finish::Lit(SUIT),
            );
            rig.solid(
                Ring(ankle, 0.08, 0.085),
                Ring(knee, 0.095, 0.105),
                Finish::Lit(PLATE),
            );
            let behind = |[x, y, f]: [f32; 3], d: f32| [x, y, f - d];
            rig.solid(
                Ring(behind(ankle, 0.09), 0.018, 0.01),
                Ring(behind(knee, 0.11), 0.028, 0.01),
                Finish::Glow(ENERGY),
            );
            rig.solid(
                Ring([side * 0.17, foot_y, foot_f + 0.02], 0.11, 0.15),
                Ring([side * 0.17, foot_y + 0.14, foot_f], 0.095, 0.11),
                Finish::Lit(PLATE),
            );
            rig.solid(
                Ring([side * 0.17, foot_y + 0.025, foot_f - 0.135], 0.075, 0.012),
                Ring([side * 0.17, foot_y + 0.06, foot_f - 0.135], 0.075, 0.012),
                Finish::Glow(ENERGY),
            );

            // Arms counter-swing the legs.
            let swing = if self.grounded {
                -side * swing_sin * amp
            } else {
                -side * 0.8
            };
            let shoulder = [side * 0.41, 1.17 + bob, 0.0];
            let elbow = [side * 0.48, 0.93 + bob, 0.14 * swing - 0.02];
            let [hx, hy, hf] = [
                side * 0.50,
                0.72 + bob + 0.06 * swing.abs(),
                0.24 * swing + 0.02,
            ];
            rig.solid(
                Ring(elbow, 0.065, 0.07),
                Ring(shoulder, 0.075, 0.08),
                Finish::Lit(SUIT),
            );
            rig.solid(
                Ring([hx, hy + 0.03, hf], 0.07, 0.075),
                Ring(elbow, 0.095, 0.105),
                armor,
            );
            let [ex, ey, ef] = elbow;
            rig.solid(
                Ring([ex, ey, ef], 0.102, 0.112),
                Ring([ex, ey + 0.028, ef], 0.102, 0.112),
                Finish::Glow(ENERGY),
            );
            rig.solid(
                Ring([hx, hy - 0.07, hf], 0.05, 0.055),
                Ring([hx, hy + 0.03, hf], 0.065, 0.07),
                Finish::Lit(SUIT),
            );

            // Two-tier pauldron with a powered rear rim.
            let rim = Ring([side * 0.43, 1.26 + bob, 0.0], 0.135, 0.165);
            rig.solid(
                Ring([side * 0.42, 1.14 + bob, 0.0], 0.105, 0.135),
                rim,
                armor,
            );
            rig.solid(rim, Ring([side * 0.39, 1.36 + bob, 0.0], 0.08, 0.11), armor);
            rig.solid(
                Ring([side * 0.43, 1.245 + bob, -0.17], 0.09, 0.008),
                Ring([side * 0.43, 1.275 + bob, -0.17], 0.09, 0.008),
                Finish::Glow(ENERGY),
            );
        }

        let up = |x: f32, y: f32, f: f32| [x, y + bob, f];

        // Hips, powered belt, tapered cuirass and neck.
        rig.solid(
            Ring(up(0.0, 0.70, 0.0), 0.19, 0.125),
            Ring(up(0.0, 0.86, 0.0), 0.225, 0.145),
            Finish::Lit(SUIT),
        );
        rig.solid(
            Ring(up(0.0, 0.825, 0.0), 0.235, 0.158),
            Ring(up(0.0, 0.87, 0.0), 0.238, 0.16),
            Finish::Glow(ENERGY),
        );
        rig.solid(
            Ring(up(0.0, 0.87, 0.0), 0.235, 0.155),
            Ring(up(0.0, 1.34, 0.0), 0.36, 0.20),
            armor,
        );
        rig.solid(
            Ring(up(0.0, 1.33, 0.0), 0.10, 0.10),
            Ring(up(0.0, 1.45, 0.0), 0.10, 0.10),
            Finish::Lit(SUIT),
        );

        // Survey pack: faceted shell, diamond power cell and twin thrusters.
        let waist = Ring(up(0.0, 1.00, -0.27), 0.165, 0.09);
        rig.solid(
            Ring(up(0.0, 0.90, -0.24), 0.12, 0.07),
            waist,
            Finish::Lit(PACK),
        );
        rig.solid(
            waist,
            Ring(up(0.0, 1.30, -0.26), 0.135, 0.08),
            Finish::Lit(PACK),
        );
        let cell = Ring(up(0.0, 1.11, -0.365), 0.06, 0.012);
        rig.solid(
            Ring(up(0.0, 1.00, -0.365), 0.012, 0.012),
            cell,
            Finish::Glow(ENERGY),
        );
        rig.solid(
            cell,
            Ring(up(0.0, 1.24, -0.355), 0.012, 0.012),
            Finish::Glow(ENERGY),
        );
        for x in [-0.09, 0.09] {
            rig.solid(
                Ring(up(x, 0.80, -0.27), 0.062, 0.062),
                Ring(up(x, 0.92, -0.26), 0.045, 0.045),
                Finish::Lit(PLATE),
            );
            rig.solid(
                Ring(up(x, 0.77, -0.27), 0.028, 0.028),
                Ring(up(x, 0.80, -0.27), 0.045, 0.045),
                Finish::Glow(ENERGY),
            );
        }
        rig.solid(
            Ring(up(0.14, 1.28, -0.30), 0.016, 0.016),
            Ring(up(0.16, 1.86, -0.34), 0.012, 0.012),
            Finish::Lit(PLATE),
        );
        let lamp = Ring(up(0.16, 1.90, -0.34), 0.038, 0.038);
        rig.solid(
            Ring(up(0.16, 1.86, -0.34), 0.012, 0.012),
            lamp,
            Finish::Glow(BEACON),
        );
        rig.solid(
            lamp,
            Ring(up(0.16, 1.95, -0.34), 0.012, 0.012),
            Finish::Glow(BEACON),
        );

        // Domed helmet, visor, crest, ear pods and rear light bar.
        let jaw = Ring(up(0.0, 1.52, 0.0), 0.225, 0.225);
        let brow = Ring(up(0.0, 1.70, 0.0), 0.215, 0.215);
        rig.solid(
            Ring(up(0.0, 1.42, 0.0), 0.15, 0.15),
            jaw,
            Finish::Lit(PLATE),
        );
        rig.solid(jaw, brow, Finish::Lit(SHELL));
        rig.solid(
            brow,
            Ring(up(0.0, 1.82, -0.01), 0.11, 0.12),
            Finish::Lit(SHELL),
        );
        rig.solid(
            Ring(up(0.0, 1.55, 0.195), 0.155, 0.05),
            Ring(up(0.0, 1.66, 0.19), 0.165, 0.05),
            Finish::Glow(ENERGY),
        );
        rig.solid(
            Ring(up(0.0, 1.74, -0.04), 0.035, 0.18),
            Ring(up(0.0, 1.90, -0.11), 0.022, 0.07),
            Finish::Lit(PACK),
        );
        for x in [-0.235, 0.235] {
            rig.solid(
                Ring(up(x, 1.53, -0.01), 0.04, 0.075),
                Ring(up(x, 1.68, -0.01), 0.032, 0.055),
                Finish::Lit(PACK),
            );
        }
        rig.solid(
            Ring(up(0.0, 1.545, -0.232), 0.11, 0.008),
            Ring(up(0.0, 1.58, -0.232), 0.11, 0.008),
            Finish::Glow(ENERGY),
        );
    }
}
