//! Cutting a convex polyhedron by half-spaces, which is how Voronoi cells are
//! built.

use foundation::vec::DVec3 as Vec3;

/// A closed surface as a list of polygons, each counter-clockwise from outside.
#[derive(Debug, Clone)]
pub struct PolygonSoup {
    pub faces: Vec<Vec<Vec3>>,
}

/// The six faces of an axis-aligned box.
pub fn make_box_soup(min: Vec3, max: Vec3) -> PolygonSoup {
    let v = [
        Vec3::new(min.x, min.y, min.z), // 0
        Vec3::new(max.x, min.y, min.z), // 1
        Vec3::new(max.x, max.y, min.z), // 2
        Vec3::new(min.x, max.y, min.z), // 3
        Vec3::new(min.x, min.y, max.z), // 4
        Vec3::new(max.x, min.y, max.z), // 5
        Vec3::new(max.x, max.y, max.z), // 6
        Vec3::new(min.x, max.y, max.z), // 7
    ];
    PolygonSoup {
        faces: vec![
            vec![v[0], v[3], v[2], v[1]], // -Z
            vec![v[4], v[5], v[6], v[7]], // +Z
            vec![v[0], v[4], v[7], v[3]], // -X
            vec![v[1], v[2], v[6], v[5]], // +X
            vec![v[0], v[1], v[5], v[4]], // -Y
            vec![v[3], v[7], v[6], v[2]], // +Y
        ],
    }
}

/// Clips convex `PolygonSoup` to half-space `(p - origin) . n <= 0`, adding planar cap on slice plane.
pub fn clip_soup_halfspace(soup: &PolygonSoup, plane_pt: Vec3, n: Vec3) -> Option<PolygonSoup> {
    let eps = 1e-11;
    let mut out_faces = Vec::new();
    let mut cap_edges: Vec<(Vec3, Vec3)> = Vec::new();

    for poly in &soup.faces {
        if poly.len() < 3 {
            continue;
        }
        let dists: Vec<f64> = poly.iter().map(|&p| (p - plane_pt).dot(n)).collect();
        let mut clipped = Vec::new();
        for i in 0..poly.len() {
            let j = (i + 1) % poly.len();
            let a = poly[i];
            let b = poly[j];
            let da = dists[i];
            let db = dists[j];
            let in_a = da <= eps;
            let in_b = db <= eps;
            if in_a {
                clipped.push(a);
            }
            if in_a != in_b {
                let denom = da - db;
                let t = if denom.abs() < 1e-15 {
                    0.5
                } else {
                    (da / denom).clamp(0.0, 1.0)
                };
                let hit = a + (b - a) * t;
                clipped.push(hit);
            }
        }
        // Deduplicate near-identical consecutive polygon vertices
        let mut clean = Vec::with_capacity(clipped.len());
        for p in clipped {
            if clean
                .last()
                .is_none_or(|prev: &Vec3| (p - *prev).length_sq() > 1e-22)
            {
                clean.push(p);
            }
        }
        if clean.len() > 2 && (clean[0] - *clean.last().unwrap()).length_sq() <= 1e-22 {
            clean.pop();
        }
        if clean.len() >= 3 {
            // Track directed boundary edges lying right on the clip plane (`|dist| <= 1e-9`) to form cap polygon.
            for i in 0..clean.len() {
                let a = clean[i];
                let b = clean[(i + 1) % clean.len()];
                if (a - plane_pt).dot(n).abs() <= 1e-8 && (b - plane_pt).dot(n).abs() <= 1e-8 {
                    cap_edges.push((b, a)); // Reversed direction closes outward loop with +n normal
                }
            }
            out_faces.push(clean);
        }
    }

    if out_faces.is_empty() {
        return None;
    }

    // Reconstruct ordered cap loop from directed edges on the cut plane if >= 3 edges
    if cap_edges.len() >= 3 {
        let mut used = vec![false; cap_edges.len()];
        let mut cap = vec![cap_edges[0].0, cap_edges[0].1];
        used[0] = true;
        for _ in 1..cap_edges.len() {
            let cur = *cap.last().unwrap();
            let mut best_idx = None;
            let mut best_d = 1e-10_f64;
            for (k, e) in cap_edges.iter().enumerate() {
                if !used[k] {
                    let d = (e.0 - cur).length_sq();
                    if d < best_d {
                        best_d = d;
                        best_idx = Some(k);
                    }
                }
            }
            let Some(k) = best_idx else {
                break;
            };
            used[k] = true;
            if (cap_edges[k].1 - cap[0]).length_sq() <= 1e-10 {
                break;
            }
            cap.push(cap_edges[k].1);
        }
        if cap.len() >= 3 {
            // Ensure outward winding matches plane normal `n`
            let mut fnrm = Vec3::ZERO;
            for i in 1..cap.len() - 1 {
                fnrm += (cap[i] - cap[0]).cross(cap[i + 1] - cap[0]);
            }
            if fnrm.dot(n) < 0.0 {
                cap.reverse();
            }
            out_faces.push(cap);
        }
    }

    Some(PolygonSoup { faces: out_faces })
}
