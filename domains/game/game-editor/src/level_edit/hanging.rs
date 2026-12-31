//! Things that hang on a joint of a figure, such as a sword in a hand. The editor shows figures as
//! they stand in their files, and what hangs on them there.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use foundation::transform::{DTransform, Transform};
use live_link::level_document::{ComponentKind, Content, Entity, Override};

use super::roll::Has;
use super::structure::{owner, short, with_children};
use super::{EditError, LevelEditor, place, refused, unplace, wide};

/// The joints of a model in the order of its file, by name: where they are and how they are turned.
pub type Joints = Vec<(String, Transform)>;

/// What an entity moves along with.
struct Base {
    id: u64,
    /// The joint, in the space of the figure.
    seat: Option<Transform>,
}

/// Lets go of the joint that an entity hangs on.
pub(super) fn let_go(entity: &mut Entity) {
    match &mut entity.content {
        Content::Own(components) => Arc::make_mut(components).parent_joint = None,
        Content::Instance(instance) => {
            for change in instance.overrides.values_mut() {
                change.set.parent_joint = None;
            }
            // Only the root of a copy can hang on something outside.
            let empty = |change: &Override| *change == Override::default();
            instance.overrides.retain(|_, change| !empty(change));
        }
    }
}

impl LevelEditor {
    /// The joints of the level's models by asset name, as far as these have been read.
    pub fn set_figures(&mut self, figures: BTreeMap<String, Arc<Joints>>) {
        let mut both = self.figures.iter().zip(&figures);
        let same = self.figures.len() == figures.len()
            && both.all(|((a, one), (b, other))| a == b && Arc::ptr_eq(one, other));
        if !same {
            self.figures = figures;
            self.around += 1;
        }
    }

    /// Say that files of the level were read, or are other ones now.
    pub(crate) fn files_changed(&mut self) {
        self.around += 1;
    }

    /// The joint of the parent's figure that an object hangs on.
    pub fn parent_joint(&self, id: u64) -> Option<&str> {
        let joint = self.component(id, ComponentKind::ParentJoint, |c| c.parent_joint.as_ref());
        joint.map(String::as_str)
    }

    /// The names of the joints that an object could hang on.
    pub fn joints_above(&self, id: u64) -> Vec<&str> {
        self.joints_above_each(&[id]).next().unwrap_or_default()
    }

    /// [`Self::joints_above`] for each of many objects. It goes through the level once for all of
    /// them.
    pub fn joints_above_each(&self, ids: &[u64]) -> impl Iterator<Item = Vec<&str>> {
        // The figures at each object and below it, in the order of their ids.
        let mut below: HashMap<u64, Vec<(u64, &Joints)>> = HashMap::new();
        for id in self.roll().with(Has::JOINTS).map(|one| one.id) {
            let Some(joints) = self.joints(id) else {
                continue;
            };
            // Those that a cutscene brings along belong to nothing in the level.
            let brought = !self.level.entities.contains_key(&owner(id));
            let above = std::iter::successors(Some(id), |&id| self.parent(id));
            for at in above.take(if brought { 1 } else { usize::MAX }) {
                below.entry(at).or_default().push((id, joints));
            }
        }
        for figures in below.values_mut() {
            figures.sort_unstable_by_key(|&(id, _)| id);
        }
        ids.iter().map(move |&id| {
            let parent = self.parent(id);
            let known = parent.and_then(|parent| below.get(&parent));
            let figures = known.map(Vec::as_slice).unwrap_or_default();
            let under = |from| {
                std::iter::successors(Some(from), |&id| self.parent(id)).any(|above| above == id)
            };
            // The one above comes first, then the others in the order in which the game looks.
            let own = figures.iter().find(|(figure, _)| Some(*figure) == parent);
            let found = own.or_else(|| figures.iter().find(|(figure, _)| !under(*figure)));
            let joints = found.map(|(_, joints)| joints.as_slice());
            let joints = joints.unwrap_or_default().iter();
            joints.map(|(name, _)| name.as_str()).collect()
        })
    }

    /// The joints of the model of an object, as it stands.
    pub(super) fn joints(&self, id: u64) -> Option<&Joints> {
        match self.acted(id).and_then(|acted| acted.pose.as_deref()) {
            Some(posed) => Some(&posed.joints),
            None => Some(&**self.figures.get(&self.model(id)?.asset)?),
        }
    }

    /// Everything with a model at `parent` and below, but not at `except` and below.
    fn figures_of(
        &self,
        parent: u64,
        except: u64,
    ) -> impl Iterator<Item = (u64, &[(String, Transform)])> {
        let joints = |id: u64| Some((id, self.joints(id)?.as_slice()));
        let below = std::iter::once_with(move || {
            // Copies of prefabs count as a whole, with all their parts.
            let inside = with_children(self.level(), [owner(parent)]);
            let parts = inside.into_iter().flat_map(|id| self.with_parts(id));
            let under = |id: u64, above: u64| {
                std::iter::successors(Some(id), |&id| self.parent(id)).any(|id| id == above)
            };
            let parts = parts.filter(|&id| id != parent && under(id, parent) && !under(id, except));
            // In the order in which the game looks for the joint.
            let mut parts: Vec<u64> = parts.collect();
            parts.sort_unstable();
            parts
        });
        std::iter::once(parent)
            .chain(below.flatten())
            .filter_map(joints)
    }

    fn base(&self, id: u64) -> Option<Base> {
        let (parent, joint) = match self.acted(id).and_then(|acted| acted.tie.as_ref()) {
            Some((to, joint)) => (*to, joint.as_deref()),
            None => (self.parent(id)?, self.parent_joint(id)),
        };
        let on = joint.and_then(|joint| {
            let mut figures = self.figures_of(parent, id);
            figures.find_map(|(id, joints)| {
                let (_, seat) = joints.iter().find(|(name, _)| name == joint)?;
                Some(Base {
                    id,
                    seat: Some(*seat),
                })
            })
        });
        on.or(Some(Base {
            id: parent,
            seat: None,
        }))
    }

    /// The space that the place of `id` is in.
    pub(super) fn space(&self, id: u64) -> DTransform {
        let mut base = self.base(id);
        if base.is_none() {
            // Most hang on nothing, and this is asked for each of them in every frame.
            return DTransform::IDENTITY;
        }
        let mut chain = Vec::new();
        let mut seen = vec![id];
        while let Some(Base { id, seat }) = base {
            chain.extend(seat);
            // Two figures can hang on each other. The game says so and does not begin.
            if seen.contains(&id) {
                break;
            }
            seen.push(id);
            chain.extend(self.local(id));
            base = self.base(id);
        }
        let from_above = chain.into_iter().rev();
        from_above.fold(DTransform::IDENTITY, |above, at| place(above, wide(at)))
    }

    /// Hangs objects on a joint of the figure above them, or with `None` on their parents
    /// themselves. Nothing moves in the world.
    pub fn hang(
        &mut self,
        ids: &[u64],
        joint: Option<&str>,
        token: Option<u64>,
    ) -> Result<(), EditError> {
        if joint.is_some() && ids.iter().any(|&id| self.parent(id).is_none()) {
            return refused("only a child of a figure can hang on one of its joints");
        }
        self.as_authored(|editor| editor.hang_here(ids, joint, token))
    }

    fn hang_here(
        &mut self,
        ids: &[u64],
        joint: Option<&str>,
        token: Option<u64>,
    ) -> Result<(), EditError> {
        let before: Vec<DTransform> = ids.iter().map(|&id| self.world(id)).collect();
        const LABEL: &str = "Hang on joint";
        self.change_components(LABEL, token, ids, |_, parts| {
            parts.parent_joint = joint.map(str::to_owned);
        })?;
        let mut places = BTreeMap::new();
        for (&id, before) in ids.iter().zip(before) {
            let Some(to) = unplace(self.space(id), before) else {
                return refused("the parent has no size");
            };
            places.insert(id, short(to));
        }
        self.change_places(LABEL, token, ids, |id, at| {
            if let Some(to) = places.get(&id) {
                *at = *to;
            }
        })
    }
}
