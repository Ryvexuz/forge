//! Movements of nodes, joints and faces.
use std::collections::HashMap;

use serde_json::{Value, json};
use ufbx::Scene;

use crate::glb::{File, Of};
use crate::shape::{Nodes, Shapes, number, three};

/// Pictures a second for what has no steps of its own to keep.
const RATE: f64 = 30.0;

pub fn add(
    scene: &Scene,
    nodes: &Nodes,
    shapes: &Shapes,
    out: &mut File,
    notes: &mut Vec<String>,
    file: &str,
) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut still = 0;
    for stack in &scene.anim_stacks {
        let bake = ufbx::bake_anim(
            scene,
            &stack.anim,
            ufbx::BakeOpts {
                trim_start_time: true,
                resample_rate: RATE,
                key_reduction_enabled: true,
                key_reduction_rotation: true,
                ..Default::default()
            },
        )
        .map_err(|error| format!("{}: {}", stack.element.name, error.description))?;
        let mut tracks = Tracks::default();
        for own in &bake.nodes {
            let Some(place) = nodes.at(own.typed_id) else {
                continue;
            };
            let rest = &scene.nodes[own.typed_id as usize].local_transform;
            for (path, keys, at) in [
                ("translation", &own.translation_keys, rest.translation),
                ("scale", &own.scale_keys, rest.scale),
            ] {
                let far = |v: ufbx::Vec3| {
                    (v.x - at.x)
                        .abs()
                        .max((v.y - at.y).abs())
                        .max((v.z - at.z).abs())
                };
                if keys.iter().any(|key| far(key.value) > 1e-5) {
                    let times = keys.iter().map(|key| key.time as f32).collect();
                    let values: Vec<f32> = keys.iter().flat_map(|key| three(key.value)).collect();
                    tracks.add(out, place, path, times, &values, Of::Three);
                }
            }
            let turned =
                |key: &ufbx::BakedQuat| ufbx::quat_dot(key.value, rest.rotation).abs() < 1.0 - 1e-9;
            if own.rotation_keys.iter().any(turned) {
                let times = own
                    .rotation_keys
                    .iter()
                    .map(|key| key.time as f32)
                    .collect();
                let turn = |key: &ufbx::BakedQuat| {
                    let q = ufbx::quat_normalize(key.value);
                    [q.x, q.y, q.z, q.w].map(number)
                };
                let values: Vec<f32> = own.rotation_keys.iter().flat_map(turn).collect();
                tracks.add(out, place, "rotation", times, &values, Of::Four);
            }
        }
        faces(scene, &bake, shapes, &mut tracks, out);
        if tracks.channels.is_empty() {
            still += 1;
            continue;
        }
        let name = free_name(&stack.element.name, file, &names);
        out.push(
            "animations",
            json!({"name": name, "channels": tracks.channels, "samplers": tracks.samplers}),
        );
        names.push(name);
    }
    if still > 0 && scene.anim_stacks.len() > 1 {
        notes.push(format!(
            "{} left out in which nothing moves",
            crate::shape::counted(still, "movement", "movements")
        ));
    }
    Ok(names)
}

/// Programs put things in front of the name, such as `Armature|walk`, and use one twice. Some write the same name into
/// every file, and then the name of the file says more.
fn free_name(full: &str, file: &str, taken: &[String]) -> String {
    let short = full.rsplit('|').next().unwrap_or(full).trim();
    let lower = short.to_lowercase();
    let says_nothing = ["", "mixamo.com", "animation", "scene", "default"].contains(&&*lower)
        || (lower
            .strip_prefix("take")
            .or(lower.strip_prefix("animstack")))
        .is_some_and(|rest| {
            rest.chars()
                .all(|c| c.is_ascii_digit() || " _:.".contains(c))
        });
    let short = if says_nothing { file } else { short };
    let mut names = std::iter::once(short.to_owned()).chain((2..).map(|k| format!("{short} {k}")));
    names.find(|name| !taken.contains(name)).unwrap_or_default()
}

#[derive(Default)]
struct Tracks {
    channels: Vec<Value>,
    samplers: Vec<Value>,
    /// Many tracks change at the same times.
    times: HashMap<Vec<u32>, usize>,
}

impl Tracks {
    fn add(
        &mut self,
        out: &mut File,
        node: usize,
        path: &str,
        times: Vec<f32>,
        values: &[f32],
        of: Of,
    ) {
        let bits = times.iter().map(|time| time.to_bits()).collect();
        let input = *self
            .times
            .entry(bits)
            .or_insert_with(|| out.floats(&times, Of::One, false));
        let output = out.floats(values, of, false);
        self.channels
            .push(json!({"sampler": self.samplers.len(), "target": {"node": node, "path": path}}));
        self.samplers
            .push(json!({"input": input, "output": output, "interpolation": "LINEAR"}));
    }
}

/// All shapes of a face have one track, so they all get a value whenever one of them changes.
fn faces(
    scene: &Scene,
    bake: &ufbx::BakedAnim,
    shapes: &Shapes,
    tracks: &mut Tracks,
    out: &mut File,
) {
    let moved: HashMap<u32, &[ufbx::BakedVec3]> = (bake.elements.iter())
        .filter_map(|it| {
            let share = it
                .props
                .iter()
                .find(|prop| &*prop.name == "DeformPercent")?;
            Some((it.element_id, share.keys.as_ref()))
        })
        .collect();
    for (node, channels) in &shapes.faces {
        let own: Vec<_> = channels.iter().map(|channel| moved.get(channel)).collect();
        let mut times: Vec<f64> = own
            .iter()
            .flatten()
            .flat_map(|keys| keys.iter().map(|key| key.time))
            .collect();
        if times.is_empty() {
            continue;
        }
        times.sort_by(f64::total_cmp);
        times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
        let mut values = Vec::with_capacity(times.len() * channels.len());
        for time in &times {
            for (channel, keys) in channels.iter().zip(&own) {
                values.push(match keys {
                    Some(keys) => (ufbx::evaluate_baked_vec3(keys, *time).x / 100.0) as f32,
                    None => ufbx::as_blend_channel(&scene.elements[*channel as usize])
                        .map_or(0.0, |it| it.weight as f32),
                });
            }
        }
        let times = times.iter().map(|time| *time as f32).collect();
        tracks.add(out, *node, "weights", times, &values, Of::One);
    }
}
