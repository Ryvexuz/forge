//! What has happened to a breakable object since it was added: which bonds are
//! broken or weakened and where its clusters are. The asset itself is not in
//! it; a restore is given the same one again.

use super::{Cluster, Destruction, Motion, to_world};
use crate::bytes::{LoadError, Reader, Writer};
use crate::material::Breakable;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_physics::{Error, World};
use std::collections::BTreeMap;
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"BSBROKE\0";
const VERSION: u32 = 1;
const MAX_BYTES: usize = 64 << 20;

/// One cluster as it was saved.
struct Saved {
    first: usize,
    transform: Transform,
    velocity: Vec3,
    spin: Vec3,
    age: f32,
    fading: Option<f32>,
}

impl Destruction {
    /// How an object stands, for a saved game. Call it after
    /// [`Destruction::update`]: blows and cuts still waiting are not in it.
    pub fn save(&self, world: &World, object: u64) -> Result<Vec<u8>, Error> {
        let entry = self.objects.get(&object).ok_or(Error::Unknown(object))?;
        let mut w = Writer::new(MAGIC, VERSION);
        w.size(entry.chunks.len());
        w.size(entry.bonds.len());
        let damaged: Vec<(usize, f64)> = entry
            .bonds
            .iter()
            .enumerate()
            .filter_map(|(i, bond)| {
                let left = if entry.graph.is_broken(i) {
                    0.0
                } else {
                    entry.graph.strength(i)?
                };
                (left < entry.asset.strength(bond.level)).then_some((i, left))
            })
            .collect();
        w.size(damaged.len());
        for (bond, left) in damaged {
            w.size(bond);
            w.f64(left);
        }
        let mine: Vec<(u64, &Cluster)> = self
            .clusters
            .iter()
            .filter(|(_, c)| c.object == object)
            .map(|(&body, c)| (body, c))
            .collect();
        // What waits to come apart is written as the clusters it will be, so
        // a game saved in between loads with all of it apart.
        let mut found = Vec::new();
        for (body, cluster) in mine {
            let state = world.body(body).ok_or(Error::Unknown(body))?;
            let first = cluster.chunks.first().copied().unwrap_or(0);
            let Some(pushes) = self.waiting.get(&body) else {
                found.push((first, state.velocity, state, cluster));
                continue;
            };
            let from = Self::motion(world, body, cluster)?;
            for group in entry.groups(&cluster.chunks) {
                let mass = entry.mass(&group);
                let middle = to_world(&state.transform, DVec3::from_array(mass.centroid));
                let velocity = if entry.anchored(&group) {
                    Vec3::ZERO
                } else {
                    let start = from.at(middle);
                    pushes
                        .iter()
                        .fold(start, |v, push| push.throws(&mass, &state.transform, v))
                };
                found.push((group[0], velocity, state, cluster));
            }
        }
        w.size(found.len());
        for (first, velocity, state, cluster) in found {
            w.size(first);
            w.vec3(state.transform.translation);
            let q = state.transform.rotation;
            [q.x, q.y, q.z, q.w].into_iter().for_each(|v| w.f32(v));
            w.vec3(velocity);
            w.vec3(state.angular_velocity);
            w.f32(cluster.age);
            w.u8(cluster.fading.is_some().into());
            w.f32(cluster.fading.unwrap_or(1.0));
        }
        Ok(w.0)
    }

    /// Puts an object back into the world as [`Destruction::save`] found it,
    /// with the asset it was saved from. Debris cleared before the save stays
    /// gone. The data may come from anyone; if any of it is wrong, nothing is
    /// added.
    pub fn restore(
        &mut self,
        world: &mut World,
        object: u64,
        asset: Arc<Breakable>,
        saved: &[u8],
    ) -> Result<(), LoadError> {
        if self.objects.contains_key(&object) {
            return Err(Error::Exists(object).into());
        }
        let mut entry = self.prepare(asset)?;
        let mut r = Reader::new(saved, MAGIC, VERSION, MAX_BYTES)?;
        let chunks = entry.chunks.len();
        if r.u32()? as usize != chunks || r.u32()? as usize != entry.bonds.len() {
            return Err(LoadError::Invalid("state for another asset"));
        }
        let damaged = r.count(12, entry.bonds.len(), "damaged bonds")?;
        let mut after = 0;
        for _ in 0..damaged {
            let bond = r.index(entry.bonds.len(), "bond")?;
            let left = r.f64()?;
            let whole = entry.asset.strength(entry.bonds[bond].level);
            if bond < after || !(0.0..whole).contains(&left) {
                return Err(LoadError::Invalid("bond damage"));
            }
            after = bond + 1;
            entry
                .graph
                .set_strength(bond, left)
                .map_err(|_| LoadError::Invalid("bond damage"))?;
        }
        let all: Vec<usize> = (0..chunks).collect();
        let mut groups: BTreeMap<usize, Vec<usize>> =
            entry.groups(&all).into_iter().map(|g| (g[0], g)).collect();
        let count = r.count(4 + 12 + 16 + 24 + 9, chunks, "clusters")?;
        let mut found = Vec::with_capacity(count);
        for _ in 0..count {
            let first = r.index(chunks, "cluster")?;
            let group = groups.remove(&first).ok_or(LoadError::Invalid("cluster"))?;
            let translation = r.vec3()?;
            let turn = Quat {
                x: r.f32()?,
                y: r.f32()?,
                z: r.f32()?,
                w: r.f32()?,
            };
            let length = turn.x * turn.x + turn.y * turn.y + turn.z * turn.z + turn.w * turn.w;
            if (length - 1.0).abs() > 0.01 {
                return Err(LoadError::Invalid("rotation"));
            }
            let (velocity, spin, age) = (r.vec3()?, r.vec3()?, r.f32()?);
            let (fades, opacity) = (r.flag()?, r.f32()?);
            if age < 0.0 || !(0.0..=1.0).contains(&opacity) {
                return Err(LoadError::Invalid("debris age"));
            }
            let record = Saved {
                first,
                transform: Transform::new(translation, turn, Vec3::ONE),
                velocity,
                spin,
                age,
                fading: fades.then_some(opacity),
            };
            found.push((record, group));
        }
        r.end()?;

        self.objects.insert(object, entry);
        for (record, group) in found {
            debug_assert_eq!(record.first, group[0]);
            let entry = &self.objects[&object];
            let centre = DVec3::from_array(entry.mass(&group).centroid);
            let motion = Motion {
                transform: record.transform,
                velocity: record.velocity,
                spin: record.spin,
                centre: to_world(&record.transform, centre),
            };
            match self.spawn(world, object, group, motion, &[]) {
                Ok(body) => {
                    if let Some(cluster) = self.clusters.get_mut(&body) {
                        cluster.age = record.age;
                        cluster.fading = record.fading;
                    }
                }
                Err(e) => {
                    self.remove(world, object)?;
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }
}
