//! A tree of boxes around triangles or whole things, so that a ray looks at few of them.
use super::super::Vec3;
use bytemuck::{Pod, Zeroable};

/// A box on the way to a [`Quad`].
#[derive(Clone, Copy)]
struct Node {
    span: Span,
    /// The first of the two boxes in it, or of what a last box holds.
    first: usize,
    /// How much a last box holds. Zero for the others.
    count: usize,
}

/// Up to four boxes, as in trace.wgsl. Rays spend most of their time on reading these, so they are small: the sides
/// of a box are counted in steps from one corner, 255 at most, and it is never smaller than what is in it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(super) struct Quad {
    corner: Vec3,
    /// Six bits for the size of a step along each axis, as a power of two from -32 on. Then three for each box:
    /// zero when there is none, [`MORE`], or how much is in it.
    kinds: u32,
    /// The low sides of all four along each axis, a byte for each box.
    low: [u32; 3],
    /// The first of those of its boxes that have boxes in them. They lie in a row.
    boxes: u32,
    high: [u32; 3],
    /// The first of what is in the others, in a row as well.
    held: u32,
}

/// The kind of a box with boxes in it.
const MORE: u32 = 5;
/// The most that a last box may hold.
pub(super) const HELD: usize = 4;
/// The most boxes, or things in them, that [`Quad::parts`] can tell apart.
pub(super) const NAMES: u64 = 1 << 24;

/// The side of a step.
const fn step(kinds: u32, axis: usize) -> f32 {
    // A power of two is all in the exponent.
    f32::from_bits(((kinds >> (6 * axis) & 63) + 127 - 32) << 23)
}

impl Quad {
    /// Of boxes with their kinds.
    fn new(parts: &[(Span, u32)], boxes: usize, held: usize) -> Self {
        let whole = (parts.iter()).fold(NOTHING, |all, (span, _)| join(all, *span));
        let mut out = Self {
            corner: whole[0],
            boxes: boxes as u32,
            held: held as u32,
            ..Self::default()
        };
        for axis in 0..3 {
            let from = whole[0][axis];
            let mut size =
                (((whole[1][axis] - from) / 255.0).log2().ceil() + 32.0).clamp(0.0, 63.0) as u32;
            // Rounding may take a step more than there is.
            let sides = loop {
                let step = step(size, 0);
                let mut sides = [[0.0; 2]; 4];
                for (side, ([low, high], _)) in sides.iter_mut().zip(parts) {
                    let mut a = ((low[axis] - from) / step).floor();
                    let mut b = ((high[axis] - from) / step).ceil();
                    a -= f32::from(u8::from(from + a * step > low[axis]));
                    b += f32::from(u8::from(from + b * step < high[axis]));
                    *side = [a, b];
                }
                if size == 63 || sides.iter().all(|[a, b]| *a >= 0.0 && *b <= 255.0) {
                    break sides;
                }
                size += 1;
            };
            out.kinds |= size << (6 * axis);
            for (i, [a, b]) in sides.into_iter().take(parts.len()).enumerate() {
                // What is too large for any step ends in the last one.
                out.low[axis] |= u32::from(a as u8) << (8 * i);
                out.high[axis] |= u32::from(b as u8) << (8 * i);
            }
        }
        for (i, (_, kind)) in parts.iter().enumerate() {
            out.kinds |= kind << (18 + 3 * i);
        }
        out
    }

    /// Its boxes, each with what is in it: where that begins, and how much it is in the upper eight bits if it is
    /// not boxes.
    pub(super) fn parts(&self) -> impl Iterator<Item = (u32, Span)> {
        let (mut boxes, mut held) = (self.boxes, self.held);
        (0..4).filter_map(move |i| {
            let kind = self.kinds >> (18 + 3 * i) & 7;
            let inside = match kind {
                0 => return None,
                MORE => {
                    boxes += 1;
                    boxes - 1
                }
                count => {
                    held += count;
                    (held - count) | count << 24
                }
            };
            let side = |sides: &[u32; 3]| {
                std::array::from_fn(|k| {
                    let steps = sides[k] >> (8 * i) & 255;
                    self.corner[k] + steps as f32 * step(self.kinds, k)
                })
            };
            Some((inside, [side(&self.low), side(&self.high)]))
        })
    }

    /// The same among others: `boxes` come before those of its tree, and `held` before what they hold.
    pub(super) const fn after(self, [boxes, held]: [u32; 2]) -> Self {
        Self {
            boxes: self.boxes + boxes,
            held: self.held + held,
            ..self
        }
    }
}

/// What [`Quad::parts`] says is in a box, if its tree comes after others.
pub(super) const fn inside_after(inside: u32, [boxes, held]: [u32; 2]) -> u32 {
    inside + if inside >> 24 == 0 { boxes } else { held }
}

/// The lowest and the highest corner.
pub(super) type Span = [Vec3; 2];

const NOTHING: Span = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
/// Places where a box may be divided along its longest side.
const BINS: usize = 12;
/// How many boxes may be in each other in a tree of triangles, and in one of things. The shader remembers three for
/// every second of them.
pub(super) const DEEPEST: [usize; 2] = [24, 16];

/// The box around all of them.
pub(super) fn around(spans: &[Span]) -> Span {
    spans.iter().copied().fold(NOTHING, join)
}

fn join(a: Span, b: Span) -> Span {
    [
        std::array::from_fn(|k| a[0][k].min(b[0][k])),
        std::array::from_fn(|k| a[1][k].max(b[1][k])),
    ]
}

/// In proportion to how many rays meet it.
pub(super) fn surface(span: Span) -> f32 {
    let [x, y, z]: Vec3 = std::array::from_fn(|k| (span[1][k] - span[0][k]).max(0.0));
    x * y + y * z + z * x
}

/// The tree, and in which order what it holds has to lie. The last boxes hold up to `most`. No more than `deepest`
/// boxes are in each other, as long as there is room for all in that many.
pub(super) fn grow(spans: &[Span], most: usize, deepest: usize) -> (Vec<Quad>, Vec<u32>) {
    if spans.is_empty() {
        return Default::default();
    }
    let (nodes, order) = halved(spans, most.min(HELD), deepest);
    let (mut quads, mut sorted) = (vec![Quad::default()], Vec::with_capacity(order.len()));
    let mut open = vec![(0, 0)];
    while let Some((node, at)) = open.pop() {
        // The first `used` of these.
        let (mut parts, mut used) = ([node; 4], 1);
        // Those two steps down, and further where that leaves room.
        let divide = |parts: &mut [usize; 4], used: &mut usize, i: usize| {
            let Node { first, count, .. } = nodes[parts[i]];
            if count == 0 {
                parts[i] = first;
                parts[*used] = first + 1;
                *used += 1;
            }
        };
        divide(&mut parts, &mut used, 0);
        let two = used;
        for i in 0..two {
            divide(&mut parts, &mut used, i);
        }
        while used < 4
            && let Some(largest) =
                (0..used)
                    .filter(|i| nodes[parts[*i]].count == 0)
                    .max_by(|a, b| {
                        let size = |i: usize| surface(nodes[parts[i]].span);
                        size(*a).total_cmp(&size(*b))
                    })
        {
            divide(&mut parts, &mut used, largest);
        }
        let own = parts.map(|part| match nodes[part] {
            Node { span, count: 0, .. } => (span, MORE),
            Node { span, count, .. } => (span, count as u32),
        });
        quads[at] = Quad::new(&own[..used], quads.len(), sorted.len());
        for part in parts.into_iter().take(used) {
            let Node { first, count, .. } = nodes[part];
            if count == 0 {
                open.push((part, quads.len()));
                quads.push(Quad::default());
            } else {
                sorted.extend(&order[first..first + count]);
            }
        }
    }
    (quads, sorted)
}

/// The same with two boxes in each.
fn halved(spans: &[Span], most: usize, deepest: usize) -> (Vec<Node>, Vec<u32>) {
    let mut order: Vec<u32> = (0..spans.len() as u32).collect();
    let mut nodes = Vec::with_capacity(2 * spans.len().div_ceil(most));
    let around_all = |list: &[u32]| {
        let all = list.iter().map(|i| spans[*i as usize]);
        all.fold(NOTHING, join)
    };
    nodes.push(Node {
        span: around_all(&order),
        first: 0,
        count: order.len(),
    });
    // Boxes that may have to be divided, each with how deep it is.
    let mut open = vec![(0, 0)];
    while let Some((at, deep)) = open.pop() {
        let Node { first, count, .. } = nodes[at];
        if count <= most || deep + 1 >= deepest {
            continue;
        }
        let list = &mut order[first..first + count];
        // Halves from here on just end in time.
        let late = count > most << (deepest - 2 - deep);
        let left = if late { count / 2 } else { divide(spans, list) };
        let child = nodes.len();
        for (first, count) in [(first, left), (first + left, count - left)] {
            nodes.push(Node {
                span: around_all(&order[first..first + count]),
                first,
                count,
            });
            open.push((nodes.len() - 1, deep + 1));
        }
        (nodes[at].first, nodes[at].count) = (child, 0);
    }
    (nodes, order)
}

/// Sorts things into lists of up to `most`, each of what is close together.
pub(super) fn parted(spans: &[Span], most: usize) -> Vec<Vec<u32>> {
    let mut order: Vec<u32> = (0..spans.len() as u32).collect();
    let mut out = Vec::new();
    let mut open: Vec<_> = std::iter::once(0..order.len()).collect();
    while let Some(here) = open.pop() {
        let list = &mut order[here.clone()];
        if list.len() <= most.max(1) {
            out.push(list.to_vec());
            continue;
        }
        let around = list.iter().map(|i| spans[*i as usize]).fold(NOTHING, join);
        let long: Vec3 = std::array::from_fn(|k| around[1][k] - around[0][k]);
        let axis = (0..3).fold(0, |most, k| if long[k] > long[most] { k } else { most });
        let middle = |i: u32| spans[i as usize][0][axis] + spans[i as usize][1][axis];
        let half = list.len() / 2;
        list.select_nth_unstable_by(half, |a, b| middle(*a).total_cmp(&middle(*b)));
        open.extend([here.start + half..here.end, here.start..here.start + half]);
    }
    out
}

/// Sorts a list into two parts that rays seldom both meet, and returns how long the first is.
fn divide(spans: &[Span], list: &mut [u32]) -> usize {
    let middle = |i: u32, k: usize| {
        let [low, high] = spans[i as usize];
        0.5 * (low[k] + high[k])
    };
    let mut inside = NOTHING;
    for i in list.iter() {
        let at: Vec3 = std::array::from_fn(|k| middle(*i, k));
        inside = join(inside, [at, at]);
    }
    let long: Vec3 = std::array::from_fn(|k| inside[1][k] - inside[0][k]);
    let axis = (0..3).fold(0, |most, k| if long[k] > long[most] { k } else { most });
    if long[axis].is_nan() || long[axis] <= 0.0 {
        return list.len() / 2;
    }
    let bin = |i: u32| {
        let part = (middle(i, axis) - inside[0][axis]) / long[axis];
        ((part * BINS as f32) as usize).min(BINS - 1)
    };
    let mut bins = [(NOTHING, 0_usize); BINS];
    for i in list.iter() {
        let (span, count) = &mut bins[bin(*i)];
        *span = join(*span, spans[*i as usize]);
        *count += 1;
    }
    // What it costs to divide after each bin: how likely each side is met, times what it holds.
    let mut costs = [0.0_f32; BINS - 1];
    for forward in [true, false] {
        let (mut span, mut count) = (NOTHING, 0);
        for step in 0..BINS - 1 {
            let (from, cut) = if forward {
                (step, step)
            } else {
                (BINS - 1 - step, BINS - 2 - step)
            };
            span = join(span, bins[from].0);
            count += bins[from].1;
            costs[cut] += if count > 0 {
                surface(span) * count as f32
            } else {
                0.0
            };
        }
    }
    let best = (0..BINS - 1).fold(0, |best, i| if costs[i] < costs[best] { i } else { best });
    let mut left = 0;
    for at in 0..list.len() {
        if bin(list[at]) <= best {
            list.swap(at, left);
            left += 1;
        }
    }
    if left == 0 || left == list.len() {
        // All of them are nearly in one place.
        return list.len() / 2;
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look like chance and are always the same.
    fn chance(count: usize) -> impl Iterator<Item = f32> {
        let mut state = 7_u32;
        std::iter::repeat_with(move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1 << 24) as f32
        })
        .take(count)
    }

    fn boxes(count: usize, size: f32) -> Vec<Span> {
        let all: Vec<f32> = chance(count * 6).collect();
        let boxes = all.as_chunks::<6>().0.iter();
        boxes
            .map(|c| {
                let low: Vec3 = std::array::from_fn(|k| c[k] * 100.0);
                [low, std::array::from_fn(|k| low[k] + c[k + 3] * size)]
            })
            .collect()
    }

    /// What a ray may hit, and in how many places of the tree it looked.
    fn met(
        quads: &[Quad],
        order: &[u32],
        spans: &[Span],
        from: Vec3,
        to: Vec3,
    ) -> (Vec<u32>, usize) {
        let (mut out, mut looked, mut open) = (Vec::new(), 0, vec![0]);
        while let Some(at) = open.pop() {
            looked += 1;
            for (inside, span) in quads[at as usize].parts() {
                if !hits(span, from, to) {
                    continue;
                }
                let (first, count) = (inside & 0xff_ffff, inside >> 24);
                if count == 0 {
                    open.push(first);
                    continue;
                }
                for i in &order[first as usize..(first + count) as usize] {
                    if hits(spans[*i as usize], from, to) {
                        out.push(*i);
                    }
                }
            }
        }
        out.sort_unstable();
        (out, looked)
    }

    fn hits([low, high]: Span, from: Vec3, to: Vec3) -> bool {
        let (mut near, mut far) = (0.0_f32, 1.0_f32);
        for k in 0..3 {
            let [a, b] = [low, high].map(|side| (side[k] - from[k]) / (to[k] - from[k]));
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
        near <= far
    }

    /// How much each last box holds, and the most that the shader has to remember on the way through.
    fn shape_of(quads: &[Quad]) -> (Vec<u32>, usize) {
        let (mut held, mut most, mut open) = (Vec::new(), 0, vec![(0, 0)]);
        while let Some((at, waiting)) = open.pop() {
            let parts: Vec<u32> = quads[at as usize].parts().map(|part| part.0).collect();
            let waiting = waiting + parts.len() - 1;
            most = most.max(waiting);
            for inside in parts {
                match inside >> 24 {
                    0 => open.push((inside, waiting)),
                    count => held.push(count),
                }
            }
        }
        (held, most)
    }

    #[test]
    fn rays_find_all_that_is_in_their_way_and_look_at_little() {
        let spans = boxes(4000, 3.0);
        let (quads, order) = grow(&spans, 4, DEEPEST[0]);
        let mut whole = order.clone();
        whole.sort_unstable();
        assert!(whole.iter().copied().eq(0..4000));
        let ends: Vec<f32> = chance(6 * 200).collect();
        let mut most = 0;
        for ray in ends.as_chunks::<6>().0 {
            let [from, to]: [Vec3; 2] =
                std::array::from_fn(|e| std::array::from_fn(|k| ray[e * 3 + k] * 120.0 - 10.0));
            let (found, looked) = met(&quads, &order, &spans, from, to);
            let all = (0..4000).filter(|i| hits(spans[*i as usize], from, to));
            assert!(found.into_iter().eq(all));
            most = most.max(looked);
        }
        assert!(most < 150, "{most} of {}", quads.len());
    }

    #[test]
    fn sides_in_steps_are_never_inside_of_what_is_there() {
        // How large the boxes are, how much of the 100 m they are spread over, and how far away.
        for (size, spread, far) in [
            (3.0, 1.0, 0.0),
            (0.01, 1.0, 5000.0),
            (3.0, 1e-9, -0.3),
            (3.0, 1e6, 0.0),
            (0.0, 0.0, 77.7),
        ] {
            let spans: Vec<Span> = (boxes(400, size).iter())
                .map(|span| span.map(|corner| corner.map(|v| v * spread + far)))
                .collect();
            for four in spans.as_chunks::<4>().0 {
                let quad = Quad::new(&four.map(|span| (span, 1)), 7, 9);
                let parts: Vec<(u32, Span)> = quad.parts().collect();
                assert_eq!(parts.len(), 4);
                let whole = around(four);
                for (i, (inside, span)) in parts.into_iter().enumerate() {
                    assert_eq!(inside, (9 + i as u32) | 1 << 24);
                    for k in 0..3 {
                        let [low, high] = four[i].map(|corner| corner[k]);
                        assert!(span[0][k] <= low && span[1][k] >= high);
                        // Two steps of up to a 127th, and what numbers of this size can tell apart.
                        let room = (whole[1][k] - whole[0][k]) / 60.0 + 1e-6 * high.abs() + 1e-9;
                        assert!(low - span[0][k] <= room && span[1][k] - high <= room);
                    }
                }
            }
        }
    }

    #[test]
    fn a_large_heap_comes_apart_into_lists_of_what_is_close() {
        let spans = boxes(5000, 0.5);
        let lists = parted(&spans, 100);
        let mut all: Vec<u32> = lists.concat();
        all.sort_unstable();
        assert!(all.iter().copied().eq(0..5000));
        assert!(lists.iter().all(|list| (50..=100).contains(&list.len())));
        // Of the room that all take, each has about its share.
        let room = |list: &[u32]| {
            let [low, high] = list.iter().map(|i| spans[*i as usize]).fold(NOTHING, join);
            (0..3).map(|k| high[k] - low[k]).product::<f32>()
        };
        let sum: f32 = lists.iter().map(|list| room(list)).sum();
        assert!(sum < 1.5 * 100.0_f32.powi(3), "{sum}");
        // What is all in one place comes apart too.
        assert_eq!(parted(&[[[1.0; 3]; 2]; 9], 4).len(), 3);
        assert!(parted(&[], 4).iter().all(Vec::is_empty));
    }

    #[test]
    fn a_tree_ends_even_when_nothing_can_be_divided() {
        assert_eq!(grow(&[], 4, 9), (Vec::new(), Vec::new()));
        // All in one place, and a few that grow without end.
        let mut spans = vec![[[1.0; 3], [2.0; 3]]; 300];
        spans.extend((0..80).map(|i| [[0.0; 3], [2.0_f32.powi(i); 3]]));
        for (most, deepest) in [(2, DEEPEST[0]), (1, DEEPEST[1])] {
            let (quads, order) = grow(&spans, most, deepest);
            assert_eq!(order.len(), 380);
            let (held, waiting) = shape_of(&quads);
            assert_eq!(held.iter().sum::<u32>(), 380);
            assert!(held.iter().all(|count| *count <= most as u32));
            assert!(waiting <= deepest / 2 * 3, "{waiting}");
            let (found, _) = met(&quads, &order, &spans, [0.0; 3], [1.7, 1.6, 1.5]);
            assert_eq!(found.len(), 380);
        }
        // More things than there may be, and each still has a box of its own.
        let spans: Vec<Span> = (0..10_000)
            .map(|i| [[0.0; 3], [1.01_f32.powi(i / 2); 3]])
            .collect();
        let (held, waiting) = shape_of(&grow(&spans, 1, DEEPEST[1]).0);
        assert_eq!(held, [1; 10_000]);
        assert!(waiting <= DEEPEST[1] / 2 * 3, "{waiting}");
    }
}
