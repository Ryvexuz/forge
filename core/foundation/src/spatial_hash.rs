//! 3D uniform-grid spatial hash over AABBs.

use crate::aabb::Aabb3;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Cell(i32, i32, i32);

pub struct SpatialHash<T> {
    cell_size: f32,
    inv_cell_size: f32,
    items: Vec<(Aabb3, T)>,
    cells: HashMap<Cell, Vec<usize>>,
    seen: Vec<u32>,
    stamp: u32,
}

impl<T> SpatialHash<T> {
    pub fn new(cell_size: f32) -> Self {
        assert!(cell_size > 0.0 && cell_size.is_finite(), "cell_size must be positive and finite");
        Self {
            cell_size,
            inv_cell_size: 1.0 / cell_size,
            items: Vec::new(),
            cells: HashMap::new(),
            seen: Vec::new(),
            stamp: 1,
        }
    }

    #[inline]
    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[inline]
    fn coord(&self, v: f32) -> i32 {
        (v * self.inv_cell_size).floor() as i32
    }

    pub fn insert(&mut self, bounds: Aabb3, value: T) {
        if bounds.is_empty() {
            return;
        }
        let idx = self.items.len();
        self.items.push((bounds, value));
        self.seen.push(0);

        let min_x = self.coord(bounds.min.x);
        let min_y = self.coord(bounds.min.y);
        let min_z = self.coord(bounds.min.z);
        let max_x = self.coord(bounds.max.x);
        let max_y = self.coord(bounds.max.y);
        let max_z = self.coord(bounds.max.z);

        for x in min_x..=max_x {
            for y in min_y..=max_y {
                for z in min_z..=max_z {
                    self.cells.entry(Cell(x, y, z)).or_default().push(idx);
                }
            }
        }
    }

    pub fn query_aabb(&mut self, query: Aabb3, out: &mut Vec<usize>) {
        out.clear();
        if query.is_empty() || self.items.is_empty() {
            return;
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.seen.fill(0);
            self.stamp = 1;
        }
        let stamp = self.stamp;

        let min_x = self.coord(query.min.x);
        let min_y = self.coord(query.min.y);
        let min_z = self.coord(query.min.z);
        let max_x = self.coord(query.max.x);
        let max_y = self.coord(query.max.y);
        let max_z = self.coord(query.max.z);

        for x in min_x..=max_x {
            for y in min_y..=max_y {
                for z in min_z..=max_z {
                    if let Some(bucket) = self.cells.get(&Cell(x, y, z)) {
                        for &idx in bucket {
                            if self.seen[idx] != stamp {
                                self.seen[idx] = stamp;
                                if self.items[idx].0.intersects(query) {
                                    out.push(idx);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&(Aabb3, T)> {
        self.items.get(idx)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.cells.clear();
        self.seen.clear();
    }
}
