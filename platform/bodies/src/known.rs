//! Pairs of numbers, to ask very often whether one is there: which colliders have a contact already.
//!
//! Follows the idea of Box3D's `table.c` (MIT, © Erin Catto). Places are looked for one after the other
//! from where a pair belongs, and at least half are free, so nearly every question is answered by one
//! line of the cache, and which one is known early enough to ask for it in advance. Nobody goes through
//! all of them, so in which order they lie changes nothing.

/// Two different numbers, the lower one in front. Zero is no pair, and marks a free place.
pub fn key(a: u32, b: u32) -> u64 {
    u64::from(a.min(b)) << 32 | u64::from(a.max(b))
}

#[derive(Debug, Clone, Default)]
pub struct Known {
    /// None, or as many as a power of two.
    places: Vec<u64>,
    count: usize,
}

const FEWEST: usize = 64;

impl Known {
    fn place(&self, key: u64) -> usize {
        // The highest bits of the product depend on all bits of the key.
        let mixed = (key ^ key >> 32).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (mixed >> (64 - self.places.len().trailing_zeros())) as usize
    }

    /// Where it is, or the free place where it would be.
    fn find(&self, key: u64) -> usize {
        let mut at = self.place(key);
        while self.places[at] != key && self.places[at] != 0 {
            at = (at + 1) & (self.places.len() - 1);
        }
        at
    }

    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn has(&self, key: u64) -> bool {
        self.count > 0 && self.places[self.find(key)] == key
    }

    /// Asks for the memory that [`Known::has`] will need.
    #[inline]
    pub fn soon(&self, key: u64) {
        if self.count > 0 {
            crate::shared::fetch(&self.places[self.place(key)], 0..1);
        }
    }

    pub fn add(&mut self, key: u64) {
        debug_assert_ne!(key, 0);
        self.make_room(1);
        let at = self.find(key);
        self.count += usize::from(self.places[at] == 0);
        self.places[at] = key;
    }

    /// Makes room for so many more at once.
    pub fn make_room(&mut self, more: usize) {
        let need = 2 * (self.count + more);
        if need > self.places.len() {
            let more = need.next_power_of_two().max(FEWEST);
            let old = std::mem::replace(&mut self.places, vec![0; more]);
            for key in old.into_iter().filter(|&key| key != 0) {
                let at = self.find(key);
                self.places[at] = key;
            }
        }
    }

    pub fn remove(&mut self, key: u64) {
        if !self.has(key) {
            return;
        }
        let mut free = self.find(key);
        self.count -= 1;
        self.places[free] = 0;
        // Whoever had to go on because of it may move up, so that no search ends too early.
        let last = self.places.len() - 1;
        let mut at = free;
        loop {
            at = (at + 1) & last;
            let key = self.places[at];
            if key == 0 {
                return;
            }
            let from_home = at.wrapping_sub(self.place(key)) & last;
            if from_home >= at.wrapping_sub(free) & last {
                self.places[free] = key;
                self.places[at] = 0;
                free = at;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::Dice;
    use std::collections::BTreeSet;

    #[test]
    fn it_knows_what_a_set_knows() {
        let mut dice = Dice::new(5);
        let (mut known, mut set) = (Known::default(), BTreeSet::new());
        for i in 0..40_000 {
            // Few numbers, so that pairs come again, and far more added than removed at first.
            let [a, b] = [dice.below(150) as u32, 150 + dice.below(150) as u32];
            let key = key(a, b);
            assert_eq!(known.has(key), set.contains(&key));
            if dice.below(if i < 20_000 { 3 } else { 2 }) == 0 {
                known.remove(key);
                set.remove(&key);
            } else {
                known.add(key);
                set.insert(key);
            }
            assert_eq!(known.len(), set.len());
        }
        for a in 0..150 {
            for b in 150..300 {
                assert_eq!(known.has(key(b, a)), set.contains(&key(a, b)));
            }
        }
    }
}
