//! What a group of entities was like when it was put away, as far as it differs from the level.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{
    AnimationRequest, EntityId, Goal, GraphValue, KeptScript, NetRules, Pedals, PlayerId,
    ScriptValue,
};

use super::breaking::BrokenState;
use super::entities::Tie;
use super::joints::KeptJoint;
use super::limp::KeptLimp;
use super::models::KeptGraph;
use super::rides::KeptRide;
use super::sequences::KeptSequence;
use super::walk::WalkGoal;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    /// For what was spawned.
    pub prefab: Option<String>,
    /// Where the outermost entity is.
    pub at: Vec3,
    pub members: BTreeMap<EntityId, Member>,
    /// What was destroyed while the outermost entity stayed.
    pub missing: BTreeSet<EntityId>,
}

/// One entity. What is not said is as in the level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    /// Next to the parent.
    pub place: Option<Transform>,
    pub velocity: Option<Vec3>,
    /// Of what falls by itself, in radians per second.
    pub spin: Option<Vec3>,
    /// How a vehicle is driven, if it is.
    pub pedals: Option<Pedals>,
    pub properties: Option<BTreeMap<String, ScriptValue>>,
    pub script: Option<KeptScript>,
    pub clip: Option<AnimationRequest>,
    /// The clip that it plays, whoever said so, and how many seconds into it.
    pub clip_time: Option<(String, f64)>,
    /// What scripts gave its animation graph, except for triggers.
    pub graph_values: BTreeMap<String, GraphValue>,
    /// Where that is.
    pub graph: Option<KeptGraph>,
    /// Blows that it has not got over yet, see [`Animation::kept_blows`].
    ///
    /// [`Animation::kept_blows`]: super::models::Animation::kept_blows
    pub blows: Option<Vec<f64>>,
    /// How it keeps its balance, if it was pushed.
    pub balance: Option<Vec<f64>>,
    /// What its head and hands follow.
    pub goals: Vec<Goal>,
    pub owner: Option<PlayerId>,
    pub rules: Option<NetRules>,
    /// Steps until it ends.
    pub life: Option<u32>,
    /// Where a walker was going.
    pub walk: Option<WalkGoal>,
    /// The parts of what came apart.
    pub broken: Option<BrokenState>,
    pub joint: Option<KeptJoint>,
    /// What it moves along with. Its place is next to that then.
    pub tie: Option<Tie>,
    /// How it lies on the ground, or that it got up.
    pub limp: Option<KeptLimp>,
    pub sequence: Option<KeptSequence>,
    /// Where it is on a path, or that it stopped to follow the one of the level.
    pub ride: Option<KeptRide>,
}

impl Kept {
    /// Whether there is anything that the level does not know.
    pub fn says_something(&self) -> bool {
        self.prefab.is_some() || !self.members.is_empty() || !self.missing.is_empty()
    }
}
