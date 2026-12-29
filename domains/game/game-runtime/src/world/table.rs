//! Things by the number of their entity, where one is looked up far more often than all are gone
//! through.
//!
//! A step looks entities up hundreds of thousands of times. In a tree that takes several jumps
//! through memory each time, here it takes one or two. Going through all is still in ascending
//! order.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use game_script::EntityId;

/// Spreads numbers that are often close to each other.
#[derive(Clone, Default)]
pub struct Spread(u64);

impl Hasher for Spread {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64((*byte).into());
        }
    }

    fn write_u64(&mut self, number: u64) {
        let wide = u128::from(self.0 ^ number) * 0x9e37_79b9_7f4a_7c15;
        self.0 = (wide >> 64) as u64 ^ wide as u64;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub type Scatter = BuildHasherDefault<Spread>;

/// The same without any order.
pub type Loosely<T> = HashMap<EntityId, T, Scatter>;

#[derive(Debug)]
pub struct Table<T> {
    /// Where in `slots` each is.
    places: Loosely<u32>,
    /// The same in order.
    order: BTreeMap<EntityId, u32>,
    /// Boxed, so that growing moves only pointers.
    slots: Vec<Option<Box<T>>>,
    free: Vec<u32>,
}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self {
            places: HashMap::default(),
            order: BTreeMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> Table<T> {
    pub fn get(&self, id: EntityId) -> Option<&T> {
        self.slots[*self.places.get(&id)? as usize].as_deref()
    }

    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut T> {
        self.slots[*self.places.get(&id)? as usize].as_deref_mut()
    }

    /// In ascending order.
    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &T)> {
        let all = self.order.iter();
        all.filter_map(|(id, at)| Some((*id, self.slots[*at as usize].as_deref()?)))
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The place for `id`, which may be empty yet.
    fn slot(&mut self, id: EntityId) -> &mut Option<Box<T>> {
        let at = match self.places.get(&id) {
            Some(at) => *at,
            None => {
                let at = self.free.pop().unwrap_or(self.slots.len() as u32);
                if at as usize == self.slots.len() {
                    self.slots.push(None);
                }
                self.places.insert(id, at);
                self.order.insert(id, at);
                at
            }
        };
        &mut self.slots[at as usize]
    }

    pub fn get_or_insert_with(&mut self, id: EntityId, new: impl FnOnce() -> T) -> &mut T {
        self.slot(id).get_or_insert_with(|| Box::new(new()))
    }

    /// Returns what was there before.
    pub fn insert(&mut self, id: EntityId, thing: T) -> Option<T> {
        self.slot(id).replace(Box::new(thing)).map(|old| *old)
    }

    pub fn remove(&mut self, id: EntityId) -> Option<T> {
        let at = self.places.remove(&id)?;
        self.order.remove(&id);
        self.free.push(at);
        self.slots[at as usize].take().map(|thing| *thing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_like_a_tree() {
        let (mut table, mut tree) = (Table::default(), BTreeMap::new());
        let mut number = 1_u64;
        for step in 0..5_000_u64 {
            number = number
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            // Numbers of the level, and of what came into being later.
            let id = (number >> 40) % 300 + (number >> 63 << 50);
            match (number >> 33) % 3 {
                0 => assert_eq!(table.remove(id), tree.remove(&id)),
                1 => assert_eq!(table.insert(id, step), tree.insert(id, step)),
                _ => {
                    let (one, other) = (table.get_mut(id), tree.get_mut(&id));
                    assert_eq!(one, other);
                    if let (Some(one), Some(other)) = (one, other) {
                        *one += 1;
                        *other += 1;
                    }
                }
            }
            assert_eq!(table.get(id), tree.get(&id));
            assert_eq!(
                (table.len(), table.is_empty()),
                (tree.len(), tree.is_empty())
            );
        }
        assert!(tree.len() > 100, "{}", tree.len());
        assert!(table.iter().eq(tree.iter().map(|(id, thing)| (*id, thing))));
        // Places of what is gone are used again.
        assert!(table.slots.len() <= 600, "{}", table.slots.len());
    }
}
