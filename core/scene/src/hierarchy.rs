//! Arena hierarchy with iterative, parent-first world evaluation and incremental
//! dirty-cone transform propagation (`IncrementalHierarchy`).

use crate::math::Mat4;
use crate::transform::Transform;

const NO_NODE: usize = usize::MAX;

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub parent: Option<usize>,
    pub mesh: Option<u32>,
    pub transform: Transform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HierarchyError {
    Cycle,
    InvalidParent { node: usize, parent: usize },
    InvalidTransform { node: usize },
}

#[derive(Clone, Debug, Default)]
pub struct Hierarchy {
    pub nodes: Vec<Node>,
}

impl Hierarchy {
    /// Returns matrices in arena order; errors never publish partial results.
    /// No recursion or depth limit is needed, including for child-before-parent arenas.
    pub fn world_matrices(&self) -> Result<Vec<Mat4>, HierarchyError> {
        let mut states = vec![0_u8; self.nodes.len()];
        let mut world = vec![Mat4::IDENTITY; self.nodes.len()];
        let mut path = Vec::new();
        for start in 0..self.nodes.len() {
            let mut next = Some(start);
            while let Some(index) = next {
                match states[index] {
                    2 => break,
                    1 => return Err(HierarchyError::Cycle),
                    _ => {}
                }
                states[index] = 1;
                path.push(index);
                next = self.nodes[index].parent;
                if let Some(parent) = next {
                    if parent >= self.nodes.len() {
                        return Err(HierarchyError::InvalidParent {
                            node: index,
                            parent,
                        });
                    }
                }
            }
            while let Some(index) = path.pop() {
                let node = &self.nodes[index];
                let local = node
                    .transform
                    .to_matrix()
                    .ok_or(HierarchyError::InvalidTransform { node: index })?;
                let matrix = match node.parent {
                    Some(parent) => world[parent].mul(&local),
                    None => local,
                };
                if !matrix.m.iter().flatten().all(|v| v.is_finite()) {
                    return Err(HierarchyError::InvalidTransform { node: index });
                }
                world[index] = matrix;
                states[index] = 2;
            }
        }
        Ok(world)
    }
}

/// Cached hierarchy evaluator that propagates transforms strictly over the dirty cone
/// (`O(|dirty_cone|)` instead of `O(N)`) while preserving arbitrary / child-before-parent
/// arena order and atomic error semantics (errors never publish partial updates).
#[derive(Clone, Debug, Default)]
pub struct IncrementalHierarchy {
    hierarchy: Hierarchy,
    world: Vec<Mat4>,
    first_child: Vec<usize>,
    next_sibling: Vec<usize>,
    depth: Vec<u32>,
    dirty_roots: Vec<usize>,
    is_dirty_root: Vec<bool>,
    processed_epoch: Vec<u32>,
    epoch: u32,
    stack: Vec<usize>,
    undo: Vec<(usize, Mat4)>,
    last_updated_count: usize,
}

impl IncrementalHierarchy {
    /// Constructs an incremental evaluator from `hierarchy`, validating cycles, parent bounds,
    /// and initial transforms via [`Hierarchy::world_matrices`].
    pub fn new(hierarchy: Hierarchy) -> Result<Self, HierarchyError> {
        let n = hierarchy.nodes.len();
        let world = hierarchy.world_matrices()?;
        let mut first_child = vec![NO_NODE; n];
        let mut next_sibling = vec![NO_NODE; n];
        let mut depth = vec![0_u32; n];

        for (i, node) in hierarchy.nodes.iter().enumerate() {
            if let Some(p) = node.parent {
                next_sibling[i] = first_child[p];
                first_child[p] = i;
            }
        }

        // Compute depths iteratively in O(N) without recursion (handles child-before-parent).
        let mut stack = Vec::new();
        for (i, node) in hierarchy.nodes.iter().enumerate() {
            if node.parent.is_none() {
                depth[i] = 0;
                let mut c = first_child[i];
                while c != NO_NODE {
                    depth[c] = 1;
                    stack.push(c);
                    c = next_sibling[c];
                }
            }
        }
        while let Some(u) = stack.pop() {
            let child_depth = depth[u].saturating_add(1);
            let mut c = first_child[u];
            while c != NO_NODE {
                depth[c] = child_depth;
                stack.push(c);
                c = next_sibling[c];
            }
        }

        Ok(Self {
            hierarchy,
            world,
            first_child,
            next_sibling,
            depth,
            dirty_roots: Vec::new(),
            is_dirty_root: vec![false; n],
            processed_epoch: vec![0; n],
            epoch: 0,
            stack,
            undo: Vec::new(),
            last_updated_count: n,
        })
    }

    #[inline]
    pub fn hierarchy(&self) -> &Hierarchy {
        &self.hierarchy
    }

    #[inline]
    pub fn nodes(&self) -> &[Node] {
        &self.hierarchy.nodes
    }

    #[inline]
    pub fn world_matrices(&self) -> &[Mat4] {
        &self.world
    }

    #[inline]
    pub fn dirty_root_count(&self) -> usize {
        self.dirty_roots.len()
    }

    #[inline]
    pub fn has_pending_dirty(&self) -> bool {
        !self.dirty_roots.is_empty()
    }

    #[inline]
    pub fn last_updated_count(&self) -> usize {
        self.last_updated_count
    }

    pub fn mark_dirty(&mut self, node: usize) -> Result<(), HierarchyError> {
        if node >= self.hierarchy.nodes.len() {
            return Err(HierarchyError::InvalidParent { node, parent: node });
        }
        if !self.is_dirty_root[node] {
            self.is_dirty_root[node] = true;
            self.dirty_roots.push(node);
        }
        Ok(())
    }

    pub fn set_transform(&mut self, node: usize, transform: Transform) -> Result<(), HierarchyError> {
        if node >= self.hierarchy.nodes.len() {
            return Err(HierarchyError::InvalidParent { node, parent: node });
        }
        self.hierarchy.nodes[node].transform = transform;
        if !self.is_dirty_root[node] {
            self.is_dirty_root[node] = true;
            self.dirty_roots.push(node);
        }
        Ok(())
    }

    pub fn set_local_transforms_batch(
        &mut self,
        updates: &[(usize, Transform)],
    ) -> Result<(), HierarchyError> {
        let len = self.hierarchy.nodes.len();
        for &(node, _) in updates {
            if node >= len {
                return Err(HierarchyError::InvalidParent { node, parent: node });
            }
        }
        for &(node, transform) in updates {
            self.hierarchy.nodes[node].transform = transform;
            if !self.is_dirty_root[node] {
                self.is_dirty_root[node] = true;
                self.dirty_roots.push(node);
            }
        }
        Ok(())
    }

    pub fn add_node(&mut self, node: Node) -> Result<usize, HierarchyError> {
        let idx = self.hierarchy.nodes.len();
        if let Some(p) = node.parent {
            if p >= idx {
                return Err(HierarchyError::InvalidParent {
                    node: idx,
                    parent: p,
                });
            }
        }
        let d = node.parent.map_or(0, |p| self.depth[p].saturating_add(1));
        let sibling = node.parent.map_or(NO_NODE, |p| self.first_child[p]);
        if let Some(p) = node.parent {
            self.first_child[p] = idx;
        }
        self.hierarchy.nodes.push(node);
        self.world.push(Mat4::IDENTITY);
        self.first_child.push(NO_NODE);
        self.next_sibling.push(sibling);
        self.depth.push(d);
        self.is_dirty_root.push(true);
        self.processed_epoch.push(0);
        self.dirty_roots.push(idx);
        Ok(idx)
    }

    pub fn set_parent(&mut self, node: usize, new_parent: Option<usize>) -> Result<(), HierarchyError> {
        let n = self.hierarchy.nodes.len();
        if node >= n {
            return Err(HierarchyError::InvalidParent { node, parent: node });
        }
        if let Some(p) = new_parent {
            if p >= n {
                return Err(HierarchyError::InvalidParent { node, parent: p });
            }
            let mut cur = Some(p);
            while let Some(anc) = cur {
                if anc == node {
                    return Err(HierarchyError::Cycle);
                }
                cur = self.hierarchy.nodes[anc].parent;
            }
        }

        let old_parent = self.hierarchy.nodes[node].parent;
        if old_parent == new_parent {
            return Ok(());
        }

        if let Some(op) = old_parent {
            let mut prev = NO_NODE;
            let mut cur = self.first_child[op];
            while cur != NO_NODE {
                if cur == node {
                    if prev == NO_NODE {
                        self.first_child[op] = self.next_sibling[node];
                    } else {
                        self.next_sibling[prev] = self.next_sibling[node];
                    }
                    break;
                }
                prev = cur;
                cur = self.next_sibling[cur];
            }
        }

        if let Some(np) = new_parent {
            self.next_sibling[node] = self.first_child[np];
            self.first_child[np] = node;
        } else {
            self.next_sibling[node] = NO_NODE;
        }
        self.hierarchy.nodes[node].parent = new_parent;

        // Recompute depth across `node`'s subtree iteratively.
        self.depth[node] = new_parent.map_or(0, |p| self.depth[p].saturating_add(1));
        self.stack.clear();
        self.stack.push(node);
        while let Some(u) = self.stack.pop() {
            let child_depth = self.depth[u].saturating_add(1);
            let mut c = self.first_child[u];
            while c != NO_NODE {
                self.depth[c] = child_depth;
                self.stack.push(c);
                c = self.next_sibling[c];
            }
        }

        self.mark_dirty(node)?;
        Ok(())
    }

    /// Propagates world matrices strictly over the union of dirty subtrees (`O(|dirty_cone|)`).
    /// Errors roll back all partial writes so `world_matrices()` remains consistent.
    pub fn propagate(&mut self) -> Result<&[Mat4], HierarchyError> {
        if self.dirty_roots.is_empty() {
            self.last_updated_count = 0;
            return Ok(&self.world);
        }

        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.processed_epoch.fill(0);
            self.epoch = 1;
        }

        if self.dirty_roots.len() > 1 {
            let depth = &self.depth;
            self.dirty_roots.sort_unstable_by_key(|&r| depth[r]);
        }

        self.undo.clear();
        let mut updated = 0_usize;

        for i in 0..self.dirty_roots.len() {
            let root = self.dirty_roots[i];
            if self.processed_epoch[root] == self.epoch {
                continue;
            }
            self.stack.clear();
            self.stack.push(root);
            while let Some(u) = self.stack.pop() {
                self.processed_epoch[u] = self.epoch;
                let node = &self.hierarchy.nodes[u];
                let Some(local) = node.transform.to_matrix() else {
                    self.rollback_undo();
                    return Err(HierarchyError::InvalidTransform { node: u });
                };
                let matrix = match node.parent {
                    Some(parent) => self.world[parent].mul(&local),
                    None => local,
                };
                if !matrix.m.iter().flatten().all(|v| v.is_finite()) {
                    self.rollback_undo();
                    return Err(HierarchyError::InvalidTransform { node: u });
                }
                self.undo.push((u, self.world[u]));
                self.world[u] = matrix;
                updated += 1;

                let mut c = self.first_child[u];
                while c != NO_NODE {
                    self.stack.push(c);
                    c = self.next_sibling[c];
                }
            }
        }

        for r in self.dirty_roots.drain(..) {
            self.is_dirty_root[r] = false;
        }
        self.undo.clear();
        self.last_updated_count = updated;
        Ok(&self.world)
    }

    fn rollback_undo(&mut self) {
        for (idx, prev) in self.undo.drain(..).rev() {
            self.world[idx] = prev;
        }
    }
}
