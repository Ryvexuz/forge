//! What the ground of a level is like to touch, by the layers that it is made of.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::vec::Vec3;
use game_physics::{GroundTile, Surface};
use live_link::land::{Land, LandTile, TILE, TILE_POINTS, TileId};
use live_link::level_document::{GroundLayer, MAX_GROUND_LAYERS, Terrain};

use super::ground::{Ground, blend, cell_of, surface};
use super::materials::LoadedMaterial;

/// What touches the ground is no further from it than this, in metres. Trees that stand on it belong
/// to the same entity.
const NEAR: f32 = 0.2;

/// The layers of the ground with what their materials say about how they are to touch.
pub fn felt(
    terrain: Option<&Terrain>,
    materials: &BTreeMap<String, Arc<LoadedMaterial>>,
) -> Vec<GroundLayer> {
    let mut layers = terrain.map_or_else(Vec::new, |terrain| terrain.layers.clone());
    for layer in &mut layers {
        let worn = layer.material.as_ref().and_then(|name| materials.get(name));
        if let Some(material) = worn {
            material.fill(layer);
        }
    }
    layers
}

/// How each layer answers in the physics.
pub fn surfaces(layers: &[GroundLayer]) -> Vec<Surface> {
    let answer = |layer: &GroundLayer| Surface {
        friction: layer.friction,
        bounce: layer.bounce,
        grip: layer.tyre_grip(),
    };
    layers.iter().map(answer).collect()
}

/// What layers with these shares are like together.
fn mixed(surfaces: &[Surface], shares: &[u8]) -> Surface {
    let mut sum = [0.0; 3];
    for (surface, share) in surfaces.iter().zip(shares) {
        let part = f32::from(*share) / 255.0;
        for (sum, value) in sum
            .iter_mut()
            .zip([surface.friction, surface.bounce, surface.grip])
        {
            *sum += value * part;
        }
    }
    let [friction, bounce, grip] = sum;
    Surface {
        friction,
        // Rounding must not take it past the limit.
        bounce: bounce.min(1.0),
        grip,
    }
}

/// Gives a tile what its layers are like. `shares` has `columns` points in each row, and is empty
/// where the first layer covers everything.
fn cover<'a>(
    tile: GroundTile,
    surfaces: &[Surface],
    columns: usize,
    shares: impl Iterator<Item = &'a [u8]>,
) -> Result<GroundTile, String> {
    let done = match surfaces {
        [] => Ok(tile),
        [first, rest @ ..] if rest.iter().all(|other| other == first) => tile.with_surface(*first),
        [first, ..] => {
            let points: Vec<_> = shares.map(|shares| mixed(surfaces, shares)).collect();
            if points.is_empty() {
                tile.with_surface(*first)
            } else {
                tile.with_surfaces(columns, points)
            }
        }
    };
    done.map_err(|e| e.to_string())
}

/// The same for ground that is there as a whole.
pub fn cover_whole(
    tile: GroundTile,
    terrain: &Terrain,
    layers: &[GroundLayer],
) -> Result<GroundTile, String> {
    let (columns, shares) = match &terrain.mix {
        Some(mix) => (mix.ncols, &mix.shares[..]),
        None => (0, &[][..]),
    };
    let each = layers.len().max(1);
    cover(tile, &surfaces(layers), columns, shares.chunks_exact(each))
}

/// The same for a tile of large ground.
pub fn cover_tile(
    tile: GroundTile,
    surfaces: &[Surface],
    land: &LandTile,
) -> Result<GroundTile, String> {
    let each = surfaces.len().max(1);
    let rows = land.shares.chunks_exact(TILE_POINTS * each);
    // Without the points around it.
    let rows = rows.skip(1).take(TILE + 1);
    let points = rows.flat_map(|row| row[each..(TILE + 2) * each].chunks_exact(each));
    cover(tile, surfaces, TILE + 1, points)
}

/// The layer that is most of the ground at a place. `None` in a hole, beside the ground, and more
/// than [`NEAR`] above or below it if `near` is asked for.
pub fn layer_at<'a>(
    terrain: &'a Terrain,
    ground: Option<&Ground>,
    land: Option<&Land>,
    at: Vec3,
    near: bool,
) -> Option<&'a GroundLayer> {
    let each = terrain.layers.len();
    let half = terrain.size * 0.5;
    if each == 0 || !(at.x.abs() <= half && at.z.abs() <= half) {
        return None;
    }
    let (x, z, size) = (at.x.into(), at.z.into(), f64::from(terrain.size));
    let mut shares = [0.0_f32; MAX_GROUND_LAYERS];
    shares[0] = 1.0;
    let height = if let Some(ground) = ground {
        if let Some(mix) = &terrain.mix {
            let ((i, u), (j, v)) = (
                cell_of(x, size, mix.ncols - 1),
                cell_of(z, size, mix.nrows - 1),
            );
            let first = j * mix.ncols + i;
            let points = [first, first + mix.ncols, first + mix.ncols + 1, first + 1];
            shares = blended(&mix.shares, each, points, u, v);
        }
        let (columns, rows) = (ground.columns, ground.rows);
        let ((i, u), (j, v)) = (cell_of(x, size, columns - 1), cell_of(z, size, rows - 1));
        let first = j * columns + i;
        let points = [first, first + columns, first + columns + 1, first + 1];
        surface(points.map(|point| ground.heights[point]), u, v, [1.0; 2]).0
    } else {
        let land = land?;
        let cells = land.cells();
        let ((i, u), (j, v)) = (cell_of(x, size, cells), cell_of(z, size, cells));
        let id = TileId {
            level: 0,
            column: i / TILE,
            row: j / TILE,
        };
        // What cannot be read is reported by whoever needs it to stand on.
        let tile = land.tile(id).ok()?;
        let (i, j) = (i % TILE, j % TILE);
        if tile.is_hole(i, j) {
            return None;
        }
        let first = (j + 1) * TILE_POINTS + i + 1;
        let points = [
            first,
            first + TILE_POINTS,
            first + TILE_POINTS + 1,
            first + 1,
        ];
        if !tile.shares.is_empty() {
            shares = blended(&tile.shares, each, points, u, v);
        }
        surface(points.map(|point| tile.heights[point]), u, v, [1.0; 2]).0
    };
    if near && (at.y - height).abs() > NEAR {
        return None;
    }
    let most = (1..each).fold(0, |most, layer| {
        if shares[layer] > shares[most] {
            layer
        } else {
            most
        }
    });
    terrain.layers.get(most)
}

fn blended(
    shares: &[u8],
    each: usize,
    points: [usize; 4],
    u: f32,
    v: f32,
) -> [f32; MAX_GROUND_LAYERS] {
    std::array::from_fn(|layer| {
        if layer >= each {
            return 0.0;
        }
        blend(
            points.map(|point| f32::from(shares[point * each + layer])),
            u,
            v,
        )
    })
}

#[cfg(test)]
mod tests {
    use live_link::land::Rect;
    use live_link::level_document::LayerMix;

    use super::*;

    fn layered() -> Terrain {
        let mut terrain = Terrain::flat(20.0);
        terrain.layers = ["Grass", "Rock"].map(GroundLayer::new).to_vec();
        terrain
    }

    #[test]
    fn the_layer_with_the_largest_share_counts() {
        let mut terrain = layered();
        let name = |terrain: &Terrain, x: f32, y: f32| {
            let ground = Ground::new(terrain);
            let at = Vec3::new(x, y, 3.0);
            layer_at(terrain, Some(&ground), None, at, true).map(|layer| layer.name.clone())
        };
        assert_eq!(name(&terrain, 9.0, 0.0).as_deref(), Some("Grass"));
        terrain.mix = Some(LayerMix {
            ncols: 2,
            nrows: 2,
            shares: vec![255, 0, 0, 255, 255, 0, 0, 255],
        });
        assert_eq!(name(&terrain, -1.0, 0.1).as_deref(), Some("Grass"));
        assert_eq!(name(&terrain, 1.0, -0.1).as_deref(), Some("Rock"));
        assert_eq!(name(&terrain, 1.0, 2.0), None, "a tree that stands there");
        assert_eq!(name(&terrain, 10.5, 0.0), None, "beside the ground");
        terrain.layers.clear();
        terrain.mix = None;
        assert_eq!(name(&terrain, 1.0, 0.0), None);
    }

    #[test]
    fn large_ground_is_the_same() {
        let mut land = Land::flat(2, 2).unwrap();
        let rect = Rect {
            columns: 128..=256,
            rows: 0..=256,
        };
        let mut patch = land.patch(rect).unwrap();
        for shares in patch.shares.as_chunks_mut::<2>().0 {
            *shares = [55, 200];
        }
        patch.heights.fill(5.0);
        // One cell, not far from the middle.
        patch.holes[129 * 128 + 10] = true;
        land.put(&patch).unwrap();
        let mut terrain = layered();
        terrain.size = 256.0;
        let name = |x: f32, y: f32, z: f32, near: bool| {
            let at = Vec3::new(x, y, z);
            layer_at(&terrain, None, Some(&land), at, near).map(|layer| layer.name.as_str())
        };
        assert_eq!(name(-20.0, 0.0, 7.0, true), Some("Grass"));
        assert_eq!(name(20.0, 5.0, 7.0, true), Some("Rock"));
        assert_eq!(name(20.0, 0.0, 7.0, true), None);
        assert_eq!(name(20.0, 0.0, 7.0, false), Some("Rock"));
        assert_eq!(name(10.5, 5.0, 0.5, true), None, "a hole");
        let mixed = mixed(
            &[
                Surface {
                    friction: 1.0,
                    bounce: 1.0,
                    grip: 0.0,
                },
                Surface {
                    friction: 0.0,
                    bounce: 1.0,
                    grip: 2.55,
                },
            ],
            &[55, 200],
        );
        assert!((mixed.friction - 55.0 / 255.0).abs() < 1e-6);
        assert!((mixed.grip - 2.0).abs() < 1e-6 && mixed.bounce <= 1.0);
    }
}
