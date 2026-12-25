//! Finished pictures on the disk, so that the next start has them at once.
//!
//! They are in the project's own folder for such things, and never in Git. Everything here can be
//! deleted at any time. A picture is named by the check sum of what it shows, so one that is
//! found is never outdated. Another file knows the check sums of files that did not change.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use asset_db::catalog::FOLDER;
use mediaio::image::{Image, SampleFormat};
use mediaio::limits::DecodeLimits;
use mediaio::png::{decode_png, export_rgba_png_bytes};

use crate::pictures::Sum;
use crate::shrink::Small;

/// Raised whenever pictures are drawn in another way.
const VERSION: u32 = 1;
/// Bytes of all pictures together.
const ROOM: u64 = 256 * 1024 * 1024;
/// How many files to know the check sum of.
const KNOWN: usize = 100_000;
/// A picture that was used is noted once in this time, because that is another write.
const FRESH: Duration = Duration::from_secs(24 * 3600);

#[derive(Default)]
struct State {
    /// Check sums by path, with the stamp of the file they were made from.
    sums: HashMap<String, (u64, Sum)>,
    log: Option<File>,
    /// Of all pictures.
    bytes: u64,
}

pub struct Shelf {
    folder: PathBuf,
    room: u64,
    /// `None` until the first use, which looks at the folder.
    state: Mutex<Option<State>>,
}

impl Shelf {
    /// For the project folder `root`. Nothing is read or written yet.
    pub fn new(root: &Path) -> Self {
        Self {
            folder: root.join(FOLDER).join("previews"),
            room: ROOM,
            state: Mutex::new(None),
        }
    }

    fn file(&self, sum: &Sum, edge: u16) -> PathBuf {
        self.folder
            .join(format!("{VERSION}-{}-{edge}.png", hex(sum)))
    }

    fn sums(&self) -> PathBuf {
        self.folder.join(format!("{VERSION}-sums.txt"))
    }

    /// Runs `work` with what is known, after reading that for the first time.
    fn with<T>(&self, work: impl FnOnce(&mut State) -> T) -> T {
        let mut state: MutexGuard<'_, Option<State>> =
            self.state.lock().unwrap_or_else(PoisonError::into_inner);
        work(state.get_or_insert_with(|| self.open()))
    }

    fn open(&self) -> State {
        let mut state = State::default();
        let mut lines = 0;
        if let Ok(text) = fs::read(self.sums()) {
            for line in String::from_utf8_lossy(&text).lines() {
                lines += 1;
                // The last line may be half of one.
                if let Some((path, known)) = read_line(line) {
                    state.sums.insert(path, known);
                }
            }
        }
        if lines > KNOWN || lines > 2 * state.sums.len() + 1000 {
            // Without what changed since, and without everything if it is too much.
            if state.sums.len() > KNOWN {
                state.sums.clear();
            }
            let known = state.sums.iter();
            let text: String = known
                .map(|(path, (stamp, sum))| line(path, *stamp, sum))
                .collect();
            let _ = write(&self.sums(), text.as_bytes());
        }
        // From an older version, or half written by a program that ended.
        let ours = format!("{VERSION}-");
        for (path, size, _) in self.files() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !name.starts_with(&ours) {
                let _ = fs::remove_file(&path);
            } else if name.ends_with(".png") {
                state.bytes += size;
            }
        }
        state
    }

    /// Everything but the note for Git, with size and time.
    fn files(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let files = entries.filter_map(|entry| {
            let about = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            let note = entry.file_name() == ".gitignore";
            let changed = about.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            (!note).then(|| (entry.path(), about.len(), changed))
        });
        files.collect()
    }

    /// The check sum of a file that did not change since [`Self::learn`].
    pub fn sum(&self, path: &str, stamp: u64) -> Option<Sum> {
        self.with(|state| {
            let (known, sum) = state.sums.get(path)?;
            (*known == stamp).then_some(*sum)
        })
    }

    pub fn learn(&self, path: &str, stamp: u64, sum: &Sum) {
        self.with(|state| {
            let known = (stamp, *sum);
            if state.sums.insert(path.to_owned(), known) == Some(known) || path.contains('\n') {
                return;
            }
            if state.log.is_none() && self.prepare().is_ok() {
                let mut log = OpenOptions::new();
                state.log = log.create(true).append(true).open(self.sums()).ok();
            }
            if let Some(log) = &mut state.log {
                // Without it, the next start has to read that file again.
                let _ = log.write_all(line(path, stamp, sum).as_bytes());
            }
        });
    }

    pub fn get(&self, sum: &Sum, edge: u16) -> Option<Small> {
        let path = self.file(sum, edge);
        let bytes = fs::read(&path).ok()?;
        let limits = DecodeLimits {
            max_width: u32::from(edge),
            max_height: u32::from(edge),
            ..DecodeLimits::standard_4k()
        };
        let image = decode_png(&bytes, &limits).ok();
        let ours = |it: &Image| it.channels == 4 && it.sample == SampleFormat::U8;
        let Some(image) = image.filter(ours) else {
            // Damaged. The next one takes its place.
            let _ = fs::remove_file(&path);
            return None;
        };
        let size = [image.width as usize, image.height as usize];
        let rgba = image.data;
        let old =
            |file: &File| Some(file.metadata().ok()?.modified().ok()?.elapsed().ok()? > FRESH);
        if let Ok(file) = OpenOptions::new().append(true).open(&path)
            && old(&file) == Some(true)
        {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(Small { size, rgba })
    }

    /// Keeps a picture. A full disk only means that it has to be made again.
    pub fn put(&self, sum: &Sum, edge: u16, small: &Small) {
        let [width, height] = small.size.map(|side| side as u32);
        let Ok(png) = export_rgba_png_bytes(width, height, &small.rgba) else {
            return;
        };
        // Counts what is there already, before there is more.
        self.with(|_| ());
        let path = self.file(sum, edge);
        let before = path.metadata().map_or(0, |it| it.len());
        if self.prepare().is_err() || write(&path, &png).is_err() {
            return;
        }
        self.with(|state| {
            state.bytes = (state.bytes + png.len() as u64).saturating_sub(before);
            if state.bytes > self.room {
                self.make_room(state);
            }
        });
    }

    /// Down to three quarters, so that this does not happen for every new picture. What was not
    /// used for the longest time goes first.
    fn make_room(&self, state: &mut State) {
        let mut files = self.files();
        files.retain(|(path, ..)| path.extension().is_some_and(|ending| ending == "png"));
        files.sort_by_key(|(_, _, changed)| *changed);
        state.bytes = files.iter().map(|(_, size, _)| size).sum();
        for (path, size, _) in files {
            if state.bytes <= self.room / 4 * 3 {
                break;
            }
            if fs::remove_file(path).is_ok() {
                state.bytes -= size;
            }
        }
    }

    fn prepare(&self) -> std::io::Result<()> {
        let note = self.folder.join(".gitignore");
        if note.is_file() {
            return Ok(());
        }
        fs::create_dir_all(&self.folder)?;
        fs::write(note, "*\n")
    }
}

/// Whoever reads it sees all of it or nothing.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let new = path.with_file_name(format!("new-{}-{number}", std::process::id()));
    let done = fs::write(&new, bytes).and_then(|()| fs::rename(&new, path));
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

fn line(path: &str, stamp: u64, sum: &Sum) -> String {
    format!("{stamp:016x} {} {path}\n", hex(sum))
}

fn read_line(line: &str) -> Option<(String, (u64, Sum))> {
    let mut parts = line.splitn(3, ' ');
    let stamp = u64::from_str_radix(parts.next()?, 16).ok()?;
    let sum = parts
        .next()
        .filter(|sum| sum.len() == 64 && sum.is_ascii())?;
    let mut bytes = [0; 32];
    for (at, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&sum[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some((parts.next()?.to_owned(), (stamp, bytes)))
}

fn hex(sum: &Sum) -> String {
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("shelf-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Something that does not get smaller in a PNG.
    fn picture(seed: u32) -> Small {
        let mut state = seed.wrapping_add(1);
        let rgba = (0..64 * 32 * 4).map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        });
        Small {
            size: [64, 32],
            rgba: rgba.collect(),
        }
    }

    #[test]
    fn the_next_start_knows_what_this_one_made() {
        let folder = Folder::new("next");
        let (sum, stamp) = ([7; 32], 99);
        let first = Shelf::new(&folder.0);
        assert!(first.get(&sum, 64).is_none() && first.sum("a b/c.png", stamp).is_none());
        // Looking leaves nothing behind.
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
        first.put(&sum, 64, &picture(1));
        first.learn("a b/c.png", stamp, &[1; 32]);
        first.learn("a b/c.png", stamp + 1, &sum);

        let next = Shelf::new(&folder.0);
        assert_eq!(next.get(&sum, 64), Some(picture(1)));
        assert_eq!(next.get(&sum, 128), None);
        assert_eq!(next.sum("a b/c.png", stamp + 1), Some(sum));
        assert_eq!(next.sum("a b/c.png", stamp), None, "it changed since");
        let note = fs::read_to_string(first.folder.join(".gitignore")).unwrap();
        assert_eq!(note, "*\n");
    }

    #[test]
    fn damage_and_old_versions_do_no_harm() {
        let folder = Folder::new("damage");
        let shelf = Shelf::new(&folder.0);
        shelf.put(&[1; 32], 64, &picture(1));
        shelf.learn("a", 5, &[1; 32]);
        fs::write(shelf.file(&[1; 32], 64), b"half a pict").unwrap();
        fs::write(shelf.folder.join("0-old-64.png"), b"old").unwrap();
        fs::write(shelf.folder.join("new-1-1"), b"left over").unwrap();
        let mut sums = fs::read(shelf.sums()).unwrap();
        sums.extend(b"\xff nonsense\n0000000000000005 0101");
        fs::write(shelf.sums(), sums).unwrap();

        let next = Shelf::new(&folder.0);
        assert_eq!(next.sum("a", 5), Some([1; 32]));
        assert_eq!(next.get(&[1; 32], 64), None);
        let mut left: Vec<_> = next.files().into_iter().map(|(path, ..)| path).collect();
        left.sort();
        assert_eq!(left, [next.sums()]);
        next.put(&[1; 32], 64, &picture(2));
        assert_eq!(next.get(&[1; 32], 64), Some(picture(2)));
    }

    #[test]
    fn it_takes_only_so_much_room_and_keeps_what_was_used_last() {
        let folder = Folder::new("room");
        let shelf = Shelf {
            room: 100_000,
            ..Shelf::new(&folder.0)
        };
        let hour = |n: u64| SystemTime::now() - Duration::from_secs(3600 * (1000 - n));
        for n in 0..40 {
            shelf.put(&[n; 32], 64, &picture(n.into()));
            let mut file = OpenOptions::new();
            let file = file.append(true).open(shelf.file(&[n; 32], 64)).unwrap();
            file.set_modified(hour(n.into())).unwrap();
            // Someone looks at the first one all the time, which makes it new.
            assert!(shelf.get(&[0; 32], 64).is_some(), "{n}");
            let all: u64 = shelf.files().iter().map(|(_, size, _)| size).sum();
            assert!(all <= 100_000, "{all} bytes");
            assert_eq!(shelf.with(|state| state.bytes), all);
        }
        assert!(shelf.get(&[39; 32], 64).is_some());
        assert!(shelf.get(&[1; 32], 64).is_none());
    }
}
