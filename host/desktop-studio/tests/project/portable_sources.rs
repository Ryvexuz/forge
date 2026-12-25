//! Portable export of a project that links to files outside its folder: the
//! copies travel with it, the originals are only read, and a source that cannot
//! be carried stops the export without leaving a folder.
use crate::scratch;
use foundation::path::Canonical as _;

use agent_api::asset_gen::adapters::http::base64_decode;
use desktop_studio::{
    DesktopStudioApp as App,
    dcc_stage::UsdBackendKind,
    geo_real_import::{
        GEO_IMPORTED_TERRAIN_DOC_KEY, GeoImportConfig, PrintMapOptions, run_geo_real_pipeline,
    },
    media_workspace::MediaWorkspaceConfig,
    session::export_portable_project,
    studio_shell::StudioId,
};
use gis_core::gdal_native::{GdalDataType, GdalRuntime, RasterSpec};
use mediaio::{
    codec::{CodecRegistry, ColorMetadata, Rational, VideoCodec, VideoStreamConfig},
    pipeline::MediaStreamWriter,
    video::VideoFrame,
    yuv::rgb_to_yuv_bt709_limited,
};
use nodegraph::graph::NodeId;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        Self(
            scratch::create_dir(std::env::temp_dir(), "portable sources")
                .canonical()
                .unwrap(),
        )
    }

    fn folder(&self, name: &str) -> PathBuf {
        let folder = self.0.join(name);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Exports `project` to a new folder `name` and returns that folder.
    fn export(&self, project: &Path, name: &str) -> PathBuf {
        let destination = self.0.join(name);
        export_portable_project(project, &destination).unwrap();
        destination
    }

    fn refused(&self, project: &Path, expected: &[&str]) {
        let destination = self.0.join("refused");
        let error = export_portable_project(project, &destination).unwrap_err();
        for part in expected {
            assert!(error.contains(part), "missing {part:?} in {error}");
        }
        assert!(!destination.exists(), "left a partial export: {error}");
        let staged: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.contains("portable") && name.starts_with('.'))
            .collect();
        assert!(staged.is_empty(), "left staging folders: {staged:?}");
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every file below `folder` with its content, named with `/` as projects
/// record them.
fn tree(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name: Vec<_> = path
                    .strip_prefix(folder)
                    .unwrap()
                    .components()
                    .map(|part| part.as_os_str().to_str().unwrap())
                    .collect();
                files.insert(name.join("/"), fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn copies(folder: &Path) -> Vec<String> {
    tree(&folder.join("sources")).into_keys().collect()
}

fn open(folder: &Path) -> App {
    let mut app = App::new_cpu_preview();
    let report = app
        .open_project_checked(&folder.join("edit.bsproject"))
        .unwrap();
    assert!(report.is_clean(), "{report}");
    app.select_studio(StudioId::Media);
    app
}

// ---------------------------------------------------------------------------
// Imported terrain

/// A 5 by 4 GeoTIFF whose georeferencing lives in a world file and `.aux.xml`.
fn write_dem(path: &Path, rise: i16) {
    let gdal = GdalRuntime::global().unwrap();
    let mut file = gdal
        .create_raster(
            "GTiff",
            path,
            RasterSpec {
                width: 5,
                height: 4,
                bands: 1,
                data_type: GdalDataType::Int16,
            },
            &["PROFILE=BASELINE", "TFW=YES"],
        )
        .unwrap();
    file.set_spatial_ref(&gdal.srs_from_epsg(32610).unwrap())
        .unwrap();
    file.set_geo_transform(&[595_600., 20., 0., 5_181_130., 0., -20.])
        .unwrap();
    let pixels: Vec<i16> = (0..20).map(|i| 100 + i * rise).collect();
    file.band(1)
        .unwrap()
        .write_i16(0, 0, 5, 4, &pixels)
        .unwrap();
    file.flush_cache().unwrap();
    file.close().unwrap();
}

/// A saved project with imported terrain. Returns the project and its DEM.
fn terrain(root: &Root) -> (PathBuf, PathBuf) {
    let dem = root.folder("survey data").join("north ridge.tif");
    write_dem(&dem, 1);
    let mut app = App::new_cpu_preview();
    run_geo_real_pipeline(
        &GeoImportConfig::new(dem.clone(), vec![]),
        &PrintMapOptions {
            width: 480,
            height: 360,
            ..Default::default()
        },
        &mut app.workspace.context.doc,
    )
    .unwrap();
    assert!(app.sync_remembered_geo_terrain_doc().unwrap());
    let project = root.folder("My Project").join("edit.bsproject");
    app.save_project_as(&project).unwrap();
    (project, dem)
}

/// Opens the project in `folder` and reads its terrain from the copy there.
#[track_caller]
fn assert_terrain(folder: &Path, run: &str) {
    let mut app = open(folder);
    let saved = app.remembered_geo_terrain().unwrap().unwrap();
    assert_eq!(
        saved.dem_path,
        folder.join("sources/north ridge/north ridge.tif")
    );
    let reply = app.run_geo_live_terrain(run, None).unwrap();
    for part in ["identity=verified", "crs=EPSG:32610"] {
        assert!(reply.contains(part), "{reply}");
    }
}

#[test]
fn imported_terrain_travels_with_its_world_file() {
    let root = Root::new();
    let (project, dem) = terrain(&root);
    let before = tree(dem.parent().unwrap());
    assert!(
        before.contains_key("north ridge.tfw"),
        "{:?}",
        before.keys()
    );
    let exported = root.export(&project, "Portable copy");
    assert_eq!(tree(dem.parent().unwrap()), before);
    let names: Vec<_> = before.keys().map(|n| format!("north ridge/{n}")).collect();
    assert_eq!(copies(&exported), names);

    let moved = root.0.join("moved elsewhere");
    fs::rename(&exported, &moved).unwrap();
    fs::remove_dir_all(root.0.join("survey data")).unwrap();
    fs::remove_dir_all(root.0.join("My Project")).unwrap();
    assert_terrain(&moved, "first");

    // A live run records the absolute path. Saving makes it relative again.
    let mut app = open(&moved);
    app.run_geo_live_terrain("saved", None).unwrap();
    app.save_project().unwrap();
    let again = root.0.join("moved again");
    fs::rename(&moved, &again).unwrap();
    assert_terrain(&again, "second");

    let second = root.export(&again.join("edit.bsproject"), "exported again");
    assert_eq!(copies(&second), names);

    // Saved outside the folder, the path still reaches the copy.
    let mut app = open(&second);
    let elsewhere = root.folder("elsewhere").join("edit.bsproject");
    app.save_project_as(&elsewhere).unwrap();
    let mut app = App::new_cpu_preview();
    app.open_project(&elsewhere).unwrap();
    let saved = app.remembered_geo_terrain().unwrap().unwrap();
    assert_eq!(
        saved.dem_path,
        second.join("sources/north ridge/north ridge.tif")
    );

    fs::remove_dir_all(&again).unwrap();
    assert_terrain(&second, "third");
    let copy = second.join("sources/north ridge/north ridge.tfw");
    fs::write(copy, "damaged").unwrap();
    let report = App::new_cpu_preview()
        .open_project_checked(&second.join("edit.bsproject"))
        .unwrap();
    assert_eq!(report.issues.len(), 1, "{report}");
}

#[test]
fn a_changed_missing_or_virtual_dem_stops_the_export() {
    let root = Root::new();
    let (project, dem) = terrain(&root);
    let name = dem.to_str().unwrap();
    write_dem(&dem, 2);
    root.refused(&project, &["imported terrain DEM", name, "changed since"]);
    fs::write(&dem, "<VRTDataset rasterXSize=\"5\" rasterYSize=\"4\"/>").unwrap();
    root.refused(&project, &["imported terrain DEM", name, "virtual raster"]);
    fs::remove_file(&dem).unwrap();
    root.refused(&project, &["imported terrain DEM", name, "missing"]);

    let mut app = App::new_cpu_preview();
    app.set_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY, "corrupted".into())
        .unwrap();
    let project = root.folder("broken").join("edit.bsproject");
    app.save_project_as(&project).unwrap();
    root.refused(&project, &["'geo_imported_terrain' invalid"]);
}

// ---------------------------------------------------------------------------
// Media footage

const CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 128,
    height: 72,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 1 << 20,
};

fn colour(tag: u8, n: u8) -> [u8; 3] {
    [tag, 30 + n * 4, 220 - n * 4]
}

/// Two seconds of lossless footage whose pixels name the file and frame.
fn write_video(path: &Path, tag: u8) {
    let (w, h) = (128, 72);
    let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, w, h, 24);
    config.time_base = Rational::new(1, 24);
    config.color = Some(ColorMetadata {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    });
    let mut writer = MediaStreamWriter::create_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        Some("matroska"),
        Some(&config),
        None,
    )
    .unwrap();
    for n in 0..48 {
        let [r, g, b] = colour(tag, n);
        let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
        writer
            .write_video_frame(&VideoFrame {
                width: w,
                height: h,
                y: vec![y; (w * h) as usize],
                u: vec![u; (w * h / 4) as usize],
                v: vec![v; (w * h / 4) as usize],
                pts: i64::from(n),
            })
            .unwrap();
    }
    writer.finish().unwrap();
}

fn write_wave(path: &Path) {
    let pcm: Vec<i16> = (0..96_000).map(|i| (i % 4_000) as i16).collect();
    fs::write(path, mediaio::encode_pcm16_stereo_wav_bytes(48_000, &pcm)).unwrap();
}

/// The picture at `sec` seconds is frame `n` of the file tagged `tag`.
#[track_caller]
fn assert_frame(app: &mut App, sec: f32, tag: u8, n: u8) {
    app.workspace.interactive.media.scrub_to(sec);
    let frame = app.media_workspace_frame().expect("decode footage");
    let at = (frame.height / 2 * frame.width + frame.width / 2) as usize;
    let got = frame.rgba[at];
    assert!(
        got[..3]
            .iter()
            .zip(colour(tag, n))
            .all(|(a, b)| a.abs_diff(b) <= 3),
        "at {sec} s: got {got:?}, want {:?}",
        colour(tag, n)
    );
}

/// A sound whose name the export must change, and the name of its copy. Both
/// systems hold `%`; only Linux can hold `?` and a device name.
const SOUND: (&str, &str) = if cfg!(windows) {
    ("take%.wav", "take_.wav")
} else {
    ("NUL.take?.wav", "_NUL.take_.wav")
};

/// The copies of an [`edit`] project: the sound and these, in order.
fn with_sound<'a>(others: &[&'a str]) -> Vec<&'a str> {
    let mut names = others.to_vec();
    names.push(SOUND.1);
    names.sort_unstable();
    names
}

/// Clip 1, split after one second, and clip 2 show two different files that
/// are both called `shot.mkv`. Clip 3 plays [`SOUND`].
struct Edit {
    project: PathBuf,
    sources: [PathBuf; 3],
}

fn edit(root: &Root) -> Edit {
    let first = root.folder("raw footage").join("shot.mkv");
    let second = root.folder("other take").join("shot.mkv");
    let sound = root.folder("sound").join(SOUND.0);
    write_video(&first, 40);
    write_video(&second, 160);
    write_wave(&sound);
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.open_media_workspace_with(CONFIG).unwrap();
    for (clip, file) in [(1, &first), (2, &second), (3, &sound)] {
        app.bind_media_clip(clip, file).unwrap();
    }
    let media = &mut app.workspace.interactive.media;
    media.selected_clip_idx = 0;
    media.scrub_to(1.0);
    assert!(media.split_selected_at_playhead());
    assert_eq!(app.media_footage().len(), 4);
    let project = root.folder("My Project").join("edit.bsproject");
    app.save_project_as(&project).unwrap();
    Edit {
        project,
        sources: [first, second, sound],
    }
}

#[track_caller]
fn assert_plays(app: &mut App, folder: &Path) {
    let footage = app.media_footage();
    for clip in &footage {
        assert_eq!(clip.problem, None, "clip {}", clip.clip_id);
        assert!(
            clip.footage.path.starts_with(folder.join("sources")),
            "{}",
            clip.footage.path.display()
        );
    }
    assert_frame(app, 10.0 / 24.0, 40, 10);
    assert_frame(app, 1.0 + 5.0 / 24.0, 40, 29);
    assert_frame(app, 4.5 + 7.0 / 24.0, 160, 7);
    assert!(app.media_workspace().unwrap().mixer().is_ok());
    assert!(!app.project_is_dirty());
}

#[test]
fn footage_travels_with_the_project_and_the_originals_are_untouched() {
    let root = Root::new();
    let edit = edit(&root);
    let before: Vec<_> = edit.sources.iter().map(|p| fs::read(p).unwrap()).collect();
    let project = tree(edit.project.parent().unwrap());

    let exported = root.export(&edit.project, "Portable copy");
    assert_eq!(tree(edit.project.parent().unwrap()), project);
    for (path, content) in edit.sources.iter().zip(&before) {
        assert_eq!(&fs::read(path).unwrap(), content);
    }
    // The split clip shares one copy, and equal names get a number.
    assert_eq!(copies(&exported), with_sound(&["shot-2.mkv", "shot.mkv"]));

    let moved = root.0.join("moved elsewhere");
    fs::rename(&exported, &moved).unwrap();
    for folder in ["My Project", "raw footage", "other take", "sound"] {
        fs::remove_dir_all(root.0.join(folder)).unwrap();
    }
    let mut app = open(&moved);
    assert!(
        !app.mode_status.contains("external media"),
        "{}",
        app.mode_status
    );
    assert_plays(&mut app, &moved);

    // Saving keeps the copies relative, so the folder can move again.
    app.save_project().unwrap();
    let again = root.0.join("moved again");
    if cfg!(windows) {
        // Windows does not move a folder with open files below it, so the app
        // that is playing them has to close first.
        let refused = fs::rename(&moved, &again).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        drop(app);
    }
    fs::rename(&moved, &again).unwrap();
    assert_plays(&mut open(&again), &again);

    // A single-file copy in the same folder keeps them relative too.
    let mut app = open(&again);
    app.save_project_as(&again.join("single.bssession"))
        .unwrap();
    let third = root.0.join("moved a third time");
    drop(app);
    fs::rename(&again, &third).unwrap();
    let mut single = App::new_cpu_preview();
    single
        .open_project(&third.join("single.bssession"))
        .unwrap();
    single.select_studio(StudioId::Media);
    assert_plays(&mut single, &third);

    let second = root.export(&third.join("edit.bsproject"), "exported again");
    drop(single);
    fs::remove_dir_all(&third).unwrap();
    assert_eq!(copies(&second), with_sound(&["shot-2.mkv", "shot.mkv"]));
    let mut app = open(&second);
    assert_plays(&mut app, &second);

    // A copy nothing links to any more is left behind.
    assert!(app.unbind_media_clip(2).unwrap());
    app.save_project().unwrap();
    let third = root.export(&second.join("edit.bsproject"), "without the take");
    assert_eq!(copies(&third), with_sound(&["shot.mkv"]));
    assert_eq!(open(&third).media_footage().len(), 3);
}

#[test]
fn a_damaged_copy_is_reported_on_open_and_not_exported_again() {
    let root = Root::new();
    let edit = edit(&root);
    let exported = root.export(&edit.project, "Portable copy");
    let copy = exported.join("sources/shot.mkv");
    let mut bytes = fs::read(&copy).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    fs::write(&copy, bytes).unwrap();

    let mut app = App::new_cpu_preview();
    let report = app
        .open_project_checked(&exported.join("edit.bsproject"))
        .unwrap();
    assert_eq!(report.intact, 2, "{report}");
    assert_eq!(report.issues.len(), 1, "{report}");
    assert_eq!(report.issues[0].record.path(), "sources/shot.mkv");
    assert!(
        app.mode_status.contains("sources/shot.mkv has changed"),
        "{}",
        app.mode_status
    );
    root.refused(
        &exported.join("edit.bsproject"),
        &["sources/shot.mkv", "differs from the artifact index"],
    );
}

#[test]
fn a_source_that_cannot_be_copied_stops_the_export() {
    let root = Root::new();
    let edit = edit(&root);
    let file = &edit.sources[1];
    let name = file.to_str().unwrap();
    let kept = root.0.join("kept.mkv");
    fs::rename(file, &kept).unwrap();
    root.refused(&edit.project, &["media clip 2", name, "missing"]);

    fs::create_dir(file).unwrap();
    root.refused(&edit.project, &["media clip 2", name, "not a regular file"]);
    fs::remove_dir(file).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        symlink(&kept, file).unwrap();
        root.refused(&edit.project, &["media clip 2", name, "links refused"]);
        fs::remove_file(file).unwrap();

        fs::copy(&kept, file).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
        // A superuser can read it anyway.
        if fs::File::open(file).is_err() {
            root.refused(&edit.project, &["media clip 2", name, "denied"]);
        }
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    }
}

#[test]
fn a_playlist_is_not_carried_as_footage() {
    let root = Root::new();
    let folder = root.folder("playlist");
    write_video(&folder.join("part.mkv"), 40);
    let list = folder.join("list.ffconcat");
    fs::write(&list, "ffconcat version 1.0\nfile part.mkv\n").unwrap();
    let mut app = App::new_cpu_preview();
    app.bind_media_clip(1, &list).unwrap();
    let project = folder.join("edit.bsproject");
    app.save_project_as(&project).unwrap();
    root.refused(
        &project,
        &["media clip 1", "list.ffconcat", "list of other files"],
    );
}

// ---------------------------------------------------------------------------
// DCC stage

fn fixture(path: &str) -> String {
    let forge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    forge.join(path).to_str().unwrap().to_owned()
}

/// The biped rig with its buffer and a texture in files beside it.
fn write_rig(path: &Path) {
    let text = fs::read_to_string(fixture(
        "platform/animation-core/tests/fixtures/rigged_biped.gltf",
    ))
    .unwrap();
    let start = text.find("data:").unwrap();
    let data = &text[start..start + text[start..].find('"').unwrap()];
    let buffer = base64_decode(data.split_once(";base64,").unwrap().1).unwrap();
    let folder = path.parent().unwrap();
    for beside in ["geometry", "textures"] {
        fs::create_dir_all(folder.join(beside)).unwrap();
    }
    fs::write(folder.join("geometry/hero data.bin"), buffer).unwrap();
    fs::write(folder.join("textures/skin.png"), "skin").unwrap();
    let text = text.replace(data, "geometry/hero%20data.bin").replacen(
        '{',
        r#"{"images":[{"uri":"textures/skin.png"}],"#,
        1,
    );
    fs::write(path, text).unwrap();
}

/// The Khronos box, naming a texture beside it.
fn write_character(path: &Path) {
    let glb = fs::read(fixture(
        "domains/render/render/tests/fixtures/khronos/Box/Box.glb",
    ))
    .unwrap();
    let length = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let mut json = String::from_utf8(glb[20..20 + length].to_vec())
        .unwrap()
        .replacen('{', r#"{"images":[{"uri":"coat.png"}],"#, 1)
        .into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let rest = &glb[20 + length..];
    let mut out = b"glTF".to_vec();
    for word in [2, (20 + json.len() + rest.len()) as u32, json.len() as u32] {
        out.extend(word.to_le_bytes());
    }
    out.extend(b"JSON");
    out.extend(json);
    out.extend(rest);
    fs::write(path, out).unwrap();
    fs::write(path.with_file_name("coat.png"), "coat").unwrap();
}

const STAGE_COPIES: [&str; 6] = [
    "hero-2/coat.png",
    "hero-2/hero.glb",
    "hero/geometry/hero data.bin",
    "hero/hero.gltf",
    "hero/textures/skin.png",
    "quad.usda",
];

/// A saved project whose stage holds a rig, a character and a USD layer.
fn stage(root: &Root) -> PathBuf {
    let rig = root.folder("models/rig").join("hero.gltf");
    let character = root.folder("models/cast").join("hero.glb");
    let set = root.folder("sets").join("quad.usda");
    write_rig(&rig);
    write_character(&character);
    fs::copy(
        fixture("core/scene/tests/fixtures/usd/transforms.usda"),
        &set,
    )
    .unwrap();
    let mut app = App::new_cpu_preview();
    app.dcc_stage_inspect_usd(&set, Some(UsdBackendKind::PureRust), Some(12.0))
        .unwrap();
    app.dcc_stage_load_rig_gltf(&rig).unwrap();
    app.dcc_stage_load_open_character(&character).unwrap();
    let project = root.folder("My Project").join("edit.bsproject");
    app.save_project_as(&project).unwrap();
    project
}

/// Opens the project in `folder` and uses all three sources from the copies.
#[track_caller]
fn assert_stage(folder: &Path) {
    let mut app = open(folder);
    assert!(!app.project_is_dirty());
    let session = app.dcc_stage_session().unwrap();
    for (path, copy) in [
        (&session.state.rig_asset_path, "hero/hero.gltf"),
        (&session.state.character_asset_path, "hero-2/hero.glb"),
        (&session.state.usd_stage_path, "quad.usda"),
    ] {
        let path = Path::new(path.as_deref().unwrap());
        assert_eq!(path, folder.join("sources").join(copy));
    }
    let status = session.status_summary();
    for problem in ["unverified", "missing", "changed", "not loaded", "invalid"] {
        assert!(!status.contains(problem), "{status}");
    }
    session.extract_rig_geometry().unwrap();
    session.extract_character_geometry().unwrap();
    assert!(session.extract_usd_geometry().is_some(), "{status}");
}

#[test]
fn stage_sources_travel_with_the_files_they_read() {
    let root = Root::new();
    let project = stage(&root);
    let originals = [tree(&root.0.join("models")), tree(&root.0.join("sets"))];
    let exported = root.export(&project, "Portable copy");
    assert_eq!(
        [tree(&root.0.join("models")), tree(&root.0.join("sets"))],
        originals
    );
    assert_eq!(copies(&exported), STAGE_COPIES);

    let moved = root.0.join("moved elsewhere");
    fs::rename(&exported, &moved).unwrap();
    for folder in ["My Project", "models", "sets"] {
        fs::remove_dir_all(root.0.join(folder)).unwrap();
    }
    assert_stage(&moved);

    // Saving keeps the copies relative, so the folder can move again.
    open(&moved).save_project().unwrap();
    let again = root.0.join("moved again");
    fs::rename(&moved, &again).unwrap();
    assert_stage(&again);

    let second = root.export(&again.join("edit.bsproject"), "exported again");
    fs::remove_dir_all(&again).unwrap();
    assert_eq!(copies(&second), STAGE_COPIES);
    assert_stage(&second);

    fs::write(second.join("sources/hero/textures/skin.png"), "other").unwrap();
    let report = App::new_cpu_preview()
        .open_project_checked(&second.join("edit.bsproject"))
        .unwrap();
    assert_eq!(report.issues.len(), 1, "{report}");
    root.refused(
        &second.join("edit.bsproject"),
        &[
            "sources/hero/textures/skin.png",
            "differs from the artifact",
        ],
    );
}

#[test]
fn a_stage_source_that_cannot_be_carried_stops_the_export() {
    let root = Root::new();
    let folder = root.folder("broken");
    let project = folder.join("edit.bsproject");
    let stage = |usd: Option<&Path>, rig: Option<&Path>| {
        let path = |p: &Path| p.to_str().unwrap().to_owned();
        let mut app = App::new_cpu_preview();
        let state = &mut app.dcc_stage_session().unwrap().state;
        state.usd_stage_path = usd.map(path);
        state.rig_asset_path = rig.map(path);
        // Each case is a new project under the same name.
        let _ = fs::remove_file(&project);
        app.save_project_as(&project).unwrap();
    };

    let set = folder.join("set.usda");
    for layered in [
        "#usda 1.0\n(\n    subLayers = [@./other.usda@]\n)\n",
        "#usda 1.0\ndef \"a\" (\n    prepend references = @other.usda@\n)\n{\n}\n",
        "#usda 1.0\ndef \"a\"\n{\n    asset inputs:file = @skin.png@\n}\n",
    ] {
        fs::write(&set, layered).unwrap();
        stage(Some(&set), None);
        root.refused(&project, &["DCC stage usd", "other layers or textures"]);
    }
    fs::write(&set, b"PXR-USDC\0\0").unwrap();
    root.refused(&project, &["DCC stage usd", "not a text .usda"]);
    fs::remove_file(&set).unwrap();
    root.refused(&project, &["DCC stage usd", "set.usda", "missing"]);

    let rig = root.folder("broken/rig").join("hero.gltf");
    stage(None, Some(&rig));
    root.refused(&project, &["DCC stage rig", "hero.gltf", "missing"]);
    write_rig(&rig);
    let text = fs::read_to_string(&rig).unwrap();
    fs::copy(
        rig.with_file_name("geometry/hero data.bin"),
        folder.join("outside.bin"),
    )
    .unwrap();
    fs::write(
        &rig,
        text.replace("geometry/hero%20data.bin", "../outside.bin"),
    )
    .unwrap();
    root.refused(&project, &["DCC stage rig", "not inside its folder"]);
    fs::write(&rig, text).unwrap();
    fs::remove_file(rig.with_file_name("textures/skin.png")).unwrap();
    root.refused(&project, &["DCC stage rig", "missing texture", "skin.png"]);
}

// ---------------------------------------------------------------------------
// Linked material groups

/// The one output port of a linked group node.
fn output(app: &mut App, node: NodeId) -> String {
    let reply = app
        .run_script_text(&format!("graph_ports {}", node.0))
        .unwrap()
        .queries
        .remove(0)
        .1;
    reply.split_once(";out=").unwrap().1.to_owned()
}

/// A saved project whose material links slot 4, which links slot 3. Returns
/// the project and the painted pixels.
fn grouped(root: &Root) -> (PathBuf, Vec<[u8; 4]>) {
    let folder = root.folder("My Project");
    // Each graph is authored in an app of its own, as one draft is open at a time.
    let author = || {
        let mut app = App::new_cpu_preview();
        app.set_material_library_dir(&folder);
        app
    };
    let mut app = author();
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.25
         graph_add image.invert 200 0
         graph_connect 0 1 a",
    )
    .unwrap();
    app.save_linked_material_slot(3, &[NodeId(0), NodeId(1)])
        .unwrap();
    let mut app = author();
    app.run_script_text("graph_new\ngraph_add image.invert 200 0")
        .unwrap();
    let inner = app.insert_linked_material_slot(3, None).unwrap();
    let port = output(&mut app, inner);
    app.run_script_text(&format!("graph_connect {} {port} 0 a", inner.0))
        .unwrap();
    app.save_linked_material_slot(4, &[NodeId(0), inner])
        .unwrap();
    let mut app = author();
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.1
         graph_add image.blend 400 0 1.0
         graph_connect 0 1 a",
    )
    .unwrap();
    let outer = app.insert_linked_material_slot(4, None).unwrap();
    let port = output(&mut app, outer);
    app.run_script_text(&format!(
        "graph_connect {} {port} 1 b\ngraph_assign 1 0",
        outer.0
    ))
    .unwrap();
    let project = folder.join("edit.bsproject");
    app.save_project_as(&project).unwrap();
    (project, app.workspace.interactive.paint.pixels.clone())
}

#[test]
fn linked_groups_travel_with_the_material() {
    let root = Root::new();
    let (project, pixels) = grouped(&root);
    let groups = |folder: &Path| -> Vec<String> {
        tree(folder)
            .into_keys()
            .filter(|name| name.ends_with(".bsg"))
            .collect()
    };
    let names = ["material-03.bsg", "material-04.bsg"];
    let exported = root.export(&project, "Portable copy");
    assert_eq!(groups(&exported), names);

    let moved = root.0.join("moved elsewhere");
    fs::rename(&exported, &moved).unwrap();
    fs::remove_dir_all(root.0.join("My Project")).unwrap();
    assert_eq!(open(&moved).workspace.interactive.paint.pixels, pixels);

    let second = root.export(&moved.join("edit.bsproject"), "exported again");
    fs::remove_dir_all(&moved).unwrap();
    assert_eq!(groups(&second), names);
    assert_eq!(open(&second).workspace.interactive.paint.pixels, pixels);

    let group = second.join("material-03.bsg");
    let text = fs::read_to_string(&group).unwrap();
    let edited = text.replace("value=0.25", "value=0.85");
    assert_ne!(edited, text);
    fs::write(&group, edited).unwrap();
    assert!(
        App::new_cpu_preview()
            .open_project_checked(&second.join("edit.bsproject"))
            .is_err()
    );
    root.refused(&second.join("edit.bsproject"), &[]);
    fs::remove_file(&group).unwrap();
    root.refused(&second.join("edit.bsproject"), &["material-03.bsg"]);
}

// ---------------------------------------------------------------------------
// Linked folders

/// Moves `folder` to another drive and leaves a link to it in its place.
#[cfg(unix)]
fn move_behind_link(root: &Root, folder: &str) -> PathBuf {
    let real = root.folder("drive").join(folder);
    fs::rename(root.0.join(folder), &real).unwrap();
    std::os::unix::fs::symlink(&real, root.0.join(folder)).unwrap();
    real
}

/// Removes the drive and the links to it, so only the export is left.
#[cfg(unix)]
fn unplug(root: &Root, folders: &[&str]) {
    for folder in folders {
        fs::remove_file(root.0.join(folder)).unwrap();
    }
    fs::remove_dir_all(root.0.join("drive")).unwrap();
}

/// Replaces `file` with a link to its content, for as long as `check` runs.
#[cfg(unix)]
fn as_link(file: &Path, check: impl FnOnce()) {
    let kept = file.with_extension("kept");
    fs::rename(file, &kept).unwrap();
    std::os::unix::fs::symlink(&kept, file).unwrap();
    check();
    fs::remove_file(file).unwrap();
    fs::rename(&kept, file).unwrap();
}

#[cfg(unix)]
#[test]
fn footage_behind_a_linked_folder_is_carried() {
    let root = Root::new();
    let edit = edit(&root);
    move_behind_link(&root, "raw footage");
    let exported = root.export(&edit.project, "Portable copy");
    unplug(&root, &["raw footage"]);
    assert_plays(&mut open(&exported), &exported);
}

#[cfg(unix)]
#[test]
fn terrain_behind_a_linked_folder_is_carried_but_a_linked_dem_is_not() {
    let root = Root::new();
    let (project, dem) = terrain(&root);
    move_behind_link(&root, "survey data");
    as_link(&dem, || {
        root.refused(&project, &["imported terrain DEM", "links refused"]);
    });
    let exported = root.export(&project, "Portable copy");
    unplug(&root, &["survey data"]);
    assert_terrain(&exported, "behind-a-link");
}

#[cfg(unix)]
#[test]
fn stage_sources_behind_linked_folders_are_carried_but_linked_files_are_not() {
    let root = Root::new();
    let project = stage(&root);
    // `models` is two levels above the rig and the character.
    for folder in ["models", "sets"] {
        move_behind_link(&root, folder);
    }
    for (file, subject) in [
        ("models/rig/hero.gltf", "rig"),
        ("models/rig/textures/skin.png", "rig"),
        ("models/cast/hero.glb", "character"),
        ("sets/quad.usda", "usd"),
    ] {
        as_link(&root.0.join(file), || {
            root.refused(&project, &[&format!("DCC stage {subject}")]);
        });
    }
    let exported = root.export(&project, "Portable copy");
    assert_eq!(copies(&exported), STAGE_COPIES);
    unplug(&root, &["models", "sets"]);
    assert_stage(&exported);
}

/// Groups sit beside the project and Studio opens no project through a link, so
/// no linked folder leads to one. A group that is itself a link is refused.
#[cfg(unix)]
#[test]
fn a_linked_group_or_project_folder_is_refused() {
    let root = Root::new();
    let (project, _) = grouped(&root);
    as_link(&root.0.join("My Project/material-03.bsg"), || {
        root.refused(&project, &["material-03.bsg"]);
    });
    let shortcut = root.0.join("shortcut");
    std::os::unix::fs::symlink(root.0.join("My Project"), &shortcut).unwrap();
    root.refused(&shortcut.join("edit.bsproject"), &["links refused"]);
}

/// The strict side: a file the artifact index records stays under the rule for
/// the project's own files, even when a clip links to it too.
#[cfg(unix)]
#[test]
fn a_recorded_artifact_behind_a_linked_folder_is_still_refused() {
    use desktop_studio::project_docs::artifact_index::{ArtifactIndex, ArtifactRecord};
    use foundation::sha256::sha256_hex;

    let root = Root::new();
    let folder = root.folder("My Project");
    let real = root.folder("drive/takes");
    write_video(&real.join("shot.mkv"), 40);
    std::os::unix::fs::symlink(&real, folder.join("takes")).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.open_media_workspace_with(CONFIG).unwrap();
    app.bind_media_clip(1, &folder.join("takes/shot.mkv"))
        .unwrap();
    let linked_only = folder.join("linked.bsproject");
    app.save_project_as(&linked_only).unwrap();
    root.export(&linked_only, "carried");

    let content = fs::read(real.join("shot.mkv")).unwrap();
    let mut index = ArtifactIndex::new();
    let record = ArtifactRecord::new(
        "out://take",
        "takes/shot.mkv",
        &sha256_hex(&content),
        content.len() as u64,
    )
    .unwrap();
    index.insert(record).unwrap();
    app.set_artifact_index(index).unwrap();
    let recorded = folder.join("recorded.bsproject");
    app.save_project_as(&recorded).unwrap();
    root.refused(&recorded, &["artifact 'takes/shot.mkv'"]);
}
