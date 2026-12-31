//! The order of triangles and vertices in which a graphics card has least to do.
//!
//! Triangles follow each other by how many of their corners are still at hand and how few others need those, as in Forsyth,
//! "Linear-Speed Vertex Cache Optimisation" (2006), with the numbers that Arseny Kapoulkine found for the cards of today
//! (meshoptimizer, MIT). Groups of them that lie outside come before those inside, so that these are hidden when they are
//! drawn: Sander, Nehab and Barczak, "Fast Triangle Reordering for Vertex Locality and Reduced Overdraw" (2007).
use crate::quant::{add3, cross3, dot3, scale3, sub3};

type V3 = [f32; 3];
const NONE: u32 = u32::MAX;

/// How many vertices a card has at hand, more or less.
const HAND: usize = 16;
/// What a corner is worth by when it was used last, in thousandths. The first is for those that are no longer at hand.
const RECENT: [u32; HAND + 1] = [
    0, 779, 791, 789, 981, 843, 726, 847, 882, 867, 799, 642, 613, 600, 568, 372, 234,
];
/// And by how many triangles still need it. The last is for more as well.
const NEEDED: [u32; 9] = [0, 995, 713, 450, 404, 59, 5, 147, 6];

/// A vertex while triangles are put in order.
#[derive(Clone, Copy, Default)]
struct Corner {
    /// Its triangles that are not in the order yet: where they begin and how many.
    start: u32,
    count: u32,
    worth: u32,
}

fn worth(recent: usize, count: u32) -> u32 {
    RECENT[recent] + NEEDED[(count as usize).min(NEEDED.len() - 1)]
}

/// The triangles in an order in which each needs few vertices that were not used just before.
///
/// # Panics
/// If an index has no vertex.
pub(crate) fn triangles(indices: &[[u32; 3]], vertices: usize) -> Vec<[u32; 3]> {
    let mut corners = vec![Corner::default(); vertices];
    for i in indices.as_flattened() {
        corners[*i as usize].count += 1;
    }
    let mut start = 0;
    for corner in &mut corners {
        corner.start = start;
        start += corner.count;
        corner.worth = worth(0, corner.count);
        corner.count = 0;
    }
    // The triangles around each of them.
    let mut around = vec![0; start as usize];
    for (t, own) in (0..).zip(indices) {
        for i in own {
            let corner = &mut corners[*i as usize];
            around[(corner.start + corner.count) as usize] = t;
            corner.count += 1;
        }
    }
    let sum = |t: &[u32; 3]| t.iter().map(|i| corners[*i as usize].worth).sum();
    // What each triangle is worth, or nothing once it is in the order.
    let mut values: Vec<u32> = indices.iter().map(sum).collect();
    let mut out = Vec::with_capacity(indices.len());
    // The vertices that were used last come first. The others of the card follow, and up to three that go.
    let (mut hand, mut now, mut held) = ([0_u32; HAND + 3], [0_u32; HAND + 3], 0);
    let (mut next, mut first) = (NONE, 0);
    loop {
        if next == NONE {
            // Nothing that is at hand is needed any more.
            while first < values.len() && values[first] == 0 {
                first += 1;
            }
            if first == values.len() {
                return out;
            }
            next = first as u32;
        }
        let own = indices[next as usize];
        out.push(own);
        values[next as usize] = 0;
        now[..3].copy_from_slice(&own);
        let [a, b, c] = own;
        let mut count = 3;
        for i in &hand[..held] {
            // The last may already be one too many, but then it is one of these.
            now[count.min(HAND + 2)] = *i;
            count += usize::from(*i != a && *i != b && *i != c);
        }
        for i in own {
            let corner = &mut corners[i as usize];
            let (start, left) = (corner.start as usize, corner.count as usize);
            let all = &mut around[start..start + left];
            // One that has the same corner twice is there twice.
            if let Some(at) = all.iter().position(|t| *t == next) {
                all.swap(at, left - 1);
                corner.count -= 1;
            }
        }
        let mut best = (0, NONE);
        for (at, i) in now[..count].iter().enumerate() {
            let corner = &mut corners[*i as usize];
            if corner.count == 0 {
                continue;
            }
            let new = worth(if at < HAND { at + 1 } else { 0 }, corner.count);
            let more = new.wrapping_sub(corner.worth);
            corner.worth = new;
            for t in &around[corner.start as usize..][..corner.count as usize] {
                let value = &mut values[*t as usize];
                *value = value.wrapping_add(more);
                if *value > best.0 {
                    best = (*value, *t);
                }
            }
        }
        held = count.min(HAND);
        std::mem::swap(&mut hand, &mut now);
        next = best.1;
    }
}

/// Which vertices a card has at hand if it forgets the oldest first.
pub(crate) struct Hand {
    /// When each one came, counting vertices.
    came: Vec<u32>,
    now: u32,
}

impl Hand {
    pub fn new(vertices: usize) -> Self {
        Self {
            came: vec![0; vertices],
            now: HAND as u32 + 1,
        }
    }

    /// Takes the corners of a triangle and says how many were not there.
    pub fn take(&mut self, own: [u32; 3]) -> u32 {
        let mut new = 0;
        for i in own {
            let came = &mut self.came[i as usize];
            if self.now - *came > HAND as u32 {
                *came = self.now;
                self.now += 1;
                new += 1;
            }
        }
        new
    }

    fn forget(&mut self) {
        self.now += HAND as u32 + 1;
    }

    /// How many vertices were ever there.
    pub fn met(&self) -> usize {
        self.came.iter().filter(|came| **came > 0).count()
    }
}

/// Where groups of triangles begin that may be drawn in any order, if a card may take `more` times as many vertices.
fn groups(indices: &[[u32; 3]], vertices: usize, more: f32) -> Vec<usize> {
    let mut hand = Hand::new(vertices);
    // Where nothing was at hand something new begins anyway.
    let mut hard: Vec<usize> = Vec::new();
    for (t, own) in indices.iter().enumerate() {
        if hand.take(*own) == 3 || t == 0 {
            hard.push(t);
        }
    }
    hard.push(indices.len());
    let mut out = Vec::new();
    for part in hard.windows(2) {
        let own = &indices[part[0]..part[1]];
        hand.forget();
        let all: u32 = own.iter().map(|t| hand.take(*t)).sum();
        let enough = more * all as f32 / own.len() as f32;
        hand.forget();
        let begin = out.len();
        out.push(part[0]);
        let (mut new, mut count) = (0, 0);
        for (t, own) in (part[0]..).zip(own) {
            new += hand.take(*own);
            count += 1;
            if new as f32 <= enough * count as f32 {
                out.push(t + 1);
                hand.forget();
                (new, count) = (0, 0);
            }
        }
        // The last has too few triangles for what it needs, or none.
        if out.len() > begin + 1 {
            out.pop();
        }
    }
    out
}

/// Triangles that come from [`triangles`] in groups, those that lie outside and look away from the middle first. A card then
/// takes at most about `more` times as many vertices.
pub(crate) fn outside_first(indices: &[[u32; 3]], positions: &[V3], more: f32) -> Vec<[u32; 3]> {
    let mut begins = groups(indices, positions.len(), more);
    begins.push(indices.len());
    let sum = positions.iter().fold([0.0; 3], |sum, p| add3(sum, *p));
    let middle = scale3(sum, 1.0 / positions.len().max(1) as f32);
    let outside = |own: &[[u32; 3]]| {
        let (mut at, mut way, mut area) = ([0.0; 3], [0.0; 3], 0.0);
        for t in own {
            let [a, b, c] = t.map(|i| positions[i as usize]);
            let n = cross3(sub3(b, a), sub3(c, a));
            let twice = dot3(n, n).sqrt();
            at = add3(at, scale3(add3(add3(a, b), c), twice / 3.0));
            way = add3(way, n);
            area += twice;
        }
        let long = dot3(way, way).sqrt();
        if area > 0.0 && long > 0.0 {
            dot3(sub3(scale3(at, 1.0 / area), middle), way) / long
        } else {
            0.0
        }
    };
    // The furthest out first, and of the same the first. Numbers sort like this once all bits of those below nought are the
    // other way round.
    let key = |(i, w): (u64, &[usize])| {
        let bits = outside(&indices[w[0]..w[1]]).to_bits();
        let up = if bits >> 31 == 0 {
            bits | 1 << 31
        } else {
            !bits
        };
        u64::from(!up) << 32 | i
    };
    let mut order: Vec<u64> = (0..).zip(begins.windows(2)).map(key).collect();
    order.sort_unstable();
    let mut out = Vec::with_capacity(indices.len());
    for key in order {
        let i = key as u32 as usize;
        out.extend_from_slice(&indices[begins[i]..begins[i + 1]]);
    }
    out
}

/// Gives the vertices numbers in the order in which triangles come to them. Says which each one was; those that no triangle
/// has are left out.
pub(crate) fn vertices(indices: &mut [[u32; 3]], count: usize) -> Vec<u32> {
    let mut known = vec![NONE; count];
    let mut was = Vec::with_capacity(count);
    for i in indices.as_flattened_mut() {
        let known = &mut known[*i as usize];
        if *known == NONE {
            *known = was.len() as u32;
            was.push(*i);
        }
        *i = *known;
    }
    was
}
