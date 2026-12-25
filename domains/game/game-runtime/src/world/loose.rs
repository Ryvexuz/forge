//! Hair, tails and capes of figures, which swing by themselves. This is only for the eye: nothing
//! in the game depends on where they are.

use std::f64::consts::TAU;
use std::sync::Arc;

use animation_core::dangle::{Around, Capsule, Dangles, Dangling};
use animation_core::figure::limbs::Limbs;
use animation_core::math::{Mat4, Quat, Vec3 as WideVec3};
use animation_core::skeleton::Pose;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::EntityId;
use scene::gltf::GlbDocument;
use vfx::Air;

use super::effects::air;
use super::models::Rig;
use super::state::{STEP, World};

/// The wind comes in gusts: how much stronger and weaker it gets, how often in a second, and how
/// many metres are between one and the next.
const GUSTS: [(f64, f64, f64); 3] = [(0.25, 0.31, 23.0), (0.12, 0.83, 9.0), (0.08, 2.3, 3.1)];
/// How much of it turns to the side.
const ASIDE: f64 = 0.5;

/// What hangs loose on a figure, and the body that it slides off.
#[derive(Clone, Debug)]
pub struct Loose {
    dangling: Dangling,
    /// The figure without what hangs loose. `None` if it has no shape to stay out of.
    body: Option<Arc<Limbs>>,
    /// Seconds that it has swung for.
    time: f64,
}

fn wide(v: Vec3) -> WideVec3 {
    WideVec3::from_array(v.to_array().map(f64::from))
}

fn matrix(at: Transform) -> Mat4 {
    let [x, y, z, w] = at.rotation.to_xyzw().map(f64::from);
    let turn = Quat::new(x, y, z, w);
    Mat4::from_trs(wide(at.translation), turn, wide(at.scale))
}

/// The wind at a place and a time.
fn gusty(wind: WideVec3, at: WideVec3, time: f64) -> WideVec3 {
    let speed = wind.length();
    if speed < 1e-6 {
        return WideVec3::ZERO;
    }
    let way = wind * (1.0 / speed);
    let side = way.cross(WideVec3::Y);
    let (mut along, mut aside) = (1.0, 0.0);
    for (share, often, far) in GUSTS {
        // They travel with the wind.
        let turn = TAU * (time * often - at.dot(way) / far);
        along += share * turn.sin();
        aside += ASIDE * share * (1.7 * turn + at.dot(side) / far).sin();
    }
    wind * along + side * (speed * aside)
}

fn capsules(limbs: &Limbs, rig: &Rig, pose: &Pose) -> Vec<Capsule> {
    // A pose always has the joints of its skeleton.
    let placed = limbs.placed(rig.figure(), pose).unwrap_or_default();
    let shapes = limbs.all.iter().zip(placed);
    shapes.map(|(limb, at)| limb.shape.capsule(at)).collect()
}

impl Loose {
    /// `document` is the model that the figure was made of.
    pub fn new(dangles: &Dangles, rig: &Rig, document: &GlbDocument) -> Result<Self, String> {
        let figure = rig.figure();
        let body = figure.limbs_without(document, |joint| dangles.has(joint));
        let body = body.map_err(|e| e.to_string())?;
        let at_rest = body.as_ref().map_or_else(Vec::new, |body| {
            capsules(body, rig, &figure.skeleton.rest_pose())
        });
        let above = |joint| figure.above(joint);
        let dangling = Dangling::new(dangles, &figure.skeleton, above, &at_rest);
        Ok(Self {
            dangling: dangling.map_err(|e| e.to_string())?,
            body: body.map(Arc::new),
            time: 0.0,
        })
    }

    /// Leaves joints to the limbs of somebody who fell.
    pub fn leave(&mut self, joints: Vec<usize>) {
        self.dangling.leave(joints);
    }

    /// Swings by a step on a figure in a pose. `at` is where pictures have it before and after the
    /// step.
    pub fn step(&mut self, rig: &Rig, pose: &Pose, at: [Transform; 2], air: Air, seconds: f64) {
        let [before, at] = at;
        self.time += seconds;
        let figure = rig.figure();
        let body = self.body.as_ref();
        let body = body.map_or_else(Vec::new, |body| capsules(body, rig, pose));
        let around = Around {
            place: matrix(at),
            before: matrix(before),
            gravity: wide(air.gravity),
            wind: gusty(wide(air.wind), wide(at.translation), self.time),
            body: &body,
        };
        let above = |joint| figure.above(joint);
        let swung = (self.dangling).step(&figure.skeleton, above, pose, around, seconds);
        if swung.is_err() {
            // It is squeezed to nothing.
            self.dangling.rest();
        }
    }

    /// `part` is how far a picture is on the way from the last step but one to the last.
    pub fn apply(&self, rig: &Rig, pose: &mut Pose, part: f32) {
        let figure = rig.figure();
        let above = |joint| figure.above(joint);
        // Both were made for this skeleton.
        let _ = (self.dangling).apply(&figure.skeleton, above, pose, part.into());
    }
}

impl World {
    /// Lets hair and capes swing by one step, when everything has its place in the
    /// pictures that come next.
    pub(super) fn step_loose(&mut self) {
        if !self.party.side.shows {
            return;
        }
        let air = air(&self.level.document.world);
        let swings =
            |(id, animation): (&EntityId, &super::Animation)| animation.has_loose().then_some(*id);
        let ids: Vec<EntityId> = self.animations.iter().filter_map(swings).collect();
        for id in ids {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let at = [entity.before(), entity.world()];
            if let Some(animation) = self.animations.get_mut(&id) {
                animation.swing_loose(at, air, STEP);
            }
        }
    }
}
