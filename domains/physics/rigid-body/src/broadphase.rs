use std::cmp::Ordering;

use crate::body::{BodyArena, BodyId};
use crate::{Aabb, PhysicsError};

#[derive(Debug, Clone, Copy)]
pub struct SapBodyEntry {
    pub id: BodyId,
    pub aabb: Aabb,
    pub is_static: bool,
}

#[derive(Debug, Clone, Copy)]
struct Endpoint {
    val: f64,
    slot: u32,
    is_max: bool,
}

#[derive(Debug, Clone, Copy)]
struct SlotMeta {
    active: bool,
    id: BodyId,
    aabb: Aabb,
    is_static: bool,
    epoch: u64,
}

impl Default for SlotMeta {
    fn default() -> Self {
        Self {
            active: false,
            id: BodyId::new(0, 0),
            aabb: Aabb::new(crate::Vec3::ZERO, crate::Vec3::ZERO),
            is_static: false,
            epoch: 0,
        }
    }
}

#[inline]
fn endpoint_cmp(a: &Endpoint, b: &Endpoint) -> Ordering {
    a.val
        .total_cmp(&b.val)
        .then_with(|| a.is_max.cmp(&b.is_max))
        .then_with(|| a.slot.cmp(&b.slot))
}

#[inline]
fn insertion_sort_endpoints(eps: &mut [Endpoint]) {
    for i in 1..eps.len() {
        let key = eps[i];
        let mut j = i;
        while j > 0 && endpoint_cmp(&eps[j - 1], &key) == Ordering::Greater {
            eps[j] = eps[j - 1];
            j -= 1;
        }
        eps[j] = key;
    }
}

#[derive(Debug, Clone)]
pub struct SapBroadphase {
    axes: [Vec<Endpoint>; 3],
    slot_meta: Vec<SlotMeta>,
    live_slots: Vec<u32>,
    active_slots: Vec<u32>,
    pairs: Vec<(BodyId, BodyId)>,
    epoch: u64,
    max_pairs: usize,
    coord_abs_max: f64,
}

impl SapBroadphase {
    pub fn new(max_bodies: usize, max_pairs: usize, coord_abs_max: f64) -> Self {
        let cap = max_bodies.min(4096);
        Self {
            axes: [
                Vec::with_capacity(cap * 2),
                Vec::with_capacity(cap * 2),
                Vec::with_capacity(cap * 2),
            ],
            slot_meta: Vec::with_capacity(cap),
            live_slots: Vec::with_capacity(cap),
            active_slots: Vec::with_capacity(256),
            pairs: Vec::with_capacity(max_pairs.min(4096)),
            epoch: 0,
            max_pairs,
            coord_abs_max,
        }
    }

    pub fn last_pairs(&self) -> &[(BodyId, BodyId)] {
        &self.pairs
    }

    pub fn query_entries(&mut self, entries: &[SapBodyEntry]) -> Result<&[(BodyId, BodyId)], PhysicsError> {
        self.epoch = self.epoch.wrapping_add(1);
        let epoch = self.epoch;
        let mut newly_added = 0usize;

        for entry in entries {
            if !entry.aabb.is_valid() {
                return Err(PhysicsError::InvalidBody {
                    detail: format!("invalid AABB for body 0x{:016x}", entry.id.raw()),
                });
            }
            let slot = entry.id.index as usize;
            if slot >= self.slot_meta.len() {
                self.slot_meta.resize(slot + 1, SlotMeta::default());
            }
            let meta = &mut self.slot_meta[slot];
            if !meta.active {
                self.live_slots.push(entry.id.index);
                for ax in &mut self.axes {
                    ax.push(Endpoint {
                        val: 0.0,
                        slot: entry.id.index,
                        is_max: false,
                    });
                    ax.push(Endpoint {
                        val: 0.0,
                        slot: entry.id.index,
                        is_max: true,
                    });
                }
                newly_added += 1;
            }
            meta.active = true;
            meta.id = entry.id;
            meta.aabb = entry.aabb;
            meta.is_static = entry.is_static;
            meta.epoch = epoch;
        }

        self.finalize_sweep(epoch, newly_added)
    }

    pub fn query_arena(&mut self, arena: &BodyArena) -> Result<&[(BodyId, BodyId)], PhysicsError> {
        self.query_arena_with_margin(arena, 0.0)
    }

    pub fn query_arena_with_margin(
        &mut self,
        arena: &BodyArena,
        margin: f64,
    ) -> Result<&[(BodyId, BodyId)], PhysicsError> {
        self.epoch = self.epoch.wrapping_add(1);
        let epoch = self.epoch;
        let mut newly_added = 0usize;

        if self.slot_meta.len() < arena.slot_count() {
            self.slot_meta.resize(arena.slot_count(), SlotMeta::default());
        }

        for body in arena.iter() {
            let mut aabb = body.world_aabb(self.coord_abs_max);
            if margin > 0.0 {
                aabb = aabb.expand(margin);
            }
            if !aabb.is_valid() {
                return Err(PhysicsError::InvalidBody {
                    detail: format!("invalid world AABB for body 0x{:016x}", body.id.raw()),
                });
            }
            let slot = body.id.index as usize;
            let meta = &mut self.slot_meta[slot];
            if !meta.active {
                self.live_slots.push(body.id.index);
                for ax in &mut self.axes {
                    ax.push(Endpoint {
                        val: 0.0,
                        slot: body.id.index,
                        is_max: false,
                    });
                    ax.push(Endpoint {
                        val: 0.0,
                        slot: body.id.index,
                        is_max: true,
                    });
                }
                newly_added += 1;
            }
            meta.active = true;
            meta.id = body.id;
            meta.aabb = aabb;
            meta.is_static = body.kind.is_static();
            meta.epoch = epoch;
        }

        self.finalize_sweep(epoch, newly_added)
    }

    fn finalize_sweep(
        &mut self,
        epoch: u64,
        newly_added: usize,
    ) -> Result<&[(BodyId, BodyId)], PhysicsError> {
        let mut needs_prune = false;
        for &slot in &self.live_slots {
            let m = &mut self.slot_meta[slot as usize];
            if m.active && m.epoch != epoch {
                m.active = false;
                needs_prune = true;
            }
        }

        if needs_prune {
            self.live_slots
                .retain(|&s| self.slot_meta[s as usize].active);
            for axis in 0..3 {
                self.axes[axis].retain(|ep| self.slot_meta[ep.slot as usize].active);
            }
        }

        for axis in 0..3 {
            for ep in &mut self.axes[axis] {
                let aabb = self.slot_meta[ep.slot as usize].aabb;
                ep.val = match (axis, ep.is_max) {
                    (0, false) => aabb.min.x,
                    (0, true) => aabb.max.x,
                    (1, false) => aabb.min.y,
                    (1, true) => aabb.max.y,
                    (_, false) => aabb.min.z,
                    (_, true) => aabb.max.z,
                };
            }
            if newly_added > 32 {
                self.axes[axis].sort_unstable_by(endpoint_cmp);
            } else {
                insertion_sort_endpoints(&mut self.axes[axis]);
            }
        }

        // Choose axis with minimum estimated 1D active overlaps (with early bailout)
        let mut best_axis = 0usize;
        let mut best_overlaps = usize::MAX;
        for (axis, eps) in self.axes.iter().enumerate() {
            let mut active = 0usize;
            let mut overlaps = 0usize;
            for ep in eps {
                if !ep.is_max {
                    overlaps = overlaps.saturating_add(active);
                    active += 1;
                    if overlaps >= best_overlaps {
                        break;
                    }
                } else {
                    active = active.saturating_sub(1);
                }
            }
            if overlaps < best_overlaps {
                best_overlaps = overlaps;
                best_axis = axis;
            }
        }

        self.active_slots.clear();
        self.pairs.clear();

        for ep in &self.axes[best_axis] {
            if !ep.is_max {
                let m_a = self.slot_meta[ep.slot as usize];
                for &other_slot in &self.active_slots {
                    let m_b = self.slot_meta[other_slot as usize];
                    if m_a.is_static && m_b.is_static {
                        continue;
                    }
                    if m_a.aabb.overlaps(m_b.aabb) {
                        if self.pairs.len() >= self.max_pairs {
                            return Err(PhysicsError::ResourceLimit {
                                context: format!(
                                    "broadphase pairs exceeded max_pairs {}",
                                    self.max_pairs
                                ),
                            });
                        }
                        let pair = if m_a.id <= m_b.id {
                            (m_a.id, m_b.id)
                        } else {
                            (m_b.id, m_a.id)
                        };
                        self.pairs.push(pair);
                    }
                }
                self.active_slots.push(ep.slot);
            } else if let Some(pos) = self.active_slots.iter().position(|&s| s == ep.slot) {
                self.active_slots.swap_remove(pos);
            }
        }

        self.pairs
            .sort_unstable_by(|a, b| a.0.raw().cmp(&b.0.raw()).then_with(|| a.1.raw().cmp(&b.1.raw())));
        self.pairs.dedup();

        Ok(&self.pairs)
    }
}
