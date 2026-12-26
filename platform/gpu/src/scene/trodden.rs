//! Where grass has been pushed over, by whom it does not matter. It gets up again by itself: the picture holds
//! the time, and grass.wgsl does the rest.
use super::Vec3;
use super::describe::Press;
use super::renderer::{extent, texture};
use crate::GpuContext;

/// Side of a cell in metres. grass.wgsl has the same numbers.
const CELL_M: f32 = 0.125;
/// Cells along a side of the picture, which repeats: 32 metres to each side of the eye.
const CELLS: i32 = 512;
/// Seconds without a touch after which grass falls to a new side.
const FRESH: f32 = 0.5;
/// Seconds until it stands again. As in grass.wgsl.
const UP: f32 = 9.0;
/// Things larger than this push nothing over outside of it.
const WIDEST: f32 = 4.0;

/// Which way grass lies and how far down, as a vector on the ground, how high the bottom of what lies on it
/// was, and when that was.
type Cell = [f32; 4];
const NEVER: Cell = [0.0, 0.0, 0.0, -1.0e6];

pub(super) struct Trodden {
    cells: Vec<Cell>,
    texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    seconds: f32,
    /// Whether anything was pushed over lately.
    used: bool,
}

impl Trodden {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let side = CELLS as u32;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            ..texture(
                "trodden grass",
                extent(side, side, 1),
                wgpu::TextureFormat::Rgba32Float,
                1,
            )
        });
        let view = texture.create_view(&Default::default());
        Self {
            cells: Vec::new(),
            texture,
            view,
            seconds: 0.0,
            used: false,
        }
    }

    /// Pushes grass over below all of these.
    pub(super) fn press(&mut self, ctx: &GpuContext, eye: Vec3, seconds: f32, all: &[Press]) {
        // Another game, or the same from a save.
        let anew = seconds < self.seconds || seconds > self.seconds + UP;
        if self.used && anew {
            self.used = false;
        }
        self.seconds = seconds;
        let half = CELLS as f32 * CELL_M / 2.0;
        let near = |press: &&Press| {
            let away = [0, 2].map(|k| (press.at[k] - eye[k]).abs() + press.radius);
            press.radius > 0.0 && press.radius <= WIDEST && away.into_iter().all(|d| d < half)
        };
        let near: Vec<&Press> = all.iter().filter(near).collect();
        if near.is_empty() {
            return;
        }
        if !self.used {
            self.used = true;
            self.cells.clear();
            self.cells.resize((CELLS * CELLS) as usize, NEVER);
            self.send(ctx, [0, 0], [CELLS, CELLS]);
        }
        for press in near {
            let reach = press.radius * 1.2;
            let cell = |v: f32| (v / CELL_M).floor() as i32;
            let [from, to] = [-reach, reach].map(|r| [press.at[0] + r, press.at[2] + r].map(cell));
            for row in from[1]..=to[1] {
                for column in from[0]..=to[0] {
                    let away = [
                        (column as f32 + 0.5) * CELL_M - press.at[0],
                        (row as f32 + 0.5) * CELL_M - press.at[2],
                    ];
                    self.push(press, [column, row], away, seconds);
                }
            }
            // It repeats, so a part may be at the other side.
            let parts = [0, 1].map(|k| {
                let (start, count) = (from[k].rem_euclid(CELLS), to[k] - from[k] + 1);
                let first = count.min(CELLS - start);
                [(start, first), (0, count - first)]
            });
            for (row, rows) in parts[1] {
                for (column, columns) in parts[0] {
                    if rows > 0 && columns > 0 {
                        self.send(ctx, [column, row], [columns, rows]);
                    }
                }
            }
        }
    }

    /// Which way something that grows there and is so high is pushed over, and how far, from 0 to 1. As
    /// `lying_at` in grass.wgsl.
    pub(super) fn lying_at(&self, root: Vec3, tall: f32) -> Option<[f32; 2]> {
        if !self.used {
            return None;
        }
        let [column, row] = [root[0], root[2]].map(|v| (v / CELL_M).floor() as i32);
        let at = row.rem_euclid(CELLS) * CELLS + column.rem_euclid(CELLS);
        let [x, z, low, when] = self.cells[at as usize];
        let (gap, up) = (low - root[1], (self.seconds - when - FRESH) / (UP - FRESH));
        if up >= 1.0 || gap > tall || gap < -1.0 {
            return None;
        }
        let up = up.max(0.0);
        let down = 1.0 - up * up * (3.0 - 2.0 * up);
        let share = down * (1.0 - (gap / tall).clamp(0.0, 1.0));
        Some([x * share, z * share])
    }

    fn push(&mut self, press: &Press, [column, row]: [i32; 2], away: [f32; 2], seconds: f32) {
        let far = away[0].hypot(away[1]);
        let share = 1.0 - ((far / press.radius - 0.7) / 0.5).clamp(0.0, 1.0);
        if share <= 0.0 {
            return;
        }
        let at = row.rem_euclid(CELLS) * CELLS + column.rem_euclid(CELLS);
        let cell = &mut self.cells[at as usize];
        let had = cell[0].hypot(cell[1]);
        // What lies already stays as it fell, and goes down further at most.
        let ([x, z], low) = if seconds - cell[3] < FRESH && had > 1e-3 {
            let push = [cell[0], cell[1]].map(|v| v * (share / had).max(1.0));
            (push, cell[2].min(press.at[1]))
        } else {
            (away.map(|v| v / far.max(1e-3) * share), press.at[1])
        };
        *cell = [x, z, low, seconds];
    }

    fn send(&self, ctx: &GpuContext, [x, y]: [i32; 2], [width, height]: [i32; 2]) {
        let rows = (y..y + height).flat_map(|row| {
            let from = (row * CELLS + x) as usize;
            &self.cells[from..from + width as usize]
        });
        let cells: Vec<Cell> = rows.copied().collect();
        ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                origin: wgpu::Origin3d {
                    x: x as u32,
                    y: y as u32,
                    z: 0,
                },
                ..self.texture.as_image_copy()
            },
            bytemuck::cast_slice(&cells),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width as u32 * size_of::<Cell>() as u32),
                rows_per_image: None,
            },
            extent(width as u32, height as u32, 1),
        );
    }
}
