use super::*;
use crate::pack::pack;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("blocks-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn picture(shade: u8) -> Vec<u8> {
    (0..64 * 64_usize)
        .flat_map(|at| [shade, (at % 64) as u8 * 4, (at / 64) as u8 * 4, 255])
        .collect()
}

fn store(folder: &Folder) -> Arc<Store> {
    Arc::new(Store::new([folder.0.clone()]))
}

#[test]
fn a_picture_is_there_again_for_the_next_one_who_asks() {
    let folder = Folder::new("again");
    for kind in [Kind::Color, Kind::Numbers, Kind::Single, Kind::Relief] {
        let rgba = picture(40);
        let sum = Sum::of(64, 64, kind, &rgba);
        assert_eq!(store(&folder).get(sum), None);
        let packed = pack(64, 64, &rgba, kind, Care::Quick);
        store(&folder).put(sum, &packed).unwrap();
        assert_eq!(store(&folder).get(sum), Some(packed));
    }
    assert_eq!(
        fs::read_to_string(folder.0.join(".gitignore")).unwrap(),
        "*\n"
    );
    assert_eq!(files(&folder.0).len(), 4, "nothing half written stays");
}

#[test]
fn another_size_use_or_pixel_is_another_picture() {
    let rgba = picture(40);
    let sum = Sum::of(64, 64, Kind::Color, &rgba);
    assert_eq!(sum, Sum::of(64, 64, Kind::Color, &rgba));
    assert_ne!(sum, Sum::of(32, 128, Kind::Color, &rgba));
    assert_ne!(sum, Sum::of(64, 64, Kind::Numbers, &rgba));
    let mut other = rgba.clone();
    other[9000] ^= 1;
    assert_ne!(sum, Sum::of(64, 64, Kind::Color, &other));
}

#[test]
fn the_next_start_has_a_better_one() {
    let folder = Folder::new("better");
    let store = store(&folder);
    let mut chance = 5_u32;
    let rgba: Vec<u8> = (0..128 * 128)
        .flat_map(|at| {
            chance = chance.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = (chance >> 27) as u8;
            [
                (at % 128) as u8 + grain,
                (at / 128) as u8 * 2 / 3 + grain / 2,
                90,
                255,
            ]
        })
        .collect();
    let sum = Sum::of(128, 128, Kind::Color, &rgba);
    let first = store.picture(sum, (128, 128), &rgba, Kind::Color);
    assert!(!first.good);
    store.finish();
    let second = store.picture(sum, (128, 128), &rgba, Kind::Color);
    assert!(second.good);
    let lost = |packed: &Packed| {
        let mut out = 0.0;
        for (at, block) in packed.levels[0].as_chunks::<16>().0.iter().enumerate() {
            let [left, top] = [at % 32 * 4, at / 32 * 4];
            for (i, got) in crate::read::Blocks::Bc7.read(block).into_iter().enumerate() {
                let want = &rgba[((top + i / 4) * 128 + left + i % 4) * 4..][..4];
                let off = got.iter().zip(want).map(|(a, b)| a * 255.0 - f32::from(*b));
                out += off.map(|v| v * v).sum::<f32>();
            }
        }
        out
    };
    let (quick, good) = (lost(&first), lost(&second));
    assert!(good < quick * 0.95, "{good} {quick}");
    // What cannot be any better is done at once.
    let sum = Sum::of(128, 128, Kind::Relief, &rgba);
    assert!(store.picture(sum, (128, 128), &rgba, Kind::Relief).good);
}

#[test]
fn damaged_files_count_as_missing_and_go() {
    let folder = Folder::new("damaged");
    let store = store(&folder);
    let rgba = picture(1);
    let sum = Sum::of(64, 64, Kind::Color, &rgba);
    let packed = pack(64, 64, &rgba, Kind::Color, Care::Quick);
    let path = folder.0.join(name(sum));
    store.put(sum, &packed).unwrap();
    let whole = fs::read(&path).unwrap();
    let mut flipped = whole.clone();
    flipped[HEAD + 700] ^= 4;
    let mut huge = whole.clone();
    huge[12..20].fill(0xff);
    let mut older = whole.clone();
    older[4] = 0;
    for wrong in [&whole[..whole.len() - 1], &flipped, &huge, &older, &[]] {
        fs::write(&path, wrong).unwrap();
        assert_eq!(store.get(sum), None);
        assert!(!path.exists());
    }
    store.put(sum, &packed).unwrap();
    assert_eq!(store.get(sum), Some(packed));
}

#[test]
fn what_was_not_used_for_the_longest_time_makes_room() {
    let folder = Folder::new("room");
    let packed = pack(64, 64, &picture(0), Kind::Color, Care::Quick);
    let size = (HEAD + packed.bytes()) as u64;
    let store = Arc::new(Store {
        room: size * 4,
        ..Store::new([folder.0.clone()])
    });
    let sums: Vec<Sum> = (0..5).map(|i| Sum::of(64, 64, Kind::Color, &[i])).collect();
    let hour = Duration::from_secs(3600);
    for (i, sum) in sums[..4].iter().enumerate() {
        store.put(*sum, &packed).unwrap();
        let file = OpenOptions::new()
            .append(true)
            .open(folder.0.join(name(*sum)));
        // Days ago, the first one longest.
        let used = SystemTime::now() - hour * (100 - 10 * i as u32);
        file.unwrap().set_modified(used).unwrap();
    }
    // Being read makes the oldest one the newest.
    assert!(store.get(sums[0]).is_some());
    store.finish();
    store.put(sums[4], &packed).unwrap();
    let left = sums.iter().map(|sum| folder.0.join(name(*sum)).exists());
    assert_eq!(left.collect::<Vec<_>>(), [true, false, false, true, true]);
    assert_eq!(*store.bytes.lock().unwrap(), Some(size * 3));
}

#[test]
fn a_folder_that_cannot_be_used_leaves_it_to_the_next_one() {
    let packed = pack(64, 64, &picture(0), Kind::Color, Care::Quick);
    let sum = Sum::of(64, 64, Kind::Color, &[]);
    let nowhere = Arc::new(Store::new([]));
    nowhere.put(sum, &packed).unwrap();
    assert_eq!(nowhere.get(sum), None);
    // A file is where the folder should be.
    let (folder, other) = (Folder::new("blocked"), Folder::new("spare"));
    fs::write(&folder.0, "").unwrap();
    let store = Arc::new(Store::new([folder.0.join("in it"), other.0.clone()]));
    assert_eq!(store.get(sum), None);
    assert!(
        !other.0.exists(),
        "nothing is written before there is a picture"
    );
    store.put(sum, &packed).unwrap();
    assert_eq!(store.get(sum), Some(packed));
    assert_eq!(files(&other.0).len(), 1);
    fs::remove_file(&folder.0).unwrap();
}

#[test]
fn whoever_loads_does_not_wait_for_the_disk() {
    let folder = Folder::new("busy");
    let store = store(&folder);
    let rgba = picture(7);
    let sum = Sum::of(64, 64, Kind::Color, &rgba);
    // Somebody writes, and does not come to an end.
    let busy = store.bytes.lock().unwrap();
    let packed = store.picture(sum, (64, 64), &rgba, Kind::Color);
    let other = Sum::of(64, 64, Kind::Light, &rgba);
    store.keep(other, &packed);
    assert_eq!(files(&folder.0).len(), 0);
    drop(busy);
    store.finish();
    assert!(store.get(sum).unwrap().good);
    assert_eq!(store.get(other), Some(packed));
    assert_eq!(lock(&store.later).bytes, 0);
}

#[test]
fn a_large_level_keeps_all_that_was_finished() {
    let folder = Folder::new("many");
    let mut store = Store::new([folder.0.clone()]);
    let packed = pack(64, 64, &picture(1), Kind::Color, Care::Quick);
    // Room for ten, and forty come while the level goes on loading.
    store.most = packed.bytes() * 10;
    let store = Arc::new(store);
    let sums: Vec<_> = (0..40_u8)
        .map(|at| Sum::of(64, 64, Kind::Color, &[at; 9]))
        .collect();
    for sum in &sums {
        assert_eq!(store.get(*sum), None);
        store.keep(*sum, &packed);
        // Work for later takes what room there is.
        let work = || -> Option<Packed> { None };
        store.later(*sum, packed.bytes() * 3, work, drop);
        std::thread::sleep(Duration::from_millis(20));
        assert!(lock(&store.later).bytes <= store.most);
    }
    store.finish();
    let kept = sums.iter().filter(|sum| store.get(**sum).is_some());
    assert_eq!(kept.count(), 40);
}

#[test]
fn work_waits_for_a_quiet_moment_and_shows_what_it_made() {
    let folder = Folder::new("quiet");
    let store = store(&folder);
    let rgba = picture(9);
    let sum = Sum::of(64, 64, Kind::Relief, &rgba);
    let want = pack(64, 64, &rgba, Kind::Relief, Care::Good);
    let (tell, told) = std::sync::mpsc::channel();
    let start = Instant::now();
    assert_eq!(store.get(sum), None);
    for _ in 0..2 {
        // The second time, it waits already.
        let (rgba, tell) = (rgba.clone(), tell.clone());
        let work = move || Some(pack(64, 64, &rgba, Kind::Relief, Care::Good));
        store.later(sum, 64 * 64 * 4, work, move |made| tell.send(made).unwrap());
    }
    drop(tell);
    std::thread::sleep(CALM / 2);
    // Asking again puts it off.
    assert_eq!(store.get(sum), None);
    assert_eq!(told.recv().unwrap(), want);
    assert!(start.elapsed() >= CALM + CALM / 2);
    assert!(told.recv().is_err(), "it was made once");
    assert_eq!(store.get(sum), Some(want));
    // What finds no room is left to the next start.
    let much = || -> Option<Packed> { unreachable!() };
    store.later(sum, WAITING + 1, much, drop);
    store.finish();
    // What turns out not to be a picture leaves nothing behind, and does not stop the rest.
    let other = Sum::of(64, 64, Kind::Color, &picture(8));
    store.later(other, 1, || None, |_| unreachable!());
    store.finish();
    assert_eq!(store.get(other), None);
    assert_eq!(lock(&store.later).bytes, 0);
}

#[test]
fn pictures_that_came_with_a_game_are_only_read() {
    let (given, own) = (Folder::new("given"), Folder::new("own"));
    let rgba: Vec<u8> = (0..256 * 256_usize)
        .flat_map(|at| [(at % 256) as u8, (at / 256) as u8, (at / 7) as u8, 255])
        .collect();
    let whole = Sum::of(256, 256, Kind::Color, &rgba);
    let packed = pack(256, 256, &rgba, Kind::Color, Care::Quick);
    store(&given).put(whole, &packed).unwrap();
    let broken = Sum::of(4, 4, Kind::Color, &rgba);
    fs::write(given.0.join(name(broken)), b"half of it").unwrap();
    let before = files(&given.0);

    let store = Store::new([own.0.clone()]).with_given(given.0.clone());
    let store = Arc::new(store);
    assert!(store.has_given());
    assert_eq!(store.get(whole), Some(packed.clone()));
    assert_eq!(store.get(broken), None);
    // The smaller sizes are those that the smaller picture would have.
    let (width, height, less) = crate::smaller((256, 256), &rgba, 100, Kind::Color).unwrap();
    let small = store.given_within(whole, 100).unwrap();
    assert_eq!((small.width, small.height), (width, height));
    assert_eq!(small, pack(width, height, &less, Kind::Color, Care::Quick));
    assert_eq!(store.given_within(whole, 256), Some(packed));
    assert_eq!(store.given_within(whole, 63), None, "too small to compress");

    let (there, missing) = store.wanted();
    assert_eq!((there.len(), missing), (2, 0));
    assert!(there.iter().all(|path| path.starts_with(&given.0)));
    let other = Sum::of(8, 8, Kind::Color, &rgba);
    assert_eq!(store.get(other), None);
    assert_eq!(store.wanted().1, 1);
    store.finish();
    assert_eq!(files(&given.0), before);
    assert!(!own.0.exists());

    let nothing = Store::new([]).with_given(own.0.clone());
    assert!(!nothing.has_given());
}

#[test]
fn the_small_sizes_of_a_picture_can_be_read_alone() {
    let folder = Folder::new("part");
    let rgba: Vec<u8> = (0..256 * 128 * 4_u32).map(|at| (at / 7) as u8).collect();
    let sum = Sum::of(256, 128, Kind::Color, &rgba);
    let packed = pack(256, 128, &rgba, Kind::Color, Care::Quick);
    let there = store(&folder);
    assert_eq!(there.part(sum, |_, _| 0), None);
    there.put(sum, &packed).unwrap();
    for less in 0..2 {
        let (part, size) = there.part(sum, |_, _| less).unwrap();
        assert_eq!(size, (256, 128));
        assert_eq!(Some(part), packed.clone().within(256 >> less));
    }
    // Too small to be compressed, and more than there are.
    assert_eq!(there.part(sum, |_, _| 2), None);
    assert_eq!(there.part(sum, |_, _| 9), None);
    // Half a file is none.
    let path = folder.0.join(name(sum));
    let whole = fs::read(&path).unwrap();
    fs::write(&path, &whole[..whole.len() - 1]).unwrap();
    assert_eq!(store(&folder).part(sum, |_, _| 1), None);
}

#[test]
fn what_was_asked_for_goes_last() {
    let folder = Folder::new("asked");
    let packed = pack(64, 64, &picture(1), Kind::Color, Care::Quick);
    let size = (HEAD + packed.bytes()) as u64;
    let small = Arc::new(Store {
        room: size * 4,
        ..Store::new([folder.0.clone()])
    });
    let sums: Vec<_> = (0..5).map(|n| Sum::of(64, n, Kind::Color, &[])).collect();
    for sum in &sums[..4] {
        small.put(*sum, &packed).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(small.get(sums[0]).is_some());
    small.put(sums[4], &packed).unwrap();
    assert!(small.get(sums[0]).is_some(), "the oldest, but in use");
    assert!(small.get(sums[1]).is_none());
}

#[test]
fn other_things_are_kept_with_the_pictures() {
    let (own, given) = (Folder::new("others"), Folder::new("others-given"));
    let sum = Sum::of_all(&[b"what it", b"is made of"]);
    assert_ne!(sum, Sum::of_all(&[b"what itis", b" made of"]));
    let fresh = || Arc::new(Store::new([own.0.clone()]).with_given(given.0.clone()));
    let store = fresh();
    assert_eq!(store.find(sum), None);
    assert_eq!(store.wanted().1, 1);
    store.write_down(sum, b"something".to_vec());
    store.finish();
    assert_eq!(fresh().find(sum), Some(b"something".to_vec()));
    let (files, missing) = store.wanted();
    assert_eq!((files.len(), missing), (1, 0));

    // It comes with a game like a picture, and what came with it goes first.
    fs::create_dir_all(&given.0).unwrap();
    fs::copy(&files[0], given.0.join(files[0].file_name().unwrap())).unwrap();
    fs::write(&files[0], b"damaged and long enough").unwrap();
    assert_eq!(fresh().find(sum), Some(b"something".to_vec()));
    fs::remove_dir_all(&given.0).unwrap();
    assert_eq!(fresh().find(sum), None);
}

#[test]
fn work_that_is_held_begins_once_it_is_let_go() {
    let folder = Folder::new("held");
    let store = store(&folder);
    let sums = [1, 2].map(|seed| Sum::of(64, 64, Kind::Color, &picture(seed)));
    let (tell, told) = std::sync::mpsc::channel();
    for (sum, ends) in sums.into_iter().zip([false, true]) {
        store.hold(true);
        let tell = tell.clone();
        store.later(sum, 1, move || (tell.send(()), None).1, drop);
        assert!(told.recv_timeout(CALM + CALM / 4).is_err(), "it waits");
        if ends {
            store.finish();
            assert_eq!(told.try_recv(), Ok(()));
        } else {
            store.hold(false);
            assert_eq!(told.recv(), Ok(()));
        }
    }
}

#[test]
fn memory_goes_back_once_much_was_loaded() {
    let folder = Folder::new("goes-back");
    let rgba = picture(80);
    let sum = Sum::of(64, 64, Kind::Color, &rgba);
    let store = store(&folder);
    let packed = pack(64, 64, &rgba, Kind::Color, Care::Good);
    store.put(sum, &packed).unwrap();
    let waits = || {
        lock(&store.later)
            .waiting
            .iter()
            .map(|it| matches!(it.job, Job::LetGo))
            .collect::<Vec<_>>()
    };

    assert!(store.get(sum).is_some());
    assert_eq!(
        (waits(), store.is_busy()),
        (vec![], false),
        "it is not worth it yet"
    );
    lock(&store.later).handed = MUCH - 1;
    assert!(store.get(sum).is_some());
    assert_eq!((waits(), store.is_busy()), (vec![true], true));
    // A level that is larger still is loaded before anything is given back, and that once.
    lock(&store.later).handed = MUCH - 1;
    assert!(store.part(sum, |_, _| 0).is_some());
    assert_eq!(waits(), [true]);
    store.finish();
    assert_eq!((waits(), store.is_busy()), (vec![], false));
    assert_eq!(lock(&store.later).handed, 0);
}
