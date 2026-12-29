//! The real shapes of models, so that clicks go through holes and past corners.

use std::collections::BTreeMap;
use std::sync::Arc;

use animation_core::figure::limbs::{LimbShape, Placed};
use foundation::aabb::DAabb3;
use foundation::bvh::DBvh;
use foundation::intersect::{DRay, DTriangle, dray_aabb};
use foundation::mat::DMat4;
use foundation::vec::{DVec3, Vec3};

use super::{Has, LevelEditor, Shapes, State};

/// The triangles of one model, ready to be clicked. Making one takes a moment
/// for a large model, so do it away from the window's thread.
pub struct ModelShape {
    triangles: DBvh,
    bounds: DAabb3,
    limbs: Vec<Limb>,
}

/// A solid part of a figure that can fall, in the space of its model at rest.
pub type Limb = (LimbShape, Placed);

impl ModelShape {
    /// `None` if there is nothing to see. Triangles that name missing or
    /// unusable points are left out.
    pub fn new(points: &[Vec3], triangles: &[[u32; 3]]) -> Option<Self> {
        let point = |index: u32| {
            let at = points.get(usize::try_from(index).ok()?)?;
            at.is_finite().then(|| DVec3::from(*at))
        };
        let triangles = triangles.iter().filter_map(|&[a, b, c]| {
            Some(DTriangle {
                a: point(a)?,
                b: point(b)?,
                c: point(c)?,
            })
        });
        let triangles = DBvh::build(triangles.collect());
        let bounds = triangles.bounds()?;
        Some(Self {
            triangles,
            bounds,
            limbs: Vec::new(),
        })
    }

    /// With what the game makes of the figure when it falls.
    pub fn with_limbs(self, limbs: Vec<Limb>) -> Self {
        Self { limbs, ..self }
    }

    pub fn bounds(&self) -> DAabb3 {
        self.bounds
    }

    /// How far along `ray` the surface is, seen from either side.
    pub fn hit(&self, ray: DRay) -> Option<f64> {
        without_cracks(ray, |ray| {
            Some(self.triangles.closest_hit(ray, f64::INFINITY)?.t)
        })
    }
}

/// The nearest hit of a ray. One that runs exactly along the edge between two
/// triangles can miss both by rounding, which is common in a view straight from
/// the front or from above. Rays a hair beside it do not.
pub(super) fn without_cracks(ray: DRay, hit: impl Fn(DRay) -> Option<f64>) -> Option<f64> {
    let (u, v) = ray.dir.normalize().orthonormal_perp_pair(0.9);
    let aside = (u * 0.6 + v * 0.8) * (ray.origin.length() * 1e-9);
    [DVec3::ZERO, aside, -aside]
        .into_iter()
        .filter_map(|by| hit(DRay::new(ray.origin + by, ray.dir)))
        .min_by(f64::total_cmp)
}

/// The shapes of a level's models by asset name. Those with an animation are
/// clicked as they stand at rest.
#[derive(Clone, Default)]
pub struct ModelShapes(pub BTreeMap<String, Arc<ModelShape>>);

/// Boxes around everything that a ray can hit, in the level's space.
#[derive(Default)]
pub(crate) struct Reach {
    /// The level that they are of.
    of: Option<State>,
    boxes: Vec<(u64, DAabb3)>,
}

impl Reach {
    /// Goes through the whole level if anything in it is another way now.
    pub(crate) fn update(&mut self, editor: &LevelEditor, shapes: &ModelShapes) {
        let before = self.of.replace(editor.state());
        if before == Some(editor.state()) {
            return;
        }
        let roll = editor.roll();
        if let Some(moved) = before.and_then(|before| editor.moved_since(before)) {
            let places: BTreeMap<u64, DMat4> = (roll.all().iter())
                .filter(|one| moved.contains(&one.id))
                .map(|one| (one.id, one.world_matrix()))
                .collect();
            for (id, reach) in &mut self.boxes {
                if let Some(place) = places.get(id)
                    && let Some(bounds) = shapes.bounds(editor, *id)
                {
                    *reach = bounds.transform(*place);
                }
            }
            return;
        }
        let boxes = roll.with(Has::MODEL).filter_map(|one| {
            let bounds = shapes.bounds(editor, one.id)?;
            Some((one.id, bounds.transform(one.world_matrix())))
        });
        self.boxes = boxes.collect();
    }
}

/// The shapes of a level's models, with a guess of what a ray hits.
pub(crate) struct Near<'a> {
    pub shapes: &'a ModelShapes,
    pub reach: &'a Reach,
}

impl Shapes for Near<'_> {
    fn bounds(&self, editor: &LevelEditor, id: u64) -> Option<DAabb3> {
        self.shapes.bounds(editor, id)
    }

    fn along(&self, _: &LevelEditor, ray: DRay) -> Vec<u64> {
        let near = |bounds: DAabb3| {
            // The exact test is in the space of the object. What the two round in another way is far
            // less than this.
            let far = (ray.origin - bounds.center()).length() + bounds.size().length();
            let wider = bounds.expand(far * 1e-6);
            !wider.is_finite() || dray_aabb(ray, wider, f64::INFINITY).is_some()
        };
        let boxes = self.reach.boxes.iter();
        boxes
            .filter(|(_, bounds)| near(*bounds))
            .map(|(id, _)| *id)
            .collect()
    }

    fn model_bounds(&self, asset: &str) -> Option<DAabb3> {
        self.shapes.model_bounds(asset)
    }

    fn limbs(&self, asset: &str) -> &[Limb] {
        self.shapes.limbs(asset)
    }

    fn model_hit(&self, asset: &str, ray: DRay) -> Option<f64> {
        self.shapes.model_hit(asset, ray)
    }

    fn hit(&self, editor: &LevelEditor, id: u64, ray: DRay) -> Option<f64> {
        self.shapes.hit(editor, id, ray)
    }
}

/// What a model shows as while it is loading or if its file is unusable: a
/// box of one metre, so that it can still be found, moved and removed.
const UNKNOWN: DAabb3 = DAabb3 {
    min: DVec3::splat(-0.5),
    max: DVec3::splat(0.5),
};

impl Shapes for ModelShapes {
    fn bounds(&self, editor: &LevelEditor, id: u64) -> Option<DAabb3> {
        self.model_bounds(&editor.model(id)?.asset)
    }

    fn model_bounds(&self, asset: &str) -> Option<DAabb3> {
        Some(self.0.get(asset).map_or(UNKNOWN, |s| s.bounds()))
    }

    fn limbs(&self, asset: &str) -> &[Limb] {
        self.0.get(asset).map_or(&[], |shape| &shape.limbs)
    }

    fn model_hit(&self, asset: &str, ray: DRay) -> Option<f64> {
        match self.0.get(asset) {
            Some(shape) => shape.hit(ray),
            None => dray_aabb(ray, UNKNOWN, f64::INFINITY),
        }
    }

    fn hit(&self, editor: &LevelEditor, id: u64, ray: DRay) -> Option<f64> {
        self.model_hit(&editor.model(id)?.asset, ray)
    }
}
