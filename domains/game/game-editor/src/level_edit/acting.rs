//! How a cutscene has things while somebody works on it. The level knows nothing of this: it stays
//! as it is, and what is saved and undone is only the level.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::transform::Transform;
use game_runtime::world::{MaterialValue, ShownPose};
use game_script::space::unplace;
use live_link::level_document::{Camera, Entity, Light};
use vfx::Tuning;

use super::LevelEditor;
use super::hanging::Joints;
use super::structure::{owner, short, with_children};

/// Everything that a cutscene has another way than the level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Act {
    pub objects: BTreeMap<u64, Acted>,
    /// Those that are only there while the cutscene shows, by ids that the level does not use.
    pub guests: BTreeMap<u64, Entity>,
}

/// An object as a cutscene has it. What is `None` is as in the level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Acted {
    /// Where it is, next to what it moves along with.
    pub local: Option<Transform>,
    /// What it moves along with, and the joint if it hangs on one.
    pub tie: Option<(u64, Option<String>)>,
    pub light: Option<Light>,
    /// Everything else about how it looks.
    pub look: Option<Look>,
    /// Parameters of the materials of nodes that it wears.
    pub given: Vec<MaterialValue>,
    pub camera: Option<Camera>,
    /// Of its own model.
    pub pose: Option<Arc<Posed>>,
}

/// What a cutscene changes about how an object looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Whether it and everything below it can be seen.
    pub visible: bool,
    pub lit: bool,
    pub tint: [f32; 3],
    pub glow: [f32; 3],
    pub effect: Option<Tuning>,
}

/// A figure in the middle of a movement.
#[derive(Clone, Debug, PartialEq)]
pub struct Posed {
    pub shown: ShownPose,
    pub joints: Joints,
}

/// Somebody moved an object that a cutscene leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByHand {
    pub id: u64,
    /// The same for everything that is one movement.
    pub gesture: u64,
    /// They thought better of it, and it is back where it was.
    pub cancelled: bool,
}

/// What somebody put elsewhere since the cutscene last said where it is.
#[derive(Default)]
pub(super) struct Hands {
    places: BTreeMap<u64, (Transform, u64)>,
    /// The objects of the last movement.
    touched: (u64, BTreeSet<u64>),
    news: Vec<ByHand>,
    gestures: u64,
}

/// Apart from the tokens of the screens, which count up from 0.
const DRAGS: u64 = 1 << 63;
/// Apart from the changes that are counted one by one.
const ASIDE: u64 = 1 << 63;

impl Hands {
    pub(super) fn gesture(&mut self) -> u64 {
        self.gestures += 1;
        DRAGS | self.gestures
    }

    pub(super) fn at(&self, id: u64) -> Option<(Transform, u64)> {
        self.places.get(&id).copied()
    }

    /// Where something was before a movement that was cancelled.
    pub(super) fn put_back(&mut self, id: u64, at: Option<(Transform, u64)>) {
        if let Some(at) = at {
            self.places.insert(id, at);
        }
    }
}

impl LevelEditor {
    /// What a cutscene has another way than the level now.
    pub fn act(&self) -> &Act {
        &self.act
    }

    /// Shows things as a cutscene has them, until it is told something else. What somebody moved
    /// stays where they put it, see [`Self::let_lead`].
    pub fn set_act(&mut self, act: Act) {
        if self.act == act {
            return;
        }
        self.act = act;
        self.act_changes += 1;
        self.hands.places.retain(|id, _| {
            let acted = self.act.objects.get(id);
            acted.is_some_and(|acted| acted.local.is_some())
        });
        let gone: Vec<u64> = (self.selection.iter().copied())
            .filter(|&id| !self.exists(id))
            .collect();
        for id in gone {
            self.selection.remove(&id);
        }
    }

    /// Grows whenever something is another way because of [`Self::act`] or somebody's hands.
    pub fn act_changes(&self) -> u64 {
        self.act_changes
    }

    /// Whether a cutscene says where an object is. Moving it does not change the level then.
    pub fn is_led(&self, id: u64) -> bool {
        self.act
            .objects
            .get(&id)
            .is_some_and(|acted| acted.local.is_some())
    }

    /// The objects that a cutscene leads and that somebody put elsewhere.
    pub fn moved_away(&self) -> impl Iterator<Item = u64> {
        self.hands.places.keys().copied()
    }

    /// Lets the cutscene lead an object again that somebody put elsewhere.
    pub fn let_lead(&mut self, id: u64) {
        if self.hands.places.remove(&id).is_some() {
            self.act_changes += 1;
        }
    }

    /// Puts an object that a cutscene leads elsewhere in the level, as if somebody moved it by its
    /// handles. `gesture` is the same for everything that is one movement. `false` for what is
    /// not led.
    pub fn move_led(&mut self, id: u64, to: Transform, gesture: u64) -> bool {
        if !self.is_led(id) {
            return false;
        }
        let local = unplace(self.space_of(id), to);
        self.put_by_hand(id, local, gesture);
        true
    }

    /// Which objects somebody moved since this was last asked.
    pub fn take_by_hand(&mut self) -> Vec<ByHand> {
        std::mem::take(&mut self.hands.news)
    }

    /// Where an object is because of a cutscene or because somebody moved it there.
    pub(super) fn acted_local(&self, id: u64) -> Option<Transform> {
        if let Some((at, _)) = self.hands.places.get(&id) {
            return Some(*at);
        }
        self.act.objects.get(&id)?.local
    }

    pub(super) fn acted(&self, id: u64) -> Option<&Acted> {
        self.act.objects.get(&id)
    }

    /// What a cutscene changes about how an object looks.
    pub fn look(&self, id: u64) -> Option<&Look> {
        self.acted(id)?.look.as_ref()
    }

    /// What a cutscene says about the parameters of the materials that an object wears.
    pub fn given(&self, id: u64) -> &[MaterialValue] {
        self.acted(id).map_or(&[], |acted| &acted.given)
    }

    /// Whether a cutscene hides an object, or something that it is below or hangs on.
    pub fn is_unseen(&self, id: u64) -> bool {
        let hides = |acted: &Acted| acted.look.is_some_and(|look| !look.visible);
        if !self.act.objects.values().any(hides) {
            return false;
        }
        let mut seen = Vec::new();
        let mut next = Some(id);
        // Two figures can hang on each other.
        while let Some(id) = next.filter(|id| !seen.contains(id)) {
            seen.push(id);
            let acted = self.acted(id);
            if acted.is_some_and(hides) {
                return true;
            }
            let tie = acted.and_then(|acted| acted.tie.as_ref());
            next = tie.map(|(to, _)| *to).or_else(|| self.parent(id));
        }
        false
    }

    pub(super) fn put_by_hand(&mut self, id: u64, to: Transform, gesture: u64) {
        self.hands.places.insert(id, (to, gesture));
        if self.hands.touched.0 != gesture {
            self.hands.touched = (gesture, BTreeSet::new());
        }
        self.hands.touched.1.insert(id);
        self.act_changes += 1;
        self.tell(ByHand {
            id,
            gesture,
            cancelled: false,
        });
    }

    /// Takes a movement back. `false` if there was none.
    pub(super) fn cancel_by_hand(&mut self, gesture: u64) -> bool {
        if self.hands.touched.0 != gesture {
            return false;
        }
        // Those that the cutscene leads again count too: it may have taken over what they did.
        let gone = std::mem::take(&mut self.hands.touched.1);
        self.hands.places.retain(|_, (_, by)| *by != gesture);
        for &id in &gone {
            self.act_changes += 1;
            self.tell(ByHand {
                id,
                gesture,
                cancelled: true,
            });
        }
        !gone.is_empty()
    }

    /// The last thing that is said of an object counts, but not whether something was cancelled
    /// before: that is another gesture.
    fn tell(&mut self, news: ByHand) {
        let same = |known: &ByHand| *known == news;
        if !self.hands.news.iter().any(same) {
            self.hands.news.push(news);
        }
    }

    /// Does something with the places that things have in the level, whatever a cutscene shows.
    pub(crate) fn as_authored<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        let act = std::mem::take(&mut self.act);
        let places = std::mem::take(&mut self.hands.places);
        let chosen = self.selection.clone();
        let (before, aside) = self.step_aside();
        let done = work(self);
        self.act_changes = before + (self.act_changes - aside);
        self.act = act;
        self.hands.places = places;
        if self.selection.is_empty() && chosen.iter().all(|id| self.act.guests.contains_key(id)) {
            self.selection = chosen;
        }
        done
    }

    /// For the time that things are another way: a number of changes that [`Self::state`] had never
    /// before. Gives the one until now, which has to come back, and that number.
    fn step_aside(&mut self) -> (u64, u64) {
        self.asides += 1;
        // Nothing in there makes this many changes, and nobody counts this far.
        let aside = ASIDE | self.asides << 24;
        (std::mem::replace(&mut self.act_changes, aside), aside)
    }

    /// Asks something while things are like this, without what somebody moved.
    pub(crate) fn while_acted<R>(&mut self, act: &mut Act, ask: impl FnOnce(&Self) -> R) -> R {
        // Swapped and not copied: there can be hundreds of roles.
        std::mem::swap(&mut self.act, act);
        let places = std::mem::take(&mut self.hands.places);
        let (before, _) = self.step_aside();
        let answer = ask(self);
        self.act_changes = before;
        std::mem::swap(&mut self.act, act);
        self.hands.places = places;
        answer
    }

    /// The space that the place of an object is in, as the game has it.
    pub(crate) fn space_of(&self, id: u64) -> Transform {
        short(self.space(id))
    }

    /// An object and what is below it, in the order of their ids, as the game goes through them.
    pub(crate) fn below(&self, id: u64) -> Vec<u64> {
        let inside = with_children(self.level(), [owner(id)]);
        let guest = self
            .act
            .guests
            .contains_key(&owner(id))
            .then_some(owner(id));
        let parts = inside
            .into_iter()
            .chain(guest)
            .flat_map(|id| self.with_parts(id));
        let under = |below: u64| {
            std::iter::successors(Some(below), |&at| self.parent(at)).any(|at| at == id)
        };
        let mut found: Vec<u64> = parts.filter(|&at| under(at)).collect();
        found.sort_unstable();
        found
    }

    /// Those of them that have a model.
    pub(crate) fn figures_at(&self, id: u64) -> Vec<u64> {
        let mut found = self.below(id);
        found.retain(|&at| self.model(at).is_some());
        found
    }
}
