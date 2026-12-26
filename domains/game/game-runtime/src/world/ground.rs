//! The terrain of a level as a grid of heights.

use foundation::vec::Vec3;
use live_link::level::TerrainHeightfield;
use live_link::level_document::Terrain;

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
        let field = if terrain.heightfield.is_none() && terrain.stamps.is_empty() {
            // Two triangles are enough for flat ground.
            TerrainHeightfield {
                ncols: 2,
                nrows: 2,
                heights: vec![0.0; 4],
            }
        } else {
            terrain.clone().settle().clone()
        };
        Self {
            size: terrain.size,
            columns: field.ncols,
            rows: field.nrows,
            heights: field.heights,
            surface: terrain.surface.clone(),
        }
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
}

/// The cell of a grid that a place is in, and where in it.
pub(super) fn cell_of(at: f64, size: f64, cells: usize) -> (usize, f32) {
    let along = (at / size + 0.5) * cells as f64;
    let cell = along.floor().clamp(0.0, (cells - 1) as f64);
    (cell as usize, (along - cell).clamp(0.0, 1.0) as f32)
}

/// Height on the triangles that physics and the picture have, with a slope that has no edges
/// between them.
pub(super) fn surface([a, b, c, d]: [f32; 4], u: f32, v: f32, cell: [f32; 2]) -> (f32, [f32; 2]) {
    // a and d are in the first row, b and c in the next.
    let height = if u + v <= 1.0 {
        a + (d - a) * u + (b - a) * v
    } else {
        c + (b - c) * (1.0 - u) + (d - c) * (1.0 - v)
    };
    let along_x = (d - a) + ((c - b) - (d - a)) * v;
    let along_z = (b - a) + ((c - d) - (b - a)) * u;
    (height, [along_x / cell[0], along_z / cell[1]])
}

/// The same without the triangles.
pub(super) fn blend([a, b, c, d]: [f32; 4], u: f32, v: f32) -> f32 {
    let (first, next) = (a + (d - a) * u, b + (c - b) * u);
    first + (next - first) * v
}

#[cfg(test)]
mod tests {
    use live_link::level::SculptStamp;

    use super::*;

    #[test]
    fn heights_and_strokes_are_where_the_level_has_them() {
        let mut terrain = Terrain {
            size: 20.0,
            height_scale: 1.0,
            surface: "grass".into(),
            layers: Vec::new(),
            mix: None,
            plants: Vec::new(),
            clearings: Vec::new(),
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
            file: None,
            land: None,
        };
        let ground = Ground::new(&terrain);
        assert_eq!(ground.point(1), Vec3::new(0.0, 3.0, -10.0));
        assert_eq!(ground.point(5), Vec3::new(10.0, 5.0, 10.0));
        terrain.heightfield = None;
        assert!(Ground::new(&terrain).rows > 100);
        terrain.stamps.clear();
        assert_eq!(Ground::new(&terrain).heights.len(), 4);
    }
}
