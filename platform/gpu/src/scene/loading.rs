//! Brings models to the graphics card without holding up the picture.
//!
//! A [`ModelLoader`] does nearly everything on whatever thread it is called on: it makes buffers,
//! textures and pipelines, copies the bytes to where the card can read them and records what the
//! card has to do. What is left for the renderer is to submit that, in pieces small enough for the
//! time between two images.
use super::cuts;
use super::decoded::PictureFile;
use super::graphs::OWN_MAPS;
use super::levels::{Added, AllVertices, Simpler};
use super::model::{FEW, Image, KINDS, Ktx2, Model, Part, Picture, maps_of};
use super::models::{
    Bending, Bound, ENDS, Job, Look, STANDS, Shelved, feature, key_of, pack_finish, solids,
};
use super::pieces::{self, Fine};
use super::pipelines::{Layouts, ModelPipelines};
use super::renderer::{bind, extent, guarded, texture};
use super::sizes::{self, Change, Laid, Lie, Sizes, Source};
use crate::{GpuContext, GpuError};
use bytemuck::cast_slice;
use picture_blocks::read::Blocks;
use picture_blocks::{Care, Kind, Packed, Ready as Whole, Store, Sum};
use scene::gltf::{GlbAlphaMode, GlbMaterial, GlbSampler, GlbWrap};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

/// Bytes that the card copies at a time, unless one row of a picture is longer.
const PIECE: usize = 2 << 20;

type Samplers = Arc<Mutex<BTreeMap<[u8; 6], wgpu::Sampler>>>;

/// Names what is in a texture. How it is filtered and repeated belongs to samplers, so that makes
/// no difference.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Content {
    /// Pixels as they are, and whether their colours are sRGB.
    Plain(bool, Sum),
    Packed(Kind, Sum),
    /// The sizes of a compressed one that are at most this long.
    Smaller(Kind, Sum, u32),
    /// From a file, whose bytes the sum is of, and whether it is kept as pixels.
    File(Kind, Sum, bool),
}

/// Whether a texture may lack some sizes. Whoever cannot do with that has one of their own.
type Name = (Content, bool);

type Pictures = Arc<Mutex<BTreeMap<Name, Weak<Shared>>>>;

/// Pictures that take the place of what models show so far.
type Ready = Arc<Mutex<VecDeque<Better>>>;

/// A picture that was compressed in the background, or another set of its sizes.
struct Better {
    shared: Weak<Shared>,
    format: wgpu::TextureFormat,
    size: (u32, u32),
    levels: Vec<Vec<u8>>,
    /// How many of the largest sizes it lacks.
    lacks: u32,
    /// Where it was put down, if it is the first compressed one.
    sum: Option<Sum>,
}

/// Which sizes of pictures are on the card, and what is on its way there from the disk.
#[derive(Default)]
struct Fitting {
    /// Bytes that they may take. At first there is no limit, and all sizes are there.
    budget: Mutex<Option<u64>>,
    waiting: Mutex<Waiting>,
    /// How many are asked for and not yet in [`Ready`].
    going: AtomicU32,
}

#[derive(Default)]
struct Waiting {
    changes: VecDeque<Change<Weak<Shared>>>,
    /// Whether a thread goes through them.
    runs: bool,
}

/// A compressed picture on its way to the card, a few rows in each frame.
pub(super) struct Coming {
    better: Better,
    texture: wgpu::Texture,
    /// How many pieces of it are there.
    sent: usize,
}

/// A texture for all models with the same picture. It is there as long as one of them is.
#[derive(Default)]
pub(super) struct Shared {
    made: OnceLock<Made>,
    /// How often another one has taken its place.
    changed: AtomicU32,
    /// Whether some sizes may be missing, and which are once it is a compressed one.
    fits: bool,
    sizes: OnceLock<Sizes>,
    /// What it looks like, with a few pixels, for the next one who has it. See [`Ktx2::small`] and
    /// [`PictureFile::know`].
    small: OnceLock<Arc<Picture>>,
}

/// A picture of something that is not a model, such as a material or the ground. It shows the
/// compressed one as soon as that is there, so whoever binds it looks at [`Self::changes`].
#[derive(Clone)]
pub(super) struct Changing(Arc<Shared>);

impl Changing {
    /// One that stays as it is.
    pub(super) fn of(view: wgpu::TextureView) -> Self {
        let shared = Shared::default();
        let made = Made {
            view: Mutex::new(view),
            pieces: Mutex::default(),
        };
        let _ = shared.made.set(made);
        Self(Arc::new(shared))
    }

    /// What it shows now, unless the card did not get it.
    pub(super) fn view(&self) -> Option<wgpu::TextureView> {
        let made = self.0.made.get()?;
        Some(lock(&made.view).clone())
    }

    /// How often it has shown something else.
    pub(super) fn changes(&self) -> u32 {
        self.0.changed.load(Ordering::Acquire)
    }
}

struct Made {
    view: Mutex<wgpu::TextureView>,
    /// What the card has yet to copy. Whichever model is taken first sends it.
    pieces: Mutex<VecDeque<Piece>>,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub(super) fn sizes(&self) -> Option<&Sizes> {
        self.sizes.get()
    }

    fn pieces(&self) -> Option<MutexGuard<'_, VecDeque<Piece>>> {
        self.made.get().map(|made| lock(&made.pieces))
    }

    fn next(&self) -> Option<Piece> {
        self.pieces()?.pop_front()
    }

    fn bytes_left(&self) -> u64 {
        let pieces = self.pieces();
        pieces.map_or(0, |all| all.iter().map(|piece| piece.bytes).sum())
    }
}

impl Shared {
    /// Shows this from now on.
    fn show(&self, view: &wgpu::TextureView) {
        if let Some(made) = self.made.get() {
            lock(&made.view).clone_from(view);
            self.changed.fetch_add(1, Ordering::Release);
        }
    }

    /// Notes what a picture looks like, so that nobody has to unpack its file for that.
    fn know(&self, packed: &Packed) {
        let few = if packed.kind == Kind::Color { FEW } else { 16 };
        if let Some(mut small) = packed.small(few) {
            if packed.kind == Kind::Relief {
                // Only two of its numbers are kept.
                for [x, y, z, _] in small.2.as_chunks_mut().0 {
                    let [a, b] = [*x, *y].map(|v| f32::from(v) / 127.5 - 1.0);
                    *z = ((1.0 - a * a - b * b).max(0.0).sqrt() * 127.5 + 128.0) as u8;
                }
            }
            let _ = self.small.set(Arc::new(Picture::new(small)));
        }
    }

    /// Notes where to find the sizes of it, of which it lacks so many.
    fn fit(&self, source: Source, format: wgpu::TextureFormat, size: (u32, u32), lacks: u32) {
        if self.fits
            && let Some(sizes) = Sizes::new(source, size, format, lacks)
        {
            let _ = self.sizes.set(sizes);
        }
    }
}

impl Fitting {
    /// Reads all that is asked for.
    fn fetch(&self, store: &Arc<Store>, ready: &Weak<Mutex<VecDeque<Better>>>) {
        loop {
            let next = {
                let mut waiting = lock(&self.waiting);
                let next = waiting.changes.pop_front();
                waiting.runs = next.is_some();
                next
            };
            let Some((shared, lacks)) = next else { return };
            // One that cannot be read stays as it is.
            if let Some(there) = shared.upgrade()
                && let Some(sizes) = there.sizes()
                && let Some(read) = sizes.read(store, lacks)
                && let Some(ready) = ready.upgrade()
            {
                lock(&ready).push_back(Better {
                    shared,
                    format: sizes.format(),
                    size: (read.width, read.height),
                    levels: read.levels,
                    lacks,
                    sum: None,
                });
            }
            self.going.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Makes models ready for one [`super::SceneRenderer`], on any thread. Get it from
/// [`super::SceneRenderer::loader`].
#[derive(Clone)]
pub struct ModelLoader {
    ctx: Arc<GpuContext>,
    layouts: Layouts,
    pipelines: ModelPipelines,
    samplers: Samplers,
    pictures: Pictures,
    /// Pictures are compressed if there is one.
    store: Option<Arc<Store>>,
    /// The same, also for a graphics card that does not read compressed pictures.
    kept: Option<Arc<Store>>,
    /// The longest side of a picture. Larger ones lose their largest sizes.
    most: Arc<AtomicU32>,
    ready: Ready,
    fitting: Arc<Fitting>,
    white: wgpu::TextureView,
    /// For [`Fine`].
    pub(super) fine_layout: wgpu::BindGroupLayout,
    anisotropy: u16,
}

/// A model whose bytes are on their way to the graphics card. Give it to
/// [`super::SceneRenderer::take_model`] until that returns its id.
pub struct LoadedModel {
    shelved: Option<Shelved>,
    /// Without those of its pictures.
    pieces: VecDeque<Piece>,
    ctx: Arc<GpuContext>,
}

/// Buffers cannot be empty.
fn not_empty(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() { &[0; 64] } else { bytes }
}

/// Work for the card.
struct Piece {
    commands: wgpu::CommandBuffer,
    bytes: u64,
}

impl std::fmt::Debug for ModelLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelLoader").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LoadedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedModel")
            .field("bytes_left", &self.bytes_left())
            .finish_non_exhaustive()
    }
}

impl LoadedModel {
    /// What the graphics card still has to copy. Another model with the same pictures may take
    /// some of it over.
    #[must_use]
    pub fn bytes_left(&self) -> u64 {
        let own: u64 = self.pieces.iter().map(|piece| piece.bytes).sum();
        let pictures = self.pictures().iter().map(|picture| picture.bytes_left());
        own + pictures.sum::<u64>()
    }

    /// How far each version of the model strays from it, in its own units, and how many triangles
    /// that version has. The model itself is the first. Versions are what is drawn where the model is
    /// small in the picture, see [`super::Quality::models`].
    #[must_use]
    pub fn versions(&self) -> Vec<(f32, u32)> {
        let Some(model) = &self.shelved else {
            return Vec::new();
        };
        let all = model.parts.iter().map(|part| part.geometry.indices);
        let simpler = model.levels.iter().map(|level| {
            let parts = level.parts.iter().map(|(_, indices)| indices);
            (level.error, parts.sum::<u32>() / 3)
        });
        std::iter::once((0.0, all.sum::<u32>() / 3))
            .chain(simpler)
            .collect()
    }

    fn pictures(&self) -> &[Arc<Shared>] {
        self.shelved.as_ref().map_or(&[], |model| &model.pictures)
    }

    fn next(&mut self) -> Option<Piece> {
        let picture = self.pictures().iter().find_map(|picture| picture.next());
        picture.or_else(|| self.pieces.pop_front())
    }

    pub(super) fn is_for(&self, ctx: &Arc<GpuContext>) -> bool {
        Arc::ptr_eq(&self.ctx, ctx)
    }

    /// Hands pieces to the card until `budget` is used up. The last one may go over it.
    pub(super) fn send(&mut self, budget: &mut u64) {
        let mut next = Vec::new();
        while *budget > 0
            && let Some(piece) = self.next()
        {
            *budget = budget.saturating_sub(piece.bytes);
            next.push(piece.commands);
        }
        if !next.is_empty() {
            crate::submit(&self.ctx.queue, next);
        }
    }

    /// The model, once, when nothing of it is missing.
    pub(super) fn finished(&mut self) -> Option<Shelved> {
        let done = self.bytes_left() == 0;
        self.shelved.take_if(|_| done)
    }
}

/// Something that one piece may hold.
enum Cargo<'a> {
    Bytes(wgpu::Buffer, u64, &'a [u8]),
    /// Whole rows of the largest level of a picture, from this one on.
    Rows(&'a wgpu::Texture, u32, &'a [u8]),
    /// Makes the smaller levels.
    Halve(&'a wgpu::Texture),
    /// Whole rows of the blocks of a level, from this one on.
    Blocks(&'a wgpu::Texture, u32, u32, &'a [u8]),
}

/// Bytes between two rows of a picture on the way. The card wants them in multiples of 256.
fn pitch(row: usize) -> usize {
    row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize)
}

impl Cargo<'_> {
    /// The bytes the card has to go through.
    fn cost(&self) -> usize {
        match self {
            Self::Bytes(_, _, bytes) | Self::Rows(_, _, bytes) | Self::Blocks(.., bytes) => {
                bytes.len()
            }
            Self::Halve(texture) => (texture.width() as usize * texture.height() as usize * 4) / 3,
        }
    }

    /// Bytes in a row of pixels or blocks.
    fn row(&self) -> usize {
        match self {
            Self::Rows(texture, ..) => texture.width() as usize * 4,
            Self::Blocks(texture, level, ..) => {
                let block = texture.format().block_copy_size(None).unwrap_or(16) as usize;
                (texture.width() >> level).max(1).div_ceil(4) as usize * block
            }
            Self::Bytes(..) | Self::Halve(_) => 1,
        }
    }

    /// The room it takes on the way.
    fn room(&self) -> usize {
        match self {
            Self::Bytes(_, _, bytes) => bytes.len(),
            Self::Rows(_, _, bytes) | Self::Blocks(.., bytes) => {
                bytes.len() / self.row() * pitch(self.row())
            }
            Self::Halve(_) => 0,
        }
    }
}

/// A buffer for the card, and what goes into it.
struct Filled<'a> {
    buffer: wgpu::Buffer,
    bytes: &'a [u8],
}

impl ModelLoader {
    pub(super) fn new(
        ctx: &Arc<GpuContext>,
        layouts: &Layouts,
        pipelines: ModelPipelines,
        anisotropy: u16,
    ) -> Self {
        let white = ctx
            .device
            .create_texture_with_data(
                &ctx.queue,
                &texture("white", extent(1, 1, 1), wgpu::TextureFormat::Rgba8Unorm, 1),
                wgpu::util::TextureDataOrder::LayerMajor,
                &[255; 4],
            )
            .create_view(&Default::default());
        Self {
            ctx: ctx.clone(),
            layouts: layouts.clone(),
            pipelines,
            samplers: Samplers::default(),
            pictures: Pictures::default(),
            store: None,
            kept: None,
            most: Arc::new(AtomicU32::new(u32::MAX)),
            ready: Ready::default(),
            fitting: Arc::default(),
            white,
            fine_layout: pieces::model_layout(&ctx.device),
            anisotropy,
        }
    }

    pub(super) const fn pipelines(&self) -> &ModelPipelines {
        &self.pipelines
    }

    pub(super) const fn layouts(&self) -> &Layouts {
        &self.layouts
    }

    pub(super) const fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    pub(super) const fn white(&self) -> &wgpu::TextureView {
        &self.white
    }

    /// Compresses pictures from now on, unless the card cannot read such ones, and keeps them in
    /// this store.
    pub(super) fn keep_in(&mut self, store: Option<Arc<Store>>) {
        self.kept.clone_from(&store);
        self.store = store.filter(|_| self.reads_blocks());
    }

    /// Where compressed pictures are kept, if the card can read them.
    pub(super) const fn block_store(&self) -> Option<&Arc<Store>> {
        self.store.as_ref()
    }

    /// Where everything else is kept, which any card can take as it is.
    pub(super) const fn kept_store(&self) -> Option<&Arc<Store>> {
        self.kept.as_ref()
    }

    /// Has larger pictures lose their largest sizes from now on, see [`super::Quality::pictures`].
    pub(super) fn limit_pictures(&self, most: u32) {
        self.most.store(most.max(1), Ordering::Relaxed);
    }

    fn most(&self) -> u32 {
        self.most.load(Ordering::Relaxed)
    }

    /// Whether the card can read compressed pictures.
    fn reads_blocks(&self) -> bool {
        let able = wgpu::Features::TEXTURE_COMPRESSION_BC;
        self.ctx.features.contains(able)
    }

    /// A texture with this picture, whose bytes are all on their way when this returns.
    pub(super) fn file_now(&self, picture: &PictureFile, kind: Kind) -> Result<Changing, String> {
        let shared = self.bring_picture(picture, (kind, false), (self.most(), false))?;
        let made = (shared.made.get()).ok_or("the graphics card did not get it")?;
        self.send(made);
        Ok(Changing(shared))
    }

    /// The same for light, one color for each pixel, kept by this name. `None` if it is not to be
    /// compressed, or if that is done in the background, for the next start.
    pub(super) fn light_now(
        &self,
        sum: Sum,
        (width, height): (u32, u32),
        pixels: &[[f32; 3]],
    ) -> Option<wgpu::TextureView> {
        let store = self.store.as_ref()?;
        if !picture_blocks::fits(width, height) {
            return None;
        }
        let Some(packed) = store.get(sum) else {
            let pixels = pixels.to_vec();
            let work = move || Some(picture_blocks::pack_light(width, height, &pixels));
            store.later(sum, bytes_of(width, height, 12), work, drop);
            return None;
        };
        Some(self.picture_now(&packed))
    }

    /// A texture with a compressed picture, whose bytes are all on their way when this returns.
    pub(super) fn picture_now(&self, packed: &Packed) -> wgpu::TextureView {
        let made = self.upload_packed(packed);
        self.send(&made);
        lock(&made.view).clone()
    }

    /// A compressed picture for somebody who cannot do with it as it is until that is done.
    pub(super) fn packed(&self, picture: &Picture, kind: Kind) -> Packed {
        let (size, rgba) = ((picture.width, picture.height), &picture.rgba);
        match &self.store {
            Some(store) => store.picture(Sum::of(size.0, size.1, kind, rgba), size, rgba, kind),
            None => picture_blocks::pack(size.0, size.1, rgba, kind, Care::Quick),
        }
    }

    /// Has a picture that is shown as it is compressed in the background. [`Self::improve`] takes it
    /// from there. `again` makes the picture once more, so that nobody has to keep it until then.
    fn compress_later(
        &self,
        store: &Arc<Store>,
        shared: &Arc<Shared>,
        (kind, sum): (Kind, Sum),
        picture: &Picture,
        again: Option<impl FnOnce() -> Option<Picture> + Send + 'static>,
    ) {
        let pack = move |picture: &Picture| {
            let (width, height) = (picture.width, picture.height);
            picture_blocks::pack(width, height, &picture.rgba, kind, Care::Good)
        };
        match again {
            Some(again) => {
                let work = move || again().map(|picture| pack(&picture));
                self.better_later(store, shared, sum, 0, work);
            }
            None => {
                let (bytes, picture) = (picture.rgba.len(), picture.clone());
                self.better_later(store, shared, sum, bytes, move || Some(pack(&picture)));
            }
        }
    }

    /// Has `work` make a compressed picture in the background, which holds on to so many bytes.
    fn better_later(
        &self,
        store: &Arc<Store>,
        shared: &Arc<Shared>,
        sum: Sum,
        bytes: usize,
        work: impl FnOnce() -> Option<Packed> + Send + 'static,
    ) {
        // Neither the card nor a model stays because of this.
        let (shared, ready) = (Arc::downgrade(shared), Arc::downgrade(&self.ready));
        store.later(sum, bytes, work, move |packed| {
            if let Some(ready) = ready.upgrade()
                && shared.strong_count() > 0
            {
                lock(&ready).push_back(Better {
                    shared,
                    format: format_for(packed.kind),
                    size: (packed.width, packed.height),
                    levels: packed.levels,
                    lacks: 0,
                    sum: Some(sum),
                });
            }
        });
    }

    /// Whether pictures wait for [`Self::improve`], or will soon.
    pub(super) fn has_better(&self) -> bool {
        // They are in one place before they leave the other.
        self.fitting.going.load(Ordering::Acquire) > 0 || !lock(&self.ready).is_empty()
    }

    /// The same without those that other threads still work on.
    pub(super) fn has_ready(&self) -> bool {
        !lock(&self.ready).is_empty()
    }

    /// See [`super::SceneRenderer::fit_pictures`].
    pub(super) fn fit(&self, budget: Option<u64>) {
        *lock(&self.fitting.budget) = budget;
    }

    /// How many bytes all sizes of pictures may take, if not all of them have to be there.
    pub(super) fn pictures_within(&self) -> Option<u64> {
        *lock(&self.fitting.budget)
    }

    /// Brings all sizes of every picture at once, for one that has to be right now. Returns whether
    /// some were missing.
    pub(super) fn complete(&self) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        let mut some = false;
        for shared in self.fitted() {
            if let Some(sizes) = shared.sizes()
                && sizes.lacks() > 0
                && let Some(read) = sizes.read(store, 0)
                && let Some(made) = shared.made.get()
            {
                self.send(made);
                let size = (read.width, read.height);
                let whole = self.upload_levels(sizes.format(), size, &read.levels);
                self.send(&whole);
                shared.show(&lock(&whole.view));
                sizes.arrived(0);
                some = true;
            }
        }
        some
    }

    fn fitted(&self) -> Vec<Arc<Shared>> {
        let known = lock(&self.pictures);
        let all = known.values().filter_map(Weak::upgrade);
        all.filter(|shared| shared.sizes().is_some()).collect()
    }

    pub(super) fn fitted_bytes(&self) -> u64 {
        let all = self.fitted();
        all.iter().filter_map(|s| Some(s.sizes()?.now())).sum()
    }

    /// Has other sizes of pictures brought from the disk, by all that was noted in [`Sizes::see`].
    pub(super) fn ask(&self, budget: u64) {
        let Some(store) = &self.store else { return };
        let all = self.fitted();
        let going = self.fitting.going.load(Ordering::Acquire) + lock(&self.ready).len() as u32;
        let changes = sizes::balance(&all, |shared| shared.sizes(), budget, going);
        if changes.is_empty() {
            return;
        }
        let fitting = &self.fitting;
        fitting
            .going
            .fetch_add(changes.len() as u32, Ordering::AcqRel);
        let mut waiting = lock(&fitting.waiting);
        let changes = changes.into_iter();
        (waiting.changes).extend(changes.map(|(shared, lacks)| (Arc::downgrade(&shared), lacks)));
        if !waiting.runs {
            let (fitting, store) = (fitting.clone(), store.clone());
            let ready = Arc::downgrade(&self.ready);
            let work = move || fitting.fetch(&store, &ready);
            waiting.runs = threads::spawn_beside("picture sizes", work).is_ok();
            if !waiting.runs {
                let lost = waiting.changes.drain(..).count() as u32;
                self.fitting.going.fetch_sub(lost, Ordering::AcqRel);
            }
        }
    }

    /// Whether pictures are still being compressed.
    pub(super) fn is_compressing(&self) -> bool {
        self.store.as_ref().is_some_and(|store| store.is_busy())
    }

    /// Sends some of the pictures that were compressed in the background. Returns whether one of
    /// them is complete, so that what shows it has to be bound anew, see [`Self::renew`].
    pub(super) fn improve(&self, coming: &mut Option<Coming>) -> bool {
        if coming
            .as_ref()
            .is_some_and(|it| it.better.shared.strong_count() == 0)
        {
            *coming = None;
        }
        if coming.is_none() {
            let next = std::iter::from_fn(|| lock(&self.ready).pop_front())
                .find(|better| better.shared.strong_count() > 0);
            *coming = next.map(|better| Coming {
                texture: self.room_for(better.format, better.size, better.levels.len()),
                better,
                sent: 0,
            });
        }
        let Some(it) = coming else { return false };
        let cargo = blocks_of(&it.texture, &it.better.levels);
        // About as much as a frame can take without being late.
        let mut bytes = 0;
        let some = cargo[it.sent..].iter().take_while(|cargo| {
            let first = bytes == 0;
            bytes += cargo.cost();
            first || bytes <= PIECE
        });
        let next = it.sent + some.count();
        for piece in self.pack(&cargo[it.sent..next]) {
            crate::submit(&self.ctx.queue, Some(piece.commands));
        }
        it.sent = next;
        if next < cargo.len() {
            return false;
        }
        let better = &it.better;
        // All of them were called for since.
        let late = better.lacks > 0 && self.pictures_within().is_none();
        if let Some(shared) = better.shared.upgrade().filter(|_| !late) {
            shared.show(&it.texture.create_view(&Default::default()));
            if let Some(sum) = better.sum {
                shared.fit(Source::Kept(sum, 0), better.format, better.size, 0);
            }
            if let Some(sizes) = shared.sizes() {
                sizes.arrived(better.lacks);
            }
        }
        *coming = None;
        true
    }

    /// Binds the pictures of a material anew if one has changed since. Returns whether it has.
    pub(super) fn renew(&self, look: &mut Look) -> bool {
        let same = look
            .wears
            .iter()
            .map(times_changed)
            .eq(look.bound.changed.iter().copied());
        if !same {
            look.bound = self.bound(&look.finish, &look.wears, &look.ways, look.cut);
        }
        !same
    }

    /// Binds the pictures of a material as they are now.
    fn bound(
        &self,
        finish: &wgpu::Buffer,
        wears: &[Option<Arc<Shared>>],
        ways: &[wgpu::Sampler],
        cut: bool,
    ) -> Bound {
        // First, so that one that changes meanwhile is bound once more rather than never.
        let changed = wears.iter().map(times_changed).collect();
        let view = |shared: &Option<Arc<Shared>>| {
            let made = shared.as_ref().and_then(|shared| shared.made.get());
            made.map_or_else(|| self.white.clone(), |made| lock(&made.view).clone())
        };
        let views: Vec<_> = wears.iter().map(view).collect();
        let device = &self.ctx.device;
        use wgpu::BindingResource::{Sampler, TextureView};
        let mut all = vec![finish.as_entire_binding()];
        all.extend(views.iter().map(TextureView));
        all.extend(ways.iter().map(Sampler));
        Bound {
            changed,
            group: bind(device, "finish", &self.layouts.finish, &all),
            holes: cut.then(|| {
                let holes = [all[0].clone(), all[1].clone(), all[1 + views.len()].clone()];
                bind(device, "holes", &self.layouts.holes, &holes)
            }),
            maps: std::iter::zip(views.iter().cloned(), ways.iter().cloned())
                .take(OWN_MAPS)
                .collect(),
        }
    }

    pub(super) const fn compresses(&self) -> bool {
        self.store.is_some()
    }

    /// Submits all that the card has yet to copy of a picture.
    fn send(&self, made: &Made) {
        let pieces: Vec<_> = lock(&made.pieces).drain(..).collect();
        for piece in pieces {
            crate::submit(&self.ctx.queue, Some(piece.commands));
        }
    }

    /// How many textures the models have between them.
    pub(super) fn textures(&self) -> usize {
        let known = lock(&self.pictures);
        known.values().filter(|p| p.strong_count() > 0).count()
    }

    /// Prepares a model that comes into a picture while others go on. This takes as long as copying all
    /// of it and, for the first model with some kind of material, as compiling its shaders. Meant for a
    /// thread of its own.
    pub fn load(&self, model: &Model) -> Result<LoadedModel, GpuError> {
        let loaded = self.shelve_all(model)?;
        guarded(&self.ctx, || self.prepare(&loaded))?;
        Ok(loaded)
    }

    /// Has the pipelines made that such a model needs.
    fn prepare(&self, loaded: &LoadedModel) {
        let Some(model) = &loaded.shelved else { return };
        for part in &model.parts {
            if let Some(look) = &model.materials[part.material] {
                // Where it will stand may turn it inside out.
                for mirrored in [false, true] {
                    let key = key_of(look, part, mirrored);
                    self.pipelines.prepare(&self.ctx.device, &self.layouts, key);
                }
            }
        }
    }

    fn shelve_all(&self, model: &Model) -> Result<LoadedModel, GpuError> {
        if let Some(reason) = self.ctx.lost() {
            return Err(GpuError::DeviceLost(reason));
        }
        self.check(model)?;
        let used = model.parts.iter().map(|part| part.material).collect();
        let pictures = self.pictures_of(model, &uses(model, &used))?;
        guarded(&self.ctx, || self.shelve(model, &used, pictures))
    }

    /// The same for a model that somebody waits for: all of its bytes are sent, so that
    /// [`super::SceneRenderer::take_model`] returns its id at once, and the first picture with it makes the
    /// pipelines that it needs, at the same time as those of all others.
    pub fn load_now(&self, model: &Model) -> Result<LoadedModel, GpuError> {
        let mut loaded = self.shelve_all(model)?;
        let mut all = u64::MAX;
        guarded(&self.ctx, || loaded.send(&mut all))?;
        Ok(loaded)
    }

    fn check(&self, model: &Model) -> Result<(), GpuError> {
        let limits = &self.ctx.limits;
        let largest = model.largest_picture().min(self.most());
        if largest > limits.max_texture_dimension_2d {
            return Err(GpuError::InvalidInput(format!(
                "a picture {largest} pixels wide or high is too large for this graphics card"
            )));
        }
        let bytes = model.largest_buffer();
        if bytes
            > limits
                .max_buffer_size
                .min(limits.max_storage_buffer_binding_size)
        {
            return Err(GpuError::InvalidInput(format!(
                "a model with {bytes} bytes of one kind is too large for this graphics card"
            )));
        }
        Ok(())
    }

    fn shelve(&self, model: &Model, used: &BTreeSet<usize>, pictures: Pictured) -> LoadedModel {
        let bends = |p: &Part| p.skinned || p.geometry.targets > 0;
        let bending = model.parts.iter().any(bends);
        use wgpu::BufferUsages as Usage;
        let buffer = |label, bytes, usage| {
            let bytes = not_empty(bytes);
            let buffer = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.len() as u64,
                usage: usage | Usage::COPY_DST,
                mapped_at_creation: false,
            });
            Filled { buffer, bytes }
        };
        let bent = if bending {
            Usage::STORAGE
        } else {
            Usage::empty()
        };

        let materials: Vec<_> = (0..model.materials.len())
            .map(|i| used.contains(&i).then(|| self.look(model, i, &pictures)))
            .collect();

        let (mut skin, mut jobs) = (Vec::new(), Vec::new());
        if bending {
            let mut row = model.rest.len() as u32 * 3;
            for part in model.parts.iter().filter(|p| bends(p)) {
                let shape = &part.geometry;
                jobs.push(Job {
                    first: shape.first_vertex,
                    count: shape.vertices,
                    targets: shape.targets,
                    deltas: shape.deltas,
                    weights: row,
                    skinned: u32::from(part.skinned),
                    pad: [0; 58],
                });
                row += shape.targets.div_ceil(4);
            }
            skin.clone_from(&model.skin);
            skin.resize(model.positions.len(), [0; 8]);
        }
        let mut triangles = model.indices.clone();
        let Simpler {
            mut levels,
            mut cut,
            mut added,
        } = cuts::make(self.kept.as_ref(), model, &mut triangles);
        let limits = &self.ctx.limits;
        let size = size_of_val(&triangles[..]) as u64;
        if size > limits.max_buffer_size {
            // It goes without rather than not at all.
            levels.clear();
            cut = None;
            triangles.truncate(model.indices.len());
            added = Added::default();
        } else if size > limits.max_storage_buffer_binding_size {
            cut = None;
        }
        let vertices = AllVertices::of(model, &added);
        let positions = buffer(
            "model positions",
            cast_slice(&vertices.positions),
            Usage::VERTEX | bent,
        );
        let frames = buffer(
            "model frames",
            cast_slice(&vertices.frames),
            Usage::VERTEX | bent,
        );
        let looks = buffer("model looks", cast_slice(&vertices.looks), Usage::VERTEX);
        let traced =
            super::bounce::Body::of_model(model, &vertices, &triangles, &levels).map(Arc::new);
        let rods = super::figures::rods(model);
        let read = if cut.is_some() {
            Usage::STORAGE
        } else {
            Usage::empty()
        };
        let indices = buffer("model indices", cast_slice(&triangles), Usage::INDEX | read);
        let packed = cut.as_ref().map(pieces::packed);
        let cut_up = (packed.as_ref()).map(|all| buffer("model pieces", all, Usage::STORAGE));
        let bending = bending.then(|| {
            [
                buffer("skin", cast_slice(&skin), Usage::STORAGE),
                buffer("morph targets", cast_slice(&model.deltas), Usage::STORAGE),
                buffer("pose jobs", cast_slice(&jobs), Usage::UNIFORM),
            ]
        });

        let mut cargo = Vec::new();
        let shape = [&positions, &frames, &looks, &indices].into_iter();
        for filled in shape.chain(&cut_up).chain(bending.iter().flatten()) {
            for (i, bytes) in filled.bytes.chunks(PIECE).enumerate() {
                let at = (i * PIECE) as u64;
                cargo.push(Cargo::Bytes(filled.buffer.clone(), at, bytes));
            }
        }
        let pieces = self.pack(&cargo);
        let fine = cut.zip(cut_up).map(|(cut, all)| {
            let from = (&self.ctx.device, &self.fine_layout);
            Fine::new(from, cut.parts, [&all.buffer, &indices.buffer])
        });
        LoadedModel {
            shelved: Some(Shelved {
                fine,
                laid: Laid::of(model),
                positions: positions.buffer,
                frames: frames.buffer,
                looks: looks.buffer,
                indices: indices.buffer,
                solids: solids(&model.parts, &materials),
                parts: model.parts.clone(),
                levels,
                traced,
                rods,
                materials,
                pictures: pictures.into_values().collect(),
                rest: model.rest.clone(),
                weights: model.weights,
                bending: bending.map(|[skin, deltas, places]| Bending {
                    skin: skin.buffer,
                    deltas: deltas.buffer,
                    jobs: places.buffer,
                    counts: jobs.iter().map(|j| j.count).collect(),
                    vertices: model.positions.len() as u64,
                }),
            }),
            pieces,
            ctx: self.ctx.clone(),
        }
    }

    /// Copies everything to where the card can read it, and records how it gets from there to its
    /// place.
    fn pack(&self, cargo: &[Cargo]) -> VecDeque<Piece> {
        let device = &self.ctx.device;
        let mut out = VecDeque::new();
        let mut rest = cargo;
        while !rest.is_empty() {
            let mut bytes = 0;
            let fits = rest.iter().take_while(|cargo| {
                bytes += cargo.cost();
                bytes <= PIECE
            });
            let (now, later) = rest.split_at(fits.count().max(1));
            rest = later;

            let room: usize = now.iter().map(Cargo::room).sum();
            let way = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("model on its way"),
                size: room.max(4) as u64,
                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            let mut view = (way.slice(..).get_mapped_range_mut()).expect("the buffer is mapped");
            let mut at = 0;
            for cargo in now {
                let row = cargo.row();
                let pitch = pitch(row);
                // Copies rows to the way, and says how they get from there into a level.
                let mut send = |bytes: &[u8], (texture, level): (&wgpu::Texture, u32), y, size| {
                    for (i, texels) in bytes.chunks_exact(row).enumerate() {
                        let start = at + i * pitch;
                        view.slice(start..start + row).copy_from_slice(texels);
                    }
                    encoder.copy_buffer_to_texture(
                        wgpu::TexelCopyBufferInfo {
                            buffer: &way,
                            layout: wgpu::TexelCopyBufferLayout {
                                offset: at as u64,
                                bytes_per_row: Some(pitch as u32),
                                rows_per_image: None,
                            },
                        },
                        wgpu::TexelCopyTextureInfo {
                            mip_level: level,
                            origin: wgpu::Origin3d { x: 0, y, z: 0 },
                            ..texture.as_image_copy()
                        },
                        size,
                    );
                };
                match cargo {
                    Cargo::Bytes(to, start, bytes) => {
                        view.slice(at..at + bytes.len()).copy_from_slice(bytes);
                        let size = bytes.len() as u64;
                        encoder.copy_buffer_to_buffer(&way, at as u64, to, *start, size);
                    }
                    Cargo::Rows(to, first, bytes) => {
                        let size = extent(to.width(), (bytes.len() / row) as u32, 1);
                        send(bytes, (to, 0), *first, size);
                    }
                    Cargo::Blocks(to, level, first, bytes) => {
                        // Also beyond the edge of a level that is not made of whole blocks.
                        let wide = (to.width() >> level).max(1).next_multiple_of(4);
                        let size = extent(wide, (bytes.len() / row) as u32 * 4, 1);
                        send(bytes, (to, *level), first * 4, size);
                    }
                    Cargo::Halve(texture) => {
                        (self.pipelines).halve(&self.ctx, &self.layouts, &mut encoder, texture);
                    }
                }
                at += cargo.room();
            }
            drop(view);
            way.unmap();
            out.push_back(Piece {
                commands: encoder.finish(),
                bytes: now.iter().map(Cargo::cost).sum::<usize>() as u64,
            });
        }
        out
    }

    /// Brings the pictures of a model into textures, on several threads.
    fn pictures_of(&self, model: &Model, uses: &Uses) -> Result<Pictured, GpuError> {
        profiler::zone!("pictures to the card");
        let jobs: Vec<_> = uses.iter().collect();
        let most = self.most();
        let fits = self.compresses() && self.pictures_within().is_some();
        let brought = threads::each(jobs.len(), |at| {
            let (key, how) = jobs[at];
            let Some(image) = &model.images[key.0] else {
                return Ok(None);
            };
            // Each thread hears only of its own errors.
            guarded(&self.ctx, || self.bring(image, *how, (most, fits)))?
                .map(|shared| Some((*key, shared)))
                .map_err(|e| GpuError::InvalidInput(format!("image {}: {e}", key.0)))
        });
        let mut out = Pictured::new();
        for picture in brought {
            out.extend(picture?);
        }
        Ok(out)
    }

    /// A picture of a model in its texture. If it is `exact`, its pixels are to be seen one by one.
    fn bring(
        &self,
        image: &Image,
        (kind, exact): (Kind, bool),
        (most, fits): (u32, bool),
    ) -> Result<Arc<Shared>, String> {
        let fits = fits && !exact;
        let image = match image {
            Image::Pixels(picture) => {
                return self.bring_picture(picture, (kind, exact), (most, fits));
            }
            Image::File(image) => image,
        };
        let (width, height) = image.file.size();
        let most = most.min(width.max(height));
        let sum = sum_of_file(image, most, kind)?;
        let pixels = exact || !self.reads_blocks();
        let shared = self.share((Content::File(kind, sum, pixels), fits));
        if shared.made.get().is_none() {
            let made = if pixels {
                self.upload_pixels(image, kind, most)?
            } else {
                self.upload_file(image, &shared, (kind, sum), most)?
            };
            // Another thread may have been faster.
            let _ = shared.made.set(made);
        }
        if kind == Kind::Color {
            // While there are other threads to share the work with. Another model may have done it.
            let colors = shared.small.get_or_init(|| image.colors().clone());
            let _ = image.small.set(colors.clone());
        }
        Ok(shared)
    }

    /// The same for a PNG or JPEG file or for pixels. A file is not even unpacked if its compressed
    /// form is there.
    fn bring_picture(
        &self,
        picture: &PictureFile,
        (kind, exact): (Kind, bool),
        (most, fits): (u32, bool),
    ) -> Result<Arc<Shared>, String> {
        let shared = self.find_picture(picture, (kind, exact), (most, fits))?;
        if let Some(small) = shared.small.get() {
            picture.know(kind, small);
        }
        Ok(shared)
    }

    fn find_picture(
        &self,
        picture: &PictureFile,
        (kind, exact): (Kind, bool),
        (most, fits): (u32, bool),
    ) -> Result<Arc<Shared>, String> {
        if !exact && picture.size().0.max(picture.size().1) > most {
            let whole = picture.sum(kind, u32::MAX)?;
            if let Some(shared) = self.given(picture.size(), || whole, (kind, fits), most) {
                return Ok(shared);
            }
        }
        let size = halved(picture.size(), most);
        // What is not colour is kept the same way whatever it is for.
        let kept = |kind| picture.sum(kind, most);
        let content = self.content(size, kept, kind, exact)?;
        let shared = self.share((content, fits));
        if shared.made.get().is_none() {
            let pixels = || picture.pixels().map(|whole| whole.within(most, kind));
            self.fill(&shared, content, pixels, picture.later(kind, most))?;
        }
        Ok(shared)
    }

    fn upload_pixels(&self, image: &Ktx2, kind: Kind, most: u32) -> Result<Made, String> {
        let picture = Picture::new(image.file.pixels(most, kind)?);
        Ok(self.upload(&picture, kind == Kind::Color))
    }

    /// The blocks of a file if a card can take them as they are, and otherwise those that are made
    /// from its pixels.
    fn upload_file(
        &self,
        image: &Arc<Ktx2>,
        shared: &Arc<Shared>,
        (kind, sum): (Kind, Sum),
        most: u32,
    ) -> Result<Made, String> {
        let colored = kind == Kind::Color;
        let size = halved(image.file.size(), most);
        let lacks = match shared.fits {
            true => sizes::lacking(size.0, size.1),
            false => 0,
        };
        let ready = if self.store.is_some()
            && kind == Kind::Numbers
            && !image.file.keeps_channels_apart()
        {
            None
        } else {
            image.file.ready((size.0.max(size.1) >> lacks).max(1))?
        };
        if let Some(ready) = ready
            && let Some(format) = format_of(ready.blocks, colored)
        {
            let source = Source::File(image.clone(), most);
            shared.fit(source, format, size, lacks);
            return Ok(self.upload_blocks(image, &ready, format));
        }
        let Some(store) = &self.store else {
            return self.upload_pixels(image, kind, most);
        };
        let longest = image.file.size().0.max(image.file.size().1);
        let given = || {
            let whole = || sum_of_file(image, longest, kind).ok();
            (store.has_given() && longest > most)
                .then(|| store.given_within(whole()?, most))
                .flatten()
        };
        if let Some(made) = self.first_sizes(store, shared, (kind, sum), 0) {
            return Ok(made);
        }
        let packed = match store.get(sum).or_else(given) {
            Some(packed) => packed,
            None => {
                let (width, height, rgba) = image.file.pixels(most, kind)?;
                if !picture_blocks::fits(width, height) {
                    let picture = Picture::new((width, height, rgba));
                    return Ok(self.upload(&picture, colored));
                }
                let size = (width, height);
                let packed = picture_blocks::pack_alone(size, &rgba, kind, Care::Quick);
                store.keep(sum, &packed);
                packed
            }
        };
        if !packed.good {
            let from = image.clone();
            let work = move || {
                let (width, height, rgba) = from.file.pixels(most, kind).ok()?;
                let packed = picture_blocks::pack(width, height, &rgba, kind, Care::Good);
                Some(packed)
            };
            self.better_later(store, shared, sum, image.file.bytes().held(), work);
        }
        let format = format_for(packed.kind);
        let ready = packed.ready().ok_or("is of another kind in the store")?;
        Ok(self.upload_blocks(image, &ready, format))
    }

    fn upload_blocks(&self, image: &Ktx2, ready: &Whole, format: wgpu::TextureFormat) -> Made {
        if format.is_srgb()
            && let Some(small) = ready.small(FEW)
        {
            // Much quicker than from the file.
            let _ = image.small.set(Arc::new(Picture::new(small)));
        }
        self.upload_levels(format, (ready.width, ready.height), &ready.levels)
    }

    fn look(&self, model: &Model, index: usize, pictures: &Pictured) -> Look {
        let device = &self.ctx.device;
        let material = &model.materials[index];
        let maps = maps_of(material);
        let mut wears = Vec::new();
        let mut ways = Vec::new();
        let lies = maps.iter().map(|map| map.as_ref().map(Lie::new));
        for (map, kind) in maps.iter().zip(KINDS) {
            let image = map.and_then(|m| model.textures[m.index]);
            let key = image.map(|i| (i, kind == Kind::Color));
            wears.push(key.and_then(|key| pictures.get(&key).cloned()));
            let way = map.map(|m| model.samplers[m.index]).unwrap_or_default();
            ways.push(self.sampler(way));
        }
        let (mut packed, mut features) = pack_finish(material, model.flat);
        if is_smooth(model, material, features) {
            features |= feature::SMOOTH;
        }
        (packed[STANDS], packed[ENDS][2]) = model.stands(index);
        let finish = device.create_buffer_init(&BufferInitDescriptor {
            label: Some("finish"),
            contents: cast_slice(&packed),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let cut = material.alpha_mode == GlbAlphaMode::Mask;
        Look {
            features,
            cut,
            blended: material.alpha_mode == GlbAlphaMode::Blend,
            both_sides: material.double_sided,
            glows: material.emissive_texture.is_none()
                && material.emissive_strength > 0.0
                && material.emissive_factor.iter().any(|c| *c > 0.0),
            bound: self.bound(&finish, &wears, &ways, cut),
            finish,
            wears,
            ways,
            lies: lies.collect(),
        }
    }

    /// How a picture is kept. If it is `exact`, its pixels are to be seen one by one.
    fn content<E>(
        &self,
        (width, height): (u32, u32),
        sum: impl Fn(Kind) -> Result<Sum, E>,
        kind: Kind,
        exact: bool,
    ) -> Result<Content, E> {
        if self.compresses() && !exact && picture_blocks::fits(width, height) {
            return Ok(Content::Packed(kind, sum(kind)?));
        }
        let colored = kind == Kind::Color;
        let kind = if colored { kind } else { Kind::Numbers };
        Ok(Content::Plain(colored, sum(kind)?))
    }

    /// The small sizes of a picture that the store has, if the others may be missing. The largest
    /// `skipped` ones never come.
    fn first_sizes(
        &self,
        store: &Arc<Store>,
        shared: &Shared,
        (kind, sum): (Kind, Sum),
        skipped: u32,
    ) -> Option<Made> {
        if !shared.fits {
            return None;
        }
        let (packed, size, lacks) = sizes::first(store, sum, skipped)?;
        // Another one has to take its place, and that one is whole.
        if !packed.good || lacks == 0 {
            return None;
        }
        shared.know(&packed);
        let source = Source::Kept(sum, skipped);
        shared.fit(source, format_for(kind), size, lacks);
        Some(self.upload_packed(&packed))
    }

    /// What another model has with the same picture, or something new to fill.
    fn share(&self, name: Name) -> Arc<Shared> {
        let mut known = lock(&self.pictures);
        known.retain(|_, shared| shared.strong_count() > 0);
        if let Some(there) = known.get(&name).and_then(Weak::upgrade) {
            return there;
        }
        let new = Arc::new(Shared {
            fits: name.1,
            ..Shared::default()
        });
        known.insert(name, Arc::downgrade(&new));
        new
    }

    /// The smaller sizes of a picture that is longer than `most`, if it came with the game in
    /// compressed form. `sum` is that of the whole picture.
    fn given(
        &self,
        (width, height): (u32, u32),
        sum: impl FnOnce() -> Sum,
        (kind, fits): (Kind, bool),
        most: u32,
    ) -> Option<Arc<Shared>> {
        let store = self.store.as_ref().filter(|store| store.has_given())?;
        let longest = width.max(height);
        if longest <= most {
            return None;
        }
        let sum = sum();
        let shared = self.share((Content::Smaller(kind, sum, most), fits));
        if shared.made.get().is_none() {
            let skipped = (0..).find(|skipped| longest >> skipped <= most)?;
            let made = match self.first_sizes(store, &shared, (kind, sum), skipped) {
                Some(made) => made,
                None => {
                    let packed = store.given_within(sum, most)?;
                    shared.know(&packed);
                    self.upload_packed(&packed)
                }
            };
            // Another thread may have been faster.
            let _ = shared.made.set(made);
        }
        Some(shared)
    }

    /// Puts a picture into its texture unless it is there: compressed if the store has it like that,
    /// and otherwise as it is, while it is compressed in the background.
    /// `picture` is only asked for its pixels if they are needed.
    fn fill<'a, 'p, E>(
        &self,
        shared: &'a Arc<Shared>,
        content: Content,
        picture: impl FnOnce() -> Result<Cow<'p, Picture>, E>,
        again: Option<impl FnOnce() -> Option<Picture> + Send + 'static>,
    ) -> Result<&'a Made, E> {
        if let Some(made) = shared.made.get() {
            return Ok(made);
        }
        let made = self.made_of(shared, content, picture, again)?;
        // Another thread may have been faster.
        Ok(shared.made.get_or_init(|| made))
    }

    fn made_of<'p, E>(
        &self,
        shared: &Arc<Shared>,
        content: Content,
        picture: impl FnOnce() -> Result<Cow<'p, Picture>, E>,
        again: Option<impl FnOnce() -> Option<Picture> + Send + 'static>,
    ) -> Result<Made, E> {
        let (kind, sum) = match content {
            Content::Plain(colored, _) => return Ok(self.upload(&*picture()?, colored)),
            Content::Packed(kind, sum)
            | Content::Smaller(kind, sum, _)
            | Content::File(kind, sum, _) => (kind, sum),
        };
        let Some(store) = &self.store else {
            return Ok(self.upload(&*picture()?, kind == Kind::Color));
        };
        if let Some(made) = self.first_sizes(store, shared, (kind, sum), 0) {
            return Ok(made);
        }
        if let Some(packed) = store.get(sum) {
            shared.know(&packed);
            return Ok(self.upload_packed(&packed));
        }
        let picture = picture()?;
        self.compress_later(store, shared, (kind, sum), &picture, again);
        Ok(self.upload(&picture, kind == Kind::Color))
    }

    fn upload(&self, picture: &Picture, colored: bool) -> Made {
        let format = if colored {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let size = (picture.width, picture.height);
        let made = ModelPipelines::picture(&self.ctx.device, size, format);
        let row = made.width() as usize * 4;
        let rows = (PIECE / pitch(row)).max(1);
        let chunks = picture.rgba.chunks(rows * row).enumerate();
        let mut cargo: Vec<Cargo> = chunks
            .map(|(i, bytes)| Cargo::Rows(&made, (i * rows) as u32, bytes))
            .collect();
        cargo.push(Cargo::Halve(&made));
        Made {
            view: Mutex::new(made.create_view(&Default::default())),
            pieces: Mutex::new(self.pack(&cargo)),
        }
    }

    fn upload_packed(&self, packed: &Packed) -> Made {
        let size = (packed.width, packed.height);
        self.upload_levels(format_for(packed.kind), size, &packed.levels)
    }

    fn upload_levels(
        &self,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        levels: &[Vec<u8>],
    ) -> Made {
        let made = self.room_for(format, size, levels.len());
        Made {
            view: Mutex::new(made.create_view(&Default::default())),
            pieces: Mutex::new(self.pack(&blocks_of(&made, levels))),
        }
    }

    /// An empty texture for a compressed picture.
    fn room_for(
        &self,
        format: wgpu::TextureFormat,
        (width, height): (u32, u32),
        levels: usize,
    ) -> wgpu::Texture {
        let size = extent(width, height, 1);
        self.ctx.device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            ..texture("compressed picture", size, format, levels as u32)
        })
    }

    pub(super) fn sampler(&self, way: GlbSampler) -> wgpu::Sampler {
        let flags = [
            way.nearest_mag,
            way.nearest_min,
            way.nearest_mip,
            way.no_mips,
        ];
        let [a, b, c, d] = flags.map(u8::from);
        let key = [way.wrap[0] as u8, way.wrap[1] as u8, a, b, c, d];
        let make = || {
            let wrap = way.wrap.map(|w| match w {
                GlbWrap::Repeat => wgpu::AddressMode::Repeat,
                GlbWrap::Mirror => wgpu::AddressMode::MirrorRepeat,
                GlbWrap::Clamp => wgpu::AddressMode::ClampToEdge,
            });
            let filter = |nearest| {
                if nearest {
                    wgpu::FilterMode::Nearest
                } else {
                    wgpu::FilterMode::Linear
                }
            };
            let smooth = !flags.contains(&true);
            self.ctx.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("model"),
                address_mode_u: wrap[0],
                address_mode_v: wrap[1],
                mag_filter: filter(way.nearest_mag),
                min_filter: filter(way.nearest_min),
                mipmap_filter: if way.nearest_mip {
                    wgpu::MipmapFilterMode::Nearest
                } else {
                    wgpu::MipmapFilterMode::Linear
                },
                lod_max_clamp: if way.no_mips { 0.0 } else { 32.0 },
                anisotropy_clamp: if smooth { self.anisotropy } else { 1 },
                ..Default::default()
            })
        };
        let mut known = lock(&self.samplers);
        known.entry(key).or_insert_with(make).clone()
    }
}

/// How the card reads a picture that was compressed for this.
const fn format_for(kind: Kind) -> wgpu::TextureFormat {
    use wgpu::TextureFormat as Format;
    match kind {
        Kind::Color => Format::Bc7RgbaUnormSrgb,
        Kind::Numbers => Format::Bc7RgbaUnorm,
        Kind::Single => Format::Bc4RUnorm,
        Kind::Relief => Format::Bc5RgUnorm,
        Kind::Light => Format::Bc6hRgbUfloat,
    }
}

/// How the card reads blocks of a file. `None` for those that cannot hold colours.
const fn format_of(blocks: Blocks, colored: bool) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat as Format;
    Some(match (blocks, colored) {
        (Blocks::Bc1 { .. }, true) => Format::Bc1RgbaUnormSrgb,
        (Blocks::Bc1 { .. }, false) => Format::Bc1RgbaUnorm,
        (Blocks::Bc2, true) => Format::Bc2RgbaUnormSrgb,
        (Blocks::Bc2, false) => Format::Bc2RgbaUnorm,
        (Blocks::Bc3, true) => Format::Bc3RgbaUnormSrgb,
        (Blocks::Bc3, false) => Format::Bc3RgbaUnorm,
        (Blocks::Bc7, true) => Format::Bc7RgbaUnormSrgb,
        (Blocks::Bc7, false) => Format::Bc7RgbaUnorm,
        (Blocks::Bc4 { signed: false }, false) => Format::Bc4RUnorm,
        (Blocks::Bc5 { signed: false }, false) => Format::Bc5RgUnorm,
        (Blocks::Bc4 { .. } | Blocks::Bc5 { .. }, _) => return None,
    })
}

/// Everything the card has to copy of a compressed picture.
fn blocks_of<'a>(to: &'a wgpu::Texture, levels: &'a [Vec<u8>]) -> Vec<Cargo<'a>> {
    let mut cargo = Vec::new();
    for (level, bytes) in (0..).zip(levels) {
        let row = Cargo::Blocks(to, level, 0, bytes).row();
        let rows = (PIECE / pitch(row)).max(1);
        for (i, bytes) in bytes.chunks(rows * row).enumerate() {
            cargo.push(Cargo::Blocks(to, level, (i * rows) as u32, bytes));
        }
    }
    cargo
}

/// What tells a picture from a file that is used for this apart from others, if it has no side longer
/// than `most`. No picture has a height of zero, so this is never the sum of one.
fn sum_of_file(image: &Ktx2, most: u32, kind: Kind) -> Result<Sum, String> {
    let file = image.file.bytes().sum();
    let file = file.map_err(|e| format!("cannot be read: {e}"))?;
    Ok(Sum::of(most, 0, kind, &file))
}

/// The size of a picture that was halved until no side is longer than `most`.
fn halved(mut size: (u32, u32), most: u32) -> (u32, u32) {
    while size.0.max(size.1) > most.max(1) {
        size = ((size.0 / 2).max(1), (size.1 / 2).max(1));
    }
    size
}

/// The memory that this many pixels take.
const fn bytes_of(width: u32, height: u32, each: usize) -> usize {
    width as usize * height as usize * each
}

fn times_changed(shared: &Option<Arc<Shared>>) -> u32 {
    let changed = |shared: &Arc<Shared>| shared.changed.load(Ordering::Acquire);
    shared.as_ref().map_or(0, changed)
}

/// For each image of a model, once for colours and once for everything else, what to keep it as,
/// and whether its pixels are to be seen one by one.
type Uses = BTreeMap<(usize, bool), (Kind, bool)>;

/// Those images in their textures.
type Pictured = BTreeMap<(usize, bool), Arc<Shared>>;

fn uses(model: &Model, materials: &BTreeSet<usize>) -> Uses {
    let mut out = Uses::new();
    for &material in materials {
        for (map, kind) in maps_of(&model.materials[material]).iter().zip(KINDS) {
            let Some(map) = map else { continue };
            let Some(image) = model.textures[map.index] else {
                continue;
            };
            let way = model.samplers[map.index];
            let exact = way.nearest_mag || way.nearest_min;
            // There they have how it answers light, in four numbers. See impostor.rs.
            let kind = match kind {
                Kind::Single if model.flat => Kind::Numbers,
                _ => kind,
            };
            let known = out
                .entry((image, kind == Kind::Color))
                .or_insert((kind, exact));
            if known.0 != kind {
                // One picture for several things, such as occlusion beside roughness.
                known.0 = Kind::Numbers;
            }
            known.1 |= exact;
        }
    }
    out
}

/// Below this roughness a surface has rays of its own for what it mirrors, as in glance_told.wgsl.
const SMOOTH: f32 = 0.3;

/// Whether enough of a material is that smooth.
fn is_smooth(model: &Model, material: &GlbMaterial, features: u32) -> bool {
    if features & (feature::UNLIT | feature::FLAT | feature::LEAF | feature::GRAIN) != 0 {
        return false;
    }
    if let Some(coat) = material.clearcoat.filter(|coat| coat.factor > 0.0) {
        return coat.roughness < SMOOTH;
    }
    let most = SMOOTH / material.roughness_factor.max(1e-3);
    if most > 1.0 {
        return true;
    }
    let image = material
        .metallic_roughness_texture
        .and_then(|map| model.textures[map.index])
        .and_then(|image| model.images[image].as_ref());
    // One pixel in fifty is worth it.
    image.is_some_and(|image| image.share_below(1, most) > 0.02)
}
