//! The terrain of a level as a grid of heights.

use foundation::vec::Vec3;
use game_physics::Post;
use live_link::level::TerrainHeightfield;
use live_link::level_document::Terrain;

use super::plants::{Area, Grove};

/// Heights in metres on a square around the origin. X goes along rows, Z from row to row.
#[derive(Clone, Debug, PartialEq)]
pub struct Ground {
    pub size: f32,
    pub columns: usize,
    pub rows: usize,
    pub heights: Vec<f32>,
    /// Name of the ground look, chosen by the game.
    pub surface: String,
    /// Trunks of what grows on it, if anybody has asked for them.
    pub posts: Vec<Post>,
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
            posts: Vec::new(),
        }
    }

    /// The same with what stands in the way on it.
    pub fn planted(terrain: &Terrain) -> Self {
        let mut ground = Self::new(terrain);
        if let Some(grove) = Grove::new(terrain, None) {
            // Only ground that is read from a file can fail.
            ground.posts = grove.posts(&Area::ALL).unwrap_or_default();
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
