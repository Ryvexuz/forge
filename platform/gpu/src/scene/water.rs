//! The surface of the sea, lakes and rivers, drawn over the finished solid scene, which is seen
//! through it.
//!
//! A sea or lake is one grid for all, which the vertex shader lays out around the place below the eye
//! with steps that grow with the distance. A river is a strip of its own. Both move up and down
//! with the waves, whose finer parts only bend the light.
use super::light::View;
use super::pipelines::{DEPTH, Layouts, Sampling, WaterPipelines, without};
use super::renderer::{bind, color_target, depth_target, extent, texture};
use super::timing::Stamps;
use super::wakes::{self, Wakes};
use super::{Stir, Vec3, dot, sub};
use crate::{GpuContext, GpuError};
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use std::ops::Range;
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use wgpu::util::DeviceExt;

/// Waves that add up to those of a [`Water`].
pub const WAVES: usize = 6;
/// Steps of a grid from its middle to each side. A small lake needs fewer than a sea.
const STEPS: [u32; 3] = [24, 48, 96];
/// How fast steps may grow where a grid with fewer of them would do, too. More triangles than that cost
/// time at their edges and show nothing.
const GROWS: f32 = 0.21;
/// Parts of a grid from one side to the other. Only those in view are drawn.
const BLOCKS: u32 = 8;
/// What water mirrors is found for one pixel in four, and with one point in four of the grid.
const THIN: u32 = 2;
/// Places along a river that are drawn together.
const LONG: usize = 32;
/// Metres from the middle of a sea to its sides. From higher up than any level is, the ground is round
/// before that.
pub(super) const SEA: f32 = 40_000.0;
/// Metres to the first line of the grid at least, and how many times as far away the eye may be.
const FINEST: f32 = 0.25;
const FINE: f32 = 32.0;
/// Metres that a layer of ripples takes before it comes again. As in water.wgsl.
const RIPPLES: [f64; 2] = [9.0, 3.7];
/// Metres per second that the two layers go by themselves, along the axes of the first one.
const RUNS: [[f64; 2]; 2] = [[0.23, 0.31], [-0.29, 0.13]];
/// How steep ripples are where nothing else moves the water, and at most.
const CALM: f32 = 0.03;
const ROUGH: f32 = 0.09;
/// Of what stands around in the mirror of water.
pub(super) const STANDS: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Parts of a river from side to side.
const ACROSS: usize = 8;

/// Water with waves and a colour. What is below it shows through.
#[derive(Clone, Debug)]
pub struct Water {
    pub shape: WaterShape,
    /// For each wave how many radians it goes on for a metre along x and along z, how many metres it
    /// is high above and below still water, and how many radians it has gone by now. Its crests get
    /// sharper with its height, by half of its steepness. Unused ones are zero.
    pub waves: [[f32; 4]; WAVES],
    /// Seconds, for ripples.
    pub time: f64,
    /// Metres per second along x and along z, or along a river. Ripples go with it.
    pub flow: [f32; 2],
    /// Linear, of deep water in white light.
    pub color: Vec3,
    /// Metres after which most of what is behind the water has its colour.
    pub clear: f32,
    /// White water along shores, from 0 to 1.
    pub foam: f32,
    /// How high the surface is at the eye without waves, if there is water above or below it.
    pub at_eye: Option<f32>,
}

#[derive(Clone, Debug)]
pub enum WaterShape {
    /// At this height, as far as one can see.
    Sea(f32),
    Lake {
        middle: Vec3,
        /// The way to its right side by x and by z, of length one.
        right: [f32; 2],
        half: [f32; 2],
    },
    /// Uploaded once for as long as somebody holds it.
    River(Arc<River>),
}

/// The shape of a river.
#[derive(Clone, Debug, Default)]
pub struct River {
    points: Vec<RiverPoint>,
    spheres: Vec<(Vec3, f32)>,
}

/// A place across a river.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RiverBank {
    pub at: Vec3,
    /// The way to its right side by x and by z, of length one.
    pub right: [f32; 2],
    /// From the middle to a side.
    pub half: f32,
    /// Metres from its beginning.
    pub along: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(super) struct RiverPoint {
    at: Vec3,
    right: [f32; 2],
    ripples: [f32; 2],
    falls: f32,
    fine: f32,
}

/// Uniforms, as waves.wgsl has them.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct PackedWater {
    waves: [[f32; 4]; WAVES],
    before: [[f32; 4]; 2],
    middle: [f32; 4],
    side: [f32; 4],
    color: [f32; 4],
    drift: [f32; 4],
    look: [f32; 4],
    grid: [f32; 4],
    seen: [f32; 4],
    wakes: [f32; 4],
    stirred: [f32; 4],
}

impl River {
    /// From its beginning to its end.
    #[must_use]
    pub fn new(banks: &[RiverBank]) -> Self {
        let mut points = Vec::with_capacity(banks.len() * (ACROSS + 1));
        for (i, bank) in banks.iter().enumerate() {
            let ends = [i.saturating_sub(1), (i + 1).min(banks.len() - 1)].map(|i| &banks[i]);
            let long = ends[1].along - ends[0].along;
            let drop = ends[0].at[1] - ends[1].at[1];
            for k in 0..=ACROSS {
                let side = (k as f32 / ACROSS as f32 * 2.0 - 1.0) * bank.half;
                points.push(RiverPoint {
                    at: [
                        bank.at[0] + bank.right[0] * side,
                        bank.at[1],
                        bank.at[2] + bank.right[1] * side,
                    ],
                    right: bank.right,
                    ripples: [side, -bank.along],
                    falls: drop / long.max(1e-3),
                    fine: (long * 0.5).max(bank.half * 2.0 / ACROSS as f32),
                });
            }
        }
        let spheres = banks.chunks(LONG).map(|part| {
            let middle = part[part.len() / 2].at;
            let far = part.iter().map(|bank| {
                let gap = sub(bank.at, middle);
                dot(gap, gap).sqrt() + bank.half
            });
            // As far as the next part begins, too.
            let next = part[part.len() - 1].half * 2.0 + 8.0;
            (middle, far.fold(0.0, f32::max) + next)
        });
        Self {
            spheres: spheres.collect(),
            points,
        }
    }

    /// The parts of [`River::indices`] that may be in view. The surface goes up and down so far.
    fn parts(&self, view: &View, high: f32) -> Vec<Range<u32>> {
        let quads = (self.points.len() / (ACROSS + 1)).saturating_sub(1);
        let index = |bank: usize| (bank.min(quads) * ACROSS * 6) as u32;
        let seen = (self.spheres.iter().enumerate())
            .filter(|(_, (middle, radius))| view.sees(*middle, radius + high))
            .map(|(k, _)| index(k * LONG)..index((k + 1) * LONG));
        seen.filter(|part| !part.is_empty()).collect()
    }

    fn indices(&self) -> Vec<u32> {
        let row = ACROSS as u32 + 1;
        let rows = self.points.len() as u32 / row;
        let quads = (1..rows).flat_map(|r| (0..row - 1).map(move |k| (r - 1) * row + k));
        quads
            .flat_map(|a| [a, a + 1, a + row, a + 1, a + row + 1, a + row])
            .collect()
    }
}

/// The two triangles of each cell of the grid, block after block, and in each the cells nearest to the
/// middle first. Their front is above. Cells are so many steps wide.
fn grid_indices(steps: u32, wide: u32) -> Vec<u32> {
    let side = steps * 2;
    let block = side / BLOCKS;
    let mut cells: Vec<(u32, u32, u32)> = (0..(side / wide).pow(2))
        .map(|cell| {
            let from = |v: u32| (2 * v + wide).abs_diff(side);
            let (x, z) = (cell % (side / wide) * wide, cell / (side / wide) * wide);
            (
                z / block * BLOCKS + x / block,
                from(x).max(from(z)),
                z * (side + 1) + x,
            )
        })
        .collect();
    cells.sort_unstable();
    let row = (side + 1) * wide;
    cells
        .into_iter()
        .flat_map(|(_, _, a)| [a, a + row, a + wide, a + wide, a + row, a + row + wide])
        .collect()
}

/// Where a block is in the indices of a grid, with all points and with those of [`THIN`] after them.
fn block_indices(steps: u32, block: u32) -> [Range<u32>; 2] {
    let all = steps * steps * 24;
    let one = all / BLOCKS.pow(2);
    let thin = one / THIN.pow(2);
    [
        block * one..(block + 1) * one,
        all + block * thin..all + (block + 1) * thin,
    ]
}

/// Which of [`STEPS`] suits a grid that begins with `first` and reaches this far, and how fast they grow.
fn grid(first: f32, reach: f32) -> (usize, f32) {
    let rate = |at: usize| {
        let steps = STEPS[at];
        growth(steps, first, reach.max(first * steps as f32 * 1.01))
    };
    let last = STEPS.len() - 1;
    let fits = (0..last).map(|at| (at, rate(at)));
    let mut fits = fits.filter(|(_, rate)| *rate <= GROWS);
    fits.next().unwrap_or_else(|| (last, rate(last)))
}

/// How fast so many steps have to grow that begin with `first`, to reach this far.
fn growth(steps: u32, first: f32, reach: f32) -> f32 {
    let ends = |rate: f64| (rate * f64::from(steps)).exp_m1() / rate.exp_m1();
    let wanted = f64::from(reach / first);
    let (mut low, mut high) = (1e-5, 1.0);
    for _ in 0..40 {
        let middle = 0.5 * (low + high);
        if ends(middle) < wanted {
            low = middle;
        } else {
            high = middle;
        }
    }
    high as f32
}

impl Water {
    /// How high the waves are above still water at a place. The surface that is drawn has the same.
    #[must_use]
    pub fn swell(&self, x: f32, z: f32) -> f32 {
        let waves = self.waves.iter();
        waves
            .map(|[kx, kz, size, turned]| {
                let along = kx * x + kz * z + turned;
                size * (along.cos() + 0.5 * kx.hypot(*kz) * size * (2.0 * along).cos())
            })
            .sum()
    }

    fn check(&self) -> Result<(), String> {
        let shape = match &self.shape {
            WaterShape::Sea(height) => height.is_finite(),
            WaterShape::Lake {
                middle,
                right,
                half,
            } => {
                super::describe::is_finite(*middle)
                    && (right[0].hypot(right[1]) - 1.0).abs() < 1e-3
                    && half.iter().all(|half| *half > 0.0 && half.is_finite())
            }
            WaterShape::River(river) => river
                .points
                .iter()
                .all(|p| super::describe::is_finite(p.at) && p.fine.is_finite()),
        };
        let looks = self.color.iter().all(|c| *c >= 0.0 && c.is_finite())
            && self.clear > 0.0
            && (0.0..=1.0).contains(&self.foam)
            && self.time.is_finite()
            && self.flow.iter().all(|v| v.is_finite())
            && self.waves.as_flattened().iter().all(|v| v.is_finite());
        match shape && looks {
            true => Ok(()),
            false => Err("water that is nowhere or looks like nothing".into()),
        }
    }

    /// How far a place is from it, as seen from above, and how it flows near there in metres per second.
    fn near(&self, x: f32, z: f32) -> (f32, [f32; 2]) {
        match &self.shape {
            WaterShape::Sea(_) => (f32::MAX, self.flow),
            WaterShape::Lake {
                middle,
                right,
                half,
            } => {
                let gap = [x - middle[0], z - middle[2]];
                let across = gap[0] * right[0] + gap[1] * right[1];
                let along = gap[1] * right[0] - gap[0] * right[1];
                let away = [across.abs() - half[0], along.abs() - half[1]].map(|v| v.max(0.0));
                (away[0].hypot(away[1]), self.flow)
            }
            WaterShape::River(river) => {
                let away = |row: &&[RiverPoint]| {
                    let middle = row[ACROSS / 2].at;
                    (x - middle[0]).hypot(z - middle[2])
                };
                let rows = river.points.chunks_exact(ACROSS + 1);
                let nearest = rows.min_by(|a, b| away(a).total_cmp(&away(b)));
                nearest.map_or((f32::MAX, [0.0; 2]), |row| {
                    let [right_x, right_z] = row[0].right;
                    let half = row[ACROSS].ripples[0];
                    let speed = self.flow[0];
                    let flow = [right_z * speed, -right_x * speed];
                    ((away(&row) - half).max(0.0), flow)
                })
            }
        }
    }

    /// Metres from still water to the highest wave.
    fn highest(&self) -> f32 {
        let waves = self.waves.iter();
        waves
            .map(|[x, z, size, _]| size * (1.0 + 0.5 * x.hypot(*z) * size))
            .sum()
    }

    /// Whether any of it may be in the picture, with other waves on it that are at most `more` metres high.
    fn is_seen(&self, view: &View, more: f32) -> bool {
        match &self.shape {
            WaterShape::Sea(height) => {
                if view.parallel || self.is_around_eye(view, more) {
                    return true;
                }
                // From above, some corner of the picture has to look down, and from below up.
                let above = view.eye[1] > *height;
                [-1.0, 1.0].into_iter().any(|x| {
                    [-1.0, 1.0].into_iter().any(|y| {
                        let up = view.forward[1]
                            + view.right[1] * view.tan[0] * x
                            + view.up[1] * view.tan[1] * y;
                        if above { up < 0.0 } else { up > 0.0 }
                    })
                })
            }
            WaterShape::Lake { middle, half, .. } => {
                view.sees(*middle, half[0].hypot(half[1]) + self.highest() + more)
            }
            WaterShape::River(river) => {
                let more = self.highest() + more;
                let mut parts = river.spheres.iter();
                parts.any(|(middle, radius)| view.sees(*middle, radius + more))
            }
        }
    }

    /// Whether the eye may be below the surface, or a part of the picture.
    fn is_around_eye(&self, view: &View, more: f32) -> bool {
        let near = view.near * (1.0 + view.tan[0].hypot(view.tan[1]));
        let wave = self.swell(view.eye[0], view.eye[2]);
        // How far the surface may go up within the near side of the view.
        let more = near * 2.0 + more;
        self.at_eye
            .is_some_and(|still| !view.parallel && view.eye[1] < still + wave + more)
    }

    /// Which of [`STEPS`] its grid has, and what the shader has to know.
    fn pack(&self, view: &View) -> (usize, PackedWater) {
        let [x, y, z] = view.eye;
        let (middle, right, half) = match &self.shape {
            WaterShape::Sea(height) => ([0.0, *height, 0.0], [1.0, 0.0], [SEA; 2]),
            WaterShape::Lake {
                middle,
                right,
                half,
            } => (*middle, *right, *half),
            WaterShape::River(_) => ([0.0, self.at_eye.unwrap_or(0.0), 0.0], [1.0, 0.0], [0.0; 2]),
        };
        let gap = [x - middle[0], z - middle[2]];
        let place = [
            gap[0] * right[0] + gap[1] * right[1],
            gap[1] * right[0] - gap[0] * right[1],
        ];
        let below = [0, 1].map(|k| place[k].clamp(-half[k], half[k]));
        let away = (place[0] - below[0])
            .hypot(place[1] - below[1])
            .hypot(y - middle[1]);
        let away = if view.parallel { view.tan[1] } else { away };
        let first = FINEST.max(away / FINE);
        let reach = (0..2).map(|k| below[k].abs() + half[k]);
        let (steps, grows) = grid(first, reach.fold(0.0, f32::max));

        let steep = self
            .waves
            .iter()
            .map(|[x, z, size, _]| x.hypot(*z) * size)
            .sum::<f32>();
        let speed = self.flow[0].hypot(self.flow[1]);
        let ripples = (CALM + 0.2 * steep + 0.01 * speed).min(ROUGH);
        let [a, b] = [0, 1].map(|layer| {
            [0, 1].map(|axis| {
                let runs = RUNS[layer][axis];
                let flows = f64::from(self.flow[axis]);
                // A river flows against its second axis.
                let flows = match (&self.shape, axis) {
                    (WaterShape::River(_), 0) => 0.0,
                    (WaterShape::River(_), _) => -f64::from(self.flow[0]),
                    _ => flows,
                };
                let gone = (runs + flows) * self.time;
                -gone.rem_euclid(RIPPLES[layer]) as f32
            })
        });
        let river = matches!(self.shape, WaterShape::River(_));
        let packed = PackedWater {
            waves: self.waves,
            before: [[0.0; 4]; 2],
            middle: [middle[0], middle[1], middle[2], f32::from(u8::from(river))],
            side: [right[0], right[1], half[0], half[1]],
            color: [
                self.color[0],
                self.color[1],
                self.color[2],
                2.0 / self.clear,
            ],
            // The second layer has its axes the other way round.
            drift: [a[0], a[1], b[1], b[0]],
            look: [self.foam, ripples, self.highest(), first],
            grid: [below[0], below[1], grows, STEPS[steps] as f32],
            seen: [0.0, 0.0, 1.0, 1.0],
            wakes: [0.0; 4],
            stirred: [0.0; 4],
        };
        (steps, packed)
    }

    /// The blocks of its grid that may be in view, nearest first. `packed` is what the shader knows.
    fn blocks(&self, view: &View, packed: &PackedWater, more: f32) -> Vec<u32> {
        let [below_x, below_z, grows, steps] = packed.grid;
        let [_, _, high, first] = packed.look;
        let high = high + more;
        let half = [packed.side[2], packed.side[3]];
        // As `line_at` in water_shape.wgsl.
        let line = |n: f32| {
            let away = (grows * n.abs()).exp_m1() / grows.exp_m1();
            n.signum() * away * first
        };
        let ends = |axis: usize, block: u32| {
            let place = |edge: u32| {
                let n = steps * (2.0 * edge as f32 / BLOCKS as f32 - 1.0);
                ([below_x, below_z][axis] + line(n)).clamp(-half[axis], half[axis])
            };
            [place(block), place(block + 1)]
        };
        let planes = view.planes();
        let seen = |x: [f32; 2], z: [f32; 2]| {
            // What is beyond a side has been pushed together to nothing.
            if x[0] >= x[1] || z[0] >= z[1] {
                return false;
            }
            let more = 0.01 + 1e-3 * (x[1] - x[0]).max(z[1] - z[0]);
            let corners: [Vec3; 8] = std::array::from_fn(|i| {
                let (x, z) = (x[i & 1], z[i >> 1 & 1]);
                let up = if i < 4 { -high } else { high };
                [
                    packed.middle[0] + packed.side[0] * x - packed.side[1] * z,
                    packed.middle[1] + up,
                    packed.middle[2] + packed.side[1] * x + packed.side[0] * z,
                ]
            });
            planes.iter().all(|[a, b, c, d]| {
                let inside = |at: &Vec3| dot([*a, *b, *c], *at) + d >= -more;
                corners.iter().any(inside)
            })
        };
        let from = |block: u32| (2 * block + 1).abs_diff(BLOCKS);
        let all = (0..BLOCKS * BLOCKS).map(|block| (block % BLOCKS, block / BLOCKS));
        let mut found: Vec<_> = all
            .filter(|(x, z)| seen(ends(0, *x), ends(1, *z)))
            .map(|(x, z)| (from(x).max(from(z)), z * BLOCKS + x))
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, block)| block).collect()
    }

    /// Where in the picture its surface may be: the left, upper, right and lower end, from 0 to 1.
    fn on_screen(&self, view: &View, more: f32) -> [f32; 4] {
        const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
        let high = self.highest() + more;
        let inside = |still: f32| (view.eye[1] - still).abs() <= high + view.near * 2.0;
        if view.parallel || self.is_around_eye(view, more) {
            return WHOLE;
        }
        let flat = |middle: Vec3, right: [f32; 2], half: [f32; 2]| {
            [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, z)| {
                let (x, z) = (x * half[0], z * half[1]);
                let across = right[0] * x - right[1] * z;
                [
                    middle[0] + across,
                    middle[1],
                    middle[2] + right[1] * x + right[0] * z,
                ]
            })
        };
        let faces: Vec<[Vec3; 4]> = match &self.shape {
            WaterShape::Sea(height) if inside(*height) => return WHOLE,
            WaterShape::Sea(height) => vec![flat([0.0, *height, 0.0], [1.0, 0.0], [SEA; 2])],
            WaterShape::Lake { middle, .. } if inside(middle[1]) => return WHOLE,
            WaterShape::Lake {
                middle,
                right,
                half,
            } => vec![flat(*middle, *right, *half)],
            WaterShape::River(river) => {
                let rows: Vec<_> = river.points.chunks(ACROSS + 1).collect();
                let pairs = rows.windows(2);
                let faces = pairs.map(|pair| {
                    let [a, b] = [pair[0], pair[1]].map(|row| [row[0].at, row[ACROSS].at]);
                    [a[0], a[1], b[1], b[0]]
                });
                faces.collect()
            }
        };
        let mut found = [1.0_f32, 1.0, 0.0, 0.0];
        for face in faces {
            for up in [-high, high] {
                let corners = face.map(|at| [at[0], at[1] + up, at[2]]);
                around(view, &corners, &mut found);
            }
        }
        found.map(|v| v.clamp(0.0, 1.0))
    }
}

/// Makes a part of the picture large enough for a flat shape. What is before the near side of the view
/// is cut off.
fn around(view: &View, corners: &[Vec3; 4], found: &mut [f32; 4]) {
    let seen = corners.map(|at| {
        let rel = sub(at, view.eye);
        [view.right, view.up, view.forward].map(|axis| dot(rel, axis))
    });
    let mut add = |[x, y, z]: Vec3| {
        let at = [
            0.5 + 0.5 * x / (z * view.tan[0]),
            0.5 - 0.5 * y / (z * view.tan[1]),
        ];
        for k in 0..2 {
            found[k] = found[k].min(at[k]);
            found[k + 2] = found[k + 2].max(at[k]);
        }
    };
    for (i, from) in seen.iter().enumerate() {
        let to = &seen[(i + 1) % seen.len()];
        if from[2] >= view.near {
            add(*from);
        }
        if (from[2] >= view.near) != (to[2] >= view.near) {
            let share = (view.near - from[2]) / (to[2] - from[2]);
            add(std::array::from_fn(|k| from[k] + (to[k] - from[k]) * share));
        }
    }
}

/// A river on the graphics card.
struct Uploaded {
    river: Weak<River>,
    points: wgpu::Buffer,
    indices: wgpu::Buffer,
}

/// What stands around in the mirror of the water, for one pixel in four.
struct Stands {
    size: (u32, u32),
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
}

impl Stands {
    fn new(device: &wgpu::Device, size: (u32, u32)) -> Self {
        let make = |format, usage| {
            let made = device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                ..texture("water mirrors", extent(size.0, size.1, 1), format, 1)
            });
            made.create_view(&Default::default())
        };
        Self {
            size,
            color: make(STANDS, wgpu::TextureUsages::TEXTURE_BINDING),
            depth: make(DEPTH, wgpu::TextureUsages::empty()),
        }
    }
}

/// What is drawn of a [`Water`] in this frame.
struct Drawn {
    group: usize,
    river: Option<usize>,
    /// Which of [`STEPS`] its grid has.
    grid: usize,
    /// The parts of its indices in view, and those for its mirrors.
    parts: [Vec<Range<u32>>; 2],
    surface: bool,
    under: bool,
    /// Its waves are not where they were in the last picture.
    moves: bool,
}

/// What pipelines are made for: how many samples a pixel has, and what they leave out.
type Kind = (Sampling, u32);

/// Draws all water of a frame.
#[derive(Default)]
pub(super) struct Waters {
    /// Without what of [`super::pipelines::without`] they are. The first ones leave out nothing, and
    /// stand in for others until those are made.
    pipelines: Vec<(Kind, WaterPipelines)>,
    making: Option<(Kind, JoinHandle<WaterPipelines>)>,
    /// For each of [`STEPS`].
    grids: Vec<wgpu::Buffer>,
    stands: Option<Stands>,
    /// A single pixel in which nothing stands around.
    nothing: Option<Stands>,
    /// One for each water in a frame.
    settings: Vec<wgpu::Buffer>,
    rivers: Vec<Uploaded>,
    drawn: Vec<Drawn>,
    /// Where in the picture surfaces are, see [`Water::on_screen`].
    seen: [f32; 4],
    /// The waves of the last picture.
    last: Vec<[[f32; 4]; WAVES]>,
    /// What moves through the water leaves these behind.
    wakes: Wakes,
}

/// Where the same waves were in another picture, or else where they are.
fn phases(waves: &[[f32; 4]; WAVES], last: &[[[f32; 4]; WAVES]]) -> [f32; WAVES] {
    let same = |other: &&[[f32; 4]; WAVES]| {
        let mut both = waves.iter().zip(other.iter());
        both.all(|(a, b)| a[..3] == b[..3])
    };
    last.iter().find(same).unwrap_or(waves).map(|wave| wave[3])
}

/// What water is drawn into, and what it reads.
pub(super) struct Basin<'a> {
    pub color: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    pub distance: &'a wgpu::TextureView,
    /// With the picture of the solid scene.
    pub frame: &'a wgpu::BindGroup,
    pub world: &'a wgpu::BindGroup,
}

impl Waters {
    pub(super) fn check(waters: &[Water]) -> Result<(), GpuError> {
        let wrong = waters.iter().find_map(|water| water.check().err());
        wrong.map_or(Ok(()), |why| Err(GpuError::InvalidInput(why)))
    }

    /// Takes in what moves through the water. Comes before [`Self::prepare`].
    pub(super) fn stir(&mut self, waters: &[Water], stirs: &[Stir], view: &View) {
        let eye = [view.eye[0], view.eye[2]];
        let all = waters
            .iter()
            .map(|water| (water.near(eye[0], eye[1]), water.time));
        // What flows is the water that the eye is at.
        let nearest = all.min_by(|a, b| a.0.0.total_cmp(&b.0.0));
        if let Some(((_, flow), time)) = nearest {
            self.wakes.stir(stirs, eye, flow, time);
        }
    }

    /// Moves the waves on that things have made.
    pub(super) fn run(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        stamps: Stamps,
    ) {
        self.wakes.run(queue, encoder, stamps);
    }

    /// Uploads what of the water is in view. Returns whether anything is.
    pub(super) fn prepare(&mut self, ctx: &GpuContext, waters: &[Water], view: &View) -> bool {
        self.drawn.clear();
        self.seen = [1.0, 1.0, 0.0, 0.0];
        if !waters.is_empty() {
            self.wakes.ready(&ctx.device);
        }
        let more = if self.wakes.any() {
            wakes::HIGHEST
        } else {
            0.0
        };
        let last = std::mem::take(&mut self.last);
        self.last.extend(waters.iter().map(|water| water.waves));
        self.rivers.retain(|known| known.river.strong_count() > 0);
        // Where a lake is deeper than the sea is high, both are there, and the lake counts.
        let around = waters
            .iter()
            .filter(|water| water.is_around_eye(view, more));
        let around = around.max_by(|a, b| {
            let height = |water: &Water| water.at_eye.unwrap_or(f32::NEG_INFINITY);
            height(a).total_cmp(&height(b))
        });
        let is_sea = |water: &Water| matches!(water.shape, WaterShape::Sea(_));
        let sealed = around.is_some_and(|around| !is_sea(around));
        let lakes_first = [false, true].into_iter();
        let ordered = lakes_first.flat_map(|sea| waters.iter().filter(move |w| is_sea(w) == sea));
        for water in ordered {
            let under = around.is_some_and(|around| std::ptr::eq(around, water));
            let surface = water.is_seen(view, more) && !(sealed && is_sea(water));
            if !surface && !under {
                continue;
            }
            let group = self.drawn.len();
            if self.settings.len() == group {
                self.settings
                    .push(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("water"),
                        size: size_of::<PackedWater>() as u64,
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }));
            }
            let (grid, mut packed) = water.pack(view);
            if surface {
                packed.seen = water.on_screen(view, more);
                let [x, y, right, low] = packed.seen;
                let all = &mut self.seen;
                *all = [
                    all[0].min(x),
                    all[1].min(y),
                    all[2].max(right),
                    all[3].max(low),
                ];
            }
            if self.wakes.any() {
                packed.wakes = self.wakes.middles();
                packed.stirred[0] = 1.0;
            }
            let before = phases(&water.waves, &last);
            packed.before.as_flattened_mut()[..WAVES].copy_from_slice(&before);
            let mut now = water.waves.iter().zip(before);
            let moves = now.any(|(wave, before)| wave[2] > 0.0 && wave[3] != before);
            ctx.queue
                .write_buffer(&self.settings[group], 0, bytes_of(&packed));
            let (river, parts) = match &water.shape {
                WaterShape::River(river) => {
                    let parts = river.parts(view, water.highest() + more);
                    (Some(self.upload(ctx, river)), [parts.clone(), parts])
                }
                _ => {
                    let parts = (water.blocks(view, &packed, more).into_iter())
                        .map(|block| block_indices(STEPS[grid], block))
                        .map(|[all, thin]| (all, thin));
                    let (all, thin) = parts.unzip();
                    (None, [all, thin])
                }
            };
            self.drawn.push(Drawn {
                group,
                river,
                grid,
                parts,
                surface,
                under,
                moves: surface && (moves || self.wakes.moves()),
            });
        }
        !self.drawn.is_empty()
    }

    fn upload(&mut self, ctx: &GpuContext, river: &Arc<River>) -> usize {
        let is_same = |known: &Uploaded| std::ptr::eq(known.river.as_ptr(), Arc::as_ptr(river));
        if let Some(at) = self.rivers.iter().position(is_same) {
            return at;
        }
        let indices = river.indices();
        let make = |label, contents: &[u8], usage| {
            // Nothing can be bound that is empty.
            let contents = if contents.is_empty() {
                &[0; 4]
            } else {
                contents
            };
            ctx.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents,
                    usage,
                })
        };
        self.rivers.push(Uploaded {
            river: Arc::downgrade(river),
            points: make(
                "river",
                cast_slice(&river.points),
                wgpu::BufferUsages::VERTEX,
            ),
            indices: make(
                "river",
                cast_slice::<u32, u8>(&indices),
                wgpu::BufferUsages::INDEX,
            ),
        });
        self.rivers.len() - 1
    }

    /// Whether the eye may be below the surface.
    pub(super) fn is_around_eye(&self) -> bool {
        self.drawn.iter().any(|drawn| drawn.under)
    }

    /// Makes pipelines that leave out what this frame does not need. Returns whether it goes on with
    /// slower ones until they are done.
    pub(super) fn fit(
        &mut self,
        (device, layouts): (&wgpu::Device, &Layouts),
        light: wgpu::TextureFormat,
        kind: Kind,
        wait: bool,
    ) -> bool {
        if self.drawn.is_empty() {
            return false;
        }
        if let Some((what, thread)) = self
            .making
            .take_if(|(_, thread)| wait || thread.is_finished())
            && let Ok(made) = thread.join()
        {
            self.pipelines.push((what, made));
        }
        let has = |all: &[(Kind, WaterPipelines)], wanted| all.iter().any(|(k, _)| *k == wanted);
        if has(&self.pipelines, kind) {
            return false;
        }
        if wait {
            let made = WaterPipelines::new(device, layouts, light, kind);
            self.pipelines.push((kind, made));
            return false;
        }
        let whole = (kind.0, 0);
        if !has(&self.pipelines, whole) {
            let made = WaterPipelines::new(device, layouts, light, whole);
            self.pipelines.push((whole, made));
        }
        if self.making.is_none() && kind != whole {
            let (device, layouts) = (device.clone(), layouts.clone());
            let work = move || WaterPipelines::new(&device, &layouts, light, kind);
            // Without a thread the general ones go on.
            let thread = threads::spawn_beside("pipelines", work);
            self.making = thread.ok().map(|thread| (kind, thread));
        }
        kind != whole
    }

    fn pipelines(&self, kind: Kind) -> Option<&WaterPipelines> {
        let with = |wanted| self.pipelines.iter().find(|(k, _)| *k == wanted);
        with(kind)
            .or_else(|| with((kind.0, 0)))
            .map(|(_, made)| made)
    }

    fn group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        drawn: &Drawn,
        seen: [&wgpu::TextureView; 2],
    ) -> wgpu::BindGroup {
        let mut all = vec![self.settings[drawn.group].as_entire_binding()];
        all.extend(seen.map(wgpu::BindingResource::TextureView));
        if let Some((wakes, repeated)) = self.wakes.seen() {
            all.extend(wakes.map(wgpu::BindingResource::TextureView));
            all.push(wgpu::BindingResource::Sampler(repeated));
        }
        bind(device, "water", layout, &all)
    }

    /// Finds what stands around in the mirror of the surfaces, and lays them over the solid scene.
    /// Returns how many are drawn.
    pub(super) fn lay<'t>(
        &mut self,
        (device, layouts): (&wgpu::Device, &Layouts),
        encoder: &mut wgpu::CommandEncoder,
        basin: &Basin<'_>,
        kind: Kind,
        times: impl Fn() -> Option<wgpu::RenderPassTimestampWrites<'t>>,
    ) -> u32 {
        if self.grids.is_empty() {
            let make = |steps| {
                let mut indices = grid_indices(steps, 1);
                indices.extend(grid_indices(steps, THIN));
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("water"),
                    contents: cast_slice(&indices),
                    usage: wgpu::BufferUsages::INDEX,
                })
            };
            self.grids = STEPS.map(make).into();
        }
        let mirrors = kind.1 & without::MIRRORS == 0;
        let size = basin.distance.texture().size();
        let size = (size.width, size.height);
        if !mirrors {
            self.stands = None;
        } else if self.stands.as_ref().is_none_or(|s| s.size != size) {
            self.stands = Some(Stands::new(device, size));
        }
        self.nothing
            .get_or_insert_with(|| Stands::new(device, (1, 1)));
        let (Some(pipelines), Some(nothing)) = (self.pipelines(kind), &self.nothing) else {
            return 0;
        };
        let mut draws = 0;
        if let Some(stands) = &self.stands {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("water mirrors"),
                color_attachments: &[Some(color_target(
                    &stands.color,
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                ))],
                depth_stencil_attachment: Some(depth_target(&stands.depth, Some(0.0), false)),
                timestamp_writes: times(),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, basin.frame, &[]);
            pass.set_bind_group(1, basin.world, &[]);
            // Nothing can be read while it is drawn into.
            let seen = [basin.distance, &nothing.color];
            draws += self.surfaces(
                (device, layouts),
                &mut pass,
                seen,
                &pipelines.stands,
                |drawn| &drawn.parts[1],
            );
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("water"),
            color_attachments: &[Some(color_target(basin.color, wgpu::LoadOp::Load))],
            depth_stencil_attachment: Some(depth_target(basin.depth, None, true)),
            timestamp_writes: times(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, basin.frame, &[]);
        pass.set_bind_group(1, basin.world, &[]);
        let stands = self.stands.as_ref().unwrap_or(nothing);
        let seen = [basin.distance, &stands.color];
        draws
            + self.surfaces(
                (device, layouts),
                &mut pass,
                seen,
                &pipelines.surface,
                |drawn| &drawn.parts[0],
            )
    }

    /// The pixels of a picture that may be seen through a surface: the left and upper one, and how many.
    pub(super) fn seen(&self, (width, height): (u32, u32)) -> Option<[u32; 4]> {
        let [x, y, right, low] = self.seen;
        if right <= x || low <= y {
            return None;
        }
        // The samples of pictures that add up are up to half a pixel away.
        let [from, to] = [[x, y], [right, low]].map(|[x, y]| [x * width as f32, y * height as f32]);
        let from = from.map(|v| (v.floor() as u32).saturating_sub(2));
        let to = [(to[0], width), (to[1], height)].map(|(v, most)| (v.ceil() as u32 + 2).min(most));
        Some([from[0], from[1], to[0] - from[0], to[1] - from[1]])
    }

    /// Whether some surface has gone on since the last picture.
    pub(super) fn moves(&self) -> bool {
        self.drawn.iter().any(|drawn| drawn.moves)
    }

    /// Says for each pixel of water that moves where it was in the last picture.
    pub(super) fn draw_moved(
        &self,
        gpu: (&wgpu::Device, &Layouts),
        pass: &mut wgpu::RenderPass<'_>,
        basin: &Basin<'_>,
        kind: Kind,
    ) -> u32 {
        let pipelines = self.pipelines(kind).and_then(|made| made.moved.as_ref());
        let (Some(pipelines), Some(nothing)) = (pipelines, &self.nothing) else {
            return 0;
        };
        pass.set_bind_group(1, basin.world, &[]);
        let seen = [basin.distance, &nothing.color];
        self.surfaces(gpu, pass, seen, pipelines, |drawn| match drawn.moves {
            true => &drawn.parts[0],
            false => &[],
        })
    }

    fn surfaces(
        &self,
        (device, layouts): (&wgpu::Device, &Layouts),
        pass: &mut wgpu::RenderPass<'_>,
        seen: [&wgpu::TextureView; 2],
        [wide, narrow]: &[wgpu::RenderPipeline; 2],
        parts: impl Fn(&Drawn) -> &[Range<u32>],
    ) -> u32 {
        let mut draws = 0;
        let with_parts = self.drawn.iter().map(|drawn| (drawn, parts(drawn)));
        for (drawn, parts) in with_parts.filter(|(d, parts)| d.surface && !parts.is_empty()) {
            pass.set_bind_group(2, &self.group(device, &layouts.water, drawn, seen), &[]);
            draws += parts.len() as u32;
            if let Some(river) = drawn.river.map(|at| &self.rivers[at]) {
                pass.set_pipeline(narrow);
                pass.set_vertex_buffer(0, river.points.slice(..));
                pass.set_index_buffer(river.indices.slice(..), wgpu::IndexFormat::Uint32);
            } else if let Some(grid) = self.grids.get(drawn.grid) {
                pass.set_pipeline(wide);
                pass.set_index_buffer(grid.slice(..), wgpu::IndexFormat::Uint32);
            }
            for part in parts {
                pass.draw_indexed(part.clone(), 0, 0..1);
            }
        }
        draws
    }

    /// Puts the water around the eye between it and everything else.
    pub(super) fn dim(
        &self,
        (device, layouts): (&wgpu::Device, &Layouts),
        encoder: &mut wgpu::CommandEncoder,
        basin: &Basin<'_>,
        kind: Kind,
        times: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> u32 {
        let around = self.drawn.iter().find(|drawn| drawn.under);
        let (Some(drawn), Some(pipelines), Some(nothing)) =
            (around, self.pipelines(kind), &self.nothing)
        else {
            return 0;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("under water"),
            color_attachments: &[Some(color_target(basin.color, wgpu::LoadOp::Load))],
            depth_stencil_attachment: None,
            timestamp_writes: times,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let own = self.group(
            device,
            &layouts.under[kind.0 as usize],
            drawn,
            [basin.depth, &nothing.color],
        );
        pass.set_bind_group(0, basin.frame, &[]);
        pass.set_bind_group(1, basin.world, &[]);
        pass.set_bind_group(2, &own, &[]);
        pass.set_pipeline(&pipelines.under);
        pass.draw(0..3, 0..1);
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shader_has_the_same_layout() {
        let source = super::super::pipelines::source(Sampling::Four, "water");
        let module = wgpu::naga::front::wgsl::parse_str(&source).expect("water");
        let span = module.types.iter().find_map(|(_, t)| match &t.inner {
            wgpu::naga::TypeInner::Struct { span, .. } if t.name.as_deref() == Some("Water") => {
                Some(*span as usize)
            }
            _ => None,
        });
        assert_eq!(span, Some(size_of::<PackedWater>()));
    }

    #[test]
    fn grids_reach_the_sides_and_begin_below_the_eye() {
        for (first, reach) in [(0.25, 80_000.0), (0.25, 30.0), (3.0, 500.0), (0.25, 5.0)] {
            let (at, rate) = grid(first, reach);
            let (steps, rate) = (f64::from(STEPS[at]), f64::from(rate));
            let ends = f64::from(first) * (rate * steps).exp_m1() / rate.exp_m1();
            let reach = f64::from(reach).max(f64::from(first) * steps);
            assert!(ends >= reach * 0.999, "{first} {reach}: {ends}");
            assert!(ends < reach * 1.02, "{first} {reach}: {ends}");
        }
        assert_eq!(grid(0.25, 30.0).0, 0, "a pond is one of the small ones");
        assert_eq!(grid(0.25, 80_000.0).0, 2);
    }

    /// Whether they are the same grid, with all cells or with a quarter of them.
    #[test]
    fn blocks_of_a_grid_have_each_cell_once() {
        for steps in STEPS {
            let row = steps * 2 + 1;
            let mut indices = grid_indices(steps, 1);
            assert_eq!(indices.len() as u32, steps * steps * 24);
            indices.extend(grid_indices(steps, THIN));
            for (part, wide) in [(0, 1), (1, THIN)] {
                let mut covered = vec![0; (row * row) as usize];
                for block in 0..BLOCKS * BLOCKS {
                    let range = block_indices(steps, block)[part].clone();
                    let own = &indices[range.start as usize..range.end as usize];
                    for cell in own.chunks(6) {
                        let (x, z) = (cell[0] % row, cell[0] / row);
                        let size = steps * 2 / BLOCKS;
                        assert_eq!((x / size, z / size), (block % BLOCKS, block / BLOCKS));
                        assert_eq!(cell[5], cell[0] + wide * (row + 1));
                        for step in 0..wide * wide {
                            covered[(cell[0] + step % wide + step / wide * row) as usize] += 1;
                        }
                    }
                }
                let inner = |at: usize| (at as u32 % row) < row - 1 && (at as u32 / row) < row - 1;
                for (at, count) in covered.into_iter().enumerate() {
                    assert_eq!(count, u32::from(inner(at)), "{steps} {wide} {at}");
                }
            }
        }
    }

    /// What is in view is in one of the blocks that are drawn, and most of what is not is left out.
    #[test]
    fn only_blocks_in_view_are_drawn() {
        let shapes = [
            WaterShape::Sea(0.5),
            WaterShape::Lake {
                middle: [6.0, 0.5, -9.0],
                right: [0.8, 0.6],
                half: [30.0, 12.0],
            },
        ];
        for shape in shapes {
            let water = Water {
                shape,
                waves: [[0.6, 0.3, 0.1, 1.0]; WAVES],
                time: 0.0,
                flow: [0.0; 2],
                color: [0.1; 3],
                clear: 3.0,
                foam: 0.0,
                at_eye: None,
            };
            let mut drawn = Vec::new();
            for turn in 0..12 {
                let (z, x) = (turn as f32 * 0.55).sin_cos();
                let eye = [x * 7.0, 2.5, z * 5.0];
                let to = [eye[0] + x, 2.5 - 0.1 * (turn % 4) as f32, eye[2] + z];
                let view = View::new(&crate::scene::Camera::look_at(eye, to, 1.0), 1.78);
                let (grid, packed) = water.pack(&view);
                let blocks = water.blocks(&view, &packed, 0.0);
                drawn.push(blocks.len());
                let [below_x, below_z, grows, steps] = packed.grid;
                let side = STEPS[grid] * 2;
                let line = |n: u32| {
                    let n = n as f32 - steps;
                    let first = packed.look[3] / grows.exp_m1();
                    n.signum() * first * (grows * n.abs()).exp_m1()
                };
                for cell in 0..side * side {
                    let (i, k) = (cell % side, cell / side);
                    let block = |v: u32| v * BLOCKS / side;
                    if blocks.contains(&(block(k) * BLOCKS + block(i))) {
                        continue;
                    }
                    let across =
                        |i: u32| (below_x + line(i)).clamp(-packed.side[2], packed.side[2]);
                    let along = |k: u32| (below_z + line(k)).clamp(-packed.side[3], packed.side[3]);
                    let (x, z) = ([across(i), across(i + 1)], [along(k), along(k + 1)]);
                    if x[0] == x[1] || z[0] == z[1] {
                        // Beyond a side, where cells have no size.
                        continue;
                    }
                    for (x, z) in [(x[0], z[0]), (x[1], z[0]), (x[0], z[1]), (x[1], z[1])] {
                        let flat = [
                            packed.middle[0] + packed.side[0] * x - packed.side[1] * z,
                            packed.middle[2] + packed.side[1] * x + packed.side[0] * z,
                        ];
                        let up = 0.5 + water.swell(flat[0], flat[1]);
                        let rel = sub([flat[0], up, flat[1]], eye);
                        let away = dot(rel, view.forward);
                        let inside = away > view.near
                            && dot(rel, view.right).abs() < away * view.tan[0]
                            && dot(rel, view.up).abs() < away * view.tan[1];
                        assert!(!inside, "{turn}: {i} {k} of {side}");
                    }
                }
            }
            let mean = drawn.iter().sum::<usize>() / drawn.len();
            assert!((4..32).contains(&mean), "{drawn:?}");
        }
    }

    #[test]
    fn a_surface_is_within_its_part_of_the_picture() {
        let water = |shape| Water {
            shape,
            waves: [[0.6, 0.3, 0.1, 1.0]; WAVES],
            time: 0.0,
            flow: [0.0; 2],
            color: [0.1; 3],
            clear: 3.0,
            foam: 0.0,
            at_eye: None,
        };
        let lake = water(WaterShape::Lake {
            middle: [3.0, 1.0, -20.0],
            right: [0.8, 0.6],
            half: [12.0, 6.0],
        });
        let cameras = [
            ([0.0, 6.0, 4.0], [3.0, 1.0, -20.0]),
            ([3.0, 9.0, -20.0], [30.0, 4.0, -40.0]),
            ([40.0, 3.0, -20.0], [0.0, 5.0, 0.0]),
        ];
        for (eye, to) in cameras {
            let view = View::new(&crate::scene::Camera::look_at(eye, to, 1.0), 1.6);
            let [left, top, right, low] = lake.on_screen(&view, 0.0);
            for i in 0..=40 {
                for k in 0..=40 {
                    let (x, z) = (i as f32 * 0.6 - 12.0, k as f32 * 0.3 - 6.0);
                    let (x, z) = (3.0 + 0.8 * x - 0.6 * z, -20.0 + 0.6 * x + 0.8 * z);
                    let rel = sub([x, 1.0 + lake.swell(x, z), z], eye);
                    let away = dot(rel, view.forward);
                    if away < view.near {
                        continue;
                    }
                    let across = 0.5 + 0.5 * dot(rel, view.right) / (away * view.tan[0]);
                    let down = 0.5 - 0.5 * dot(rel, view.up) / (away * view.tan[1]);
                    if across.clamp(0.0, 1.0) == across && down.clamp(0.0, 1.0) == down {
                        assert!((left..=right).contains(&across), "{across} from {eye:?}");
                        assert!((top..=low).contains(&down), "{down} from {eye:?}");
                    }
                }
            }
        }
        // From above, the sea ends at the horizon.
        let camera = crate::scene::Camera::look_at([0.0, 5.0, 0.0], [0.0, 5.0, -9.0], 1.0);
        let view = View::new(&camera, 1.6);
        let [left, top, right, low] = water(WaterShape::Sea(0.0)).on_screen(&view, 0.0);
        assert_eq!([left, right, low], [0.0, 1.0, 1.0]);
        // It ends after 40 km, a little below the height of the eye.
        assert!((0.5..0.501).contains(&top), "{top}");
    }

    #[test]
    fn a_river_has_a_strip_with_its_slope() {
        let bank = |i: usize| RiverBank {
            at: [0.0, 10.0 - i as f32, i as f32 * -4.0],
            right: [1.0, 0.0],
            half: 3.0,
            along: i as f32 * 4.0,
        };
        let river = River::new(&(0..5).map(bank).collect::<Vec<_>>());
        assert_eq!(river.points.len(), 5 * (ACROSS + 1));
        assert_eq!(river.indices().len(), 4 * ACROSS * 6);
        assert!((river.points[20].falls - 0.25).abs() < 1e-6);
        assert_eq!(river.points[ACROSS].at, [3.0, 10.0, 0.0]);
        assert!(River::new(&[]).indices().is_empty());
    }
}
