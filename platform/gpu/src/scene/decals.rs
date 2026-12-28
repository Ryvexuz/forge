//! Pictures that lie on whatever is there, and tracks: which of them each part of the view needs.
//!
//! Each cell of the view has a list of them, as in the Forward+ renderers of Godot and Unity. The
//! shader of a surface goes through the list of its cell and changes the material before light falls
//! on it. That needs neither a pass of its own nor buffers of the size of the picture, which is
//! what the deferred decals of Unreal need and what costs most on a graphics card that shares its
//! memory. Where there are none the shaders are built without the code.
use super::decoded::{PictureFile, sum_of};
use super::lamps::{CELL_BYTES, spread};
use super::light::View;
use super::loading::ModelLoader;
use super::renderer::{extent, texture};
use super::texture::{linear_from_srgb, srgb_from_linear};
use super::{Picture, Rows, Vec3, cross, dot, sub, unit};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, cast_slice};
use picture_blocks::{Kind, Store, Sum};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

/// Decals in view beyond this many are left out, those that look smallest first.
pub const MAX_DECALS: usize = 2048;
/// Tracks beyond this many are left out, the last in the list first.
pub const MAX_TRACKS: usize = 1024;
/// So many points of tracks have room between them.
pub const MAX_TRACK_POINTS: usize = PAGES * SEGMENTS;

/// All pictures have this many texels along both sides.
const SIDE: u32 = 512;
/// Down to four texels.
const LEVELS: u32 = 8;
/// Raised whenever the same pictures would become other levels, so that kept ones are made anew.
const MADE: u32 = 1;
/// Points come in pages, so that tracks can grow at one end and go away at the other.
const PAGE: usize = 66;
/// The last point of a page is also the first of the next.
const SEGMENTS: usize = PAGE - 1;
const PAGES: usize = 1024;

/// Rows of a decal in the shader. The first of them belong to tracks, then come the others.
const ROWS: usize = 9;
const POINT_ROWS: usize = 3;
const POINTS_AT: usize = (MAX_TRACKS + MAX_DECALS) * ROWS;
/// How many parts of the view have a list of their own, across, up and into the distance. Decals are
/// often small, so these are finer than those of lamps.
const CELLS: [u32; 3] = [32, 18, 16];
const CELL_COUNT: usize = (CELLS[0] * CELLS[1] * CELLS[2]) as usize;
/// In the buffer with the lamps of each cell: after those where the list of each cell starts, and
/// then the lists.
const STARTS_AT: u64 = CELL_BYTES / 4;
const LIST_AT: u64 = STARTS_AT + CELL_COUNT as u64 + 1;
/// Entries beyond this many are left out, those that lie on top first. Two thousand decals have room
/// for 128 cells each.
const MAX_LISTED: usize = 1 << 18;
pub(super) const CELL_WORDS: u64 = LIST_AT + MAX_LISTED as u64;
pub(super) const DECAL_BYTES: u64 = ((POINTS_AT + PAGES * PAGE * POINT_ROWS) * 16) as u64;
/// Marks an entry of a list that is a piece of a track.
const OF_TRACK: u32 = 1 << 31;

type Row = [f32; 4];

/// Names a picture that [`super::SceneRenderer::add_decal_picture`] has taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DecalPictureId {
    slot: u32,
    turn: u32,
}

/// What a picture of a decal comes from: a [`Picture`], or a [`PictureFile`], which is not even
/// unpacked if what a decal needs of it was kept, see
/// [`SceneRenderer::compress_pictures`](super::SceneRenderer::compress_pictures).
pub trait DecalSource: std::fmt::Debug {
    /// Its pixels, which can take long the first time.
    fn pixels(&self) -> Result<&Picture, String>;

    /// What tells it apart from others. This does not unpack a file.
    fn sum(&self) -> Result<Sum, String>;

    /// Says what is wrong with it for a graphics card with this limit, as far as that shows
    /// without its pixels.
    fn check(&self, limit: u32) -> Result<(), String>;
}

impl DecalSource for Picture {
    fn pixels(&self) -> Result<&Picture, String> {
        Ok(self)
    }

    fn sum(&self) -> Result<Sum, String> {
        Ok(sum_of(self, Kind::Color))
    }

    fn check(&self, limit: u32) -> Result<(), String> {
        Self::check(self, limit)
    }
}

impl DecalSource for PictureFile {
    fn pixels(&self) -> Result<&Picture, String> {
        Self::pixels(self)
    }

    fn sum(&self) -> Result<Sum, String> {
        Self::sum(self, Kind::Color, u32::MAX)
    }

    fn check(&self, limit: u32) -> Result<(), String> {
        Self::check(self, limit)
    }
}

/// What a decal shows. The renderer keeps every picture at 512 by 512 texels, whatever its shape.
#[derive(Clone, Copy, Debug, Default)]
pub struct DecalPicture<'a> {
    /// sRGB, and in alpha how much of the surface it covers. Without it the colour below stays.
    pub color: Option<&'a dyn DecalSource>,
    /// As in glTF, with green pointing up in the picture. It takes the place of the relief below.
    pub normal: Option<&'a dyn DecalSource>,
    /// As in glTF: roughness in green and metalness in blue.
    pub metal_rough: Option<&'a dyn DecalSource>,
    /// sRGB light.
    pub glow: Option<&'a dyn DecalSource>,
}

/// A box that lays a picture onto the surfaces in it, before light falls on them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decal {
    pub picture: DecalPictureId,
    /// From a cube with sides of one around the origin to the world. The picture comes from +Y and
    /// goes on along -Y. X is to the right in it and Z down.
    pub transform: Rows,
    /// Left, top, width and height of the part of the picture to show, each from 0 to 1.
    pub part: [f32; 4],
    /// Linear. Multiplies the colour of the picture.
    pub tint: [f32; 3],
    pub opacity: f32,
    /// This and `roughness` multiply those of the picture, or apply where it has none.
    pub metallic: f32,
    pub roughness: f32,
    /// How strong its normal map is.
    pub relief: f32,
    /// Linear light. Multiplies that of the picture, or shines where it has none.
    pub glow: [f32; 3],
    /// Angles in radians between the surface and +Y: up to the first one all of it shows, from the
    /// second one on nothing. Neither goes beyond a right angle.
    pub angle_fade: [f32; 2],
    /// Share of the height of the box over which it fades at both ends, up to a half.
    pub end_fade: f32,
    /// What has more lies on top. With the same it goes by the order in the list.
    pub order: i32,
    /// A bit for each layer. It lies on what takes one of them, as [`super::Placed::takes`] says.
    pub on: u8,
}

impl Decal {
    #[must_use]
    pub const fn new(picture: DecalPictureId, transform: Rows) -> Self {
        Self {
            picture,
            transform,
            part: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 3],
            opacity: 1.0,
            metallic: 0.0,
            roughness: 0.8,
            relief: 1.0,
            glow: [0.0; 3],
            angle_fade: [1.05, 1.4],
            end_fade: 0.1,
            order: 0,
            on: u8::MAX,
        }
    }
}

/// One place that a track goes through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackPoint {
    pub position: [f32; 3],
    /// Away from the surface.
    pub normal: [f32; 3],
    /// Metres.
    pub width: f32,
    pub opacity: f32,
}

/// A picture drawn out along a line, such as the marks of a tyre. Its top points to where the track
/// goes. The points stay on the graphics card, and only new ones go there.
#[derive(Clone, Copy, Debug)]
pub struct Track<'a> {
    /// Names it from frame to frame. It is forgotten after the first frame without it.
    pub key: u64,
    /// How many points it has lost at its start since it began.
    pub dropped: u64,
    /// None but the last may change while it has this key.
    pub points: &'a [TrackPoint],
    pub picture: DecalPictureId,
    /// Metres until the picture repeats.
    pub length: f32,
    /// Metres from the lowest to the highest place that it lies on, half of them above the points.
    pub depth: f32,
    /// These are as in [`Decal`].
    pub tint: [f32; 3],
    pub opacity: f32,
    pub metallic: f32,
    pub roughness: f32,
    pub relief: f32,
    pub glow: [f32; 3],
    pub angle_fade: [f32; 2],
    pub end_fade: f32,
    pub order: i32,
    pub on: u8,
}

impl<'a> Track<'a> {
    #[must_use]
    pub const fn new(key: u64, picture: DecalPictureId, points: &'a [TrackPoint]) -> Self {
        Self {
            key,
            dropped: 0,
            points,
            picture,
            length: 1.0,
            depth: 0.4,
            tint: [1.0; 3],
            opacity: 1.0,
            metallic: 0.0,
            roughness: 0.8,
            relief: 1.0,
            glow: [0.0; 3],
            angle_fade: [1.05, 1.4],
            end_fade: 0.1,
            order: 0,
            on: u8::MAX,
        }
    }
}

/// Layers of the two textures that a picture has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Layers {
    color: Option<u32>,
    detail: Option<u32>,
    glow: Option<u32>,
    normal: bool,
    /// It says how rough and metallic it is.
    surface: bool,
    /// The roughness of the smoothest parts of its picture, before that of the decal, from 0 to 255.
    smoothest: u8,
}

impl Layers {
    /// Whether a decal with this picture mirrors things, see [`super::loading::SMOOTH`].
    fn is_smooth(self, roughness: f32) -> bool {
        self.surface && roughness * f32::from(self.smoothest) / 255.0 < super::loading::SMOOTH
    }
}

struct Slot {
    turn: u32,
    layers: Option<Layers>,
}

/// Layers of a texture, of which some are free.
struct Pile {
    label: &'static str,
    format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    free: Vec<u32>,
    used: u32,
}

impl Pile {
    fn new(device: &wgpu::Device, label: &'static str, format: wgpu::TextureFormat) -> Self {
        Self {
            label,
            format,
            // As small as a compressed one can be.
            texture: Self::make(device, label, format, 4, 1),
            free: Vec::new(),
            used: 0,
        }
    }

    fn make(
        device: &wgpu::Device,
        label: &'static str,
        format: wgpu::TextureFormat,
        side: u32,
        layers: u32,
    ) -> wgpu::Texture {
        use wgpu::TextureUsages as Usage;
        let levels = if side == SIDE { LEVELS } else { 1 };
        device.create_texture(&wgpu::TextureDescriptor {
            usage: Usage::TEXTURE_BINDING | Usage::COPY_DST | Usage::COPY_SRC,
            ..texture(label, extent(side, side, layers), format, levels)
        })
    }

    fn view(&self) -> wgpu::TextureView {
        self.texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        })
    }

    /// Whether it can hold so many more.
    fn has_room(&self, ctx: &GpuContext, more: u32) -> bool {
        self.used + more <= ctx.limits.max_texture_array_layers + self.free.len() as u32
    }

    /// Decides anew whether pictures are compressed, if there are none yet.
    fn compress(&mut self, ctx: &GpuContext, wanted: bool) -> bool {
        use wgpu::TextureFormat::{Bc7RgbaUnormSrgb, Rgba8UnormSrgb};
        if self.used == self.free.len() as u32 {
            let format = if wanted {
                Bc7RgbaUnormSrgb
            } else {
                Rgba8UnormSrgb
            };
            if self.format != format {
                *self = Self::new(&ctx.device, self.label, format);
            }
        }
        self.format == Bc7RgbaUnormSrgb
    }

    /// Finds a layer for a picture, in a larger texture if this one is full.
    fn put(&mut self, ctx: &GpuContext, levels: &[Vec<u8>]) -> u32 {
        let layer = self.free.pop().unwrap_or_else(|| {
            let room = if self.texture.width() == SIDE {
                self.texture.depth_or_array_layers()
            } else {
                0
            };
            if self.used == room {
                let more = (room * 2).clamp(4, ctx.limits.max_texture_array_layers);
                let larger = Self::make(&ctx.device, self.label, self.format, SIDE, more);
                if room > 0 {
                    let mut encoder = ctx.device.create_command_encoder(&Default::default());
                    for level in 0..LEVELS {
                        let side = SIDE >> level;
                        encoder.copy_texture_to_texture(
                            at(&self.texture, level, 0),
                            at(&larger, level, 0),
                            extent(side, side, room),
                        );
                    }
                    crate::submit(&ctx.queue, [encoder.finish()]);
                }
                self.texture = larger;
            }
            self.used += 1;
            self.used - 1
        });
        for (level, bytes) in (0..).zip(levels) {
            let side = SIDE >> level;
            ctx.queue.write_texture(
                at(&self.texture, level, layer),
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(if self.format.is_compressed() {
                        side.div_ceil(4) * 16
                    } else {
                        side * 4
                    }),
                    rows_per_image: None,
                },
                extent(side, side, 1),
            );
        }
        layer
    }
}

fn at(texture: &wgpu::Texture, level: u32, layer: u32) -> wgpu::TexelCopyTextureInfo<'_> {
    wgpu::TexelCopyTextureInfo {
        texture,
        mip_level: level,
        origin: wgpu::Origin3d {
            x: 0,
            y: 0,
            z: layer,
        },
        aspect: wgpu::TextureAspect::All,
    }
}

/// What the card has of a track.
struct Kept {
    /// Its place among the rows of all tracks.
    slot: u32,
    /// Counts from its first point ever. The first page starts at a multiple of [`SEGMENTS`].
    start: u64,
    end: u64,
    pages: VecDeque<Page>,
    /// Metres from its first point ever to the last two that are there.
    way: [f32; 2],
    fresh: bool,
}

struct Page {
    index: u32,
    /// Around its points.
    ball: (Vec3, f32),
}

/// As in decals.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct PackedPoint([Row; POINT_ROWS]);

pub(super) struct Decals {
    slots: Vec<Slot>,
    colors: Pile,
    details: Pile,
    tracks: BTreeMap<u64, Kept>,
    free_pages: Vec<u32>,
    free_slots: Vec<u32>,
    /// Points of tracks that went to the graphics card for the last frame.
    pub(super) sent: u32,
}

/// One entry of the lists before it is in them.
struct Seen {
    order: (i32, usize),
    entry: Entry,
    ball: (Vec3, f32),
}

#[derive(Clone, Copy)]
enum Entry {
    Decal(usize),
    Piece(u32),
}

impl Decals {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        use wgpu::TextureFormat as Format;
        Self {
            slots: Vec::new(),
            colors: Pile::new(device, "decal colours", Format::Rgba8UnormSrgb),
            details: Pile::new(device, "decal details", Format::Rgba8Unorm),
            tracks: BTreeMap::new(),
            free_pages: (0..PAGES as u32).rev().collect(),
            free_slots: (0..MAX_TRACKS as u32).rev().collect(),
            sent: 0,
        }
    }

    pub(super) fn views(&self) -> [wgpu::TextureView; 2] {
        [self.colors.view(), self.details.view()]
    }

    /// Uploads a picture. The views may be others after that.
    pub(super) fn add(
        &mut self,
        loader: &ModelLoader,
        picture: &DecalPicture,
    ) -> Result<DecalPictureId, String> {
        let ctx = loader.context();
        let limit = ctx.limits.max_texture_dimension_2d;
        let parts = [
            picture.color,
            picture.normal,
            picture.metal_rough,
            picture.glow,
        ];
        for part in parts.into_iter().flatten() {
            part.check(limit)?;
        }
        let colors = u32::from(picture.color.is_some()) + u32::from(picture.glow.is_some());
        let detailed = picture.normal.is_some() || picture.metal_rough.is_some();
        if colors == 0 && !detailed {
            return Err("a decal without any picture".into());
        }
        if !self.colors.has_room(ctx, colors) || !self.details.has_room(ctx, u32::from(detailed)) {
            return Err("too many pictures for decals".into());
        }
        let compressed = colors > 0 && self.colors.compress(ctx, loader.compresses());
        let color = |part: &dyn DecalSource| match compressed {
            true => packed_colors(loader, part),
            false => {
                let name = name_of(b"decal colours", &[Some(part.sum()?)]);
                let make = || Ok(color_levels(part.pixels()?));
                kept_levels(loader.kept_store(), name, make)
            }
        };
        // All levels first, for a picture that cannot be unpacked must not leave a layer behind.
        let color_levels = picture.color.map(color).transpose()?;
        let glow_levels = picture.glow.map(color).transpose()?;
        let detail_levels = if detailed {
            let parts = [picture.normal, picture.metal_rough];
            let [normal, surface] = parts.map(|part| part.map(DecalSource::sum).transpose());
            let name = name_of(b"decal details", &[normal?, surface?]);
            let make = || {
                let [normal, surface] = parts.map(|part| part.map(DecalSource::pixels).transpose());
                Ok(detail_levels(normal?, surface?))
            };
            Some(kept_levels(loader.kept_store(), name, make)?)
        } else {
            None
        };
        let smoothest = (detail_levels.as_ref()).map_or(u8::MAX, |levels| smoothest(&levels[0]));
        let mut put = |levels: Vec<Vec<u8>>| self.colors.put(ctx, &levels[..LEVELS as usize]);
        let layers = Layers {
            color: color_levels.map(&mut put),
            glow: glow_levels.map(&mut put),
            detail: detail_levels.map(|levels| self.details.put(ctx, &levels)),
            normal: picture.normal.is_some(),
            surface: picture.metal_rough.is_some() || picture.color.is_some(),
            smoothest,
        };
        let free = self.slots.iter().position(|slot| slot.layers.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                layers: None,
            });
            self.slots.len() - 1
        });
        self.slots[slot].layers = Some(layers);
        Ok(DecalPictureId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        })
    }

    pub(super) fn remove(&mut self, id: DecalPictureId) {
        let slot = self.slots.get_mut(id.slot as usize);
        let Some(slot) = slot.filter(|slot| slot.turn == id.turn) else {
            return;
        };
        if let Some(layers) = slot.layers.take() {
            slot.turn += 1;
            self.colors.free.extend(layers.color);
            self.colors.free.extend(layers.glow);
            self.details.free.extend(layers.detail);
        }
    }

    fn layers(&self, id: DecalPictureId) -> Option<Layers> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.layers.filter(|_| slot.turn == id.turn)
    }

    /// Finds what is in view and hands it to the graphics card. Returns the factor and offset for
    /// the cells, then how many entries there are, and whether any of them is smooth enough to mirror things.
    pub(super) fn list(
        &mut self,
        queue: &wgpu::Queue,
        [cells, rows]: [&wgpu::Buffer; 2],
        view: &View,
        (all, tracks): (&[Decal], &[Track]),
    ) -> (Row, bool) {
        let mut seen: Vec<Seen> = Vec::new();
        self.follow(queue, rows, view, tracks, &mut seen);
        let pieces = seen.len();
        let mut smooth = tracks.iter().any(|track| {
            let layers = self.layers(track.picture);
            pieces > 0 && layers.is_some_and(|layers| layers.is_smooth(track.roughness))
        });
        for (i, decal) in all.iter().enumerate() {
            let ball = ball(&decal.transform);
            if decal.opacity > 0.0
                && decal.on != 0
                && decal.transform.iter().flatten().all(|v| v.is_finite())
                && view.sees(ball.0, ball.1)
                && self.layers(decal.picture).is_some()
            {
                seen.push(Seen {
                    // Tracks come first when nothing says otherwise.
                    order: (decal.order, MAX_TRACK_POINTS + i),
                    entry: Entry::Decal(i),
                    ball,
                });
            }
        }
        if seen.len() - pieces > MAX_DECALS {
            let size = |s: &Seen| {
                let gap = sub(s.ball.0, view.eye);
                s.ball.1 / dot(gap, gap).sqrt().max(1e-3)
            };
            seen[pieces..].sort_by(|a, b| size(b).total_cmp(&size(a)));
            seen.truncate(pieces + MAX_DECALS);
        }
        if seen.is_empty() {
            return ([0.0; 4], false);
        }
        seen.sort_by_key(|s| s.order);

        let mut packed: Vec<[Row; ROWS]> = Vec::new();
        let mut entries = Vec::with_capacity(seen.len());
        for one in &seen {
            entries.push(match one.entry {
                Entry::Piece(at) => at | OF_TRACK,
                Entry::Decal(i) => {
                    let layers = self.layers(all[i].picture).unwrap_or_default();
                    smooth |= layers.is_smooth(all[i].roughness);
                    packed.push(pack(&all[i], layers));
                    (MAX_TRACKS + packed.len() - 1) as u32
                }
            });
        }
        let balls: Vec<(Vec3, f32)> = seen.iter().map(|s| s.ball).collect();
        // Each cell keeps the order, because entries come one after the other.
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        let [steep, offset] = spread(view, CELLS, &balls, |cell, i| {
            if pairs.len() < MAX_LISTED {
                pairs.push((cell as u32, entries[i]));
            }
        });
        let mut starts = vec![0_u32; CELL_COUNT + 1];
        for (cell, _) in &pairs {
            starts[*cell as usize + 1] += 1;
        }
        for cell in 0..CELL_COUNT {
            starts[cell + 1] += starts[cell];
        }
        let mut next = starts.clone();
        let mut list = vec![0_u32; pairs.len()];
        for (cell, entry) in pairs {
            let place = &mut next[cell as usize];
            list[*place as usize] = entry;
            *place += 1;
        }
        queue.write_buffer(rows, (MAX_TRACKS * ROWS * 16) as u64, cast_slice(&packed));
        queue.write_buffer(cells, STARTS_AT * 4, cast_slice(&starts));
        queue.write_buffer(cells, LIST_AT * 4, cast_slice(&list));
        ([steep, offset, seen.len() as f32, 0.0], smooth)
    }

    /// Brings the points of tracks up to date and finds the pieces in view.
    fn follow(
        &mut self,
        queue: &wgpu::Queue,
        rows: &wgpu::Buffer,
        view: &View,
        tracks: &[Track],
        seen: &mut Vec<Seen>,
    ) {
        self.sent = 0;
        for kept in self.tracks.values_mut() {
            kept.fresh = false;
        }
        for track in tracks {
            let end = track.dropped + track.points.len() as u64;
            let started = self.tracks.get(&track.key).map(|k| (k.start, k.end));
            // Points that came back are other points.
            if started.is_some_and(|(start, had)| track.dropped < start || end < had) {
                self.forget(track.key);
            }
            if !self.tracks.contains_key(&track.key) {
                let Some(slot) = self.free_slots.pop() else {
                    continue;
                };
                let kept = Kept {
                    slot,
                    start: track.dropped,
                    end: track.dropped,
                    pages: VecDeque::new(),
                    way: [0.0; 2],
                    fresh: true,
                };
                self.tracks.insert(track.key, kept);
            }
            self.grow(queue, rows, track);
        }
        let gone = self.tracks.iter().filter(|(_, kept)| !kept.fresh);
        for key in gone.map(|(key, _)| *key).collect::<Vec<_>>() {
            self.forget(key);
        }
        for (i, track) in tracks.iter().enumerate() {
            let layers = self.layers(track.picture);
            let (Some(kept), Some(layers)) = (self.tracks.get(&track.key), layers) else {
                continue;
            };
            if track.opacity <= 0.0 || track.on == 0 {
                continue;
            }
            let packed = pack_track(track, layers);
            let place = kept.slot as usize * ROWS * 16;
            queue.write_buffer(rows, place as u64, cast_slice(&packed));
            let first = kept.start / SEGMENTS as u64;
            for (page, number) in kept.pages.iter().zip(first..) {
                if !view.sees(page.ball.0, page.ball.1) {
                    continue;
                }
                let base = number * SEGMENTS as u64;
                for k in 0..SEGMENTS as u64 {
                    let from = base + k;
                    if from < track.dropped || from + 1 >= kept.end {
                        continue;
                    }
                    let from = (from - track.dropped) as usize;
                    let ball = around(&track.points[from..from + 2], track.depth);
                    if view.sees(ball.0, ball.1) {
                        seen.push(Seen {
                            order: (track.order, i),
                            entry: Entry::Piece(page.index * PAGE as u32 + k as u32),
                            ball,
                        });
                    }
                }
            }
        }
    }

    fn forget(&mut self, key: u64) {
        if let Some(kept) = self.tracks.remove(&key) {
            self.free_slots.push(kept.slot);
            self.free_pages.extend(kept.pages.iter().map(|p| p.index));
        }
    }

    /// Uploads what is new of a track.
    fn grow(&mut self, queue: &wgpu::Queue, rows: &wgpu::Buffer, track: &Track) {
        let Some(kept) = self.tracks.get_mut(&track.key) else {
            return;
        };
        kept.fresh = true;
        let segments = SEGMENTS as u64;
        // Pages of points that are gone.
        let first = kept.start / segments;
        for _ in first..(track.dropped / segments).max(first) {
            self.free_pages
                .extend(kept.pages.pop_front().map(|p| p.index));
        }
        kept.start = track.dropped;
        let end = track.dropped + track.points.len() as u64;
        // The last point may have moved, and that turns the one before it.
        let known = kept.end.saturating_sub(2).max(track.dropped);
        let (from, mut way) = if kept.end >= known + 2 {
            (known, kept.way[0])
        } else if kept.end > known {
            (known, kept.way[1])
        } else {
            (known, 0.0)
        };
        let points: Vec<PackedPoint> = (from..end)
            .map(|at| {
                let i = (at - track.dropped) as usize;
                if at > from {
                    way += length(sub(track.points[i].position, track.points[i - 1].position));
                }
                pack_point(track.points, i, way, kept.slot)
            })
            .collect();
        kept.end = end;
        let first = track.dropped / segments;
        // The first point of a page is also in the page before.
        let page = (from.saturating_sub(1) / segments).max(first);
        for number in page..end.div_ceil(segments) {
            let base = number * segments;
            let at = (number - first) as usize;
            if at >= kept.pages.len() {
                let Some(index) = self.free_pages.pop() else {
                    // It ends where there was still room.
                    kept.end = base + 1;
                    break;
                };
                kept.pages.push_back(Page {
                    index,
                    ball: ([0.0; 3], 0.0),
                });
            }
            let page = &mut kept.pages[at];
            let (low, high) = (base.max(track.dropped), (base + PAGE as u64).min(end));
            if low >= high {
                continue;
            }
            let own = (low - track.dropped) as usize..(high - track.dropped) as usize;
            page.ball = around(&track.points[own], track.depth);
            let low = low.max(from);
            if low < high {
                let place = page.index as u64 * PAGE as u64 + (low - base);
                let bytes = (POINTS_AT as u64 + place * POINT_ROWS as u64) * 16;
                let new = &points[(low - from) as usize..(high - from) as usize];
                queue.write_buffer(rows, bytes, cast_slice(new));
                self.sent += new.len() as u32;
            }
        }
        let way = |at: u64| {
            let point = at.checked_sub(from).and_then(|i| points.get(i as usize));
            point.map_or(0.0, |p| p.0[2][3])
        };
        let last = kept.end.saturating_sub(1);
        kept.way = [last.checked_sub(1).map_or(0.0, way), way(last)];
    }
}

fn length(v: Vec3) -> f32 {
    dot(v, v).sqrt()
}

/// A sphere around the box of a decal.
fn ball(t: &Rows) -> (Vec3, f32) {
    let center = [t[0][3], t[1][3], t[2][3]];
    let axis = |k: usize| [t[0][k], t[1][k], t[2][k]];
    let [x, y, z] = [axis(0), axis(1), axis(2)];
    let corner =
        |sy: f32, sz: f32| length(std::array::from_fn(|k| x[k] + y[k] * sy + z[k] * sz)) * 0.5;
    let corners = [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)];
    let radius = corners.map(|(y, z)| corner(y, z));
    (center, radius.into_iter().fold(0.0, f32::max))
}

/// A sphere around all that is within reach of these points.
fn around(points: &[TrackPoint], depth: f32) -> (Vec3, f32) {
    let mut low = [f32::INFINITY; 3];
    let mut high = [f32::NEG_INFINITY; 3];
    let mut wide = 0.0_f32;
    for point in points {
        for k in 0..3 {
            low[k] = low[k].min(point.position[k]);
            high[k] = high[k].max(point.position[k]);
        }
        wide = wide.max(point.width);
    }
    let center = std::array::from_fn(|k| 0.5 * (low[k] + high[k]));
    let reach = 0.5 * length(sub(high, low)) + 0.5 * wide.hypot(depth);
    (center, reach)
}

/// The cosine from which on it shows, and one over the way from there to all of it.
fn angles([full, none]: [f32; 2]) -> [f32; 2] {
    let half = std::f32::consts::FRAC_PI_2;
    let none = none.clamp(0.0, half);
    let full = full.clamp(0.0, none);
    let (low, high) = (none.cos(), full.cos());
    [low, 1.0 / (high - low).max(1e-3)]
}

fn layer(layer: Option<u32>) -> f32 {
    layer.map_or(-1.0, |l| l as f32)
}

fn pack(d: &Decal, layers: Layers) -> [Row; ROWS] {
    let t = &d.transform;
    let axis = |k: usize| [t[0][k], t[1][k], t[2][k]];
    let [x, y, z] = [axis(0), axis(1), axis(2)];
    let volume = dot(x, cross(y, z));
    let center = [t[0][3], t[1][3], t[2][3]];
    // Rows of the inverse. A box without volume holds nothing.
    let row = |a: Vec3, b: Vec3| {
        let n = cross(a, b);
        if volume.abs() < 1e-12 {
            return [0.0, 0.0, 0.0, 9.0];
        }
        let n = n.map(|v| v / volume);
        [n[0], n[1], n[2], -dot(n, center)]
    };
    let up = unit(cross(z, x), [0.0, 1.0, 0.0]);
    let up = if dot(up, y) < 0.0 { up.map(|v| -v) } else { up };
    let fade = 1.0 / d.end_fade.clamp(1e-3, 0.5);
    let [low, steep] = angles(d.angle_fade);
    [
        row(y, z),
        row(z, x),
        row(x, y),
        [up[0], up[1], up[2], d.opacity],
        d.part,
        [d.tint[0], d.tint[1], d.tint[2], d.relief],
        [d.glow[0], d.glow[1], d.glow[2], fade],
        [d.metallic, d.roughness, low, steep],
        [
            layer(layers.color),
            layer(layers.detail),
            layer(layers.glow),
            // Eight bits for the layers, one for relief and one for roughness and metalness.
            (u32::from(d.on) | u32::from(layers.normal) << 8 | u32::from(layers.surface) << 9)
                as f32,
        ],
    ]
}

fn pack_track(t: &Track, layers: Layers) -> [Row; ROWS] {
    let like = Decal {
        tint: t.tint,
        opacity: t.opacity,
        metallic: t.metallic,
        roughness: t.roughness,
        relief: t.relief,
        glow: t.glow,
        angle_fade: t.angle_fade,
        end_fade: t.end_fade,
        order: t.order,
        on: t.on,
        ..Decal::new(t.picture, [[0.0; 4]; 3])
    };
    let mut out = pack(&like, layers);
    out[0] = [t.depth.max(1e-3), t.length.max(1e-3), 0.0, 0.0];
    out
}

/// `way` is how far along the track it is.
fn pack_point(points: &[TrackPoint], i: usize, way: f32, track: u32) -> PackedPoint {
    let point = &points[i];
    let step = |from: usize, to: usize| {
        let way = sub(points[to].position, points[from].position);
        let long = length(way);
        (long > 1e-6).then(|| way.map(|v| v / long))
    };
    let before = i.checked_sub(1).and_then(|b| step(b, i));
    let after = (i + 1 < points.len()).then(|| step(i, i + 1)).flatten();
    let along = match (before, after) {
        (Some(a), Some(b)) => unit(std::array::from_fn(|k| a[k] + b[k]), b),
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => [0.0, 0.0, -1.0],
    };
    let up = unit(point.normal, [0.0, 1.0, 0.0]);
    let [x, y, z] = point.position;
    // Less than one, so that the number of the track can go before it.
    let opacity = 0.5 * point.opacity.clamp(0.0, 1.0);
    PackedPoint([
        [x, y, z, point.width],
        [up[0], up[1], up[2], track as f32 + opacity],
        [along[0], along[1], along[2], way],
    ])
}

/// Shares of the source texels in each of [`SIDE`] texels. Larger pictures are averaged, and between
/// the texels of smaller ones it goes on evenly.
fn shares(size: u32) -> Vec<Vec<(usize, f32)>> {
    let scale = size as f32 / SIDE as f32;
    let reach = scale.max(1.0);
    let share = |i: u32| {
        let middle = (i as f32 + 0.5) * scale - 0.5;
        let (low, high) = ((middle - reach).ceil(), (middle + reach).floor());
        let near = |k: i32| {
            let share = 1.0 - (k as f32 - middle).abs() / reach;
            (k.clamp(0, size as i32 - 1) as usize, share.max(0.0))
        };
        let mut out: Vec<_> = (low as i32..=high as i32).map(near).collect();
        let total: f32 = out.iter().map(|(_, w)| w).sum();
        out.iter_mut().for_each(|(_, w)| *w /= total);
        out
    };
    (0..SIDE).map(share).collect()
}

/// A picture at the size that all have, with what `read` makes of each pixel.
fn sized(picture: &Picture, read: impl Fn([u8; 4]) -> Row) -> Vec<Row> {
    let (width, height) = (picture.width as usize, picture.height);
    let (across, down) = (shares(picture.width), shares(height));
    let texels: Vec<Row> = picture
        .rgba
        .as_chunks()
        .0
        .iter()
        .map(|p| read(*p))
        .collect();
    let mix = |parts: &[(usize, f32)], texel: &dyn Fn(usize) -> Row| {
        let mut sum = [0.0; 4];
        for (i, w) in parts {
            let texel = texel(*i);
            (0..4).for_each(|k| sum[k] += texel[k] * w);
        }
        sum
    };
    let wide: Vec<Row> = (0..height as usize)
        .flat_map(|y| {
            let row = &texels[y * width..][..width];
            across.iter().map(move |parts| (row, parts))
        })
        .map(|(row, parts)| mix(parts, &|i| row[i]))
        .collect();
    let side = SIDE as usize;
    (0..side * side)
        .map(|i| mix(&down[i / side], &|y| wide[y * side + i % side]))
        .collect()
}

/// All levels of a picture, each half of the one before, as bytes that `write` makes.
fn levels(mut texels: Vec<Row>, write: impl Fn(Row) -> [u8; 4]) -> Vec<Vec<u8>> {
    let mut side = SIDE as usize;
    let mut out = Vec::new();
    for level in 0..LEVELS {
        if level > 0 {
            let half = side / 2;
            texels = (0..half * half)
                .map(|i| {
                    let (x, y) = (i % half * 2, i / half * 2);
                    let four = [(0, 0), (1, 0), (0, 1), (1, 1)];
                    let four = four.map(|(dx, dy)| texels[(y + dy) * side + x + dx]);
                    std::array::from_fn(|k| four.iter().map(|t| t[k]).sum::<f32>() * 0.25)
                })
                .collect();
            side = half;
        }
        out.push(texels.iter().flat_map(|t| write(*t)).collect());
    }
    out
}

/// The name of a layer that is made of these pictures.
fn name_of(what: &[u8], parts: &[Option<Sum>]) -> Sum {
    let mut from = MADE.to_le_bytes().to_vec();
    for part in parts {
        from.push(u8::from(part.is_some()));
        from.extend(part.iter().flat_map(|sum| sum.bytes()));
    }
    Sum::of_all(&[what, &from])
}

/// The levels of a layer as they are, from the disk if an earlier start has made them.
fn kept_levels(
    store: Option<&Arc<Store>>,
    name: Sum,
    make: impl FnOnce() -> Result<Vec<Vec<u8>>, String>,
) -> Result<Vec<Vec<u8>>, String> {
    let sizes = || (0..LEVELS).map(|level| 4 * ((SIDE >> level) * (SIDE >> level)) as usize);
    let kept = store.and_then(|store| store.find(name));
    if let Some(kept) = kept.filter(|kept| kept.len() == sizes().sum()) {
        let mut rest = kept.as_slice();
        let level = |size| {
            let (level, after) = rest.split_at(size);
            rest = after;
            level.to_vec()
        };
        return Ok(sizes().map(level).collect());
    }
    let levels = make()?;
    if let Some(store) = store {
        store.write_down(name, levels.concat());
    }
    Ok(levels)
}

/// The compressed colours of a picture. What an earlier start has compressed with care is taken as
/// it is, without unpacking the picture.
fn packed_colors(loader: &ModelLoader, part: &dyn DecalSource) -> Result<Vec<Vec<u8>>, String> {
    let largest = || -> Result<Picture, String> {
        Ok(Picture {
            width: SIDE,
            height: SIDE,
            rgba: color_levels(part.pixels()?).swap_remove(0),
        })
    };
    let Some(store) = loader.block_store() else {
        return Ok(loader.packed(&largest()?, Kind::Color).levels);
    };
    let name = name_of(b"decal blocks", &[Some(part.sum()?)]);
    let whole = |packed: &picture_blocks::Packed| {
        let size = (packed.width, packed.height);
        packed.kind == Kind::Color && size == (SIDE, SIDE) && packed.levels.len() >= LEVELS as usize
    };
    if let Some(packed) = store.get(name).filter(|it| it.good && whole(it)) {
        return Ok(packed.levels);
    }
    let largest = largest()?;
    Ok((store.picture(name, (SIDE, SIDE), &largest.rgba, Kind::Color)).levels)
}

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Colours go in times their alpha, so what is under the see-through parts never shows.
fn color_levels(picture: &Picture) -> Vec<Vec<u8>> {
    let linear: Vec<f32> = (0..=255_u8)
        .map(|v| linear_from_srgb(f32::from(v) / 255.0))
        .collect();
    let texels = sized(picture, |[r, g, b, a]| {
        let alpha = f32::from(a) / 255.0;
        let [r, g, b] = [r, g, b].map(|v| linear[v as usize] * alpha);
        [r, g, b, alpha]
    });
    levels(texels, |[r, g, b, a]| {
        let [r, g, b] = [r, g, b].map(|v| byte(srgb_from_linear(v)));
        [r, g, b, byte(a)]
    })
}

/// The roughness that one texel in two hundred is below.
fn smoothest(details: &[u8]) -> u8 {
    let mut counts = [0_usize; 256];
    for texel in details.as_chunks::<4>().0 {
        counts[usize::from(texel[2])] += 1;
    }
    let mut left = details.len() / 4 / 200;
    let found = counts.iter().position(|count| {
        let over = *count > left;
        left = left.saturating_sub(*count);
        over
    });
    found.map_or(u8::MAX, |rough| rough as u8)
}

fn detail_levels(normal: Option<&Picture>, metal_rough: Option<&Picture>) -> Vec<Vec<u8>> {
    let level = vec![[128.0 / 255.0; 4]; (SIDE * SIDE) as usize];
    let share = |v: u8| f32::from(v) / 255.0;
    let normal = normal.map_or(level, |p| sized(p, |p| p.map(share)));
    let whole = vec![[1.0; 4]; (SIDE * SIDE) as usize];
    let surface = metal_rough.map_or(whole, |p| sized(p, |p| p.map(share)));
    let texels = normal
        .iter()
        .zip(&surface)
        .map(|([x, y, ..], [_, rough, metal, _])| [*x, *y, *rough, *metal]);
    levels(texels.collect(), |t| t.map(byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn even(width: u32, height: u32, texel: [u8; 4]) -> Picture {
        Picture {
            width,
            height,
            rgba: texel.repeat((width * height) as usize),
        }
    }

    #[test]
    fn pictures_of_any_size_keep_their_colour_and_stay_clear_of_what_is_under_them() {
        for (width, height) in [(1, 1), (7, 300), (512, 512), (1500, 64)] {
            for level in color_levels(&even(width, height, [200, 40, 90, 255])) {
                let off = level.as_chunks().0.iter().map(|[r, g, b, a]: &[u8; 4]| {
                    let pairs = [(r, 200), (g, 40), (b, 90), (a, 255_u8)];
                    pairs.map(|(a, b)| a.abs_diff(b)).into_iter().max().unwrap()
                });
                assert!(off.max().unwrap() <= 1, "{width} by {height}");
            }
        }
        // White on the left, and on the right a green that nobody should see.
        let mut half = even(2, 1, [255; 4]);
        half.rgba[4..].copy_from_slice(&[0, 255, 0, 0]);
        for level in color_levels(&half) {
            let texels = level.as_chunks().0.iter();
            let green = texels.map(|[r, g, _, _]: &[u8; 4]| g.abs_diff(*r));
            assert_eq!(green.max(), Some(0));
        }
    }

    #[test]
    fn a_ball_holds_all_corners_of_its_box() {
        let t: Rows = [
            [2.0, 0.3, 0.0, 5.0],
            [0.1, 0.5, 0.7, -1.0],
            [0.0, 0.2, 3.0, 2.0],
        ];
        let (center, radius) = ball(&t);
        for i in 0..8 {
            let [x, y, z] = [i & 1, i >> 1 & 1, i >> 2].map(|v| v as f32 - 0.5);
            let corner = t.map(|r| r[0] * x + r[1] * y + r[2] * z + r[3]);
            assert!(length(sub(corner, center)) <= radius * 1.0001);
        }
        // Rows that lead back find each corner where it was.
        let rows = pack(
            &Decal::new(DecalPictureId { slot: 0, turn: 0 }, t),
            Layers::default(),
        );
        let place = t.map(|r| r[0] * 0.5 - r[1] * 0.25 + r[2] * 0.125 + r[3]);
        let back = [rows[0], rows[1], rows[2]].map(|r| dot([r[0], r[1], r[2]], place) + r[3]);
        for (got, want) in back.into_iter().zip([0.5, -0.25, 0.125]) {
            assert!((got - want).abs() < 1e-4, "{got} {want}");
        }
    }

    #[test]
    fn the_shader_reads_where_this_writes() {
        let shader = include_str!("../../shaders/scene/decals.wgsl");
        for (name, value) in [
            ("DECAL_ROWS", ROWS as u64),
            ("TRACK_POINTS", POINTS_AT as u64),
            ("POINT_ROWS", POINT_ROWS as u64),
            ("DECAL_CELLS", STARTS_AT),
            ("DECAL_LIST", LIST_AT),
            ("OF_TRACK", u64::from(OF_TRACK)),
        ] {
            let line = format!("const {name}: u32 = {value}u;");
            assert!(shader.contains(&line), "{line}");
        }
        let [columns, rows, _] = CELLS;
        let grid = format!("DECAL_GRID = vec2<f32>({columns}.0, {rows}.0)");
        assert!(shader.contains(&grid));
    }

    #[test]
    fn planes_between_pieces_of_a_track_halve_the_turn() {
        let point = |x: f32, z: f32| TrackPoint {
            position: [x, 0.0, z],
            normal: [0.0, 1.0, 0.0],
            width: 0.2,
            opacity: 1.0,
        };
        let points = [point(0.0, 0.0), point(1.0, 0.0), point(1.0, 1.0)];
        let PackedPoint([_, _, [x, y, z, _]]) = pack_point(&points, 1, 1.0, 0);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        assert!((x - half).abs() < 1e-5 && y == 0.0 && (z - half).abs() < 1e-5);
        let PackedPoint([_, [.., track], _]) = pack_point(&points, 2, 2.0, 200);
        assert_eq!(track, 200.5);
    }
}
