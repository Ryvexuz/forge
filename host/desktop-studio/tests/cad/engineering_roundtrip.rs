//! GAP2-07: multi-profile CAD -> FEM -> StudyLevel live link, the
//! `--engineering <file> --headless` CLI and the CAD Study `study_link` reload.

use desktop_studio::{
    DesktopStudioApp,
    engineering_project::{
        EngineeringLinkFile, EngineeringProject, LINK_HEADER, ProfileProject, ProfileRevision,
        StudySpec, Support,
    },
};
use game_runtime::win32_game::InputState;
use live_link::{
    MaterialSpec, PartGeometry, PartProfile, PlayableLevel,
    level::{LevelEntity, LevelEntityKind},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const THREE: &str = "bseng 1
# One arm, three profiles.
part arm
placement 0.5 1.8 1.25
impulse 12.96
rev box 1000 80 120 aluminum 0.75
rev l_bracket 800 100 60 10 steel 1.5
rev hollow_tube 1200 60 5 steel 1.0
";

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bs-engineering-roundtrip-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_parity(p: &ProfileProject) {
    let r = p.report().unwrap();
    assert_eq!(r.cad_sha256.len(), 64);
    assert_eq!(
        r.cad_sha256, r.fem_source_sha256,
        "FEM bound to another CAD source"
    );
    assert_eq!(
        r.cad_sha256, r.level_source_sha256,
        "level runs another CAD source"
    );
    assert_eq!(
        r.fem_sha256, r.level_fem_sha256,
        "level runs another FEM result"
    );
    assert_eq!(p.current().source_sha256, r.cad_sha256);
}

#[test]
fn multi_profile_revisions_sync_through_fem_and_level() {
    let project = ProfileProject::parse(THREE).unwrap();
    assert_eq!(project.generation(), 3);
    let kinds: Vec<_> = project
        .syncs()
        .iter()
        .map(|s| (s.profile.kind_name(), s.source_version))
        .collect();
    assert_eq!(
        kinds,
        [("box", 1), ("l_bracket", 2), ("hollow_tube", 3)],
        "each revision supersedes exactly the previous source version"
    );
    assert_parity(&project);
    let s = project.current();
    assert_eq!(s.part.geometry, PartGeometry::ExtrudedProfile);
    let tube = PartProfile::HollowTube {
        length_m: 1.2,
        outer_diameter_m: 0.06,
        wall_m: 0.005,
    };
    assert_eq!(s.profile, tube);
    let mass = tube
        .mass_properties(&MaterialSpec::structural_steel())
        .mass_kg;
    assert_eq!(project.level().source().desc.mass_kg, mass);
    assert_eq!(project.level().entity().mass_kg, mass);
    assert_eq!(
        project.level().source().part.fem.as_ref().unwrap(),
        &s.study.payload
    );
    // The level asset reopens against the same document and analysis.
    let saved = project.level().save(project.document()).unwrap();
    let reopened =
        desktop_studio::game_preview::StudyLevel::open(project.document(), &saved).unwrap();
    assert_eq!(reopened.source(), project.level().source());

    // Text round trip is canonical.
    let file = project.file().clone();
    assert_eq!(
        EngineeringLinkFile::parse(&file.to_text().unwrap()).unwrap(),
        file
    );
    // Replay is deterministic, so hashes are reproducible across sessions.
    let again = ProfileProject::parse(&file.to_text().unwrap()).unwrap();
    assert_eq!(again.report().unwrap(), project.report().unwrap());
}

#[test]
fn invalid_load_or_nan_rolls_back_the_whole_link() {
    let mut project = ProfileProject::parse(THREE).unwrap();
    for _ in 0..3 {
        project.step(&InputState::default()).unwrap();
    }
    let before = project.report().unwrap();
    let tick = project.level().game().world.tick;
    let pos = project.level().entity().pos;
    let profile = project.current().profile;
    for load_kn in [f64::NAN, f64::INFINITY, -2.0, 0.0] {
        let bad = ProfileRevision {
            profile,
            material: MaterialSpec::structural_steel(),
            load_kn,
        };
        assert!(project.revise(bad).is_err(), "load {load_kn} accepted");
        assert_eq!(project.report().unwrap(), before);
        assert_eq!(project.level().game().world.tick, tick);
        assert_eq!(project.level().entity().pos, pos);
        assert_eq!(project.generation(), 3);
    }
    let nan_profile = ProfileRevision {
        profile: PartProfile::LBracket {
            length_m: f64::NAN,
            height_m: 0.1,
            depth_m: 0.06,
            thickness_m: 0.01,
        },
        material: MaterialSpec::structural_steel(),
        load_kn: 1.0,
    };
    assert!(project.revise(nan_profile).is_err());
    // A part that would spawn through the ground is rejected after a valid solve.
    let tall = ProfileRevision {
        profile: PartProfile::Box {
            dims_m: [1.0, 4.0, 0.1],
        },
        material: MaterialSpec::structural_steel(),
        load_kn: 1.0,
    };
    assert!(project.revise(tall).is_err());
    assert_eq!(project.report().unwrap(), before);
    for text in [
        THREE.replace("steel 1.0", "steel NaN"),
        THREE.replace("steel 1.0", "steel -1"),
        THREE.replace("rev box", "rev sphere"),
        THREE.replace(LINK_HEADER, "bseng 2"),
    ] {
        assert!(ProfileProject::parse(&text).is_err(), "{text}");
    }
    // The next valid edit lands as generation 4 on source version 4.
    project
        .revise(ProfileRevision {
            profile,
            material: MaterialSpec::aluminum_6061(),
            load_kn: 0.5,
        })
        .unwrap();
    assert_eq!(project.generation(), 4);
    assert_eq!(project.current().source_version, 4);
    assert_parity(&project);
}

fn run_cli(path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .arg("--engineering")
        .arg(path)
        .arg("--headless")
        .output()
        .unwrap()
}

#[test]
fn engineering_cli_headless_replays_link_and_v1_projects() {
    let dir = Dir::new("cli");
    let link = dir.file("arm.bseng");
    fs::write(&link, THREE).unwrap();
    let out = run_cli(&link);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = ProfileProject::parse(THREE).unwrap().report().unwrap();
    assert_eq!(stdout.trim(), expected.to_string());
    assert!(stdout.contains("generation=3 profile=hollow_tube"));

    // v1 binary box projects open through the same flag.
    let mut field = PlayableLevel::new("Assembly bay");
    field.player_spawn = [0., 0., 5.];
    for (id, kind, pos) in [
        (1, LevelEntityKind::PlayerSpawn, field.player_spawn),
        (2, LevelEntityKind::Crystal, [2., 0., -7.]),
    ] {
        field.entities.push(LevelEntity {
            id,
            name: format!("Marker{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    let v1 = EngineeringProject::new(
        "rail",
        StudySpec {
            dims_mm: [1000., 80., 120.],
            material: MaterialSpec::aluminum_6061(),
            load_kn: 0.75,
            support: Support::Cantilever,
        },
        &field,
        [0.5, 1.8, 1.25],
        12.96,
    )
    .unwrap();
    let v1_path = dir.file("rail.bs");
    v1.save_new(&v1_path).unwrap();
    let out = run_cli(&v1_path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("part=rail generation=1 profile=box"),
        "{stdout}"
    );
    assert!(stdout.contains(&asset_db::sha256_hex(v1.fem_bytes())));

    // Rejections exit non-zero.
    let bad = dir.file("bad.bseng");
    fs::write(&bad, THREE.replace("steel 1.0", "steel NaN")).unwrap();
    assert!(!run_cli(&bad).status.success());
    let usage = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .arg("--engineering")
        .arg(&link)
        .output()
        .unwrap();
    assert!(!usage.status.success(), "--headless is required");
}

#[test]
fn study_panel_live_link_reloads_and_keeps_last_good_generation() {
    let dir = Dir::new("panel");
    let path = dir.file("arm.bseng");
    let two: String = THREE
        .lines()
        .filter(|l| !l.contains("hollow_tube"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&path, &two).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.run_script_text(&format!("switch_mode cad\nstudy_link {}", path.display()))
        .unwrap();
    let link = app.study_link().unwrap();
    assert_eq!(link.generation(), 2);
    assert_parity(link);
    app.run_script_text("study_step 2").unwrap();
    assert_eq!(app.study_link().unwrap().level().game().world.tick, 2);
    app.step_and_render().unwrap();

    // Explicit reload of an appended revision.
    fs::write(&path, THREE).unwrap();
    app.run_script_text("study_link_reload").unwrap();
    let link = app.study_link().unwrap();
    assert_eq!(link.generation(), 3);
    assert_eq!(link.current().profile.kind_name(), "hollow_tube");
    assert_parity(link);
    let good = link.report().unwrap();

    // A rejected edit keeps CAD, FEM and the level of the last good generation.
    fs::write(&path, THREE.replace("steel 1.0", "steel -1")).unwrap();
    assert!(app.run_script_text("study_link_reload").is_err());
    assert_eq!(app.study_link().unwrap().report().unwrap(), good);
    // The per-frame poll also rejects it without failing the frame.
    app.step_and_render().unwrap();
    assert_eq!(app.study_link().unwrap().report().unwrap(), good);

    // The per-frame poll picks up a valid edit with no command.
    let four = format!("{THREE}rev l_bracket 900 120 80 12 aluminum 2.0\n");
    fs::write(&path, four).unwrap();
    app.step_and_render().unwrap();
    let link = app.study_link().unwrap();
    assert_eq!(link.generation(), 4);
    assert_eq!(link.current().profile.kind_name(), "l_bracket");
    assert_parity(link);
    app.run_script_text("study_link_query\nstudy_link_close")
        .unwrap();
    assert!(app.study_link().is_none());
}
