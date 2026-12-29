//! Maps for what a picture looks up thousands of times. Nobody chooses these keys to be awkward, so they need no
//! defence against that.
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

pub(super) type Quick<K, V> = HashMap<K, V, BuildHasherDefault<Mixed>>;
pub(super) type QuickSet<K> = HashSet<K, BuildHasherDefault<Mixed>>;

/// Two lists of numbers that differ in one of them never have the same hash.
#[derive(Default)]
pub(super) struct Mixed(u64);

impl Mixed {
    const fn mix(&mut self, value: u64) {
        let mixed = (self.0 ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // A table looks at the lowest bits and at the highest, and the lowest have seen little yet.
        self.0 = mixed ^ (mixed >> 32);
    }
}

impl Hasher for Mixed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.mix(u64::from_le_bytes(*word));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.mix(u64::from_le_bytes(last));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.mix(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.mix(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.mix(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }

    fn write_isize(&mut self, value: isize) {
        self.mix(value as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hash;

    fn hash_of(what: impl Hash) -> u64 {
        let mut hash = Mixed::default();
        what.hash(&mut hash);
        hash.finish()
    }

    #[test]
    fn one_other_number_gives_another_hash() {
        let rows = [7_u32; 20];
        let mut all: QuickSet<u64> = [hash_of(rows)].into_iter().collect();
        for at in 0..rows.len() {
            for bit in 0..32 {
                let mut other = rows;
                other[at] ^= 1 << bit;
                assert!(all.insert(hash_of(other)));
            }
        }
        // And small ones do not end up in the same corner of a table.
        let low: QuickSet<u64> = (0..256_u32).map(|i| hash_of(i) & 255).collect();
        let high: QuickSet<u64> = (0..256_u32).map(|i| hash_of(i) >> 57).collect();
        assert!(
            low.len() > 100 && high.len() > 100,
            "{} {}",
            low.len(),
            high.len()
        );
    }
}
