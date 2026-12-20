//! Faceted-backend fillets and chamfers.
//!
//! OCCT blends edges analytically. The faceted backend (pure Rust, planar faces) blends a
//! straight edge between two planar faces by extruding the blend cross-section along the edge
//! and cutting it away (convex edges) or adding it (concave edges): a chamfer removes or adds
//! the triangle between the two set-back points, a fillet the region between the faces and a
//! polygonal arc tangent to both (chord tolerance [`super::mesh::CHORD_TOL_MM`]). Corners where
//! several blended edges meet are mitred, not rolled.

use mesh_kernel::halfedge::Mesh;

use super::mesh::{frame_map, prism_mesh, segments_for_radius};
use crate::error::{ErrorCode, ModelError};
use crate::prov::{V3, add, cross, dist, dot, norm, scale, sub, unit};

/// A straight edge between two planar faces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlendEdge {
    pub a: V3,
    pub b: V3,
    /// Outward normals of the two faces.
    pub n: [V3; 2],
    /// In-face unit directions pointing from the edge into each face.
    pub t: [V3; 2],
}

/// The extruded blend tool for one edge.
pub struct Tool {
    pub mesh: Mesh,
    /// True for concave edges (the tool is added), false for convex ones (cut away).
    pub add: bool,
    /// Fillet arc center at `a`, edge direction and length (for provenance).
    pub arc: Option<(V3, V3, f64)>,
}

fn bad(msg: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::BadArgument, msg)
        .with_hint("select straight sharp edges between flat faces (e.g. edges=vertical)")
}

/// Builds the tool that fillets (`fillet = true`, radius `size`) or chamfers (set-back `size`)
/// edge `e`.
pub fn tool(e: &BlendEdge, size: f64, fillet: bool) -> Result<Tool, ModelError> {
    let len = dist(e.a, e.b);
    let w = unit(sub(e.b, e.a)).ok_or_else(|| bad("edge has zero length"))?;
    let [n1, n2] = e.n;
    let [t1, t2] = e.t;
    let c = dot(n1, n2);
    if c > 1.0 - 1e-6 {
        return Err(bad(
            "edge is smooth (its faces are tangent); nothing to blend",
        ));
    }
    if c < -1.0 + 1e-6 {
        return Err(bad(
            "edge is a knife edge (faces fold back); cannot blend it",
        ));
    }
    let convex = dot(t1, n2) < 0.0;
    // Outward (convex) or into-material (concave) overshoot keeps tool faces off the part faces.
    let s = if convex { 1.0 } else { -1.0 };
    let eps = (0.05 * size).max(1e-3);
    let a = e.a;
    let mut poly: Vec<V3> = Vec::new();
    let mut arc = None;
    if fillet {
        let k = size / (1.0 + c);
        let o = sub(a, scale(add(n1, n2), s * k));
        let p1 = add(o, scale(n1, s * size));
        let p2 = add(o, scale(n2, s * size));
        poly.push(add(p1, scale(n1, s * eps)));
        poly.push(add(a, scale(add(n1, n2), s * eps)));
        poly.push(add(p2, scale(n2, s * eps)));
        // Arc p2 -> p1 around o on the side facing the edge.
        let theta = c.clamp(-1.0, 1.0).acos();
        let segs = ((segments_for_radius(size) as f64 * theta / std::f64::consts::TAU).ceil()
            as usize)
            .max(2);
        let (d2, d1) = (scale(n2, s), scale(n1, s));
        for i in 0..=segs {
            let f = i as f64 / segs as f64;
            let dir = slerp(d2, d1, theta, f);
            poly.push(add(o, scale(dir, size)));
        }
        arc = Some((o, w, len));
    } else {
        let p1 = add(a, scale(t1, size));
        let p2 = add(a, scale(t2, size));
        poly.push(p1);
        poly.push(add(p1, scale(n1, s * eps)));
        poly.push(add(a, scale(add(n1, n2), s * eps)));
        poly.push(add(p2, scale(n2, s * eps)));
        poly.push(p2);
    }
    // Local frame: e1 along n1 (perpendicular to the edge), e2 = w x e1; e1 x e2 = w.
    let e1 = unit(sub(n1, scale(w, dot(n1, w)))).ok_or_else(|| bad("degenerate face normal"))?;
    let e2 = cross(w, e1);
    let local: Vec<[f64; 2]> = poly
        .iter()
        .map(|p| {
            let d = sub(*p, a);
            [dot(d, e1), dot(d, e2)]
        })
        .collect();
    let mesh = prism_mesh(&local, 0.0, len)?;
    let mesh = frame_map(&mesh, a, e1, e2, w)?;
    Ok(Tool {
        mesh,
        add: !convex,
        arc,
    })
}

/// Distance from the edge to where the blend meets each face, along that face.
pub fn setback(e: &BlendEdge, size: f64, fillet: bool) -> f64 {
    if !fillet {
        return size;
    }
    // Tangent point distance: r * tan(theta / 2) with theta the angle between the normals.
    let c = dot(e.n[0], e.n[1]).clamp(-1.0, 1.0);
    let theta = c.acos();
    size * (theta / 2.0).tan()
}

/// Spherical interpolation between unit vectors `a` and `b` separated by `theta`.
fn slerp(a: V3, b: V3, theta: f64, f: f64) -> V3 {
    if theta < 1e-9 {
        return a;
    }
    let s = theta.sin();
    let wa = ((1.0 - f) * theta).sin() / s;
    let wb = (f * theta).sin() / s;
    let v = add(scale(a, wa), scale(b, wb));
    let l = norm(v);
    if l > 0.0 { scale(v, 1.0 / l) } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convex_box_edge_tools_have_expected_area() {
        // Vertical edge x=10, y=0 of a 10x10x5 box: faces +x (right) and -y (front).
        let e = BlendEdge {
            a: [10.0, 0.0, 0.0],
            b: [10.0, 0.0, 5.0],
            n: [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0]],
            t: [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]],
        };
        let ch = tool(&e, 1.0, false).unwrap();
        assert!(!ch.add);
        let st = super::super::mesh::stats(&ch.mesh);
        assert!(st.watertight && st.volume_mm3 > 0.0);
        let fi = tool(&e, 2.0, true).unwrap();
        let (o, w, len) = fi.arc.unwrap();
        assert!(dist(o, [8.0, 2.0, 0.0]) < 1e-9 && w == [0.0, 0.0, 1.0] && len == 5.0);
    }
}
