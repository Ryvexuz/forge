//! An original G03 scene with a painted runner, one raised patch, a prop,
//! three crystals, sprint unlocked by a pickup, and an authored music loop.
//! From Broadsword in PowerShell, use new sibling directories for each run.
//!
//!     cargo build --release --offline --locked -j1 --manifest-path projects/forge/Cargo.toml -p game-editor --example package_habit --bin habit-player
//!     build/release/examples/package_habit.exe scratch/meadow-source
//!     build/release/habit-player.exe pack scratch/meadow-source scratch/meadow
//!     build/release/habit-player.exe --verify scratch/meadow
//!     scratch/meadow/habit-player.exe --replay scratch/meadow-capture
//!
//! Run the packaged player with no arguments for interactive controls. WASD
//! moves, Shift sprints, Space jumps, Q/E turn, R resets, M mutes, Esc exits.
//! With --replay, first.bgra and final.bgra are 1280 x 720, top row first,
//! mix.s16le is interleaved 44.1 kHz stereo. The package expects exactly the
//! listed files. Verify with a trusted player before launch. SHA-256 checks
//! detect corruption but do not establish who authored a package.
use asset_db::AssetKind;
use game_editor::{HabitProject, SceneEditor, ScriptGraph, ScriptOp};
use live_link::{LiveDocument, level::SculptStamp};
use std::{collections::BTreeMap, path::Path};
fn main() -> Result<(), String> {
    let [dest]: [std::ffi::OsString; 1] = std::env::args_os()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "expected NEW_SOURCE_DIRECTORY")?;
    let mut doc = LiveDocument::new();
    let rgba = (0..256)
        .flat_map(|i| {
            if (i / 16 + i % 16) % 8 < 4 {
                [245, 146, 22, 255]
            } else {
                [31, 133, 172, 255]
            }
        })
        .collect();
    let hero = doc.db.upsert(
        "textures://hero/painted_albedo.png",
        AssetKind::Texture,
        rgba,
        BTreeMap::from([
            ("width".into(), "16".into()),
            ("height".into(), "16".into()),
            ("format".into(), "rgba8".into()),
        ]),
    );
    let mut scene = SceneEditor::new();
    for (name, role, x, z) in [
        ("Landing", "spawn", 1.5, 16.5),
        ("Sunrise", "crystal", 1.5, 7.5),
        ("Noon", "crystal", 1.5, -4.5),
        ("Twilight", "crystal", 1.5, -19.5),
        ("Lookout", "prop", -7.5, 4.5),
    ] {
        let id = scene.create_node(name, None, [x, 0., z], 10.);
        scene
            .set_instance_override(id, "kind", role)
            .map_err(|e| format!("{e:?}"))?;
        if role == "spawn" {
            scene.nodes.get_mut(&id).ok_or("missing spawn")?.asset_id = Some(hero);
        }
    }
    scene.add_sculpt_stamp(SculptStamp {
        center: [1.5, 0., 16.5],
        radius: 6.,
        delta_y: 0.5,
    });
    let mut sprint = ScriptGraph::default();
    let output = sprint.add_node(ScriptOp::Param("collected".into()));
    let project = HabitProject {
        scene,
        name: "Meadow Light".into(),
        sprint,
        output,
    };
    let music = (0..44_100)
        .map(|i| {
            let phase = std::f64::consts::TAU * f64::from(i) / 44_100.;
            [
                (1200. * (phase * 196.).sin()) as i16,
                (850. * (phase * 294.).sin()) as i16,
            ]
        })
        .collect::<Vec<_>>();
    project.write_portable_source(&doc, &music, "30 W\n300 W+\n", Path::new(&dest))
}
