//! Simple bodies to look at a material on, each about a metre large.

use game_runtime::world::Model;

#[derive(Clone, Copy)]
struct Point {
    at: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

/// Rows of `across` squares, `up` of them. `point` says where something is, from 0 to 1 each way.
fn sheet(
    points: &mut Vec<Point>,
    corners: &mut Vec<u32>,
    [across, up]: [u32; 2],
    point: impl Fn(f32, f32) -> Point,
) {
    let first = points.len() as u32;
    for y in 0..=up {
        for x in 0..=across {
            points.push(point(x as f32 / across as f32, y as f32 / up as f32));
        }
    }
    let row = across + 1;
    for y in 0..up {
        for x in 0..across {
            let a = first + y * row + x;
            corners.extend([a, a + row, a + 1, a + 1, a + row, a + row + 1]);
        }
    }
}

fn model(points: &[Point], corners: &[u32]) -> Result<Model, String> {
    let mut bytes = Vec::new();
    let mut put = |numbers: &mut dyn Iterator<Item = f32>| {
        let from = bytes.len();
        bytes.extend(numbers.flat_map(f32::to_le_bytes));
        (from, bytes.len() - from)
    };
    let mut views = vec![
        put(&mut points.iter().flat_map(|p| p.at)),
        put(&mut points.iter().flat_map(|p| p.normal)),
        put(&mut points.iter().flat_map(|p| p.uv)),
    ];
    let from = bytes.len();
    bytes.extend(corners.iter().flat_map(|corner| corner.to_le_bytes()));
    views.push((from, bytes.len() - from));
    let views: Vec<String> = (views.iter())
        .map(|(from, size)| {
            format!(r#"{{ "buffer": 0, "byteOffset": {from}, "byteLength": {size} }}"#)
        })
        .collect();
    let edge = |far: fn(f32, f32) -> f32| {
        [0, 1, 2].map(|axis| {
            points
                .iter()
                .map(|p| p.at[axis])
                .fold(points[0].at[axis], far)
        })
    };
    let ([a, b, c], [d, e, f]) = (edge(f32::min), edge(f32::max));
    let (count, all) = (points.len(), corners.len());
    let text = format!(
        r#"{{ "asset": {{ "version": "2.0" }},
        "buffers": [{{ "uri": "all", "byteLength": {} }}],
        "bufferViews": [{}],
        "accessors": [
            {{ "bufferView": 0, "componentType": 5126, "count": {count}, "type": "VEC3",
               "min": [{a}, {b}, {c}], "max": [{d}, {e}, {f}] }},
            {{ "bufferView": 1, "componentType": 5126, "count": {count}, "type": "VEC3" }},
            {{ "bufferView": 2, "componentType": 5126, "count": {count}, "type": "VEC2" }},
            {{ "bufferView": 3, "componentType": 5125, "count": {all}, "type": "SCALAR" }}
        ],
        "materials": [{{ "pbrMetallicRoughness": {{ "metallicFactor": 0, "roughnessFactor": 0.6,
            "baseColorFactor": [0.6, 0.6, 0.6, 1] }} }}],
        "meshes": [{{ "primitives": [{{ "indices": 3, "material": 0,
            "attributes": {{ "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 }} }}] }}],
        "nodes": [{{ "mesh": 0 }}], "scenes": [{{ "nodes": [0] }}], "scene": 0 }}"#,
        bytes.len(),
        views.join(", "),
    );
    Model::new(text.into_bytes(), |_| Ok(bytes.clone()))
}

/// With its pictures twice round it, so that they are not stretched.
pub fn ball() -> Result<Model, String> {
    let (mut points, mut corners) = (Vec::new(), Vec::new());
    sheet(&mut points, &mut corners, [96, 48], |x, y| {
        let (sin, cos) = (x * std::f32::consts::TAU).sin_cos();
        let (flat, high) = (y * std::f32::consts::PI).sin_cos();
        let normal = [cos * flat, high, -sin * flat];
        Point {
            at: normal.map(|v| v * 0.5),
            normal,
            uv: [x * 2.0, y],
        }
    });
    model(&points, &corners)
}

pub fn cube() -> Result<Model, String> {
    let (mut points, mut corners) = (Vec::new(), Vec::new());
    // The way to the right, up and out of each side.
    let sides: [[[f32; 3]; 3]; 6] = [
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
        [[0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
        [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]],
        [[1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]],
        [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]],
    ];
    for [right, up, out] in sides {
        sheet(&mut points, &mut corners, [16, 16], |x, y| Point {
            at: [0, 1, 2]
                .map(|i| right[i] * (x - 0.5) * 0.8 + up[i] * (0.5 - y) * 0.8 + out[i] * 0.4),
            normal: out,
            uv: [x, y],
        });
    }
    model(&points, &corners)
}

/// It lies flat and has enough points for waves.
pub fn plane() -> Result<Model, String> {
    let (mut points, mut corners) = (Vec::new(), Vec::new());
    sheet(&mut points, &mut corners, [96, 96], |x, y| Point {
        at: [(x - 0.5) * 2.0, 0.0, (y - 0.5) * 2.0],
        normal: [0.0, 1.0, 0.0],
        uv: [x, y],
    });
    model(&points, &corners)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Triangles face where their normals do, or they would be black or not there at all.
    #[test]
    fn every_triangle_faces_outwards() {
        for (name, solid) in [("ball", ball()), ("cube", cube()), ("plane", plane())] {
            let solid = solid.unwrap_or_else(|e| panic!("{name}: {e}"));
            let part = &solid.document.meshes[0].primitives[0];
            let (corners, _) = part.indices.as_chunks::<3>();
            let mut seen = 0;
            for corner in corners {
                let at = corner.map(|c| part.positions[c as usize]);
                let way = |to: [f32; 3]| [0, 1, 2].map(|i| to[i] - at[0][i]);
                let (a, b) = (way(at[1]), way(at[2]));
                let out = [
                    a[1] * b[2] - a[2] * b[1],
                    a[2] * b[0] - a[0] * b[2],
                    a[0] * b[1] - a[1] * b[0],
                ];
                let normal = part.normals[corner[0] as usize];
                let same: f32 = out.iter().zip(normal).map(|(a, b)| a * b).sum();
                let size: f32 = out.iter().map(|v| v * v).sum::<f32>().sqrt();
                // The ball has flat ones at its poles.
                if size > 1e-6 {
                    assert!(same > 0.5 * size, "{name}: {corner:?} {same} {size}");
                    seen += 1;
                }
            }
            assert!(seen > 1000, "{name}: {seen}");
        }
    }
}
