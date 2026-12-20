//! BK-tree over Levenshtein distance for bounded identifier suggestions.
//!
//! A [`BkTree`] stores a set of words and answers "which stored words are
//! within edit distance `t` of this query?" and "which `k` stored words are
//! closest to this query?". Distances are counted over Unicode scalar values
//! (`char`s), so `café` and `cafe` are one edit apart.
//!
//! Pruning uses the triangle inequality: when the query is at distance `d`
//! from a node, only children whose edge label lies in `[d - t, d + t]` can
//! hold a match. Results are always identical to a brute-force linear scan
//! and are returned sorted by `(distance, word)`, so the output never depends
//! on insertion order. Words are capped at [`MAX_WORD_CHARS`] characters so
//! each distance computation stays bounded. Nothing here panics.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
use std::fmt;

/// Longest word, in `char`s, that [`BkTree::insert`] accepts.
pub const MAX_WORD_CHARS: usize = 256;

/// Why a word was rejected by [`BkTree::insert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BkError {
    /// The word was empty.
    EmptyWord,
    /// The word had more than `max` characters.
    TooLong {
        /// The character limit that was exceeded.
        max: usize,
    },
}

impl fmt::Display for BkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyWord => f.write_str("bk-tree word must not be empty"),
            Self::TooLong { max } => write!(f, "bk-tree word exceeds {max} characters"),
        }
    }
}

impl std::error::Error for BkError {}

/// One search result: a stored word and its edit distance from the query.
///
/// Ordered by `(distance, word)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Match {
    /// Edit distance from the query.
    pub distance: usize,
    /// The stored word.
    pub word: String,
}

#[derive(Debug, Clone)]
struct Node {
    word: String,
    /// Edge label (distance to this node's word) -> child node index.
    children: BTreeMap<usize, usize>,
}

/// A BK-tree of distinct, non-empty words of at most [`MAX_WORD_CHARS`] chars.
#[derive(Debug, Clone, Default)]
pub struct BkTree {
    /// Node 0 is the root when the tree is non-empty.
    nodes: Vec<Node>,
}

/// Levenshtein edit distance over Unicode scalar values.
///
/// Uses a two-row dynamic program: `O(n * m)` time, `O(min(n, m))` memory.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    // Keep the shorter string along the row to minimise memory.
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if short.is_empty() {
        return long.len();
    }
    let mut prev: Vec<usize> = (0..=short.len()).collect();
    let mut cur: Vec<usize> = vec![0; short.len() + 1];
    for (i, &lc) in long.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &sc) in short.iter().enumerate() {
            let substitution = prev[j] + usize::from(lc != sc);
            let deletion = prev[j + 1] + 1;
            let insertion = cur[j] + 1;
            cur[j + 1] = substitution.min(deletion).min(insertion);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[short.len()]
}

impl BkTree {
    /// Creates an empty tree.
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Number of stored words.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// True when no words are stored.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Inserts `word`. Returns `Ok(false)` if it was already present.
    pub fn insert(&mut self, word: &str) -> Result<bool, BkError> {
        validate(word)?;
        if self.nodes.is_empty() {
            self.nodes.push(Node {
                word: word.to_owned(),
                children: BTreeMap::new(),
            });
            return Ok(true);
        }
        let mut cur = 0usize;
        loop {
            let Some(node) = self.nodes.get(cur) else {
                // Unreachable for a well-formed tree; fail closed.
                return Ok(false);
            };
            let d = levenshtein(word, &node.word);
            if d == 0 {
                return Ok(false);
            }
            match node.children.get(&d) {
                Some(&next) => cur = next,
                None => {
                    let idx = self.nodes.len();
                    self.nodes.push(Node {
                        word: word.to_owned(),
                        children: BTreeMap::new(),
                    });
                    if let Some(parent) = self.nodes.get_mut(cur) {
                        parent.children.insert(d, idx);
                    }
                    return Ok(true);
                }
            }
        }
    }

    /// True when `word` is stored in the tree.
    pub fn contains(&self, word: &str) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        let mut cur = 0usize;
        while let Some(node) = self.nodes.get(cur) {
            let d = levenshtein(word, &node.word);
            if d == 0 {
                return true;
            }
            match node.children.get(&d) {
                Some(&next) => cur = next,
                None => return false,
            }
        }
        false
    }

    /// All stored words within `max_dist` edits of `query`, sorted by
    /// `(distance, word)`.
    pub fn search(&self, query: &str, max_dist: usize) -> Vec<Match> {
        let mut out = Vec::new();
        if self.nodes.is_empty() {
            return out;
        }
        let mut stack = vec![0usize];
        while let Some(idx) = stack.pop() {
            let Some(node) = self.nodes.get(idx) else {
                continue;
            };
            let d = levenshtein(query, &node.word);
            if d <= max_dist {
                out.push(Match {
                    distance: d,
                    word: node.word.clone(),
                });
            }
            let lo = d.saturating_sub(max_dist);
            let hi = d.saturating_add(max_dist);
            stack.extend(node.children.range(lo..=hi).map(|(_, &child)| child));
        }
        out.sort();
        out
    }

    /// The `k` stored words closest to `query`, sorted by `(distance, word)`.
    ///
    /// Ties at the cut-off are broken by the lexicographically smaller word.
    pub fn nearest(&self, query: &str, k: usize) -> Vec<Match> {
        if k == 0 || self.nodes.is_empty() {
            return Vec::new();
        }
        // Max-heap of the best `k` so far; its top is the current worst.
        let mut best: BinaryHeap<Match> = BinaryHeap::new();
        let mut stack = vec![0usize];
        while let Some(idx) = stack.pop() {
            let Some(node) = self.nodes.get(idx) else {
                continue;
            };
            let d = levenshtein(query, &node.word);
            let candidate = Match {
                distance: d,
                word: node.word.clone(),
            };
            if best.len() < k {
                best.push(candidate);
            } else if best
                .peek()
                .is_some_and(|worst| candidate.cmp(worst) == Ordering::Less)
            {
                best.pop();
                best.push(candidate);
            }
            // A word at the worst distance can still win on the word tie-break,
            // so the radius includes the worst distance itself.
            let radius = if best.len() < k {
                usize::MAX
            } else {
                best.peek().map_or(usize::MAX, |worst| worst.distance)
            };
            let lo = d.saturating_sub(radius);
            let hi = d.saturating_add(radius);
            stack.extend(node.children.range(lo..=hi).map(|(_, &child)| child));
        }
        best.into_sorted_vec()
    }
}

fn validate(word: &str) -> Result<(), BkError> {
    if word.is_empty() {
        return Err(BkError::EmptyWord);
    }
    if word.chars().nth(MAX_WORD_CHARS).is_some() {
        return Err(BkError::TooLong {
            max: MAX_WORD_CHARS,
        });
    }
    Ok(())
}
