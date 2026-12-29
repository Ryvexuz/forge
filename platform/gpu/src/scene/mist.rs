//! Light that hangs in the air, see mist.wgsl. This keeps the cells that the view is cut into, for this
//! frame and the one before.
use super::light::View;
use super::pipelines::{DISTANCE, HDR, Sampling, layout, source};
use super::renderer::{bind, extent, texture};
use super::timing::{Part, Stamps};
use super::{Mist, Vec3, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Slices into the distance, see `mist_metres` in light.wgsl.
const SLICES: u32 = 64;
/// Share of a new look in what is known after it. A cell gets one in every other frame, or as often in a second where
/// there are more than 30 of them, at another place in it each time.
const NEW: f32 = 0.2;
/// Metres and cosine of the turn from one picture to the next. After more than that all is found anew.
const JUMP_M: f32 = 2.0;
const JUMP_TURN: f32 = 0.7;

/// As `Cells` in mist.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Numbers {
    before: [f32; 16],
    much: [f32; 4],
    color: [f32; 4],
    shift: [f32; 4],
    turn: [u32; 4],
}

struct Works {
    deep: wgpu::ComputePipeline,
    scatter: wgpu::ComputePipeline,
    add: wgpu::ComputePipeline,
}

pub(super) struct Air {
    /// Of the pass that finds how far one sees, and of the others.
    layouts: [wgpu::BindGroupLayout; 2],
    works: Option<Works>,
    making: Option<JoinHandle<Works>>,
    /// For pictures without any.
    pub nothing: wgpu::TextureView,
}

/// What belongs to one view.
pub(super) struct Cells {
    size: [u32; 3],
    numbers: wgpu::Buffer,
    deep: wgpu::BindGroup,
    /// For even and for odd frames.
    scatter: [wgpu::BindGroup; 2],
    add: [wgpu::BindGroup; 2],
    pub sum: wgpu::TextureView,
    turn: u32,
    /// One cell of how many has a look in a frame, a power of two.
    every: u32,
    then: Option<([f32; 16], Vec3, Vec3)>,
}

fn space(device: &wgpu::Device, label: &'static str, size: [u32; 3]) -> wgpu::TextureView {
    let made = device.create_texture(&wgpu::TextureDescriptor {
        dimension: wgpu::TextureDimension::D3,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        ..texture(label, extent(size[0], size[1], size[2]), HDR, 1)
    });
    made.create_view(&Default::default())
}

/// The `i`th of points that fill the space between 0 and 1 evenly (Halton).
fn spread(mut i: u32, base: u32) -> f32 {
    let (mut out, mut part) = (0.0, 1.0);
    while i > 0 {
        part /= base as f32;
        out += part * (i % base) as f32;
        i /= base;
    }
    out
}

impl Air {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let read = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D3,
            multisampled: false,
        };
        let write = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: HDR,
            view_dimension: wgpu::TextureViewDimension::D3,
        };
        let numbers = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let flat = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let deep = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: DISTANCE,
            view_dimension: wgpu::TextureViewDimension::D2,
        };
        let compute = wgpu::ShaderStages::COMPUTE;
        Self {
            layouts: [
                layout(device, "mist deep", compute, &[flat, deep]),
                layout(device, "mist", compute, &[numbers, read, write, flat]),
            ],
            works: None,
            making: None,
            nothing: space(device, "no mist", [1; 3]),
        }
    }

    /// Makes ready for pictures with mist. Without `wait` that goes on in the background.
    pub(super) fn begin(
        &mut self,
        ctx: &Arc<GpuContext>,
        frame: &wgpu::BindGroupLayout,
        wait: bool,
    ) {
        if self.works.is_some() {
            return;
        }
        let making = self.making.take().unwrap_or_else(|| {
            let (ctx, frame, layouts) = (ctx.clone(), frame.clone(), self.layouts.clone());
            let work = move || make(&ctx.device, &frame, &layouts);
            threads::spawn_beside("mist", work).expect("a thread for shaders")
        });
        if wait || making.is_finished() {
            let made = making.join();
            self.works = Some(made.unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        } else {
            self.making = Some(making);
        }
    }

    pub(super) const fn ready(&self) -> bool {
        self.works.is_some()
    }

    pub(super) fn cells(
        &self,
        ctx: &GpuContext,
        columns: u32,
        distance: &wgpu::TextureView,
    ) -> Cells {
        use wgpu::BindingResource::TextureView;
        let device = &ctx.device;
        let size = [columns, (columns * 9 / 16).max(1), SLICES];
        let [even, odd] = ["even mist", "odd mist"].map(|label| space(device, label, size));
        let sum = space(device, "sum of mist", size);
        let numbers = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mist"),
            size: size_of::<Numbers>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let deep = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            ..texture("mist deep", extent(size[0], size[1], 1), DISTANCE, 1)
        });
        let deep = deep.create_view(&Default::default());
        let group = |from, to| {
            let parts = [
                numbers.as_entire_binding(),
                TextureView(from),
                TextureView(to),
                TextureView(&deep),
            ];
            bind(device, "mist", &self.layouts[1], &parts)
        };
        Cells {
            size,
            deep: bind(
                device,
                "mist deep",
                &self.layouts[0],
                &[TextureView(distance), TextureView(&deep)],
            ),
            scatter: [group(&odd, &even), group(&even, &odd)],
            add: [group(&even, &sum), group(&odd, &sum)],
            numbers,
            sum,
            turn: 0,
            every: 2,
            then: None,
        }
    }

    /// Finds the light in the air. Lamps, shadows and probes must be there.
    pub(super) fn fill(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::BindGroup,
        cells: &Cells,
        stamps: Stamps,
    ) {
        let Some(works) = &self.works else {
            return;
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("mist"),
            timestamp_writes: stamps.compute(Part::Mist),
        });
        let [across, down, deep] = cells.size;
        let odd = (cells.turn & 1) as usize;
        pass.set_pipeline(&works.deep);
        pass.set_bind_group(0, &cells.deep, &[]);
        pass.dispatch_workgroups(across.div_ceil(8), down.div_ceil(8), 1);
        pass.set_bind_group(0, frame, &[]);
        pass.set_pipeline(&works.scatter);
        pass.set_bind_group(1, &cells.scatter[odd], &[]);
        pass.dispatch_workgroups(
            across.div_ceil(4 * cells.every),
            down.div_ceil(4),
            deep.div_ceil(4),
        );
        pass.set_pipeline(&works.add);
        pass.set_bind_group(1, &cells.add[odd], &[]);
        pass.dispatch_workgroups(across.div_ceil(8), down.div_ceil(8), 1);
    }
}

fn make(
    device: &wgpu::Device,
    frame: &wgpu::BindGroupLayout,
    [first, rest]: &[wgpu::BindGroupLayout; 2],
) -> Works {
    let shader = |name| {
        super::pipelines::trusted(
            device,
            wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(source(Sampling::One, name).into()),
            },
        )
    };
    let pipeline = |entry, module, groups: &[Option<&wgpu::BindGroupLayout>]| {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(entry),
            bind_group_layouts: groups,
            immediate_size: 0,
        });
        crate::compute_pipeline(
            device,
            &wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            },
        )
    };
    let mist = shader("mist");
    let groups = [Some(frame), Some(rest)];
    Works {
        deep: pipeline("cs_deep", &shader("mist deep"), &[Some(first)]),
        scatter: pipeline("cs_scatter", &mist, &groups),
        add: pipeline("cs_add", &mist, &groups),
    }
}

/// One cell of how many has a look when a frame does that part of its work: the nearest power of two.
fn every(pace: f64) -> u32 {
    2 << (-pace.log2()).round().clamp(0.0, 2.0) as u32
}

impl Cells {
    /// What is known is of no use.
    pub(super) fn forget(&mut self) {
        self.then = None;
    }

    /// Goes on to the next frame. `pace` is which part of its work that does, see [`super::governor::Rays::pace`].
    pub(super) fn turn(
        &mut self,
        ctx: &GpuContext,
        mist: &Mist,
        view_proj: [f32; 16],
        view: &View,
        pace: f64,
    ) {
        let then = self.then.replace((view_proj, view.eye, view.forward));
        let before = then.and_then(|(before, eye, forward)| {
            let way = sub(view.eye, eye);
            let near = dot(way, way) < JUMP_M * JUMP_M && dot(view.forward, forward) > JUMP_TURN;
            near.then_some(before)
        });
        self.turn = self.turn.wrapping_add(1);
        self.every = every(pace);
        // Each cell takes the next point when it has its turn. After that many they begin again.
        let at = self.turn / self.every % 1024 + 1;
        let [r, g, b] = mist.color;
        let numbers = Numbers {
            before: before.unwrap_or_default(),
            much: [
                mist.density,
                mist.height.map_or(0.0, |height| 1.0 / height.max(1e-3)),
                mist.floor,
                mist.forward.clamp(-0.95, 0.95),
            ],
            color: [r, g, b, if before.is_some() { NEW } else { 1.0 }],
            shift: [spread(at, 2), spread(at, 3), spread(at, 5), 0.0],
            turn: [self.turn, self.every, 0, 0],
        };
        ctx.queue.write_buffer(&self.numbers, 0, bytes_of(&numbers));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cells_have_a_look_as_often_in_a_second_with_more_pictures() {
        for (pictures, every) in [
            (20.0, 2),
            (30.0, 2),
            (40.0, 2),
            (56.0, 4),
            (60.0, 4),
            (120.0, 8),
        ] {
            assert_eq!(
                super::every(f64::min(30.0 / pictures, 1.0)),
                every,
                "{pictures}"
            );
        }
    }
}
