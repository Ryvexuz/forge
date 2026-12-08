//! 2D spatial Quadtree index for rectangular range and nearest-neighbor queries.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialPoint {
    pub id: u64,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Aabb {
    pub const fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    pub fn intersects(&self, other: &Aabb) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }

    pub fn dist_sq_to(&self, x: f64, y: f64) -> f64 {
        let dx = if x < self.min_x {
            self.min_x - x
        } else if x > self.max_x {
            x - self.max_x
        } else {
            0.0
        };
        let dy = if y < self.min_y {
            self.min_y - y
        } else if y > self.max_y {
            y - self.max_y
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
}

#[derive(Debug, Clone)]
pub struct Quadtree {
    bounds: Aabb,
    bucket_cap: usize,
    max_depth: usize,
    points: Vec<SpatialPoint>,
    children: Option<Box<[Quadtree; 4]>>,
}

impl Quadtree {
    pub fn new(bounds: Aabb, bucket_cap: usize, max_depth: usize) -> Self {
        Self {
            bounds,
            bucket_cap: bucket_cap.max(1),
            max_depth,
            points: Vec::new(),
            children: None,
        }
    }

    pub fn insert(&mut self, pt: SpatialPoint) -> bool {
        if !self.bounds.contains(pt.x, pt.y) {
            return false;
        }
        self.insert_depth(pt, 0);
        true
    }

    fn insert_depth(&mut self, pt: SpatialPoint, depth: usize) {
        if self.children.is_some() {
            let q = self.quadrant_index(pt.x, pt.y);
            if let Some(children) = self.children.as_mut() {
                children[q].insert_depth(pt, depth + 1);
            }
            return;
        }

        self.points.push(pt);
        if self.points.len() > self.bucket_cap && depth < self.max_depth {
            self.subdivide(depth);
        }
    }

    fn quadrant_index(&self, x: f64, y: f64) -> usize {
        let mx = 0.5 * (self.bounds.min_x + self.bounds.max_x);
        let my = 0.5 * (self.bounds.min_y + self.bounds.max_y);
        let right = usize::from(x >= mx);
        let top = usize::from(y >= my);
        top * 2 + right
    }

    fn subdivide(&mut self, depth: usize) {
        let mx = 0.5 * (self.bounds.min_x + self.bounds.max_x);
        let my = 0.5 * (self.bounds.min_y + self.bounds.max_y);
        let b = self.bounds;
        let quads = [
            Quadtree::new(Aabb::new(b.min_x, b.min_y, mx, my), self.bucket_cap, self.max_depth),
            Quadtree::new(Aabb::new(mx, b.min_y, b.max_x, my), self.bucket_cap, self.max_depth),
            Quadtree::new(Aabb::new(b.min_x, my, mx, b.max_y), self.bucket_cap, self.max_depth),
            Quadtree::new(Aabb::new(mx, my, b.max_x, b.max_y), self.bucket_cap, self.max_depth),
        ];
        self.children = Some(Box::new(quads));
        let existing = std::mem::take(&mut self.points);
        for pt in existing {
            self.insert_depth(pt, depth);
        }
    }

    pub fn query_rect(&self, rect: &Aabb, out: &mut Vec<u64>) {
        if !self.bounds.intersects(rect) {
            return;
        }
        for pt in &self.points {
            if rect.contains(pt.x, pt.y) {
                out.push(pt.id);
            }
        }
        if let Some(children) = self.children.as_ref() {
            for child in children.iter() {
                child.query_rect(rect, out);
            }
        }
    }

    pub fn nearest(&self, x: f64, y: f64) -> Option<(u64, f64)> {
        let mut best: Option<(u64, f64)> = None;
        self.nearest_rec(x, y, &mut best);
        best.map(|(id, d2)| (id, d2.sqrt()))
    }

    fn nearest_rec(&self, x: f64, y: f64, best: &mut Option<(u64, f64)>) {
        if let Some((_, best_d2)) = best
            && self.bounds.dist_sq_to(x, y) >= *best_d2
        {
            return;
        }
        for pt in &self.points {
            let d2 = (pt.x - x) * (pt.x - x) + (pt.y - y) * (pt.y - y);
            let better = match best {
                None => true,
                Some((best_id, best_d2)) => d2 < *best_d2 || (d2 == *best_d2 && pt.id < *best_id),
            };
            if better {
                *best = Some((pt.id, d2));
            }
        }
        if let Some(children) = self.children.as_ref() {
            let mut order: [(usize, f64); 4] = [
                (0, children[0].bounds.dist_sq_to(x, y)),
                (1, children[1].bounds.dist_sq_to(x, y)),
                (2, children[2].bounds.dist_sq_to(x, y)),
                (3, children[3].bounds.dist_sq_to(x, y)),
            ];
            order.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (idx, _) in order {
                children[idx].nearest_rec(x, y, best);
            }
        }
    }
}

pub fn brute_force_rect(points: &[SpatialPoint], rect: &Aabb) -> Vec<u64> {
    let mut ids: Vec<u64> = points
        .iter()
        .filter(|p| rect.contains(p.x, p.y))
        .map(|p| p.id)
        .collect();
    ids.sort_unstable();
    ids
}

pub fn brute_force_nearest(points: &[SpatialPoint], x: f64, y: f64) -> Option<(u64, f64)> {
    let mut best: Option<(u64, f64)> = None;
    for pt in points {
        let d2 = (pt.x - x) * (pt.x - x) + (pt.y - y) * (pt.y - y);
        let better = match best {
            None => true,
            Some((best_id, best_d2)) => d2 < best_d2 || (d2 == best_d2 && pt.id < best_id),
        };
        if better {
            best = Some((pt.id, d2));
        }
    }
    best.map(|(id, d2)| (id, d2.sqrt()))
}
