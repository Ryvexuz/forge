//! 3D Octree over AABBs.

use crate::aabb::Aabb3;
use crate::vec::Vec3;

const MAX_LEAF_ITEMS: usize = 16;
const MAX_DEPTH: usize = 10;

struct Node {
    bounds: Aabb3,
    items: Vec<usize>,
    children: Option<Box<[Node; 8]>>,
}

impl Node {
    fn new(bounds: Aabb3) -> Self {
        Self {
            bounds,
            items: Vec::new(),
            children: None,
        }
    }

    fn child_bounds(&self, octant: usize) -> Aabb3 {
        let c = self.bounds.center();
        let min = Vec3::new(
            if (octant & 1) == 0 { self.bounds.min.x } else { c.x },
            if (octant & 2) == 0 { self.bounds.min.y } else { c.y },
            if (octant & 4) == 0 { self.bounds.min.z } else { c.z },
        );
        let max = Vec3::new(
            if (octant & 1) == 0 { c.x } else { self.bounds.max.x },
            if (octant & 2) == 0 { c.y } else { self.bounds.max.y },
            if (octant & 4) == 0 { c.z } else { self.bounds.max.z },
        );
        Aabb3::new(min, max)
    }

    fn query<T>(&self, query: Aabb3, all_items: &[(Aabb3, T)], out: &mut Vec<usize>) {
        if !self.bounds.intersects(query) {
            return;
        }
        for &idx in &self.items {
            if all_items[idx].0.intersects(query) {
                out.push(idx);
            }
        }
        if let Some(children) = self.children.as_ref() {
            for kid in children.iter() {
                kid.query(query, all_items, out);
            }
        }
    }
}

fn containing_octant(center: Vec3, b: Aabb3) -> Option<usize> {
    let x_lo = b.max.x <= center.x;
    let x_hi = b.min.x >= center.x;
    let y_lo = b.max.y <= center.y;
    let y_hi = b.min.y >= center.y;
    let z_lo = b.max.z <= center.z;
    let z_hi = b.min.z >= center.z;

    if (x_lo || x_hi) && (y_lo || y_hi) && (z_lo || z_hi) {
        let mut oct = 0;
        if x_hi && !x_lo {
            oct |= 1;
        }
        if y_hi && !y_lo {
            oct |= 2;
        }
        if z_hi && !z_lo {
            oct |= 4;
        }
        Some(oct)
    } else {
        None
    }
}

pub struct Octree<T> {
    root: Node,
    items: Vec<(Aabb3, T)>,
    overflow: Vec<usize>,
}

impl<T> Octree<T> {
    pub fn new(world_bounds: Aabb3) -> Self {
        Self {
            root: Node::new(world_bounds),
            items: Vec::new(),
            overflow: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn insert(&mut self, bounds: Aabb3, value: T) {
        if bounds.is_empty() {
            return;
        }
        let idx = self.items.len();
        self.items.push((bounds, value));
        if self.root.bounds.contains_point(bounds.min) && self.root.bounds.contains_point(bounds.max) {
            // Temporary slice of bounds indices to satisfy borrow checker cleanly.
            self.insert_into_root(idx, bounds);
        } else {
            self.overflow.push(idx);
        }
    }

    fn insert_into_root(&mut self, item_idx: usize, bounds: Aabb3) {
        fn insert_node<U>(node: &mut Node, item_idx: usize, b: Aabb3, items: &[(Aabb3, U)], depth: usize) {
            if let Some(children) = node.children.as_mut() {
                if let Some(oct) = containing_octant(node.bounds.center(), b) {
                    insert_node(&mut children[oct], item_idx, b, items, depth + 1);
                    return;
                }
                node.items.push(item_idx);
                return;
            }
            node.items.push(item_idx);
            if node.items.len() > MAX_LEAF_ITEMS && depth < MAX_DEPTH {
                let mut kids = Box::new([
                    Node::new(node.child_bounds(0)),
                    Node::new(node.child_bounds(1)),
                    Node::new(node.child_bounds(2)),
                    Node::new(node.child_bounds(3)),
                    Node::new(node.child_bounds(4)),
                    Node::new(node.child_bounds(5)),
                    Node::new(node.child_bounds(6)),
                    Node::new(node.child_bounds(7)),
                ]);
                let center = node.bounds.center();
                let mut kept = Vec::new();
                for idx in node.items.drain(..) {
                    let ib = items[idx].0;
                    if let Some(oct) = containing_octant(center, ib) {
                        kids[oct].items.push(idx);
                    } else {
                        kept.push(idx);
                    }
                }
                node.items = kept;
                node.children = Some(kids);
            }
        }
        insert_node(&mut self.root, item_idx, bounds, &self.items, 0);
    }

    pub fn query_aabb(&self, query: Aabb3, out: &mut Vec<usize>) {
        out.clear();
        if query.is_empty() {
            return;
        }
        self.root.query(query, &self.items, out);
        for &idx in &self.overflow {
            if self.items[idx].0.intersects(query) {
                out.push(idx);
            }
        }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&(Aabb3, T)> {
        self.items.get(idx)
    }
}
