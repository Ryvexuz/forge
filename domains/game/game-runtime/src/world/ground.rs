//! The terrain of a level as a grid of heights.

use foundation::vec::Vec3;
use live_link::level_document::Terrain;

use super::models::Triangles;

/// Points along a side for terrain that has stamps but no heights of its own.
const PLAIN_SIDE: usize = 129;

/// Heights in metres on a square around the origin. X goes along rows, Z from row to row.
#[derive(Clone, Debug, PartialEq)]
pub struct Ground {
    pub size: f32,
    pub columns: usize,
    pub rows: usize,
    pub heights: Vec<f32>,
    /// Name of the ground look, chosen by the game.
    pub surface: String,
}

impl Ground {
    pub fn new(terrain: &Terrain) -> Self {
        let (columns, rows, heights) = match &terrain.heightfield {
            Some(field) => (field.ncols, field.nrows, field.heights.clone()),
            None if terrain.stamps.is_empty() => (2, 2, vec![0.0; 4]),
            None => (PLAIN_SIDE, PLAIN_SIDE, vec![0.0; PLAIN_SIDE * PLAIN_SIDE]),
        };
        let mut ground = Self {
            size: terrain.size,
            columns,
            rows,
            heights,
            surface: terrain.surface.clone(),
        };
        // Later strokes go on top of earlier ones. Same falloff as in Studio's viewport.
        for stamp in &terrain.stamps {
            for index in 0..ground.heights.len() {
                let at = ground.point(index);
                let (dx, dz) = (at.x - stamp.center[0], at.z - stamp.center[2]);
                let near = 1.0 - (dx * dx + dz * dz) / (stamp.radius * stamp.radius);
                if near > 0.0 {
                    ground.heights[index] += stamp.delta_y * near * near;
                }
            }
        }
        ground
    }

    pub fn point(&self, index: usize) -> Vec3 {
        let along =
            |n: usize, count: usize| (n as f32 / (count - 1).max(1) as f32 - 0.5) * self.size;
        Vec3::new(
            along(index % self.columns, self.columns),
            self.heights[index],
            along(index / self.columns, self.rows),
        )
    }

    pub fn triangles(&self) -> Triangles {
        let mut indices = Vec::with_capacity((self.columns - 1) * (self.rows - 1) * 2);
        for row in 0..self.rows - 1 {
            for column in 0..self.columns - 1 {
                let a = (row * self.columns + column) as u32;
                let below = a + self.columns as u32;
                indices.push([a, below, a + 1]);
                indices.push([a + 1, below, below + 1]);
            }
        }
        Triangles {
            vertices: (0..self.heights.len()).map(|i| self.point(i)).collect(),
            indices,
        }
    }
}

#[cfg(test)]
mod tests {
    use live_link::level::{SculptStamp, TerrainHeightfield};

    use super::*;

    #[test]
    fn heights_and_strokes_make_triangles_that_face_up() {
        let mut terrain = Terrain {
            size: 20.0,
            height_scale: 1.0,
            surface: "grass".into(),
            layers: Vec::new(),
            mix: None,
            heightfield: Some(TerrainHeightfield {
                ncols: 3,
                nrows: 2,
                heights: vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            }),
            stamps: vec![SculptStamp {
                center: [0.0, 0.0, -10.0],
                radius: 5.0,
                delta_y: 2.0,
            }],
        };
        let ground = Ground::new(&terrain);
        assert_eq!(ground.point(1), Vec3::new(0.0, 3.0, -10.0));
        assert_eq!(ground.point(5), Vec3::new(10.0, 5.0, 10.0));
        let Triangles { vertices, indices } = ground.triangles();
        assert_eq!(indices.len(), 4);
        for triangle in indices {
            let [a, b, c] = triangle.map(|i| vertices[i as usize]);
            assert!((b - a).cross(c - a).y > 0.0);
        }
        terrain.heightfield = None;
        assert_eq!(Ground::new(&terrain).rows, PLAIN_SIDE);
        terrain.stamps.clear();
        assert_eq!(Ground::new(&terrain).triangles().indices.len(), 2);
    }
}
