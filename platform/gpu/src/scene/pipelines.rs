//! Bind group layouts and pipelines. All of them are built once, with the renderer.
use super::Line;
use super::grass::{DrawnBlade, ROWS};
use super::ground::{MAX_GROUND_LAYERS, Piece};
use super::model::PackedLook;
use super::models::Placement;
use super::renderer::{
    PackedInstance, PackedSprite, PackedVertex, bind, color_target, extent, texture,
};
use crate::GpuContext;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

pub(super) const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The same at half the size, without alpha. Steps are 1/64 of the value, 1/32 for blue.
pub(super) const COMPACT: wgpu::TextureFormat = wgpu::TextureFormat::Rg11b10Ufloat;
pub(super) const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Millimetres over the depth of a scene, which is finer than the texels of the maps.
pub(super) const SHADOW: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;
/// Distance along the view at half size.
/// Particles add up here before they go over the scene, so that rounding does not add up as well.
pub(super) const VEIL: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(super) const DISTANCE: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
/// Open share, view distance and what small things leave of the sun.
pub(super) const OCCLUSION: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(super) const SAMPLES: u32 = 4;
/// How far each pixel has come since the last picture, how much of the history holds, and distance.
/// For things that move by themselves how far they have come and the distance they had.
pub(super) const WAY: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// How much has added up, as a share of the most.
pub(super) const COUNT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Samples that a pixel of the scene has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Sampling {
    #[default]
    Four,
    /// In a different place for each picture, and pictures add up.
    One,
}

impl Sampling {
    pub(super) const fn count(self) -> u32 {
        match self {
            Self::Four => SAMPLES,
            Self::One => 1,
        }
    }
}

/// The switch in light.wgsl for pictures that add up, which have one sample.
fn adds_up(samples: u32) -> (&'static str, f64) {
    ("adds_up", f64::from(u8::from(samples == 1)))
}

/// Something for each [`Sampling`], made when it is first needed.
pub(super) struct Each<T> {
    now: Sampling,
    made: [Arc<OnceLock<T>>; 2],
}

impl<T> Default for Each<T> {
    fn default() -> Self {
        Self {
            now: Sampling::default(),
            made: Default::default(),
        }
    }
}

impl<T> Each<T> {
    /// Switches to one of them.
    pub(super) const fn set(&mut self, sampling: Sampling) {
        self.now = sampling;
    }

    pub(super) const fn sampling(&self) -> Sampling {
        self.now
    }

    pub(super) fn get(&self) -> Option<&T> {
        self.made[self.now as usize].get()
    }

    /// Makes the present one if that has not happened yet.
    pub(super) fn need(&self, make: impl FnOnce(Sampling) -> T) -> &T {
        let slot = &self.made[self.now as usize];
        if let Some(made) = slot.get() {
            return made;
        }
        // Not while the slot is locked, because several threads may take part.
        let made = make(self.now);
        slot.get_or_init(|| made)
    }

    /// Whether there is one for either.
    pub(super) fn is_used(&self) -> bool {
        self.made.iter().any(|slot| slot.get().is_some())
    }

    /// Makes the one for `sampling` before anybody switches to it, if it is missing.
    pub(super) fn job(
        &self,
        sampling: Sampling,
        make: impl FnOnce(Sampling) -> T + Send + 'static,
    ) -> Option<Task>
    where
        T: Send + Sync + 'static,
    {
        let slot = &self.made[sampling as usize];
        slot.get().is_none().then(|| {
            let slot = slot.clone();
            Box::new(move || {
                // Somebody may have been faster.
                let _ = slot.set(make(sampling));
            }) as Task
        })
    }
}

#[derive(Clone)]
pub(super) struct Layouts {
    pub caster: wgpu::BindGroupLayout,
    /// How a shadow map moves on, and what it held.
    pub kept: wgpu::BindGroupLayout,
    pub frame: wgpu::BindGroupLayout,
    /// Just the globals. The depth pass cannot read the occlusion that is made from it.
    pub globals: wgpu::BindGroupLayout,
    pub world: wgpu::BindGroupLayout,
    /// For each [`Sampling`], like all others here that read what the scene pass draws to.
    pub distance: [wgpu::BindGroupLayout; 2],
    /// Distances, each level of what [`Pipelines::nearest`] makes of them, and the globals.
    pub nearest: wgpu::BindGroupLayout,
    pub occlusion: wgpu::BindGroupLayout,
    pub blur: wgpu::BindGroupLayout,
    pub resolve: [wgpu::BindGroupLayout; 2],
    pub bloom: wgpu::BindGroupLayout,
    /// For the first of its pictures.
    pub glare: wgpu::BindGroupLayout,
    pub present: wgpu::BindGroupLayout,
    /// The material of a model part, and as much of it as a depth pass needs.
    pub finish: wgpu::BindGroupLayout,
    pub holes: wgpu::BindGroupLayout,
    /// What the nodes of a material can change without other shaders.
    pub values: wgpu::BindGroupLayout,
    /// The shape of a ground, and the same together with its layers.
    pub land_shape: wgpu::BindGroupLayout,
    pub land: wgpu::BindGroupLayout,
    /// The same for ground that comes in tiles.
    pub wide_shape: wgpu::BindGroupLayout,
    pub wide: wgpu::BindGroupLayout,
    pub mark: [wgpu::BindGroupLayout; 2],
    /// The look, numbers and order of particles.
    pub puffs: wgpu::BindGroupLayout,
    /// A layer of particles, and what tells which surface each of its pixels lies in front of.
    pub veil: [wgpu::BindGroupLayout; 2],
    /// The same with the samples of the scene.
    pub veiled: [wgpu::BindGroupLayout; 2],
    /// How pictures add up.
    pub past: wgpu::BindGroupLayout,
    pub upscale: wgpu::BindGroupLayout,
    /// One body of water, how far away everything is, and what stands around in the mirror of it.
    pub water: wgpu::BindGroupLayout,
    /// The same for what is below the surface.
    pub under: [wgpu::BindGroupLayout; 2],
}

pub(super) fn layout(
    device: &wgpu::Device,
    label: &str,
    visibility: wgpu::ShaderStages,
    types: &[wgpu::BindingType],
) -> wgpu::BindGroupLayout {
    let entries: Vec<_> = (0..)
        .zip(types)
        .map(|(binding, &ty)| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &entries,
    })
}

impl Layouts {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        use wgpu::TextureViewDimension::{Cube, CubeArray, D2, D2Array, D3};
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let storage = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let texture = |sample_type, view_dimension, multisampled| wgpu::BindingType::Texture {
            sample_type,
            view_dimension,
            multisampled,
        };
        let float = |filterable| wgpu::TextureSampleType::Float { filterable };
        let image = |dimension| texture(float(true), dimension, false);
        let depth = |dimension, multisampled| {
            texture(wgpu::TextureSampleType::Depth, dimension, multisampled)
        };
        let filtering = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let comparison = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison);
        let layout = |label, types: &[wgpu::BindingType]| {
            layout(device, label, wgpu::ShaderStages::VERTEX_FRAGMENT, types)
        };
        // In the order of past.wgsl.
        let mut past = vec![uniform, depth(D2, false)];
        past.extend([image(D2); 4]);
        past.extend([filtering, storage]);
        let mut finish = vec![uniform];
        finish.extend([image(D2); 19]);
        finish.extend([filtering; 19]);
        let mut land = vec![uniform, texture(float(false), D2, false)];
        land.extend([image(D2); 3 + 2 * MAX_GROUND_LAYERS]);
        let whole = texture(wgpu::TextureSampleType::Uint, D2Array, false);
        let mut wide = vec![uniform, whole];
        wide.extend([image(D2Array); 3]);
        wide.extend([image(D2); 2 * MAX_GROUND_LAYERS]);
        let plain = |multisampled| texture(float(false), D2, multisampled);
        // With several samples, and with one.
        let both = |label, types: &dyn Fn(bool) -> Vec<wgpu::BindingType>| {
            [true, false].map(|several| layout(label, &types(several)))
        };
        let veiled = |several| {
            vec![
                uniform,
                plain(false),
                depth(D2, false),
                depth(D2, several),
                plain(several),
                storage,
            ]
        };
        Self {
            caster: layout("light", &[uniform]),
            kept: layout("kept shadows", &[uniform, depth(D2, false)]),
            // Rays that look for bounced light read the same as what they light.
            frame: self::layout(
                device,
                "frame",
                wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE,
                &[
                    uniform,
                    filtering,
                    filtering,
                    comparison,
                    depth(D2Array, false),
                    image(D2),
                    image(D2),
                    image(D2),
                    image(Cube),
                    image(Cube),
                    image(D2),
                    image(D2),
                    storage,
                    storage,
                    storage,
                    storage,
                    image(D2Array),
                    image(D2Array),
                    image(D2Array),
                    image(D2Array),
                    image(D2Array),
                    image(D2),
                    image(D2),
                    texture(float(false), D2, false),
                    image(D2),
                    image(D3),
                    image(D2Array),
                    image(D2Array),
                    image(D2Array),
                    image(D2),
                    image(CubeArray),
                    texture(float(false), D2, false),
                    image(D2),
                    image(D2),
                    image(D2),
                    texture(wgpu::TextureSampleType::Uint, D2, false),
                    image(D2),
                    image(D2),
                ],
            ),
            globals: layout("globals", &[uniform]),
            world: self::layout(
                device,
                "world",
                wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE,
                &[storage, image(D2Array), image(D2Array), image(D3)],
            ),
            distance: both("distance", &|several| vec![uniform, depth(D2, several)]),
            nearest: {
                let level = wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: DISTANCE,
                    view_dimension: D2,
                };
                let mut types = vec![texture(float(false), D2, false)];
                types.extend([level; super::mirrors::LEVELS as usize]);
                types.push(uniform);
                self::layout(device, "nearest", wgpu::ShaderStages::COMPUTE, &types)
            },
            occlusion: {
                let distances = texture(float(false), D2, false);
                layout(
                    "occlusion",
                    &[uniform, distances, storage, storage, uniform],
                )
            },
            blur: layout("blur", &[image(D2)]),
            resolve: both("resolve", &|several| vec![plain(several), uniform, storage]),
            bloom: layout("bloom", &[image(D2), filtering]),
            glare: layout("glare", &[image(D2), filtering, uniform, storage]),
            present: layout(
                "present",
                &[
                    uniform,
                    image(D2),
                    image(D2),
                    image(D2),
                    filtering,
                    storage,
                    image(D3),
                    texture(float(false), D3, false),
                    plain(false),
                ],
            ),
            finish: layout("finish", &finish),
            holes: layout("holes", &[uniform, image(D2), filtering]),
            values: layout(
                "graph values",
                &[wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                }],
            ),
            land_shape: layout("ground shape", &land[..2]),
            land: layout("ground", &land),
            wide_shape: layout("wide ground shape", &wide[..2]),
            wide: layout("wide ground", &wide),
            mark: both("mark", &|several| {
                vec![uniform, depth(D2, several), uniform, image(D2), filtering]
            }),
            puffs: layout(
                "particles",
                &[uniform, storage, storage, image(D2), depth(D2, false)],
            ),
            veil: both("veil", &|several| veiled(several)[..4].to_vec()),
            veiled: both("veiled", &veiled),
            past: layout("past", &past),
            upscale: layout(
                "upscale",
                &[
                    uniform,
                    plain(false),
                    plain(false),
                    image(D2),
                    filtering,
                    storage,
                    image(D2),
                ],
            ),
            water: layout("water", &[uniform, plain(false), image(D2)]),
            under: both("under water", &|several| vec![uniform, depth(D2, several)]),
        }
    }
}

const ADDED: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent::REPLACE,
};

/// The alpha says how much of what was there goes. Nobody reads it later.
const SHARED: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent::REPLACE,
};

/// What sets one pipeline apart from the rest.
#[derive(Clone)]
struct Recipe<'a> {
    label: &'a str,
    layouts: &'a [&'a wgpu::BindGroupLayout],
    module: &'a wgpu::ShaderModule,
    vertex: &'a str,
    fragment: Option<&'a str>,
    buffers: &'a [wgpu::VertexBufferLayout<'a>],
    strip: bool,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    depth: Option<wgpu::DepthStencilState>,
    samples: u32,
    /// Triangles seen from this side are left out.
    cull: Option<wgpu::Face>,
    front: wgpu::FrontFace,
    /// Values of switches in the shader.
    switches: &'a [(&'a str, f64)],
    /// Only the edges of triangles.
    wire: bool,
}

impl Recipe<'_> {
    /// The same as lines, none of which hides another.
    fn wire(self) -> Self {
        Self {
            label: "wire",
            blend: None,
            depth: depth_state(false, wgpu::CompareFunction::Always),
            cull: None,
            wire: true,
            ..self
        }
    }

    fn build(&self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let buffers: Vec<_> = self.buffers.iter().cloned().map(Some).collect();
        let layouts: Vec<_> = self.layouts.iter().copied().map(Some).collect();
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(self.label),
            bind_group_layouts: &layouts,
            immediate_size: 0,
        });
        let targets = [Some(wgpu::ColorTargetState {
            format: self.format,
            blend: self.blend,
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let options = || wgpu::PipelineCompilationOptions {
            constants: self.switches,
            ..Default::default()
        };
        // A pass without colour can still have a fragment stage, to cut holes or write depth.
        let colourless = |f: &str| f.starts_with("fs_cut") || f == "fs_keep";
        let targets = if self.fragment.is_some_and(colourless) {
            &[]
        } else {
            &targets[..]
        };
        crate::render_pipeline(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some(self.label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: self.module,
                    entry_point: Some(self.vertex),
                    compilation_options: options(),
                    buffers: &buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: if self.strip {
                        wgpu::PrimitiveTopology::TriangleStrip
                    } else {
                        wgpu::PrimitiveTopology::TriangleList
                    },
                    cull_mode: self.cull,
                    polygon_mode: if self.wire {
                        wgpu::PolygonMode::Line
                    } else {
                        wgpu::PolygonMode::Fill
                    },
                    front_face: self.front,
                    ..Default::default()
                },
                depth_stencil: self.depth.clone(),
                multisample: wgpu::MultisampleState {
                    count: self.samples,
                    ..Default::default()
                },
                fragment: self.fragment.map(|entry| wgpu::FragmentState {
                    module: self.module,
                    entry_point: Some(entry),
                    compilation_options: options(),
                    targets,
                }),
                multiview_mask: None,
                cache: None,
            },
        )
    }
}

/// Makes all of these, on several threads.
fn build_each(device: &wgpu::Device, recipes: &[Recipe]) -> Vec<wgpu::RenderPipeline> {
    threads::each(recipes.len(), |i| recipes[i].build(device))
}

fn build_all<const N: usize>(
    device: &wgpu::Device,
    recipes: &[Recipe; N],
) -> [wgpu::RenderPipeline; N] {
    let made = build_each(device, recipes);
    made.try_into().expect("there is one for each")
}

pub(super) struct Pipelines {
    /// Empties one of several shadow maps in a texture.
    pub wipe: wgpu::RenderPipeline,
    /// Fills a shadow map from another one.
    pub keep: wgpu::RenderPipeline,
    pub shadow: wgpu::RenderPipeline,
    pub depth: wgpu::RenderPipeline,
    pub distance: wgpu::RenderPipeline,
    /// How near everything is, for mirrors.
    pub nearest: wgpu::ComputePipeline,
    pub occlusion: wgpu::RenderPipeline,
    pub blur: wgpu::RenderPipeline,
    pub mesh: Fitted,
    pub glass: Rare,
    /// The shape of meshes for an outline, and what is seen of it.
    pub shape: [wgpu::RenderPipeline; 2],
    /// Edges of meshes, where the graphics card can draw them.
    pub wire: Option<Rare>,
    pub blades: [wgpu::RenderPipeline; ROWS.len()],
    pub sprite: wgpu::RenderPipeline,
    pub sky: wgpu::RenderPipeline,
    pub resolve: wgpu::RenderPipeline,
    pub bright: wgpu::RenderPipeline,
    pub shrink: wgpu::RenderPipeline,
    pub grow: wgpu::RenderPipeline,
    pub present: wgpu::RenderPipeline,
    /// What pictures that add up need in place of `resolve`.
    pub adding: Option<Adding>,
}

pub(super) struct Adding {
    /// Where blades of grass were in the last picture.
    pub blades: [wgpu::RenderPipeline; ROWS.len()],
    pub past: wgpu::RenderPipeline,
    pub upscale: wgpu::RenderPipeline,
}

macro_rules! wgsl {
    ($($file:literal),+) => {
        concat!($("//@ ", $file, "\n", include_str!(concat!("../../shaders/scene/", $file)), "\n"),+)
    };
}

/// The same shaders, from the folder in `FORGE_SHADERS` if that is set, so that a change to them needs no build. What
/// is not there stays as it was built.
pub(super) fn fresh(text: &'static str) -> Cow<'static, str> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    let folder = FOLDER.get_or_init(|| std::env::var_os("FORGE_SHADERS").map(PathBuf::from));
    folder.as_ref().map_or(Cow::Borrowed(text), |folder| {
        let parts = text.split("//@ ").filter_map(|part| part.split_once('\n'));
        let read = parts.map(|(file, built)| {
            let read = std::fs::read_to_string(folder.join(file));
            read.unwrap_or_else(|_| built.to_owned()) + "\n"
        });
        Cow::Owned(read.collect())
    })
}

/// Every shader module, by name. Those in [`SAMPLED`] need another part before them.
pub(super) const SHADERS: [(&str, &str); 49] = [
    (
        "shutter",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "fullscreen.wgsl",
            "shutter.wgsl"
        ),
    ),
    (
        "focus",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "fullscreen.wgsl",
            "focus.wgsl"
        ),
    ),
    ("sun kept", wgsl!("fullscreen.wgsl", "sun_kept.wgsl")),
    (
        "eyes tiles",
        wgsl!("stops.wgsl", "eyes_rule.wgsl", "eyes_tiles.wgsl"),
    ),
    ("eyes soften", wgsl!("eyes_soften.wgsl")),
    (
        "eyes adapt",
        wgsl!("stops.wgsl", "eyes_rule.wgsl", "eyes_adapt.wgsl"),
    ),
    ("mist deep", wgsl!("mist_deep.wgsl")),
    (
        "mist",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "mist.wgsl"
        ),
    ),
    (
        "scene",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "decals.wgsl",
            "packed.wgsl",
            "held.wgsl",
            "shaded.wgsl",
            "blade.wgsl",
            "bright.wgsl",
            "scene.wgsl"
        ),
    ),
    (
        "grass",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "bright.wgsl",
            "blade.wgsl",
            "grass.wgsl"
        ),
    ),
    (
        "moved",
        wgsl!(
            "globals.wgsl",
            "lens.wgsl",
            "sway.wgsl",
            "blade.wgsl",
            "way.wgsl",
            "moved.wgsl"
        ),
    ),
    (
        "past",
        wgsl!(
            "globals.wgsl",
            "lens.wgsl",
            "fullscreen.wgsl",
            "light_scale.wgsl",
            "past.wgsl"
        ),
    ),
    (
        "upscale",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "fullscreen.wgsl",
            "light_scale.wgsl",
            "upscale.wgsl"
        ),
    ),
    (
        "ground",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "decals.wgsl",
            "packed.wgsl",
            "held.wgsl",
            "shaded.wgsl",
            "land.wgsl",
            "ground_grid.wgsl",
            "../../../materials/shaders/chance.wgsl",
            "../../../materials/shaders/laying.wgsl",
            "ground.wgsl"
        ),
    ),
    (
        "wide ground",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "decals.wgsl",
            "packed.wgsl",
            "held.wgsl",
            "shaded.wgsl",
            "wide.wgsl",
            "ground_wide.wgsl",
            "../../../materials/shaders/chance.wgsl",
            "../../../materials/shaders/laying.wgsl",
            "ground.wgsl"
        ),
    ),
    (
        "puffs",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "puffs.wgsl"
        ),
    ),
    (
        "water",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "waves.wgsl",
            "water_shape.wgsl",
            "water.wgsl"
        ),
    ),
    (
        "water moved",
        wgsl!(
            "globals.wgsl",
            "waves.wgsl",
            "water_shape.wgsl",
            "way.wgsl",
            "water_moved.wgsl"
        ),
    ),
    (
        "veil",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "lens.wgsl",
            "fullscreen.wgsl",
            "veil.wgsl"
        ),
    ),
    (
        "veiled",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "lens.wgsl",
            "fullscreen.wgsl",
            "light_scale.wgsl",
            "average.wgsl",
            "veil.wgsl",
            "veiled.wgsl"
        ),
    ),
    (
        "veil depth",
        wgsl!("globals.wgsl", "fullscreen.wgsl", "veil_depth.wgsl"),
    ),
    (
        "marks",
        wgsl!("globals.wgsl", "lens.wgsl", "fullscreen.wgsl", "marks.wgsl"),
    ),
    (
        "land depth",
        wgsl!(
            "globals.wgsl",
            "land.wgsl",
            "depth_grid.wgsl",
            "cast.wgsl",
            "land_depth.wgsl"
        ),
    ),
    (
        "wide depth",
        wgsl!(
            "globals.wgsl",
            "wide.wgsl",
            "cast.wgsl",
            "land_depth.wgsl",
            "depth_wide.wgsl"
        ),
    ),
    ("shadow", wgsl!("cast.wgsl", "shadow.wgsl")),
    (
        "distance",
        wgsl!(
            "globals.wgsl",
            "lens.wgsl",
            "fullscreen.wgsl",
            "distance.wgsl"
        ),
    ),
    (
        "occlusion",
        wgsl!(
            "globals.wgsl",
            "lens.wgsl",
            "fullscreen.wgsl",
            "lamps.wgsl",
            "figures.wgsl",
            "occlusion.wgsl"
        ),
    ),
    ("nearest", wgsl!("globals.wgsl", "nearest.wgsl")),
    ("blur", wgsl!("fullscreen.wgsl", "blur.wgsl")),
    (
        "resolve",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "fullscreen.wgsl",
            "light_scale.wgsl",
            "average.wgsl",
            "resolve.wgsl"
        ),
    ),
    ("bloom", wgsl!("fullscreen.wgsl", "bloom.wgsl")),
    (
        "glare",
        wgsl!(
            "globals.wgsl",
            "fullscreen.wgsl",
            "bloom.wgsl",
            "glare.wgsl",
            "light_scale.wgsl"
        ),
    ),
    (
        "present",
        wgsl!(
            "globals.wgsl",
            "fullscreen.wgsl",
            "stops.wgsl",
            "light_scale.wgsl",
            "present.wgsl"
        ),
    ),
    (
        "model",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "decals.wgsl",
            "packed.wgsl",
            "held.wgsl",
            "material.wgsl",
            "sway.wgsl",
            "relief.wgsl",
            "glance_told.wgsl",
            "graph.wgsl",
            "graph_none.wgsl",
            "model.wgsl"
        ),
    ),
    (
        "cutout",
        wgsl!(
            "globals.wgsl",
            "lens.wgsl",
            "material.wgsl",
            "sway.wgsl",
            "cast.wgsl",
            "cutout.wgsl"
        ),
    ),
    ("pieces", wgsl!("behind.wgsl", "pieces.wgsl")),
    ("hidden", wgsl!("behind.wgsl", "hidden.wgsl")),
    ("pose", wgsl!("packed.wgsl", "pose.wgsl")),
    (
        "surroundings",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "cloud_map.wgsl",
            "surroundings.wgsl"
        ),
    ),
    ("sky parts", wgsl!("sky_cells.wgsl", "sky_parts.wgsl")),
    (
        "trace",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "rays.wgsl",
            "sky_cells.wgsl",
            "there_by_chance.wgsl",
            "trace.wgsl"
        ),
    ),
    (
        "outlook find",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "rays.wgsl",
            "sky_cells.wgsl",
            "there_by_chance.wgsl",
            "trace.wgsl",
            "outlook_find.wgsl"
        ),
    ),
    ("outlook keep", wgsl!("outlook_keep.wgsl")),
    (
        "glance ask",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "packed.wgsl",
            "glance_told.wgsl",
            "glance_place.wgsl",
            "glance_ask.wgsl"
        ),
    ),
    (
        "glance",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "rays.wgsl",
            "sky_cells.wgsl",
            "trace.wgsl",
            "packed.wgsl",
            "glance_told.wgsl",
            "glance_place.wgsl",
            "glance_hit.wgsl",
            "glance.wgsl"
        ),
    ),
    ("sky", wgsl!("sky.wgsl")),
    (
        "clouds",
        wgsl!("globals.wgsl", "air.wgsl", "cloud_map.wgsl", "clouds.wgsl"),
    ),
    ("keep", wgsl!("rays.wgsl", "keep.wgsl")),
    (
        "nearby",
        wgsl!(
            "globals.wgsl",
            "air.wgsl",
            "lens.wgsl",
            "probes.wgsl",
            "outlooks.wgsl",
            "cloud_map.wgsl",
            "lamps.wgsl",
            "light.wgsl",
            "mirrors.wgsl",
            "figures.wgsl",
            "nearby.wgsl"
        ),
    ),
];

/// What comes before and after the text of a material made of nodes: in the shader for colours, and
/// in those for depth with each [`Sampling`].
pub(super) const fn graph_parts() -> [[&'static str; 2]; 3] {
    macro_rules! depth {
        ($samples:literal) => {
            [
                wgsl!(
                    $samples,
                    "globals.wgsl",
                    "packed.wgsl",
                    "material.wgsl",
                    "sway.wgsl",
                    "relief.wgsl",
                    "graph.wgsl"
                ),
                wgsl!("way.wgsl", "cast.wgsl", "graph_depth.wgsl"),
            ]
        };
    }
    [
        [
            wgsl!(
                "globals.wgsl",
                "stored.wgsl",
                "air.wgsl",
                "lens.wgsl",
                "probes.wgsl",
                "outlooks.wgsl",
                "cloud_map.wgsl",
                "lamps.wgsl",
                "light.wgsl",
                "mirrors.wgsl",
                "decals.wgsl",
                "packed.wgsl",
                "held.wgsl",
                "material.wgsl",
                "sway.wgsl",
                "relief.wgsl",
                "glance_told.wgsl",
                "graph.wgsl"
            ),
            wgsl!("model.wgsl"),
        ],
        depth!("samples.wgsl"),
        depth!("single.wgsl"),
    ]
}

/// The modules that read or draw to what the scene pass does.
const SAMPLED: [&str; 10] = [
    "focus",
    "water",
    "scene",
    "cutout",
    "veil",
    "veiled",
    "veil depth",
    "marks",
    "distance",
    "resolve",
];

/// Tells one version of all shaders here from another.
pub(crate) fn sum_of_shaders() -> picture_blocks::Sum {
    let texts = SHADERS.iter().map(|(_, text)| text.as_bytes());
    picture_blocks::Sum::of_all(&texts.collect::<Vec<_>>())
}

/// Several of [`module`], on as many threads.
fn modules<const N: usize>(
    device: &wgpu::Device,
    sampling: Sampling,
    names: [&str; N],
) -> [wgpu::ShaderModule; N] {
    let made = threads::each(N, |i| module(device, sampling, names[i]));
    made.try_into().expect("there is one for each")
}

/// A module of ours, without the counters that would end a loop which has no end: they cost time in every loop. Text that a game brings along goes through `create_shader_module`.
pub(super) fn trusted(
    device: &wgpu::Device,
    text: wgpu::ShaderModuleDescriptor,
) -> wgpu::ShaderModule {
    let checks = wgpu::ShaderRuntimeChecks {
        force_loop_bounding: false,
        ..wgpu::ShaderRuntimeChecks::checked()
    };
    // SAFETY: the shaders are ours, and all of their loops count to a limit, go through the bits of a number, which get
    // fewer, or go up through levels to the last. All other checks stay.
    unsafe { device.create_shader_module_trusted(text, checks) }
}

pub(super) fn module(device: &wgpu::Device, sampling: Sampling, name: &str) -> wgpu::ShaderModule {
    trusted(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some(name),
            source: wgpu::ShaderSource::Wgsl(source(sampling, name).into()),
        },
    )
}

/// What finds the triangles that rays meet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hunter {
    /// A shader, which goes through trees of boxes.
    Boxes,
    /// What the card has for that.
    Units,
}

impl Hunter {
    pub(super) const fn of(has_units: bool) -> Self {
        if has_units { Self::Units } else { Self::Boxes }
    }
}

/// The text of a module in [`SHADERS`] that sends rays.
fn ray_source(hunter: Hunter, name: &str) -> String {
    let text = source(Sampling::Four, name);
    match hunter {
        Hunter::Boxes => text + &fresh(wgsl!("walk.wgsl")),
        Hunter::Units => [
            "enable wgpu_ray_query;\n",
            &text,
            &fresh(wgsl!("units.wgsl")),
        ]
        .concat(),
    }
}

pub(super) fn ray_module(device: &wgpu::Device, hunter: Hunter, name: &str) -> wgpu::ShaderModule {
    let checks = wgpu::ShaderRuntimeChecks {
        force_loop_bounding: false,
        ray_query_initialization_tracking: false,
        ..wgpu::ShaderRuntimeChecks::checked()
    };
    let text = wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(ray_source(hunter, name).into()),
    };
    // SAFETY: the shaders are ours. Their loops count to a limit, or go through a tree or a query that has an end. A
    // query is started right before its only loop, is read after it, and `is_sound` keeps infinities and NaNs from it.
    unsafe { device.create_shader_module_trusted(text, checks) }
}

/// The text of a module in [`SHADERS`]. Those that send rays lack what [`ray_module`] adds.
pub(super) fn source(sampling: Sampling, name: &str) -> String {
    let found = SHADERS.iter().find(|(label, _)| *label == name);
    let text = found.unwrap_or_else(|| panic!("no shader {name}")).1;
    let first = match sampling {
        _ if !SAMPLED.contains(&name) => "",
        Sampling::Four => wgsl!("samples.wgsl"),
        Sampling::One => wgsl!("single.wgsl"),
    };
    // The ground walks through its surfaces as materials of nodes do.
    let walk = match name {
        "ground" | "wide ground" => materials::walk("layer", "i: i32, ", "i, ", "layer_high"),
        _ => String::new(),
    };
    [&fresh(first), &fresh(text), walk.as_str()].concat()
}

// Depth is reversed: one at the near plane, zero at infinity.
fn depth_state(write: bool, compare: wgpu::CompareFunction) -> Option<wgpu::DepthStencilState> {
    Some(wgpu::DepthStencilState {
        format: DEPTH,
        depth_write_enabled: Some(write),
        depth_compare: Some(compare),
        stencil: Default::default(),
        bias: Default::default(),
    })
}

fn shadow_state() -> Option<wgpu::DepthStencilState> {
    Some(wgpu::DepthStencilState {
        format: SHADOW,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::LessEqual),
        stencil: Default::default(),
        bias: wgpu::DepthBiasState {
            constant: 2,
            slope_scale: 1.6,
            clamp: 0.0,
        },
    })
}

/// Something to do while pictures go on without it.
pub(super) type Task = Box<dyn FnOnce() + Send>;

type Make = dyn Fn(u32) -> wgpu::RenderPipeline + Send + Sync;

/// When somebody needs what a [`Task`] makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum When {
    /// The next picture has nothing to draw with.
    Now,
    /// The pictures until then take longer.
    Soon,
    /// Perhaps never.
    Later,
}

/// Makes what a recipe says at any time, with these values of switches.
fn kept(
    recipe: &Recipe,
    device: &wgpu::Device,
) -> impl Fn(&[(&str, f64)]) -> wgpu::RenderPipeline + Send + Sync + use<> {
    let (device, module) = (device.clone(), recipe.module.clone());
    let layouts: Vec<_> = recipe.layouts.iter().copied().cloned().collect();
    let buffers: Vec<_> = (recipe.buffers.iter())
        .map(|b| (b.array_stride, b.step_mode, b.attributes.to_vec()))
        .collect();
    let [label, vertex] = [recipe.label, recipe.vertex].map(str::to_owned);
    let fragment = recipe.fragment.map(str::to_owned);
    let depth = recipe.depth.clone();
    let (strip, format, blend, samples) =
        (recipe.strip, recipe.format, recipe.blend, recipe.samples);
    let (cull, front, wire) = (recipe.cull, recipe.front, recipe.wire);
    move |switches| {
        let layouts: Vec<_> = layouts.iter().collect();
        let buffers: Vec<_> = (buffers.iter())
            .map(
                |(array_stride, step_mode, attributes)| wgpu::VertexBufferLayout {
                    array_stride: *array_stride,
                    step_mode: *step_mode,
                    attributes,
                },
            )
            .collect();
        Recipe {
            label: &label,
            layouts: &layouts,
            module: &module,
            vertex: &vertex,
            fragment: fragment.as_deref(),
            buffers: &buffers,
            strip,
            format,
            blend,
            depth: depth.clone(),
            samples,
            cull,
            front,
            switches,
            wire,
        }
        .build(&device)
    }
}

/// A pipeline that few pictures need. The first of them has it made.
pub(super) struct Rare {
    made: Arc<OnceLock<wgpu::RenderPipeline>>,
    make: Arc<dyn Fn() -> wgpu::RenderPipeline + Send + Sync>,
}

impl Rare {
    fn new(recipe: &Recipe, device: &wgpu::Device) -> Self {
        let make = kept(recipe, device);
        Self {
            made: Arc::default(),
            make: Arc::new(move || make(&[])),
        }
    }

    /// Nothing before [`Self::job`] is done.
    pub(super) fn get(&self) -> Option<&wgpu::RenderPipeline> {
        self.made.get()
    }

    /// Makes it, if nobody has.
    pub(super) fn job(&self) -> Option<(When, Task)> {
        let missing = self.made.get().is_none();
        missing.then(|| {
            let (made, make) = (self.made.clone(), self.make.clone());
            let task = move || {
                made.get_or_init(|| make());
            };
            (When::Now, Box::new(task) as Task)
        })
    }
}

/// Draws a kind of surface that the depth pass has. There is a pipeline that can do everything, and ones
/// that have only what a picture needs. All of them are made by [`Self::jobs`].
pub(super) struct Fitted {
    /// The general one is that without nothing.
    made: Arc<Mutex<BTreeMap<u32, wgpu::RenderPipeline>>>,
    make: Arc<Make>,
}

impl Fitted {
    fn new(recipe: &Recipe, device: &wgpu::Device) -> Self {
        let make = kept(recipe, device);
        let switch = |without| ("without", f64::from(without | without::UNSEEN));
        let adds_up = adds_up(recipe.samples);
        Self {
            made: Arc::default(),
            make: Arc::new(move |without| make(&[switch(without), adds_up])),
        }
    }

    /// The one that lacks what `without` names, or while that is being made, the one that lacks most of it
    /// and nothing else. They draw the same.
    pub(super) fn get(&self, without: u32) -> Option<wgpu::RenderPipeline> {
        let made = self.made();
        (made.iter())
            .filter(|(lacks, _)| *lacks & !without == 0)
            .max_by_key(|(lacks, _)| lacks.count_ones())
            .map(|(_, pipeline)| pipeline.clone())
    }

    /// Makes that one, and the general one for when pictures change, as far as they are missing.
    pub(super) fn jobs(&self, without: u32) -> impl Iterator<Item = (When, Task)> {
        let made = self.made();
        let [own, general] = [without, 0].map(|which| !made.contains_key(&which));
        drop(made);
        let when = match self.get(without) {
            Some(_) => When::Soon,
            None => When::Now,
        };
        let jobs = [
            own.then_some((when, without)),
            (general && without != 0).then_some((When::Later, 0)),
        ];
        jobs.into_iter().flatten().map(|(when, which)| {
            let (made, make) = (self.made.clone(), self.make.clone());
            let task = move || {
                let pipeline = make(which);
                let mut made = made.lock().unwrap_or_else(PoisonError::into_inner);
                made.insert(which, pipeline);
            };
            (when, Box::new(task) as Task)
        })
    }

    /// Whether any picture had such surfaces.
    pub(super) fn is_used(&self) -> bool {
        !self.made().is_empty()
    }

    fn made(&self) -> MutexGuard<'_, BTreeMap<u32, wgpu::RenderPipeline>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Makes at the same time what is asked for.
pub(super) fn do_all(jobs: impl Iterator<Item = (When, Task)>) {
    threads::scope(|scope| {
        for (_, job) in jobs {
            scope.spawn(job);
        }
    });
}

fn wires(device: &wgpu::Device) -> bool {
    device
        .features()
        .contains(wgpu::Features::POLYGON_MODE_LINE)
}

/// Shapes that lie over each other count once.
fn mark_blend(stage: Stage) -> Option<wgpu::BlendState> {
    matches!(stage, Stage::MarkAll | Stage::MarkSeen).then_some(ADDED)
}

fn mark_depth(stage: Stage) -> Option<wgpu::DepthStencilState> {
    use wgpu::CompareFunction::{Always, GreaterEqual};
    let seen = stage == Stage::MarkSeen;
    depth_state(false, if seen { GreaterEqual } else { Always })
}

/// What draws the shape for an outline reads. With one sample for each pixel the shape has more than
/// the scene, so it cannot be drawn against its depth and looks that up.
const fn shape_layout(layouts: &Layouts, sampling: Sampling) -> &wgpu::BindGroupLayout {
    match sampling {
        Sampling::Four => &layouts.globals,
        Sampling::One => &layouts.distance[1],
    }
}

impl Pipelines {
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        light: wgpu::TextureFormat,
        target: wgpu::TextureFormat,
        sampling: Sampling,
    ) -> Self {
        let names = [
            "scene",
            "shadow",
            "distance",
            "nearest",
            "occlusion",
            "blur",
            "resolve",
            "bloom",
            "glare",
            "present",
            "sun kept",
        ];
        let [
            scene,
            shadow,
            distance,
            nearest,
            occlusion,
            blur,
            resolve,
            bloom,
            glare,
            present,
            kept,
        ] = modules(device, sampling, names);

        use wgpu::VertexStepMode::{Instance, Vertex};
        const fn stride<T>() -> u64 {
            size_of::<T>() as u64
        }
        let buffer = |array_stride, step_mode, attributes| wgpu::VertexBufferLayout {
            array_stride,
            step_mode,
            attributes,
        };
        let vertex =
            wgpu::vertex_attr_array![0 => Float32x3, 1 => Snorm16x2, 2 => Float32x2, 3 => Unorm8x4];
        let instance =
            wgpu::vertex_attr_array![4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Uint32];
        let blade = wgpu::vertex_attr_array![
            0 => Float32x3, 1 => Unorm8x4, 2 => Unorm8x4, 3 => Float16x2, 4 => Uint32x2
        ];
        let sprite = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4];
        let meshes = [
            buffer(stride::<PackedVertex>(), Vertex, &vertex),
            buffer(stride::<PackedInstance>(), Instance, &instance),
        ];
        let positions = [
            buffer(stride::<PackedVertex>(), Vertex, &vertex[..1]),
            buffer(stride::<PackedInstance>(), Instance, &instance[..3]),
        ];
        let blades = [buffer(stride::<DrawnBlade>(), Instance, &blade)];
        let sprites = [buffer(stride::<PackedSprite>(), Instance, &sprite)];

        let depth = depth_state;
        let mesh = Recipe {
            label: "meshes",
            layouts: &[&layouts.frame, &layouts.world],
            module: &scene,
            vertex: "vs_mesh",
            fragment: Some("fs_mesh"),
            buffers: &meshes,
            strip: false,
            format: light,
            blend: None,
            // The depth pass has already kept the nearest surface.
            depth: depth(false, wgpu::CompareFunction::GreaterEqual),
            samples: sampling.count(),
            cull: None,
            front: wgpu::FrontFace::Ccw,
            switches: &[],
            wire: false,
        };
        let full = Recipe {
            vertex: "vs_full",
            buffers: &[],
            depth: None,
            samples: 1,
            ..mesh.clone()
        };
        let one = sampling == Sampling::One;
        let filled =
            depth_state(true, wgpu::CompareFunction::Always).map(|state| wgpu::DepthStencilState {
                format: SHADOW,
                ..state
            });
        let switches = ROWS.map(|rows| [("blade_rows", f64::from(rows))]);
        let (globals, marked) = ([&layouts.globals], [shape_layout(layouts, sampling)]);
        let adding = || {
            let [moved, past, upscale] = modules(device, sampling, ["moved", "past", "upscale"]);
            let blade = |i: usize| Recipe {
                label: "way of grass",
                layouts: &globals,
                module: &moved,
                vertex: "vs_blade",
                fragment: Some("fs_moved"),
                buffers: &blades,
                strip: true,
                format: WAY,
                depth: depth(false, wgpu::CompareFunction::Equal),
                switches: &switches[i],
                ..mesh.clone()
            };
            let past = Recipe {
                label: "past",
                layouts: &[&layouts.past],
                module: &past,
                fragment: Some("fs_past"),
                format: WAY,
                ..full.clone()
            };
            let pool = threads::Pool::shared();
            let (blades, (past, upscale)) = pool.join(
                || build_all(device, &std::array::from_fn::<_, { ROWS.len() }, _>(blade)),
                || {
                    pool.join(
                        || past.build(device),
                        || super::temporal::upscaling(device, &layouts.upscale, &upscale, light),
                    )
                },
            );
            Adding {
                blades,
                past,
                upscale,
            }
        };
        let adds_up = [adds_up(sampling.count())];
        let blade = |i: usize| Recipe {
            label: "grass",
            vertex: if ROWS[i] > 4 {
                "vs_blade"
            } else {
                "vs_blade_small"
            },
            fragment: Some(if ROWS[i] > 4 {
                "fs_blade"
            } else {
                "fs_blade_small"
            }),
            buffers: &blades,
            strip: true,
            depth: depth(true, wgpu::CompareFunction::Greater),
            switches: &switches[i],
            ..mesh.clone()
        };
        let shape = |stage| Recipe {
            label: "mesh shape",
            layouts: &marked,
            vertex: "vs_depth",
            fragment: Some(if stage == Stage::MarkAll {
                "fs_mark_all"
            } else {
                "fs_mark_seen"
            }),
            format: MASK,
            blend: mark_blend(stage),
            depth: mark_depth(stage).filter(|_| !one),
            samples: SAMPLES,
            ..mesh.clone()
        };
        let compute = || {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("nearest"),
                bind_group_layouts: &[Some(&layouts.nearest)],
                immediate_size: 0,
            });
            crate::compute_pipeline(
                device,
                &wgpu::ComputePipelineDescriptor {
                    label: Some("nearest"),
                    layout: Some(&layout),
                    module: &nearest,
                    entry_point: Some("cs_nearest"),
                    compilation_options: Default::default(),
                    cache: None,
                },
            )
        };
        let recipes = [
            Recipe {
                label: "shadow wipe",
                layouts: &[&layouts.caster],
                module: &shadow,
                vertex: "vs_wipe",
                fragment: None,
                buffers: &[],
                depth: filled.clone(),
                samples: 1,
                ..mesh.clone()
            },
            Recipe {
                label: "kept shadows",
                layouts: &[&layouts.kept],
                module: &kept,
                fragment: Some("fs_keep"),
                depth: filled,
                ..full.clone()
            },
            Recipe {
                label: "shadow",
                layouts: &[&layouts.caster],
                module: &shadow,
                vertex: "vs_shadow",
                fragment: None,
                buffers: &positions,
                depth: shadow_state(),
                samples: 1,
                ..mesh.clone()
            },
            Recipe {
                label: "depth",
                layouts: &[&layouts.globals],
                vertex: "vs_depth",
                fragment: None,
                depth: depth(true, wgpu::CompareFunction::Greater),
                ..mesh.clone()
            },
            Recipe {
                label: "distance",
                layouts: &[&layouts.distance[sampling as usize]],
                module: &distance,
                fragment: Some("fs_distance"),
                format: DISTANCE,
                ..full.clone()
            },
            Recipe {
                label: "occlusion",
                layouts: &[&layouts.occlusion],
                module: &occlusion,
                fragment: Some("fs_occlusion"),
                format: OCCLUSION,
                switches: &adds_up,
                ..full.clone()
            },
            Recipe {
                label: "occlusion blur",
                layouts: &[&layouts.blur],
                module: &blur,
                fragment: Some("fs_blur"),
                format: OCCLUSION,
                ..full.clone()
            },
            shape(Stage::MarkAll),
            shape(Stage::MarkSeen),
            Recipe {
                label: "sprites",
                vertex: "vs_sprite",
                fragment: Some("fs_sprite"),
                buffers: &sprites,
                strip: true,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                depth: depth(false, wgpu::CompareFunction::Greater),
                ..mesh.clone()
            },
            Recipe {
                label: "sky",
                vertex: "vs_sky",
                fragment: Some("fs_sky"),
                buffers: &[],
                ..mesh.clone()
            },
            Recipe {
                label: "resolve",
                layouts: &[&layouts.resolve[sampling as usize]],
                module: &resolve,
                fragment: Some("fs_resolve"),
                ..full.clone()
            },
            Recipe {
                label: "bloom bright",
                layouts: &[&layouts.glare],
                module: &glare,
                fragment: Some("fs_glare"),
                ..full.clone()
            },
            Recipe {
                label: "bloom shrink",
                layouts: &[&layouts.bloom],
                module: &bloom,
                fragment: Some("fs_shrink"),
                ..full.clone()
            },
            Recipe {
                label: "bloom grow",
                layouts: &[&layouts.bloom],
                module: &bloom,
                fragment: Some("fs_grow"),
                blend: Some(SHARED),
                ..full.clone()
            },
            Recipe {
                label: "present",
                layouts: &[&layouts.present],
                module: &present,
                fragment: Some("fs_present"),
                format: target,
                ..full.clone()
            },
        ];
        let pool = threads::Pool::shared();
        let ((made, blades), (adding, nearest)) = pool.join(
            || {
                pool.join(
                    || build_all(device, &recipes),
                    || build_all(device, &std::array::from_fn::<_, { ROWS.len() }, _>(blade)),
                )
            },
            || pool.join(|| one.then(adding), compute),
        );
        let glass = Rare::new(
            &Recipe {
                label: "blended meshes",
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                ..mesh.clone()
            },
            device,
        );
        let wire = wires(device).then(|| Rare::new(&mesh.clone().wire(), device));
        let mesh = Fitted::new(&mesh, device);
        let [
            wipe,
            keep,
            shadow,
            depth,
            distance,
            occlusion,
            blur,
            all,
            seen,
            sprite,
            sky,
            resolve,
            bright,
            shrink,
            grow,
            present,
        ] = made;
        Self {
            wipe,
            keep,
            shadow,
            depth,
            distance,
            nearest,
            occlusion,
            blur,
            mesh,
            glass,
            shape: [all, seen],
            wire,
            blades,
            sprite,
            sky,
            resolve,
            bright,
            shrink,
            grow,
            present,
            adding,
        }
    }
}

/// Which sides of a triangle show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Faces {
    pub both: bool,
    /// The transform turns triangles inside out.
    pub mirrored: bool,
}

/// What sets the pipelines of one model part apart from those of another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct ModelKey {
    /// The bits of `features` in model.wgsl.
    pub features: u32,
    /// What the picture does without, as in light.wgsl.
    pub without: u32,
    /// Its texture has holes.
    pub cut: bool,
    pub faces: Faces,
    pub graph: GraphKey,
}

/// Which nodes a material is made of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct GraphKey {
    /// Zero for the materials that come with models.
    pub module: u32,
    /// They move points or cut holes, so passes without colours need them too.
    pub shapes: bool,
}

/// The shaders of a material made of nodes.
#[derive(Clone)]
pub(super) struct GraphModules {
    pub model: wgpu::ShaderModule,
    /// For each [`Sampling`]. They also find how far things have come.
    pub depth: [wgpu::ShaderModule; 2],
}

/// The passes that draw models.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    Shadow,
    Depth,
    Scene,
    /// Edges of triangles, in place of all others.
    Wire,
    /// All of the shape for an outline, and what is seen of it.
    MarkAll,
    MarkSeen,
    /// Where it was in the last picture.
    Moved,
    /// How a smooth surface lies, for rays that look for what it mirrors, see glance.rs.
    Glance,
}

/// Shares of a pixel that a shape covers, and that is seen of it.
pub(super) const MASK: wgpu::TextureFormat = wgpu::TextureFormat::Rg8Unorm;

/// What names a pipeline of a model.
type Made = (Stage, Sampling, ModelKey);

/// Pipelines for models, made when a model first needs them, and what turns pictures into
/// textures. Copies share what one of them has made, also on other threads.
#[derive(Clone)]
pub(super) struct ModelPipelines {
    model: wgpu::ShaderModule,
    /// For each [`Sampling`].
    cutout: [wgpu::ShaderModule; 2],
    moved: wgpu::ShaderModule,
    bloom: wgpu::ShaderModule,
    light: wgpu::TextureFormat,
    made: Arc<Mutex<BTreeMap<Made, wgpu::RenderPipeline>>>,
    graphs: Arc<Mutex<BTreeMap<u32, GraphModules>>>,
    /// Whether pictures have one sample for each pixel.
    one: Arc<AtomicBool>,
    /// What the last picture did without. New models get pipelines for that as well.
    without: Arc<AtomicU32>,
    /// Average a texture into the next level, in linear light, sRGB and that of the scene.
    halve: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    smooth: wgpu::Sampler,
}

/// The bits of model.wgsl that change more than the shader.
const BLENDED: u32 = 4;
const THROUGH: u32 = 256;
const UNLIT: u32 = 8;
const RELIEF: u32 = 1;
const TWINS: u32 = 262_144;
const TANGENTS: u32 = 2;
const GRAPH: u32 = 2048;
const COAT: u32 = 16;
const METAL_ROUGH: u32 = 4096;

/// Bits of `without` in light.wgsl.
pub(super) mod without {
    /// Panels, and lamps with shadow maps.
    pub const SPECIAL_LAMPS: u32 = 1;
    /// Shadows whose edge widens with distance.
    pub const SOFT_EDGES: u32 = 2;
    pub const DECALS: u32 = 4;
    /// Any that shine on surfaces by themselves.
    pub const LAMPS: u32 = 64;
    pub const BOUNCE: u32 = 8;
    /// What stands around in smooth surfaces.
    pub const MIRRORS: u32 = 32;
    /// Surfaces that are not in the depth pass, or not alone at their pixel. All others find their
    /// bounced light where a pass has left it, and need not ask the probes.
    pub const UNSEEN: u32 = 16;
    /// Small things that glow and light each pixel for itself.
    pub const GLOWS: u32 = 128;
    /// Rays of their own for what smooth surfaces mirror.
    pub const GLANCES: u32 = 256;
}

impl ModelKey {
    /// The key of the pipeline that draws this whatever the picture does without.
    pub(super) const fn general(self) -> Self {
        Self { without: 0, ..self }
    }
}

impl ModelPipelines {
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        light: wgpu::TextureFormat,
    ) -> Self {
        let of = [
            (Sampling::Four, "model"),
            (Sampling::Four, "cutout"),
            (Sampling::One, "cutout"),
            (Sampling::One, "moved"),
            (Sampling::Four, "bloom"),
        ];
        let made = threads::each(of.len(), |i| module(device, of[i].0, of[i].1));
        let [model, four, one, moved, bloom] = made.try_into().expect("there is one for each");
        let mut out = Self {
            model,
            cutout: [four, one],
            moved,
            bloom,
            light,
            made: Arc::default(),
            graphs: Arc::default(),
            one: Arc::default(),
            without: Arc::new(AtomicU32::new(without::SPECIAL_LAMPS | without::DECALS)),
            halve: Vec::new(),
            smooth: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("halve"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
        };
        let formats = [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Rg16Float,
            light,
        ];
        let read = [&layouts.bloom];
        let halve = build_all(
            device,
            &formats.map(|format| Recipe {
                label: "halve",
                layouts: &read,
                module: &out.bloom,
                vertex: "vs_full",
                fragment: Some("fs_halve"),
                buffers: &[],
                strip: false,
                format,
                blend: None,
                depth: None,
                samples: 1,
                cull: None,
                front: wgpu::FrontFace::Ccw,
                switches: &[],
                wire: false,
            }),
        );
        out.halve = std::iter::zip(formats, halve).collect();
        out
    }

    /// Format of the scene before tone mapping.
    pub(super) const fn light(&self) -> wgpu::TextureFormat {
        self.light
    }

    /// Makes what a part needs before it is first drawn.
    pub(super) fn prepare(&self, device: &wgpu::Device, layouts: &Layouts, key: ModelKey) {
        self.need(device, layouts, Stage::Scene, key);
        self.need(device, layouts, Stage::Scene, self.fitted(key));
        if key.features & (BLENDED | THROUGH) == 0 {
            self.need(device, layouts, Stage::Depth, key);
            self.need(device, layouts, Stage::Shadow, key);
        }
    }

    /// Whether all is there that [`Self::prepare`] makes.
    pub(super) fn is_prepared(&self, key: ModelKey) -> bool {
        let made = self.made();
        let there = |stage, key| made.contains_key(&self.name(stage, key));
        let hides = key.features & (BLENDED | THROUGH) == 0;
        there(Stage::Scene, key)
            && there(Stage::Scene, self.fitted(key))
            && (!hides || (there(Stage::Depth, key) && there(Stage::Shadow, key)))
    }

    /// What the last picture did without.
    pub(super) fn without(&self) -> u32 {
        self.without.load(Ordering::Relaxed)
    }

    pub(super) fn set_without(&self, without: u32) {
        self.without.store(without, Ordering::Relaxed);
    }

    pub(super) fn set_sampling(&self, sampling: Sampling) {
        self.one.store(sampling == Sampling::One, Ordering::Relaxed);
    }

    fn sampling(&self) -> Sampling {
        if self.one.load(Ordering::Relaxed) {
            Sampling::One
        } else {
            Sampling::Four
        }
    }

    /// Names a pipeline by what makes a difference to it.
    fn name(&self, stage: Stage, key: ModelKey) -> Made {
        Self::named(self.sampling(), stage, key)
    }

    fn named(sampling: Sampling, stage: Stage, key: ModelKey) -> Made {
        let sampling = match stage {
            Stage::Shadow | Stage::Glance => Sampling::Four,
            _ => sampling,
        };
        (stage, sampling, Self::relevant(stage, key))
    }

    /// Those that pictures with `sampling` need to go on with what the others have drawn, as far as they
    /// are missing. For [`Self::make`].
    pub(super) fn others(&self, sampling: Sampling) -> BTreeSet<Made> {
        let made = self.made();
        // Wire frames never add up, and only pictures that do ask where something was.
        let shared = |name: &&Made| !matches!(name.0, Stage::Wire | Stage::Moved);
        let used = made.keys().filter(shared);
        let alike = used.flat_map(|&(stage, _, key)| {
            let moved = stage == Stage::Depth && sampling == Sampling::One;
            let moved = moved.then_some(Stage::Moved);
            let stages = std::iter::once(stage).chain(moved);
            stages.map(move |stage| Self::named(sampling, stage, key))
        });
        alike.filter(|name| !made.contains_key(name)).collect()
    }

    /// The key of the pipeline that has only what the picture needs.
    pub(super) fn fitted(&self, key: ModelKey) -> ModelKey {
        let mut without = self.without.load(Ordering::Relaxed);
        if key.features & (BLENDED | THROUGH) == 0 {
            without |= without::UNSEEN;
        }
        ModelKey { without, ..key }
    }

    /// Those of `keys` that have no pipeline for this stage yet, each once.
    pub(super) fn unmade(
        &self,
        stage: Stage,
        keys: impl Iterator<Item = ModelKey>,
    ) -> Vec<(Stage, ModelKey)> {
        let made = self.made();
        let (mut last, mut out) = (None, Vec::new());
        for key in keys {
            // Neighbours are often alike.
            if last.replace(key) == Some(key) {
                continue;
            }
            let name = self.name(stage, key);
            let new = (stage, name.2);
            if !made.contains_key(&name) && !out.contains(&new) {
                out.push(new);
            }
        }
        out
    }

    /// Leaves out of a key what makes no difference to a stage.
    const fn relevant(stage: Stage, key: ModelKey) -> ModelKey {
        let features = match stage {
            Stage::Scene => key.features,
            // Edges show what moves points.
            Stage::Wire => key.features & GRAPH,
            Stage::Moved => 0,
            Stage::Glance => key.features & (RELIEF | TANGENTS | COAT | METAL_ROUGH | TWINS),
            // Holes may come from the way a relief bends.
            _ if key.graph.shapes && key.cut => key.features & (RELIEF | TANGENTS | TWINS),
            _ => 0,
        };
        let without = match stage {
            Stage::Scene if key.features & UNLIT == 0 => key.without,
            _ => 0,
        };
        let faces = match stage {
            // Shadows fall from both sides.
            Stage::Shadow | Stage::Wire => Faces {
                both: true,
                mirrored: false,
            },
            _ => key.faces,
        };
        ModelKey {
            features,
            without,
            cut: key.cut && !matches!(stage, Stage::Wire | Stage::Moved),
            faces,
            graph: match stage {
                Stage::Scene | Stage::Wire | Stage::Glance => key.graph,
                _ if key.graph.shapes => key.graph,
                _ => GraphKey {
                    module: 0,
                    shapes: false,
                },
            },
        }
    }

    pub(super) fn add_graph(&self, id: u32, modules: GraphModules) {
        let mut graphs = self.graphs.lock().unwrap_or_else(PoisonError::into_inner);
        graphs.insert(id, modules);
    }

    /// Drops the shaders and pipelines of all others.
    pub(super) fn keep_graphs(&self, used: &BTreeSet<u32>) {
        let mut graphs = self.graphs.lock().unwrap_or_else(PoisonError::into_inner);
        let before = graphs.len();
        graphs.retain(|id, _| used.contains(id));
        if graphs.len() < before {
            let kept = |key: &ModelKey| key.graph.module == 0 || used.contains(&key.graph.module);
            self.made().retain(|(.., key), _| kept(key));
        }
    }

    pub(super) fn get(&self, stage: Stage, key: ModelKey) -> Option<wgpu::RenderPipeline> {
        self.made().get(&self.name(stage, key)).cloned()
    }

    /// The same, or while that is missing, the one that leaves out most of what `key` does and nothing
    /// else. It draws the same, only slower.
    pub(super) fn like(&self, stage: Stage, key: ModelKey) -> Option<wgpu::RenderPipeline> {
        if let Some(own) = self.get(stage, key) {
            return Some(own);
        }
        let (stage, sampling, key) = self.name(stage, key);
        let alike = |(other, with, has): &Made| {
            let same = ModelKey {
                without: key.without,
                ..*has
            };
            (*other, *with, same) == (stage, sampling, key) && has.without & !key.without == 0
        };
        (self.made().iter())
            .filter(|(name, _)| alike(name))
            .max_by_key(|((.., has), _)| has.without.count_ones())
            .map(|(_, pipeline)| pipeline.clone())
    }

    fn made(&self) -> MutexGuard<'_, BTreeMap<Made, wgpu::RenderPipeline>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn need(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        stage: Stage,
        key: ModelKey,
    ) {
        self.make(device, layouts, self.name(stage, key));
    }

    pub(super) fn make(&self, device: &wgpu::Device, layouts: &Layouts, name: Made) {
        if self.made().contains_key(&name) {
            return;
        }
        let (stage, sampling, key) = name;
        use wgpu::VertexStepMode::{Instance, Vertex};
        let buffer = |array_stride, step_mode, attributes| wgpu::VertexBufferLayout {
            array_stride,
            step_mode,
            attributes,
        };
        let position = wgpu::vertex_attr_array![0 => Float32x3];
        let frame = wgpu::vertex_attr_array![1 => Uint32x2];
        let look = wgpu::vertex_attr_array![2 => Float32x4, 3 => Unorm8x4];
        let placed = wgpu::vertex_attr_array![
            4 => Float32x4, 5 => Float32x4, 6 => Float32x4,
            7 => Float16x4, 8 => Float16x4
        ];
        let buffers = [
            buffer(12, Vertex, &position),
            buffer(8, Vertex, &frame),
            buffer(size_of::<PackedLook>() as u64, Vertex, &look),
            buffer(size_of::<Placement>() as u64, Instance, &placed),
        ];
        use wgpu::CompareFunction::{Equal, Greater, GreaterEqual};
        let front = if key.faces.mirrored {
            wgpu::FrontFace::Cw
        } else {
            wgpu::FrontFace::Ccw
        };
        let blended = key.features & (BLENDED | THROUGH) != 0;
        let switches = [
            ("features", f64::from(key.features)),
            ("without", f64::from(key.without)),
            adds_up(sampling.count()),
        ];
        let nodes = match key.graph.module {
            0 => None,
            id => {
                let graphs = self.graphs.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(modules) = graphs.get(&id) else {
                    return;
                };
                Some(modules.clone())
            }
        };
        let whole = [
            &layouts.frame,
            &layouts.world,
            &layouts.finish,
            &layouts.values,
        ];
        let scene = Recipe {
            label: "models",
            layouts: &whole[..3 + usize::from(nodes.is_some())],
            module: nodes.as_ref().map_or(&self.model, |nodes| &nodes.model),
            vertex: "vs_model",
            fragment: Some("fs_model"),
            buffers: &buffers,
            strip: false,
            format: self.light,
            blend: blended.then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth: if key.features & THROUGH != 0 {
                depth_state(true, Greater)
            } else if key.cut {
                // Only where the depth pass has not cut a hole.
                depth_state(false, Equal)
            } else {
                depth_state(false, GreaterEqual)
            },
            samples: sampling.count(),
            cull: (!key.faces.both).then_some(wgpu::Face::Back),
            front,
            switches: &switches,
            wire: false,
        };
        let one = sampling == Sampling::One;
        let first = match stage {
            Stage::Shadow => &layouts.caster,
            Stage::MarkAll | Stage::MarkSeen => shape_layout(layouts, sampling),
            _ => &layouts.globals,
        };
        let reliefs = [("features", f64::from(key.features))];
        let holed = [first, &layouts.holes];
        let noded = [first, &layouts.finish, &layouts.values];
        let before = wgpu::vertex_attr_array![9 => Float32x4, 10 => Float32x4, 11 => Float32x4];
        // Nodes that move points also want to know what is there, which has the places after 0.
        let was = match nodes {
            Some(_) => wgpu::vertex_attr_array![12 => Float32x3],
            None => wgpu::vertex_attr_array![1 => Float32x3],
        };
        let moved = [
            buffers[0].clone(),
            buffer(12, Vertex, &was),
            buffers[3].clone(),
            buffer(size_of::<Placement>() as u64, Instance, &before),
            buffers[1].clone(),
            buffers[2].clone(),
        ];
        let recipe = match stage {
            Stage::Scene => scene,
            Stage::Wire => scene.wire(),
            Stage::Glance => Recipe {
                label: "smooth surfaces",
                fragment: Some("fs_glance"),
                format: super::bounce::WISHES,
                blend: None,
                depth: depth_state(true, Greater),
                samples: 1,
                ..scene
            },
            Stage::Moved => Recipe {
                label: "ways of models",
                layouts: if nodes.is_some() { &noded } else { &holed[..1] },
                module: (nodes.as_ref()).map_or(&self.moved, |nodes| &nodes.depth[1]),
                vertex: "vs_moved",
                fragment: Some("fs_moved"),
                buffers: if nodes.is_some() { &moved } else { &moved[..4] },
                format: WAY,
                blend: None,
                // The scene pass has left its depth there.
                depth: depth_state(false, Equal),
                switches: &[],
                ..scene
            },
            _ => Recipe {
                label: match stage {
                    Stage::Shadow => "model shadows",
                    Stage::Depth => "model depth",
                    _ => "model shape",
                },
                layouts: match nodes {
                    Some(_) => &noded,
                    None => &holed[..1 + usize::from(key.cut)],
                },
                module: &nodes.as_ref().map_or(&self.cutout, |nodes| &nodes.depth)
                    [sampling as usize],
                format: MASK,
                blend: mark_blend(stage),
                vertex: match (stage, key.cut) {
                    (Stage::Shadow, false) => "vs_shadow",
                    (Stage::Shadow, true) => "vs_cut_shadow",
                    (_, false) => "vs_depth",
                    (_, true) => "vs_cut_depth",
                },
                fragment: match (stage, key.cut) {
                    (Stage::MarkAll, false) => Some("fs_mark_all"),
                    (Stage::MarkAll, true) => Some("fs_mark_holed_all"),
                    (Stage::MarkSeen, false) => Some("fs_mark_seen"),
                    (Stage::MarkSeen, true) => Some("fs_mark_holed_seen"),
                    (_, false) => None,
                    (Stage::Shadow, true) => Some("fs_cut_shadow"),
                    (_, true) => Some("fs_cut_depth"),
                },
                depth: match stage {
                    Stage::Shadow => shadow_state(),
                    Stage::Depth => depth_state(true, Greater),
                    _ => mark_depth(stage).filter(|_| !one),
                },
                samples: match stage {
                    Stage::Shadow => 1,
                    Stage::Depth => sampling.count(),
                    _ => SAMPLES,
                },
                switches: if nodes.is_some() { &reliefs } else { &[] },
                ..scene
            },
        };
        // This takes long, so nobody has to wait for the list meanwhile. Two threads may make the
        // same, and one of them is dropped.
        let built = recipe.build(device);
        self.made().entry(name).or_insert(built);
    }

    /// Draws the light of the scene at half the size.
    pub(super) fn half(&self) -> &wgpu::RenderPipeline {
        let (_, pipeline) = (self.halve.iter())
            .find(|(format, _)| *format == self.light)
            .expect("made with the rest");
        pipeline
    }

    /// Fills all levels of a texture below the first by averaging the one above.
    pub(super) fn halve(
        &self,
        ctx: &GpuContext,
        layouts: &Layouts,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
    ) {
        let format = target.format();
        let Some((_, pipeline)) = self.halve.iter().find(|(f, _)| *f == format) else {
            return;
        };
        let view = |level| {
            target.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        use wgpu::BindingResource::{Sampler, TextureView};
        for level in 1..target.mip_level_count() {
            let from = bind(
                &ctx.device,
                "halve",
                &layouts.bloom,
                &[TextureView(&view(level - 1)), Sampler(&self.smooth)],
            );
            let to = view(level);
            let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("halve"),
                color_attachments: &[Some(color_target(&to, clear))],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &from, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// A texture with all its levels, which are still empty.
    pub(super) fn picture(
        device: &wgpu::Device,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
    ) -> wgpu::Texture {
        use wgpu::TextureUsages as Usage;
        let levels = width.max(height).ilog2() + 1;
        device.create_texture(&wgpu::TextureDescriptor {
            usage: Usage::TEXTURE_BINDING | Usage::COPY_DST | Usage::RENDER_ATTACHMENT,
            ..texture("model picture", extent(width, height, 1), format, levels)
        })
    }
}

/// Draw height fields.
pub(super) struct GroundPipelines {
    shadow: wgpu::RenderPipeline,
    depth: wgpu::RenderPipeline,
    pub wire: Option<Rare>,
    pub scene: Fitted,
    /// Shadow and depth of pieces with holes.
    holed: Option<[wgpu::RenderPipeline; 2]>,
}

impl GroundPipelines {
    /// `wide` is for ground that comes in tiles.
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        light: wgpu::TextureFormat,
        (wide, sampling): (bool, Sampling),
    ) -> Self {
        let (names, shape, whole) = if wide {
            let names = ["wide ground", "wide depth"];
            (names, &layouts.wide_shape, &layouts.wide)
        } else {
            (["ground", "land depth"], &layouts.land_shape, &layouts.land)
        };
        let [ground, depth] = names.map(|name| module(device, sampling, name));
        let piece = wgpu::vertex_attr_array![0 => Uint32x3];
        let buffers = [wgpu::VertexBufferLayout {
            array_stride: size_of::<Piece>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &piece,
        }];
        let scene = Recipe {
            label: "ground",
            layouts: &[&layouts.frame, &layouts.world, whole],
            module: &ground,
            vertex: "vs_ground",
            fragment: Some("fs_ground"),
            buffers: &buffers,
            strip: false,
            format: light,
            blend: None,
            depth: depth_state(false, wgpu::CompareFunction::GreaterEqual),
            samples: sampling.count(),
            cull: None,
            front: wgpu::FrontFace::Ccw,
            switches: &[],
            wire: false,
        };
        let of_light = [&layouts.caster, shape];
        let of_eye = [&layouts.globals, shape];
        let shadow = Recipe {
            label: "ground shadows",
            layouts: &of_light,
            module: &depth,
            vertex: "vs_shadow",
            fragment: None,
            depth: shadow_state(),
            samples: 1,
            ..scene.clone()
        };
        let depth = Recipe {
            label: "ground depth",
            layouts: &of_eye,
            module: &depth,
            vertex: "vs_depth",
            fragment: None,
            depth: depth_state(true, wgpu::CompareFunction::Greater),
            ..scene.clone()
        };
        let mut recipes = vec![shadow.clone(), depth.clone()];
        if wide {
            for (recipe, vertex) in [(shadow, "vs_holed_shadow"), (depth, "vs_holed_depth")] {
                recipes.push(Recipe {
                    vertex,
                    fragment: Some("fs_cut_ground"),
                    ..recipe
                });
            }
        }
        let mut made = build_each(device, &recipes).into_iter();
        let mut next = || made.next().expect("there is one for each");
        Self {
            shadow: next(),
            depth: next(),
            holed: wide.then(|| [next(), next()]),
            wire: wires(device).then(|| Rare::new(&scene.clone().wire(), device)),
            scene: Fitted::new(&scene, device),
        }
    }

    /// `without` as in [`Fitted::get`].
    pub(super) fn get(
        &self,
        stage: Stage,
        holed: bool,
        without: u32,
    ) -> Option<wgpu::RenderPipeline> {
        match (stage, &self.holed) {
            (Stage::Shadow, Some([shadow, _])) if holed => Some(shadow.clone()),
            (Stage::Depth, Some([_, depth])) if holed => Some(depth.clone()),
            (Stage::Shadow, _) => Some(self.shadow.clone()),
            (Stage::Depth, _) => Some(self.depth.clone()),
            (Stage::Scene, _) => self.scene.get(without),
            (Stage::Wire, _) => self.wire.as_ref()?.get().cloned(),
            (Stage::MarkAll | Stage::MarkSeen | Stage::Moved | Stage::Glance, _) => None,
        }
    }
}

/// Draw water.
pub(super) struct WaterPipelines {
    /// The surface, for what is wide and for rivers.
    pub surface: [wgpu::RenderPipeline; 2],
    /// What stands around in the mirror of it.
    pub stands: [wgpu::RenderPipeline; 2],
    /// What everything looks like from below the surface.
    pub under: wgpu::RenderPipeline,
    /// How far the surface has come since the last picture, if pictures add up.
    pub moved: Option<[wgpu::RenderPipeline; 2]>,
}

impl WaterPipelines {
    /// They leave out what of [`without`] is in `lacks`.
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        light: wgpu::TextureFormat,
        (sampling, lacks): (Sampling, u32),
    ) -> Self {
        let [module, ways] = ["water", "water moved"].map(|name| module(device, sampling, name));
        let points = wgpu::vertex_attr_array![
            0 => Float32x3, 1 => Float32x2, 2 => Float32x2, 3 => Float32, 4 => Float32
        ];
        let buffers = [wgpu::VertexBufferLayout {
            array_stride: size_of::<super::water::RiverPoint>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &points,
        }];
        let switches = [("without", f64::from(lacks | without::UNSEEN))];
        let wide = Recipe {
            label: "water",
            layouts: &[&layouts.frame, &layouts.world, &layouts.water],
            module: &module,
            vertex: "vs_wide",
            fragment: Some("fs_water"),
            buffers: &[],
            strip: false,
            format: light,
            blend: None,
            depth: depth_state(true, wgpu::CompareFunction::Greater),
            samples: sampling.count(),
            cull: None,
            front: wgpu::FrontFace::Ccw,
            switches: &switches,
            wire: false,
        };
        let river = Recipe {
            label: "river",
            vertex: "vs_river",
            buffers: &buffers,
            ..wide.clone()
        };
        let under = Recipe {
            label: "under water",
            layouts: &[
                &layouts.frame,
                &layouts.world,
                &layouts.under[sampling as usize],
            ],
            vertex: "vs_under",
            fragment: Some("fs_under"),
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth: None,
            ..wide.clone()
        };
        let ways_of = [&layouts.globals, &layouts.world, &layouts.water];
        let surfaces = [wide, river];
        let stands = surfaces.clone().map(|surface| Recipe {
            fragment: Some("fs_stands"),
            format: super::water::STANDS,
            samples: 1,
            ..surface
        });
        let moved = surfaces.clone().map(|surface| Recipe {
            label: "way of water",
            layouts: &ways_of,
            module: &ways,
            fragment: Some("fs_moved"),
            format: WAY,
            depth: depth_state(false, wgpu::CompareFunction::Equal),
            switches: &[],
            ..surface
        });
        let moves = sampling == Sampling::One;
        let recipes = surfaces.into_iter().chain(stands).chain([under]);
        let recipes: Vec<_> = recipes.chain(moved.into_iter().filter(|_| moves)).collect();
        let mut made = build_each(device, &recipes).into_iter();
        let mut next = || made.next().expect("there is one for each");
        Self {
            surface: [next(), next()],
            stands: [next(), next()],
            under: next(),
            moved: moves.then(|| [next(), next()]),
        }
    }
}

/// Draw particles and trails.
pub(super) struct PuffPipelines {
    pub particles: wgpu::RenderPipeline,
    pub ribbons: wgpu::RenderPipeline,
    /// Lay a layer of full and of half size over the scene: inside surfaces, and at their edges.
    pub veils: [[wgpu::RenderPipeline; 2]; 2],
    /// Resolve the scene together with a layer.
    pub veiled: [wgpu::RenderPipeline; 2],
    /// Give a layer the depth of the scene.
    pub depths: [wgpu::RenderPipeline; 2],
}

impl PuffPipelines {
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        light: wgpu::TextureFormat,
        sampling: Sampling,
    ) -> Self {
        let [puffs, veil, veiled, depths] =
            ["puffs", "veil", "veiled", "veil depth"].map(|name| module(device, sampling, name));
        let which = sampling as usize;
        let over = Recipe {
            label: "veil",
            layouts: &[&layouts.veil[which]],
            module: &veil,
            vertex: "vs_full",
            fragment: None,
            buffers: &[],
            strip: false,
            format: light,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth: depth_state(false, wgpu::CompareFunction::Always),
            samples: sampling.count(),
            cull: None,
            front: wgpu::FrontFace::Ccw,
            switches: &[],
            wire: false,
        };
        let sizes = |recipe: Recipe| {
            [0.0, 1.0].map(|half| {
                Recipe {
                    switches: &[("features", half)],
                    ..recipe.clone()
                }
                .build(device)
            })
        };
        let lay = |fragment| Recipe {
            fragment: Some(fragment),
            ..over.clone()
        };
        let [plain, edges] = ["fs_veil", "fs_veil_edges"].map(|f| sizes(lay(f)));
        let [[full, full_edges], [half, half_edges]] = {
            let ([a, b], [c, d]) = (plain, edges);
            [[a, c], [b, d]]
        };
        let make = |label, vertex| {
            Recipe {
                label,
                layouts: &[&layouts.frame, &layouts.world, &layouts.puffs],
                module: &puffs,
                vertex,
                fragment: Some("fs_puff"),
                buffers: &[],
                strip: true,
                format: VEIL,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                depth: depth_state(false, wgpu::CompareFunction::Greater),
                samples: 1,
                cull: None,
                front: wgpu::FrontFace::Ccw,
                switches: &[],
                wire: false,
            }
            .build(device)
        };
        Self {
            particles: make("particles", "vs_particle"),
            ribbons: make("ribbons", "vs_ribbon"),
            veils: [[full, full_edges], [half, half_edges]],
            veiled: sizes(Recipe {
                label: "veiled",
                layouts: &[&layouts.veiled[which]],
                module: &veiled,
                fragment: Some("fs_veiled"),
                blend: None,
                depth: None,
                samples: 1,
                ..over.clone()
            }),
            depths: sizes(Recipe {
                label: "layer depth",
                layouts: &[&layouts.distance[which]],
                module: &depths,
                fragment: Some("fs_cut_to_layer"),
                blend: None,
                depth: depth_state(true, wgpu::CompareFunction::Always),
                samples: 1,
                ..over.clone()
            }),
        }
    }
}

/// Draw marks on a finished picture.
pub(super) struct MarkPipelines {
    pub lines: wgpu::RenderPipeline,
    pub grid: wgpu::RenderPipeline,
    pub outline: wgpu::RenderPipeline,
}

impl MarkPipelines {
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        target: wgpu::TextureFormat,
        sampling: Sampling,
    ) -> Self {
        let marks = module(device, sampling, "marks");
        let line = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4];
        let buffers = [wgpu::VertexBufferLayout {
            array_stride: size_of::<Line>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &line,
        }];
        let lines = Recipe {
            label: "lines",
            layouts: &[&layouts.mark[sampling as usize]],
            module: &marks,
            vertex: "vs_line",
            fragment: Some("fs_line"),
            buffers: &buffers,
            strip: true,
            format: target,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            depth: None,
            samples: 1,
            cull: None,
            front: wgpu::FrontFace::Ccw,
            switches: &[],
            wire: false,
        };
        let full = |label, fragment| {
            Recipe {
                label,
                vertex: "vs_full",
                fragment: Some(fragment),
                buffers: &[],
                strip: false,
                ..lines.clone()
            }
            .build(device)
        };
        Self {
            grid: full("grid", "fs_grid"),
            outline: full("outline", "fs_outline"),
            lines: lines.build(device),
        }
    }
}
