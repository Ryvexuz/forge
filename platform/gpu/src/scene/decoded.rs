//! Pictures of models and materials. Several models can come with the very same picture, such as all
//! pieces of a road, and that is only opened once.

use foundation::file_bytes::{FileBytes, WeakFileBytes};
use picture_blocks::{File, Kind, Sum};
use std::borrow::Cow;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use super::model::{Image, Ktx2, Picture, decode_picture, picture_size};

/// A JPEG file can have a small picture and notes of a camera before it says how large it is.
const START: usize = 64 << 10;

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
    File(FileBytes),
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
    pub fn open(file: &FileBytes) -> Result<Self, String> {
        Ok(Self {
            from: From::File(file.clone()),
            size: size_of(file)?,
            picture: OnceLock::new(),
            small: Default::default(),
            sums: Default::default(),
        })
    }

    /// The same with its pixels, for somebody who has the time now and not later.
    pub fn unpacked(file: &FileBytes) -> Result<Self, String> {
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
            From::File(file) => unpack(file),
            From::Drawn(_, draw) => draw(),
        });
        picture.as_ref().map_err(String::clone)
    }

    /// Unpacks its file once more, for somebody who has to wait with that and should not keep all the
    /// pixels meanwhile. `None` if it has no file.
    pub(super) fn later(
        &self,
        kind: Kind,
        most: u32,
    ) -> Option<impl FnOnce() -> Option<Picture> + Send + 'static> {
        let From::File(file) = &self.from else {
            return None;
        };
        let file = file.clone();
        Some(move || {
            let whole = unpack(&file).ok()?;
            Some(match whole.within(most, kind) {
                Cow::Owned(less) => less,
                Cow::Borrowed(_) => whole,
            })
        })
    }

    /// Its pixels, with no side longer than `most`, and without keeping those of a file.
    pub(super) fn fewer(&self, kind: Kind, most: u32) -> Option<Cow<'_, Picture>> {
        if !self.is_unpacked()
            && let Some(unpack) = self.later(kind, most)
        {
            return unpack().map(Cow::Owned);
        }
        Some(self.pixels().ok()?.within(most, kind))
    }

    /// The same, but without the pixels that somebody has unpacked from a file.
    #[must_use]
    pub fn packed(self: &Arc<Self>) -> Arc<Self> {
        match &self.from {
            From::File(file) if self.is_unpacked() => Arc::new(Self {
                from: From::File(file.clone()),
                size: self.size,
                picture: OnceLock::new(),
                small: self.small.clone(),
                sums: self.sums.clone(),
            }),
            _ => self.clone(),
        }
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
        let bytes;
        let name: Option<&[u8]> = match &self.from {
            From::Pixels => None,
            From::File(file) => {
                bytes = file.sum().map_err(unread)?;
                Some(&bytes)
            }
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

/// A picture that somebody has just now.
enum Known {
    Pixels(Weak<PictureFile>),
    File(Weak<Ktx2>),
}

impl Known {
    fn of(image: &Image) -> Self {
        match image {
            Image::Pixels(picture) => Self::Pixels(Arc::downgrade(picture)),
            Image::File(image) => Self::File(Arc::downgrade(image)),
        }
    }

    fn there(&self) -> Option<Image> {
        match self {
            Self::Pixels(picture) => picture.upgrade().map(Image::Pixels),
            Self::File(image) => image.upgrade().map(Image::File),
        }
    }
}

/// Which file each of them is from.
static OPENED: Mutex<Vec<(WeakFileBytes, Known)>> = Mutex::new(Vec::new());

/// Opens the file of a picture, unless somebody has it open. What is known of it, and its pixels if
/// they are needed, go when nobody uses it any more.
pub(super) fn opened(file: &FileBytes) -> Result<Image, String> {
    let known = || {
        let mut all = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(of, _)| of.is_there());
        all
    };
    let find = |all: &[(WeakFileBytes, Known)]| {
        let mut same = all.iter().filter(|(of, _)| of.is(file));
        same.find_map(|(_, known)| known.there())
    };
    if let Some(there) = find(&known()) {
        return Ok(there);
    }
    let start = file.start(12).map_err(unread)?;
    let new = if File::is_one(&start) {
        let (file, small) = (File::open(file.clone())?, OnceLock::new());
        Image::File(Arc::new(Ktx2 { file, small }))
    } else {
        Image::Pixels(Arc::new(PictureFile::open(file)?))
    };
    let mut all = known();
    // Another thread may have been faster.
    if let Some(there) = find(&all) {
        return Ok(there);
    }
    all.retain(|(of, _)| !of.is(file));
    all.push((file.downgrade(), Known::of(&new)));
    Ok(new)
}

fn unread(error: std::io::Error) -> String {
    format!("cannot be read: {error}")
}

/// Reads no more of a file than its first bytes, unless its size is further back.
fn size_of(file: &FileBytes) -> Result<(u32, u32), String> {
    let start = file.start(START).map_err(unread)?;
    if File::is_one(&start) {
        return Ok(File::open(file.clone())?.size());
    }
    match picture_size(&start) {
        Err(_) if start.len() < file.len() => picture_size(&file.read().map_err(unread)?),
        known => known,
    }
}

fn unpack(file: &FileBytes) -> Result<Picture, String> {
    decode_picture(&file.read().map_err(unread)?)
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
    fn a_shared_file_is_unpacked_once() {
        let picture = |shade: u8| {
            let png = mediaio::export_rgba_png_bytes(1, 1, &[shade, 0, 0, 255]);
            FileBytes::from(png.unwrap())
        };
        let open = |file: &FileBytes| match opened(file) {
            Ok(Image::Pixels(picture)) => picture,
            other => panic!("{other:?}"),
        };
        let (red, dark) = (picture(255), picture(9));
        let first = open(&red);
        assert_eq!((first.size(), first.is_unpacked()), ((1, 1), false));
        let other = open(&red.clone());
        assert!(Arc::ptr_eq(&first, &other));
        assert_eq!(first.pixels().unwrap().rgba, [255, 0, 0, 255]);
        assert!(other.is_unpacked());
        assert!(!Arc::ptr_eq(&first, &open(&dark)));
        let sums = [&red, &dark, &red].map(|file| open(file).sum(Kind::Color, 9).unwrap());
        assert_ne!(sums[0], sums[1]);
        assert_eq!(sums[0], sums[2]);
        // The file stays, and the pixels go with those who used them.
        drop((first, other));
        assert!(!open(&red).is_unpacked());
        let later = open(&red).later(Kind::Color, 9).unwrap();
        assert_eq!(later().unwrap().rgba, [255, 0, 0, 255]);
        for broken in [b"no picture".to_vec(), Vec::new()] {
            assert!(opened(&broken.into()).is_err());
        }
    }

    #[test]
    fn the_size_of_a_picture_can_be_far_back_in_its_file() {
        use mediaio::image::{ColorTag, Image, SampleFormat};
        use mediaio::jpeg::{ChromaSubsampling, JpegEncodeOptions, encode_jpeg};
        let texels = vec![90; 5 * 3 * 3];
        let image = Image::new(5, 3, 3, SampleFormat::U8, ColorTag::Srgb, texels).unwrap();
        let how = JpegEncodeOptions {
            quality: 90,
            subsampling: ChromaSubsampling::Yuv444,
        };
        let jpeg = encode_jpeg(&image, how).unwrap();
        let notes = [&[0xff, 0xe1, 0xff, 0xff][..], &[7; 0xffff - 2]].concat();
        let file = [&jpeg[..2], &notes, &notes, &jpeg[2..]].concat();
        let picture = PictureFile::open(&file.into()).unwrap();
        assert_eq!(picture.size(), (5, 3));
        assert_eq!(picture.pixels().unwrap().rgba.len(), 5 * 3 * 4);
    }
}
