//! Brings models to the graphics card without holding up the picture.
//!
//! A [`ModelLoader`] does nearly everything on whatever thread it is called on: it makes buffers,
//! textures and pipelines, copies the bytes to where the card can read them and records what the
//! card has to do. What is left for the renderer is to submit that, in pieces small enough for the
//! time between two images.
use super::model::{COLORED, Model, Part, maps_of};
use super::models::{Bending, Job, Look, Shelved, key_of, pack_finish};
use super::pipelines::{Layouts, ModelPipelines};
use super::renderer::{bind, extent, guarded, texture};
use crate::{GpuContext, GpuError};
use bytemuck::cast_slice;
use scene::gltf::{GlbAlphaMode, GlbSampler, GlbWrap};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

/// Bytes that the card copies at a time, unless one row of a picture is longer.
const PIECE: usize = 2 << 20;

type Samplers = Arc<Mutex<BTreeMap<[u8; 6], wgpu::Sampler>>>;

/// Makes models ready for one [`super::SceneRenderer`], on any thread. Get it from
/// [`super::SceneRenderer::loader`].
#[derive(Clone)]
pub struct ModelLoader {
    ctx: Arc<GpuContext>,
    layouts: Layouts,
    pipelines: ModelPipelines,
    samplers: Samplers,
    white: wgpu::TextureView,
    anisotropy: u16,
}

/// A model whose bytes are on their way to the graphics card. Give it to
/// [`super::SceneRenderer::take_model`] until that returns its id.
pub struct LoadedModel {
    shelved: Option<Shelved>,
    pieces: VecDeque<Piece>,
    ctx: Arc<GpuContext>,
}

/// Buffers cannot be empty.
fn not_empty(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() { &[0; 64] } else { bytes }
}

/// Work for the card.
struct Piece {
    commands: wgpu::CommandBuffer,
    bytes: u64,
}

impl std::fmt::Debug for ModelLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelLoader").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LoadedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedModel")
            .field("bytes_left", &self.bytes_left())
            .finish_non_exhaustive()
    }
}

impl LoadedModel {
    /// What the graphics card still has to copy.
    #[must_use]
    pub fn bytes_left(&self) -> u64 {
        self.pieces.iter().map(|piece| piece.bytes).sum()
    }

    pub(super) fn is_for(&self, ctx: &Arc<GpuContext>) -> bool {
        Arc::ptr_eq(&self.ctx, ctx)
    }

    /// Hands pieces to the card until `budget` is used up. The last one may go over it.
    pub(super) fn send(&mut self, budget: &mut u64) {
        let mut next = Vec::new();
        while *budget > 0
            && let Some(piece) = self.pieces.pop_front()
        {
            *budget = budget.saturating_sub(piece.bytes);
            next.push(piece.commands);
        }
        if !next.is_empty() {
            crate::submit(&self.ctx.queue, next);
        }
    }

    /// The model, once, when nothing of it is missing.
    pub(super) fn finished(&mut self) -> Option<Shelved> {
        self.shelved.take_if(|_| self.pieces.is_empty())
    }
}

/// Something that one piece may hold.
enum Cargo<'a> {
    Bytes(wgpu::Buffer, u64, &'a [u8]),
    /// Whole rows of the largest level of a picture, from this one on.
    Rows(&'a wgpu::Texture, u32, &'a [u8]),
    /// Makes the smaller levels.
    Halve(&'a wgpu::Texture),
}

impl Cargo<'_> {
    /// The bytes the card has to go through.
    fn cost(&self) -> usize {
        match self {
            Self::Bytes(_, _, bytes) | Self::Rows(_, _, bytes) => bytes.len(),
            Self::Halve(texture) => (texture.width() as usize * texture.height() as usize * 4) / 3,
        }
    }

    /// Bytes between two rows on the way. The card wants them in multiples of 256.
    fn pitch(texture: &wgpu::Texture) -> usize {
        (texture.width() as usize * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize)
    }

    /// The room it takes on the way.
    fn room(&self) -> usize {
        match self {
            Self::Bytes(_, _, bytes) => bytes.len(),
            Self::Rows(texture, _, bytes) => {
                bytes.len() / (texture.width() as usize * 4) * Self::pitch(texture)
            }
            Self::Halve(_) => 0,
        }
    }
}

/// A buffer for the card, and what goes into it.
struct Filled<'a> {
    buffer: wgpu::Buffer,
    bytes: &'a [u8],
}

impl ModelLoader {
    pub(super) fn new(
        ctx: &Arc<GpuContext>,
        layouts: &Layouts,
        pipelines: ModelPipelines,
        anisotropy: u16,
    ) -> Self {
        let white = ctx
            .device
            .create_texture_with_data(
                &ctx.queue,
                &texture("white", extent(1, 1, 1), wgpu::TextureFormat::Rgba8Unorm, 1),
                wgpu::util::TextureDataOrder::LayerMajor,
                &[255; 4],
            )
            .create_view(&Default::default());
        Self {
            ctx: ctx.clone(),
            layouts: layouts.clone(),
            pipelines,
            samplers: Samplers::default(),
            white,
            anisotropy,
        }
    }

    pub(super) const fn pipelines(&self) -> &ModelPipelines {
        &self.pipelines
    }

    /// Prepares a model. This takes as long as copying all of it and, for the first model with
    /// some kind of material, as compiling its shaders. Meant for a thread of its own.
    pub fn load(&self, model: &Model) -> Result<LoadedModel, GpuError> {
        if let Some(reason) = self.ctx.lost() {
            return Err(GpuError::DeviceLost(reason));
        }
        self.check(model)?;
        guarded(&self.ctx, || self.shelve(model))
    }

    fn check(&self, model: &Model) -> Result<(), GpuError> {
        let limits = &self.ctx.limits;
        let largest = model.largest_picture();
        if largest > limits.max_texture_dimension_2d {
            return Err(GpuError::InvalidInput(format!(
                "a picture {largest} pixels wide or high is too large for this graphics card"
            )));
        }
        let bytes = model.largest_buffer();
        if bytes
            > limits
                .max_buffer_size
                .min(limits.max_storage_buffer_binding_size)
        {
            return Err(GpuError::InvalidInput(format!(
                "a model with {bytes} bytes of one kind is too large for this graphics card"
            )));
        }
        Ok(())
    }

    fn shelve(&self, model: &Model) -> LoadedModel {
        let bends = |p: &Part| p.skinned || p.geometry.targets > 0;
        let bending = model.parts.iter().any(bends);
        use wgpu::BufferUsages as Usage;
        let buffer = |label, bytes, usage| {
            let bytes = not_empty(bytes);
            let buffer = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.len() as u64,
                usage: usage | Usage::COPY_DST,
                mapped_at_creation: false,
            });
            Filled { buffer, bytes }
        };
        let bent = if bending {
            Usage::STORAGE
        } else {
            Usage::empty()
        };

        let used: BTreeSet<usize> = model.parts.iter().map(|part| part.material).collect();
        let mut pictures = BTreeMap::new();
        let materials: Vec<_> = (0..model.materials.len())
            .map(|i| {
                used.contains(&i)
                    .then(|| self.look(model, i, &mut pictures))
            })
            .collect();
        for part in &model.parts {
            if let Some(look) = &materials[part.material] {
                // Where it will stand may turn it inside out.
                for mirrored in [false, true] {
                    let key = key_of(look, part, mirrored);
                    self.pipelines.prepare(&self.ctx.device, &self.layouts, key);
                }
            }
        }

        let (mut skin, mut jobs) = (Vec::new(), Vec::new());
        if bending {
            let mut row = model.rest.len() as u32 * 3;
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
            skin.clone_from(&model.skin);
            skin.resize(model.positions.len(), [0; 8]);
        }
        let positions = buffer(
            "model positions",
            cast_slice(&model.positions),
            Usage::VERTEX | bent,
        );
        let frames = buffer(
            "model frames",
            cast_slice(&model.frames),
            Usage::VERTEX | bent,
        );
        let looks = buffer("model looks", cast_slice(&model.looks), Usage::VERTEX);
        let indices = buffer("model indices", cast_slice(&model.indices), Usage::INDEX);
        let bending = bending.then(|| {
            [
                buffer("skin", cast_slice(&skin), Usage::STORAGE),
                buffer("morph targets", cast_slice(&model.deltas), Usage::STORAGE),
                buffer("pose jobs", cast_slice(&jobs), Usage::UNIFORM),
            ]
        });

        let mut cargo = Vec::new();
        let shape = [&positions, &frames, &looks, &indices].into_iter();
        for filled in shape.chain(bending.iter().flatten()) {
            for (i, bytes) in filled.bytes.chunks(PIECE).enumerate() {
                let at = (i * PIECE) as u64;
                cargo.push(Cargo::Bytes(filled.buffer.clone(), at, bytes));
            }
        }
        let shown = |i: usize| model.images[i].as_ref();
        for ((i, _), (made, _)) in &pictures {
            let Some(picture) = shown(*i) else { continue };
            let row = made.width() as usize * 4;
            let rows = (PIECE / Cargo::pitch(made)).max(1);
            for (i, bytes) in picture.rgba.chunks(rows * row).enumerate() {
                cargo.push(Cargo::Rows(made, (i * rows) as u32, bytes));
            }
            cargo.push(Cargo::Halve(made));
        }
        let pieces = self.pack(&cargo);
        LoadedModel {
            shelved: Some(Shelved {
                positions: positions.buffer,
                frames: frames.buffer,
                looks: looks.buffer,
                indices: indices.buffer,
                parts: model.parts.clone(),
                materials,
                rest: model.rest.clone(),
                weights: model.weights,
                bending: bending.map(|[skin, deltas, places]| Bending {
                    skin: skin.buffer,
                    deltas: deltas.buffer,
                    jobs: places.buffer,
                    counts: jobs.iter().map(|j| j.count).collect(),
                    vertices: model.positions.len() as u64,
                }),
            }),
            pieces,
            ctx: self.ctx.clone(),
        }
    }

    /// Copies everything to where the card can read it, and records how it gets from there to its
    /// place.
    fn pack(&self, cargo: &[Cargo]) -> VecDeque<Piece> {
        let device = &self.ctx.device;
        let mut out = VecDeque::new();
        let mut rest = cargo;
        while !rest.is_empty() {
            let mut bytes = 0;
            let fits = rest.iter().take_while(|cargo| {
                bytes += cargo.cost();
                bytes <= PIECE
            });
            let (now, later) = rest.split_at(fits.count().max(1));
            rest = later;

            let room: usize = now.iter().map(Cargo::room).sum();
            let way = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("model on its way"),
                size: room.max(4) as u64,
                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            let mut view = (way.slice(..).get_mapped_range_mut()).expect("the buffer is mapped");
            let mut at = 0;
            for cargo in now {
                match cargo {
                    Cargo::Bytes(to, start, bytes) => {
                        view.slice(at..at + bytes.len()).copy_from_slice(bytes);
                        let size = bytes.len() as u64;
                        encoder.copy_buffer_to_buffer(&way, at as u64, to, *start, size);
                    }
                    Cargo::Rows(to, first, bytes) => {
                        let (row, pitch) = (to.width() as usize * 4, Cargo::pitch(to));
                        for (i, texels) in bytes.chunks_exact(row).enumerate() {
                            let start = at + i * pitch;
                            view.slice(start..start + row).copy_from_slice(texels);
                        }
                        encoder.copy_buffer_to_texture(
                            wgpu::TexelCopyBufferInfo {
                                buffer: &way,
                                layout: wgpu::TexelCopyBufferLayout {
                                    offset: at as u64,
                                    bytes_per_row: Some(pitch as u32),
                                    rows_per_image: None,
                                },
                            },
                            wgpu::TexelCopyTextureInfo {
                                origin: wgpu::Origin3d {
                                    x: 0,
                                    y: *first,
                                    z: 0,
                                },
                                ..to.as_image_copy()
                            },
                            extent(to.width(), (bytes.len() / row) as u32, 1),
                        );
                    }
                    Cargo::Halve(texture) => {
                        (self.pipelines).halve(&self.ctx, &self.layouts, &mut encoder, texture);
                    }
                }
                at += cargo.room();
            }
            drop(view);
            way.unmap();
            out.push_back(Piece {
                commands: encoder.finish(),
                bytes: now.iter().map(Cargo::cost).sum::<usize>() as u64,
            });
        }
        out
    }

    fn look(
        &self,
        model: &Model,
        index: usize,
        pictures: &mut BTreeMap<(usize, bool), (wgpu::Texture, wgpu::TextureView)>,
    ) -> Look {
        let device = &self.ctx.device;
        let material = &model.materials[index];
        let maps = maps_of(material);
        let mut views = Vec::new();
        let mut ways = Vec::new();
        for (map, colored) in maps.iter().zip(COLORED) {
            let image = map.and_then(|m| model.textures[m.index]);
            let picture = image.and_then(|i| Some((i, model.images[i].as_ref()?)));
            views.push(match picture {
                Some((i, picture)) => {
                    let (_, view) = pictures.entry((i, colored)).or_insert_with(|| {
                        let format = if colored {
                            wgpu::TextureFormat::Rgba8UnormSrgb
                        } else {
                            wgpu::TextureFormat::Rgba8Unorm
                        };
                        let size = (picture.width, picture.height);
                        let made = ModelPipelines::picture(device, size, format);
                        let view = made.create_view(&Default::default());
                        (made, view)
                    });
                    view.clone()
                }
                None => self.white.clone(),
            });
            let way = map.map(|m| model.samplers[m.index]).unwrap_or_default();
            ways.push(self.sampler(way));
        }
        let (packed, features) = pack_finish(material);
        let uniform = device.create_buffer_init(&BufferInitDescriptor {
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
            group: bind(device, "finish", &self.layouts.finish, &all),
            holes: cut.then(|| {
                let holes = [all[0].clone(), all[1].clone(), all[1 + views.len()].clone()];
                bind(device, "holes", &self.layouts.holes, &holes)
            }),
        }
    }

    fn sampler(&self, way: GlbSampler) -> wgpu::Sampler {
        let flags = [
            way.nearest_mag,
            way.nearest_min,
            way.nearest_mip,
            way.no_mips,
        ];
        let [a, b, c, d] = flags.map(u8::from);
        let key = [way.wrap[0] as u8, way.wrap[1] as u8, a, b, c, d];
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
            self.ctx.device.create_sampler(&wgpu::SamplerDescriptor {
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
                anisotropy_clamp: if smooth { self.anisotropy } else { 1 },
                ..Default::default()
            })
        };
        let mut known = (self.samplers.lock()).unwrap_or_else(PoisonError::into_inner);
        known.entry(key).or_insert_with(make).clone()
    }
}
