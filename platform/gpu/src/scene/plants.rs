//! Thousands of copies of a few models: trees, bushes, stones, tufts.
//!
//! Copies come in patches that never change once they are made. For each frame the processor picks
//! those in reach and in view, how fine each has to be, and draws all copies of a model at once.
//! Far away a picture stands in for the model, see [`super::Model::impostor`].
use super::bounce;
use super::describe::is_finite;
use super::impostor::{SIDES, facing, side_for};
use super::keep::{Ball, Patch};
use super::levels::Sight;
use super::light::{Cascade, Tile, View};
use super::model::{IDENTITY, moved, sphere, stretch};
use super::models::{Clothed, Drawn, ModelBatch, Models, Placement, halves};
use super::trodden::Trodden;
use super::{Dress, ModelId, Placed, Rows, Vec3, dot, sub};
use crate::GpuContext;
use std::sync::atomic::{AtomicU64, Ordering};

/// Metres. What is lower than this gives way like grass does.
const LOW: f32 = 1.0;
/// How far it is tilted then, in radians.
const LIES: f32 = 1.35;

/// Where one copy of a model stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StandCopy {
    /// From the model to the world. It may turn, move, and scale by the same factor along all axes.
    /// The origin of the model is its foot, which wind does not move.
    pub place: Rows,
    /// Linear. Multiplies the base colour of all its materials.
    pub tint: Vec3,
    /// How far wind bends it. One suits a tree and zero a stone.
    pub sway: f32,
    /// From zero to one, and different for neighbours. Those with less vanish nearer to the eye, so
    /// that a wood thins with distance instead of ending.
    pub luck: f32,
}

/// Copies of one model that stand close together.
#[derive(Debug)]
pub struct StandPatch {
    id: u64,
    copies: Vec<Copy>,
    center: Vec3,
    radius: f32,
    /// The radius of the largest copy.
    largest: f32,
}

/// One fineness of the model of a [`Stand`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StandLevel {
    pub model: ModelId,
    /// It is drawn for copies that are at least so many pixels high.
    pub from: f32,
}

/// A patch and what it is drawn with.
#[derive(Clone, Copy, Debug)]
pub struct Stand<'a> {
    pub patch: &'a StandPatch,
    /// One or more, the finest first. All have the same size and origin.
    pub levels: &'a [StandLevel],
    /// Made with [`super::Model::impostor`], for copies that are smaller than any of the levels
    /// asks for. Without it the last level is drawn for them.
    pub flat: Option<ModelId>,
    /// Materials made of nodes that all copies wear in place of those of the levels, which have the same materials.
    /// `flat` has to show them already, see [`super::Model::dressed`]. What they blend is left out.
    pub dresses: &'a [Dress<'a>],
    /// Nothing is drawn beyond this many metres from the eye.
    pub reach: f32,
    pub shadows: bool,
}

/// What is known of a copy before anybody looks at it.
#[derive(Debug)]
struct Copy {
    place: Rows,
    center: Vec3,
    radius: f32,
    scale: f32,
    luck: f32,
    /// From the foot to the highest place.
    tall: f32,
    sway: f32,
    tint: [u16; 4],
    color: Vec3,
}

pub(super) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl StandPatch {
    /// `bounds` is what [`super::Model::bounds`] says of the model.
    pub fn new(copies: &[StandCopy], bounds: (Vec3, f32)) -> Result<Self, String> {
        let mut all = Vec::with_capacity(copies.len());
        for copy in copies {
            let numbers = copy.place.as_flattened().iter().chain(&copy.tint);
            if !numbers
                .chain([&copy.sway, &copy.luck])
                .all(|v| v.is_finite())
            {
                return Err("a copy with a number that is not finite".into());
            }
            let scale = stretch(&copy.place);
            if scale < 1e-6 {
                return Err("a copy without size".into());
            }
            let center = moved(&copy.place, bounds.0);
            let radius = bounds.1 * scale;
            all.push(Copy {
                place: copy.place,
                center,
                radius,
                scale,
                luck: copy.luck.clamp(0.0, 1.0),
                tall: (center[1] + radius - copy.place[1][3]).max(0.01),
                sway: copy.sway.max(0.0),
                // It takes no decals.
                tint: halves(copy.tint, 0.0),
                color: copy.tint,
            });
        }
        let (center, _) = sphere(all.iter().map(|copy| copy.center));
        let radius = all.iter().map(|copy| {
            let gap = sub(copy.center, center);
            dot(gap, gap).sqrt() + copy.radius
        });
        Ok(Self {
            id: next_id(),
            radius: radius.fold(0.0, f32::max),
            center,
            largest: all.iter().map(|copy| copy.radius).fold(0.0, f32::max),
            copies: all,
        })
    }

    /// A sphere around all copies, and how large the largest of them is beside the model.
    pub(super) fn around(&self) -> (Vec3, f32, f32) {
        let scales = self.copies.iter().map(|copy| copy.scale);
        (self.center, self.radius, scales.fold(0.0, f32::max))
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.copies.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }
}

impl Copy {
    fn placement(&self, transform: Rows) -> Placement {
        // Where the foot is, seen from where the rows put the origin of a part.
        let below = transform[1][3] - self.place[1][3];
        let wind = if self.sway > 0.0 {
            halves([self.tall, below, self.luck], self.sway)
        } else {
            [0; 4]
        };
        Placement::new(transform, self.tint, wind)
    }

    /// Itself, smaller or as large as it is.
    fn grown(&self, grow: f32) -> Rows {
        self.place
            .map(|[x, y, z, w]| [x * grow, y * grow, z * grow, w])
    }

    /// The same, tilted about its foot when it is small and somebody went over it.
    fn standing(&self, grow: f32, trodden: &Trodden) -> Rows {
        let rows = self.grown(grow);
        let foot = rows.map(|row| row[3]);
        let push = (self.tall < LOW).then(|| trodden.lying_at(foot, self.tall));
        let Some([x, z]) = push.flatten() else {
            return rows;
        };
        let far = x.hypot(z);
        if far < 1e-3 {
            return rows;
        }
        let (x, z) = (x / far, z / far);
        let (sin, cos) = (far * LIES).sin_cos();
        let mut tilted = rows;
        for k in 0..3 {
            let along = rows[0][k] * x + rows[2][k] * z;
            let more = along * (cos - 1.0) + rows[1][k] * sin;
            tilted[0][k] += x * more;
            tilted[1][k] = rows[1][k] * cos - along * sin;
            tilted[2][k] += z * more;
        }
        tilted
    }

    /// The picture that shows it best to somebody in this direction, turned there.
    fn flat(&self, toward: Vec3, grow: f32, pushed: f32) -> (usize, Rows) {
        let inside = 1.0 / self.scale;
        let own = std::array::from_fn(|k| {
            (0..3).map(|r| self.place[r][k] * toward[r]).sum::<f32>() * inside
        });
        let axes = facing(own);
        let rows = std::array::from_fn(|r| {
            let foot = self.place[r][3];
            let at = foot + (self.center[r] - foot) * grow - toward[r] * pushed * self.radius;
            let [x, y, z] =
                axes.map(|axis| (0..3).map(|k| self.place[r][k] * axis[k]).sum::<f32>() * grow);
            [x, y, z, at]
        });
        (side_for(own), rows)
    }
}

/// Parts that sit at the same place in their model.
struct Group {
    /// `None` when that is the origin.
    place: Option<Rows>,
    /// In the list of all parts: what the lit pass draws, and what the others do.
    parts: Vec<u32>,
    solids: Vec<u32>,
}

/// Placements for each shape, before they go to the card, and how far away each is.
#[derive(Default)]
pub(super) struct Heap(Vec<Vec<(f32, Placement)>>);

impl Heap {
    fn put(&mut self, slot: usize, away: f32, placement: Placement) {
        self.0[slot].push((away, placement));
    }

    /// Has near ones hide what is behind them.
    fn sort(&mut self) {
        for copies in &mut self.0 {
            copies.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        }
    }
}

/// A model, and what it wears.
type Look<'a> = (ModelId, &'a [Dress<'a>]);

/// All shapes that the stands of a frame need.
pub(super) struct Shapes<'a> {
    pub list: Vec<Drawn>,
    /// What copies are collected by. A model has one for each of its versions, and a flat one has one
    /// for each side.
    slots: Vec<Vec<Group>>,
    known: Vec<Known<'a>>,
}

/// Where a model is among the slots.
struct Known<'a> {
    look: Look<'a>,
    slot: usize,
    /// Another one for each look that its dresses can have.
    mark: u64,
    /// How far each simpler version of it strays, in its own units. They have the slots after its own.
    strays: Vec<f32>,
}

impl Known<'_> {
    /// The slot of the version that is good enough for a copy. Shadows ask for the same one: what strays further
    /// than what is seen, or less far, throws a shadow on it.
    fn fit(&self, copy: &Copy, sight: &Sight) -> usize {
        let allowed = sight.allows((copy.center, copy.radius));
        let fits = |stray: &f32| stray * copy.scale < allowed;
        self.slot + self.strays.iter().rposition(fits).map_or(0, |i| i + 1)
    }
}

impl<'a> Shapes<'a> {
    pub(super) fn new(models: &mut Models, ctx: &GpuContext, stands: &[Stand<'a>]) -> Self {
        let mut shapes = Self {
            list: Vec::new(),
            slots: Vec::new(),
            known: Vec::new(),
        };
        for stand in stands {
            for level in stand.levels {
                shapes.add(models, ctx, (level.model, stand.dresses), false);
            }
            if let Some(flat) = stand.flat {
                shapes.add(models, ctx, (flat, &[]), true);
            }
        }
        shapes
    }

    fn add(&mut self, models: &mut Models, ctx: &GpuContext, look: Look<'a>, flat: bool) {
        if self.known(look).is_some() {
            return;
        }
        let slot = self.slots.len();
        let strays = models.strays(look.0, look.1);
        self.add_version(models, ctx, (look, None), flat);
        for version in 0..strays.len() {
            self.add_version(models, ctx, (look, Some(version)), false);
        }
        self.known.push(Known {
            look,
            slot,
            mark: models.mark(look.1),
            strays,
        });
    }

    fn add_version(
        &mut self,
        models: &mut Models,
        ctx: &GpuContext,
        ((model, dresses), version): (Look<'a>, Option<usize>),
        flat: bool,
    ) {
        let (mut parts, mut solids) = (Vec::new(), Vec::new());
        let placed = Placed {
            dresses,
            ..Placed::new(model, IDENTITY)
        };
        models.plain_shape(ctx, (&placed, version), &mut parts, &mut solids);
        // What is seen through would have to be sorted among everything else.
        parts.retain(|part: &Drawn| !part.blended && !part.through);
        let mut groups: Vec<Group> = Vec::new();
        for (all, solid) in [(parts, false), (solids, true)] {
            for part in all {
                let at = self.list.len() as u32;
                let place = Some(part.transform()).filter(|rows| *rows != IDENTITY);
                self.list.push(part);
                let known = groups.iter().position(|g| g.place == place && !flat);
                let known = known.unwrap_or_else(|| {
                    groups.push(Group {
                        place,
                        parts: Vec::new(),
                        solids: Vec::new(),
                    });
                    groups.len() - 1
                });
                let group = &mut groups[known];
                let list = if solid {
                    &mut group.solids
                } else {
                    &mut group.parts
                };
                list.push(at);
            }
        }
        if flat {
            let solids = groups.split_off(groups.len() / 2);
            for (mut group, solid) in groups.into_iter().zip(solids) {
                group.solids = solid.solids;
                self.slots.push(vec![group]);
            }
        } else {
            self.slots.push(groups);
        }
    }

    /// `new` got to know all models of its stands.
    fn known(&self, look: Look) -> Option<&Known<'a>> {
        self.known.iter().find(|known| known.look == look)
    }

    /// The simplest level of a stand.
    fn last(&self, stand: &Stand) -> Option<&Known<'a>> {
        let last = stand.levels.last()?;
        self.known((last.model, stand.dresses))
    }

    fn flat(&self, stand: &Stand) -> Option<&Known<'a>> {
        self.known((stand.flat?, &[]))
    }

    fn heap(&self) -> Heap {
        let mut heap = Heap::default();
        heap.0.resize_with(self.slots.len(), Vec::new);
        heap
    }

    /// Lines up what is in a heap, and says how to draw it: for the lit pass, for the others, and the
    /// part of that which wind visibly moves because it is nearer than `sways`.
    fn batch(&self, heap: &Heap, sways: f32, rows: &mut Vec<Placement>) -> [Vec<ModelBatch>; 3] {
        let mut out = [const { Vec::new() }; 3];
        for (groups, copies) in self.slots.iter().zip(&heap.0) {
            if copies.is_empty() {
                continue;
            }
            for group in groups {
                let first = rows.len() as u32;
                match &group.place {
                    None => rows.extend(copies.iter().map(|(_, copy)| copy)),
                    Some(place) => {
                        rows.extend(copies.iter().map(|(_, copy)| copy.within(place)));
                    }
                }
                let last = rows.len() as u32;
                let near = copies.partition_point(|(away, _)| *away < sways);
                let near = if copies[0].1.bends() { near as u32 } else { 0 };
                let ends = [last, last, first + near];
                let lists = [&group.parts, &group.solids, &group.solids];
                for ((out, parts), end) in out.iter_mut().zip(lists).zip(ends) {
                    if end > first {
                        out.extend(parts.iter().map(|&at| ModelBatch::new(at, first..end)));
                    }
                }
            }
        }
        out
    }
}

/// What is drawn of the stands of one frame.
#[derive(Default)]
pub(super) struct Planted {
    pub lit: Vec<ModelBatch>,
    pub deep: Vec<ModelBatch>,
    /// What of that is near enough to see it sway.
    pub swaying: Vec<ModelBatch>,
    /// In the nearest shadow map.
    pub near: Vec<ModelBatch>,
    /// How many copies are in view.
    pub copies: u32,
}

/// Plants smaller than this around the middle neither block bounced light nor pass it on, in metres.
const LARGE: f32 = 0.5;
/// How far away they do, by that size.
const BLOCKS: f32 = 40.0;
/// Those smaller than the first, in metres, do so only as far away as the second. Further off probes stand too far
/// apart for it to show, and there are thousands of ferns.
const SMALL: (f32, f32) = (1.0, 12.0);

fn blocks(radius: f32) -> f32 {
    let far = radius * BLOCKS;
    if radius < SMALL.0 {
        far.min(SMALL.1)
    } else {
        far
    }
}

/// What bounced light meets of a model with what it wears.
pub(super) type Clothes<'a> = (Look<'a>, Vec<Clothed>);

/// That of all stands that wear something.
pub(super) fn clothes<'a>(stands: &[Stand<'a>], models: &mut Models) -> Vec<Clothes<'a>> {
    let mut out: Vec<Clothes<'a>> = Vec::new();
    for stand in stands.iter().filter(|stand| !stand.dresses.is_empty()) {
        let Some(last) = stand.levels.last() else {
            continue;
        };
        let look = (last.model, stand.dresses);
        if !out.iter().any(|(known, _)| *known == look) {
            out.push((look, models.clothed(last.model, stand.dresses)));
        }
    }
    out
}

/// Plants that light bounces off, each with the box around it.
pub(super) fn traced<'a>(
    stands: &'a [Stand],
    (models, clothes): (&'a Models, &'a [Clothes<'a>]),
    eye: Vec3,
) -> impl Iterator<Item = (bounce::Placed<'a>, (Vec3, Vec3))> {
    let away = move |center: Vec3| {
        let gap = sub(center, eye);
        dot(gap, gap).sqrt()
    };
    let near = move |stand: &&Stand| {
        let (patch, size) = (stand.patch, stand.patch.largest);
        size > LARGE && away(patch.center) - patch.radius < (size * BLOCKS).min(stand.reach)
    };
    stands.iter().filter(near).flat_map(move |stand| {
        // The simplest one will do.
        let last = stand.levels.last().map(|level| level.model);
        let own = last.filter(|_| stand.dresses.is_empty());
        let own = own.into_iter().flat_map(|model| models.traced(model));
        let own = own.map(|shape| (shape, [1.0; 3], [0.0; 3]));
        let worn = clothes.iter().filter(move |(look, _)| {
            !stand.dresses.is_empty() && (Some(look.0), look.1) == (last, stand.dresses)
        });
        let worn = worn.flat_map(|(_, all)| all.iter().map(|c| (&c.shape, c.tint, c.glow)));
        let copies = own.chain(worn).flat_map(|shape| {
            let copies = stand.patch.copies.iter();
            copies.map(move |copy| (shape, copy))
        });
        copies.filter_map(move |((shape, tint, glow), copy)| {
            let far = blocks(copy.radius).min(stand.reach * (0.7 + 0.3 * copy.luck));
            let blocks = copy.radius > LARGE && away(copy.center) < far;
            blocks.then(|| {
                let placed = bounce::Placed {
                    shape,
                    transform: copy.place,
                    lamps: None,
                    tint: std::array::from_fn(|k| tint[k] * copy.color[k]),
                    glow,
                    has_lamps: false,
                };
                (placed, (copy.center, [copy.radius; 3]))
            })
        })
    })
}

/// How far behind the middle of a tree its flat shadow stands, by its radius. The flat picture that
/// the eye sees would lie half in the shadow otherwise.
const PUSHED: f32 = 0.5;

/// Whether anything of the patch can be seen from there.
fn in_reach(stand: &Stand, view: &View) -> bool {
    view.parallel || view.looks_away(stand.patch.center) < stand.reach + stand.patch.radius
}

impl Shapes<'_> {
    /// What the eye sees of the stands, and their shadows in the nearest map, `near`. `height` is that of the
    /// picture in pixels, and `sways` how far away one still sees plants sway from one picture to the next.
    pub(super) fn seen(
        &self,
        stands: &[Stand],
        (view, sight): (&View, &Sight),
        (height, sways): (f32, f32),
        (sun, near): (Vec3, Option<&Cascade>),
        trodden: &Trodden,
        rows: &mut Vec<Placement>,
    ) -> Planted {
        // How many pixels a metre takes one metre away.
        let sharp = 0.5 * height / view.tan[1];
        let sharp = if view.parallel {
            sharp * 2.0 * view.tan[1]
        } else {
            sharp
        };
        let mut lit = self.heap();
        let mut dark = self.heap();
        let mut copies = 0;
        let mut order: Vec<(f32, &Stand)> = stands
            .iter()
            .filter(|stand| !stand.patch.is_empty() && in_reach(stand, view))
            .map(|stand| {
                let gap = sub(stand.patch.center, view.eye);
                (dot(gap, gap), stand)
            })
            .collect();
        order.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        for (_, stand) in order {
            let patch = stand.patch;
            let in_view = view.sees(patch.center, patch.radius);
            let near = near.filter(|map| stand.shadows && map.holds(patch.center, patch.radius));
            if !in_view && near.is_none() {
                continue;
            }
            let levels: Vec<&Known> = (stand.levels.iter())
                .filter_map(|level| self.known((level.model, stand.dresses)))
                .collect();
            let flat = self.flat(stand).map(|known| known.slot);
            for copy in &patch.copies {
                let away = view.looks_away(copy.center);
                let grow = grown(stand, copy, view);
                if grow <= 0.0 {
                    continue;
                }
                let visible = in_view && view.sees(copy.center, copy.radius);
                let near = near.filter(|map| map.holds(copy.center, copy.radius));
                if !visible && near.is_none() {
                    continue;
                }
                copies += u32::from(visible);
                let pixels = 2.0 * copy.radius * sharp / away.max(1e-3);
                // Neighbours change at different distances.
                let pixels = pixels * (0.85 + 0.3 * copy.luck);
                let level = stand.levels.iter().position(|level| pixels >= level.from);
                let level = level.or_else(|| match flat {
                    Some(_) => None,
                    None => Some(levels.len() - 1),
                });
                if visible {
                    if let Some(level) = level {
                        lit.put(
                            levels[level].fit(copy, sight),
                            away,
                            copy.placement(copy.standing(grow, trodden)),
                        );
                    } else if let Some(flat) = flat {
                        let toward = if view.parallel {
                            view.forward.map(|v| -v)
                        } else {
                            sub(view.eye, copy.center).map(|v| v / away.max(1e-3))
                        };
                        let (side, rows) = copy.flat(toward, grow, 0.0);
                        lit.put(flat + side, away, copy.placement(rows));
                    }
                }
                // Shadows show less than the picture does, and one leaf over another costs as much.
                // Leaf by leaf are those of what stands in the nearest map, but not of what stands
                // before it and may have its crown all over it.
                let Some(map) = near else { continue };
                let deep = -dot(copy.center, sun);
                let beside = away - copy.radius < map.reaches();
                match flat {
                    Some(flat) if level.is_none() || !beside => {
                        let (side, rows) = copy.flat(sun, grow, PUSHED);
                        dark.put(flat + side, deep, copy.placement(rows));
                    }
                    _ => {
                        let place = copy.standing(grow, trodden);
                        let slot = levels[levels.len() - 1].fit(copy, sight);
                        dark.put(slot, deep, copy.placement(place));
                    }
                }
            }
        }
        for heap in [&mut dark, &mut lit] {
            heap.sort();
        }
        let [lit, deep, swaying] = self.batch(&lit, sways, rows);
        let [_, near, _] = self.batch(&dark, 0.0, rows);
        Planted {
            lit,
            deep,
            swaying,
            near,
            copies,
        }
    }

    /// Shadows at a middle distance, in one part of the map. What is too far away for the eye to see it at
    /// all has none.
    pub(super) fn middle(
        &self,
        stands: &[Stand],
        (view, sight): (&View, &Sight),
        (sun, map): (Vec3, &Cascade),
        rows: &mut Vec<Placement>,
    ) -> Vec<ModelBatch> {
        let mut heap = self.heap();
        let stands = (stands.iter()).filter(|stand| shades(stand, map) && in_reach(stand, view));
        for stand in stands {
            let flat = self.flat(stand);
            let Some(last) = self.last(stand) else {
                continue;
            };
            let copies = stand.patch.copies.iter();
            for copy in copies.filter(|copy| map.holds(copy.center, copy.radius)) {
                let grow = grown(stand, copy, view);
                if grow <= 0.0 {
                    continue;
                }
                let deep = -dot(copy.center, sun);
                if let Some(flat) = flat {
                    let (side, rows) = copy.flat(sun, grow, PUSHED);
                    heap.put(flat.slot + side, deep, copy.placement(rows));
                } else {
                    heap.put(
                        last.fit(copy, sight),
                        deep,
                        copy.placement(copy.grown(grow)),
                    );
                }
            }
        }
        heap.sort();
        let [_, solids, _] = self.batch(&heap, 0.0, rows);
        solids
    }

    /// Shadows in a part of a map that outlives the frame, so they are of the same size wherever the eye is.
    /// `reach` is that of the whole map.
    pub(super) fn far(
        &self,
        stands: &[Stand],
        sight: &Sight,
        (sun, map, reach): (Vec3, &Cascade, f32),
        rows: &mut Vec<Placement>,
    ) -> Vec<ModelBatch> {
        let mut heap = self.heap();
        for stand in (stands.iter()).filter(|stand| falls_in(stand, map, reach)) {
            let copies = stand.patch.copies.iter();
            let copies = copies.filter(|copy| map.holds(copy.center, copy.radius));
            if let Some(flat) = self.flat(stand) {
                for copy in copies {
                    let (side, rows) = copy.flat(sun, 1.0, PUSHED);
                    heap.put(flat.slot + side, 0.0, copy.placement(rows));
                }
            } else if let Some(last) = self.last(stand) {
                for copy in copies {
                    heap.put(last.fit(copy, sight), 0.0, copy.placement(copy.place));
                }
            }
        }
        let [_, solids, _] = self.batch(&heap, 0.0, rows);
        solids
    }

    /// Shadows that a lamp throws, with the coarsest level of each model.
    pub(super) fn lamp(
        &self,
        stands: &[Stand],
        sight: &Sight,
        tile: &Tile,
        rows: &mut Vec<Placement>,
    ) -> Vec<ModelBatch> {
        let mut heap = self.heap();
        for (stand, _) in by_lamp(stands, tile) {
            let Some(known) = self.last(stand) else {
                continue;
            };
            let copies = stand.patch.copies.iter();
            for copy in copies.filter(|copy| tile.holds(copy.center, copy.radius)) {
                heap.put(known.fit(copy, sight), 0.0, copy.placement(copy.place));
            }
        }
        let [_, solids, _] = self.batch(&heap, 0.0, rows);
        solids
    }
}

/// How much of its size a plant has left at the end of its reach, at zero or less nothing.
fn grown(stand: &Stand, copy: &Copy, view: &View) -> f32 {
    if view.parallel {
        return 1.0;
    }
    let limit = stand.reach * (0.7 + 0.3 * copy.luck);
    ((limit - view.looks_away(copy.center)) / (0.1 * limit)).min(1.0)
}

/// Whether it has a shadow in this map.
fn shades(stand: &Stand, map: &Cascade) -> bool {
    let patch = stand.patch;
    stand.shadows && !patch.is_empty() && map.holds(patch.center, patch.radius)
}

/// Whether it has one in the map for what is far away, `reach` metres wide to each side.
fn falls_in(stand: &Stand, map: &Cascade, reach: f32) -> bool {
    // What ends before the map does would leave its shadow behind.
    stand.reach * 0.7 > reach && shades(stand, map)
}

/// The stands that a lamp shines on, and which model of each throws the shadow.
fn by_lamp<'a>(
    stands: &'a [Stand],
    tile: &'a Tile,
) -> impl Iterator<Item = (&'a Stand<'a>, ModelId)> {
    stands.iter().filter_map(|stand| {
        let patch = stand.patch;
        let lit = stand.shadows && !patch.is_empty() && tile.holds(patch.center, patch.radius);
        let level = stand.levels.last().filter(|_| lit)?;
        Some((stand, level.model))
    })
}

impl Shapes<'_> {
    /// Names a patch with all that its shadow depends on.
    fn name(&self, stand: &Stand) -> u64 {
        let mark = self.last(stand).map_or(0, |known| known.mark);
        stand.patch.id ^ mark
    }

    /// Names all that has a shadow in a map, and says where it is. `far` as in [`Shapes::far`].
    pub(super) fn names(
        &self,
        stands: &[Stand],
        map: &Cascade,
        far: bool,
    ) -> (Vec<Patch>, Vec<Ball>) {
        let stands = stands.iter().filter(|stand| {
            if far {
                falls_in(stand, map, map.reaches())
            } else {
                shades(stand, map)
            }
        });
        let model = |stand: &Stand| {
            let last = stand.levels.last().map(|level| level.model);
            stand.flat.or(last)
        };
        stands
            .map(|stand| {
                let patch = stand.patch;
                let name = (self.name(stand), model(stand));
                (name, (patch.center, patch.radius))
            })
            .unzip()
    }

    /// Names all that [`Shapes::lamp`] draws.
    pub(super) fn lamp_names<'b>(
        &'b self,
        stands: &'b [Stand],
        tile: &'b Tile,
    ) -> impl Iterator<Item = (u64, ModelId)> + 'b {
        by_lamp(stands, tile).map(|(stand, model)| (self.name(stand), model))
    }
}

/// Spheres around all patches whose shadows can be seen.
pub(super) fn shading<'a>(
    stands: &'a [Stand],
    eye: Vec3,
    distance: f32,
) -> impl Iterator<Item = (Vec3, f32)> + Clone + use<'a> {
    let patches = stands.iter().filter(|stand| stand.shadows);
    let patches = patches.map(|stand| (stand.patch.center, stand.patch.radius));
    patches.filter(move |(center, radius)| {
        let gap = sub(*center, eye);
        *radius > 0.0 && dot(gap, gap) < (distance + radius).powi(2)
    })
}

/// Says what is wrong with a stand.
pub(super) fn check(stand: &Stand, models: &Models) -> Result<(), String> {
    if stand.levels.is_empty() {
        return Err("a stand without a model".into());
    }
    if !(stand.reach > 0.0 && stand.reach.is_finite()) {
        return Err(format!("a stand that reaches {} m", stand.reach));
    }
    for level in stand.levels {
        models.check(&Placed {
            dresses: stand.dresses,
            ..Placed::new(level.model, IDENTITY)
        })?;
    }
    if let Some(flat) = stand.flat {
        models.check(&Placed::new(flat, IDENTITY))?;
        if models.parts(flat) != SIDES {
            return Err("a flat model that `Model::impostor` has not made".into());
        }
    }
    if !is_finite(stand.patch.center) {
        return Err("a stand at a place that is not finite".into());
    }
    Ok(())
}
