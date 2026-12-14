//! Render the original arrangement or reopen a saved take in a fresh process.
//! cargo run -p desktop-studio --example glass_orchard -- create NEW_DIR
//! Repeat with a project path instead of create. Controls: dry, before, mute.
#[path = "glass_orchard/score.rs"]
mod score;
use daw::project::{Point, Project, Strip};
use desktop_studio::studio_shell::{StudioMode, StudioWorkspace, mix::Recording};
use score::{LEAD_IN, N};
use std::{
    env, fs,
    io::{Read, Write},
    path::Path,
};
use timeline::time::Time;

fn at(frame: usize) -> Time {
    Time::from_samples(frame as i64, 48000).unwrap()
}
fn point(second: usize, value: f64) -> Point {
    Point {
        tick: at(second * 48000).0,
        value,
    }
}

fn arrange(mode: &str) -> Result<Project, String> {
    let mut studio = StudioWorkspace::new(StudioMode::Audio);
    let mixer = &mut studio.interactive.audio;
    mixer.adjust_track_gain(1, -0.125);
    mixer.adjust_track_gain(2, -0.0625);
    mixer.adjust_track_gain(3, -0.125);
    if mode == "mute" {
        mixer.toggle_track_mute(3);
    }
    let audio = score::takes();
    let takes = std::array::from_fn(|i| {
        let mut strip = Strip::default();
        if i == 3 {
            strip.gain = vec![
                point(0, 0.92),
                point(8, 1.),
                point(16, 0.94),
                point(24, 1.1),
                point(27, 0.61),
            ];
            if mode != "dry" {
                strip.send = vec![
                    point(0, 0.15),
                    point(12, 0.21),
                    point(16, 0.12),
                    point(24, 0.22),
                    point(26, 0.05),
                ];
                strip.delay_samples = 18000;
                strip.feedback = 0.32;
            }
        }
        Recording {
            frames: &audio[i],
            start: Time(0),
            source_in: at(LEAD_IN),
            length: at(N - LEAD_IN),
            strip,
        }
    });
    let mut project = studio.record_mix(at(N), takes)?;
    if mode != "before" {
        project.punch("LED", at(score::IN), &score::answer(&audio[3]))?;
    }
    project.set_master(0.875, false)?;
    Ok(project)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let [source, dir] = args.as_slice() else {
        return Err("expected create|dry|before|mute|PROJECT NEW_DIR".into());
    };
    let dir = Path::new(dir);
    if dir.try_exists()? {
        return Err("output directory already exists".into());
    }
    let project = match source.to_str() {
        Some(mode @ ("create" | "dry" | "before" | "mute")) => arrange(mode)?,
        _ => {
            let mut data = Vec::new();
            let file = fs::File::open(source)?;
            if !file.metadata()?.is_file() {
                return Err("expected a project file".into());
            }
            file.take(34 * 1024 * 1024 + 1).read_to_end(&mut data)?;
            Project::load(&data)?
        }
    };
    let out = project.bounce(None)?;
    let names = ["KCK", "SNR", "BAS", "LED"];
    if out.stems.iter().map(|s| s.0.as_str()).ne(names) {
        return Err("unexpected track layout".into());
    }
    let saved = project.save()?;
    fs::create_dir(dir)?;
    let write = |name: &str, data: &[u8]| fs::File::create_new(dir.join(name))?.write_all(data);
    write("Glass Orchard.daw", &saved)?;
    for (id, wav) in out.stems {
        write(&format!("{id}.wav"), &wav)?;
    }
    write("master.wav", &out.master)?;
    Ok(())
}
