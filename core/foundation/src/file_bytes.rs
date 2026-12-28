//! The bytes of a file, for many who may need them at different times.
//!
//! A level can have hundreds of pictures, and each can be on dozens of models. What everybody
//! holds on to is a [`FileBytes`]: a note of where the bytes are, that costs nothing to copy. The
//! bytes themselves are in memory only while somebody reads them, and those who read them at the
//! same time share them.

use std::borrow::Cow;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::SystemTime;

use crate::file_id::FileId;

/// The bytes of a file or of a part of one, in memory or on the disk.
///
/// One on the disk is only good for as long as nobody changes the file. If somebody does, reading
/// it fails.
#[derive(Clone)]
pub struct FileBytes(Arc<Inner>);

/// See [`FileBytes::downgrade`].
#[derive(Clone, Debug, Default)]
pub struct WeakFileBytes(Weak<Inner>);

impl WeakFileBytes {
    /// Whether anybody still has a copy.
    #[must_use]
    pub fn is_there(&self) -> bool {
        self.0.strong_count() > 0
    }

    #[must_use]
    pub fn is(&self, other: &FileBytes) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&other.0))
    }
}

struct Inner {
    place: Place,
    len: usize,
    sum: OnceLock<[u8; 16]>,
}

enum Place {
    Memory(Arc<Vec<u8>>),
    Disk {
        file: Arc<OnDisk>,
        start: u64,
        /// For those who read it at the same time.
        last: Mutex<Weak<Vec<u8>>>,
    },
}

struct OnDisk {
    path: PathBuf,
    stamp: Stamp,
}

/// What changes with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    written: Option<SystemTime>,
    /// Not everywhere there is one.
    id: Option<FileId>,
}

impl Stamp {
    fn of(file: &File) -> io::Result<Self> {
        let about = file.metadata()?;
        Ok(Self {
            len: about.len(),
            written: about.modified().ok(),
            id: FileId::from_file(file).ok(),
        })
    }
}

impl OnDisk {
    fn read(&self, start: u64, len: usize) -> io::Result<Vec<u8>> {
        let changed = || io::Error::other("the file has changed since it was opened");
        let mut file = File::open(&self.path)?;
        if Stamp::of(&file)? != self.stamp {
            return Err(changed());
        }
        file.seek(SeekFrom::Start(start))?;
        let mut out = Vec::with_capacity(len);
        (&mut file).take(len as u64).read_to_end(&mut out)?;
        // Somebody may have written to it in the meantime.
        if out.len() != len || Stamp::of(&file)? != self.stamp {
            return Err(changed());
        }
        Ok(out)
    }
}

impl From<Vec<u8>> for FileBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Arc::new(bytes).into()
    }
}

impl From<Arc<Vec<u8>>> for FileBytes {
    fn from(bytes: Arc<Vec<u8>>) -> Self {
        Self::new(bytes.len(), Place::Memory(bytes))
    }
}

impl From<&[u8]> for FileBytes {
    fn from(bytes: &[u8]) -> Self {
        bytes.to_vec().into()
    }
}

impl FileBytes {
    fn new(len: usize, place: Place) -> Self {
        Self(Arc::new(Inner {
            place,
            len,
            sum: OnceLock::new(),
        }))
    }

    /// Reads a file with no more than `most` bytes, and returns where it is together with what is
    /// in it, for somebody who looks at that once and lets go of it.
    pub fn open(path: &Path, most: u64) -> io::Result<(Self, Arc<Vec<u8>>)> {
        let mut file = File::open(path)?;
        let stamp = Stamp::of(&file)?;
        let mut bytes = Vec::with_capacity(stamp.len.min(most) as usize);
        (&mut file)
            .take(most.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > most {
            return Err(io::Error::other(format!("it is larger than {most} bytes")));
        }
        if bytes.len() as u64 != stamp.len || Stamp::of(&file)? != stamp {
            return Err(io::Error::other("it changed while it was being read"));
        }
        let bytes = Arc::new(bytes);
        let file = OnDisk {
            path: path.to_owned(),
            stamp,
        };
        let new = Self::on_disk(Arc::new(file), 0, &bytes);
        Ok((new, bytes))
    }

    /// `bytes` are those that are there.
    fn on_disk(file: Arc<OnDisk>, start: u64, bytes: &Arc<Vec<u8>>) -> Self {
        let last = Mutex::new(Arc::downgrade(bytes));
        let new = Self::new(bytes.len(), Place::Disk { file, start, last });
        let _ = new.0.sum.set(sum(bytes));
        new
    }

    /// A part of it, such as a picture inside a model. `whole` are the bytes of all of it, which
    /// the one who looks for the part has. `None` if it has no such part.
    #[must_use]
    pub fn part(&self, whole: &[u8], range: Range<usize>) -> Option<Self> {
        let bytes = Arc::new(whole.get(range.clone())?.to_vec());
        Some(match &self.0.place {
            Place::Memory(_) => bytes.into(),
            Place::Disk { file, start, .. } => {
                Self::on_disk(file.clone(), start + range.start as u64, &bytes)
            }
        })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many bytes stay in memory because of this.
    #[must_use]
    pub fn held(&self) -> usize {
        match &self.0.place {
            Place::Memory(bytes) => bytes.len(),
            Place::Disk { .. } => 0,
        }
    }

    /// All of it.
    pub fn read(&self) -> io::Result<Arc<Vec<u8>>> {
        match &self.0.place {
            Place::Memory(bytes) => Ok(bytes.clone()),
            Place::Disk { file, start, last } => {
                let known = || last.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(bytes) = known().upgrade() {
                    return Ok(bytes);
                }
                // Without the lock: two may read it, but nobody waits for the disk of another.
                let bytes = Arc::new(file.read(*start, self.len())?);
                *known() = Arc::downgrade(&bytes);
                Ok(bytes)
            }
        }
    }

    /// Its first bytes, no more than `most`.
    pub fn start(&self, most: usize) -> io::Result<Cow<'_, [u8]>> {
        self.read_part(0..most.min(self.len()))
    }

    /// Only these bytes of it, without reading the others.
    pub fn read_part(&self, range: Range<usize>) -> io::Result<Cow<'_, [u8]>> {
        if range.start > range.end || range.end > self.len() {
            let error = format!("{range:?} of a file with {} bytes", self.len());
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, error));
        }
        match &self.0.place {
            Place::Memory(bytes) => Ok(Cow::Borrowed(&bytes[range])),
            Place::Disk { file, start, .. } => {
                let part = file.read(start + range.start as u64, range.len())?;
                Ok(Cow::Owned(part))
            }
        }
    }

    /// Tells it apart from others. This is quick, and no protection against somebody who looks for
    /// two files with the same one.
    pub fn sum(&self) -> io::Result<[u8; 16]> {
        if let Some(known) = self.0.sum.get() {
            return Ok(*known);
        }
        let new = sum(&self.read()?);
        Ok(*self.0.sum.get_or_init(|| new))
    }

    /// Whether the file is still as it was. What is in memory always is.
    #[must_use]
    pub fn is_current(&self) -> bool {
        match &self.0.place {
            Place::Memory(_) => true,
            Place::Disk { file, .. } => {
                let now = File::open(&file.path).and_then(|file| Stamp::of(&file));
                now.is_ok_and(|now| now == file.stamp)
            }
        }
    }

    /// A number that all copies of one have in common, and no other one at the same time.
    #[must_use]
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }

    /// How many copies there are of it.
    #[must_use]
    pub fn copies(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// A note of it for somebody who does not need it to stay.
    #[must_use]
    pub fn downgrade(&self) -> WeakFileBytes {
        WeakFileBytes(Arc::downgrade(&self.0))
    }

    /// Whether both are copies of one.
    #[must_use]
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl PartialEq for FileBytes {
    fn eq(&self, other: &Self) -> bool {
        self.is(other)
            || self.len() == other.len()
                && matches!((self.sum(), other.sum()), (Ok(a), Ok(b)) if a == b)
    }
}

impl Eq for FileBytes {}

impl fmt::Debug for FileBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0.place {
            Place::Memory(_) => write!(f, "FileBytes({} in memory)", self.len()),
            Place::Disk { file, .. } => {
                write!(f, "FileBytes({} in {})", self.len(), file.path.display())
            }
        }
    }
}

/// See [`crate::hash::sum128`].
fn sum(bytes: &[u8]) -> [u8; 16] {
    let [a, b] = crate::hash::sum128(bytes, [0; 2]).map(u64::to_le_bytes);
    std::array::from_fn(|i| if i < 8 { a[i] } else { b[i - 8] })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("file-bytes-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, bytes: &[u8]) -> PathBuf {
            let path = self.0.join("file");
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn what_is_on_the_disk_is_in_memory_only_while_somebody_reads_it() {
        let folder = Folder::new("reads");
        let path = folder.file(b"one two three");
        let (file, bytes) = FileBytes::open(&path, 100).unwrap();
        assert_eq!((file.len(), file.held()), (13, 0));
        assert!(Arc::ptr_eq(&bytes, &file.clone().read().unwrap()));
        let gone = Arc::downgrade(&bytes);
        drop(bytes);
        assert_eq!(gone.strong_count(), 0);
        let again = file.read().unwrap();
        assert_eq!(**again, *b"one two three");
        assert!(Arc::ptr_eq(&again, &file.read().unwrap()), "both share it");
        assert_eq!(*file.start(3).unwrap(), *b"one");
        assert_eq!(*file.start(50).unwrap(), *b"one two three");
        for file in [&file, &FileBytes::from(b"one two three".to_vec())] {
            assert_eq!(*file.read_part(4..7).unwrap(), *b"two");
            assert_eq!(*file.read_part(13..13).unwrap(), *b"");
            assert!(file.read_part(8..14).is_err());
        }
        assert!(FileBytes::open(&path, 12).is_err(), "it is too large");
    }

    #[test]
    fn a_part_is_read_without_the_rest() {
        let folder = Folder::new("part");
        let path = folder.file(b"one two three");
        let (file, whole) = FileBytes::open(&path, 100).unwrap();
        let two = file.part(&whole, 4..7).unwrap();
        let inside = two.part(b"two", 1..3).unwrap();
        drop(whole);
        assert_eq!(**two.read().unwrap(), *b"two");
        assert_eq!(**inside.read().unwrap(), *b"wo");
        assert_eq!(two.held(), 0);
        let here = FileBytes::from(b"two".to_vec());
        assert_eq!(two, here, "it does not matter where they are");
        assert_ne!(two, FileBytes::from(b"owt".to_vec()));
        assert!(file.part(b"one two three", 4..14).is_none());
        assert_eq!(*here.part(b"two", 0..1).unwrap().read().unwrap(), b"t");
    }

    #[test]
    fn a_file_that_has_changed_is_not_read() {
        let folder = Folder::new("changed");
        let path = folder.file(b"before");
        let (file, _) = FileBytes::open(&path, 100).unwrap();
        assert!(file.is_current());
        // Another one in its place with the same length, as editors save.
        let new = folder.0.join("new");
        std::fs::write(&new, b"behind").unwrap();
        std::fs::rename(&new, &path).unwrap();
        assert!(file.read().is_err());
        assert!(file.start(2).is_err());
        let (new, _) = FileBytes::open(&path, 100).unwrap();
        assert_ne!(file, new);
        std::fs::write(&path, b"longer than it was").unwrap();
        assert!(new.read().is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(new.read().is_err());
        assert!(new.sum().is_ok(), "that is known");
        assert!(!new.is_current());
        assert_eq!(new.id(), new.clone().id());
        assert_ne!(new.id(), file.id());
    }
}
