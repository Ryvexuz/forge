//! Create a two-track edit or independently reopen and bounce its embedded takes.
//! The plugin argument must be the trusted in-tree stateful C gain fixture.
use audio_dsp::plugin::ClapPluginInstance;
use daw::project::{Event, Point, Project, Strip};
use std::{
    f64::consts::TAU,
    fs,
    path::{Path, PathBuf},
};
use timeline::time::Time;

fn t(frame: i64) -> Time {
    Time::from_samples(frame, 48000).unwrap()
}
fn point(i: i64, value: f64) -> Point {
    Point {
        tick: t(i).0,
        value,
    }
}

fn keys(notes: &[f64], length: usize) -> Vec<[i16; 2]> {
    (0..length)
        .map(|i| {
            let note = i / 12000;
            let time = (i % 12000) as f64 / 48000.;
            let env = (time * 200.).min(1.) * (-time * 14.).exp() * (100. * (0.25 - time)).min(1.);
            let phase = TAU * notes[note % notes.len()] * time;
            let sample = |pan: f64| {
                ((phase.sin() + 0.25 * (2. * phase).sin()) * env * 7800. * pan).round() as i16
            };
            if note % 2 == 0 {
                [sample(1.), sample(0.6)]
            } else {
                [sample(0.6), sample(1.)]
            }
        })
        .collect()
}

fn create(path: &Path, plugin: &Path) -> Result<Project, Box<dyn std::error::Error>> {
    let mut project = Project::new(t(144000))?;
    project.import("Bass", t(2400), &fs::read(path)?)?;
    project.set_strip(
        "Bass",
        Strip {
            gain: vec![point(0, 0.6), point(24000, 0.9), point(120000, 0.6)],
            ..Strip::default()
        },
    )?;
    let mut part = vec![[0, 0]; 1000];
    part.extend(keys(
        &[440., 554.37, 659.25, 830.61, 740., 659.25, 554.37, 493.88],
        99000,
    ));
    project.record("Keys", t(0), &part)?;
    project.place("Keys", t(14400), t(1000), t(96000))?;
    project.punch("Keys", t(62400), &keys(&[880.], 12000))?;
    project.set_strip(
        "Keys",
        Strip {
            gain: vec![point(14400, 0.625), point(62400, 1.), point(110399, 0.75)],
            send: vec![point(14400, 0.), point(62400, 0.3), point(110399, 0.2)],
            delay_samples: 18000,
            feedback: 0.4,
            ..Strip::default()
        },
    )?;
    project.set_master(0.75, false)?;
    let mut instance = ClapPluginInstance::load(plugin)?;
    if instance.identity().id != "broadsword.test.c-gain" {
        return Err("expected local C gain fixture".into());
    }
    instance.set_param_value(100, 0.625)?;
    let events = [(24001, 1.0), (48007, 0.75), (86031, 0.5)].map(|(i, value)| Event {
        tick: t(14400 + i).0,
        param: 100,
        value,
    });
    project.attach("Keys", instance, events.to_vec())?;
    Ok(project)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [input, plugin, out] = args.as_slice() else {
        return Err("expected BASS.wav|EDIT.daw TRUSTED_GAIN.clap NEW_DIRECTORY".into());
    };
    let plugin = plugin.canonicalize()?;
    let project = if input.extension().is_some_and(|v| v == "daw") {
        Project::load(&fs::read(input)?)?
    } else {
        create(input, &plugin)?
    };
    let project_bytes = project.save()?;
    let result = project.bounce(Some(ClapPluginInstance::load(&plugin)?))?;
    fs::create_dir(out)?;
    fs::write(out.join("edit.daw"), project_bytes)?;
    for (i, (name, wav)) in result.stems.iter().enumerate() {
        println!("stem {i} {name} {} bytes", wav.len());
        fs::write(out.join(format!("stem-{i}.wav")), wav)?;
    }
    println!("master {} bytes", result.master.len());
    fs::write(out.join("master.wav"), result.master)?;
    Ok(())
}
