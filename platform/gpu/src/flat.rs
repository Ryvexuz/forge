//! Boxes with round corners, letters and pictures over a finished picture, for menus and displays.

use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};

use crate::{GpuContext, GpuError};

/// What fills a [`FlatQuad`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlatSource {
    /// Its colours.
    #[default]
    Plain,
    /// Its colours, where [`FlatFrame::letters`] has coverage.
    Letters,
    /// A picture from [`FlatRenderer::add_picture`], times its colours.
    Picture(u32),
}

/// A box with round corners. Colours are not premultiplied and as in colour codes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlatQuad {
    /// `x' = a x + c y + e`, `y' = b x + d y + f` brings `rect` to pixels of the target.
    pub place: [f32; 6],
    /// Left, top, width and height.
    pub rect: [f32; 4],
    pub source: FlatSource,
    /// The same, as shares of the picture or of the letters.
    pub part: [f32; 4],
    /// Of the corners, from the top left one clockwise.
    pub radius: [f32; 4],
    /// They run into each other along `along`, a direction of length one.
    pub colors: [[f32; 4]; 2],
    pub along: [f32; 2],
    /// A line inside the edge.
    pub border: f32,
    pub border_color: [f32; 4],
    /// Spreads the edge out to both sides.
    pub blur: f32,
    /// Place in [`FlatFrame::clips`].
    pub clip: Option<u32>,
}

/// Cuts off what is outside of a box with round corners.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlatClip {
    /// From pixels of the target to the space of `rect`.
    pub back: [f32; 6],
    pub rect: [f32; 4],
    pub radius: [f32; 4],
}

/// A square picture with one byte of coverage per pixel.
#[derive(Clone, Copy, Debug)]
pub struct Letters<'a> {
    pub side: u32,
    pub pixels: &'a [u8],
    /// Another number when `pixels` are others.
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FlatFrame<'a> {
    /// From back to front.
    pub quads: &'a [FlatQuad],
    pub clips: &'a [FlatClip],
    pub letters: Option<Letters<'a>>,
}

/// `Quad` in flat.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PackedQuad {
    turn: [f32; 4],
    rect: [f32; 4],
    part: [f32; 4],
    radius: [f32; 4],
    colors: [[f32; 4]; 2],
    border_color: [f32; 4],
    move_by: [f32; 2],
    along: [f32; 2],
    border: f32,
    blur: f32,
    source: u32,
    clip: u32,
}

/// `Clip` in flat.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PackedClip {
    turn: [f32; 4],
    rect: [f32; 4],
    radius: [f32; 4],
    move_by: [f32; 2],
    unused: [f32; 2],
}

/// A buffer that grows with what it has to hold.
struct Store {
    label: &'static str,
    buffer: wgpu::Buffer,
}

impl Store {
    fn new(device: &wgpu::Device, label: &'static str, bytes: u64) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { label, buffer }
    }

    /// Returns whether it is another buffer now.
    fn write(&mut self, ctx: &GpuContext, bytes: &[u8]) -> Result<bool, GpuError> {
        let size = bytes.len() as u64;
        let grow = size > self.buffer.size();
        if grow {
            let most = u64::from(ctx.limits.max_storage_buffer_binding_size as u32);
            if size > most {
                let label = self.label;
                return Err(GpuError::InvalidInput(format!("too many {label}")));
            }
            let room = size.next_power_of_two().min(most);
            *self = Self::new(&ctx.device, self.label, room);
        }
        if size > 0 {
            ctx.queue.write_buffer(&self.buffer, 0, bytes);
        }
        Ok(grow)
    }
}

/// Draws [`FlatFrame`]s.
pub struct FlatRenderer {
    ctx: Arc<GpuContext>,
    pipeline: wgpu::RenderPipeline,
    common: wgpu::BindGroupLayout,
    single: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    settings: wgpu::Buffer,
    encodes: bool,
    quads: Store,
    clips: Store,
    letters: (wgpu::Texture, Option<u64>),
    group: Option<wgpu::BindGroup>,
    pictures: HashMap<u32, wgpu::BindGroup>,
    next: u32,
    white: wgpu::BindGroup,
}

impl FlatRenderer {
    /// For targets of `format`.
    pub fn new(ctx: Arc<GpuContext>, format: wgpu::TextureFormat) -> Self {
        let device = &ctx.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("flat"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/flat.wgsl").into()),
        });
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let storage = buffer(wgpu::BufferBindingType::Storage { read_only: true });
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let color = wgpu::ShaderStages::FRAGMENT;
        let filter = wgpu::SamplerBindingType::Filtering;
        let common = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flat"),
            entries: &[
                entry(0, both, buffer(wgpu::BufferBindingType::Uniform)),
                entry(1, both, storage),
                entry(2, color, storage),
                entry(3, color, texture),
                entry(4, color, wgpu::BindingType::Sampler(filter)),
            ],
        });
        let single = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flat picture"),
            entries: &[entry(0, color, texture)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flat"),
            bind_group_layouts: &[Some(&common), Some(&single)],
            immediate_size: 0,
        });
        let pipeline = crate::render_pipeline(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("flat"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            },
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("flat"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let settings = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("flat"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let white = upload(&ctx, &[(1, 1, vec![255; 4])]);
        let white = one(&ctx, &single, &white);
        Self {
            quads: Store::new(device, "boxes", size_of::<PackedQuad>() as u64 * 64),
            clips: Store::new(device, "clips", size_of::<PackedClip>() as u64 * 8),
            letters: (sheet(device, 1), None),
            pipeline,
            common,
            single,
            sampler,
            settings,
            encodes: format.is_srgb(),
            group: None,
            pictures: HashMap::new(),
            next: 0,
            white,
            ctx,
        }
    }

    /// Uploads a picture: width, height and RGBA bytes, not premultiplied. Returns the number for
    /// [`FlatSource::Picture`].
    pub fn add_picture(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<u32, GpuError> {
        let most = self.ctx.limits.max_texture_dimension_2d;
        let fits = (1..=most).contains(&width) && (1..=most).contains(&height);
        if !fits || rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            let size = format!("a picture of {width} by {height} cannot be shown");
            return Err(GpuError::InvalidInput(size));
        }
        let picture = upload(&self.ctx, &smaller(width, height, rgba));
        let group = one(&self.ctx, &self.single, &picture);
        self.next += 1;
        self.pictures.insert(self.next, group);
        Ok(self.next)
    }

    pub fn remove_picture(&mut self, picture: u32) {
        self.pictures.remove(&picture);
    }

    /// Draws over what `target` shows. `size` is its size in pixels.
    pub fn render(
        &mut self,
        frame: &FlatFrame<'_>,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Result<(), GpuError> {
        if frame.quads.is_empty() {
            return Ok(());
        }
        let quads: Vec<PackedQuad> = frame.quads.iter().map(pack).collect();
        let clips: Vec<PackedClip> = (frame.clips.iter())
            .map(|clip| {
                let [a, b, c, d, e, f] = clip.back;
                PackedClip {
                    turn: [a, b, c, d],
                    rect: clip.rect,
                    radius: clip.radius,
                    move_by: [e, f],
                    unused: [0.0; 2],
                }
            })
            .collect();
        let mut stale = self.quads.write(&self.ctx, cast_slice(&quads))?;
        stale |= self.clips.write(&self.ctx, cast_slice(&clips))?;
        if let Some(letters) = &frame.letters {
            stale |= self.set_letters(letters)?;
        }
        let encodes = f32::from(u8::from(self.encodes));
        let settings = [size.0 as f32, size.1 as f32, encodes, 0.0];
        (self.ctx.queue).write_buffer(&self.settings, 0, bytes_of(&settings));
        if stale {
            self.group = None;
        }
        let ctx = &self.ctx;
        let group = self.group.get_or_insert_with(|| {
            let letters = self.letters.0.create_view(&Default::default());
            let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
            ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("flat"),
                layout: &self.common,
                entries: &[
                    entry(0, self.settings.as_entire_binding()),
                    entry(1, self.quads.buffer.as_entire_binding()),
                    entry(2, self.clips.buffer.as_entire_binding()),
                    entry(3, wgpu::BindingResource::TextureView(&letters)),
                    entry(4, wgpu::BindingResource::Sampler(&self.sampler)),
                ],
            })
        });
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("flat"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &*group, &[]);
            // Boxes after each other go together until another picture is needed.
            let mut from = 0;
            while from < frame.quads.len() {
                let mut picture = None;
                let mut to = from;
                for quad in &frame.quads[from..] {
                    if let FlatSource::Picture(wanted) = quad.source
                        && *picture.get_or_insert(wanted) != wanted
                    {
                        break;
                    }
                    to += 1;
                }
                // One that is gone leaves its colours.
                let bound = picture.and_then(|picture| self.pictures.get(&picture));
                pass.set_bind_group(1, bound.unwrap_or(&self.white), &[]);
                pass.draw(0..4, from as u32..to as u32);
                from = to;
            }
        }
        crate::submit(&ctx.queue, Some(encoder.finish()));
        Ok(())
    }

    /// Returns whether the texture is another one.
    fn set_letters(&mut self, letters: &Letters<'_>) -> Result<bool, GpuError> {
        let (texture, known) = &mut self.letters;
        if *known == Some(letters.revision) {
            return Ok(false);
        }
        let most = self.ctx.limits.max_texture_dimension_2d;
        let area = u64::from(letters.side) * u64::from(letters.side);
        if letters.side == 0 || letters.side > most || letters.pixels.len() as u64 != area {
            return Err(GpuError::InvalidInput("letters of a wrong size".into()));
        }
        let other = texture.width() != letters.side;
        if other {
            *texture = sheet(&self.ctx.device, letters.side);
        }
        self.ctx.queue.write_texture(
            texture.as_image_copy(),
            letters.pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(letters.side),
                rows_per_image: None,
            },
            texture.size(),
        );
        *known = Some(letters.revision);
        Ok(other)
    }
}

fn pack(quad: &FlatQuad) -> PackedQuad {
    let [a, b, c, d, e, f] = quad.place;
    PackedQuad {
        turn: [a, b, c, d],
        rect: quad.rect,
        part: quad.part,
        radius: quad.radius,
        colors: quad.colors,
        border_color: quad.border_color,
        move_by: [e, f],
        along: quad.along,
        border: quad.border,
        blur: quad.blur,
        source: match quad.source {
            FlatSource::Plain => 0,
            FlatSource::Letters => 1,
            FlatSource::Picture(_) => 2,
        },
        clip: quad.clip.map_or(0, |clip| clip + 1),
    }
}

fn sheet(device: &wgpu::Device, side: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("letters"),
        size: wgpu::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// The picture, premultiplied, and each time half as large down to one pixel, so that it stays
/// smooth when it is shown small.
fn smaller(width: u32, height: u32, rgba: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let first = rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| {
        let times = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
        [times(r), times(g), times(b), a]
    });
    let mut out = vec![(width, height, first.collect::<Vec<u8>>())];
    while let Some((width, height, from)) = out.last()
        && (*width > 1 || *height > 1)
    {
        let (width, height) = (*width as usize, *height as usize);
        let (half_width, half_height) = ((width / 2).max(1), (height / 2).max(1));
        let mut to = Vec::with_capacity(half_width * half_height * 4);
        for y in 0..half_height {
            // The last of an odd number of rows goes into the one before.
            let bottom = if y + 1 == half_height {
                height
            } else {
                y * 2 + 2
            };
            for x in 0..half_width {
                let right = if x + 1 == half_width {
                    width
                } else {
                    x * 2 + 2
                };
                let mut sums = [0u32; 4];
                let mut count = 0;
                for row in y * 2..bottom {
                    for pixel in from[(row * width + x * 2) * 4..(row * width + right) * 4]
                        .as_chunks::<4>()
                        .0
                    {
                        for (sum, &value) in sums.iter_mut().zip(pixel) {
                            *sum += u32::from(value);
                        }
                        count += 1;
                    }
                }
                to.extend(sums.map(|sum| ((sum + count / 2) / count) as u8));
            }
        }
        out.push((half_width as u32, half_height as u32, to));
    }
    out
}

fn upload(ctx: &GpuContext, levels: &[(u32, u32, Vec<u8>)]) -> wgpu::Texture {
    let (width, height, _) = &levels[0];
    let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("flat picture"),
        size: wgpu::Extent3d {
            width: *width,
            height: *height,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, (width, height, pixels)) in levels.iter().enumerate() {
        ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                mip_level: level as u32,
                ..texture.as_image_copy()
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: *width,
                height: *height,
                depth_or_array_layers: 1,
            },
        );
    }
    texture
}

fn one(
    ctx: &GpuContext,
    layout: &wgpu::BindGroupLayout,
    picture: &wgpu::Texture,
) -> wgpu::BindGroup {
    let view = picture.create_view(&Default::default());
    ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("flat picture"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shader_has_the_same_layout() {
        let module = wgpu::naga::front::wgsl::parse_str(include_str!("../shaders/flat.wgsl"));
        let module = module.expect("flat.wgsl");
        for (name, size) in [
            ("Quad", size_of::<PackedQuad>()),
            ("Clip", size_of::<PackedClip>()),
        ] {
            let span = module.types.iter().find_map(|(_, t)| match &t.inner {
                wgpu::naga::TypeInner::Struct { span, .. } if t.name.as_deref() == Some(name) => {
                    Some(*span as usize)
                }
                _ => None,
            });
            assert_eq!(span, Some(size), "{name}");
        }
    }

    #[test]
    fn small_copies_keep_the_mean_and_ignore_the_colour_of_nothing() {
        // White next to a clear pixel that is red underneath.
        let levels = smaller(
            3,
            1,
            &[255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255],
        );
        let sizes: Vec<_> = levels.iter().map(|l| (l.0, l.1)).collect();
        assert_eq!(sizes, [(3, 1), (1, 1)]);
        assert_eq!(levels[1].2, [170; 4]);
    }
}
