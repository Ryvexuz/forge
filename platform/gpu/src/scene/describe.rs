//! Plain data that describes a scene. Nothing here touches the GPU.
use super::{ModelId, Rows, Texture, Vec3, unit};

/// One corner of a mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// Multiplies the material's base and emissive colour, 0 to 1.
    pub color: [f32; 3],
    /// Baked share of the sky this point can see, 0 to 1.
    pub openness: f32,
}

impl Vertex {
    #[must_use]
    pub const fn new(position: [f32; 3], normal: [f32; 3]) -> Self {
        Self {
            position,
            normal,
            uv: [0.0; 2],
            color: [1.0; 3],
            openness: 1.0,
        }
    }

    #[must_use]
    pub const fn with_color(self, color: [f32; 3]) -> Self {
        Self { color, ..self }
    }
}

/// Indexed triangles. Both sides are drawn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

impl Mesh {
    /// Axis-aligned box around the origin with flat faces.
    #[must_use]
    pub fn cuboid(half: [f32; 3]) -> Self {
        let mut mesh = Self::default();
        for (axis, sign) in (0..6).map(|f| (f / 2, if f % 2 == 0 { -1.0 } else { 1.0 })) {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let first = mesh.vertices.len() as u32;
            for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let mut dir = [0.0; 3];
                (dir[axis], dir[u], dir[v]) = (sign, a, b);
                let mut normal = [0.0; 3];
                normal[axis] = sign;
                mesh.vertices.push(Vertex {
                    uv: [0.5 + 0.5 * a, 0.5 + 0.5 * b],
                    ..Vertex::new(std::array::from_fn(|k| dir[k] * half[k]), normal)
                });
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|i| first + i));
        }
        mesh
    }

    /// Smooth sphere around the origin.
    #[must_use]
    pub fn sphere(radius: f32, rings: u32) -> Self {
        let (rings, sides) = (rings.max(2), rings.max(2) * 2);
        let mut mesh = Self::default();
        for ring in 0..=rings {
            let v = ring as f32 / rings as f32;
            let (sin_t, cos_t) = (v * std::f32::consts::PI).sin_cos();
            for side in 0..=sides {
                let u = side as f32 / sides as f32;
                let (s, c) = (u * std::f32::consts::TAU).sin_cos();
                let n = [sin_t * c, cos_t, sin_t * s];
                mesh.vertices.push(Vertex {
                    uv: [u, v],
                    ..Vertex::new(n.map(|v| v * radius), n)
                });
            }
        }
        for ring in 0..rings {
            for side in 0..sides {
                let a = ring * (sides + 1) + side;
                let b = a + sides + 1;
                mesh.indices.extend([a, b, a + 1, a + 1, b, b + 1]);
            }
        }
        mesh
    }
}

/// How a texture is laid over a mesh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Projection {
    /// Along the mesh's own texture coordinates.
    #[default]
    Uv,
    /// Along the three world axes, so it needs no coordinates and never slides or stretches. A
    /// second, larger copy keeps detail in the middle distance.
    World,
}

/// A texture as one surface uses it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceTexture {
    /// Index into [`World::textures`].
    pub index: u32,
    pub projection: Projection,
    /// Size of one repeat: metres for [`Projection::World`], UV units for [`Projection::Uv`].
    pub tile: f32,
    /// Strength of the normal map. One is the texture as authored.
    pub relief: f32,
}

/// Colour and response to light, in glTF metallic-roughness terms.
///
/// Fill unused fields from [`Default`], so that later additions such as sheen stay compatible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    pub base_color: [f32; 3],
    /// Second colour that broad world-space noise blends in, so large areas do not look uniform.
    pub accent: Option<[f32; 3]>,
    pub roughness: f32,
    pub metallic: f32,
    /// Radiance given off.
    pub emissive: [f32; 3],
    /// Shows [`Self::emissive`] only where the texture is lower than this height.
    pub emissive_below: Option<f32>,
    pub texture: Option<SurfaceTexture>,
}

impl Default for Surface {
    fn default() -> Self {
        Self {
            base_color: [0.8; 3],
            accent: None,
            roughness: 0.6,
            metallic: 0.0,
            emissive: [0.0; 3],
            emissive_below: None,
            texture: None,
        }
    }
}

/// A surface that lies over the others where the ground's height and slope call for it: snow on
/// tops, rock on cliffs, moss on whatever faces up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cover {
    pub surface: Surface,
    /// World heights at which the cover starts and is complete. Swap them to fade out upwards.
    pub height: Option<[f32; 2]>,
    /// The same for slope: one minus the vertical part of the normal, 0 when level.
    pub slope: Option<[f32; 2]>,
    /// How far noise moves the height border up and down, in metres.
    pub ragged: f32,
}

/// What a mesh instance is made of.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub surface: Surface,
    /// Up to [`super::MAX_COVERS`], lowest first.
    pub covers: Vec<Cover>,
    /// Sunlight that passes through thin parts such as leaves and cloth, 0 to 1.
    pub translucency: f32,
    /// Below one the material is blended over the scene, sorted by instance and without a shadow.
    /// Every surface in the line of sight counts, so a closed shape hides more than a sheet.
    pub opacity: f32,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            surface: Surface::default(),
            covers: Vec::new(),
            translucency: 0.0,
            opacity: 1.0,
        }
    }
}

impl From<Surface> for Material {
    fn from(surface: Surface) -> Self {
        Self {
            surface,
            ..Self::default()
        }
    }
}

/// One placement of a mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Instance {
    /// Index into [`World::meshes`].
    pub mesh: u32,
    /// Index into [`World::materials`].
    pub material: u32,
    /// Rows of the affine matrix from mesh to world space.
    pub transform: [[f32; 4]; 3],
}

impl Instance {
    #[must_use]
    pub const fn at(mesh: u32, material: u32, [x, y, z]: [f32; 3]) -> Self {
        let transform = [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z]];
        Self {
            mesh,
            material,
            transform,
        }
    }

    /// Turns the mesh about its own vertical axis. Positive takes +X towards -Z.
    #[must_use]
    pub fn turned(mut self, yaw: f32) -> Self {
        let (s, c) = yaw.sin_cos();
        for row in &mut self.transform {
            let [x, _, z, _] = *row;
            (row[0], row[2]) = (x * c - z * s, x * s + z * c);
        }
        self
    }

    #[must_use]
    pub fn scaled(mut self, scale: [f32; 3]) -> Self {
        for row in &mut self.transform {
            for (v, s) in row.iter_mut().zip(scale) {
                *v *= s;
            }
        }
        self
    }
}

/// One appearance of a model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed<'a> {
    pub model: ModelId,
    /// From the model to the world.
    pub transform: Rows,
    /// For each joint of the model, the matrix from the model at rest to its pose. When empty the
    /// model keeps the pose of its file.
    pub joints: &'a [Rows],
    /// How much of each morph target to add. When empty the weights of the file apply.
    pub weights: &'a [f32],
    /// Expected to stay where it is. Its far shadow is then kept from frame to frame and only
    /// drawn again when something that is still changes. What moves has no shadow beyond a third
    /// of [`Sun::shadow_distance`].
    pub still: bool,
}

impl Placed<'_> {
    #[must_use]
    pub const fn new(model: ModelId, transform: Rows) -> Self {
        Self {
            model,
            transform,
            joints: &[],
            weights: &[],
            still: false,
        }
    }
}

/// World-space triangles that are rebuilt every frame, three vertices each.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Soup {
    pub material: u32,
    pub vertices: Vec<Vertex>,
}

/// One blade of grass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blade {
    pub root: [f32; 3],
    pub yaw: f32,
    /// Metres, up to one.
    pub height: f32,
    /// -1 to 1.
    pub lean: f32,
    /// Colour at the tip. The root is darker.
    pub color: [f32; 3],
}

/// Baked light on a regular grid, blended between samples. Without one the sky lights everything
/// evenly.
#[derive(Clone, Debug, PartialEq)]
pub struct LightVolume {
    /// Centre of the first sample.
    pub origin: [f32; 3],
    pub spacing: f32,
    /// Samples along x, y and z. X varies fastest.
    pub size: [u32; 3],
    /// Bounced light as reflected by a white surface, then the visible share of the sky.
    pub samples: Vec<[f32; 4]>,
}

/// Everything that stays on the GPU until the next [`super::SceneRenderer::load`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    /// Square textures that all have the same power-of-two size.
    pub textures: Vec<Texture>,
    /// Things that never move.
    pub instances: Vec<Instance>,
    pub grass: Vec<Blade>,
    pub light_volume: Option<LightVolume>,
}

/// A perspective camera with a vertical field of view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub eye: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    /// Radians.
    pub fov_y: f32,
    pub near: f32,
}

impl Camera {
    #[must_use]
    pub fn look_at(eye: [f32; 3], target: [f32; 3], fov_y: f32) -> Self {
        Self {
            eye,
            forward: unit(super::sub(target, eye), [0.0, 0.0, -1.0]),
            up: [0.0, 1.0, 0.0],
            fov_y,
            near: 0.1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    /// Towards the sun.
    pub direction: [f32; 3],
    /// Irradiance on a surface that faces it.
    pub color: [f32; 3],
    /// Shadows reach this far from the camera.
    pub shadow_distance: f32,
    /// Half its width in the sky, in radians. The real one has 0.0047. Shadows get softer with
    /// the distance from what casts them by as much, with [`super::Quality::soft_shadows`].
    pub size: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clouds {
    pub color: [f32; 3],
    /// 0 is a clear sky, 1 is overcast.
    pub cover: f32,
}

/// How the panorama of [`super::SceneRenderer::set_panorama`] surrounds the scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surrounded {
    /// Turns the picture about the vertical, in radians. Positive takes +X towards -Z.
    pub turn: f32,
    /// Scales its light.
    pub strength: f32,
}

impl Default for Surrounded {
    fn default() -> Self {
        Self {
            turn: 0.0,
            strength: 1.0,
        }
    }
}

/// A painted sky that also lights the scene and colours the distance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sky {
    pub zenith: [f32; 3],
    pub horizon: [f32; 3],
    /// Seen below the horizon where there is no ground.
    pub below: [f32; 3],
    /// Thin band along the horizon that distant ground fades into.
    pub haze: [f32; 3],
    /// Scattered light around the sun.
    pub glow: [f32; 3],
    /// Strength of that light, and radiance of the sun's disc. Zero leaves the sky plain.
    pub glow_strength: f32,
    pub disc: f32,
    pub clouds: Option<Clouds>,
    /// Radiance that reaches downward faces from the ground.
    pub ground: [f32; 3],
    /// Scales all light from the sky and the ground.
    pub ambient: f32,
    /// How much of its colour the light from the painted sky keeps, 0 to 1. Eyes and cameras
    /// adapt to blue shade, and a painted sky is often deeper in colour than a real one.
    pub tint: f32,
    /// Shows a panorama and takes light from it in place of the colours above.
    pub panorama: Option<Surrounded>,
}

/// Distance fades into the sky behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
    /// Metres before it starts, and over which it builds up.
    pub start: f32,
    pub range: f32,
    /// Share of the sky at full strength. Zero turns fog off.
    pub limit: f32,
    /// Height of its floor, and how fast it thins per metre above that.
    pub floor: f32,
    pub falloff: f32,
}

/// How light of any strength becomes a colour that a screen can show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    /// Khronos PBR Neutral, which keeps base colours as they are.
    #[default]
    Neutral,
    /// The ACES film curve in the fit of Stephen Hill, with middle grey kept in place. Softer in
    /// highlights and paler in deep colours.
    Film,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Post {
    pub exposure: f32,
    pub tone: Tone,
    pub bloom: f32,
    pub saturation: f32,
    pub contrast: f32,
    /// Darkening at the corners.
    pub vignette: f32,
    /// Strength of screen-space ambient occlusion, 0 to 1.
    pub occlusion: f32,
}

/// Light, air and finishing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    pub sun: Sun,
    pub sky: Sky,
    pub fog: Fog,
    pub post: Post,
    /// Metres per second along x and z. Moves grass.
    pub wind: [f32; 2],
}

impl Default for Environment {
    /// A clear day with nothing stylised.
    fn default() -> Self {
        Self {
            sun: Sun {
                direction: [0.45, 0.85, 0.30],
                color: [7.4, 6.9, 6.2],
                shadow_distance: 120.0,
                size: 0.0047,
            },
            sky: Sky {
                zenith: [0.10, 0.23, 0.52],
                horizon: [0.42, 0.56, 0.74],
                below: [0.20, 0.23, 0.27],
                haze: [0.56, 0.66, 0.78],
                glow: [1.0, 0.92, 0.78],
                glow_strength: 0.7,
                disc: 14.0,
                clouds: Some(Clouds {
                    color: [0.92, 0.93, 0.95],
                    cover: 0.4,
                }),
                ground: [0.13, 0.13, 0.12],
                ambient: 1.0,
                tint: 1.0,
                panorama: None,
            },
            fog: Fog {
                start: 40.0,
                range: 400.0,
                limit: 0.9,
                floor: 0.0,
                falloff: 0.01,
            },
            post: Post {
                exposure: 1.0,
                tone: Tone::Neutral,
                bloom: 0.05,
                saturation: 1.0,
                contrast: 1.0,
                vignette: 0.0,
                occlusion: 1.0,
            },
            wind: [0.8, 0.5],
        }
    }
}

/// Limits a light to a cone. Angles are from the axis, in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cone {
    pub direction: [f32; 3],
    pub inner: f32,
    pub outer: f32,
}

/// Makes a local light a flat rectangle that shines to one side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    /// From its middle to the middle of two edges. It shines along `across` x `along`.
    pub across: [f32; 3],
    pub along: [f32; 3],
}

/// A local light: a ball, or a panel as in a photo studio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLight {
    pub position: [f32; 3],
    /// Irradiance one metre away, falling with the square of the distance. For a panel this holds
    /// from far enough to see it as a point.
    pub color: [f32; 3],
    /// Fades to nothing here.
    pub range: f32,
    /// Size of the ball. It shows in highlights and in how soft shadows are.
    pub radius: f32,
    pub cone: Option<Cone>,
    pub panel: Option<Panel>,
    /// Up to [`super::MAX_LAMP_TILES`] shadow maps go to the nearest lights that ask for them:
    /// one for a cone or a panel, six for a light that shines all around.
    pub shadow: bool,
}

impl Default for PointLight {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            color: [3.0; 3],
            range: 10.0,
            radius: 0.05,
            cone: None,
            panel: None,
            shadow: false,
        }
    }
}

/// A soft round particle that faces the camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sprite {
    pub position: [f32; 3],
    pub radius: f32,
    /// Radiance when `cover` is zero, else a base colour lit by the scene.
    pub color: [f32; 3],
    /// 0 adds light. Above that the sprite hides this much of what is behind it.
    pub cover: f32,
}

/// What shows where there is nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backdrop {
    #[default]
    Sky,
    /// Nothing, for pictures that go on top of something else. The image has an alpha channel
    /// then, with [`super::Detail::Full`]. The sky still lights the scene.
    Clear,
}

/// Parts of a picture that cost time and that it can do without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    /// Shadows get softer with distance from what casts them. Otherwise they all have the same
    /// narrow edge.
    pub soft_shadows: bool,
}

impl Quality {
    pub const LOW: Self = Self {
        soft_shadows: false,
    };
    pub const HIGH: Self = Self { soft_shadows: true };
}

impl Default for Quality {
    fn default() -> Self {
        Self::HIGH
    }
}

/// Everything that may differ between two images of one [`World`].
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub camera: Camera,
    pub environment: Environment,
    /// Seconds. Drives wind and clouds. The same time gives the same image.
    pub time: f32,
    pub backdrop: Backdrop,
    pub models: &'a [Placed<'a>],
    pub instances: &'a [Instance],
    pub soups: &'a [Soup],
    pub lights: &'a [PointLight],
    pub sprites: &'a [Sprite],
    /// Premultiplied BGRA8 pixels in display space at the target's size, drawn over everything.
    pub overlay: Option<&'a [u8]>,
}

impl Frame<'_> {
    #[must_use]
    pub const fn new(camera: Camera, environment: Environment) -> Self {
        Self {
            camera,
            environment,
            time: 0.0,
            backdrop: Backdrop::Sky,
            models: &[],
            instances: &[],
            soups: &[],
            lights: &[],
            sprites: &[],
            overlay: None,
        }
    }
}

pub(super) fn is_finite(v: Vec3) -> bool {
    v.iter().all(|c| c.is_finite())
}
