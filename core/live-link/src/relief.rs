//! How high the ground of a level is at any place, for whatever is laid on it or stands on it.

use foundation::vec::DVec3;

use crate::land::Land;
use crate::level::TerrainHeightfield;
use crate::level_document::Terrain;

/// Metres to each side that [`Relief::up`] looks at.
const BESIDE: f64 = 0.5;

#[derive(Clone, Debug)]
pub struct Relief {
    size: f64,
    heights: Heights,
}

#[derive(Clone, Debug)]
enum Heights {
    Flat,
    Grid(TerrainHeightfield),
    Land(Land),
}

impl Relief {
    /// The ground as it is now. A level without any counts as flat, and so does one whose file with
    /// the ground nobody has opened yet.
    pub fn new(terrain: Option<&Terrain>) -> Self {
        let size = terrain.map_or(1.0, |terrain| f64::from(terrain.size));
        let heights = match terrain {
            None => Heights::Flat,
            Some(terrain) => match (&terrain.land, &terrain.heightfield) {
                (Some(land), _) => Heights::Land(land.clone()),
                (None, None) if terrain.stamps.is_empty() => Heights::Flat,
                (None, Some(field)) if terrain.stamps.is_empty() => Heights::Grid(field.clone()),
                _ => {
                    let mut terrain = terrain.clone();
                    terrain.settle();
                    terrain.heightfield.map_or(Heights::Flat, Heights::Grid)
                }
            },
        };
        Self { size, heights }
    }

    /// The height at a place, on the triangle of the ground that is there. Beyond its edge the
    /// ground goes on as high as it is there.
    pub fn height(&self, x: f64, z: f64) -> Result<f64, String> {
        let share = [x, z].map(|v| (v / self.size + 0.5).clamp(0.0, 1.0));
        match &self.heights {
            Heights::Flat => Ok(0.0),
            Heights::Land(land) => {
                let cells = land.cells() as f64;
                land.height(share.map(|share| share * cells))
            }
            Heights::Grid(field) => {
                let cells = [field.ncols - 1, field.nrows - 1];
                let at = |axis: usize| {
                    let at = share[axis] * cells[axis] as f64;
                    let cell = (at as usize).min(cells[axis].saturating_sub(1));
                    (cell, at - cell as f64)
                };
                let ((column, u), (row, v)) = (at(0), at(1));
                let corner = |x: usize, z: usize| {
                    f64::from(field.heights[(row + z) * field.ncols + column + x])
                };
                let corners = [corner(0, 0), corner(1, 0), corner(0, 1), corner(1, 1)];
                Ok(crate::land::on_cell(corners, [u, v]))
            }
        }
    }

    /// The way that is up from the ground at a place.
    pub fn up(&self, x: f64, z: f64) -> Result<DVec3, String> {
        let along = |dx: f64, dz: f64| -> Result<f64, String> {
            let rise = self.height(x + dx, z + dz)? - self.height(x - dx, z - dz)?;
            Ok(rise / (2.0 * BESIDE))
        };
        let up = DVec3::new(-along(BESIDE, 0.0)?, 1.0, -along(0.0, BESIDE)?);
        Ok(up.normalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ground_is_as_high_as_its_triangles() {
        let mut terrain = Terrain::flat(20.0);
        let relief = Relief::new(Some(&terrain));
        assert_eq!(relief.height(3.0, 4.0), Ok(0.0));
        assert_eq!(Relief::new(None).height(3.0, 4.0), Ok(0.0));
        terrain.heightfield = Some(TerrainHeightfield {
            ncols: 3,
            nrows: 2,
            heights: vec![0.0, 1.0, 2.0, 3.0, 4.0, 9.0],
        });
        let relief = Relief::new(Some(&terrain));
        let near = |x: f64, z: f64, wanted: f64| {
            let height = relief.height(x, z).unwrap();
            assert!((height - wanted).abs() < 1e-9, "{x} {z}: {height}");
        };
        near(0.0, -10.0, 1.0);
        near(10.0, 10.0, 9.0);
        // On both sides of the cut through the second cell.
        near(2.5, -5.0, 1.0 + 0.25 + 0.75);
        near(7.5, 5.0, 9.0 - 0.25 * 5.0 - 0.25 * 7.0);
        near(-50.0, -50.0, 0.0);
        let up = relief.up(-5.0, -9.0).unwrap();
        assert!((up.x / up.y + 0.1).abs() < 1e-9, "{up:?}");
        assert!((up.z / up.y + 0.15).abs() < 1e-9, "{up:?}");
    }
}
