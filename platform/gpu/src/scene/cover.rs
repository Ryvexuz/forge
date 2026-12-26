//! How much grass stands over the ground around the eye, which gets less light there.
use super::Meadow;
use super::renderer::{extent, texture};
use crate::GpuContext;

/// Side of a cell in metres. `grass_over` in light.wgsl has the same numbers.
const CELL_M: f32 = 0.375;
/// Cells along a side of the picture, which repeats: 72 metres to each side of the eye.
const CELLS: i32 = 384;
/// Square metres of leaf over one of ground that the brightest texel stands for.
const MOST: f32 = 4.0;
/// The picture stays the same until the eye has gone this many cells.
const STRIDE: i32 = 8;

/// Square metres of leaf in the cells where a meadow has any.
pub(super) type Leaves = Vec<([i32; 2], f32)>;

pub(super) fn cell_of(x: f32, z: f32) -> [i32; 2] {
    [x, z].map(|v| (v / CELL_M).floor() as i32)
}

/// What the picture shows: where its middle is, how many of all blades there are, and which meadows.
type Shown = ([i32; 2], u32, Vec<u64>);

pub(super) struct Cover {
    texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    shown: Shown,
}

impl Cover {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let side = CELLS as u32;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            ..texture(
                "grass over the ground",
                extent(side, side, 1),
                wgpu::TextureFormat::R8Unorm,
                1,
            )
        });
        let view = texture.create_view(&Default::default());
        Self {
            texture,
            view,
            shown: ([0; 2], 0, Vec::new()),
        }
    }

    /// Makes the picture for an eye there, unless it is that already.
    pub(super) fn show<'a>(
        &mut self,
        ctx: &GpuContext,
        eye: [f32; 2],
        percent: u32,
        all: impl Iterator<Item = &'a Meadow>,
    ) {
        let middle = cell_of(eye[0], eye[1]).map(|c| (c + STRIDE / 2).div_euclid(STRIDE) * STRIDE);
        let half = CELLS / 2;
        let here = |cell: [i32; 2]| (0..2).all(|k| (-half..half).contains(&(cell[k] - middle[k])));
        let near: Vec<&Meadow> = all
            .filter(|m| {
                let (from, to) = m.cells();
                (0..2).all(|k| from[k] < middle[k] + half && to[k] >= middle[k] - half)
            })
            .collect();
        let ids = near.iter().map(|m| m.id()).collect();
        let shown = (middle, percent, ids);
        if self.shown == shown || (self.shown.2.is_empty() && shown.2.is_empty()) {
            return;
        }
        self.shown = shown;
        let mut leaves = vec![0.0_f32; (CELLS * CELLS) as usize];
        for meadow in near {
            for (cell, area) in meadow.leaves().iter().filter(|(cell, _)| here(*cell)) {
                let [x, z] = [cell[0] - middle[0], cell[1] - middle[1]].map(|v| v as f32 * CELL_M);
                let [column, row] = cell.map(|c| c.rem_euclid(CELLS));
                leaves[(row * CELLS + column) as usize] += area * meadow.share_at(x.hypot(z));
            }
        }
        let scale = 255.0 * percent as f32 / 100.0 / (CELL_M * CELL_M * MOST);
        let texels: Vec<u8> = leaves.iter().map(|v| (v * scale).round() as u8).collect();
        ctx.queue.write_texture(
            self.texture.as_image_copy(),
            &texels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(CELLS as u32),
                rows_per_image: None,
            },
            self.texture.size(),
        );
    }
}
