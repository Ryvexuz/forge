use std::collections::VecDeque;
use std::ops::Range;

use crate::{AssetDb, AssetDbError, AssetId, FastMap};

#[derive(Default)]
struct Affected {
    prerequisites: usize,
    dependents: Range<usize>,
}

impl AssetDb {
    /// Group changed assets and their transitive dependents into refresh batches.
    ///
    /// Each ID appears once, in the earliest batch after all of its affected
    /// prerequisites, even if it was itself listed as changed. IDs within a
    /// batch are sorted. Empty input yields no batches. An unknown input ID
    /// returns [`AssetDbError::NotFound`] without a partial plan.
    pub fn refresh_plan(&self, changed: &[AssetId]) -> Result<Vec<Vec<AssetId>>, AssetDbError> {
        let mut affected = FastMap::<u32, Affected>::default();
        for &id in changed {
            let slot = self
                .slot_of(id)
                .ok_or_else(|| AssetDbError::NotFound(format!("{id:?}")))?;
            affected.entry(slot).or_default();
        }

        // Walk each affected slot's reverse adjacency once. Keep the edges
        // together for scheduling, counting only prerequisites we visit.
        let mut stack: Vec<_> = affected.keys().copied().collect();
        let mut edges = Vec::new();
        while let Some(slot) = stack.pop() {
            let start = edges.len();
            self.slots[slot as usize].rev.for_each(|dependent| {
                edges.push(dependent);
                let node = affected.entry(dependent).or_insert_with(|| {
                    stack.push(dependent);
                    Affected::default()
                });
                node.prerequisites += 1;
            });
            affected.get_mut(&slot).unwrap().dependents = start..edges.len();
        }

        // Kahn's algorithm with a boundary between successive ready sets.
        let mut ready: VecDeque<_> = affected
            .iter()
            .filter_map(|(&slot, node)| (node.prerequisites == 0).then_some(slot))
            .collect();
        let mut batches = Vec::new();
        while !ready.is_empty() {
            let mut batch = Vec::with_capacity(ready.len());
            for _ in 0..ready.len() {
                let slot = ready.pop_front().unwrap();
                batch.push(self.slots[slot as usize].asset_id);
                let node = affected.remove(&slot).unwrap();
                for &dependent in &edges[node.dependents] {
                    let pending = &mut affected.get_mut(&dependent).unwrap().prerequisites;
                    *pending -= 1;
                    if *pending == 0 {
                        ready.push_back(dependent);
                    }
                }
            }
            batch.sort_unstable();
            batches.push(batch);
        }
        debug_assert!(affected.is_empty(), "asset dependencies must form a DAG");
        Ok(batches)
    }
}
