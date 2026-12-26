//! Blades of grass, packed for the card in patches that can be culled.
use super::describe::Blade;
use super::light::View;
use super::plants::next_id;
use super::renderer::{tint, unorm8x4};
use super::texture::half;
use super::{Vec3, dot, sub};
use crate::GpuContext;
use std::collections::BTreeMap;
use wgpu::util::DeviceExt;

/// Side of a patch in metres.
const PATCH_M: f32 = 12.0;
/// How far one sees the grass of a [`super::World`].
const REACH_M: f32 = 42.0;
/// The first blades vanish at this share of the reach. scene.wgsl has the same number.
const THINS: f32 = 0.38;
/// Frames that the blades of a patch stay on the card while nobody sees them.
const IDLE: u32 = 240;

/// Root, then unorm8x4 yaw, sway, lean and luck, then unorm8x4 colour, then reach and height in half
/// floats.
pub(super) type PackedBlade = [u32; 6];

/// Blades of grass that stand close together. A frame draws those in reach and in view.
#[derive(Debug)]
pub struct Meadow {
    id: u64,
    /// Those that are seen from farthest away come first.
    blades: Vec<PackedBlade>,
    center: Vec3,
    radius: f32,
    reach: f32,
}

impl Meadow {
    /// Nothing of it is seen beyond `reach` metres from the eye. `sway` is how far wind bends it, up
    /// to one.
    pub fn new(blades: &[Blade], reach: f32, sway: f32) -> Result<Self, String> {
        if !(reach > 0.0 && reach.is_finite() && sway.is_finite()) {
            return Err(format!("grass that reaches {reach} m and sways by {sway}"));
        }
        let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        let mut tallest = 0.0_f32;
        let mut packed = Vec::with_capacity(blades.len());
        for blade in blades {
            let numbers = blade.root.iter().chain(&blade.color);
            let numbers = numbers.chain([&blade.yaw, &blade.height, &blade.lean]);
            if !numbers.clone().all(|v| v.is_finite()) {
                return Err("a blade of grass with a number that is not finite".into());
            }
            for k in 0..3 {
                lo[k] = lo[k].min(blade.root[k]);
                hi[k] = hi[k].max(blade.root[k]);
            }
            tallest = tallest.max(blade.height);
            let turn = (blade.yaw / std::f32::consts::TAU).rem_euclid(1.0);
            // Anything that differs between neighbours will do to stagger where blades fade.
            let luck = (blade.root[0] * 7.13 + blade.root[2] * 3.71 + turn * 7.31).rem_euclid(1.0);
            let [x, y, z] = blade.root.map(f32::to_bits);
            packed.push([
                x,
                y,
                z,
                unorm8x4([turn, sway, 0.5 + 0.5 * blade.lean, luck]),
                tint(blade.color, 1.0),
                u32::from(half(reach)) | u32::from(half(blade.height)) << 16,
            ]);
        }
        packed.sort_by_key(|blade| std::cmp::Reverse(luck_of(blade)));
        let span = sub(hi, lo);
        let empty = packed.is_empty();
        Ok(Self {
            id: next_id(),
            blades: packed,
            center: if empty {
                [0.0; 3]
            } else {
                std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]))
            },
            // Blades reach past their roots.
            radius: if empty {
                0.0
            } else {
                0.5 * dot(span, span).sqrt() + tallest * 1.2
            },
            reach,
        })
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.blades.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.blades.is_empty()
    }

    /// How many of its blades, from the first, somebody there may see.
    fn seen_by(&self, view: &View) -> u32 {
        if self.is_empty() || !view.sees(self.center, self.radius) {
            return 0;
        }
        let away = view.looks_away(self.center);
        let nearest = if view.parallel {
            away
        } else {
            away - self.radius
        };
        let least = (nearest / self.reach - THINS) / (1.0 - THINS) * 255.0;
        self.blades
            .partition_point(|blade| f32::from(luck_of(blade)) >= least) as u32
    }
}

const fn luck_of(blade: &PackedBlade) -> u8 {
    (blade[3] >> 24) as u8
}

/// The grass of a whole world.
pub(super) fn meadows(blades: &[Blade]) -> Result<Vec<Meadow>, String> {
    let mut cells: BTreeMap<[i32; 2], Vec<Blade>> = BTreeMap::new();
    for blade in blades {
        let cell = [blade.root[0], blade.root[2]].map(|v| (v / PATCH_M).floor() as i32);
        cells.entry(cell).or_default().push(*blade);
    }
    let cells = cells.values();
    cells
        .map(|blades| Meadow::new(blades, REACH_M, 1.0))
        .collect()
}

/// The blades that are on the card.
#[derive(Default)]
pub(super) struct Grass(BTreeMap<u64, (wgpu::Buffer, u32)>);

impl Grass {
    /// Finds what is in view of all patches, and how many blades of each. Sends those that the card
    /// does not have yet.
    pub(super) fn gather<'a>(
        &mut self,
        ctx: &GpuContext,
        view: &View,
        percent: u32,
        all: impl Iterator<Item = &'a Meadow>,
    ) -> Vec<(wgpu::Buffer, u32)> {
        self.0.retain(|_, (_, idle)| {
            *idle += 1;
            *idle < IDLE
        });
        let mut out = Vec::new();
        for meadow in all {
            // The ones that go first are spread evenly, as with distance.
            let most = meadow.len() as u64 * u64::from(percent) / 100;
            let count = u64::from(meadow.seen_by(view)).min(most) as u32;
            if count == 0 {
                continue;
            }
            let (buffer, idle) = self.0.entry(meadow.id).or_insert_with(|| {
                let buffer = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("grass"),
                        contents: bytemuck::cast_slice(&meadow.blades),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                (buffer, 0)
            });
            *idle = 0;
            let away = view.looks_away(meadow.center);
            out.push((away, buffer.clone(), count));
        }
        // Near ones hide what is behind them.
        out.sort_by(|(a, ..), (b, ..)| a.total_cmp(b));
        out.into_iter()
            .map(|(_, buffer, count)| (buffer, count))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blades() -> Vec<Blade> {
        let blade = |i: i32| Blade {
            root: [
                (i * 37 % 100) as f32 - 50.0,
                (i % 7) as f32,
                (i * 61 % 90) as f32 - 45.0,
            ],
            yaw: i as f32,
            height: 0.3,
            lean: 0.0,
            color: [0.2, 0.3, 0.1],
        };
        (0..500).map(blade).collect()
    }

    #[test]
    fn every_blade_lands_in_one_patch_that_encloses_it() {
        let meadows = meadows(&blades()).unwrap();
        assert_eq!(meadows.iter().map(Meadow::len).sum::<usize>(), 500);
        for meadow in &meadows {
            for blade in &meadow.blades {
                let p: Vec3 = std::array::from_fn(|k| f32::from_bits(blade[k]));
                let d = sub(p, meadow.center);
                assert!(dot(d, d).sqrt() <= meadow.radius);
            }
        }
    }

    #[test]
    fn only_blades_that_nobody_can_see_are_left_out() {
        let meadow = Meadow::new(&blades(), 200.0, 1.0).unwrap();
        for eye in [0.0_f32, 90.0, 150.0, 230.0, 400.0] {
            let camera = super::super::Camera {
                eye: [eye, 3.0, 0.0],
                forward: [-1.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y: 1.0,
                near: 0.1,
                parallel: None,
            };
            let view = View::new(&camera, 1.5);
            let drawn = meadow.seen_by(&view) as usize;
            for (i, blade) in meadow.blades.iter().enumerate() {
                let root: Vec3 = std::array::from_fn(|k| f32::from_bits(blade[k]));
                let luck = f32::from(luck_of(blade)) / 255.0;
                let reach = 200.0 * (THINS + (1.0 - THINS) * luck);
                if view.sees(root, 0.3) && view.looks_away(root) < reach {
                    assert!(i < drawn, "blade {i} of {drawn} from {eye} m");
                }
            }
        }
    }
}
