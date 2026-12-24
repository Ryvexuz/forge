//! Packs blades into square patches that can be culled.
use super::describe::Blade;
use super::renderer::{tint, unorm8x4};
use super::{Vec3, sub};
use std::collections::BTreeMap;
use std::ops::Range;

/// Side of a patch in metres.
const PATCH_M: f32 = 12.0;
/// Blades fade out before this distance.
pub(super) const REACH_M: f32 = 42.0;

/// Root, then unorm8x4 yaw, height, lean and variation, then unorm8x4 colour.
pub(super) type PackedBlade = [u32; 5];

pub(super) struct Patch {
    pub center: Vec3,
    pub radius: f32,
    pub blades: Range<u32>,
}

pub(super) fn pack(blades: &[Blade]) -> (Vec<PackedBlade>, Vec<Patch>) {
    let mut cells: BTreeMap<[i32; 2], Vec<&Blade>> = BTreeMap::new();
    for blade in blades {
        let cell = [blade.root[0], blade.root[2]].map(|v| (v / PATCH_M).floor() as i32);
        cells.entry(cell).or_default().push(blade);
    }
    let mut packed = Vec::with_capacity(blades.len());
    let mut patches = Vec::with_capacity(cells.len());
    for members in cells.values() {
        let first = packed.len() as u32;
        let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for blade in members {
            for k in 0..3 {
                lo[k] = lo[k].min(blade.root[k]);
                hi[k] = hi[k].max(blade.root[k]);
            }
            let turn = (blade.yaw / std::f32::consts::TAU).rem_euclid(1.0);
            // Anything that differs between neighbours will do to stagger where blades fade.
            let variation = (blade.root[0] * 7.13 + blade.root[2] * 3.71).rem_euclid(1.0);
            let [x, y, z] = blade.root.map(f32::to_bits);
            packed.push([
                x,
                y,
                z,
                unorm8x4([turn, blade.height, 0.5 + 0.5 * blade.lean, variation]),
                tint(blade.color, 1.0),
            ]);
        }
        let span = sub(hi, lo);
        patches.push(Patch {
            center: std::array::from_fn(|k| 0.5 * (lo[k] + hi[k])),
            // Tall blades reach past their roots.
            radius: 0.5 * super::dot(span, span).sqrt() + 1.2,
            blades: first..packed.len() as u32,
        });
    }
    (packed, patches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_blade_lands_in_one_patch_that_encloses_it() {
        let blades: Vec<Blade> = (0..500)
            .map(|i| Blade {
                root: [
                    (i * 37 % 100) as f32 - 50.0,
                    (i % 7) as f32,
                    (i * 61 % 90) as f32 - 45.0,
                ],
                yaw: i as f32,
                height: 0.3,
                lean: 0.0,
                color: [0.2, 0.3, 0.1],
            })
            .collect();
        let (packed, patches) = pack(&blades);
        assert_eq!(packed.len(), blades.len());
        let mut next = 0;
        for patch in &patches {
            assert_eq!(patch.blades.start, next);
            next = patch.blades.end;
            for blade in &packed[patch.blades.start as usize..next as usize] {
                let p: Vec3 = std::array::from_fn(|k| f32::from_bits(blade[k]));
                let d = sub(p, patch.center);
                assert!(super::super::dot(d, d).sqrt() <= patch.radius);
            }
        }
        assert_eq!(next as usize, blades.len());
    }
}
