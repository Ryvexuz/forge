//! One object in two worlds, as in a game on several computers. In one it
//! breaks by itself, and says which joints and pieces are gone. In the other it
//! is told, comes apart in the same way, and never breaks by its own.
//!
//! Loose clusters go by their first chunk: with the same joints broken, the
//! same chunks hang together in both worlds.

use super::{Broken, Cause, Destruction, Motion, Push, to_world};
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{Error, Id, World};
use std::collections::{BTreeMap, BTreeSet};

/// Which of a number of things something is true for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    len: usize,
    words: Vec<u64>,
}

impl Marks {
    pub fn new(len: usize) -> Self {
        Self {
            len,
            words: vec![0; len.div_ceil(64)],
        }
    }

    /// How many things there are, marked or not.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|word| *word == 0)
    }

    pub fn get(&self, at: usize) -> bool {
        self.words
            .get(at / 64)
            .is_some_and(|word| word >> (at % 64) & 1 != 0)
    }

    /// Returns false, and does nothing, if there is no such thing.
    pub fn set(&mut self, at: usize, to: bool) -> bool {
        let there = at < self.len;
        if let Some(word) = self.words.get_mut(at / 64).filter(|_| there) {
            *word = *word & !(1 << (at % 64)) | u64::from(to) << (at % 64);
        }
        there
    }

    /// What is marked, ascending.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(n, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                let bit = left.trailing_zeros();
                left &= left.wrapping_sub(1);
                (bit < 64).then_some(n * 64 + bit as usize)
            })
        })
    }
}

/// What another world says about an object.
#[derive(Debug, Clone, Copy)]
pub struct Told<'a> {
    /// See [`Destruction::broken_joints`].
    pub joints: &'a Marks,
    /// See [`Destruction::gone_chunks`].
    pub gone: &'a Marks,
    /// The first chunks of loose clusters that [`Destruction::guide`] moves.
    pub guided: &'a BTreeSet<usize>,
    /// It happened long ago: no dust, no sound, and what is neither held nor
    /// guided is not there any more.
    pub old: bool,
}

impl Destruction {
    /// Which joints of an object have given way.
    pub fn broken_joints(&self, object: u64) -> Option<Marks> {
        let entry = self.objects.get(&object)?;
        let mut out = Marks::new(entry.bonds.len());
        for joint in 0..entry.bonds.len() {
            if entry.graph.is_broken(joint) {
                out.set(joint, true);
            }
        }
        Some(out)
    }

    /// Which chunks of an object have been cleared away, or fade out now.
    pub fn gone_chunks(&self, object: u64) -> Option<Marks> {
        let entry = self.objects.get(&object)?;
        let mut there = Marks::new(entry.chunks.len());
        let mine = self.clusters.values().filter(|c| c.object == object);
        for &chunk in mine.filter(|c| c.fading.is_none()).flat_map(|c| &c.chunks) {
            there.set(chunk, true);
        }
        let mut out = Marks::new(entry.chunks.len());
        for chunk in (0..entry.chunks.len()).filter(|&c| !there.get(c)) {
            out.set(chunk, true);
        }
        Some(out)
    }

    /// Makes an object like it is in another world. From now on it breaks only
    /// when told. What came apart is in [`Destruction::breaks`] and
    /// [`Destruction::sounds`] until the next call or update.
    pub fn follow(&mut self, world: &mut World, object: u64, told: Told<'_>) -> Result<(), Error> {
        self.breaks.clear();
        self.sounds.clear();
        let entry = self
            .objects
            .get_mut(&object)
            .ok_or(Error::Unknown(object))?;
        if told.joints.len() != entry.bonds.len() || told.gone.len() != entry.chunks.len() {
            return Err(Error::Invalid("state of an object with other pieces"));
        }
        entry.guided = Some(told.guided.clone());
        entry.gone = told.gone.clone();
        let mut broken = Vec::new();
        let mut touched = BTreeSet::new();
        for bond in told.joints.iter() {
            if entry.graph.break_bond(bond).is_ok() {
                if let Ok(chunk) = entry.chunks.binary_search(&entry.bonds[bond].a) {
                    touched.insert(chunk);
                }
                broken.push(Broken {
                    object,
                    bond,
                    impulse: 0.0,
                    speed: 0.0,
                    cause: Cause::Script,
                });
            }
        }
        if !told.old {
            self.report(world, &broken);
        }
        let first_new = self.next;
        let mut shaken = BTreeSet::new();
        for body in self.bodies_of(object) {
            self.unchecked.remove(&body);
            self.checks.remove(&body);
            let cluster = self.clusters.get(&body);
            if cluster.is_some_and(|c| c.chunks.iter().any(|chunk| touched.contains(chunk))) {
                shaken.insert(body);
            }
        }
        self.queue(world, shaken)?;
        if told.old {
            // Found like this: it is all apart at once.
            let (limit, released) = (self.limits.release, self.released);
            self.limits.release = usize::MAX;
            let apart = self.release(world);
            (self.limits.release, self.released) = (limit, released);
            apart?;
        } else {
            self.release(world)?;
        }
        for body in self.bodies_of(object) {
            // What waits gets its say when it comes apart.
            if self.waiting.contains_key(&body) {
                continue;
            }
            let Some(cluster) = self.clusters.get_mut(&body) else {
                continue;
            };
            let first = cluster.chunks.first().copied().unwrap_or(0);
            let guided = told.guided.contains(&first);
            let loose = !cluster.anchored && !guided;
            if told.old && loose && body >= first_new {
                self.drop_bodies(world, &[body])?;
            } else if told.gone.get(first) {
                cluster.fading.get_or_insert(1.0);
            } else if !cluster.anchored && guided != cluster.guided {
                self.change_hands(world, body)?;
            }
        }
        Ok(())
    }

    fn bodies_of(&self, object: u64) -> Vec<Id> {
        let mine = self.clusters.iter().filter(|(_, c)| c.object == object);
        mine.map(|(&body, _)| body).collect()
    }

    /// Replaces a loose body that is guided from now on, or not any more.
    fn change_hands(&mut self, world: &mut World, body: Id) -> Result<(), Error> {
        let Some(old) = self.clusters.get(&body) else {
            return Ok(());
        };
        let motion = Self::motion(world, body, old)?;
        let (object, chunks) = (old.object, old.chunks.clone());
        let (age, fading) = (old.age, old.fading);
        world.remove(body)?;
        self.clusters.remove(&body);
        let new = self.spawn(world, object, chunks, motion, &[])?;
        if let Some(cluster) = self.clusters.get_mut(&new) {
            (cluster.age, cluster.fading) = (age, fading);
        }
        Ok(())
    }

    /// Sends guided clusters somewhere, by their first chunk: where their centre
    /// of mass should be, how they should be turned, and whether they jump
    /// there or push what is in the way.
    pub fn guide(
        &mut self,
        world: &mut World,
        object: u64,
        places: &BTreeMap<usize, (Transform, bool)>,
    ) -> Result<(), Error> {
        let mine = self.clusters.iter();
        for (&body, cluster) in mine.filter(|(_, c)| c.object == object && c.guided) {
            let first = cluster.chunks.first().copied().unwrap_or(0);
            let Some((to, jump)) = places.get(&first) else {
                continue;
            };
            let middle = DVec3::from_array(cluster.mass.centroid);
            let turned = Transform::new(Vec3::ZERO, to.rotation, Vec3::ONE);
            let at = to.translation - to_world(&turned, middle);
            match jump {
                true => world.teleport(body, at, to.rotation)?,
                false => world.set_transform(body, at, to.rotation)?,
            }
        }
        Ok(())
    }

    /// Throws the loose clusters of one object outwards, at up to `speed`.
    pub fn throw(
        &mut self,
        world: &mut World,
        object: u64,
        at: Vec3,
        radius: f32,
        speed: f32,
    ) -> Result<(), Error> {
        self.push(world, Some(object), &Push { at, radius, speed })
    }

    pub(super) fn motion(
        world: &World,
        body: Id,
        cluster: &super::Cluster,
    ) -> Result<Motion, Error> {
        let state = world.body(body).ok_or(Error::Unknown(body))?;
        Ok(Motion {
            transform: state.transform,
            velocity: state.velocity,
            spin: state.angular_velocity,
            centre: to_world(&state.transform, DVec3::from_array(cluster.mass.centroid)),
        })
    }
}
