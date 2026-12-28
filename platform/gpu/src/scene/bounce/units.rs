//! Trees that the graphics card builds itself, and follows rays through with units that it has for that. The result is
//! the same as with [`super::tree`], and it takes a part of the time.
use super::super::Rows;
use super::shape::{Shape, Triangle};
use crate::GpuContext;
use crate::ray_query::HW_RT_FEATURES;
use std::mem::offset_of;

/// Triangles whose trees are built at once. Each needs room to work in.
const AT_ONCE: usize = 500_000;

// The corners of all triangles lie in a row, with sixteen bytes from one to the next.
const CORNER: u64 = 16;
const _: () = assert!(
    size_of::<Triangle>() as u64 == 3 * CORNER
        && offset_of!(Triangle, a) == 0
        && offset_of!(Triangle, b) == CORNER as usize
        && offset_of!(Triangle, c) == 2 * CORNER as usize
);

/// The tree of a shape.
#[derive(Clone)]
pub(super) struct Built {
    tree: wgpu::Blas,
    /// How many triangles come before those that are there only in part, if there are any of both kinds.
    whole: u32,
    size: Size,
}

/// A tree is built with more room than it takes, about twice as much, and the card says later how small it can be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Size {
    Large,
    Asked,
    Small,
}

/// One that the card has yet to build.
struct Planned {
    tree: wgpu::Blas,
    parts: Vec<wgpu::BlasTriangleGeometrySizeDescriptor>,
    triangles: wgpu::Buffer,
    first: u32,
}

/// The tree of all things, and what is to be done for it.
pub(super) struct Units {
    all: wgpu::Tlas,
    room: u32,
    used: usize,
    planned: Vec<Planned>,
    is_old: bool,
}

/// Whether a triangle needs no look at what of it is there.
const fn is_whole(triangle: &Triangle) -> bool {
    triangle.color >> 24 == 255
}

/// The order that triangles of a shape have for the card: first those that are there as a whole.
pub(super) fn order(shape: &Shape) -> Vec<u32> {
    let all = || 0..shape.triangles.len() as u32;
    let is_whole = |i: &u32| is_whole(&shape.triangles[*i as usize]);
    all()
        .filter(is_whole)
        .chain(all().filter(|i| !is_whole(i)))
        .collect()
}

fn tree_of_all(device: &wgpu::Device, room: u32) -> wgpu::Tlas {
    device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("things"),
        max_instances: room,
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    })
}

impl Units {
    /// `None` when the card has none.
    pub(super) fn new(ctx: &GpuContext) -> Option<Self> {
        let can = ctx.features.contains(HW_RT_FEATURES) && !ctx.is_software_fallback();
        can.then(|| Self {
            all: tree_of_all(&ctx.device, 256),
            room: 256,
            used: 0,
            planned: Vec::new(),
            is_old: true,
        })
    }

    /// Makes a tree for triangles that `buffer` has from the `first` on, in their [`order`].
    pub(super) fn plan(
        &mut self,
        device: &wgpu::Device,
        shape: &Shape,
        buffer: &wgpu::Buffer,
        first: u32,
    ) -> Built {
        let count = shape.triangles.len() as u32;
        let whole = shape.triangles.iter().filter(|t| is_whole(t)).count() as u32;
        let part = |count: u32, flags| wgpu::BlasTriangleGeometrySizeDescriptor {
            vertex_format: wgpu::VertexFormat::Float32x3,
            vertex_count: 3 * count,
            index_format: None,
            index_count: None,
            flags,
        };
        let opaque = wgpu::AccelerationStructureGeometryFlags::OPAQUE;
        let parts = [
            part(whole, opaque),
            part(
                count - whole,
                wgpu::AccelerationStructureGeometryFlags::empty(),
            ),
        ];
        let parts: Vec<_> = (parts.into_iter())
            .filter(|part| part.vertex_count > 0)
            .collect();
        let tree = device.create_blas(
            &wgpu::CreateBlasDescriptor {
                label: Some("shape"),
                flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE
                    | wgpu::AccelerationStructureFlags::ALLOW_COMPACTION,
                update_mode: wgpu::AccelerationStructureUpdateMode::Build,
            },
            wgpu::BlasGeometrySizeDescriptors::Triangles {
                descriptors: parts.clone(),
            },
        );
        let whole = if parts.len() == 2 { whole } else { 0 };
        self.planned.push(Planned {
            tree: tree.clone(),
            parts,
            triangles: buffer.clone(),
            first,
        });
        Built {
            tree,
            whole,
            size: Size::Large,
        }
    }

    /// Gives back what trees do not need. Whether any has changed, so that they have to be placed again.
    pub(super) fn shrink<'a>(
        &self,
        queue: &wgpu::Queue,
        trees: impl Iterator<Item = &'a mut Built>,
    ) -> bool {
        let mut has_changed = false;
        for built in trees {
            match built.size {
                // The card has to have built it before.
                Size::Large if self.planned.is_empty() => {
                    built.tree.prepare_compaction_async(|_| {});
                    built.size = Size::Asked;
                }
                Size::Asked if built.tree.ready_for_compaction() => {
                    built.tree = queue.compact_blas(&built.tree);
                    built.size = Size::Small;
                    has_changed = true;
                }
                _ => {}
            }
        }
        has_changed
    }

    /// Says where everything is: its tree, where that has its triangles, and what places it. Whether there is a new
    /// tree to bind.
    pub(super) fn place<'a>(
        &mut self,
        device: &wgpu::Device,
        things: impl ExactSizeIterator<Item = (&'a Built, u32, &'a Rows)>,
    ) -> bool {
        let count = things.len();
        let is_new = count as u32 > self.room;
        if is_new {
            self.room = (count as u32).next_power_of_two();
            self.all = tree_of_all(device, self.room);
            self.used = 0;
        }
        for (i, (built, first, rows)) in things.enumerate() {
            let [a, b, c] = *rows;
            let rows = bytemuck::cast::<[[f32; 4]; 3], [f32; 12]>([a, b, c]);
            let second = first + built.whole;
            self.all[i] = Some(wgpu::TlasInstance::new(&built.tree, rows, second, 0xff));
        }
        for i in count..self.used {
            self.all[i] = None;
        }
        self.used = count;
        self.is_old = true;
        is_new
    }

    pub(super) fn binding(&self) -> wgpu::BindingResource<'_> {
        self.all.as_binding()
    }

    /// Builds what has changed.
    pub(super) fn build(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let mut planned = std::mem::take(&mut self.planned);
        while !planned.is_empty() {
            let mut sum = 0;
            let some = planned.iter().take_while(|plan| {
                let before = sum;
                sum += plan
                    .parts
                    .iter()
                    .map(|part| part.vertex_count as usize / 3)
                    .sum::<usize>();
                before < AT_ONCE
            });
            let some = some.count();
            let entries = planned[..some].iter().map(|plan| {
                let mut first = 3 * plan.first;
                let parts = plan.parts.iter().map(|size| {
                    let from = first;
                    first += size.vertex_count;
                    wgpu::BlasTriangleGeometry {
                        size,
                        vertex_buffer: &plan.triangles,
                        first_vertex: from,
                        vertex_stride: CORNER,
                        index_buffer: None,
                        first_index: None,
                        transform_buffer: None,
                        transform_buffer_offset: None,
                    }
                });
                wgpu::BlasBuildEntry {
                    blas: &plan.tree,
                    geometry: wgpu::BlasGeometries::TriangleGeometries(parts.collect()),
                }
            });
            let entries: Vec<_> = entries.collect();
            encoder.build_acceleration_structures(&entries, []);
            drop(entries);
            planned.drain(..some);
        }
        if std::mem::take(&mut self.is_old) {
            encoder.build_acceleration_structures([], [&self.all]);
        }
    }
}
