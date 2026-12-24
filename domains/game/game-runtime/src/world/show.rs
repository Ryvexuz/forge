//! Hands a [`Picture`] to the renderer in `gpu::scene`.
//!
//! That renderer does not read model files yet, so this turns their triangles and plain material
//! colours into its meshes. Models that play a clip are bent here, on the CPU. Textures of models
//! and of the sky are not drawn; [`Show::take_notes`] says so once for each level.

use std::collections::BTreeMap;
use std::rc::Rc;

use foundation::vec::Vec3;
use gpu::scene::{
    Camera, Clouds, Cone, Environment, Frame, Instance, Material, Mesh, PointLight, SceneRenderer,
    Soup, Surface, Vertex, World,
};
use live_link::level_document::{LightKind, Sky};
use scene::gltf::{GlbAlphaMode, GlbMaterial, GlbPrimitive, import_glb};

use super::game::Game;
use super::ground::Ground;
use super::letters::Letters;
use super::models::{Model, Rows};
use super::picture::Picture;
use super::project::LoadedLevel;

/// The renderer's daylight in terms of the format's default sun, which has intensity 3.
const SUN: f32 = 1.6;
/// The format's default sky strength, which the renderer calls 1.
const SKY: f32 = 0.3;
/// Radius of a lamp in metres. The format does not have one.
const LAMP: f32 = 0.05;

/// A piece of a model with one material.
struct Part {
    mesh: u32,
    material: u32,
    bent: Option<Bent>,
}

/// What a clip needs to bend a piece: three corners for each triangle.
struct Bent {
    corners: Vec<(Vertex, [u16; 4], [f32; 4])>,
}

/// What the renderer has of a level, and room for what changes in every frame.
#[derive(Default)]
pub struct Show {
    level: Option<Rc<LoadedLevel>>,
    models: BTreeMap<String, Vec<Part>>,
    ground: Option<Instance>,
    instances: Vec<Instance>,
    soups: Vec<Soup>,
    lights: Vec<PointLight>,
    letters: Letters,
    notes: Vec<String>,
}

impl Show {
    /// Uploads the level the game is in, if it is not there yet.
    pub fn sync(&mut self, game: &Game, renderer: &mut SceneRenderer) -> Result<(), String> {
        let level = &game.world().level;
        if self
            .level
            .as_ref()
            .is_some_and(|loaded| Rc::ptr_eq(loaded, level))
        {
            return Ok(());
        }
        let world = self.build(level)?;
        renderer.load(&world).map_err(|e| e.to_string())?;
        self.level = Some(level.clone());
        Ok(())
    }

    /// Makes the next [`Show::sync`] upload the level again, for a new renderer.
    pub fn forget(&mut self) {
        self.level = None;
    }

    /// What is in the level but not in the picture.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    fn build(&mut self, level: &LoadedLevel) -> Result<World, String> {
        self.models.clear();
        self.ground = None;
        let mut world = World {
            // For ground and for pieces that name no material.
            materials: vec![Material::default()],
            ..World::default()
        };
        for (name, model) in &level.models {
            let (parts, textured) =
                add_model(&mut world, model).map_err(|e| format!("model `{name}`: {e}"))?;
            self.models.insert(name.clone(), parts);
            if textured {
                self.notes.push(format!(
                    "model `{name}` is drawn without its textures, which the renderer cannot read yet"
                ));
            }
        }
        if let Some(ground) = &level.ground {
            let mesh = world.meshes.len() as u32;
            world.meshes.push(ground_mesh(ground));
            let material = world.materials.len() as u32;
            world.materials.push(Material::from(Surface {
                base_color: [0.16, 0.20, 0.09],
                accent: Some([0.24, 0.22, 0.13]),
                roughness: 0.95,
                ..Surface::default()
            }));
            self.ground = Some(Instance::at(mesh, material, [0.0; 3]));
        }
        if let Some(texture) = &level.document.world.sky.texture {
            self.notes.push(format!(
                "the sky is drawn in its two colours instead of `{texture}`, which the renderer cannot show yet"
            ));
        }
        Ok(world)
    }

    /// Describes one image of `width` by `height` pixels. `seconds` moves the clouds.
    pub fn frame(
        &mut self,
        picture: &Picture<'_>,
        (width, height): (u32, u32),
        seconds: f32,
    ) -> Frame<'_> {
        self.instances.clear();
        self.instances.extend(self.ground);
        self.soups.clear();
        for shown in &picture.models {
            // A level loads only with every model it uses.
            for part in self.models.get(shown.model).into_iter().flatten() {
                match (&part.bent, &shown.joints) {
                    (Some(bent), Some(joints)) => self.soups.push(Soup {
                        material: part.material,
                        vertices: bent.posed(&shown.place, joints),
                    }),
                    _ => self.instances.push(Instance {
                        mesh: part.mesh,
                        material: part.material,
                        transform: shown.place,
                    }),
                }
            }
        }
        let mut environment = environment(picture);
        let mut sun = picture.sun.is_some();
        self.lights.clear();
        for light in &picture.lights {
            let color = light.color.to_array();
            let lamp = |range, cone| PointLight {
                position: light.position.to_array(),
                color,
                range,
                radius: LAMP,
                cone,
            };
            match light.kind {
                LightKind::Point { range } => self.lights.push(lamp(range, None)),
                LightKind::Spot {
                    range,
                    inner,
                    outer,
                } => {
                    let cone = Cone {
                        direction: light.direction.to_array(),
                        inner: inner.to_radians(),
                        outer: outer.to_radians(),
                    };
                    self.lights.push(lamp(range, Some(cone)));
                }
                // One light can stand in for a missing sun.
                LightKind::Directional if !sun => {
                    sun = true;
                    environment.sun.direction = (light.direction * -1.0).to_array();
                    environment.sun.color = (light.color * SUN).to_array();
                }
                LightKind::Directional => {
                    let note = "only one directional light is drawn, the sun if the level has one";
                    if !self.notes.iter().any(|n| n == note) {
                        self.notes.push(note.to_owned());
                    }
                }
            }
        }
        let view = &picture.view;
        let camera = Camera {
            eye: view.eye.to_array(),
            forward: view.forward.to_array(),
            up: view.up.to_array(),
            fov_y: view.fov_y,
            near: view.near,
        };
        Frame {
            time: seconds,
            instances: &self.instances,
            soups: &self.soups,
            lights: &self.lights,
            overlay: self
                .letters
                .draw(&picture.lines, width as usize, height as usize),
            ..Frame::new(camera, environment)
        }
    }
}

fn environment(picture: &Picture<'_>) -> Environment {
    let Sky {
        top,
        horizon,
        ambient,
        ..
    } = *picture.sky;
    let mut out = Environment::default();
    match picture.sun {
        Some(sun) => {
            out.sun.direction = sun.direction.map(|v| -v);
            out.sun.color = sun.color.map(|v| v * sun.intensity * SUN);
        }
        None => {
            out.sun.color = [0.0; 3];
            out.sky.disc = 0.0;
            out.sky.glow_strength = 0.0;
        }
    }
    out.sky.zenith = top;
    out.sky.horizon = horizon;
    out.sky.haze = horizon;
    out.sky.ambient = ambient / SKY;
    out.sky.clouds = out.sky.clouds.map(|clouds| Clouds {
        cover: 0.25,
        ..clouds
    });
    match picture.fog {
        Some(fog) => {
            // Distance fades into the band along the horizon, so that takes the colour.
            out.sky.haze = fog.color;
            out.fog.start = fog.start;
            out.fog.range = 1.0 / fog.density.max(1e-6);
            out.fog.limit = 1.0;
            out.fog.falloff = 0.0;
        }
        None => out.fog.limit = 0.0,
    }
    out
}

/// Adds the meshes and materials of a model. Also returns whether it has textures.
fn add_model(world: &mut World, model: &Model) -> Result<(Vec<Part>, bool), String> {
    let document = import_glb(&model.glb).map_err(|e| e.to_string())?;
    let first = world.materials.len() as u32;
    world
        .materials
        .extend(document.materials.iter().map(material));
    let mut parts = Vec::new();
    for node in &document.nodes {
        let Some(mesh) = node.mesh.and_then(|mesh| document.meshes.get(mesh)) else {
            continue;
        };
        // The joints alone place what hangs on a skeleton.
        let place: Option<Rows> = node
            .skin
            .is_none()
            .then(|| std::array::from_fn(|row| node.world_matrix[row].map(|v| v as f32)));
        for primitive in &mesh.primitives {
            let vertices = vertices(primitive, place.as_ref());
            let skinned = node.skin.is_some()
                && primitive.joints.len() == vertices.len()
                && primitive.weights.len() == vertices.len();
            let bent = skinned.then(|| Bent {
                corners: primitive
                    .indices
                    .iter()
                    .map(|&index| {
                        let index = index as usize;
                        (
                            vertices[index],
                            primitive.joints[index],
                            primitive.weights[index],
                        )
                    })
                    .collect(),
            });
            parts.push(Part {
                mesh: world.meshes.len() as u32,
                material: primitive.material.map_or(0, |m| first + m as u32),
                bent,
            });
            world.meshes.push(Mesh {
                vertices,
                indices: primitive.indices.clone(),
            });
        }
    }
    Ok((parts, !document.textures.is_empty()))
}

fn material(from: &GlbMaterial) -> Material {
    let [r, g, b, alpha] = from.base_color_factor;
    Material {
        opacity: if from.alpha_mode == GlbAlphaMode::Blend {
            alpha
        } else {
            1.0
        },
        ..Material::from(Surface {
            base_color: [r, g, b],
            roughness: from.roughness_factor,
            metallic: from.metallic_factor,
            emissive: from.emissive_factor,
            ..Surface::default()
        })
    }
}

fn vertices(primitive: &GlbPrimitive, place: Option<&Rows>) -> Vec<Vertex> {
    let positions = &primitive.positions;
    let normals = if primitive.normals.len() == positions.len() {
        primitive.normals.clone()
    } else {
        smooth_normals(positions, &primitive.indices)
    };
    let corners = positions.iter().zip(normals).enumerate();
    corners
        .map(|(index, (position, normal))| {
            let mut vertex = match place {
                Some(rows) => moved(rows, *position, normal),
                None => Vertex::new(*position, normal),
            };
            if let Some(uv) = primitive.texcoords.get(index) {
                vertex.uv = *uv;
            }
            vertex
        })
        .collect()
}

fn smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut sums = vec![Vec3::ZERO; positions.len()];
    for corners in indices.as_chunks::<3>().0 {
        let [a, b, c] = corners.map(|i| Vec3::from_array(positions[i as usize]));
        let face = (b - a).cross(c - a);
        for &index in corners {
            sums[index as usize] += face;
        }
    }
    sums.into_iter()
        .map(|sum| {
            if sum.length() > 0.0 {
                sum.normalize()
            } else {
                Vec3::Y
            }
            .to_array()
        })
        .collect()
}

/// Moves a corner by an affine matrix. The normal gets the matrix that keeps it at right angles to
/// its surface when the scale is uneven.
fn moved(rows: &Rows, position: [f32; 3], normal: [f32; 3]) -> Vertex {
    let [x, y, z] = rows.map(|[a, b, c, _]| Vec3::new(a, b, c));
    let p = Vec3::from_array(position);
    let n = Vec3::from_array(normal);
    let turned = Vec3::new(y.cross(z).dot(n), z.cross(x).dot(n), x.cross(y).dot(n));
    let mirrored = x.dot(y.cross(z)) < 0.0;
    let length = turned.length();
    let turned = if length > 0.0 {
        turned * (if mirrored { -1.0 } else { 1.0 } / length)
    } else {
        n
    };
    let at = [
        x.dot(p) + rows[0][3],
        y.dot(p) + rows[1][3],
        z.dot(p) + rows[2][3],
    ];
    Vertex::new(at, turned.to_array())
}

impl Bent {
    /// World-space triangles of the piece in the pose that `joints` describe.
    fn posed(&self, place: &Rows, joints: &[Rows]) -> Vec<Vertex> {
        let joints: Vec<Rows> = joints.iter().map(|joint| after(place, joint)).collect();
        let bend = |(vertex, on, weights): &(Vertex, [u16; 4], [f32; 4])| {
            let mut mixed: Rows = [[0.0; 4]; 3];
            let total: f32 = weights.iter().sum();
            for (joint, weight) in on.iter().zip(weights) {
                // Files are checked for this when they load.
                let Some(joint) = joints.get(usize::from(*joint)) else {
                    continue;
                };
                for (out, row) in mixed.iter_mut().flatten().zip(joint.iter().flatten()) {
                    *out += row * weight / total.max(1e-6);
                }
            }
            Vertex {
                uv: vertex.uv,
                ..moved(&mixed, vertex.position, vertex.normal)
            }
        };
        self.corners.iter().map(bend).collect()
    }
}

/// The matrix that does what `first` does and then what `then` does.
fn after(then: &Rows, first: &Rows) -> Rows {
    std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            let turned: f32 = (0..3).map(|k| then[row][k] * first[k][column]).sum();
            turned + if column == 3 { then[row][3] } else { 0.0 }
        })
    })
}

fn ground_mesh(ground: &Ground) -> Mesh {
    let triangles = ground.triangles();
    let positions: Vec<[f32; 3]> = triangles.vertices.iter().map(|v| v.to_array()).collect();
    let indices: Vec<u32> = triangles.indices.into_iter().flatten().collect();
    let normals = smooth_normals(&positions, &indices);
    let vertices = positions.into_iter().zip(normals);
    Mesh {
        vertices: vertices.map(|(p, n)| Vertex::new(p, n)).collect(),
        indices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normals_stay_upright_on_their_surface() {
        // Twice as wide as high: the normal of a 45 degree slope leans towards the height.
        let wide: Rows = [
            [2.0, 0.0, 0.0, 5.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let vertex = moved(&wide, [1.0, 1.0, 0.0], [1.0, 1.0, 0.0]);
        assert_eq!(vertex.position, [7.0, 1.0, 0.0]);
        let along = Vec3::new(2.0, -1.0, 0.0);
        let normal = Vec3::from_array(vertex.normal);
        assert!(normal.dot(along).abs() < 1e-6 && normal.y > normal.x);
        // Mirroring turns triangles inside out but not the outside of the thing.
        let mut mirrored = wide;
        mirrored[0][0] = -2.0;
        assert!(moved(&mirrored, [1.0; 3], [1.0, 0.0, 0.0]).normal[0] < 0.0);
    }

    #[test]
    fn matrices_are_applied_in_order() {
        let up: Rows = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 3.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let mut double = up;
        double[0][0] = 2.0;
        double[1] = [0.0, 2.0, 0.0, 0.0];
        double[2][2] = 2.0;
        assert_eq!(
            moved(&after(&double, &up), [0.0; 3], [0.0, 1.0, 0.0]).position,
            [0.0, 6.0, 0.0]
        );
        assert_eq!(
            moved(&after(&up, &double), [0.0; 3], [0.0, 1.0, 0.0]).position,
            [0.0, 3.0, 0.0]
        );
    }
}
