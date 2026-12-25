//! Everything that moves, rebuilt each frame from the same game state the CPU renderer reads.
use super::super::runner::{Finish, SUIT};
use super::super::{PlayableGame, cell_to_world, jewel, material};
use super::level::{CUBE, DRONE, DRONE_GLOW, GEM, OCTAHEDRON, quad};
use super::look::{BOX, CLOTH, GLOW, JEWEL, MARKER, PLATE};
use super::{ALERT, Vec3, linear, paint};
use gpu::scene::{Instance, PointLight, Soup, Sprite};
use std::f32::consts::PI;

/// Display colour of everything that runs on the runner's kind of energy.
const PULSE: Vec3 = [0.20, 0.85, 1.0];

pub(super) struct Actors {
    pub instances: Vec<Instance>,
    /// The runner, by finish.
    pub soups: [Soup; 3],
    pub lights: Vec<PointLight>,
    pub sprites: Vec<Sprite>,
}

impl Default for Actors {
    fn default() -> Self {
        let soup = |material| Soup {
            material,
            vertices: Vec::new(),
        };
        Self {
            instances: Vec::new(),
            soups: [soup(CLOTH), soup(PLATE), soup(GLOW)],
            lights: Vec::new(),
            sprites: Vec::new(),
        }
    }
}

fn light(position: Vec3, color: Vec3, strength: f32, range: f32) -> PointLight {
    let color = color.map(|v| v * strength * PI);
    PointLight {
        position,
        color,
        range,
        radius: 0.3,
        ..PointLight::default()
    }
}

impl Actors {
    pub(super) fn gather(&mut self, game: &PlayableGame) {
        self.instances.clear();
        self.lights.clear();
        self.sprites.clear();
        self.runner(game);
        self.drones(game);
        self.pickups(game);
        self.solved_box(game);
        self.particles(game);
    }

    fn runner(&mut self, game: &PlayableGame) {
        for soup in &mut self.soups {
            soup.vertices.clear();
        }
        let [cloth, plate, glow] = &mut self.soups;
        game.runner_faces(None, |p, n, finish| {
            let (out, color) = match finish {
                Finish::Glow(color) => (&mut *glow, linear(color)),
                Finish::Lit(color) if color == SUIT => (&mut *cloth, paint(color)),
                Finish::Lit(color) => (&mut *plate, paint(color)),
                // Live materials belong to the Studio preview, which draws on the CPU.
                Finish::Painted(_) => (&mut *plate, paint(material::ARMOR)),
            };
            quad(&mut out.vertices, p, n, color);
        });
        let [x, y, z] = game.player_pos;
        self.lights.push(light([x, y + 0.9, z], PULSE, 0.3, 3.2));
        // The pack thrusters flare while airborne.
        if !game.grounded {
            let (sy, cy) = game.player_yaw.sin_cos();
            for side in [-0.09, 0.09] {
                self.sprites.push(Sprite {
                    position: [
                        x + cy * side - sy * 0.27,
                        y + 0.70,
                        z + sy * side + cy * 0.27,
                    ],
                    radius: 0.19,
                    color: PULSE.map(|v| v * 0.7),
                    cover: 0.0,
                });
            }
        }
    }

    fn drones(&mut self, game: &PlayableGame) {
        for drone in &game.drones {
            let hover = (game.elapsed_secs * 4.2 + drone.id as f32 * 1.4).sin() * 0.12;
            let [x, y, z] = drone.pos;
            for (mesh, material) in [(DRONE, PLATE), (DRONE_GLOW, GLOW)] {
                self.instances
                    .push(Instance::at(mesh, material, [x, y + hover, z]).turned(-drone.yaw));
            }
            self.lights
                .push(light([x, y + hover - 0.35, z], ALERT, 1.2, 4.5));
            if let Some(&(column, row)) = drone.path.get(drone.path_cursor) {
                let [x, z] = cell_to_world(column, row);
                let marker = [x, game.terrain_height_at(x, z) + 0.45, z];
                self.instances.push(
                    Instance::at(OCTAHEDRON, MARKER, marker)
                        .turned(-game.elapsed_secs * 4.5)
                        .scaled([0.16, 0.26, 0.16]),
                );
            }
        }
    }

    fn pickups(&mut self, game: &PlayableGame) {
        for crystal in game.crystals.iter().filter(|c| !c.collected) {
            let [x, y, z] = crystal.pos;
            let center = [x, y + jewel::bob(game.elapsed_secs, crystal.id), z];
            if game.habit {
                // Habit levels keep the plain octahedron and its beacon spire.
                let spin = game.elapsed_secs * 2.4 + crystal.id as f32 * 0.7;
                let spire = [center[0], center[1] + 1.8, center[2]];
                self.instances.extend([
                    Instance::at(OCTAHEDRON, JEWEL, center)
                        .turned(-spin)
                        .scaled([0.62, 1.05, 0.62]),
                    Instance::at(OCTAHEDRON, JEWEL, spire)
                        .turned(spin * 1.5)
                        .scaled([0.16, 0.75, 0.16]),
                ]);
            } else {
                let spin = game.elapsed_secs * 1.5 + crystal.id as f32 * 0.7;
                self.instances
                    .push(Instance::at(GEM, JEWEL, center).turned(-spin));
            }
            let pulse = 0.86 + 0.14 * (game.elapsed_secs * 2.2 + crystal.id as f32 * 1.3).sin();
            self.sprites.push(Sprite {
                position: center,
                radius: 1.9,
                color: PULSE.map(|v| v * 0.15 * pulse),
                cover: 0.0,
            });
            self.lights.push(light(
                [center[0], center[1] - 0.2, center[2]],
                PULSE,
                1.2 * pulse,
                4.6,
            ));
        }
    }

    /// The one box a host may simulate and hand to the game.
    fn solved_box(&mut self, game: &PlayableGame) {
        let Some(solved) = game.solved_box else {
            return;
        };
        let Some(entity) = game.world.entities.get(&solved.entity_id) else {
            return;
        };
        // The unit cube, with the box's half axes as columns.
        let transform = std::array::from_fn(|r| {
            let [x, y, z] = solved.half_axes.map(|axis| axis[r]);
            [x, y, z, entity.pos[r] as f32]
        });
        self.instances.push(Instance {
            mesh: CUBE,
            material: BOX,
            transform,
            takes: u8::MAX,
        });
    }

    fn particles(&mut self, game: &PlayableGame) {
        for p in game.vfx_bursts.iter().flat_map(|burst| &burst.particles) {
            let fade = (1.0 - p.age / p.life.max(1e-3)).clamp(0.0, 1.0);
            let [r, g, b] = p.color;
            let colorful = r.max(g).max(b) - r.min(g).min(b) > 0.35;
            self.sprites.push(if colorful {
                // Sparks: a hot core that shrinks as it dies.
                Sprite {
                    position: p.pos,
                    radius: p.size * (0.45 + 0.55 * fade),
                    color: p.color.map(|v| (v * v * 1.5 + 0.08) * fade),
                    cover: 0.0,
                }
            } else {
                // Dust: spreads and thins out.
                Sprite {
                    position: p.pos,
                    radius: p.size * (1.4 + 2.6 * (1.0 - fade)),
                    color: p.color.map(|v| v * 0.62),
                    cover: 0.34 * fade,
                }
            });
        }
    }
}
