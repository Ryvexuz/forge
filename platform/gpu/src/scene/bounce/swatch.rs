//! How triangles look where a ray of a mirror meets them: small pictures of their materials, and how those lie on them.
//! Bounced light does without, as one colour for each triangle says enough there.
use super::super::model::Picture;
use super::super::renderer::{extent, texture};
use super::shape::Small;
use crate::GpuContext;
use bytemuck::{Pod, Zeroable};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Texels along each side of a swatch. A wall whose picture spans three metres has one for every two centimetres.
const SIDE: u32 = 128;
const LEVELS: u32 = SIDE.ilog2() + 1;
/// As many as [`Skin::tile`] has names for.
const MOST: u32 = 65_535;

/// As in glance_hit.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(super) struct Skin {
    /// The place of each corner in the picture, as half floats.
    pub uvs: [u32; 3],
    /// One more than the number of the swatch, or none, and above that [`SMOOTH`] and how much of the picture has to
    /// be there, over 127.
    pub tile: u32,
    /// Which way each corner faces, if it is [`SMOOTH`].
    pub normals: [u32; 3],
    /// Its colour without the picture, as in `Triangle`.
    pub paint: u32,
}

/// The surface bends between the corners of a triangle.
pub(super) const SMOOTH: u32 = 1 << 16;
const HOLES: u32 = 17;

impl Skin {
    /// `least` is how much of the picture has to be there, or nothing without holes.
    pub(super) fn named(tile: Option<u32>, smooth: bool, least: f32) -> u32 {
        let tile = tile.map_or(0, |tile| tile + 1).min(MOST);
        let least = (least.clamp(0.0, 1.0) * 127.0).ceil() as u32;
        tile | (u32::from(smooth) * SMOOTH) | least << HOLES
    }

    /// The same with the colour that whoever places it says.
    pub(super) fn bare(self) -> Self {
        Self {
            tile: self.tile & SMOOTH,
            ..self
        }
    }

    /// The same with the number that the swatch has among all others.
    pub(super) fn among(self, places: &[Option<u32>]) -> Self {
        let own = (self.tile & 0xffff).checked_sub(1);
        let there = own.and_then(|own| *places.get(own as usize)?);
        let (tile, paint) = match there {
            Some(place) => (place + 1, self.paint),
            // The colour of the triangle has to do.
            None => (0, 0),
        };
        Self {
            tile: self.tile & !0xffff | tile,
            paint,
            ..self
        }
    }
}

/// A picture of a material with few pixels, and all smaller ones after it.
#[derive(Debug)]
pub(super) struct Swatch {
    texels: Vec<u8>,
}

fn encoded(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let v = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (v * 255.0 + 0.5) as u8
}

impl Swatch {
    pub(super) fn new(picture: &Picture) -> Self {
        let small = Small::of_side(picture, SIDE as usize);
        let side = SIDE as usize;
        // A picture with fewer pixels has them more than once.
        let mut level: Vec<[f32; 4]> = (0..side * side)
            .map(|i| {
                small.pixel(
                    (i % side) as f32 / side as f32,
                    (i / side) as f32 / side as f32,
                )
            })
            .collect();
        let mut texels = Vec::with_capacity(side * side * 6);
        let mut across = side;
        loop {
            for [r, g, b, a] in &level {
                let a = (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                texels.extend([encoded(*r), encoded(*g), encoded(*b), a]);
            }
            if across == 1 {
                break;
            }
            let half = across / 2;
            level = (0..half * half)
                .map(|i| {
                    let (x, y) = (i % half * 2, i / half * 2);
                    let four = [[0, 0], [1, 0], [0, 1], [1, 1]]
                        .map(|[a, b]| level[(y + b) * across + x + a]);
                    std::array::from_fn(|k| four.iter().map(|texel| texel[k]).sum::<f32>() * 0.25)
                })
                .collect();
            across = half;
        }
        Self { texels }
    }
}

struct Kept {
    swatch: Arc<Swatch>,
    place: u32,
}

/// The swatches of all shapes that rays run through, in one texture.
pub(super) struct Swatches {
    texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    kept: BTreeMap<usize, Kept>,
    free: Vec<u32>,
    /// Places that have never been taken begin here.
    next: u32,
}

fn stack(device: &wgpu::Device, layers: u32) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        ..texture(
            "swatches",
            extent(SIDE, SIDE, layers),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            LEVELS,
        )
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    (texture, view)
}

impl Swatches {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let (texture, view) = stack(device, 1);
        Self {
            texture,
            view,
            kept: BTreeMap::new(),
            free: Vec::new(),
            next: 0,
        }
    }

    fn write(&self, queue: &wgpu::Queue, kept: &Kept) {
        let mut from = 0;
        for level in 0..LEVELS {
            let side = SIDE >> level;
            let size = (side * side * 4) as usize;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    mip_level: level,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: kept.place,
                    },
                    ..self.texture.as_image_copy()
                },
                &kept.swatch.texels[from..from + size],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(side * 4),
                    rows_per_image: None,
                },
                extent(side, side, 1),
            );
            from += size;
        }
    }

    /// Makes room for so many more. Whether there is a new texture now.
    pub(super) fn reserve(&mut self, ctx: &GpuContext, more: usize) -> bool {
        let need = self.next + (more.saturating_sub(self.free.len())) as u32;
        let have = self.texture.depth_or_array_layers();
        let most = ctx.limits.max_texture_array_layers.min(MOST);
        if need <= have || have == most {
            return false;
        }
        (self.texture, self.view) = stack(&ctx.device, need.next_power_of_two().max(16).min(most));
        for kept in self.kept.values() {
            self.write(&ctx.queue, kept);
        }
        true
    }

    /// Where it is, or `None` when there is no room.
    pub(super) fn place(&mut self, queue: &wgpu::Queue, swatch: &Arc<Swatch>) -> Option<u32> {
        let name = Arc::as_ptr(swatch) as usize;
        if let Some(kept) = self.kept.get(&name) {
            return Some(kept.place);
        }
        let place = self.free.pop().or_else(|| {
            let next = self.next;
            (next < self.texture.depth_or_array_layers()).then(|| {
                self.next += 1;
                next
            })
        })?;
        let kept = Kept {
            swatch: swatch.clone(),
            place,
        };
        self.write(queue, &kept);
        self.kept.insert(name, kept);
        Some(place)
    }

    /// Lets go of those that no shape has any more.
    pub(super) fn tidy(&mut self) {
        let free = &mut self.free;
        self.kept.retain(|_, kept| {
            let used = Arc::strong_count(&kept.swatch) > 1;
            if !used {
                free.push(kept.place);
            }
            used
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swatch_has_all_sizes_of_a_picture() {
        // Red on the left and blue on the right.
        let rgba = (0..8 * 4).flat_map(|i| {
            if i % 8 < 4 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 0]
            }
        });
        let picture = Picture {
            width: 8,
            height: 4,
            rgba: rgba.collect(),
        };
        let swatch = Swatch::new(&picture);
        let texels: usize = (0..LEVELS)
            .map(|level| (SIDE as usize >> level).pow(2))
            .sum();
        assert_eq!(swatch.texels.len(), texels * 4);
        assert_eq!(swatch.texels[..4], [255, 0, 0, 255]);
        let right = (SIDE as usize - 1) * 4;
        assert_eq!(swatch.texels[right..right + 4], [0, 0, 255, 0]);
        // Half of the light of each.
        let last = &swatch.texels[(texels - 1) * 4..];
        assert_eq!(last, [188, 0, 188, 128]);
    }

    #[test]
    fn a_skin_keeps_what_it_says_when_its_swatch_gets_another_number() {
        let own = Skin {
            tile: Skin::named(Some(1), true, 0.5),
            paint: 7,
            ..Skin::default()
        };
        let there = own.among(&[None, Some(900)]);
        assert_eq!(there.tile, Skin::named(Some(900), true, 0.5));
        assert_eq!(there.paint, 7);
        let lost = own.among(&[Some(3), None]);
        assert_eq!(lost.tile, Skin::named(None, true, 0.5));
        assert_eq!(own.tile >> HOLES, 64);
        // One without a picture has its own colour in the triangle.
        assert_eq!(Skin::default().among(&[]), Skin::default());
    }
}
