//! All objects of a level in one list, for whatever goes through them after each change. In the
//! level itself they are spread over the memory, so that every way through a large one takes
//! milliseconds.

use std::sync::{Arc, PoisonError};

use foundation::mat::DMat4;
use foundation::transform::{DTransform, Transform};
use live_link::level_document::{ComponentKind, Components, Content, Override};

use super::{LevelEditor, State, narrow, place, wide};

/// What objects have. Put several together with `|`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Has(u16);

impl Has {
    pub const NOTHING: Self = Self(0);
    pub const MODEL: Self = Self(1);
    pub const LIGHT: Self = Self(1 << 1);
    pub const COLLIDER: Self = Self(1 << 2);
    pub const EFFECT: Self = Self(1 << 3);
    pub const DECAL: Self = Self(1 << 4);
    pub const WATER: Self = Self(1 << 5);
    pub const PATH: Self = Self(1 << 6);
    pub const FINISH: Self = Self(1 << 7);

    /// Whether there is anything that both have.
    pub const fn any(self, of: Self) -> bool {
        self.0 & of.0 != 0
    }
}

impl std::ops::BitOr for Has {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

type Look = fn(&Components) -> bool;

const KINDS: [(Has, ComponentKind, Look); 8] = [
    (Has::MODEL, ComponentKind::Model, |c| c.model.is_some()),
    (Has::LIGHT, ComponentKind::Light, |c| c.light.is_some()),
    (Has::COLLIDER, ComponentKind::Collider, |c| {
        c.collider.is_some()
    }),
    (Has::EFFECT, ComponentKind::Effect, |c| c.effect.is_some()),
    (Has::DECAL, ComponentKind::Decal, |c| c.decal.is_some()),
    (Has::WATER, ComponentKind::Water, |c| c.water.is_some()),
    (Has::PATH, ComponentKind::Path, |c| c.path.is_some()),
    (Has::FINISH, ComponentKind::Finish, |c| c.finish.is_some()),
];

fn parts_of(components: &Components, change: Option<&Override>) -> Has {
    let found = KINDS.iter().filter(|(_, kind, has)| {
        let kept = || change.is_none_or(|change| !change.remove.contains(kind));
        change.is_some_and(|change| has(&change.set)) || has(components) && kept()
    });
    found.fold(Has::NOTHING, |all, (one, ..)| all | *one)
}

/// One object in a [`Roll`].
pub struct Listed {
    pub id: u64,
    pub has: Has,
    pub parent: Option<u64>,
    pub(super) world: DTransform,
}

impl Listed {
    /// The same as [`LevelEditor::world_matrix`].
    pub fn world_matrix(&self) -> DMat4 {
        self.world.to_mat4()
    }

    /// The same as [`LevelEditor::stands`].
    pub fn stands(&self) -> Transform {
        Transform {
            translation: self.world.translation.into(),
            rotation: narrow(self.world.rotation),
            scale: self.world.scale.into(),
        }
    }
}

/// See [`LevelEditor::roll`].
pub struct Roll {
    of: State,
    all: Vec<Listed>,
}

impl Roll {
    /// In the order of [`LevelEditor::objects`].
    pub fn all(&self) -> &[Listed] {
        &self.all
    }

    /// Those that have any of these.
    pub fn with(&self, has: Has) -> impl Iterator<Item = &Listed> {
        self.all.iter().filter(move |one| one.has.any(has))
    }
}

impl LevelEditor {
    /// Every object where it is now. It is made once for each [`Self::state`].
    pub fn roll(&self) -> Arc<Roll> {
        let of = self.state();
        let mut known = self.rolled.lock().unwrap_or_else(PoisonError::into_inner);
        match &*known {
            Some(known) if known.of == of => known.clone(),
            _ => {
                let all = self.list();
                known.insert(Arc::new(Roll { of, all })).clone()
            }
        }
    }

    fn list(&self) -> Vec<Listed> {
        let entities = self.level.entities.keys().chain(self.act.guests.keys());
        let mut all = Vec::with_capacity(self.level.entities.len());
        // Many have the same one above them.
        let mut above: Option<(u64, DTransform)> = None;
        for &id in entities {
            let Some(entity) = self.entity(id) else {
                continue;
            };
            let (has, hangs) = match &entity.content {
                Content::Own(components) => (
                    parts_of(components, None),
                    components.parent_joint.is_some(),
                ),
                Content::Instance(_) => (self.has(id), self.parent_joint(id).is_some()),
            };
            let tied = self.acted(id).is_some_and(|acted| acted.tie.is_some());
            let world = if hangs || tied {
                self.world(id)
            } else {
                let space = match (entity.parent, above) {
                    (None, _) => DTransform::IDENTITY,
                    (Some(parent), Some((known, space))) if parent == known => space,
                    (Some(parent), _) => {
                        let space = self.world(parent);
                        above = Some((parent, space));
                        space
                    }
                };
                let local = self.acted_local(id).unwrap_or(entity.transform);
                place(space, wide(local))
            };
            all.push(Listed {
                id,
                has,
                parent: entity.parent,
                world,
            });
            if matches!(entity.content, Content::Instance(_)) {
                all.extend(self.with_parts(id).skip(1).map(|id| Listed {
                    id,
                    has: self.has(id),
                    parent: self.parent(id),
                    world: self.world(id),
                }));
            }
        }
        all
    }

    fn has(&self, id: u64) -> Has {
        let made = self.made_of(id);
        made.map_or(Has::NOTHING, |(components, change)| {
            parts_of(components, change)
        })
    }
}
