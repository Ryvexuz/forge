//! Models on the GPU: their buffers and materials, their poses, and what a frame draws of them.
use super::model::{
    COLORED, Model, Part, Picture, after, maps_of, mirrors, moved, stretch, turned_box,
};
use super::pipelines::{Faces, Layouts, ModelKey, ModelPipelines, Stage};
use super::renderer::{bind, extent, texture};
use super::texture::half;
use super::{Placed, Rows, Vec3};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, cast_slice};
use scene::gltf::{GlbAlphaMode, GlbMaterial, GlbSampler, GlbWrap};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Weak};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

type Vec4 = [f32; 4];

/// Names a model that [`super::SceneRenderer::add_model`] has taken. It stays valid until the
/// model is removed, whatever else comes and goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelId {
    slot: u32,
    turn: u32,
}

/// The same bits as in model.wgsl.
mod feature {
    pub const RELIEF: u32 = 1;
    pub const TANGENTS: u32 = 2;
    pub const BLENDED: u32 = 4;
    pub const UNLIT: u32 = 8;
    pub const COAT: u32 = 16;
    pub const SHEEN: u32 = 32;
    pub const GRAIN: u32 = 64;
    pub const FILM: u32 = 128;
    pub const THROUGH: u32 = 256;
}

/// As in material.wgsl: ten rows, then two for each of the maps.
type PackedFinish = [Vec4; 44];

/// As in pose.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    first: u32,
    count: u32,
    targets: u32,
    deltas: u32,
    weights: u32,
    skinned: u32,
    pad: [u32; 58],
}

/// A material and the textures it reads.
struct Look {
    features: u32,
    cut: bool,
    blended: bool,
    both_sides: bool,
    group: wgpu::BindGroup,
    /// For passes that only draw depth.
    holes: Option<wgpu::BindGroup>,
}

/// What it takes to bend a model.
struct Bending {
    skin: wgpu::Buffer,
    deltas: wgpu::Buffer,
    jobs: wgpu::Buffer,
    /// Vertices of each job.
    counts: Vec<u32>,
    vertices: u64,
}

/// Names what is in a texture: size, whether its colours are sRGB, and a hash of the pixels. How
/// it is filtered and repeated belongs to samplers, so that makes no difference.
type Content = (u32, u32, bool, u64);

fn content_of(picture: &Picture, colored: bool) -> Content {
    let mut hash = DefaultHasher::new();
    picture.rgba.hash(&mut hash);
    (picture.width, picture.height, colored, hash.finish())
}

/// A model on the graphics card.
pub(super) struct Shelved {
    positions: wgpu::Buffer,
    frames: wgpu::Buffer,
    looks: wgpu::Buffer,
    indices: wgpu::Buffer,
    parts: Vec<Part>,
    materials: Vec<Option<Look>>,
    /// Keeps the textures of the materials for other models to find.
    _pictures: Vec<Arc<wgpu::TextureView>>,
    rest: Vec<Rows>,
    /// How many weights a pose has.
    weights: usize,
    bending: Option<Bending>,
}

struct Slot {
    turn: u32,
    model: Option<Shelved>,
}

/// Vertices of a model in one pose.
struct Posed {
    model: ModelId,
    /// Three rows for each joint, then the weights of each part, in fours.
    pose: Vec<Vec4>,
    data: wgpu::Buffer,
    positions: wgpu::Buffer,
    frames: wgpu::Buffer,
    group: wgpu::BindGroup,
    /// Frames since it was last drawn.
    idle: u32,
    changed: bool,
    /// Never the same for two poses.
    version: u64,
}

/// What a model part has for each place it is drawn at.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Placement {
    transform: Rows,
    /// Tint and glow in half floats.
    finish: [u16; 4],
}

/// One part of one placed model, ready to draw.
#[derive(Clone, Copy)]
pub(super) struct Drawn {
    /// Which of the placed models it belongs to.
    pub of: u32,
    slot: u32,
    part: u32,
    posed: Option<u32>,
    /// Of the pose, if it has one.
    version: u64,
    placement: Placement,
    pub center: Vec3,
    pub radius: f32,
    /// Half the size of a box around the center.
    pub half: Vec3,
    pub still: bool,
    /// Blended over the rest.
    pub blended: bool,
    /// Lets light through, so it needs a picture of what is behind it.
    pub through: bool,
    key: ModelKey,
}

pub(super) struct ModelBatch {
    drawn: u32,
    pub instances: Range<u32>,
}

pub(super) struct Models {
    slots: Vec<Slot>,
    posed: Vec<Posed>,
    poses: u64,
    pipelines: ModelPipelines,
    bend: wgpu::ComputePipeline,
    bend_layout: wgpu::BindGroupLayout,
    samplers: BTreeMap<[u8; 6], wgpu::Sampler>,
    white: wgpu::TextureView,
    /// Textures that models share, for as long as one of them is there.
    pictures: BTreeMap<Content, Weak<wgpu::TextureView>>,
    anisotropy: u16,
}

impl Drawn {
    /// Names what its shadow looks like. `placed` is the list it came from.
    pub(super) fn sign(&self, placed: &[Placed], hash: &mut impl Hasher) {
        placed[self.of as usize].model.hash(hash);
        (self.part, self.version).hash(hash);
        hash.write(cast_slice(self.placement.transform.as_flattened()));
    }
}

impl Models {
    pub(super) fn new(
        ctx: &GpuContext,
        pipelines: ModelPipelines,
        pose_source: &str,
        anisotropy: u16,
    ) -> Self {
        let device = &ctx.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pose"),
            source: wgpu::ShaderSource::Wgsl(pose_source.into()),
        });
        let storage = |read_only| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let mut types = vec![wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: wgpu::BufferSize::new(size_of::<Job>() as u64),
        }];
        types.extend([true, true, true, true, true, false, false].map(storage));
        let bend_layout =
            super::pipelines::layout(device, "pose", wgpu::ShaderStages::COMPUTE, &types);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pose"),
            bind_group_layouts: &[Some(&bend_layout)],
            immediate_size: 0,
        });
        let bend = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("pose"),
            layout: Some(&layout),
            module: &module,
            entry_point: Some("cs_pose"),
            compilation_options: Default::default(),
            cache: None,
        });
        let white = device
            .create_texture_with_data(
                &ctx.queue,
                &texture("white", extent(1, 1, 1), wgpu::TextureFormat::Rgba8Unorm, 1),
                wgpu::util::TextureDataOrder::LayerMajor,
                &[255; 4],
            )
            .create_view(&Default::default());
        Self {
            slots: Vec::new(),
            posed: Vec::new(),
            poses: 0,
            pipelines,
            bend,
            bend_layout,
            samplers: BTreeMap::new(),
            white,
            pictures: BTreeMap::new(),
            anisotropy,
        }
    }

    pub(super) fn holds(&self, id: ModelId) -> bool {
        self.get(id).is_some()
    }

    fn get(&self, id: ModelId) -> Option<&Shelved> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.model.as_ref().filter(|_| slot.turn == id.turn)
    }

    /// Says what is wrong with a placement.
    pub(super) fn check(&self, placed: &Placed) -> Result<(), String> {
        let Some(model) = self.get(placed.model) else {
            return Err(format!("{:?} has been removed", placed.model));
        };
        if !placed.transform.iter().flatten().all(|v| v.is_finite()) {
            return Err("a model is placed at a transform that is not finite".into());
        }
        if !placed.joints.is_empty() && placed.joints.len() != model.rest.len() {
            return Err(format!(
                "{} joints for a model with {}",
                placed.joints.len(),
                model.rest.len()
            ));
        }
        let (given, targets) = (placed.weights.len(), model.weights);
        if given != 0 && given != targets {
            return Err(format!("{given} weights for {targets} morph targets"));
        }
        let pose = placed.joints.as_flattened().as_flattened().iter();
        if !pose.chain(placed.weights).all(|v| v.is_finite()) {
            return Err("a model is given a pose that is not finite".into());
        }
        Ok(())
    }

    pub(super) fn add(&mut self, shelved: Shelved) -> ModelId {
        let free = self.slots.iter().position(|s| s.model.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                model: None,
            });
            self.slots.len() - 1
        });
        self.slots[slot].model = Some(shelved);
        ModelId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        }
    }

    pub(super) fn replace(&mut self, id: ModelId, shelved: Shelved) {
        self.slots[id.slot as usize].model = Some(shelved);
        self.posed.retain(|p| p.model != id);
        self.forget_unused();
    }

    pub(super) fn remove(&mut self, id: ModelId) {
        if self.holds(id) {
            let slot = &mut self.slots[id.slot as usize];
            slot.model = None;
            slot.turn += 1;
            self.posed.retain(|p| p.model != id);
            self.forget_unused();
        }
    }

    fn forget_unused(&mut self) {
        self.pictures.retain(|_, view| view.strong_count() > 0);
    }

    /// How many textures the models have between them.
    pub(super) fn textures(&self) -> usize {
        self.pictures.len()
    }

    /// Uploads a model. Unless it is added after that, everything new about it goes again.
    pub(super) fn shelve(&mut self, ctx: &GpuContext, layouts: &Layouts, model: &Model) -> Shelved {
        let device = &ctx.device;
        let bends = |p: &Part| p.skinned || p.geometry.targets > 0;
        let bending = model.parts.iter().any(bends);
        use wgpu::BufferUsages as Usage;
        let buffer = |label, bytes: &[u8], usage| {
            // Buffers cannot be empty.
            let contents = if bytes.is_empty() {
                &[0; 64][..]
            } else {
                bytes
            };
            device.create_buffer_init(&BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let bent = if bending {
            Usage::STORAGE
        } else {
            Usage::empty()
        };

        let mut used = BTreeSet::new();
        for part in &model.parts {
            used.insert(part.material);
        }
        let mut uploaded = BTreeMap::new();
        let materials: Vec<_> = (0..model.materials.len())
            .map(|i| {
                used.contains(&i)
                    .then(|| self.look(ctx, layouts, model, i, &mut uploaded))
            })
            .collect();
        for part in &model.parts {
            if let Some(look) = &materials[part.material] {
                let key = key_of(look, part, false);
                self.pipelines.prepare(device, layouts, key);
            }
        }

        let bending = bending.then(|| {
            let mut row = model.rest.len() as u32 * 3;
            let mut jobs = Vec::new();
            for part in model.parts.iter().filter(|p| bends(p)) {
                let shape = &part.geometry;
                jobs.push(Job {
                    first: shape.first_vertex,
                    count: shape.vertices,
                    targets: shape.targets,
                    deltas: shape.deltas,
                    weights: row,
                    skinned: u32::from(part.skinned),
                    pad: [0; 58],
                });
                row += shape.targets.div_ceil(4);
            }
            let mut skin = model.skin.clone();
            skin.resize(model.positions.len(), [0; 8]);
            Bending {
                skin: buffer("skin", cast_slice(&skin), Usage::STORAGE),
                deltas: buffer("morph targets", cast_slice(&model.deltas), Usage::STORAGE),
                counts: jobs.iter().map(|j| j.count).collect(),
                jobs: buffer("pose jobs", cast_slice(&jobs), Usage::UNIFORM),
                vertices: model.positions.len() as u64,
            }
        });
        Shelved {
            positions: buffer(
                "model positions",
                cast_slice(&model.positions),
                Usage::VERTEX | bent,
            ),
            frames: buffer(
                "model frames",
                cast_slice(&model.frames),
                Usage::VERTEX | bent,
            ),
            looks: buffer("model looks", cast_slice(&model.looks), Usage::VERTEX),
            indices: buffer("model indices", cast_slice(&model.indices), Usage::INDEX),
            parts: model.parts.clone(),
            materials,
            _pictures: uploaded.into_values().collect(),
            rest: model.rest.clone(),
            weights: model.weights,
            bending,
        }
    }

    fn look(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        model: &Model,
        index: usize,
        uploaded: &mut BTreeMap<(usize, bool), Arc<wgpu::TextureView>>,
    ) -> Look {
        let material = &model.materials[index];
        let maps = maps_of(material);
        let mut views = Vec::new();
        let mut ways = Vec::new();
        for (map, colored) in maps.iter().zip(COLORED) {
            let image = map.and_then(|m| model.textures[m.index]);
            let picture = image.and_then(|i| Some((i, model.images[i].as_ref()?)));
            views.push(match picture {
                Some((i, picture)) => {
                    let mine = uploaded.entry((i, colored));
                    let shared =
                        mine.or_insert_with(|| self.picture(ctx, layouts, picture, colored));
                    wgpu::TextureView::clone(shared)
                }
                None => self.white.clone(),
            });
            let way = map.map(|m| model.samplers[m.index]).unwrap_or_default();
            ways.push(self.sampler(&ctx.device, way));
        }
        let (packed, features) = pack_finish(material);
        let uniform = ctx.device.create_buffer_init(&BufferInitDescriptor {
            label: Some("finish"),
            contents: cast_slice(&packed),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        use wgpu::BindingResource::{Sampler, TextureView};
        let mut all = vec![uniform.as_entire_binding()];
        all.extend(views.iter().map(TextureView));
        all.extend(ways.iter().map(Sampler));
        let cut = material.alpha_mode == GlbAlphaMode::Mask;
        Look {
            features,
            cut,
            blended: material.alpha_mode == GlbAlphaMode::Blend,
            both_sides: material.double_sided,
            group: bind(&ctx.device, "finish", &layouts.finish, &all),
            holes: cut.then(|| {
                let holes = [all[0].clone(), all[1].clone(), all[1 + views.len()].clone()];
                bind(&ctx.device, "holes", &layouts.holes, &holes)
            }),
        }
    }

    /// The texture of another model with the same picture, or a new one.
    fn picture(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        picture: &Picture,
        colored: bool,
    ) -> Arc<wgpu::TextureView> {
        let content = content_of(picture, colored);
        if let Some(there) = self.pictures.get(&content).and_then(Weak::upgrade) {
            return there;
        }
        let format = if colored {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let size = (picture.width, picture.height);
        let pipelines = &self.pipelines;
        let made = Arc::new(pipelines.upload(ctx, layouts, size, format, &picture.rgba));
        self.pictures.insert(content, Arc::downgrade(&made));
        made
    }

    fn sampler(&mut self, device: &wgpu::Device, way: GlbSampler) -> wgpu::Sampler {
        let flags = [
            way.nearest_mag,
            way.nearest_min,
            way.nearest_mip,
            way.no_mips,
        ];
        let [a, b, c, d] = flags.map(u8::from);
        let key = [way.wrap[0] as u8, way.wrap[1] as u8, a, b, c, d];
        let anisotropy = self.anisotropy;
        let make = || {
            let wrap = way.wrap.map(|w| match w {
                GlbWrap::Repeat => wgpu::AddressMode::Repeat,
                GlbWrap::Mirror => wgpu::AddressMode::MirrorRepeat,
                GlbWrap::Clamp => wgpu::AddressMode::ClampToEdge,
            });
            let filter = |nearest| {
                if nearest {
                    wgpu::FilterMode::Nearest
                } else {
                    wgpu::FilterMode::Linear
                }
            };
            let smooth = !flags.contains(&true);
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("model"),
                address_mode_u: wrap[0],
                address_mode_v: wrap[1],
                mag_filter: filter(way.nearest_mag),
                min_filter: filter(way.nearest_min),
                mipmap_filter: if way.nearest_mip {
                    wgpu::MipmapFilterMode::Nearest
                } else {
                    wgpu::MipmapFilterMode::Linear
                },
                lod_max_clamp: if way.no_mips { 0.0 } else { 32.0 },
                anisotropy_clamp: if smooth { anisotropy } else { 1 },
                ..Default::default()
            })
        };
        self.samplers.entry(key).or_insert_with(make).clone()
    }

    /// Lists every part of every placed model, and gives those that bend a pose.
    pub(super) fn gather(&mut self, ctx: &GpuContext, placed: &[Placed]) -> Vec<Drawn> {
        // A pose may skip a few frames, such as when two views take turns. Old ones go before any is
        // handed out, because the parts below find theirs by its place in the list.
        self.posed.retain_mut(|posed| {
            posed.idle += 1;
            posed.idle < 8
        });
        let mut out = Vec::new();
        for (of, p) in (0..).zip(placed).filter(|(_, p)| p.visible) {
            let posed = self.pose(ctx, p);
            let version = posed.map_or(0, |i| self.posed[i as usize].version);
            let Some(model) = self.get(p.model) else {
                continue;
            };
            let joints = if p.joints.is_empty() {
                &model.rest
            } else {
                p.joints
            };
            for (i, part) in model.parts.iter().enumerate() {
                let Some(look) = &model.materials[part.material] else {
                    continue;
                };
                let transform = after(&p.transform, &part.transform);
                let weights = weights_of(part, p.weights);
                let spheres = part.spheres_at(joints, weights);
                let grow = stretch(&p.transform);
                let mut around = spheres
                    .iter()
                    .map(|(c, r)| (moved(&p.transform, *c), r * grow));
                let first = around.next().unwrap_or(([0.0; 3], 0.0));
                let (center, radius) = around.fold(first, join);
                let bends = part.skinned || weights.iter().any(|w| *w != 0.0);
                out.push(Drawn {
                    of,
                    slot: p.model.slot,
                    part: i as u32,
                    posed: posed.filter(|_| bends),
                    version: if bends { version } else { 0 },
                    placement: Placement {
                        transform,
                        finish: [p.tint[0], p.tint[1], p.tint[2], p.glow].map(|v| half(v.max(0.0))),
                    },
                    center,
                    radius,
                    half: if bends {
                        [radius; 3]
                    } else {
                        turned_box(&transform, part.geometry.half)
                    },
                    still: p.still && posed.is_none(),
                    blended: look.blended && look.features & feature::THROUGH == 0,
                    through: look.features & feature::THROUGH != 0,
                    key: key_of(look, part, mirrors(&transform)),
                });
            }
        }
        out
    }

    /// The buffers of a model's pose, or `None` when it keeps the shape it was loaded with.
    fn pose(&mut self, ctx: &GpuContext, placed: &Placed) -> Option<u32> {
        let model = self.get(placed.model)?;
        let bending = model.bending.as_ref()?;
        let bends = |p: &Part| p.skinned || weights_of(p, placed.weights).iter().any(|w| *w != 0.0);
        if !model.parts.iter().any(bends) {
            return None;
        }
        let joints = if placed.joints.is_empty() {
            &model.rest
        } else {
            placed.joints
        };
        let mut pose: Vec<Vec4> = joints.as_flattened().to_vec();
        for part in &model.parts {
            let mut weights = weights_of(part, placed.weights).to_vec();
            weights.resize(part.geometry.targets.next_multiple_of(4) as usize, 0.0);
            pose.extend(weights.as_chunks::<4>().0);
        }
        // Copies of a model in one pose share it.
        let same = |p: &Posed| p.model == placed.model && p.pose == pose;
        if let Some(i) = self.posed.iter().position(same) {
            self.posed[i].idle = 0;
            return Some(i as u32);
        }
        let free = |p: &Posed| p.model == placed.model && p.idle > 0;
        if let Some(i) = self.posed.iter().position(free) {
            let slot = &mut self.posed[i];
            ctx.queue.write_buffer(&slot.data, 0, cast_slice(&pose));
            (slot.pose, slot.idle, slot.changed) = (pose, 0, true);
            self.poses += 1;
            slot.version = self.poses;
            return Some(i as u32);
        }

        use wgpu::BufferUsages as Usage;
        let buffer = |label, size: u64, usage| {
            ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let data = buffer(
            "pose",
            pose.len().max(1) as u64 * 16,
            Usage::STORAGE | Usage::COPY_DST,
        );
        ctx.queue.write_buffer(&data, 0, cast_slice(&pose));
        let shaped = Usage::STORAGE | Usage::VERTEX;
        let positions = buffer("posed positions", bending.vertices * 12, shaped);
        let frames = buffer("posed frames", bending.vertices * 8, shaped);
        let group = bind(
            &ctx.device,
            "pose",
            &self.bend_layout,
            &[
                wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &bending.jobs,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<Job>() as u64),
                }),
                model.positions.as_entire_binding(),
                model.frames.as_entire_binding(),
                bending.skin.as_entire_binding(),
                bending.deltas.as_entire_binding(),
                data.as_entire_binding(),
                positions.as_entire_binding(),
                frames.as_entire_binding(),
            ],
        );
        self.poses += 1;
        self.posed.push(Posed {
            version: self.poses,
            model: placed.model,
            pose,
            data,
            positions,
            frames,
            group,
            idle: 0,
            changed: true,
        });
        Some(self.posed.len() as u32 - 1)
    }

    /// Bends the vertices of every pose that is new or has changed.
    pub(super) fn bend(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if !self.posed.iter().any(|p| p.changed) {
            return;
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("pose"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.bend);
        for posed in &mut self.posed {
            let slot = &self.slots[posed.model.slot as usize];
            let bending = slot.model.as_ref().and_then(|m| m.bending.as_ref());
            let (true, Some(bending)) = (posed.changed, bending) else {
                continue;
            };
            for (i, count) in bending.counts.iter().enumerate() {
                let at = i as u32 * size_of::<Job>() as u32;
                pass.set_bind_group(0, &posed.group, &[at]);
                pass.dispatch_workgroups(count.div_ceil(64), 1, 1);
            }
            posed.changed = false;
        }
    }

    /// Groups equal parts into instanced draws of `stage`, appending where they are to `stream`.
    /// With `ordered` only neighbours are merged.
    pub(super) fn batch(
        &mut self,
        (device, layouts): (&wgpu::Device, &Layouts),
        stage: Stage,
        all: &[Drawn],
        chosen: impl Iterator<Item = u32>,
        ordered: bool,
        stream: &mut Vec<Placement>,
    ) -> Vec<ModelBatch> {
        let same = |d: &Drawn| (d.key, d.slot, d.part, d.posed);
        let mut chosen: Vec<u32> = chosen.collect();
        if !ordered {
            chosen.sort_by_key(|&i| same(&all[i as usize]));
        }
        let mut out: Vec<ModelBatch> = Vec::new();
        for i in chosen {
            let drawn = &all[i as usize];
            let at = stream.len() as u32;
            stream.push(drawn.placement);
            match out.last_mut() {
                Some(last) if same(&all[last.drawn as usize]) == same(drawn) => {
                    last.instances.end = at + 1;
                }
                _ => {
                    self.pipelines.need(device, layouts, stage, drawn.key);
                    out.push(ModelBatch {
                        drawn: i,
                        instances: at..at + 1,
                    });
                }
            }
        }
        out
    }

    /// Sets everything but the bind groups that all models share.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass,
        stage: Stage,
        all: &[Drawn],
        batches: &[ModelBatch],
        placements: &wgpu::Buffer,
    ) {
        pass.set_vertex_buffer(3, placements.slice(..));
        let mut last = None;
        for b in batches {
            let d = &all[b.drawn as usize];
            let Some(model) = &self.slots[d.slot as usize].model else {
                continue;
            };
            let part = &model.parts[d.part as usize];
            let Some(look) = &model.materials[part.material] else {
                continue;
            };
            let Some(pipeline) = self.pipelines.get(stage, d.key) else {
                continue;
            };
            if last != Some((d.key, d.slot, part.material, d.posed)) {
                pass.set_pipeline(pipeline);
                let (positions, frames) = match d.posed {
                    Some(i) => {
                        let posed = &self.posed[i as usize];
                        (&posed.positions, &posed.frames)
                    }
                    None => (&model.positions, &model.frames),
                };
                pass.set_vertex_buffer(0, positions.slice(..));
                pass.set_vertex_buffer(1, frames.slice(..));
                pass.set_vertex_buffer(2, model.looks.slice(..));
                pass.set_index_buffer(model.indices.slice(..), wgpu::IndexFormat::Uint32);
                match (stage, &look.holes) {
                    (Stage::Scene | Stage::Wire, _) => pass.set_bind_group(2, &look.group, &[]),
                    (_, Some(holes)) => pass.set_bind_group(1, holes, &[]),
                    (_, None) => {}
                }
                last = Some((d.key, d.slot, part.material, d.posed));
            }
            let shape = &part.geometry;
            let indices = shape.first_index..shape.first_index + shape.indices;
            pass.draw_indexed(indices, shape.first_vertex as i32, b.instances.clone());
        }
    }

    pub(super) fn triangles(&self, all: &[Drawn], batch: &ModelBatch) -> u64 {
        let d = &all[batch.drawn as usize];
        let model = self.slots[d.slot as usize].model.as_ref();
        let count = model.map_or(0, |m| m.parts[d.part as usize].geometry.indices / 3);
        u64::from(count) * batch.instances.len() as u64
    }

    pub(super) const fn pipelines(&self) -> &ModelPipelines {
        &self.pipelines
    }
}

fn weights_of<'a>(part: &'a Part, given: &'a [f32]) -> &'a [f32] {
    if given.is_empty() {
        &part.weights
    } else {
        &given[part.first_weight..][..part.geometry.targets as usize]
    }
}

fn key_of(look: &Look, part: &Part, mirrored: bool) -> ModelKey {
    let guided = look.features & (feature::RELIEF | feature::GRAIN | feature::COAT) != 0;
    let tangents = if part.geometry.tangents && guided {
        feature::TANGENTS
    } else {
        0
    };
    ModelKey {
        features: look.features | tangents,
        cut: look.cut,
        faces: Faces {
            both: look.both_sides,
            mirrored,
        },
    }
}

/// The smallest sphere around two.
fn join((a, ra): (Vec3, f32), (b, rb): (Vec3, f32)) -> (Vec3, f32) {
    let gap = super::sub(b, a);
    let far = super::dot(gap, gap).sqrt();
    if far + rb <= ra {
        return (a, ra);
    }
    if far + ra <= rb {
        return (b, rb);
    }
    let radius = 0.5 * (far + ra + rb);
    let share = (radius - ra) / far;
    (std::array::from_fn(|k| a[k] + gap[k] * share), radius)
}

fn pack_finish(m: &GlbMaterial) -> (PackedFinish, u32) {
    let with = |[x, y, z]: Vec3, w: f32| [x, y, z, w];
    let mut features = 0;
    let mut need = |feature: u32, used: bool| {
        if used {
            features |= feature;
        }
    };
    need(feature::RELIEF, m.normal_texture.is_some());
    need(feature::BLENDED, m.alpha_mode == GlbAlphaMode::Blend);
    need(feature::UNLIT, m.unlit);
    let coat = m.clearcoat.unwrap_or_default();
    need(feature::COAT, coat.factor > 0.0);
    let sheen = m.sheen.unwrap_or_default();
    need(feature::SHEEN, sheen.color != [0.0; 3]);
    let grain = m.anisotropy.unwrap_or_default();
    need(feature::GRAIN, grain.strength != 0.0);
    let film = m.iridescence.filter(|f| f.factor > 0.0);
    need(feature::FILM, film.is_some());
    let film = film.map_or([0.0; 4], |f| {
        [f.factor, f.ior, f.thickness[0], f.thickness[1]]
    });
    let through = m.transmission.unwrap_or_default();
    need(feature::THROUGH, through.factor > 0.0);

    // An index of zero stands for a mirror, whatever the angle.
    let head_on = if m.ior == 0.0 {
        1.0
    } else {
        ((m.ior - 1.0) / (m.ior + 1.0)).powi(2)
    };
    let (factor, tint) = m.specular.map_or((1.0, [1.0; 3]), |s| (s.factor, s.color));
    let absorbed = m.volume.map_or([0.0; 3], |v| {
        let color = v.attenuation_color;
        color.map(|c| -c.clamp(1e-5, 1.0).ln() / v.attenuation_distance.max(1e-6))
    });
    let (sin, cos) = grain.rotation.sin_cos();
    let relief = if coat.normal_texture.is_some() {
        coat.normal_scale
    } else {
        0.0
    };
    let mut out: PackedFinish = [[0.0; 4]; 44];
    out[..10].copy_from_slice(&[
        m.base_color_factor,
        with(
            m.emissive_factor.map(|c| c * m.emissive_strength),
            // Nothing else has holes.
            if m.alpha_mode == GlbAlphaMode::Mask {
                m.alpha_cutoff
            } else {
                0.0
            },
        ),
        [
            m.metallic_factor,
            m.roughness_factor,
            m.normal_scale,
            if m.occlusion_texture.is_some() {
                m.occlusion_strength
            } else {
                0.0
            },
        ],
        with(tint.map(|c| c * head_on), factor),
        with(absorbed, through.factor),
        [
            m.volume.map_or(0.0, |v| v.thickness),
            m.ior.max(1.0),
            0.0,
            0.0,
        ],
        [coat.factor, coat.roughness, relief, 0.0],
        with(sheen.color, sheen.roughness),
        [
            grain.strength,
            cos,
            sin,
            f32::from(u8::from(grain.texture.is_some())),
        ],
        film,
    ]);
    for (i, map) in maps_of(m).iter().enumerate() {
        let t = map.map(|m| m.transform).unwrap_or_default();
        let (s, c) = t.rotation.sin_cos();
        let second = f32::from(u8::from(map.is_some_and(|m| m.tex_coord == 1)));
        out[10 + i * 2] = [c * t.scale[0], s * t.scale[1], t.offset[0], second];
        out[11 + i * 2] = [-s * t.scale[0], c * t.scale[1], t.offset[1], 0.0];
    }
    (out, features)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_spheres_hold_both() {
        let a = ([0.0, 0.0, 0.0], 1.0);
        assert_eq!(join(a, ([4.0, 0.0, 0.0], 1.0)), ([2.0, 0.0, 0.0], 3.0));
        assert_eq!(join(a, ([0.5, 0.0, 0.0], 0.2)), a);
        let large = ([1.0, 0.0, 0.0], 5.0);
        assert_eq!(join(a, large), large);
    }

    #[test]
    fn plain_materials_need_no_extra_features() {
        let (packed, features) = pack_finish(&GlbMaterial::default());
        assert_eq!(features, 0);
        // Four per cent, as every reference renderer has it.
        assert!((packed[3][0] - 0.04).abs() < 1e-6);
        let glass = GlbMaterial {
            transmission: Some(scene::gltf::GlbTransmission {
                factor: 1.0,
                texture: None,
            }),
            ..GlbMaterial::default()
        };
        assert_eq!(pack_finish(&glass).1, feature::THROUGH);
    }
}
