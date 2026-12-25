//! Bind group layouts and pipelines. All of them are built once, with the renderer.
use super::grass::PackedBlade;
use super::renderer::{PackedInstance, PackedSprite, PackedVertex};

pub(super) const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The same at half the size, without alpha. Steps are 1/64 of the value, 1/32 for blue.
pub(super) const COMPACT: wgpu::TextureFormat = wgpu::TextureFormat::Rg11b10Ufloat;
pub(super) const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Millimetres over the depth of a scene, which is finer than the texels of the maps.
pub(super) const SHADOW: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;
/// Distance along the view at half size.
pub(super) const DISTANCE: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
/// Open share and view distance of screen-space occlusion.
pub(super) const OCCLUSION: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
pub(super) const SAMPLES: u32 = 4;

pub(super) struct Layouts {
    pub caster: wgpu::BindGroupLayout,
    pub frame: wgpu::BindGroupLayout,
    /// Just the globals. The depth pass cannot read the occlusion that is made from it.
    pub globals: wgpu::BindGroupLayout,
    pub world: wgpu::BindGroupLayout,
    pub distance: wgpu::BindGroupLayout,
    pub occlusion: wgpu::BindGroupLayout,
    pub blur: wgpu::BindGroupLayout,
    pub resolve: wgpu::BindGroupLayout,
    pub bloom: wgpu::BindGroupLayout,
    pub present: wgpu::BindGroupLayout,
}

impl Layouts {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        use wgpu::TextureViewDimension::{D2, D2Array, D3};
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
            let entries: Vec<_> = (0..)
                .zip(types)
                .map(|(binding, &ty)| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty,
                    count: None,
                })
                .collect();
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &entries,
            })
        };
        Self {
            caster: layout("light", &[uniform]),
            frame: layout(
                "frame",
                &[
                    uniform,
                    filtering,
                    filtering,
                    comparison,
                    depth(D2Array, false),
                    image(D2),
                    image(D2),
                    image(D2),
                ],
            ),
            globals: layout("globals", &[uniform]),
            world: layout(
                "world",
                &[storage, image(D2Array), image(D2Array), image(D3)],
            ),
            distance: layout("distance", &[uniform, depth(D2, true)]),
            occlusion: layout("occlusion", &[uniform, texture(float(false), D2, false)]),
            blur: layout("blur", &[image(D2)]),
            resolve: layout("resolve", &[texture(float(false), D2, true), uniform]),
            bloom: layout("bloom", &[image(D2), filtering]),
            present: layout(
                "present",
                &[uniform, image(D2), image(D2), image(D2), filtering],
            ),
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
}

impl Recipe<'_> {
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
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(self.label),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: self.module,
                entry_point: Some(self.vertex),
                compilation_options: Default::default(),
                buffers: &buffers,
            },
            primitive: wgpu::PrimitiveState {
                topology: if self.strip {
                    wgpu::PrimitiveTopology::TriangleStrip
                } else {
                    wgpu::PrimitiveTopology::TriangleList
                },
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
                compilation_options: Default::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

pub(super) struct Pipelines {
    pub shadow: wgpu::RenderPipeline,
    pub depth: wgpu::RenderPipeline,
    pub distance: wgpu::RenderPipeline,
    pub occlusion: wgpu::RenderPipeline,
    pub blur: wgpu::RenderPipeline,
    pub mesh: wgpu::RenderPipeline,
    pub glass: wgpu::RenderPipeline,
    pub blade: wgpu::RenderPipeline,
    pub sprite: wgpu::RenderPipeline,
    pub sky: wgpu::RenderPipeline,
    pub resolve: wgpu::RenderPipeline,
    pub bright: wgpu::RenderPipeline,
    pub shrink: wgpu::RenderPipeline,
    pub grow: wgpu::RenderPipeline,
    pub present: wgpu::RenderPipeline,
}

macro_rules! wgsl {
    ($($file:literal),+) => { concat!($(include_str!(concat!("../../shaders/scene/", $file)), "\n"),+) };
}

/// Every shader module, by name.
pub(super) const SHADERS: [(&str, &str); 8] = [
    ("scene", wgsl!("globals.wgsl", "stored.wgsl", "scene.wgsl")),
    ("shadow", wgsl!("shadow.wgsl")),
    (
        "distance",
        wgsl!("globals.wgsl", "fullscreen.wgsl", "distance.wgsl"),
    ),
    (
        "occlusion",
        wgsl!("globals.wgsl", "fullscreen.wgsl", "occlusion.wgsl"),
    ),
    ("blur", wgsl!("fullscreen.wgsl", "blur.wgsl")),
    (
        "resolve",
        wgsl!(
            "globals.wgsl",
            "stored.wgsl",
            "fullscreen.wgsl",
            "resolve.wgsl"
        ),
    ),
    ("bloom", wgsl!("fullscreen.wgsl", "bloom.wgsl")),
    (
        "present",
        wgsl!("globals.wgsl", "fullscreen.wgsl", "present.wgsl"),
    ),
];

impl Pipelines {
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        light: wgpu::TextureFormat,
        target: wgpu::TextureFormat,
    ) -> Self {
        let [
            scene,
            shadow,
            distance,
            occlusion,
            blur,
            resolve,
            bloom,
            present,
        ] = SHADERS.map(|(label, source)| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        });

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
        let blade = wgpu::vertex_attr_array![0 => Float32x3, 1 => Unorm8x4, 2 => Unorm8x4];
        let sprite = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4];
        let meshes = [
            buffer(stride::<PackedVertex>(), Vertex, &vertex),
            buffer(stride::<PackedInstance>(), Instance, &instance),
        ];
        let positions = [
            buffer(stride::<PackedVertex>(), Vertex, &vertex[..1]),
            buffer(stride::<PackedInstance>(), Instance, &instance[..3]),
        ];
        let blades = [buffer(stride::<PackedBlade>(), Instance, &blade)];
        let sprites = [buffer(stride::<PackedSprite>(), Instance, &sprite)];

        // Depth is reversed: one at the near plane, zero at infinity.
        let depth = |write, compare| {
            Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(write),
                depth_compare: Some(compare),
                stencil: Default::default(),
                bias: Default::default(),
            })
        };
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
            samples: SAMPLES,
        };
        let full = |label, layout, module, fragment, format, blend| {
            Recipe {
                label,
                layouts: &[layout],
                module,
                vertex: "vs_full",
                fragment: Some(fragment),
                buffers: &[],
                strip: false,
                format,
                blend,
                depth: None,
                samples: 1,
            }
            .build(device)
        };
        Self {
            shadow: Recipe {
                label: "shadow",
                layouts: &[&layouts.caster],
                module: &shadow,
                vertex: "vs_shadow",
                fragment: None,
                buffers: &positions,
                depth: Some(wgpu::DepthStencilState {
                    format: SHADOW,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: wgpu::DepthBiasState {
                        constant: 2,
                        slope_scale: 1.6,
                        clamp: 0.0,
                    },
                }),
                samples: 1,
                ..mesh.clone()
            }
            .build(device),
            depth: Recipe {
                label: "depth",
                layouts: &[&layouts.globals],
                vertex: "vs_depth",
                fragment: None,
                depth: depth(true, wgpu::CompareFunction::Greater),
                ..mesh.clone()
            }
            .build(device),
            glass: Recipe {
                label: "blended meshes",
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                ..mesh.clone()
            }
            .build(device),
            blade: Recipe {
                label: "grass",
                vertex: "vs_blade",
                fragment: Some("fs_blade"),
                buffers: &blades,
                strip: true,
                depth: depth(true, wgpu::CompareFunction::Greater),
                ..mesh.clone()
            }
            .build(device),
            sprite: Recipe {
                label: "sprites",
                vertex: "vs_sprite",
                fragment: Some("fs_sprite"),
                buffers: &sprites,
                strip: true,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                depth: depth(false, wgpu::CompareFunction::Greater),
                ..mesh.clone()
            }
            .build(device),
            sky: Recipe {
                label: "sky",
                vertex: "vs_sky",
                fragment: Some("fs_sky"),
                buffers: &[],
                ..mesh.clone()
            }
            .build(device),
            mesh: mesh.build(device),
            distance: full(
                "distance",
                &layouts.distance,
                &distance,
                "fs_distance",
                DISTANCE,
                None,
            ),
            occlusion: full(
                "occlusion",
                &layouts.occlusion,
                &occlusion,
                "fs_occlusion",
                OCCLUSION,
                None,
            ),
            blur: full(
                "occlusion blur",
                &layouts.blur,
                &blur,
                "fs_blur",
                OCCLUSION,
                None,
            ),
            resolve: full(
                "resolve",
                &layouts.resolve,
                &resolve,
                "fs_resolve",
                light,
                None,
            ),
            bright: full(
                "bloom bright",
                &layouts.bloom,
                &bloom,
                "fs_bright",
                light,
                None,
            ),
            shrink: full(
                "bloom shrink",
                &layouts.bloom,
                &bloom,
                "fs_shrink",
                light,
                None,
            ),
            grow: full(
                "bloom grow",
                &layouts.bloom,
                &bloom,
                "fs_grow",
                light,
                Some(ADDED),
            ),
            present: full(
                "present",
                &layouts.present,
                &present,
                "fs_present",
                target,
                None,
            ),
        }
    }
}
