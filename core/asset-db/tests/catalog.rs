//! The project catalogue on real folders: scanning, searching, following references and moving.

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use asset_db::catalog::{
    Additions, Catalog, Changes, Details, FOLDER, Fact, Format, JsonReferences, NewFile,
    NewVersion, Origin, Query, Sort, natural_order,
};
use asset_db::{AssetDbError, AssetKind, sha256_hex};

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("catalog-{}-{id}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    fn set_time(&self, path: &str, seconds: u64) {
        let file = File::options().write(true).open(self.0.join(path)).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }

    fn open(&self) -> Catalog {
        let mut catalog = Catalog::open(&self.0, vec![Arc::new(Room)]).unwrap();
        catalog.refresh().unwrap();
        catalog
    }

    /// Every file with its content, apart from the catalogue's own.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let mut folders = vec![self.0.clone()];
        while let Some(folder) = folders.pop() {
            for item in fs::read_dir(folder).unwrap() {
                let path = item.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let name = path.strip_prefix(&self.0).unwrap().to_str().unwrap();
                    let name = name.replace('\\', "/");
                    if !name.starts_with(FOLDER) {
                        out.push((name, fs::read(&path).unwrap()));
                    }
                }
            }
        }
        out.sort();
        out
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A made-up level: one line for each file, with its hash.
struct Room;

impl Format for Room {
    fn extensions(&self) -> &[&str] {
        &["bslevel"]
    }

    fn read(&self, _path: &str, file: &mut File) -> Result<Details, String> {
        let text = std::io::read_to_string(file).map_err(|e| e.to_string())?;
        assert_ne!(text, "panic", "a format with a bug");
        let mut details = Details::default();
        for line in text.lines() {
            let (path, _) = line.split_once(' ').ok_or("a line has no hash")?;
            details.uses.push(path.to_owned());
        }
        Ok(details)
    }

    fn relink(
        &self,
        _from: &str,
        _to: &str,
        data: &[u8],
        files: &dyn Fn(&str) -> Option<NewFile>,
    ) -> Result<Option<Vec<u8>>, String> {
        let mut out = String::new();
        for line in std::str::from_utf8(data).unwrap().lines() {
            let (path, hash) = line.split_once(' ').unwrap();
            let new = files(path);
            let hash = match new.as_ref().and_then(|n| n.content.as_ref()) {
                Some(content) if content.before == hash => &content.after,
                _ => hash,
            };
            let path = new.as_ref().map_or(path, |n| &n.path);
            out.push_str(&format!("{path} {hash}\n"));
        }
        Ok((out.as_bytes() != data).then(|| out.into_bytes()))
    }
}

fn paths(found: &[Arc<asset_db::catalog::Entry>]) -> Vec<&str> {
    found.iter().map(|e| e.path.as_str()).collect()
}

fn find(catalog: &Catalog, text: &str) -> Vec<String> {
    let query: Query = text.parse().unwrap_or_else(|e| panic!("`{text}`: {e}"));
    let found = catalog.search(&query, &Sort::Path, 100_000 * 1_000_000_000);
    found.iter().map(|e| e.path.clone()).collect()
}

const MODEL: &str = r#"{ "asset": {"version": "2.0"}, "extras": {"uri": "oak.png", "n": 1.50},
  "images": [ {"uri" : "../textures/oak%20bark.png", "name": "\"uri\""}, {"uri": "data:image/png;base64,AA=="}, {"bufferView": 0} ],
  "buffers": [{"byteLength": 4, "uri": "tree.bin"}],
  "materials": [{}, {}], "animations": [{}],
  "skins": [{"joints": [0, 1, 2]}],
  "accessors": [{"count": 24}, {"count": 36}],
  "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}, {"attributes": {"POSITION": 0}},
    {"attributes": {"POSITION": 0}, "mode": 5}, {"attributes": {"POSITION": 0}, "mode": 1}]}] }"#;

/// A level that needs a model that needs a texture and a buffer.
fn forest() -> Project {
    let project = Project::new();
    project.write("models/tree.gltf", MODEL);
    project.write("models/tree.bin", "1234");
    project.write("textures/oak bark.png", include_bytes!("media/a.png"));
    project.write("textures/spare.png", include_bytes!("media/deep.png"));
    let hash = sha256_hex(MODEL.as_bytes());
    project.write(
        "levels/forest.bslevel",
        format!("models/tree.gltf {hash}\nsounds/gone.wav 0\n"),
    );
    project
}

#[test]
fn headers_of_real_files_are_read_right() {
    let media = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/media");
    let project = Project::new();
    for item in fs::read_dir(media).unwrap() {
        let item = item.unwrap();
        project.write(
            item.file_name().to_str().unwrap(),
            fs::read(item.path()).unwrap(),
        );
    }
    let catalog = project.open();
    let number = |path: &str, name: &str| match catalog.get(path).unwrap().fact(name) {
        Some(Fact::Number(n)) => Some(*n),
        _ => None,
    };
    // Bits and channels as ffprobe reports them.
    for (path, bits, channels) in [
        ("a.bmp", 8.0, 3.0),
        ("a.hdr", 32.0, 3.0),
        ("a.jpg", 8.0, 3.0),
        ("a.png", 8.0, 4.0),
        ("a.tga", 8.0, 4.0),
        ("a.webp", 8.0, 3.0),
        ("alpha.webp", 8.0, 4.0),
        ("deep.png", 16.0, 3.0),
        ("gray.png", 8.0, 1.0),
        ("palette.png", 8.0, 3.0),
    ] {
        assert_eq!(number(path, "bits"), Some(bits), "{path}");
        assert_eq!(number(path, "channels"), Some(channels), "{path}");
    }
    assert_eq!(find(&catalog, "kind:image").len(), 13);
    assert_eq!(find(&catalog, "width=37 height=21").len(), 13);
    for (path, channels) in [("a.wav", 1.0), ("a.flac", 2.0), ("a.ogg", 2.0)] {
        assert_eq!(number(path, "seconds"), Some(0.25), "{path}");
        assert_eq!(number(path, "rate"), Some(8000.0), "{path}");
        assert_eq!(number(path, "channels"), Some(channels), "{path}");
    }
    assert!(catalog.entries().iter().all(|e| e.problem.is_none()));
}

/// No program here writes these two, so they follow the published layouts.
#[test]
fn opus_and_ktx2_headers_follow_their_specifications() {
    let project = Project::new();
    let page = |position: u64, data: &[u8]| {
        let mut out = b"OggS\0\0".to_vec();
        out.extend(position.to_le_bytes());
        out.extend([0; 12]);
        out.extend([1, data.len() as u8]);
        out.extend(data);
        out
    };
    // Version 1, 2 channels, 312 samples to skip, recorded at 44.1 kHz.
    let mut opus = page(0, b"OpusHead\x01\x02\x38\x01\x44\xac\0\0\0\0\0");
    opus.extend(page(96_312, &[7; 200]));
    project.write("a.ogg", opus);
    let mut ktx = b"\xabKTX 20\xbb\r\n\x1a\n".to_vec();
    for word in [37_u32, 1, 640, 480, 0] {
        ktx.extend(word.to_le_bytes());
    }
    project.write("a.ktx2", ktx);
    let catalog = project.open();
    assert_eq!(find(&catalog, "seconds=2 rate=48000 channels=2"), ["a.ogg"]);
    assert_eq!(find(&catalog, "width=640 height=480"), ["a.ktx2"]);
}

#[test]
fn damaged_files_are_listed_with_a_reason_and_never_stop_a_scan() {
    let project = Project::new();
    let media = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/media");
    let mut count = 0;
    for item in fs::read_dir(media).unwrap() {
        let item = item.unwrap();
        let data = fs::read(item.path()).unwrap();
        let name = item.file_name().into_string().unwrap();
        for len in (0..data.len().min(200)).step_by(7) {
            project.write(&format!("{len}/{name}"), &data[..len]);
            count += 1;
        }
        for at in 0..data.len().min(64) {
            let mut data = data.clone();
            data[at] = !data[at];
            project.write(&format!("flip{at}/{name}"), data);
            count += 1;
        }
    }
    for (name, text) in [
        ("a.gltf", "{"),
        ("b.gltf", r#"{"images":[{"uri":"../../x.png"}]}"#),
        ("c.glb", "glTF"),
        ("d.bslevel", "panic"),
        ("e.bslevel", "no-hash"),
    ] {
        project.write(name, text);
    }
    let catalog = project.open();
    assert_eq!(catalog.entries().len(), count + 5);
    let broken = find(&catalog, "is:broken");
    for name in [
        "a.gltf",
        "b.gltf",
        "c.glb",
        "d.bslevel",
        "e.bslevel",
        "0/a.png",
        "14/a.wav",
    ] {
        assert!(broken.iter().any(|path| path == name), "{name}");
    }
}

#[test]
fn models_say_what_they_hold_and_need() {
    let project = forest();
    let catalog = project.open();
    let tree = catalog.get("models/tree.gltf").unwrap();
    for (name, value) in [
        ("triangles", 12.0 + 8.0 + 22.0),
        ("vertices", 96.0),
        ("materials", 2.0),
        ("animations", 1.0),
        ("bones", 3.0),
    ] {
        assert_eq!(tree.fact(name), Some(&Fact::Number(value)), "{name}");
    }
    assert_eq!(tree.uses, ["models/tree.bin", "textures/oak bark.png"]);
    let users = |path: &str| -> Vec<&str> {
        catalog
            .used_by(path)
            .iter()
            .map(|e| e.path.as_str())
            .collect()
    };
    assert_eq!(users("textures/oak bark.png"), ["models/tree.gltf"]);
    assert_eq!(users("models/tree.gltf"), ["levels/forest.bslevel"]);
    assert_eq!(
        find(&catalog, "uses:oak"),
        ["levels/forest.bslevel", "models/tree.gltf"]
    );
    assert_eq!(
        find(&catalog, "usedby:forest"),
        [
            "models/tree.bin",
            "models/tree.gltf",
            "textures/oak bark.png"
        ]
    );
    assert_eq!(find(&catalog, "is:unused"), ["textures/spare.png"]);
    assert_eq!(find(&catalog, "is:missing"), ["levels/forest.bslevel"]);
    assert_eq!(find(&catalog, "uses:gone.wav"), ["levels/forest.bslevel"]);
    let missing = catalog.missing();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].path, "sounds/gone.wav");
    assert_eq!(missing[0].used_by, ["levels/forest.bslevel"]);
    assert!(missing[0].maybe.is_empty());
}

#[test]
fn a_scan_reports_what_changed_and_reads_nothing_twice() {
    let project = forest();
    let mut catalog = project.open();
    assert!(catalog.refresh().unwrap().is_empty());
    assert_eq!(catalog.scan().run().unwrap().read, 0);

    project.write("textures/spare.png", include_bytes!("media/gray.png"));
    project.write("textures/new.png", include_bytes!("media/gray.png"));
    project.write(".git/hidden.png", "");
    fs::remove_file(project.0.join("models/tree.bin")).unwrap();
    let found = catalog.scan().run().unwrap();
    assert_eq!(found.read, 2);
    assert_eq!(
        catalog.apply(found).unwrap(),
        Changes {
            added: vec!["textures/new.png".into()],
            changed: vec!["textures/spare.png".into()],
            removed: vec!["models/tree.bin".into()],
            moved: vec![],
            folders: false,
            labels: false,
        }
    );
    assert_eq!(catalog.missing().len(), 2);

    // The next start knows everything already.
    let again = Catalog::open(&project.0, vec![Arc::new(Room)]).unwrap();
    assert_eq!(again.entries(), catalog.entries());
    assert_eq!(again.scan().run().unwrap().read, 0);
    // With other formats, or a damaged cache, it starts over instead of trusting old facts.
    assert!(
        Catalog::open(&project.0, vec![])
            .unwrap()
            .entries()
            .is_empty()
    );
    let cache = project.0.join(FOLDER).join("catalog.cache");
    let mut data = fs::read(&cache).unwrap();
    let middle = data.len() / 2;
    data.truncate(middle);
    fs::write(cache, data).unwrap();
    let mut again = Catalog::open(&project.0, vec![Arc::new(Room)]).unwrap();
    assert!(again.entries().is_empty());
    again.refresh().unwrap();
    assert_eq!(again.entries(), catalog.entries());
}

#[test]
fn labels_stay_with_a_file_that_was_moved_by_hand() {
    let project = forest();
    let mut catalog = project.open();
    let spare = "textures/spare.png";
    assert_eq!(
        catalog.set_label(&[spare], " to do ", true).unwrap(),
        [spare]
    );
    assert!(
        catalog
            .set_label(&[spare], "to do", true)
            .unwrap()
            .is_empty()
    );
    catalog
        .set_label(&["models/tree.gltf", spare], "Old", true)
        .unwrap();
    assert!(matches!(
        catalog.set_label(&["nothing"], "x", true),
        Err(AssetDbError::NotFound(_))
    ));
    assert!(catalog.set_label(&[spare], " ", true).is_err());

    fs::create_dir(project.0.join("old")).unwrap();
    fs::rename(project.0.join(spare), project.0.join("old/s.png")).unwrap();
    let changes = catalog.refresh().unwrap();
    assert_eq!(changes.moved, [(spare.to_owned(), "old/s.png".to_owned())]);
    assert!(changes.added.is_empty() && changes.removed.is_empty());

    let mut again = project.open();
    assert_eq!(
        again.labels_of("old/s.png").collect::<Vec<_>>(),
        ["Old", "to do"]
    );
    assert_eq!(
        again.labels().into_iter().collect::<Vec<_>>(),
        [("Old", 2), ("to do", 1)]
    );
    assert_eq!(find(&again, "label:\"TO DO\""), ["old/s.png"]);
    assert_eq!(
        find(&again, "is:labelled -label:\"to do\""),
        ["models/tree.gltf"]
    );
    again.set_label(&["old/s.png"], "to do", false).unwrap();
    assert_eq!(again.labels().into_iter().collect::<Vec<_>>(), [("Old", 2)]);

    // Two files that look the same could be either one, so nothing is guessed.
    for path in ["a.txt", "b.txt"] {
        project.write(path, "same");
        project.set_time(path, 1000);
    }
    again.refresh().unwrap();
    for (from, to) in [("a.txt", "c.txt"), ("b.txt", "d.txt")] {
        fs::rename(project.0.join(from), project.0.join(to)).unwrap();
    }
    let changes = again.refresh().unwrap();
    assert!(changes.moved.is_empty());
    assert_eq!((changes.added.len(), changes.removed.len()), (2, 2));

    fs::write(project.0.join(FOLDER).join("labels.json"), "{").unwrap();
    assert!(
        Catalog::open(&project.0, vec![]).is_err(),
        "labels must not get lost quietly"
    );
}

#[test]
fn searches_find_what_they_say() {
    let project = Project::new();
    for (path, len, day) in [
        ("Oak/wall2.txt", 10, 0),
        ("Oak/wall10.txt", 2000, 0),
        ("Oak/deep/floor (old).txt", 3 << 20, 1),
        ("props/oak-chair.txt", 10, 0),
        ("props/chair.txt", 1, 1),
        ("oakland/x.luau", 0, 0),
        ("ünï/ÄPFEL.txt", 5, 0),
    ] {
        project.write(path, vec![0; len]);
        project.set_time(path, 100_000 - day * 86_400);
    }
    let catalog = project.open();
    let all = 7;
    let table: &[(&str, &[&str])] = &[
        ("wall", &["Oak/wall2.txt", "Oak/wall10.txt"]),
        ("OAK chair", &["props/oak-chair.txt"]),
        (
            "in:oak",
            &[
                "Oak/deep/floor (old).txt",
                "Oak/wall2.txt",
                "Oak/wall10.txt",
            ],
        ),
        ("folder:Oak/deep", &["Oak/deep/floor (old).txt"]),
        ("\"floor (old)\"", &["Oak/deep/floor (old).txt"]),
        (
            "chair or wall2",
            &["Oak/wall2.txt", "props/chair.txt", "props/oak-chair.txt"],
        ),
        ("chair -oak", &["props/chair.txt"]),
        ("not(chair or in:oak) ext:.txt", &["ünï/ÄPFEL.txt"]),
        ("äpfel", &["ünï/ÄPFEL.txt"]),
        ("kind:script", &["oakland/x.luau"]),
        ("size>=2000 size<1mb", &["Oak/wall10.txt"]),
        ("size:3mb", &["Oak/deep/floor (old).txt"]),
        ("age>=1d", &["Oak/deep/floor (old).txt", "props/chair.txt"]),
        ("age<1h chair", &["props/oak-chair.txt"]),
        ("width>1", &[]),
        // Half-typed searches show something sensible instead of an error.
        ("(chair -oak", &["props/chair.txt"]),
        ("chair -oak )", &["props/chair.txt"]),
        ("chair or", &["props/chair.txt", "props/oak-chair.txt"]),
        ("kind: wall2", &["Oak/wall2.txt"]),
        ("\"floor (", &["Oak/deep/floor (old).txt"]),
    ];
    for (text, expected) in table {
        assert_eq!(find(&catalog, text), *expected, "`{text}`");
    }
    for text in ["", "  ", "()", "-", "or", "kind:"] {
        assert_eq!(find(&catalog, text).len(), all, "`{text}`");
    }
    for (text, reason) in [
        ("kind:tree", "not a kind"),
        ("is:odd", "not known"),
        ("size>big", "not an amount"),
        ("size>1x", "not an amount"),
    ] {
        let error = text.parse::<Query>().unwrap_err();
        assert!(error.contains(reason), "`{text}`: {error}");
    }

    let sorted = |text: &str, sort: Sort| {
        let found = catalog.search(&text.parse().unwrap(), &sort, 0);
        paths(&found)
            .iter()
            .map(|p| p.rsplit('/').next().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sorted("oak chair or chair", Sort::Best),
        ["chair.txt", "oak-chair.txt"]
    );
    assert_eq!(sorted("oak", Sort::Best)[0], "oak-chair.txt");
    assert_eq!(
        sorted("wall or chair", Sort::Name),
        ["chair.txt", "oak-chair.txt", "wall2.txt", "wall10.txt"]
    );
    assert_eq!(
        sorted("", Sort::Size)[..2],
        ["floor (old).txt", "wall10.txt"]
    );
    assert_eq!(
        sorted("", Sort::Changed)[5..],
        ["floor (old).txt", "chair.txt"]
    );
}

#[test]
fn folders_list_only_what_is_directly_inside() {
    let project = Project::new();
    for path in [
        "a/2.txt",
        "a/10.txt",
        "a/b/c/x.txt",
        "a/b.txt",
        "a b/y.txt",
        "z.txt",
    ] {
        project.write(path, "");
    }
    let catalog = project.open();
    let list = |folder: &str| {
        let (folders, files) = catalog.list(folder);
        (folders, paths(&files).join(" "))
    };
    assert_eq!(list(""), (vec!["a".into(), "a b".into()], "z.txt".into()));
    assert_eq!(
        list("a"),
        (vec!["a/b".into()], "a/2.txt a/10.txt a/b.txt".into())
    );
    assert_eq!(list("a/b"), (vec!["a/b/c".into()], String::new()));
    assert_eq!(list("none"), (vec![], String::new()));
    assert_eq!(catalog.inside("a").len(), 4);
    assert_eq!(natural_order("Wall2", "wall10"), std::cmp::Ordering::Less);
    assert_eq!(natural_order("a01", "a1"), std::cmp::Ordering::Less);
    assert_eq!(natural_order("a", "a"), std::cmp::Ordering::Equal);
}

#[test]
fn moving_a_folder_updates_everything_that_needs_it_and_can_be_undone() {
    let project = forest();
    let mut catalog = project.open();
    catalog
        .set_label(&["textures/oak bark.png"], "hero", true)
        .unwrap();
    let before = project.files();

    let plan = catalog
        .plan_move(&[
            ("textures", "art/wood & co"),
            ("levels/forest.bslevel", "forest 1.bslevel"),
        ])
        .unwrap();
    assert_eq!(project.files(), before, "planning must not change anything");
    assert_eq!(plan.renames().len(), 3);
    // The level holds the model's hash, so it follows even though its own files stay.
    assert_eq!(
        plan.updated().collect::<Vec<_>>(),
        ["models/tree.gltf", "levels/forest.bslevel"]
    );
    assert!(plan.refused.is_empty());
    let undo = catalog.carry_out(plan).unwrap();

    // Only the one reference is different, down to the spaces and the `1.50`.
    let model = project.read("models/tree.gltf");
    assert_eq!(
        model,
        MODEL.replace(
            "../textures/oak%20bark.png",
            "../art/wood%20%26%20co/oak%20bark.png"
        )
    );
    assert_eq!(
        project.read("forest 1.bslevel"),
        format!(
            "models/tree.gltf {}\nsounds/gone.wav 0\n",
            sha256_hex(model.as_bytes())
        )
    );
    assert!(
        !project.0.join("textures").exists(),
        "the empty folder goes too"
    );
    assert!(
        project.0.join("levels").exists(),
        "but not one that only lost a file"
    );
    assert_eq!(
        catalog.uses("models/tree.gltf")[0],
        "art/wood & co/oak bark.png"
    );
    assert_eq!(find(&catalog, "label:hero"), ["art/wood & co/oak bark.png"]);
    assert_eq!(catalog.missing().len(), 1);
    assert!(!project.0.join(FOLDER).join("moving").exists());

    let redo = catalog.carry_out(undo).unwrap();
    assert_eq!(project.files(), before);
    assert_eq!(find(&catalog, "label:hero"), ["textures/oak bark.png"]);
    catalog.carry_out(redo).unwrap();
    assert_eq!(project.read("models/tree.gltf"), model);
}

#[test]
fn a_model_that_moves_still_finds_its_files() {
    let project = forest();
    // The same model in binary form, with a second block behind the text.
    let mut json = MODEL.as_bytes().to_vec();
    json.resize(json.len().next_multiple_of(4), b' ');
    let rest = b"\x04\0\0\0BIN\0abcd";
    let mut glb = b"glTF\x02\0\0\0".to_vec();
    glb.extend(((20 + json.len() + rest.len()) as u32).to_le_bytes());
    glb.extend((json.len() as u32).to_le_bytes());
    glb.extend(b"JSON");
    glb.extend(&json);
    glb.extend(rest);
    project.write("models/tree.glb", &glb);
    let mut catalog = project.open();
    let plan = catalog
        .plan_move(&[
            ("models/tree.gltf", "a/b/tree.gltf"),
            ("models/tree.glb", "tree.GLB"),
        ])
        .unwrap();
    catalog.carry_out(plan).unwrap();
    for path in ["a/b/tree.gltf", "tree.GLB"] {
        let entry = catalog.get(path).unwrap();
        assert_eq!(entry.problem, None, "{path}");
        assert_eq!(
            entry.uses,
            ["models/tree.bin", "textures/oak bark.png"],
            "{path}"
        );
    }
    let moved = fs::read(project.0.join("tree.GLB")).unwrap();
    assert!(moved.ends_with(rest));
    assert_eq!(moved.len() % 4, 0);
    assert_eq!(moved[8..12], (moved.len() as u32).to_le_bytes());
}

#[test]
fn a_missing_file_can_be_replaced_by_one_that_is_there() {
    let project = forest();
    let mut catalog = project.open();
    fs::create_dir(project.0.join("new")).unwrap();
    fs::rename(
        project.0.join("textures/oak bark.png"),
        project.0.join("new/Oak Bark.png"),
    )
    .unwrap();
    catalog.refresh().unwrap();
    let missing = catalog.missing();
    assert_eq!(missing[1].path, "textures/oak bark.png");
    assert_eq!(missing[1].maybe, ["new/Oak Bark.png"]);
    let plan = catalog
        .plan_repair(&[("textures/oak bark.png", "new/Oak Bark.png")])
        .unwrap();
    catalog.carry_out(plan).unwrap();
    assert_eq!(catalog.missing().len(), 1);
    assert_eq!(catalog.used_by("new/Oak Bark.png").len(), 1);
    assert!(
        catalog
            .plan_repair(&[("models/tree.bin", "new/Oak Bark.png")])
            .is_err()
    );
    assert!(
        catalog
            .plan_repair(&[("sounds/gone.wav", "nothing")])
            .is_err()
    );
}

#[test]
fn files_can_trade_names_and_change_case() {
    let project = Project::new();
    project.write("a.txt", "1");
    project.write("b.txt", "2");
    let mut catalog = project.open();
    let plan = catalog
        .plan_move(&[("a.txt", "b.txt"), ("b.txt", "A.txt")])
        .unwrap();
    catalog.carry_out(plan).unwrap();
    assert_eq!(
        (project.read("A.txt"), project.read("b.txt")),
        ("2".into(), "1".into())
    );
    assert_eq!(paths(catalog.entries()), ["A.txt", "b.txt"]);
    let plan = catalog.plan_move(&[("A.txt", "a.txt")]).unwrap();
    catalog.carry_out(plan).unwrap();
    assert_eq!(paths(catalog.entries()), ["a.txt", "b.txt"]);
}

#[test]
fn moves_that_would_lose_or_hide_something_are_refused() {
    let project = forest();
    let mut catalog = project.open();
    let before = project.files();
    for (from, to, reason) in [
        ("models/tree.bin", "models/TREE.gltf", "already a file"),
        ("models", "models/inside", "into itself"),
        ("models/tree.bin", "../tree.bin", "not allowed"),
        ("models/tree.bin", "/tree.bin", "not allowed"),
        ("models/tree.bin", "aux.bin", "reserved"),
        ("models/tree.bin", ".hidden/tree.bin", "hidden"),
        ("models/none.bin", "x.bin", "not found"),
        ("", "x", "not found"),
    ] {
        let error = catalog.plan_move(&[(from, to)]).unwrap_err().to_string();
        assert!(error.contains(reason), "{from} to {to}: {error}");
    }
    let error = catalog
        .plan_move(&[("models/tree.bin", "x"), ("textures/spare.png", "X")])
        .unwrap_err();
    assert!(error.to_string().contains("already a file"));
    assert!(
        catalog
            .plan_move(&[("models", "models")])
            .unwrap()
            .is_empty()
    );

    // Someone edits the level, or fills the place, between planning and doing.
    let plan = catalog
        .plan_move(&[("models/tree.gltf", "t.gltf")])
        .unwrap();
    let level = project.read("levels/forest.bslevel");
    project.write("levels/forest.bslevel", format!("{level}x 0\n"));
    let error = catalog.carry_out(plan.clone()).unwrap_err();
    assert!(error.to_string().contains("changed in the meantime"));
    project.write("levels/forest.bslevel", level);
    project.write("t.gltf", "mine");
    let error = catalog.carry_out(plan).unwrap_err();
    assert!(error.to_string().contains("already a file"));
    fs::remove_file(project.0.join("t.gltf")).unwrap();
    assert_eq!(project.files(), before);
}

/// Lists its references but cannot change them.
struct Sealed(Mutex<u32>);

impl Format for Sealed {
    fn extensions(&self) -> &[&str] {
        &["sealed"]
    }

    fn read(&self, _path: &str, _file: &mut File) -> Result<Details, String> {
        *self.0.lock().unwrap() += 1;
        Ok(Details {
            uses: vec!["a.txt".into()],
            ..Details::default()
        })
    }
}

#[test]
fn files_that_cannot_follow_are_named_before_anything_moves() {
    let project = Project::new();
    project.write("a.txt", "1");
    project.write("b.sealed", "");
    let mut catalog = Catalog::open(&project.0, vec![Arc::new(Sealed(Mutex::new(0)))]).unwrap();
    catalog.refresh().unwrap();
    let plan = catalog.plan_move(&[("a.txt", "c.txt")]).unwrap();
    assert_eq!(plan.refused.len(), 1);
    assert_eq!(plan.refused[0].0, "b.sealed");
}

#[test]
fn a_move_cut_short_at_any_step_is_undone_at_the_next_start() {
    // Two files trade names and a third gets new content, as `take_steps` would do it. In the
    // middle it leaves a marker that all files are aside.
    let steps = [
        ("a.txt", ".broadsword/moving/old-0"),
        ("b.txt", ".broadsword/moving/old-1"),
        ("c.txt", ".broadsword/moving/old-2"),
        (".broadsword/moving/old-0", "b.txt"),
        (".broadsword/moving/old-1", "a.txt"),
        (".broadsword/moving/new-2", "c.txt"),
    ];
    let cases = (0..=3)
        .map(|n| (n, false))
        .chain((3..=6).map(|n| (n, true)));
    for (taken, marker) in cases {
        let project = Project::new();
        for (path, text) in [("a.txt", "1"), ("b.txt", "2"), ("c.txt", "3")] {
            project.write(path, text);
        }
        project.write(".broadsword/moving/new-2", "new");
        let list: Vec<String> = steps
            .iter()
            .map(|(a, b)| format!("[\"{a}\",\"{b}\"]"))
            .collect();
        project.write(
            ".broadsword/moving/plan.json",
            format!("[{}]", list.join(",")),
        );
        for (from, to) in &steps[..taken] {
            fs::rename(project.0.join(from), project.0.join(to)).unwrap();
        }
        if marker {
            project.write(".broadsword/moving/aside", "");
        }
        let catalog = project.open();
        assert_eq!(
            paths(catalog.entries()),
            ["a.txt", "b.txt", "c.txt"],
            "after {taken}"
        );
        for (path, text) in [("a.txt", "1"), ("b.txt", "2"), ("c.txt", "3")] {
            assert_eq!(project.read(path), text, "after {taken}");
        }
        assert!(!project.0.join(FOLDER).join("moving").exists());
    }
    let project = Project::new();
    project.write(".broadsword/moving/plan.json", r#"[["../x","y"]]"#);
    assert!(matches!(
        Catalog::open(&project.0, vec![]),
        Err(AssetDbError::JournalCorrupt(_))
    ));
}

#[cfg(unix)]
#[test]
fn a_move_that_fails_halfway_puts_everything_back() {
    use std::os::unix::fs::PermissionsExt;
    let project = forest();
    let mut catalog = project.open();
    let before = project.files();
    let locked = project.0.join("locked");
    fs::create_dir(&locked).unwrap();
    catalog.refresh().unwrap();
    let plan = catalog
        .plan_move(&[("textures", "art"), ("models/tree.bin", "locked/tree.bin")])
        .unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let result = catalog.carry_out(plan);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if result.is_ok() {
        // Only root may write there anyway.
        return;
    }
    assert_eq!(project.files(), before);
    assert!(!project.0.join(FOLDER).join("moving").exists());
    assert!(catalog.refresh().unwrap().is_empty());
}

#[test]
fn kinds_match_the_project_files_people_have() {
    let project = Project::new();
    for path in [
        "a.bslevel",
        "a.LUAU",
        "a.JPG",
        "a.glb",
        "a.ogg",
        "a.step",
        "a.txt",
        "b.bsanim",
        "b.bsbank",
        "b.bsdecal",
        "b.bsmind",
        "b.bsfx",
        "b.bsseq",
        "b.bsui",
        "none",
    ] {
        project.write(path, "");
    }
    let catalog = project.open();
    let kinds: Vec<_> = catalog
        .entries()
        .iter()
        .map(|e| (e.path.as_str(), e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("a.JPG", AssetKind::Texture),
            ("a.LUAU", AssetKind::Script),
            ("a.bslevel", AssetKind::Scene),
            ("a.glb", AssetKind::Mesh),
            ("a.ogg", AssetKind::Audio),
            ("a.step", AssetKind::BrepPart),
            ("a.txt", AssetKind::Generic),
            ("b.bsanim", AssetKind::Animation),
            ("b.bsbank", AssetKind::SoundBank),
            ("b.bsdecal", AssetKind::Decal),
            ("b.bsfx", AssetKind::Effect),
            ("b.bsmind", AssetKind::Mind),
            ("b.bsseq", AssetKind::Sequence),
            ("b.bsui", AssetKind::Screen),
            ("none", AssetKind::Generic),
        ]
    );
    // People can look for each of them, and see which ones nothing uses.
    assert_eq!(find(&catalog, "type:effect"), ["b.bsfx"]);
    assert_eq!(find(&catalog, "type:decal"), ["b.bsdecal"]);
    assert_eq!(find(&catalog, "type:mind"), ["b.bsmind"]);
    assert_eq!(find(&catalog, "type:menu is:unused"), ["b.bsui"]);
    assert_eq!(find(&catalog, "type:cutscene"), ["b.bsseq"]);
    assert_eq!(find(&catalog, "type:bank"), ["b.bsbank"]);
    for kind in catalog.entries().iter().map(|e| e.kind) {
        assert_eq!(kind.as_str().parse::<AssetKind>().unwrap(), kind);
    }
}

#[test]
fn empty_folders_are_listed_moved_and_undone() {
    let project = Project::new();
    project.write("a/x.txt", "x");
    let mut catalog = project.open();
    let undo_make = {
        let plan = catalog.plan_folder("a/new/deep").unwrap();
        assert_eq!(plan.folders(), ["a/new/deep"]);
        catalog.carry_out(plan).unwrap()
    };
    assert_eq!(catalog.folders_inside(""), ["a", "a/new", "a/new/deep"]);
    assert_eq!(catalog.list("a").0, ["a/new"]);
    assert!(catalog.has_folder("a/new/deep") && !catalog.has_folder("a/x.txt"));

    // The next start knows them too, and one that someone else makes is a change.
    let mut again = Catalog::open(&project.0, vec![Arc::new(Room)]).unwrap();
    assert_eq!(again.folders_inside(""), catalog.folders_inside(""));
    assert!(!again.scan().run().unwrap().changed);
    fs::create_dir(project.0.join("b")).unwrap();
    assert!(again.scan().run().unwrap().changed);
    let changes = again.refresh().unwrap();
    assert!(changes.folders && changes.added.is_empty());
    fs::remove_dir(project.0.join("b")).unwrap();

    let plan = catalog.plan_move(&[("a", "c/d")]).unwrap();
    let undo_move = catalog.carry_out(plan).unwrap();
    assert_eq!(
        catalog.folders_inside(""),
        ["c", "c/d", "c/d/new", "c/d/new/deep"]
    );
    catalog.carry_out(undo_move).unwrap();
    assert_eq!(
        catalog.folders_inside(""),
        ["a", "a/new", "a/new/deep"],
        "the folder made for the move is gone as well"
    );
    let redo_make = catalog.carry_out(undo_make).unwrap();
    assert_eq!(catalog.folders_inside(""), ["a"]);
    catalog.carry_out(redo_make).unwrap();
    assert!(catalog.has_folder("a/new/deep"));

    for (path, reason) in [
        ("a", "already a folder"),
        ("A", "already a folder"),
        ("a/X.txt", "already a file"),
        ("../b", "not allowed"),
        (".b", "hidden"),
    ] {
        let error = catalog.plan_folder(path).unwrap_err().to_string();
        assert!(error.contains(reason), "{path}: {error}");
    }
    let error = catalog.plan_move(&[("a/x.txt", "a/new")]).unwrap_err();
    assert!(error.to_string().contains("already a folder"), "{error}");
}

#[test]
fn deleted_files_come_back_with_their_labels() {
    let project = forest();
    let mut catalog = project.open();
    let label = ["textures/oak bark.png"];
    catalog.set_label(&label, "hero", true).unwrap();
    fs::create_dir(project.0.join("textures/empty")).unwrap();
    catalog.refresh().unwrap();
    let before = project.files();
    let folders = catalog.folders_inside("").to_vec();

    let id = catalog.remove(&["textures", "models/tree.bin"]).unwrap();
    assert!(!project.0.join("textures").exists());
    assert_eq!(find(&catalog, "label:hero"), Vec::<String>::new());
    assert_eq!(
        catalog.missing().len(),
        3,
        "who needs them is known at once"
    );
    let removed = catalog.removed().unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].id, id);
    let names: Vec<_> = removed[0].files.iter().map(|(p, _)| p.as_str()).collect();
    assert!(names.contains(&"textures/oak bark.png") && names.contains(&"models/tree.bin"));
    assert_eq!(removed[0].folders, ["textures", "textures/empty"]);
    assert!(removed[0].bytes() > 0);

    // A new file in an old place is not replaced, and nothing comes back halfway.
    project.write("models/tree.bin", "new");
    let error = catalog.restore(&id).unwrap_err();
    assert!(error.to_string().contains("already a file"));
    assert!(!project.0.join("textures").exists());
    fs::remove_file(project.0.join("models/tree.bin")).unwrap();

    // It outlives the program.
    let mut catalog = project.open();
    catalog.restore(&id).unwrap();
    assert_eq!(project.files(), before);
    assert_eq!(catalog.folders_inside(""), folders);
    assert_eq!(find(&catalog, "label:hero"), label);
    assert!(catalog.removed().unwrap().is_empty());

    let first = catalog.remove(&["models/tree.bin"]).unwrap();
    let second = catalog.remove(&["textures/spare.png"]).unwrap();
    let ids: Vec<String> = catalog
        .removed()
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, [second.clone(), first.clone()], "the newest first");
    catalog.give_up(&first).unwrap();
    assert_eq!(catalog.removed().unwrap().len(), 1);
    assert!(matches!(
        catalog.restore(&first),
        Err(AssetDbError::NotFound(_))
    ));
    for odd in ["..", "", "../../models", "00000000000000000000"] {
        assert!(matches!(
            catalog.give_up(odd),
            Err(AssetDbError::NotFound(_))
        ));
    }
    assert!(matches!(
        catalog.remove(&["none"]),
        Err(AssetDbError::NotFound(_))
    ));
    assert!(matches!(
        catalog.remove(&[""]),
        Err(AssetDbError::NotFound(_))
    ));
    assert!(catalog.remove(&[]).is_err());
}

#[test]
fn labels_that_another_program_writes_are_taken_over() {
    let project = forest();
    let mut catalog = project.open();
    catalog
        .set_label(&["models/tree.bin"], "mine", true)
        .unwrap();
    assert!(!catalog.scan().run().unwrap().changed);
    project.write(
        ".broadsword/labels.json",
        r#"{"models/tree.bin": ["mine", "theirs"]}"#,
    );
    let changes = catalog.refresh().unwrap();
    assert!(changes.labels);
    assert_eq!(find(&catalog, "label:theirs"), ["models/tree.bin"]);

    // Half a file does not take labels away. Saving one makes it whole again.
    project.write(".broadsword/labels.json", r#"{"models/tr"#);
    catalog.refresh().unwrap();
    assert_eq!(catalog.skipped().len(), 1);
    assert_eq!(find(&catalog, "label:theirs"), ["models/tree.bin"]);
    catalog
        .set_label(&["models/tree.bin"], "more", true)
        .unwrap();
    catalog.refresh().unwrap();
    assert_eq!(find(&project.open(), "label:theirs label:more").len(), 1);
}

#[test]
fn references_in_plain_json_follow_moves() {
    let project = Project::new();
    let graph = r#"{ "clips": [ {"name": "walk.glb", "file" : "walk%20fast.glb", "at": 1.50},
      {"name": "idle", "clip": {"file": "../b/idle.glb"}}, {"file": null} ] }"#;
    let bank = r#"{"sounds": ["b/not_a_reference.wav"], "events": {"path": {"sound": "torch"},
      "a": {"sound": "b/drip.wav"}, "b": {"path": "drip.wav"}, "c": {"sound": "gone.wav"}}}"#;
    project.write("a/moves.graph", graph);
    project.write("b/main.bank", bank);
    for path in ["a/walk fast.glb", "b/idle.glb", "b/drip.wav"] {
        project.write(path, path);
    }
    let graphs = JsonReferences {
        extensions: &["graph"],
        keys: &["file"],
        project: None,
    };
    let banks = JsonReferences {
        extensions: &["bank"],
        keys: &["sound", "path"],
        project: Some(project.0.clone()),
    };
    let mut catalog = Catalog::open(&project.0, vec![Arc::new(graphs), Arc::new(banks)]).unwrap();
    catalog.refresh().unwrap();
    assert_eq!(
        catalog.uses("a/moves.graph"),
        ["a/walk fast.glb", "b/idle.glb"]
    );
    assert_eq!(catalog.uses("b/main.bank"), ["b/drip.wav", "b/gone.wav"]);

    let moves = [
        ("a/walk fast.glb", "c/walk.glb"),
        ("b/drip.wav", "b/drop.wav"),
        ("b/idle.glb", "a/idle.glb"),
    ];
    let undo = catalog
        .carry_out(catalog.plan_move(&moves).unwrap())
        .unwrap();
    assert_eq!(
        project.read("a/moves.graph"),
        graph
            .replace("walk%20fast.glb", "../c/walk.glb")
            .replace("../b/idle.glb", "idle.glb")
    );
    assert_eq!(
        project.read("b/main.bank"),
        bank.replace("b/drip.wav", "b/drop.wav")
            .replace(r#""drip.wav""#, r#""drop.wav""#)
    );
    catalog.carry_out(undo).unwrap();
    assert_eq!(project.read("a/moves.graph"), graph);
    // A file that moves keeps finding the others.
    let plan = catalog
        .plan_move(&[("b/main.bank", "c/main.bank")])
        .unwrap();
    catalog.carry_out(plan).unwrap();
    assert_eq!(catalog.uses("c/main.bank"), ["b/drip.wav", "b/gone.wav"]);
}

/// Everything that a plan has to say, in short.
fn news(plan: &Additions) -> String {
    let list = |what: &str, all: &[(String, String)]| {
        let all = all.iter().map(|(a, b)| {
            let a = a.rsplit(['/', '\\']).next().unwrap();
            format!("{what} {a}: {b}\n")
        });
        all.collect::<String>()
    };
    list("renamed", &plan.renamed)
        + &list("same", &plan.same)
        + &list("brought", &plan.brought)
        + &list("skipped", &plan.skipped)
        + &list("missing", &plan.missing)
        + &list("damaged", &plan.damaged)
}

#[test]
fn copies_get_free_names_and_keep_what_they_need() {
    let project = forest();
    project.write("textures/oak 9.png", "x");
    project.write("textures/oak 10.PNG", "x");
    project.write("textures/README", "x");
    let mut catalog = project.open();
    catalog
        .set_label(&["models/tree.gltf"], "wood", true)
        .unwrap();
    let first = project.files();

    let paths = ["textures/oak 9.png", "textures/README", "models/tree.gltf"];
    let plan = catalog.plan_copy(&paths[..2], "textures").unwrap();
    assert_eq!(news(&plan), "");
    let mut added = catalog.add(plan).unwrap();
    // The one beside it needs nothing new, the one elsewhere looks for its files where they are.
    for into in ["models", ""] {
        let plan = catalog.plan_copy(&paths[2..], into).unwrap();
        assert_eq!(news(&plan), "");
        added.extend(catalog.add(plan).unwrap());
    }
    assert_eq!(
        added,
        [
            "textures/README 2",
            "textures/oak 11.png",
            "models/tree 2.gltf",
            "tree.gltf"
        ]
    );
    assert_eq!(project.read("models/tree 2.gltf"), MODEL);
    let used = ["models/tree.bin", "textures/oak bark.png"];
    for copy in &added[2..] {
        assert_eq!(catalog.uses(copy), used, "{copy}");
        let entry = catalog.get(copy).unwrap();
        assert_eq!(entry.problem, None);
        assert!(catalog.labels_of(copy).eq(["wood"]), "{copy}");
    }
    assert_eq!(catalog.missing().len(), 1, "the sound that was gone before");

    let added: Vec<&str> = added.iter().map(String::as_str).collect();
    catalog.remove(&added).unwrap();
    assert!(project.files() == first);
}

#[test]
fn a_copied_folder_uses_its_own_files() {
    let project = forest();
    fs::create_dir_all(project.0.join("models/empty/inner")).unwrap();
    // The level follows its model, whose content is another one now.
    project.write("models/pack/bark.png", include_bytes!("media/a.png"));
    let model = MODEL.replace("../textures/oak%20bark.png", "/models/pack/bark.png");
    let model = model.replace("/models/pack/", "../models/pack/");
    project.write("models/pack.gltf", &model);
    let hash = sha256_hex(model.as_bytes());
    project.write("models/pack.bslevel", format!("models/pack.gltf {hash}\n"));
    let mut catalog = project.open();

    let plan = catalog
        .plan_copy(&["models", "models/tree.bin"], "")
        .unwrap();
    assert_eq!(news(&plan), "");
    assert_eq!(catalog.add(plan).unwrap(), ["models 2"]);
    assert!(project.0.join("models 2/empty/inner").is_dir());
    assert_eq!(
        catalog.uses("models 2/pack.gltf"),
        ["models 2/pack/bark.png", "models 2/tree.bin"]
    );
    assert_eq!(
        catalog.uses("models 2/tree.gltf"),
        ["models 2/tree.bin", "textures/oak bark.png"]
    );
    let hash = sha256_hex(project.read("models 2/pack.gltf").as_bytes());
    let level = project.read("models 2/pack.bslevel");
    assert_eq!(level, format!("models 2/pack.gltf {hash}\n"));
    // Not into itself without end.
    let plan = catalog.plan_copy(&["models 2"], "models 2").unwrap();
    assert_eq!(catalog.add(plan).unwrap(), ["models 2/models 2"]);
    assert!(!project.0.join("models 2/models 2/models 2").exists());
    assert!(catalog.plan_copy(&["nothing"], "").is_err());
    assert!(catalog.plan_copy(&["models"], "nowhere").is_err());
}

#[test]
fn files_from_elsewhere_bring_what_they_need() {
    let (project, other) = (forest(), Project::new());
    other.write(
        "things/lamp.gltf",
        MODEL.replace("tree.bin", "parts/lamp.bin"),
    );
    other.write("things/parts/lamp.bin", "1234");
    other.write("textures/oak bark.png", include_bytes!("media/a.png"));
    other.write("spare.png", "another one");
    other.write("set/.hidden", "x");
    other.write("set/deep/a.txt", "a");
    fs::create_dir_all(other.0.join("set/empty")).unwrap();
    let first = project.files();
    let mut catalog = project.open();
    let outside = |path: &str| other.0.join(path);

    let from = [
        outside("things/lamp.gltf"),
        outside("spare.png"),
        outside("set"),
        outside("gone.png"),
    ];
    let plan = catalog.plan_import(&from, "textures").unwrap();
    let news = news(&plan);
    let lines: Vec<&str> = news.lines().collect();
    assert_eq!(
        lines,
        [
            "renamed spare.png: textures/spare 2.png",
            // It has the name and content of the one that is there.
            "same oak bark.png: textures/oak bark.png",
            "brought lamp.gltf: textures/parts/lamp.bin",
            lines[3],
            // It comes along as it is.
            "damaged spare 2.png: not an image that can be read, or damaged",
        ],
        "{news}"
    );
    assert!(lines[3].starts_with("skipped gone.png: "), "{news}");
    let added = catalog.add(plan).unwrap();
    assert_eq!(
        added,
        [
            "textures/parts",
            "textures/set",
            "textures/lamp.gltf",
            "textures/spare 2.png"
        ]
    );
    assert_eq!(
        catalog.uses("textures/lamp.gltf"),
        ["textures/oak bark.png", "textures/parts/lamp.bin"]
    );
    assert_eq!(project.read("textures/set/deep/a.txt"), "a");
    assert!(project.0.join("textures/set/empty").is_dir());
    assert!(!project.0.join("textures/set/.hidden").exists());
    assert_eq!(project.read("textures/spare 2.png"), "another one");

    // The same again: everything is there.
    let plan = catalog.plan_import(&from[..1], "textures").unwrap();
    assert!(plan.files().len() <= 1, "{plan:?}");
    let added: Vec<&str> = added.iter().map(String::as_str).collect();
    catalog.remove(&added).unwrap();
    assert!(project.files() == first);
}

#[test]
fn importing_the_folder_around_the_project_is_refused() {
    let around = Project::new();
    around.write("game/a.txt", "a");
    fs::create_dir_all(around.0.join("game/in")).unwrap();
    let mut catalog = Catalog::open(&around.0.join("game"), Vec::new()).unwrap();
    catalog.refresh().unwrap();
    let plan = catalog
        .plan_import(std::slice::from_ref(&around.0), "in")
        .unwrap();
    assert!(plan.is_empty());
    assert_eq!(plan.skipped.len(), 1, "{plan:?}");

    // The project may have been opened by another name than the disk has for it.
    #[cfg(unix)]
    {
        let other = Project::new();
        let link = other.0.join("link");
        std::os::unix::fs::symlink(around.0.join("game"), &link).unwrap();
        let mut catalog = Catalog::open(&link, Vec::new()).unwrap();
        catalog.refresh().unwrap();
        let from = std::slice::from_ref(&around.0);
        let plan = catalog.plan_import(from, "in").unwrap();
        assert!(plan.is_empty());
        assert_eq!(plan.skipped.len(), 1, "{plan:?}");
    }
}

#[test]
fn additions_come_completely_or_not_at_all() {
    let (project, other) = (forest(), Project::new());
    for name in ["a", "b", "c"] {
        other.write(&format!("{name}.txt"), name);
    }
    let from = ["a.txt", "b.txt", "c.txt"].map(|name| other.0.join(name));
    let mut catalog = project.open();
    let first = project.files();
    let plan = catalog.plan_import(&from, "").unwrap();
    // One of them goes away between the plan and the work.
    fs::remove_file(&from[1]).unwrap();
    assert!(catalog.add(plan).is_err());
    assert!(project.files() == first);

    other.write("b.txt", "b");
    let plan = catalog.plan_import(&from, "").unwrap();
    // Somebody else makes a file with one of the names.
    project.write("c.txt", "mine");
    assert!(catalog.add(plan).is_err());
    assert_eq!(project.read("c.txt"), "mine");
    assert!(!project.0.join("a.txt").exists());
}

#[test]
fn a_new_version_takes_the_place_of_a_file_from_elsewhere() {
    let (project, other) = (Project::new(), Project::new());
    fs::create_dir_all(project.0.join("things")).unwrap();
    other.write("work/cup.txt", "a cup");
    other.set_time("work/cup.txt", 1000);
    let from = other.0.canonicalize().unwrap().join("work/cup.txt");
    let mut catalog = project.open();
    let plan = catalog
        .plan_import(std::slice::from_ref(&from), "things")
        .unwrap();
    assert_eq!(catalog.add(plan).unwrap(), ["things/cup.txt"]);
    let first = Origin::of(&from).unwrap();
    assert_eq!(catalog.origin_of("things/cup.txt"), Some(&first));
    assert!(catalog.outdated().is_empty());
    // The way to it does not say where the project is.
    let kept = project.read(&format!("{FOLDER}/origins.json"));
    assert!(kept.contains("\"../"), "{kept}");
    assert!(
        !kept.contains(std::env::temp_dir().to_str().unwrap()),
        "{kept}"
    );

    // A level holds its hash.
    let hash = sha256_hex(b"a cup");
    project.write("yard.bslevel", format!("things/cup.txt {hash}\n"));
    catalog.refresh().unwrap();

    // It moves here, by hand and with the list, and is found again after a new start.
    fs::rename(project.0.join("things/cup.txt"), project.0.join("mug.txt")).unwrap();
    catalog.refresh().unwrap();
    let plan = catalog.plan_move(&[("mug.txt", "things/mug.txt")]).unwrap();
    catalog.carry_out(plan).unwrap();
    project.write("yard.bslevel", format!("things/mug.txt {hash}\n"));
    let mut catalog = project.open();
    assert_eq!(catalog.origin_of("things/mug.txt"), Some(&first));
    assert_eq!(catalog.origin_of("things/cup.txt"), None);
    assert!(catalog.outdated().is_empty());

    // It changes there.
    other.write("work/cup.txt", "a mug");
    other.set_time("work/cup.txt", 2000);
    let changed = catalog.scan().run().unwrap();
    assert!(changed.changed);
    catalog.apply(changed).unwrap();
    assert_eq!(catalog.outdated(), ["things/mug.txt"]);
    assert!(!catalog.scan().run().unwrap().changed, "told once");
    let before = project.files();
    let second = Origin::of(&from).unwrap();
    let new = |data: &str, origin: &Origin| {
        vec![NewVersion {
            path: "things/mug.txt".to_owned(),
            data: data.into(),
            origin: origin.clone(),
        }]
    };
    let plan = catalog.plan_versions(new("a mug", &second)).unwrap();
    let touched: Vec<&str> = plan.updated().collect();
    assert_eq!(touched, ["things/mug.txt", "yard.bslevel"]);
    let undo = catalog.carry_out(plan).unwrap();
    assert_eq!(project.read("things/mug.txt"), "a mug");
    let level = format!("things/mug.txt {}\n", sha256_hex(b"a mug"));
    assert_eq!(project.read("yard.bslevel"), level);
    assert!(catalog.outdated().is_empty());
    let after = project.files();

    // Back, and there again.
    let redo = catalog.carry_out(undo).unwrap();
    assert!(project.files() == before);
    assert_eq!(catalog.origin_of("things/mug.txt"), Some(&first));
    assert_eq!(catalog.outdated(), ["things/mug.txt"]);
    catalog.carry_out(redo).unwrap();
    assert!(project.files() == after);

    // Saved again without a change: only the time is taken over.
    other.set_time("work/cup.txt", 3000);
    catalog.refresh().unwrap();
    assert_eq!(catalog.outdated(), ["things/mug.txt"]);
    let third = Origin::of(&from).unwrap();
    let plan = catalog.plan_versions(new("a mug", &third)).unwrap();
    assert_eq!(plan.updated().count(), 0);
    assert!(!plan.is_empty());
    catalog.carry_out(plan).unwrap();
    assert!(project.files() == after);
    assert!(catalog.outdated().is_empty());

    // What somebody changed in the meantime is not lost.
    let plan = catalog.plan_versions(new("a glass", &third)).unwrap();
    project.write("things/mug.txt", "painted over");
    assert!(catalog.carry_out(plan).is_err());
    assert_eq!(project.read("things/mug.txt"), "painted over");

    // One that is gone there has nothing new, and a file of one's own has no origin.
    fs::remove_file(&from).unwrap();
    catalog.refresh().unwrap();
    assert!(catalog.outdated().is_empty());
    catalog.remove(&["things/mug.txt"]).unwrap();
    other.write("mug.txt", "another");
    let plan = catalog
        .plan_import(&[other.0.join("mug.txt")], "things")
        .unwrap();
    catalog.add(plan).unwrap();
    let origin = catalog.origin_of("things/mug.txt").unwrap();
    assert!(origin.path.ends_with("mug.txt") && !origin.path.ends_with("work/mug.txt"));
}

#[test]
fn a_file_that_needs_others_does_not_come_again_alone() {
    let (project, other) = (forest(), Project::new());
    other.write("lamp.gltf", MODEL.replace("tree.bin", "lamp.bin"));
    other.write("lamp.bin", "1234");
    let mut catalog = project.open();
    let plan = catalog
        .plan_import(&[other.0.join("lamp.gltf")], "models")
        .unwrap();
    catalog.add(plan).unwrap();
    assert!(catalog.get("models/lamp.gltf").is_some());
    assert!(catalog.origin_of("models/lamp.gltf").is_none());
    assert!(catalog.origin_of("models/lamp.bin").is_some());
}
