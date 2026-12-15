//! From Forge, use a new output path for every revision and export.
//! cargo run --offline -p desktop-studio --example engineering_project -- new ../../scratch/rail-1.bs
//! cargo run --offline -p desktop-studio --example engineering_project -- edit ../../scratch/rail-1.bs ../../scratch/rail-2.bs 1400 110 170 1.25 pin-roller steel
//! cargo run --offline -p desktop-studio --example engineering_project -- run ../../scratch/rail-2.bs ../../scratch/rail-output
//! Supports one constrained rectangular extrusion and centered vertical motion on a flat field.
//! Reopening verifies the STEP and TET10 solution before running from the authored spawn.
//! Stress and safety factor are preview estimates only.
use desktop_studio::engineering_project::{EngineeringProject, StudySpec, Support};
use game_runtime::win32_game::InputState;
use live_link::{
    MaterialSpec, PlayableLevel,
    level::{LevelEntity, LevelEntityKind},
};
use std::{fs, io::Write, path::Path};

fn field() -> PlayableLevel {
    let mut l = PlayableLevel::new("Workshop");
    l.player_spawn = [0., 0., 4.];
    for (id, kind, pos) in [
        (1, LevelEntityKind::PlayerSpawn, l.player_spawn),
        (2, LevelEntityKind::Crystal, [0., 0., -7.]),
    ] {
        l.entities.push(LevelEntity {
            id,
            name: format!("Marker{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    l
}
fn export(mut project: EngineeringProject, dir: &Path) -> Result<(), String> {
    fs::create_dir(dir).map_err(|e| format!("choose a new output directory: {e}"))?;
    let write = |name: &str, bytes: &[u8]| {
        fs::File::create_new(dir.join(name))
            .and_then(|mut f| f.write_all(bytes))
            .map_err(|e| format!("{name}: {e}"))
    };
    write("rail.step", project.step_bytes())?;
    write("study.json", project.fem_bytes())?;
    write(
        "rail.pcad",
        project
            .part()
            .save_to_string()
            .map_err(|e| e.to_string())?
            .as_bytes(),
    )?;
    write("spawn.bstudy", &project.level().save(project.document())?)?;
    let mut frame = vec![0; 640 * 360 * 4];
    for _ in 0..12 {
        project.step(&InputState::default())?;
    }
    project.render(&mut frame, 640, 360)?;
    for p in frame.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    write(
        "frame.png",
        &mediaio::export_rgba_png_bytes(640, 360, &frame)?,
    )?;
    let e = project.level().entity();
    let source = &project.level().source().part;
    println!(
        "part={} generation={} source={} mass_kg={} position_m={:?} velocity_m_s={:?} tick={} STEP_SHA256={} FEM_SHA256={}",
        source.part_id,
        project.generation(),
        source.source.manifest_sha256,
        e.mass_kg,
        e.pos,
        e.vel,
        project.level().game().world.tick,
        asset_db::sha256_hex(project.step_bytes()),
        asset_db::sha256_hex(project.fem_bytes())
    );
    println!(
        "CAD XYZ mm {:?}, {:?}, {} kN downward, {}. Stress and safety factor are preview estimates.",
        project.spec().dims_mm,
        project.spec().support,
        project.spec().load_kn,
        project.spec().material.name
    );
    Ok(())
}

fn main() -> Result<(), String> {
    const USAGE: &str = "new FILE | edit INPUT OUTPUT X_MM Y_MM Z_MM LOAD_KN \
                         cantilever|pin-roller aluminum|steel | run INPUT NEW_EXPORT_DIR";
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [op, file] if op == "new" => {
            let spec = StudySpec {
                dims_mm: [1000., 80., 120.],
                material: MaterialSpec::aluminum_6061(),
                load_kn: 0.75,
                support: Support::Cantilever,
            };
            let p = EngineeringProject::new("rail", spec, &field(), [0.5, 1.8, 1.25], 12.96)?;
            p.save_new(Path::new(file))?;
            println!("Saved rail generation 1 to {file}");
            Ok(())
        }
        [op, input, out, x, y, z, load, case, mat] if op == "edit" => {
            let parse = |s: &str| {
                s.parse::<f64>()
                    .map_err(|_| format!("expected a dimension in mm, got {s}"))
            };
            let spec = StudySpec {
                dims_mm: [parse(x)?, parse(y)?, parse(z)?],
                material: match mat.as_str() {
                    "steel" => MaterialSpec::structural_steel(),
                    "aluminum" => MaterialSpec::aluminum_6061(),
                    _ => return Err("choose aluminum or steel".into()),
                },
                load_kn: load.parse().map_err(|_| "expected a load in kN")?,
                support: match case.as_str() {
                    "pin-roller" => Support::PinRoller,
                    "cantilever" => Support::Cantilever,
                    _ => return Err("choose cantilever or pin-roller".into()),
                },
            };
            let mut project = EngineeringProject::open(Path::new(input))?;
            project.revise(spec)?;
            project.save_new(Path::new(out))?;
            println!("Saved generation {} to {out}", project.generation());
            Ok(())
        }
        [op, path, out] if op == "run" => {
            export(EngineeringProject::open(Path::new(path))?, Path::new(out))
        }
        _ => Err(USAGE.into()),
    }
}
