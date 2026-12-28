//! A tree of boxes around triangles or whole things, so that a ray looks at few of them.
use super::super::Vec3;
use bytemuck::{Pod, Zeroable};

/// As in trace.wgsl. The two boxes in a box follow each other.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct Node {
    pub low: Vec3,
    /// The first of the two boxes in it, or of what a last box holds.
    pub first: u32,
    pub high: Vec3,
    /// How much a last box holds. Zero for the others.
    pub count: u32,
}

/// The lowest and the highest corner.
pub(super) type Span = [Vec3; 2];

const NOTHING: Span = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
/// Places where a box may be divided along its longest side.
const BINS: usize = 12;
/// The shader remembers this many boxes on its way down. Trees stay lower than that.
pub(super) const DEEPEST: usize = 30;

fn join(a: Span, b: Span) -> Span {
    [
        std::array::from_fn(|k| a[0][k].min(b[0][k])),
        std::array::from_fn(|k| a[1][k].max(b[1][k])),
    ]
}

/// In proportion to how many rays meet it.
fn surface(span: Span) -> f32 {
    let [x, y, z]: Vec3 = std::array::from_fn(|k| (span[1][k] - span[0][k]).max(0.0));
    x * y + y * z + z * x
}

/// The tree, and in which order what it holds has to lie. The last boxes hold up to `most`, or more
/// when the tree would become too deep.
pub(super) fn grow(spans: &[Span], most: usize) -> (Vec<Node>, Vec<u32>) {
    let mut order: Vec<u32> = (0..spans.len() as u32).collect();
    let mut nodes = Vec::with_capacity(2 * spans.len().div_ceil(most.max(1)));
    if spans.is_empty() {
        return (nodes, order);
    }
    let around = |list: &[u32]| {
        let all = list.iter().map(|i| spans[*i as usize]);
        all.fold(NOTHING, join)
    };
    let node = |span: Span, first: usize, count: usize| Node {
        low: span[0],
        first: first as u32,
        high: span[1],
        count: count as u32,
    };
    nodes.push(node(around(&order), 0, order.len()));
    // Boxes that may have to be divided, each with how deep it is.
    let mut open = vec![(0, 0)];
    while let Some((at, deep)) = open.pop() {
        let Node { first, count, .. } = nodes[at];
        let (first, count) = (first as usize, count as usize);
        if count <= most || deep + 1 >= DEEPEST {
            continue;
        }
        let list = &mut order[first..first + count];
        let left = divide(spans, list);
        let halves = [(first, left), (first + left, count - left)];
        let child = nodes.len();
        for (from, many) in halves {
            nodes.push(node(around(&order[from..from + many]), from, many));
            open.push((nodes.len() - 1, deep + 1));
        }
        (nodes[at].first, nodes[at].count) = (child as u32, 0);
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

    /// What a ray may hit, and how many boxes it looked at.
    fn met(
        nodes: &[Node],
        order: &[u32],
        spans: &[Span],
        from: Vec3,
        to: Vec3,
    ) -> (Vec<u32>, usize) {
        let hits = |low: Vec3, high: Vec3| {
            let (mut near, mut far) = (0.0_f32, 1.0_f32);
            for k in 0..3 {
                let [a, b] = [low, high].map(|side| (side[k] - from[k]) / (to[k] - from[k]));
                near = near.max(a.min(b));
                far = far.min(a.max(b));
            }
            near <= far
        };
        let (mut out, mut looked, mut open) = (Vec::new(), 0, vec![0]);
        while let Some(at) = open.pop() {
            let node: &Node = &nodes[at as usize];
            looked += 1;
            assert!(open.len() < DEEPEST + 1);
            if !hits(node.low, node.high) {
                continue;
            }
            if node.count == 0 {
                open.extend([node.first, node.first + 1]);
                continue;
            }
            for i in &order[node.first as usize..(node.first + node.count) as usize] {
                let [low, high] = spans[*i as usize];
                if hits(low, high) {
                    out.push(*i);
                }
            }
        }
        out.sort_unstable();
        (out, looked)
    }

    #[test]
    fn rays_find_all_that_is_in_their_way_and_look_at_little() {
        let spans = boxes(4000, 3.0);
        let (nodes, order) = grow(&spans, 4);
        let mut whole = order.clone();
        whole.sort_unstable();
        assert!(whole.iter().copied().eq(0..4000));
        let one = [Node {
            low: [-1.0; 3],
            first: 0,
            high: [200.0; 3],
            count: 4000,
        }];
        let ends: Vec<f32> = chance(6 * 200).collect();
        let mut most = 0;
        for ray in ends.as_chunks::<6>().0 {
            let [from, to]: [Vec3; 2] =
                std::array::from_fn(|e| std::array::from_fn(|k| ray[e * 3 + k] * 120.0 - 10.0));
            let (found, looked) = met(&nodes, &order, &spans, from, to);
            let (all, _) = met(&one, &order, &spans, from, to);
            assert_eq!(found, all);
            most = most.max(looked);
        }
        assert!(most < 500, "{most} of {}", nodes.len());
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
        assert_eq!(grow(&[], 4), (Vec::new(), Vec::new()));
        // All in one place, and a few that grow without end.
        let mut spans = vec![[[1.0; 3], [2.0; 3]]; 300];
        spans.extend((0..80).map(|i| [[0.0; 3], [2.0_f32.powi(i); 3]]));
        let (nodes, order) = grow(&spans, 2);
        assert_eq!(order.len(), 380);
        let held: u32 = nodes.iter().map(|node| node.count).sum();
        assert_eq!(held, 380);
        let (found, _) = met(&nodes, &order, &spans, [0.0; 3], [1.7, 1.6, 1.5]);
        assert_eq!(found.len(), 380);
    }
}
