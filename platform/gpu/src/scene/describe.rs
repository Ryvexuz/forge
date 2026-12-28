//! Plain data that describes a scene. Nothing here touches the GPU.
use super::{GroundId, ModelId, PictureId, Rows, Texture, Vec3, unit};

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

/// Indexed triangles. Both sides are drawn, but others may ask which one is the front: from there,
/// the corners of a triangle go around counterclockwise.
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
            // The same way around both faces of an axis is the front of only one of them.
            let corners = if sign > 0.0 {
                [0, 1, 2, 0, 2, 3]
            } else {
                [0, 2, 1, 0, 3, 2]
            };
            mesh.indices.extend(corners.map(|i| first + i));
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
                mesh.indices.extend([a, a + 1, b, a + 1, b + 1, b]);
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
    /// As in [`Placed::takes`].
    pub takes: u8,
}

impl Instance {
    #[must_use]
    pub const fn at(mesh: u32, material: u32, [x, y, z]: [f32; 3]) -> Self {
        let transform = [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z]];
        Self {
            mesh,
            material,
            transform,
            takes: u8::MAX,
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

/// How one material of a placed model looks, instead of what [`Placed::tint`] and [`Placed::glow`]
/// say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paint {
    /// In the order of the file.
    pub material: u32,
    pub tint: [f32; 3],
    pub glow: [f32; 3],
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
    /// How much of each morph target to add, as many as [`super::Model::weights`] says: those of
    /// the first node that has any, then those of the next. When empty the weights of the file
    /// apply.
    pub weights: &'a [f32],
    /// Expected to stay where it is. Its shadow is then kept from frame to frame, except close to the
    /// eye, and drawn again only when it changes. What moves has no shadow beyond a third
    /// of [`Sun::shadow_distance`].
    pub still: bool,
    /// Linear. Multiplies the base colour of all its materials.
    pub tint: [f32; 3],
    /// Linear light that all of its surface gives off, on top of what its materials do and in the
    /// same unit.
    pub glow: [f32; 3],
    /// For materials that differ from the rest of the model.
    pub paints: &'a [Paint],
    /// Materials made of nodes that it wears in place of those of its model. Tint, glow and decals
    /// go on top of them as well.
    pub dresses: &'a [super::Dress<'a>],
    /// Otherwise it is not there, and neither is its shadow.
    pub visible: bool,
    /// The layers of decals that may lie on it, a bit for each, as in [`super::Decal::on`]. All of
    /// them unless it says otherwise. What is blended, unlit or lets light through never takes any.
    pub takes: u8,
    /// Names what this shows, so that the next picture knows how it has moved and
    /// [`Smoothing::Temporal`] keeps it sharp on its way. No two in a frame may have the same. Zero is
    /// for what never moves.
    pub key: u64,
    /// By this number materials of nodes tell it from others like it, so that not all of them look the
    /// same. It should stay with the thing for good. With zero it looks like the average.
    pub chance: u32,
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
            tint: [1.0; 3],
            glow: [0.0; 3],
            paints: &[],
            dresses: &[],
            visible: true,
            takes: u8::MAX,
            key: 0,
            chance: 0,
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
    /// Metres.
    pub height: f32,
    /// -1 to 1.
    pub lean: f32,
    /// Colour at the tip. The root is darker.
    pub color: [f32; 3],
}

/// Something that pushes grass over: a foot, a wheel, a crate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    /// The middle of its bottom.
    pub at: [f32; 3],
    /// Metres. Nothing over four pushes any grass.
    pub radius: f32,
}

/// Something that is in water, or right above it, and that makes waves when it moves: a boat, a swimmer, a crate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stir {
    /// The same one has the same number in the next frame.
    pub id: u64,
    /// Its middle, by x and by z.
    pub at: [f32; 2],
    /// The way to its right side, of length one.
    pub right: [f32; 2],
    /// Metres from its middle to its right side and to its front.
    pub half: [f32; 2],
    /// Metres from its bottom to its top.
    pub tall: f32,
    /// Metres from its bottom up to the surface. Nothing or less above that, and more than `tall` far below it.
    pub deep: f32,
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

/// A camera, or a parallel view such as the top, front and side views of an editor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub eye: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    /// From the bottom to the top of the picture in radians, for a perspective view.
    pub fov_y: f32,
    pub near: f32,
    /// Makes this an orthographic view that shows this many metres from the bottom to the top of
    /// the picture, whatever their distance. It also shows what is behind the eye, up to
    /// 10 km in both directions. Fog is left out, and one shadow map covers what is in view, so
    /// [`Sun::shadow_distance`] does not count.
    pub parallel: Option<f32>,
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
            parallel: None,
        }
    }

    /// A parallel view along `forward` with `eye` in the middle of the picture, which shows
    /// `height` metres from bottom to top.
    #[must_use]
    pub const fn orthographic(eye: [f32; 3], forward: [f32; 3], up: [f32; 3], height: f32) -> Self {
        Self {
            eye,
            forward,
            up,
            fov_y: 1.0,
            near: 0.1,
            parallel: Some(height),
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
    /// Gives them depth, under a sky with [`Sky::air`] and with [`super::Quality::clouds`]. They then shade
    /// what is below them. Without it they are painted on the sky.
    pub layer: Option<CloudLayer>,
}

/// Where clouds are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CloudLayer {
    /// Metres from the height zero of the scene to where they begin.
    pub from: f32,
    /// Metres from there to the top of the highest.
    pub high: f32,
    /// Metres that they go in a second along X and Z.
    pub drift: [f32; 2],
    /// How much of the sky has thin clouds of ice, far above the others, from 0 to 1. They shade nothing.
    pub ice: f32,
}

impl Default for CloudLayer {
    /// Those of a fair day.
    fn default() -> Self {
        Self {
            from: 1200.0,
            high: 1400.0,
            drift: [6.0, 4.0],
            ice: 0.0,
        }
    }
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
    /// Works out the colours above, and those of the sun and the clouds, from where the sun stands.
    pub air: Option<Air>,
    /// Shines at night beside the sun, which has set by then. Needs [`Sky::air`].
    pub moon: Option<Moon>,
}

/// The sun lights its face, so where the two stand says how much of it there is to see, and how much light it gives:
/// all across from the sun, half at a right angle and nothing beside it. Shadows are those of the sun until all of it
/// has set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moon {
    /// Towards it.
    pub direction: [f32; 3],
    /// Irradiance that a full one sends to the top of the air on a surface that faces it. The real one gives
    /// 400,000 times less than the sun, which takes eyes that adapt. Its light is a little warmer than that of the sun
    /// and looks blue only to eyes that are used to the dark, which is what the usual one is like.
    pub color: [f32; 3],
    /// Half its width in the sky, in radians. The real one has 0.0045.
    pub size: f32,
    /// How bright its face is, 1 as the sun makes it. In the dark it looks brighter, as it does to eyes.
    pub face: f32,
    /// It is full wherever the sun is.
    pub full: bool,
}

impl Default for Moon {
    fn default() -> Self {
        Self {
            direction: [-0.45, 0.5, -0.30],
            color: [0.04, 0.045, 0.055],
            size: 0.0045,
            face: 1.0,
            full: false,
        }
    }
}

impl Moon {
    /// What it sends to the top of the air with the sun in this direction. Its light falls off faster than what is
    /// to see of it, as its dust sends most of it back the way it came (Allen 1976).
    #[must_use]
    pub fn light(&self, sun: [f32; 3]) -> [f32; 3] {
        let long = |v: [f32; 3]| super::dot(v, v).sqrt().max(1e-9);
        let along = super::dot(self.direction, sun) / (long(self.direction) * long(sun));
        // Between the sun and the eye as seen from there.
        let angle = if self.full {
            0.0
        } else {
            (-along).clamp(-1.0, 1.0).acos().to_degrees()
        };
        let dimmer = 0.4 * (0.026 * angle + 4e-9 * angle.powi(4));
        self.color.map(|c| c.max(0.0) * 10.0_f32.powf(-dimmer))
    }
}

/// The air around the planet. With it [`Sun::color`] is what the sun sends to the top of it, and the light
/// that gets through is less and redder the lower the sun stands. The sun may be a moon, or have [`Sky::moon`] beside it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Air {
    /// How much there is, 1 as on Earth. It makes the sky blue, and red in the evening.
    pub density: f32,
    /// How much dust and moisture there is, 1 as on a clear day. It makes a white glow around the sun.
    pub dust: f32,
    /// 1 as on Earth. It keeps the sky blue after the sun has set.
    pub ozone: f32,
    /// Metres from the sea to where the scene is.
    pub height: f32,
    /// How much of each colour the land around sends back.
    pub land: [f32; 3],
    /// How bright the stars are, 1 as they look to eyes that are used to the dark. A bright sky hides them. With
    /// [`Post::adapt`] over many stops they get brighter as well, and need less.
    pub stars: f32,
}

impl Default for Air {
    fn default() -> Self {
        Self {
            density: 1.0,
            dust: 1.0,
            ozone: 1.0,
            height: 100.0,
            land: [0.2, 0.19, 0.17],
            stars: 1.0,
        }
    }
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

/// Air that sends some of the light in it to the eye: beams under lamps and through windows, and a soft
/// glow around what is bright. It is known up to 128 metres from the eye, so for the distance there is
/// [`Fog`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mist {
    /// Share of the light that a metre of it takes, at the floor. Smoky rooms have 0.05, a damp night 0.01.
    pub density: f32,
    /// Metres above the floor at which a third of it is left, or nothing if it is the same everywhere.
    pub height: Option<f32>,
    pub floor: f32,
    /// What is left of light that it scatters: white for water, darker for smoke.
    pub color: [f32; 3],
    /// How much of the light goes on the way it came rather than to all sides, below one. Lamps behind
    /// the mist shine through it by that.
    pub forward: f32,
}

impl Default for Mist {
    fn default() -> Self {
        Self {
            density: 0.02,
            height: None,
            floor: 0.0,
            color: [1.0; 3],
            forward: 0.5,
        }
    }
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
    /// For scenes with lamps, fire and a sun: colours stay as they are up to half of what a screen can
    /// show, and what is brighter keeps most of its colour while it goes towards white.
    Natural,
}

/// How exposure follows the brightness of the picture, as eyes get used to the dark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Adapt {
    /// How far exposure goes on the way to an even brightness, from 0 to 1. At less than 1 a night still
    /// looks darker than a day.
    pub share: f32,
    /// How far it may go down and up, in stops: each one doubles the light.
    pub stops: [f32; 2],
    /// Share of the way there in each second when it gets brighter, and when it gets darker. That
    /// takes longer.
    pub speeds: [f32; 2],
}

impl Default for Adapt {
    fn default() -> Self {
        Self {
            share: 0.6,
            stops: [-3.0, 2.0],
            speeds: [3.0, 1.2],
        }
    }
}

/// What a lens does to things that are nearer or further than it focuses: they blur, the more the wider it is
/// open and the narrower the view. Light and motion stay as they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Focus {
    /// How far away things are sharp, in metres along the view.
    pub distance: f32,
    /// The f-number of the opening on a camera with a full frame: 1.4 is wide open, and at 16 nearly
    /// everything is sharp.
    pub stop: f32,
    /// How many straight edges the opening has, which small bright things show. Below 3 it is round.
    pub blades: u32,
}

impl Default for Focus {
    fn default() -> Self {
        Self {
            distance: 5.0,
            stop: 2.8,
            blades: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Post {
    pub exposure: f32,
    /// The temperature in kelvin of light that looks white, as on a camera. 6500, daylight, changes nothing.
    pub white: f32,
    /// Changes exposure by how bright the picture is. Without it stays as it is.
    pub adapt: Option<Adapt>,
    /// How far dark and bright parts of the picture go on the way to middle grey, from 0 to 1. What
    /// surfaces look like and edges stay.
    pub even: [f32; 2],
    pub tone: Tone,
    /// The share of all light that glare spreads around where it comes from, from 0 to 1.
    pub bloom: f32,
    pub saturation: f32,
    pub contrast: f32,
    /// Darkening at the corners.
    pub vignette: f32,
    /// Strength of screen-space ambient occlusion, 0 to 1.
    pub occlusion: f32,
    /// Without it everything is sharp, as in a parallel view.
    pub focus: Option<Focus>,
    /// For how much of the time between two pictures the shutter is open, from 0 to 1. What moves in that
    /// time is smeared, as on film: half is what most films do. Only pictures that add up over time know
    /// how things move, see [`Smoothing::Temporal`].
    pub shutter: f32,
    pub grade: Grade,
    /// Grain as on film, from 0 to 1.
    pub grain: f32,
    /// How far colours come apart towards the corners as in a simple lens, from 0 to 1.
    pub fringe: f32,
}

/// How the colours of a picture are bent when it is finished.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grade {
    /// From -1 for cold to 1 for warm.
    pub warmth: f32,
    /// From -1 for green to 1 for pink.
    pub tint: f32,
    /// What the light of dark parts, of those in the middle and of bright ones is multiplied by.
    pub dark: [f32; 3],
    pub middle: [f32; 3],
    pub bright: [f32; 3],
    /// How far colours go from what they are to what the table of
    /// [`super::SceneRenderer::set_lookup`] says, from 0 to 1.
    pub lookup: f32,
}

impl Default for Grade {
    /// All stays as it is, but for what a table says if there is one.
    fn default() -> Self {
        Self {
            warmth: 0.0,
            tint: 0.0,
            dark: [1.0; 3],
            middle: [1.0; 3],
            bright: [1.0; 3],
            lookup: 1.0,
        }
    }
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
    /// How much of the light that falls on them surfaces pass on to others: one as they are, less for
    /// a darker look. With zero light does not bounce, and the sky lights everything evenly as far as
    /// [`LightVolume`] does not know better.
    pub bounce: f32,
    /// How much of what stands around smooth surfaces mirror, from 0 to 1. They find it in the picture
    /// before this one. What is not in that, and with zero everything, they mirror as the light around
    /// or the sky.
    pub mirrors: f32,
    /// Fine drops or dust in the air, in which light can be seen on its way.
    pub mist: Option<Mist>,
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
                    layer: None,
                }),
                ground: [0.13, 0.13, 0.12],
                ambient: 1.0,
                tint: 1.0,
                panorama: None,
                air: None,
                moon: None,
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
                white: 6500.0,
                adapt: None,
                even: [0.0; 2],
                tone: Tone::Neutral,
                bloom: 0.05,
                saturation: 1.0,
                contrast: 1.0,
                vignette: 0.0,
                occlusion: 1.0,
                focus: None,
                shutter: 0.0,
                grade: Grade::default(),
                grain: 0.0,
                fringe: 0.0,
            },
            wind: [0.8, 0.5],
            bounce: 0.0,
            mirrors: 0.0,
            mist: None,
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
    /// Size of the ball. It shows in highlights and in how soft shadows are, and what is closer to it than half as
    /// much again belongs to the lamp and throws none.
    pub radius: f32,
    pub cone: Option<Cone>,
    pub panel: Option<Panel>,
    /// Things in the way of it cast shadows. That takes a shadow map, or six for a light that
    /// shines all around. They stay from frame to frame, and only those that something moves in
    /// are drawn again. There is room for 256 small ones, or fewer for lights that are large in
    /// the picture. When there are more, the least important lights go without.
    pub shadow: bool,
    /// What is nearer to it than this casts no shadow, such as the glass of the lantern that it is in.
    pub clear: f32,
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
            clear: 0.0,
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

/// One of many small things such as smoke, sparks, dust or leaves.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Particle {
    pub position: [f32; 3],
    /// Metres across.
    pub size: f32,
    /// Metres per second. Only [`Facing::Velocity`] looks at it.
    pub velocity: [f32; 3],
    /// Radians that it is turned in its own plane, against the clock.
    pub angle: f32,
    /// Linear colour, above one for things that glow, and opacity. The colour is not multiplied by
    /// the opacity.
    pub color: [f32; 4],
    /// Place in the flipbook, counted by rows from the top left. It blends between pictures and
    /// starts again after the last.
    pub frame: f32,
    /// Height over width.
    pub aspect: f32,
}

impl Default for Particle {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            size: 1.0,
            velocity: [0.0; 3],
            angle: 0.0,
            color: [1.0; 4],
            frame: 0.0,
            aspect: 1.0,
        }
    }
}

/// How particles cover what is behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Blend {
    /// Smoke, leaves.
    #[default]
    Alpha,
    /// Only adds light: sparks, flames. Needs no sorting, so it is the cheapest.
    Add,
    /// Like `Alpha`, for pictures whose colour has been multiplied by their opacity. Where they
    /// have colour without opacity they add light, so one picture can hold fire and smoke.
    Premultiplied,
}

/// The plane a particle lies in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Facing {
    #[default]
    Camera,
    /// Stands up straight and turns towards the camera: grass, flames, distant trees.
    Upright,
    /// Its height lies along the way it moves, and grows by the way of this many seconds.
    Velocity { stretch: f32 },
    /// On the ground, with its top towards -Z.
    Flat,
}

/// What the particles of one [`ParticleBatch`] or the trails of one [`RibbonBatch`] have in common.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleLook {
    /// From [`super::SceneRenderer::add_picture`]. Without one particles are soft round dots.
    pub picture: Option<PictureId>,
    /// Columns and rows of the flipbook in the picture.
    pub grid: [u8; 2],
    pub blend: Blend,
    pub facing: Facing,
    /// 0 shows the colour as it is. At 1 it is lit by the sun, the sky and lamps like a round puff
    /// that lets some light through.
    pub lit: f32,
    /// Metres over which it fades out in front of a surface that it runs into.
    pub soft: f32,
}

impl Default for ParticleLook {
    fn default() -> Self {
        Self {
            picture: None,
            grid: [1; 2],
            blend: Blend::Alpha,
            facing: Facing::Camera,
            lit: 0.0,
            soft: 0.0,
        }
    }
}

/// Particles that look alike. Drawn from back to front, among other batches and glass by the
/// middle of its bounds.
#[derive(Clone, Copy, Debug)]
pub struct ParticleBatch<'a> {
    pub look: ParticleLook,
    pub particles: &'a [Particle],
    /// Middle and radius of a sphere that holds all of them. Nothing is drawn when it is out of
    /// view.
    pub bounds: ([f32; 3], f32),
}

/// A point of a trail.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RibbonPoint {
    pub position: [f32; 3],
    /// Metres.
    pub width: f32,
    /// As in [`Particle`].
    pub color: [f32; 4],
    /// Place along the picture, which repeats after one.
    pub along: f32,
}

/// Trails that look alike and turn towards the camera. The left side of their picture is where
/// they start. They have no flipbook and do not follow [`ParticleLook::facing`].
#[derive(Clone, Copy, Debug)]
pub struct RibbonBatch<'a> {
    pub look: ParticleLook,
    pub points: &'a [RibbonPoint],
    /// The points of each trail.
    pub strips: &'a [std::ops::Range<u32>],
    /// As in [`ParticleBatch`].
    pub bounds: ([f32; 3], f32),
}

/// A straight line in the world that is as wide everywhere in the picture. Shows exactly its colour,
/// without light, fog or tone curve. Tens of thousands of them in a frame are fine.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Line {
    pub from: [f32; 3],
    /// Pixels.
    pub width: f32,
    pub to: [f32; 3],
    /// How much of it still shows where something is in front, from 0 to 1.
    pub behind: f32,
    /// Linear colour and opacity.
    pub color: [f32; 4],
}

impl Line {
    #[must_use]
    pub const fn new(from: [f32; 3], to: [f32; 3], [r, g, b]: [f32; 3]) -> Self {
        Self {
            from,
            width: 1.5,
            to,
            behind: 0.25,
            color: [r, g, b, 1.0],
        }
    }
}

/// A line around the shape that some things make together in the picture. It also shows where
/// something is in front of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline<'a> {
    /// Which of [`Frame::models`].
    pub models: &'a [usize],
    /// Which of [`Frame::instances`].
    pub instances: &'a [usize],
    /// Linear colour and opacity.
    pub color: [f32; 4],
    /// Pixels, up to 8.
    pub width: f32,
    /// How much of it still shows where something is in front, from 0 to 1.
    pub behind: f32,
}

impl Default for Outline<'_> {
    fn default() -> Self {
        Self {
            models: &[],
            instances: &[],
            color: [1.0, 0.35, 0.02, 1.0],
            width: 2.0,
            behind: 0.35,
        }
    }
}

/// An endless grid of lines on a plane. Every tenth line is stronger, and lines too close together
/// to tell apart fade out, so it can be seen from any height and never flickers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    /// A point where two lines cross.
    pub at: [f32; 3],
    /// Directions of the lines, at right angles and one long.
    pub across: [f32; 3],
    pub along: [f32; 3],
    /// Metres between the finest lines.
    pub cell: f32,
    /// Pixels.
    pub width: f32,
    /// Linear colour, and opacity of the strongest lines.
    pub color: [f32; 4],
    /// How much of it still shows where something is in front, from 0 to 1.
    pub behind: f32,
}

impl Default for Grid {
    /// Metres on the floor.
    fn default() -> Self {
        Self {
            at: [0.0; 3],
            across: [1.0, 0.0, 0.0],
            along: [0.0, 0.0, 1.0],
            cell: 1.0,
            width: 1.0,
            color: [0.5, 0.5, 0.5, 0.6],
            behind: 0.0,
        }
    }
}

/// How everything in a frame is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    #[default]
    Lit,
    /// Every surface shows its own colour and glow as they are, without light, shadow, fog or
    /// tone curve.
    Flat,
    /// The edges of all triangles in the colour of their surface, without hiding any. A graphics
    /// card that cannot draw lines this way shows [`Self::Flat`]. All that Vulkan, DirectX 12 and
    /// Metal run on in a desktop can.
    Wire,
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

/// How the edges of things get smooth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Smoothing {
    /// Four samples of the shape of things for each pixel. Every picture stands alone. When the scene
    /// is drawn at less than full size, it gets soft.
    /// Leaves far away show as dots before a bright sky.
    #[default]
    Samples,
    /// One sample for each pixel, in another place for each picture, and pictures add up. It also smooths
    /// what goes on within surfaces and finds the detail that a scene lacks which is drawn at less than
    /// full size. What moves takes a few pictures to get as sharp as what stands still.
    ///
    /// A wire frame, a parallel view, a picture without backdrop and those of a
    /// [`super::SceneCapture`] have four samples all the same.
    Temporal,
}

impl Smoothing {
    /// Names for menus.
    pub const WAYS: [(&'static str, Self); 2] =
        [("samples", Self::Samples), ("temporal", Self::Temporal)];

    /// The way with this name.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        let mut ways = Self::WAYS.into_iter();
        ways.find(|(n, _)| *n == name).map(|(_, way)| way)
    }
}

/// Parts of a picture that cost time and that it can do without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    pub smoothing: Smoothing,
    /// Shadows get softer with distance from what casts them. Otherwise they all have the same
    /// narrow edge.
    pub soft_shadows: bool,
    /// Corners and narrow gaps get less light from the sky, as far as [`Post::occlusion`] says.
    pub occlusion: bool,
    /// Bright parts shine over their edges as far as [`Post::bloom`] says.
    pub bloom: bool,
    /// Side of a shadow map of the sun in texels, at most 2048. There are three, and two of them are
    /// drawn in every frame.
    pub sun_shadows: u32,
    /// Sides of the largest shadow maps of lamps in texels: 256, 512 or 1024. With zero lamps cast
    /// no shadows.
    pub lamp_shadows: u32,
    /// How many shadow maps of lamps are drawn again in one frame because something in them has
    /// moved. The others wait their turn. A lamp that shines all around has six.
    pub lamp_updates: u32,
    /// Percent of the blades of grass that are drawn. Models of plants also get simpler that much
    /// nearer. None of them goes away.
    pub plants: u32,
    /// Hundredths of a pixel by which models may stray from their shape in the picture. Those that
    /// are small in it are drawn with fewer triangles that way, and so are the far sides of large
    /// ones. With zero every one has all.
    pub models: u32,
    /// How many probes look around in each frame where light bounces, see [`Environment::bounce`].
    /// Each sends 64 rays. More of them follow changes sooner. With a budget there are fewer where they take
    /// long. With zero light does not bounce.
    pub bounce: u32,
    /// How many steps a smooth surface may take to find what it mirrors, see [`Environment::mirrors`].
    /// With fewer it finds less of what is far from it. With zero it does not look.
    pub mirrors: u32,
    /// For smooth surfaces what is not in the picture is found from places around the eye, where light bounces too.
    /// This is how many times 64 rays that takes in each frame at least, while there is something to find. With zero
    /// they show it softly.
    pub outlooks: u32,
    /// Those that are really smooth, such as windows, send a ray for one pixel in four instead where that is so. It
    /// finds what is there with its pictures. This needs [`Self::outlooks`].
    pub glances: bool,
    /// Rays go through trees that the graphics card builds itself, with the units that it has for that. The result is
    /// the same and takes a part of the time. Without such units, or without this, shaders do it.
    pub ray_units: bool,
    /// How many small things that glow light what is around them as lamps do, where light bounces. The
    /// others give no light, those that matter least in the picture first.
    pub glows: u32,
    /// How many of those that are round and cast shadows light each pixel for itself, relief and highlights
    /// included. The light of the others is found for one pixel in four.
    pub sharp_glows: u32,
    /// Cells across the picture in which light in the air is worked out, see [`Environment::mist`]. With
    /// zero none is seen.
    pub mist: u32,
    /// The longest side of a picture in pixels. Those of models, materials, ground and particles that
    /// are larger lose their largest sizes when they are loaded, so this counts for what is loaded
    /// from then on. Half as much takes a quarter of the memory.
    pub pictures: u32,
    /// Bytes on the graphics card for the pictures of models, see
    /// [`super::SceneRenderer::fit_pictures`].
    pub picture_room: u64,
    /// Texels along each side of the picture of the whole sky in which clouds have depth, see [`Clouds::layer`].
    /// A part of it is worked out in each frame. Mirrors and light have it from there, while what the eye sees of
    /// them is always as fine as the picture. With zero they are painted on the sky.
    pub clouds: u32,
    /// Surfaces from pictures have the depth that their material or the ground says, see [`GroundLaying::depth`].
    /// Otherwise they are flat.
    pub depth: bool,
    /// Models that stand wholly behind other things are not drawn, where that is quicker. The picture stays the same.
    pub hiding: bool,
    /// What a lens does not see sharply is blurred, see [`Post::focus`].
    pub focus: bool,
    /// What moves is blurred, see [`Post::shutter`].
    pub shutter: bool,
}

impl Quality {
    pub const LOW: Self = Self {
        smoothing: Smoothing::Samples,
        soft_shadows: false,
        occlusion: false,
        bloom: false,
        sun_shadows: 1024,
        lamp_shadows: 256,
        lamp_updates: 2,
        plants: 40,
        models: 250,
        bounce: 0,
        mirrors: 0,
        outlooks: 0,
        glances: false,
        ray_units: true,
        glows: 0,
        sharp_glows: 0,
        mist: 64,
        pictures: 1024,
        picture_room: 256 << 20,
        clouds: 0,
        depth: false,
        hiding: true,
        focus: false,
        shutter: false,
    };
    pub const MEDIUM: Self = Self {
        smoothing: Smoothing::Samples,
        soft_shadows: false,
        occlusion: true,
        bloom: true,
        sun_shadows: 1536,
        lamp_shadows: 512,
        lamp_updates: 6,
        plants: 70,
        models: 150,
        bounce: 96,
        mirrors: 0,
        outlooks: 0,
        glances: false,
        ray_units: true,
        glows: 12,
        sharp_glows: 8,
        mist: 96,
        pictures: 2048,
        picture_room: 512 << 20,
        clouds: 512,
        depth: true,
        hiding: true,
        focus: true,
        shutter: true,
    };
    pub const HIGH: Self = Self {
        smoothing: Smoothing::Temporal,
        soft_shadows: true,
        sun_shadows: 2048,
        lamp_shadows: 1024,
        lamp_updates: 24,
        plants: 100,
        models: 100,
        bounce: 192,
        mirrors: 64,
        outlooks: 48,
        glances: true,
        glows: 32,
        sharp_glows: 16,
        mist: 128,
        pictures: u32::MAX,
        picture_room: 1 << 30,
        hiding: true,
        ..Self::MEDIUM
    };
    pub const BEST: Self = Self {
        lamp_updates: u32::MAX,
        models: 50,
        picture_room: 2 << 30,
        clouds: 1024,
        bounce: 512,
        mirrors: 128,
        outlooks: 128,
        glows: 96,
        sharp_glows: 48,
        mist: 160,
        ..Self::HIGH
    };
    /// Names for menus, from the fastest on.
    pub const LEVELS: [(&'static str, Self); 4] = [
        ("low", Self::LOW),
        ("medium", Self::MEDIUM),
        ("high", Self::HIGH),
        ("best", Self::BEST),
    ];

    /// The level with this name.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        let mut levels = Self::LEVELS.into_iter();
        levels.find(|(n, _)| *n == name).map(|(_, level)| level)
    }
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
    /// The camera has jumped, so nothing of the last picture is of use to this one: not what has added
    /// up, nor what is in mirrors, nor how bright it was. A renderer also finds that out by itself when
    /// the view turns or goes much farther than anybody moves.
    pub cut: bool,
    pub backdrop: Backdrop,
    pub display: Display,
    pub models: &'a [Placed<'a>],
    pub grounds: &'a [GroundId],
    pub stands: &'a [super::Stand<'a>],
    pub meadows: &'a [&'a super::Meadow],
    /// What pushes grass over that it stands or lies on. The grass gets up again some seconds later.
    pub presses: &'a [Press],
    pub instances: &'a [Instance],
    pub soups: &'a [Soup],
    pub lights: &'a [PointLight],
    pub sprites: &'a [Sprite],
    pub particles: &'a [ParticleBatch<'a>],
    pub ribbons: &'a [RibbonBatch<'a>],
    /// All that there are, also those out of view. Tens of thousands are fine.
    pub decals: &'a [super::Decal],
    /// As in [`Placed::takes`], for every [`super::Ground`] and [`super::WideGround`]. Only the first
    /// layer unless it says otherwise.
    pub ground_takes: u8,
    pub tracks: &'a [super::Track<'a>],
    /// What is transparent is drawn over it, also where it is below the surface.
    pub waters: &'a [super::Water],
    /// What leaves waves behind in those, for a minute at most. They go on from one frame to the next by
    /// [`super::Water::time`].
    pub stirs: &'a [Stir],
    /// Premultiplied BGRA8 pixels in display space at the target's size, drawn over the scene.
    pub overlay: Option<&'a [u8]>,
    /// Marks for editors, drawn over all of the above at the full size of the target.
    pub grid: Option<Grid>,
    pub lines: &'a [Line],
    /// Each takes a pass of its own over the part of the picture that it covers.
    pub outlines: &'a [Outline<'a>],
}

impl Frame<'_> {
    #[must_use]
    pub const fn new(camera: Camera, environment: Environment) -> Self {
        Self {
            camera,
            environment,
            time: 0.0,
            cut: false,
            backdrop: Backdrop::Sky,
            display: Display::Lit,
            models: &[],
            grounds: &[],
            stands: &[],
            meadows: &[],
            presses: &[],
            instances: &[],
            soups: &[],
            lights: &[],
            sprites: &[],
            particles: &[],
            ribbons: &[],
            decals: &[],
            ground_takes: 1,
            tracks: &[],
            waters: &[],
            stirs: &[],
            overlay: None,
            grid: None,
            lines: &[],
            outlines: &[],
        }
    }
}

pub(super) fn is_finite(v: Vec3) -> bool {
    v.iter().all(|c| c.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_front_of_every_triangle_is_outside() {
        let minus = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        for (name, mesh) in [
            ("cuboid", Mesh::cuboid([1.0, 2.0, 0.5])),
            ("sphere", Mesh::sphere(1.5, 12)),
        ] {
            let mut areas = 0;
            for corners in mesh.indices.as_chunks::<3>().0 {
                let [a, b, c] = corners.map(|i| mesh.vertices[i as usize]);
                let (u, v) = (minus(b.position, a.position), minus(c.position, a.position));
                let front = [
                    u[1] * v[2] - u[2] * v[1],
                    u[2] * v[0] - u[0] * v[2],
                    u[0] * v[1] - u[1] * v[0],
                ];
                // At the poles of a sphere, two corners are the same place.
                if dot(front, front) < 1e-10 {
                    continue;
                }
                areas += 1;
                for corner in [a, b, c] {
                    let toward = dot(front, corner.normal);
                    assert!(toward > 0.0, "{name}: {corners:?} shows its back");
                }
            }
            assert!(areas >= 12, "{name}: {areas}");
        }
    }
}
