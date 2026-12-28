//! The texts of a language by key. Copies share what they have in common, so an editor can keep
//! hundreds of them to undo steps.

use std::ops::Index;
use std::sync::Arc;

use crate::table::Entry;

/// Entries in a row that are copied together.
const MOST: usize = 128;

type Part = Vec<(String, Entry)>;

/// Texts in the order of their keys.
#[derive(Clone, Debug, Default)]
pub struct Texts {
    /// None of them is empty.
    parts: Vec<Arc<Part>>,
}

impl Texts {
    /// The part that a key is or would be in, and where: `Err` if it is not there.
    fn find(&self, key: &str) -> (usize, Result<usize, usize>) {
        let ends_before = |part: &Arc<Part>| part.last().is_some_and(|(last, _)| **last < *key);
        let at = self.parts.partition_point(ends_before);
        // What comes after everything else goes into the last part.
        let at = at.min(self.parts.len().saturating_sub(1));
        let place = (self.parts.get(at)).map_or(Err(0), |part| {
            part.binary_search_by(|(k, _)| (**k).cmp(key))
        });
        (at, place)
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        let (part, at) = self.find(key);
        Some(&self.parts.get(part)?.get(at.ok()?)?.1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Entry> {
        let (part, at) = self.find(key);
        let part = Arc::make_mut(self.parts.get_mut(part)?);
        Some(&mut part.get_mut(at.ok()?)?.1)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.find(key).1.is_ok()
    }

    pub fn len(&self) -> usize {
        self.parts.iter().map(|part| part.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Puts a text in and returns the one that it takes the place of.
    pub fn insert(&mut self, key: String, entry: Entry) -> Option<Entry> {
        let (at, place) = self.find(&key);
        if self.parts.is_empty() {
            self.parts.push(Arc::default());
        }
        let part = Arc::make_mut(&mut self.parts[at]);
        match place {
            Ok(place) => return Some(std::mem::replace(&mut part[place].1, entry)),
            Err(place) => part.insert(place, (key, entry)),
        }
        if part.len() > MOST {
            let rest = part.split_off(MOST / 2);
            self.parts.insert(at + 1, Arc::new(rest));
        }
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<Entry> {
        let (at, place) = self.find(key);
        let place = place.ok()?;
        let part = Arc::make_mut(&mut self.parts[at]);
        let (_, entry) = part.remove(place);
        if part.is_empty() {
            self.parts.remove(at);
        }
        Some(entry)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Entry)> {
        let all = self.parts.iter().flat_map(|part| part.iter());
        all.map(|(key, entry)| (key, entry))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(key, _)| key)
    }
}

impl FromIterator<(String, Entry)> for Texts {
    fn from_iter<I: IntoIterator<Item = (String, Entry)>>(all: I) -> Self {
        let mut texts = Self::default();
        for (key, entry) in all {
            texts.insert(key, entry);
        }
        texts
    }
}

impl Index<&str> for Texts {
    type Output = Entry;

    fn index(&self, key: &str) -> &Entry {
        let entry = self.get(key);
        entry.unwrap_or_else(|| panic!("there is no text `{key}`"))
    }
}

/// Copies with few differences are compared quickly.
impl PartialEq for Texts {
    fn eq(&self, other: &Self) -> bool {
        let (mut a, mut b) = (&self.parts[..], &other.parts[..]);
        while let ([first, rest @ ..], [other, others @ ..]) = (a, b)
            && Arc::ptr_eq(first, other)
        {
            (a, b) = (rest, others);
        }
        while let ([rest @ .., last], [others @ .., other]) = (a, b)
            && Arc::ptr_eq(last, other)
        {
            (a, b) = (rest, others);
        }
        let all = |parts: &[Arc<Part>]| parts.iter().map(|part| part.len()).sum::<usize>();
        let same = || {
            let (a, b) = (
                a.iter().flat_map(|p| p.iter()),
                b.iter().flat_map(|p| p.iter()),
            );
            a.eq(b)
        };
        all(a) == all(b) && same()
    }
}

impl Eq for Texts {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn it_is_a_map_whatever_happens_to_it() {
        let mut texts = Texts::default();
        let mut plain = BTreeMap::new();
        // The same numbers in every run.
        let mut state = 1_u64;
        let mut random = |below: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % below
        };
        for step in 0..20_000 {
            let key = format!("key.{}", random(700));
            // First it grows, later it gets smaller.
            if random(10) < if step < 10_000 { 7 } else { 3 } {
                let entry = Entry::new(&step.to_string());
                assert_eq!(
                    texts.insert(key.clone(), entry.clone()),
                    plain.insert(key, entry)
                );
            } else {
                assert_eq!(texts.remove(&key), plain.remove(&key));
            }
            assert!(
                texts
                    .parts
                    .iter()
                    .all(|part| (1..=MOST).contains(&part.len()))
            );
            if step % 500 == 0 {
                assert!(texts.iter().eq(plain.iter()), "step {step}");
                assert_eq!(
                    (texts.len(), texts.is_empty()),
                    (plain.len(), plain.is_empty())
                );
                for number in 0..700 {
                    let key = format!("key.{number}");
                    assert_eq!(texts.get(&key), plain.get(&key), "{key}");
                    assert_eq!(texts.contains_key(&key), plain.contains_key(&key));
                }
            }
        }
        for key in plain.keys() {
            assert!(texts.remove(key).is_some());
        }
        assert_eq!(texts, Texts::default());
        assert!(texts.is_empty() && texts.get("a").is_none() && texts.remove("a").is_none());
    }

    #[test]
    fn copies_share_what_is_the_same() {
        let texts: Texts = (0..5000)
            .map(|number| (format!("{number:05}"), Entry::new("x")))
            .collect();
        let mut other = texts.clone();
        other.get_mut("02500").unwrap().text = "y".into();
        let shared = texts.parts.iter().zip(&other.parts);
        let own = shared.filter(|(a, b)| !Arc::ptr_eq(a, b)).count();
        assert_eq!(own, 1);
        assert_ne!(texts, other);
        assert_eq!(texts["02500"].text, "x");
        other.get_mut("02500").unwrap().text = "x".into();
        assert_eq!(texts, other);
        // Divided in other places, but the same texts.
        for number in 0..200 {
            other.insert(format!("02500.{number:03}"), Entry::new("more"));
        }
        assert_ne!(texts, other);
        for number in 0..200 {
            other.remove(&format!("02500.{number:03}")).unwrap();
        }
        assert_eq!(texts, other);
        assert_eq!(other, texts);
    }
}
