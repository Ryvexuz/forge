//! Draws the ground of a level, small as one grid or large in tiles that come and go.

use foundation::file_bytes::FileBytes;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::vec::Vec3;
use gpu::scene::{
    Ground as Grid, GroundId, GroundLayer as Layer, GroundLaying, GroundMix, LoadedTile, Picture,
    PictureFile, Region, SceneRenderer, TileLoader, WideGround, WideTile, WideTileData,
};
use live_link::land::{Land, TileId};
use live_link::level_document::{GroundLayer, LayerMix, Terrain};
use materials::Laying;

use super::crew::{Crew, Task};
use super::ground::Ground;
use super::materials::{GroundPicture, LaidMaterial};

/// Bytes of tiles that the graphics card may copy per frame.
const UPLOADS: u64 = 2 << 20;

/// What a layer looks like, to know whether it changed: also which bytes its pictures come from.
type Seen = (GroundLayer, [Option<(usize, usize)>; 3], Option<Laying>);

impl GroundPicture<'_> {
    /// Where it is, which is another place for another one.
    fn place(&self) -> (usize, usize) {
        match self {
            Self::File(file) => (file.id(), file.len()),
            Self::Read(file) => (Arc::as_ptr(file).addr(), 0),
        }
    }
}

/// The ground as the renderer has it.
#[derive(Default)]
pub struct Floor {
    shown: Option<Shown>,
    id: Option<GroundId>,
    crew: Crew,
}

struct Shown {
    size: f32,
    layers: Vec<Seen>,
    body: Body,
}

enum Body {
    Grid(Ground, Option<LayerMix>),
    Wide(Box<Wide>),
}

struct Wide {
    land: Land,
    loader: TileLoader,
    coming: BTreeMap<WideTile, Task<Result<LoadedTile, String>>>,
    /// Those that were made ready when there was no time left to take them.
    landed: Vec<LoadedTile>,
    /// Those that cannot be read. They are not asked for again.
    broken: BTreeSet<WideTile>,
}

/// The look of ground without layers.
fn plain() -> Picture {
    const SIDE: u32 = 128;
    // Linear green and the colour of dry earth, in patches.
    let (green, earth) = ([0.16_f32, 0.20, 0.09], [0.24, 0.22, 0.13]);
    let wave = |x: u32, y: u32, a: u32, b: u32| {
        let turn = std::f32::consts::TAU / SIDE as f32;
        ((x * a) as f32 * turn + ((y * b) as f32 * turn).sin() * 1.7).sin()
    };
    let texel = |i: u32| {
        let (x, y) = (i % SIDE, i / SIDE);
        let sum = wave(x, y, 1, 2) + wave(y, x, 2, 1) + 0.6 * wave(x + y, x, 3, 5);
        let part = (0.5 + sum * 0.2).clamp(0.0, 1.0);
        let mixed = |k: usize| green[k] + (earth[k] - green[k]) * part;
        let coded = |v: f32| ((1.055 * v.powf(1.0 / 2.4) - 0.055) * 255.0).round() as u8;
        [coded(mixed(0)), coded(mixed(1)), coded(mixed(2)), 255]
    };
    Picture {
        width: SIDE,
        height: SIDE,
        rgba: (0..SIDE * SIDE).flat_map(texel).collect(),
    }
}

/// What a layer is made of: how its material lays its pictures, and those.
type Found<'a> = (Option<Laying>, [Option<GroundPicture<'a>>; 3]);

fn broken(layer: &GroundLayer, error: &str) -> String {
    format!("a picture of the ground `{}`: {error}", layer.name)
}

/// Layers with their pictures.
struct Looks {
    layers: Vec<GroundLayer>,
    pictures: Vec<[Option<Arc<PictureFile>>; 3]>,
    /// How those with a material are laid.
    laid: Vec<Option<Laying>>,
    plain: Option<Arc<PictureFile>>,
}

impl Looks {
    /// Pictures that cannot be read are left out and named in `notes`.
    fn new(layers: &[GroundLayer], found: Vec<Found>, notes: &mut Vec<String>) -> Self {
        let (laid, pictures): (Vec<_>, Vec<_>) = found.into_iter().unzip();
        let read = threads::each(3 * pictures.len(), |at| {
            Some(match pictures[at / 3][at % 3].as_ref()? {
                GroundPicture::Read(file) => Ok(Arc::clone(file)),
                GroundPicture::File(file) => PictureFile::open(file).map(Arc::new),
            })
        });
        let mut read = read.into_iter();
        let mut open = |layer: &GroundLayer| {
            let picture = read.next().expect("there are three for each")?;
            picture.map_err(|e| notes.push(broken(layer, &e))).ok()
        };
        Self {
            pictures: (layers.iter())
                .map(|layer| std::array::from_fn(|_| open(layer)))
                .collect(),
            laid,
            plain: layers.is_empty().then(|| Arc::new(plain().into())),
            layers: layers.to_vec(),
        }
    }

    /// Unpacks every picture and leaves out those where that fails. Returns whether there were any.
    fn without_broken(&mut self, notes: &mut Vec<String>) -> bool {
        let before = notes.len();
        for (layer, pictures) in self.layers.iter().zip(&mut self.pictures) {
            for picture in pictures {
                if let Some(Err(e)) = picture.as_ref().map(|picture| picture.pixels()) {
                    notes.push(broken(layer, &e));
                    *picture = None;
                }
            }
        }
        notes.len() > before
    }

    fn layers(&self) -> Vec<Layer<'_>> {
        if let Some(plain) = &self.plain {
            return vec![Layer {
                color: Some(plain),
                tile: 48.0,
                roughness: 0.95,
                ..Layer::default()
            }];
        }
        let layers = self.layers.iter().zip(&self.pictures).zip(&self.laid);
        layers
            .map(|((layer, [color, normal, data]), laid)| {
                let plain = Layer {
                    color: color.as_ref(),
                    normal: normal.as_ref(),
                    data: data.as_ref(),
                    tile: layer.tile,
                    tint: layer.color,
                    roughness: layer.roughness,
                    relief: 1.0,
                    laying: None,
                };
                let Some(laid) = laid else {
                    return plain;
                };
                let [across, up] = laid.size;
                Layer {
                    tile: across,
                    tint: std::array::from_fn(|k| layer.color[k] * laid.tint[k]),
                    relief: laid.relief,
                    laying: Some(GroundLaying {
                        up,
                        cells: laid.cells,
                        kind: laid.kind,
                        turned: laid.turned,
                        dirt: laid.dirt.map_or(0.0, |(amount, _)| amount),
                        depth: laid.depth,
                        dirt_color: laid.dirt.map_or([0.0; 3], |(_, color)| color),
                    }),
                    ..plain
                }
            })
            .collect()
    }
}

fn mix_of(mix: Option<&LayerMix>) -> Option<GroundMix<'_>> {
    mix.map(|mix| GroundMix {
        columns: mix.ncols as u32,
        rows: mix.nrows as u32,
        shares: &mix.shares,
    })
}

/// The smallest rectangle with every point that differs. Both have rows of `columns` points with
/// `each` values.
pub(super) fn change<T: PartialEq>(
    old: &[T],
    new: &[T],
    columns: usize,
    each: usize,
) -> Option<Region> {
    let (mut rows, mut span): (Option<[usize; 2]>, _) = (None, [usize::MAX, 0]);
    let row = columns * each;
    for (z, (a, b)) in old.chunks(row).zip(new.chunks(row)).enumerate() {
        let differs = |(a, b): (&T, &T)| a != b;
        let Some(first) = a.iter().zip(b).position(differs) else {
            continue;
        };
        let last = a.iter().zip(b).rposition(differs).unwrap_or(first);
        rows = Some([rows.map_or(z, |[first, _]| first), z]);
        span = [span[0].min(first / each), span[1].max(last / each)];
    }
    rows.map(|[top, bottom]| Region {
        column: span[0] as u32,
        row: top as u32,
        columns: (span[1] + 1 - span[0]) as u32,
        rows: (bottom + 1 - top) as u32,
    })
}

/// The values of a region, row by row.
fn cut<T: Copy>(from: &[T], region: Region, columns: usize, each: usize) -> Vec<T> {
    let rows = region.row as usize..(region.row + region.rows) as usize;
    let start = |z: usize| (z * columns + region.column as usize) * each;
    rows.flat_map(|z| &from[start(z)..start(z) + region.columns as usize * each])
        .copied()
        .collect()
}

fn shown(error: gpu::GpuError) -> String {
    error.to_string()
}

impl Floor {
    pub fn ids(&self) -> &[GroundId] {
        self.id.as_slice()
    }

    /// For a new renderer.
    pub fn forget(&mut self) {
        self.shown = None;
        self.id = None;
    }

    fn remove(&mut self, renderer: &mut SceneRenderer) {
        if let Some(id) = self.id.take() {
            renderer.remove_ground(id);
        }
        self.shown = None;
    }

    /// Shows this ground from now on. Where it is like the one before, only what differs is
    /// uploaded. `file` finds the bytes of a picture by its name, and `material` what a layer wears.
    pub fn set<'a>(
        &mut self,
        terrain: Option<&Terrain>,
        file: impl Fn(&str) -> Option<&'a FileBytes>,
        material: impl Fn(&str) -> Option<LaidMaterial<'a>>,
        renderer: &mut SceneRenderer,
        notes: &mut Vec<String>,
    ) -> Result<(), String> {
        let Some(terrain) = terrain else {
            self.remove(renderer);
            return Ok(());
        };
        if terrain.file.is_some() && terrain.land.is_none() {
            // It is not there yet, or cannot be opened, which others say.
            self.remove(renderer);
            return Ok(());
        }
        let read = |name: &Option<String>| Some(GroundPicture::File(file(name.as_ref()?)?));
        let found = |layer: &GroundLayer| -> Found<'a> {
            match layer.material.as_deref().and_then(&material) {
                Some(LaidMaterial { laying, pictures }) => (Some(laying), pictures),
                None => (None, [read(&layer.texture), read(&layer.normal), None]),
            }
        };
        let found: Vec<Found<'a>> = terrain.layers.iter().map(found).collect();
        let layers: Vec<Seen> = (terrain.layers.iter().zip(&found))
            .map(|(layer, (laid, pictures))| {
                let places = pictures.map(|picture| picture.map(|picture| picture.place()));
                (layer.clone(), places, laid.clone())
            })
            .collect();
        let size = terrain.size;
        let same = (self.shown.as_ref()).is_some_and(|s| s.size == size && s.layers == layers);
        let looks = |notes: &mut Vec<String>| Looks::new(&terrain.layers, found, notes);
        let done = match &terrain.land {
            Some(land) if same && self.follows(land, renderer)? => return Ok(()),
            Some(land) => {
                self.remove(renderer);
                let mut looks = looks(notes);
                let done = self.add_wide(land, size, &looks, renderer);
                if done.is_err() && looks.without_broken(notes) {
                    self.add_wide(land, size, &looks, renderer)
                } else {
                    done
                }
            }
            None => {
                let ground = Ground::new(terrain);
                if same && self.patch(&ground, terrain.mix.as_ref(), renderer)? {
                    return Ok(());
                }
                self.remove(renderer);
                let mix = terrain.mix.clone();
                let mut looks = looks(notes);
                let done = self.add_grid(&ground, mix.as_ref(), &looks, renderer);
                let done = if done.is_err() && looks.without_broken(notes) {
                    self.add_grid(&ground, mix.as_ref(), &looks, renderer)
                } else {
                    done
                };
                done.map(|()| Body::Grid(ground, mix))
            }
        };
        let body = done?;
        self.shown = Some(Shown { size, layers, body });
        Ok(())
    }

    fn add_grid(
        &mut self,
        ground: &Ground,
        mix: Option<&LayerMix>,
        looks: &Looks,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        let id = renderer.add_ground(&Grid {
            center: [0.0; 3],
            size: [ground.size; 2],
            columns: ground.columns as u32,
            rows: ground.rows as u32,
            heights: &ground.heights,
            layers: &looks.layers(),
            mix: mix_of(mix),
        });
        self.id = Some(id.map_err(shown)?);
        Ok(())
    }

    /// Uploads what differs from the grid that is shown, if it has the same number of points.
    fn patch(
        &mut self,
        ground: &Ground,
        mix: Option<&LayerMix>,
        renderer: &mut SceneRenderer,
    ) -> Result<bool, String> {
        let (Some(shown_now), Some(id)) = (&mut self.shown, self.id) else {
            return Ok(false);
        };
        let Body::Grid(old, old_mix) = &mut shown_now.body else {
            return Ok(false);
        };
        let points = |mix: Option<&LayerMix>| mix.map(|mix| (mix.ncols, mix.nrows));
        if (old.columns, old.rows) != (ground.columns, ground.rows)
            || points(old_mix.as_ref()) != points(mix)
        {
            return Ok(false);
        }
        if let Some(region) = change(&old.heights, &ground.heights, ground.columns, 1) {
            let heights = cut(&ground.heights, region, ground.columns, 1);
            renderer.set_heights(id, region, &heights).map_err(shown)?;
        }
        if let (Some(old), Some(mix)) = (old_mix.as_ref(), mix) {
            let each = mix.shares.len() / (mix.ncols * mix.nrows);
            if let Some(region) = change(&old.shares, &mix.shares, mix.ncols, each) {
                let shares = cut(&mix.shares, region, mix.ncols, each);
                let set = renderer.set_ground_mix(id, region, &shares);
                set.map_err(shown)?;
            }
        }
        old.clone_from(ground);
        *old_mix = mix.cloned();
        Ok(true)
    }

    fn add_wide(
        &mut self,
        land: &Land,
        size: f32,
        looks: &Looks,
        renderer: &mut SceneRenderer,
    ) -> Result<Body, String> {
        let tiles = land.tiles();
        let spans: Vec<[f32; 2]> = (0..tiles * tiles)
            .map(|i| {
                land.span(TileId {
                    level: 0,
                    column: i % tiles,
                    row: i / tiles,
                })
            })
            .collect();
        let ground = WideGround {
            center: [0.0; 3],
            size: [size; 2],
            tiles: tiles as u32,
            layers: &looks.layers(),
            spans: &spans,
        };
        let id = renderer.add_wide_ground(&ground).map_err(shown)?;
        self.id = Some(id);
        Ok(Body::Wide(Box::new(Wide {
            land: land.clone(),
            loader: renderer.tile_loader(id).map_err(shown)?,
            coming: BTreeMap::new(),
            landed: Vec::new(),
            broken: BTreeSet::new(),
        })))
    }

    /// Uploads what differs from the land that is shown, if it is one of the same size. All of it
    /// at once: the levels of detail of a place have to fit each other.
    fn follows(&mut self, land: &Land, renderer: &mut SceneRenderer) -> Result<bool, String> {
        let Some(Body::Wide(wide)) = self.shown.as_mut().map(|shown| &mut shown.body) else {
            return Ok(false);
        };
        if (wide.land.tiles(), wide.land.layers()) != (land.tiles(), land.layers()) {
            return Ok(false);
        }
        let mut changed: Vec<WideTile> = (wide.land.differences(land).into_iter())
            .map(|id| WideTile {
                level: id.level as u32,
                column: id.column as u32,
                row: id.row as u32,
            })
            .collect();
        if changed.is_empty() {
            return Ok(true);
        }
        wide.land = land.clone();
        wide.broken.clear();
        let stale: BTreeSet<_> = changed.iter().copied().collect();
        wide.coming.retain(|tile, _| !stale.contains(tile));
        wide.landed.retain(|tile| !stale.contains(&tile.tile()));
        changed.retain(|tile| renderer.has_tile(wide.loader.ground(), *tile));
        // The coarser ones first, as always.
        changed.sort_by(|a, b| b.cmp(a));
        let tasks: Vec<_> = (changed.into_iter())
            .map(|tile| wide.prepare(tile, &self.crew))
            .collect();
        for task in tasks {
            let tile = task.wait().and_then(|done| done)?;
            renderer
                .take_tile(tile, &mut u64::MAX.clone())
                .map_err(shown)?;
        }
        Ok(true)
    }

    /// Brings the ground around `eye` to the graphics card, a little in each frame. Returns whether
    /// the picture is different now, and whether something is still on its way. An error is said
    /// once, and what can be read of the ground is still drawn.
    pub fn follow(
        &mut self,
        eye: Vec3,
        renderer: &mut SceneRenderer,
    ) -> Result<(bool, bool), String> {
        let done = self.go_on(eye, renderer);
        if done.is_err() && (self.id).is_some_and(|id| !renderer.is_ground_ready(id)) {
            // Without its coarsest level there is nothing to draw.
            self.remove(renderer);
        }
        done
    }

    fn go_on(&mut self, eye: Vec3, renderer: &mut SceneRenderer) -> Result<(bool, bool), String> {
        let Some(Body::Wide(wide)) = self.shown.as_mut().map(|shown| &mut shown.body) else {
            return Ok((false, false));
        };
        let id = wide.loader.ground();
        let mut changed = false;
        let begins = !renderer.is_ground_ready(id);
        let wanted = renderer.wanted_tiles(id, [eye.x, eye.z]).map_err(shown)?;
        if begins {
            // Without these there is no ground at all.
            let last = wanted.first().map(|tile| tile.level);
            let first = wanted.iter().take_while(|tile| Some(tile.level) == last);
            wide.coming.clear();
            wide.landed.clear();
            let tasks: Vec<_> = first.map(|tile| wide.prepare(*tile, &self.crew)).collect();
            for task in tasks {
                let tile = task.wait().and_then(|done| done)?;
                renderer
                    .take_tile(tile, &mut u64::MAX.clone())
                    .map_err(shown)?;
            }
            return Ok((true, true));
        }
        // Not wanted any more, or there already.
        let still: BTreeSet<_> = wanted.iter().copied().collect();
        wide.coming.retain(|tile, _| still.contains(tile));
        wide.landed.retain(|tile| still.contains(&tile.tile()));
        let mut problem = None;
        for (tile, task) in std::mem::take(&mut wide.coming) {
            match task.poll() {
                None => {
                    wide.coming.insert(tile, task);
                }
                Some(done) => match done.and_then(|done| done) {
                    Ok(tile) => wide.landed.push(tile),
                    Err(error) => {
                        wide.broken.insert(tile);
                        problem = Some(error);
                    }
                },
            }
        }
        wide.landed
            .sort_by_key(|tile| std::cmp::Reverse(tile.tile()));
        let mut budget = UPLOADS;
        for tile in std::mem::take(&mut wide.landed) {
            if budget == 0 {
                wide.landed.push(tile);
            } else {
                // One that comes before the coarser one that covers it is asked for again.
                changed |= renderer.take_tile(tile, &mut budget).map_err(shown)?;
            }
        }
        // Few at a time, because by the next frame others may be nearer.
        let most = self.crew.size() * 2;
        for tile in &wanted {
            if wide.coming.len() >= most {
                break;
            }
            let landed = wide.landed.iter().any(|landed| landed.tile() == *tile);
            let known = landed || wide.broken.contains(tile);
            if !known && !wide.coming.contains_key(tile) && !renderer.has_tile(id, *tile) {
                let task = wide.prepare(*tile, &self.crew);
                wide.coming.insert(*tile, task);
            }
        }
        match problem {
            Some(error) => Err(error),
            None => Ok((changed, !wide.coming.is_empty() || !wide.landed.is_empty())),
        }
    }
}

impl Wide {
    fn prepare(&self, tile: WideTile, crew: &Crew) -> Task<Result<LoadedTile, String>> {
        let (land, loader) = (self.land.clone(), self.loader.clone());
        crew.run(move || {
            let data = land.tile(TileId {
                level: tile.level as usize,
                column: tile.column as usize,
                row: tile.row as usize,
            })?;
            let data = WideTileData {
                heights: &data.heights,
                shares: &data.shares,
                holes: &data.holes,
            };
            loader.load(tile, &data).map_err(shown)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_as_small_as_what_differs() {
        let old = vec![0; 6 * 5 * 2];
        assert_eq!(change(&old, &old, 6, 2), None);
        let mut new = old.clone();
        new[(6 + 4) * 2 + 1] = 1;
        new[(3 * 6 + 2) * 2] = 2;
        let region = change(&old, &new, 6, 2).unwrap();
        let expected = Region {
            column: 2,
            row: 1,
            columns: 3,
            rows: 3,
        };
        assert_eq!(region, expected);
        let part = cut(&new, region, 6, 2);
        assert_eq!(part.len(), 3 * 3 * 2);
        assert_eq!((part[5], part[12]), (1, 2));
    }
}
