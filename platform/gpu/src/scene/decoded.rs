//! Pictures of models once they are decoded. Several models can come with the very same picture, such
//! as all pieces of a road, and that is decoded once.

use picture_blocks::{Kind, Sum};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use super::model::{Picture, decode_picture};

/// Bytes of pictures that are kept for the next model that has them. A long wall or road is many
/// models with a dozen pictures at most.
const KEPT: usize = 128 << 20;

/// A picture that knows what it is told apart by.
#[derive(Debug)]
pub(super) struct Decoded {
    picture: Picture,
    /// For each [`Kind`].
    sums: [OnceLock<Sum>; 5],
}

impl std::ops::Deref for Decoded {
    type Target = Picture;

    fn deref(&self) -> &Picture {
        &self.picture
    }
}

impl Decoded {
    pub fn new(picture: Picture) -> Self {
        Self {
            picture,
            sums: Default::default(),
        }
    }

    /// See [`sum_of`].
    pub fn sum(&self, kind: Kind) -> Sum {
        *self.sums[kind as usize].get_or_init(|| sum_of(&self.picture, kind))
    }
}

/// What tells a picture that is used for this apart from others.
pub(super) fn sum_of(picture: &Picture, kind: Kind) -> Sum {
    Sum::of(picture.width, picture.height, kind, &picture.rgba)
}

type Slot = Arc<OnceLock<Result<Arc<Decoded>, String>>>;

/// The file that a picture is from, and what became of it. The last one that was asked for is at the
/// end.
static SHARED: Mutex<Vec<(Weak<[u8]>, Slot)>> = Mutex::new(Vec::new());

/// Decodes the file of a picture, unless another model with the same one was just made ready.
pub(super) fn decoded(file: &Arc<[u8]>) -> Result<Arc<Decoded>, String> {
    let fresh = || Ok(Arc::new(Decoded::new(decode_picture(file)?)));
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
        Some(Ok(picture)) => picture.rgba.len(),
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
    fn a_shared_file_is_decoded_once() {
        let picture = |shade: u8| {
            let png = mediaio::export_rgba_png_bytes(1, 1, &[shade, 0, 0, 255]);
            Arc::<[u8]>::from(png.unwrap())
        };
        let (red, dark) = (picture(255), picture(9));
        let other = red.clone();
        let first = decoded(&red).unwrap();
        assert_eq!(first.rgba, [255, 0, 0, 255]);
        assert!(Arc::ptr_eq(&first, &decoded(&other).unwrap()));
        let alone = decoded(&dark).unwrap();
        assert!(!Arc::ptr_eq(&alone, &decoded(&dark).unwrap()));
        assert_ne!(first.sum(Kind::Color), alone.sum(Kind::Color));
        let slot = |shade| {
            let file = picture(shade);
            let slot = Slot::default();
            let made = Decoded::new(decode_picture(&file).unwrap());
            slot.set(Ok(Arc::new(made))).unwrap();
            (Arc::downgrade(&file), slot)
        };
        let mut many: Vec<_> = (0..5).map(slot).collect();
        forget(&mut many, 12);
        let left = many.iter().map(|(_, slot)| slot.get().unwrap());
        let left: Vec<u8> = left.map(|one| one.as_ref().unwrap().rgba[0]).collect();
        assert_eq!(left, [2, 3, 4], "the last ones, with four bytes each");
        forget(&mut many, 0);
        assert_eq!(many.len(), 1);
        let broken = Arc::<[u8]>::from(*b"no picture");
        let _second = broken.clone();
        assert!(decoded(&broken).is_err());
    }
}
