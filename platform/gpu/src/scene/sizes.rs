//! Which sizes of a picture are on the graphics card. A picture of a model comes with its small
//! sizes. The larger ones follow once the eye is so close that they would be seen, and go again
//! when it is far away or when there is no room for them.

use super::levels::Sight;
use super::light::View;
use super::model::{Ktx2, Model, moved, stretch, turned_box};
use super::plants::Stand;
use super::{Placed, Vec3, cross, dot, sub};
use picture_blocks::{Packed, Store, Sum};
use scene::gltf::GlbTextureInfo;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Every picture has all sizes up to this one, in pixels along its longest side.
const LEAST: u32 = 256;
/// Frames from one look at what is needed to the next.
pub(super) const TURNS: u32 = 8;
/// Looks after which a picture that was larger than needed all the time gets smaller. That is some
/// ten seconds.
const PATIENCE: u32 = 75;
/// Pictures that are on their way from the disk at a time.
const ON_THE_WAY: u32 = 8;
/// Nothing is looked at from closer than this, in metres.
const CLOSEST: f32 = 0.05;
/// Triangles that a patch of a model should have at least.
const TRIANGLES: usize = 256;
/// Patches along the longest side of a model at most.
const PATCHES: usize = 24;
/// The part of a patch that may be a little too coarse, where the picture is stretched the most.
const STRETCHED: f32 = 0.1;

/// How much of a picture there is along a metre of a surface: for both sets of coordinates, how fast
/// each of the two numbers changes.
pub(super) type Rates = [[f32; 2]; 2];

const NONE: Rates = [[f32::INFINITY; 2]; 2];

fn least(a: Rates, b: Rates) -> Rates {
    std::array::from_fn(|set| std::array::from_fn(|axis| a[set][axis].min(b[set][axis])))
}

/// Neighbouring triangles with one material.
struct Patch {
    material: usize,
    center: Vec3,
    half: Vec3,
    rates: Rates,
}

/// How finely the pictures lie on a model.
#[derive(Default)]
pub(super) struct Laid {
    patches: Vec<Patch>,
    /// Parts that bend, whose places are only known in each frame.
    bent: Vec<(usize, Rates)>,
}

/// The area of triangles by how fast a coordinate changes on them, in steps of the square root of 2.
#[derive(Clone)]
struct Spread([f32; 48]);

impl Spread {
    const LOWEST: f32 = -8.0;

    const fn new() -> Self {
        Self([0.0; 48])
    }

    fn add(&mut self, rate: f32, area: f32) {
        let step = (rate.max(1e-9).log2() - Self::LOWEST) * 2.0;
        self.0[step.clamp(0.0, 47.0) as usize] += area;
    }

    /// Slower than on nearly all of the area.
    fn slowest(&self) -> f32 {
        let few = self.0.iter().sum::<f32>() * STRETCHED;
        let mut area = 0.0;
        let step = self.0.iter().position(|more| {
            area += more;
            area > few
        });
        step.map_or(f32::INFINITY, |step| {
            (step as f32 / 2.0 + Self::LOWEST).exp2()
        })
    }
}

/// What is known of a patch while its triangles are counted.
struct Count {
    low: Vec3,
    high: Vec3,
    spreads: [[Spread; 2]; 2],
}

impl Count {
    const fn new() -> Self {
        const EMPTY: Spread = Spread::new();
        Self {
            low: [f32::INFINITY; 3],
            high: [f32::NEG_INFINITY; 3],
            spreads: [[EMPTY; 2], [EMPTY; 2]],
        }
    }

    fn add(&mut self, corners: [Vec3; 3], coordinates: [[f32; 4]; 3]) {
        for p in corners {
            self.low = std::array::from_fn(|k| self.low[k].min(p[k]));
            self.high = std::array::from_fn(|k| self.high[k].max(p[k]));
        }
        let [a, b] = [sub(corners[1], corners[0]), sub(corners[2], corners[0])];
        let [aa, ab, bb] = [dot(a, a), dot(a, b), dot(b, b)];
        let normal = cross(a, b);
        // Twice the area, squared.
        let square = dot(normal, normal);
        if square <= f32::MIN_POSITIVE {
            return;
        }
        for (at, spread) in self.spreads.as_flattened_mut().iter_mut().enumerate() {
            let [p, q] = [1, 2].map(|i: usize| coordinates[i][at] - coordinates[0][at]);
            let steep = (p * p).mul_add(bb, (q * q).mul_add(aa, -2.0 * p * q * ab));
            spread.add((steep.max(0.0) / square).sqrt(), square.sqrt());
        }
    }

    fn rates(&self) -> Rates {
        std::array::from_fn(|set| std::array::from_fn(|axis| self.spreads[set][axis].slowest()))
    }
}

impl Laid {
    pub(super) fn of(model: &Model) -> Self {
        let mut out = Self::default();
        let (mut low, mut high) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        let mut triangles = 0;
        for part in model.parts.iter().filter(|part| !part.skinned) {
            let shape = &part.geometry;
            let center = moved(&part.transform, shape.center);
            let half = turned_box(&part.transform, shape.half);
            low = std::array::from_fn(|k| low[k].min(center[k] - half[k]));
            high = std::array::from_fn(|k| high[k].max(center[k] + half[k]));
            triangles += shape.indices as usize / 3;
        }
        let longest = (0..3).map(|k| high[k] - low[k]).fold(1e-6, f32::max);
        // Surfaces have about as many patches as a square has.
        let along = (triangles / TRIANGLES).isqrt().clamp(1, PATCHES);
        let mut counts: BTreeMap<(usize, [u8; 3]), Count> = BTreeMap::new();
        for (index, part) in model.parts.iter().enumerate() {
            let shape = &part.geometry;
            let first = shape.first_index as usize;
            let all = &model.indices[first..first + shape.indices as usize];
            let corners = |at: &[u32; 3]| {
                let place = |i: u32| moved(&part.transform, model.positions[i as usize]);
                (at.map(place), at.map(|i| model.looks[i as usize].uv))
            };
            if part.skinned || shape.targets > 0 {
                let mut count = Count::new();
                for at in all.as_chunks::<3>().0 {
                    let (places, coordinates) = corners(at);
                    count.add(places, coordinates);
                }
                out.bent.push((index, count.rates()));
                continue;
            }
            for at in all.as_chunks::<3>().0 {
                let (places, coordinates) = corners(at);
                let cell = std::array::from_fn(|k| {
                    let middle = (places[0][k] + places[1][k] + places[2][k]) / 3.0;
                    let share = (middle - low[k]) / longest * along as f32;
                    (share as usize).min(along - 1) as u8
                });
                let count = counts.entry((part.material, cell));
                let count = count.or_insert_with(Count::new);
                count.add(places, coordinates);
            }
        }
        let patches = counts.into_iter().map(|((material, _), count)| Patch {
            material,
            center: std::array::from_fn(|k| (count.low[k] + count.high[k]) * 0.5),
            half: std::array::from_fn(|k| (count.high[k] - count.low[k]) * 0.5),
            rates: count.rates(),
        });
        out.patches = patches.collect();
        out
    }
}

/// From where pictures are looked at.
pub(super) struct Gaze<'a> {
    view: &'a View,
    /// Pixels that a metre has one metre away.
    pixels: f32,
}

impl<'a> Gaze<'a> {
    /// `height` is that of the picture in pixels.
    pub(super) fn new(view: &'a View, height: f32) -> Self {
        Self {
            view,
            pixels: Sight::pixels(view, height),
        }
    }

    /// How many metres a pixel shows of the nearest thing in this box.
    fn pixel(&self, center: Vec3, half: Vec3) -> f32 {
        let away = if self.view.parallel {
            self.view.looks_away(center)
        } else {
            let gap = sub(center, self.view.eye);
            let gap: Vec3 = std::array::from_fn(|k| (gap[k].abs() - half[k]).max(0.0));
            dot(gap, gap).sqrt()
        };
        away.max(CLOSEST) / self.pixels
    }

    /// How much of the pictures a pixel shows, for each material of a model.
    pub(super) fn placed(
        &self,
        laid: &Laid,
        model: &super::models::Shelved,
        p: &Placed,
    ) -> Vec<Rates> {
        let mut out = vec![NONE; model.materials.len()];
        let scale = stretch(&p.transform).max(1e-9);
        let mut see = |material: usize, rates: Rates, pixel: f32| {
            let seen = rates.map(|set| set.map(|rate| rate * pixel / scale));
            out[material] = least(out[material], seen);
        };
        for patch in &laid.patches {
            let center = moved(&p.transform, patch.center);
            let half = turned_box(&p.transform, patch.half);
            see(patch.material, patch.rates, self.pixel(center, half));
        }
        let joints = if p.joints.is_empty() {
            &model.rest
        } else {
            p.joints
        };
        for &(index, rates) in &laid.bent {
            let part = &model.parts[index];
            let weights = super::models::weights_of(part, p.weights);
            let nearest = (part.spheres_at(joints, weights).into_iter())
                .map(|(center, radius)| {
                    self.pixel(moved(&p.transform, center), [radius * scale; 3])
                })
                .fold(f32::INFINITY, f32::min);
            see(part.material, rates, nearest);
        }
        out
    }

    /// The same for all copies in a patch of plants.
    pub(super) fn stands(&self, laid: &Laid, materials: usize, stand: &Stand) -> Vec<Rates> {
        let mut out = vec![NONE; materials];
        let (center, radius, scale) = stand.patch.around();
        let pixel = self.pixel(center, [radius; 3]);
        for patch in &laid.patches {
            let seen = (patch.rates).map(|set| set.map(|rate| rate * pixel / scale.max(1e-9)));
            out[patch.material] = least(out[patch.material], seen);
        }
        out
    }
}

/// How a material lays a picture on its coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lie {
    set: usize,
    scale: [f32; 2],
}

impl Lie {
    pub(super) fn new(map: &GlbTextureInfo) -> Self {
        let [x, y] = map.transform.scale.map(f32::abs);
        // Turned, each number is a mix of both.
        let straight = map.transform.rotation == 0.0;
        Self {
            set: map.tex_coord.min(1) as usize,
            scale: if straight { [x, y] } else { [x.min(y); 2] },
        }
    }
}

/// Where the sizes of a picture are read from.
pub(super) enum Source {
    /// In the store, without so many of the largest.
    Kept(Sum, u32),
    /// In a KTX2 file with blocks that cards can read, no longer than so many pixels.
    File(Arc<Ktx2>, u32),
}

/// A picture of which only some sizes are on the card.
pub(super) struct Sizes {
    source: Source,
    format: wgpu::TextureFormat,
    size: [f32; 2],
    /// The bytes of a picture that lacks this many of its largest sizes.
    bytes: Vec<u64>,
    /// How many of them it lacks now.
    lacks: AtomicU32,
    /// How many it may lack, by all that was seen since the last look.
    may: AtomicU32,
    /// Looks for which it could have lacked more.
    spare: AtomicU32,
    /// Whether others are on their way.
    waits: AtomicBool,
}

impl Sizes {
    /// `None` if there is nothing to save.
    pub(super) fn new(
        source: Source,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        lacks: u32,
    ) -> Option<Self> {
        let block = format.block_copy_size(None).unwrap_or(16);
        let last = lacking(size.0, size.1);
        let count = size.0.max(size.1).max(1).ilog2() + 1;
        let mut bytes = Vec::new();
        for level in (0..count).rev() {
            let [w, h] = [size.0, size.1].map(|side| u64::from((side >> level).max(1).div_ceil(4)));
            let smaller = bytes.last().copied().unwrap_or(0);
            bytes.push(smaller + w * h * u64::from(block));
        }
        bytes.reverse();
        bytes.truncate(last as usize + 1);
        (last > 0).then(|| Self {
            source,
            format,
            size: [size.0 as f32, size.1 as f32],
            bytes,
            lacks: AtomicU32::new(lacks),
            may: AtomicU32::new(u32::MAX),
            spare: AtomicU32::new(0),
            waits: AtomicBool::new(false),
        })
    }

    fn last(&self) -> u32 {
        self.bytes.len() as u32 - 1
    }

    fn bytes(&self, lacks: u32) -> u64 {
        self.bytes[lacks.min(self.last()) as usize]
    }

    pub(super) const fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub(super) fn lacks(&self) -> u32 {
        self.lacks.load(Ordering::Relaxed)
    }

    /// Bytes on the card.
    pub(super) fn now(&self) -> u64 {
        self.bytes(self.lacks())
    }

    /// Notes that a pixel shows so much of it.
    pub(super) fn see(&self, rates: &Rates, lie: Lie) {
        let texels = |axis: usize| rates[lie.set][axis] * lie.scale[axis] * self.size[axis];
        let texels = texels(0).min(texels(1));
        // What is nowhere to be seen may lack as much as there is.
        let may = if texels.is_finite() {
            texels.max(1.0).log2() as u32
        } else {
            u32::MAX
        };
        self.may.fetch_min(may, Ordering::Relaxed);
    }

    /// Notes what is on the card now.
    pub(super) fn arrived(&self, lacks: u32) {
        self.lacks.store(lacks, Ordering::Relaxed);
        self.spare.store(0, Ordering::Relaxed);
        self.waits.store(false, Ordering::Relaxed);
    }

    /// Reads it without so many of its largest sizes.
    pub(super) fn read(&self, store: &Arc<Store>, lacks: u32) -> Option<picture_blocks::Ready> {
        match &self.source {
            Source::Kept(sum, skipped) => {
                let (packed, _) = store.part(*sum, |_, _| skipped + lacks)?;
                packed.ready()
            }
            Source::File(image, most) => {
                let longest = (self.size[0].max(self.size[1]) as u32).min(*most);
                image.file.ready((longest >> lacks).max(1)).ok()?
            }
        }
    }
}

/// How many of its largest sizes a picture lacks at first.
pub(super) fn lacking(width: u32, height: u32) -> u32 {
    let mut lacks = 0;
    let at = |lacks: u32| (width >> lacks, height >> lacks);
    while at(lacks).0.max(at(lacks).1) > LEAST {
        let (w, h) = at(lacks + 1);
        if !picture_blocks::fits(w, h) {
            break;
        }
        lacks += 1;
    }
    lacks
}

/// A change that is worth making: which picture, and how many sizes it is to lack.
pub(super) type Change<T> = (T, u32);

/// Looks at what is needed, and says what to fetch so that all of it takes no more than `budget`
/// bytes. `going` is how many are on their way.
pub(super) fn balance<T: Clone>(
    all: &[T],
    of: impl Fn(&T) -> Option<&Sizes>,
    budget: u64,
    going: u32,
) -> Vec<Change<T>> {
    let known: Vec<(&T, &Sizes, u32)> = (all.iter())
        .filter_map(|one| {
            let sizes = of(one)?;
            let may = sizes.may.swap(u32::MAX, Ordering::Relaxed);
            Some((one, sizes, may.min(sizes.last())))
        })
        .collect();
    let taken = |less: u32| -> u64 {
        let all = known.iter();
        all.map(|(_, sizes, may)| sizes.bytes(may.saturating_add(less)))
            .sum()
    };
    // If not all of it fits, everything is a little coarser.
    let less = (0..16).find(|&less| taken(less) <= budget).unwrap_or(16);
    let now: u64 = (known.iter()).map(|(_, sizes, _)| sizes.now()).sum();
    let mut out = Vec::new();
    for (one, sizes, may) in known {
        let (lacks, aim) = (sizes.lacks(), (may + less).min(sizes.last()));
        let spare = if aim > lacks {
            sizes.spare.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            sizes.spare.store(0, Ordering::Relaxed);
            0
        };
        let changes = aim < lacks || aim > lacks && (now > budget || spare > PATIENCE);
        if changes && !sizes.waits.load(Ordering::Relaxed) {
            // Room comes first, and then what is the most too coarse.
            let rank = if aim > lacks { 0 } else { 32 - (lacks - aim) };
            out.push((rank, one, sizes, aim));
        }
    }
    out.sort_by_key(|(rank, ..)| *rank);
    out.truncate(ON_THE_WAY.saturating_sub(going) as usize);
    (out.into_iter())
        .map(|(_, one, sizes, aim)| {
            sizes.waits.store(true, Ordering::Relaxed);
            (one.clone(), aim)
        })
        .collect()
}

/// The first sizes of a picture in the store, and how long it is as a whole.
pub(super) fn first(
    store: &Arc<Store>,
    sum: Sum,
    skipped: u32,
) -> Option<(Packed, (u32, u32), u32)> {
    let less = |w: u32, h: u32| {
        let whole = ((w >> skipped).max(1), (h >> skipped).max(1));
        skipped + lacking(whole.0, whole.1)
    };
    let (packed, (w, h)) = store.part(sum, less)?;
    let size = ((w >> skipped).max(1), (h >> skipped).max(1));
    Some((packed, size, lacking(size.0, size.1)))
}
