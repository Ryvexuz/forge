//! Built tiles that are kept from one start to the next, so that a level builds its surfaces once.
//!
//! A tile is named by a sum of all that it is made from: where it lies, the sizes of the grid,
//! the settings, its triangles, its volumes and the code that turns them into polygons. What is
//! found under a name is therefore what building would give, bit for bit. A file that is damaged
//! or does not say this name is left alone, and the tile is built.

use foundation::sha256::sha256;

use crate::build::{Grid, Triangle};
use crate::save::{Reader, Writer, read_tile, write_tile};
use crate::tile::TileData;
use crate::types::{BuildSettings, Volume};

/// Where built tiles are kept.
pub trait TileStore: Send + Sync + std::fmt::Debug {
    /// What [`TileStore::keep`] was given for this name, if it is still there.
    fn find(&self, name: &[u8; 32]) -> Option<Vec<u8>>;
    fn keep(&self, name: &[u8; 32], file: Vec<u8>);
}

const fn mixed(mut sum: u64, text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        sum = (sum ^ bytes[at] as u64).wrapping_mul(0x0000_0100_0000_01b3);
        at += 1;
    }
    sum
}

/// The version of the algorithm: a sum of its source and of the versions of what it uses, so that
/// no change of it can give a level the tiles of another one.
const VERSION: u64 = {
    let mut sum = 0xcbf2_9ce4_8422_2325;
    sum = mixed(sum, include_str!("build.rs"));
    sum = mixed(sum, include_str!("erode.rs"));
    sum = mixed(sum, include_str!("field.rs"));
    sum = mixed(sum, include_str!("room.rs"));
    sum = mixed(sum, include_str!("outline.rs"));
    sum = mixed(sum, include_str!("net.rs"));
    sum = mixed(sum, include_str!("polygons.rs"));
    sum = mixed(sum, include_str!("geom.rs"));
    sum = mixed(sum, include_str!("tile.rs"));
    sum = mixed(sum, include_str!("save.rs"));
    sum = mixed(sum, include_str!("kept.rs"));
    mixed(sum, include_str!("../Cargo.toml"))
};

const MAGIC: &[u8; 4] = b"FGNT";
/// The mark and the name before the tile, and the sum after it.
const AROUND: usize = 4 + 32 + 32;

/// The name of the tile that `triangles` and `volumes` give in this place.
pub(crate) fn name(
    coord: (i32, i32),
    grid: &Grid,
    settings: &BuildSettings,
    triangles: &[Triangle],
    volumes: &[&Volume],
) -> [u8; 32] {
    // Taken apart whole, so that a new field cannot be forgotten here.
    let Grid {
        cell,
        cell_height,
        tile_cells,
        border,
        agent_radius,
        height,
        climb,
        ledge,
        min_slope_normal,
        max_climb,
        tall,
        // Only surveys have it.
        coarse: _,
    } = *grid;
    let BuildSettings {
        // These three are in the grid.
        cell_size: _,
        cell_height: _,
        tile_cells: _,
        min_region_cells,
        merge_region_cells,
        max_edge_length,
        max_simplification_error,
        detail_sample_distance,
        detail_max_error,
        method,
        // The tiles are the same with any number of threads.
        pool: _,
    } = settings;
    let mut all = Writer(Vec::with_capacity(256 + triangles.len() * 41));
    all.u64(VERSION);
    all.u32(coord.0 as u32);
    all.u32(coord.1 as u32);
    for value in [
        cell,
        cell_height,
        agent_radius,
        min_slope_normal,
        max_climb,
        tall,
        *max_edge_length,
        *max_simplification_error,
        *detail_sample_distance,
        *detail_max_error,
    ] {
        all.f32(value);
    }
    all.u8(*method as u8);
    for value in [
        tile_cells,
        border,
        height,
        climb,
        ledge,
        *min_region_cells,
        *merge_region_cells,
    ] {
        all.u16(value);
    }
    all.u32(triangles.len() as u32);
    for &Triangle {
        corners,
        area,
        solid,
    } in triangles
    {
        for corner in corners {
            all.point(corner);
        }
        all.u8(area);
        all.u32(solid);
    }
    all.u32(volumes.len() as u32);
    for volume in volumes {
        let Volume {
            outline,
            min_y,
            max_y,
            area,
        } = *volume;
        all.u32(outline.len() as u32);
        for &[x, z] in outline {
            all.f32(x);
            all.f32(z);
        }
        all.f32(*min_y);
        all.f32(*max_y);
        all.u8(area.unwrap_or(u8::MAX));
    }
    sha256(&all.0)
}

/// A tile as the file of its name.
pub(crate) fn written(name: &[u8; 32], data: &TileData) -> Vec<u8> {
    let mut out = Writer(MAGIC.to_vec());
    out.0.extend_from_slice(name);
    write_tile(&mut out, data);
    let sum = sha256(&out.0);
    out.0.extend_from_slice(&sum);
    out.0
}

/// `None` if this is not the whole file of this name.
pub(crate) fn read(name: &[u8; 32], file: &[u8]) -> Option<TileData> {
    if file.len() < AROUND {
        return None;
    }
    let (before, sum) = file.split_last_chunk::<32>()?;
    let rest = before.strip_prefix(MAGIC)?.strip_prefix(name)?;
    if sha256(before) != *sum {
        return None;
    }
    let mut input = Reader(rest);
    let data = read_tile(&mut input).ok()?;
    input.0.is_empty().then_some(data)
}
