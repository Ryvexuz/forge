//! Pictures of models once they are decoded. Several models can come with the very same picture, such
//! as all pieces of a road, and that is decoded once.

use picture_blocks::{Kind, Sum};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use super::model::{Picture, decode_picture, picture_size};

/// Bytes of pictures that are kept for the next model that has them. A long wall or road is many
/// models with a dozen pictures at most.
const KEPT: usize = 128 << 20;

/// A picture that knows what it is told apart by. One from a file is only unpacked for somebody who
/// asks for its pixels, because its compressed form may be all that is needed, see
/// [`SceneRenderer::compress_pictures`](super::SceneRenderer::compress_pictures).
#[derive(Debug)]
pub struct PictureFile {
    from: From,
    size: (u32, u32),
    picture: OnceLock<Result<Picture, String>>,
    /// The same with a few pixels, for each [`Kind`].
    small: [OnceLock<Arc<Picture>>; 5],
    /// For each [`Kind`].
    sums: [OnceLock<Sum>; 5],
}

/// Where the pixels of a picture come from.
enum From {
    /// They are there.
    Pixels,
    File(Arc<[u8]>),
    /// They are drawn when somebody needs them. The first says what of.
    Drawn(Box<[u8]>, Drawing),
}

type Drawing = Box<dyn Fn() -> Result<Picture, String> + Send + Sync>;

impl std::fmt::Debug for From {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Pixels => "Pixels",
            Self::File(_) => "File",
            Self::Drawn(..) => "Drawn",
        })
    }
}

impl std::convert::From<Picture> for PictureFile {
    fn from(picture: Picture) -> Self {
        Self {
            from: From::Pixels,
            size: (picture.width, picture.height),
            picture: OnceLock::from(Ok(picture)),
            small: Default::default(),
            sums: Default::default(),
        }
    }
}

impl PictureFile {
    /// Takes a PNG, JPEG or KTX2 file, and only looks at how large it is.
    pub fn open(file: &Arc<[u8]>) -> Result<Self, String> {
        Ok(Self {
            from: From::File(file.clone()),
            size: picture_size(file)?,
            picture: OnceLock::new(),
            small: Default::default(),
            sums: Default::default(),
        })
    }

    /// The same with its pixels, for somebody who has the time now and not later.
    pub fn unpacked(file: &Arc<[u8]>) -> Result<Self, String> {
        let new = Self::open(file)?;
        new.pixels()?;
        Ok(new)
    }

    /// One that `draw` makes when somebody needs its pixels, and that has this size then. The same
    /// `name` always has to stand for the same picture.
    pub(super) fn drawn(
        name: &[u8],
        size: (u32, u32),
        draw: impl Fn() -> Result<Picture, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            from: From::Drawn(name.into(), Box::new(draw)),
            size,
            picture: OnceLock::new(),
            small: Default::default(),
            sums: Default::default(),
        }
    }

    /// Its width and height.
    pub const fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Its pixels, which can take long the first time.
    pub fn pixels(&self) -> Result<&Picture, String> {
        let picture = self.picture.get_or_init(|| match &self.from {
            From::Pixels => Err("has no pixels".to_owned()),
            From::File(file) => decode_picture(file),
            From::Drawn(_, draw) => draw(),
        });
        picture.as_ref().map_err(String::clone)
    }

    /// Whether somebody has needed its pixels.
    pub fn is_unpacked(&self) -> bool {
        self.picture.get().is_some()
    }

    /// Says what is wrong with it, as far as that shows without its pixels, for a graphics card with
    /// this limit.
    pub(super) fn check(&self, limit: u32) -> Result<(), String> {
        if let Some(Ok(picture)) = self.picture.get() {
            return picture.check(limit);
        }
        let (width, height) = self.size;
        if width.min(height) == 0 || width.max(height) > limit {
            return Err(format!("a picture of {width} by {height} pixels"));
        }
        Ok(())
    }

    /// Bytes of its pixels, if they are there.
    fn bytes(&self) -> usize {
        let there = self.picture.get().and_then(|picture| picture.as_ref().ok());
        there.map_or(0, |picture| picture.rgba.len())
    }

    /// Its pixels, or the fewer ones that somebody has noted.
    pub(super) fn few(&self, kind: Kind) -> Result<&Picture, String> {
        match self.small[kind as usize].get() {
            Some(small) => Ok(small),
            None => self.pixels(),
        }
    }

    /// Notes what it looks like, so that nobody has to unpack it for that.
    pub(super) fn know(&self, kind: Kind, small: &Arc<Picture>) {
        let _ = self.small[kind as usize].set(small.clone());
    }

    /// What tells it apart from others that are used for this, with no side longer than `most`.
    pub(super) fn sum(&self, kind: Kind, most: u32) -> Result<Sum, String> {
        let whole = self.size.0.max(self.size.1) <= most;
        if let Some(known) = self.sums[kind as usize].get().filter(|_| whole) {
            return Ok(*known);
        }
        let name: Option<&[u8]> = match &self.from {
            From::Pixels => None,
            From::File(file) => Some(file),
            From::Drawn(name, _) => Some(name),
        };
        let sum = match name {
            // No picture is so high, so this is never the sum of one.
            Some(name) if !whole => Sum::of(most, u32::MAX, kind, name),
            Some(name) => Sum::of(self.size.0, self.size.1, kind, name),
            None => sum_of(&self.pixels()?.within(most, kind), kind),
        };
        if whole {
            let _ = self.sums[kind as usize].set(sum);
        }
        Ok(sum)
    }
}

/// What tells a picture that is used for this apart from others.
pub(super) fn sum_of(picture: &Picture, kind: Kind) -> Sum {
    Sum::of(picture.width, picture.height, kind, &picture.rgba)
}

type Slot = Arc<OnceLock<Result<Arc<PictureFile>, String>>>;

/// The file that a picture is from, and what is known of it. The last one that was asked for is at the
/// end.
static SHARED: Mutex<Vec<(Weak<[u8]>, Slot)>> = Mutex::new(Vec::new());

/// Opens the file of a picture, unless another model with the same one was just made ready.
pub(super) fn decoded(file: &Arc<[u8]>) -> Result<Arc<PictureFile>, String> {
    let fresh = || Ok(Arc::new(PictureFile::open(file)?));
    if Arc::strong_count(file) < 2 {
        return fresh();
    }
    let slot = {
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        shared.retain(|(of, _)| of.strong_count() > 0);
        let same = |(of, _): &(Weak<[u8]>, Slot)| std::ptr::addr_eq(of.as_ptr(), Arc::as_ptr(file));
        let known = shared.iter().position(same).map(|at| shared.remove(at));
        let known = known.unwrap_or_else(|| (Arc::downgrade(file), Slot::default()));
        let slot = known.1.clone();
        shared.push(known);
        slot
    };
    let picture = slot.get_or_init(fresh).clone();
    forget(
        &mut SHARED.lock().unwrap_or_else(PoisonError::into_inner),
        KEPT,
    );
    picture
}

/// Forgets those that nobody asked for the longest, until the others take no more than `most` bytes.
fn forget(shared: &mut Vec<(Weak<[u8]>, Slot)>, most: usize) {
    let bytes = |slot: &Slot| match slot.get() {
        Some(Ok(picture)) => picture.bytes(),
        _ => 0,
    };
    let mut all: usize = shared.iter().map(|(_, slot)| bytes(slot)).sum();
    let mut old = 0;
    while all > most && old + 1 < shared.len() {
        all -= bytes(&shared[old].1);
        old += 1;
    }
    shared.drain(..old);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_only_drawn_for_its_pixels() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let count = Arc::new(AtomicU32::new(0));
        let drawn = |name: &[u8]| {
            let count = count.clone();
            PictureFile::drawn(name, (2, 1), move || {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(Picture::new((2, 1, vec![7; 8])))
            })
        };
        let (one, same, other) = (drawn(b"one"), drawn(b"one"), drawn(b"other"));
        assert_eq!(one.sum(Kind::Color, 9), same.sum(Kind::Color, 9));
        assert_ne!(one.sum(Kind::Color, 9), other.sum(Kind::Color, 9));
        let small = Arc::new(Picture::new((1, 1, vec![9; 4])));
        same.know(Kind::Color, &small);
        assert_eq!(same.few(Kind::Color).unwrap(), &*small);
        assert_eq!((one.size(), count.load(Ordering::Relaxed)), ((2, 1), 0));
        for _ in 0..2 {
            assert_eq!(one.pixels().unwrap().rgba, [7; 8]);
        }
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_shared_file_is_decoded_once() {
        let picture = |shade: u8| {
            let png = mediaio::export_rgba_png_bytes(1, 1, &[shade, 0, 0, 255]);
            Arc::<[u8]>::from(png.unwrap())
        };
        let (red, dark) = (picture(255), picture(9));
        let other = red.clone();
        let first = decoded(&red).unwrap();
        assert_eq!((first.size(), first.bytes()), ((1, 1), 0));
        assert_eq!(first.pixels().unwrap().rgba, [255, 0, 0, 255]);
        assert_eq!(first.bytes(), 4);
        assert!(Arc::ptr_eq(&first, &decoded(&other).unwrap()));
        let alone = decoded(&dark).unwrap();
        assert!(!Arc::ptr_eq(&alone, &decoded(&dark).unwrap()));
        assert_ne!(first.sum(Kind::Color, 9), alone.sum(Kind::Color, 9));
        let slot = |shade| {
            let file = picture(shade);
            let slot = Slot::default();
            let made = PictureFile::from(decode_picture(&file).unwrap());
            slot.set(Ok(Arc::new(made))).unwrap();
            (Arc::downgrade(&file), slot)
        };
        let mut many: Vec<_> = (0..5).map(slot).collect();
        forget(&mut many, 12);
        let left = many.iter().map(|(_, slot)| slot.get().unwrap());
        let left: Vec<u8> = left
            .map(|one| one.as_ref().unwrap().pixels().unwrap().rgba[0])
            .collect();
        assert_eq!(left, [2, 3, 4], "the last ones, with four bytes each");
        forget(&mut many, 0);
        assert_eq!(many.len(), 1);
        let broken = Arc::<[u8]>::from(*b"no picture");
        let _second = broken.clone();
        assert!(decoded(&broken).is_err());
    }
}
