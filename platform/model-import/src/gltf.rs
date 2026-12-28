//! glTF files whose figures look another way than those of the engine.
//!
//! The rules of glTF say +Z, and most programs keep to them. Everything else in such a file is fine as it is, so only
//! what stands on the ground of its scene is turned, with the movements of that.
use std::collections::BTreeSet;
use std::path::Path;

use scene::gltf::{GlbDocument, GlbTrackValues, import_gltf_file, resource};
use serde_json::{Map, Value, json};

use crate::facing::{Ahead, ahead};
use crate::glb::{File, Of};

/// Files without a skeleton say that they are a figure when so many pairs of what moves have a left and a right one.
/// A house may have two doors.
const PAIRS: usize = 5;

/// Whether the name is that of a glTF file, `.glb` or `.gltf`.
#[must_use]
pub fn is_gltf(path: &Path) -> bool {
    let ending = path.extension().and_then(|it| it.to_str());
    ending.is_some_and(|it| it.eq_ignore_ascii_case("glb") || it.eq_ignore_ascii_case("gltf"))
}

/// A `.glb` with everything in it whose figure looks towards -Z. `None` if it does so already or there is none.
pub fn turned(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let (bytes, document) = read(path)?;
    match looks(&document) {
        Some(way) => pack(path, &bytes, &document, Some(way)).map(Some),
        None => Ok(None),
    }
}

/// The same for any file, whether there is something to turn or not.
pub fn one_file(path: &Path) -> Result<Vec<u8>, String> {
    let (bytes, document) = read(path)?;
    pack(path, &bytes, &document, looks(&document))
}

/// A file that `path` names.
fn beside(path: &Path, name: &str) -> Result<Vec<u8>, String> {
    let folder = path.parent().unwrap_or(Path::new(""));
    std::fs::read(folder.join(name)).map_err(|error| error.to_string())
}

fn read(path: &Path) -> Result<(Vec<u8>, GlbDocument), String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let read = |name: &str| beside(path, name);
    let document = import_gltf_file(&bytes, read).map_err(|error| error.to_string())?;
    Ok((bytes, document))
}

fn looks(document: &GlbDocument) -> Option<Ahead> {
    let held = document.skins.iter().flat_map(|skin| &skin.joints);
    let mut joints: BTreeSet<usize> = held.copied().collect();
    let least = if joints.is_empty() {
        let moves = document.animations.iter().flat_map(|it| &it.tracks);
        joints.extend(moves.map(|track| track.node));
        PAIRS
    } else {
        1
    };
    let nodes = joints.iter().filter_map(|&i| document.nodes.get(i));
    let named = nodes.filter_map(|node| {
        let at = &node.world_matrix;
        Some((node.name.as_deref()?, [at[0][3], at[2][3]]))
    });
    ahead(named, least)
}

impl Ahead {
    fn place([x, y, z]: [f32; 3], way: Self) -> [f32; 3] {
        match way {
            Self::PlusZ => [-x, y, -z],
            Self::PlusX => [z, y, -x],
            Self::MinusX => [-z, y, x],
        }
    }

    /// The same turn, and then the other one.
    fn turn([x, y, z, w]: [f32; 4], way: Self) -> [f32; 4] {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let (a, b) = match way {
            Self::PlusZ => (1.0, 0.0),
            Self::PlusX => (half, half),
            Self::MinusX => (-half, half),
        };
        [b * x + a * z, b * y + a * w, b * z - a * x, b * w - a * y]
    }
}

fn number(value: Option<&Value>) -> usize {
    value.and_then(Value::as_u64).unwrap_or(0) as usize
}

fn list<'a>(all: &'a mut Map<String, Value>, name: &str) -> &'a mut [Value] {
    let list = all.get_mut(name).and_then(Value::as_array_mut);
    list.map_or(&mut [], |list| &mut list[..])
}

fn pack(
    path: &Path,
    bytes: &[u8],
    document: &GlbDocument,
    way: Option<Ahead>,
) -> Result<Vec<u8>, String> {
    // The reader has seen that all of this is there.
    let word = |at: usize| {
        bytes[at..at + 4]
            .iter()
            .rev()
            .fold(0, |all, b| all << 8 | usize::from(*b))
    };
    let (text, own) = if bytes.starts_with(b"glTF") {
        let end = 20 + word(12);
        let own = (bytes.len() >= end + 8).then(|| &bytes[end + 8..][..word(end)]);
        (&bytes[20..end], own.unwrap_or_default())
    } else {
        (bytes, &[][..])
    };
    // Some programs fill the end with zeros.
    let text = text.trim_ascii_end();
    let text = &text[..text.len() - text.iter().rev().take_while(|b| **b == 0).count()];
    let wrong = |error: serde_json::Error| error.to_string();
    let Value::Object(mut all) = serde_json::from_slice(text).map_err(wrong)? else {
        return Err("it is no glTF file".to_owned());
    };
    let outside = |uri: &str| {
        let file = resource(uri, |name| beside(path, name)).map_err(|error| error.to_string())?;
        file.read().map_err(|error| error.to_string())
    };

    // All buffers become the first one. Those with nothing in them only stand in for packed views, and stay.
    let mut bin = Vec::new();
    let mut buffers = vec![json!({})];
    let mut places = Vec::new();
    for (i, buffer) in list(&mut all, "buffers").iter().enumerate() {
        let long = number(buffer.get("byteLength"));
        let data = match buffer.get("uri").and_then(Value::as_str) {
            Some(uri) => outside(uri)?.to_vec(),
            None if i == 0 => own.to_vec(),
            None => {
                places.push((buffers.len(), 0));
                buffers.push(buffer.clone());
                continue;
            }
        };
        bin.resize(bin.len().next_multiple_of(8), 0);
        places.push((0, bin.len()));
        bin.extend_from_slice(data.get(..long).ok_or("a buffer is shorter than it says")?);
    }
    all.insert("buffers".to_owned(), json!(buffers));
    let moved = |view: &mut Value| {
        let (buffer, start) = places
            .get(number(view.get("buffer")))
            .copied()
            .unwrap_or((0, 0));
        view["byteOffset"] = json!(start + number(view.get("byteOffset")));
        view["buffer"] = json!(buffer);
    };
    for view in list(&mut all, "bufferViews") {
        moved(view);
        let packed = view.get_mut("extensions").and_then(Value::as_object_mut);
        for (_, view) in packed.into_iter().flatten() {
            if view.get("buffer").is_some() {
                moved(view);
            }
        }
    }
    let mut pictures = Vec::new();
    for (i, image) in list(&mut all, "images").iter_mut().enumerate() {
        let Some(uri) = image.get("uri").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let data = outside(&uri)?;
        let kind = match &data[..] {
            [0x89, b'P', b'N', b'G', ..] => "image/png",
            [0xff, 0xd8, ..] => "image/jpeg",
            [0xab, b'K', b'T', b'X', ..] => "image/ktx2",
            [b'R', b'I', b'F', b'F', ..] => "image/webp",
            _ => {
                return Err(format!(
                    "the picture {} is of no known kind",
                    uri.chars().take(64).collect::<String>()
                ));
            }
        };
        // It has no name of its own any more.
        let name = Path::new(&uri)
            .file_stem()
            .and_then(|it| it.to_str())
            .map(str::to_owned);
        let image = image
            .as_object_mut()
            .ok_or("a picture is written in an unusual way")?;
        if let Some(name) = name.filter(|_| !uri.starts_with("data:")) {
            image.entry("name").or_insert(json!(name));
        }
        image.remove("uri");
        image.insert("mimeType".to_owned(), json!(kind));
        pictures.push((i, data));
    }
    let mut out = File::of(all, bin);
    for (i, data) in pictures {
        let view = out.view(&data, None);
        out.list("images")[i]["bufferView"] = json!(view);
    }
    if let Some(way) = way {
        turn(&mut out, document, way);
    }
    out.write()
}

/// Turns what stands in the scene by itself, at rest and in all movements.
fn turn(out: &mut File, document: &GlbDocument, way: Ahead) {
    let is_root = |i: usize| {
        document
            .nodes
            .get(i)
            .is_some_and(|node| node.parent.is_none())
    };
    for (i, node) in out.list("nodes").iter_mut().enumerate() {
        if !is_root(i) {
            continue;
        }
        let place = document.nodes[i].place;
        if let Some(node) = node.as_object_mut() {
            // Whatever a matrix says is in these three.
            node.remove("matrix");
            node.insert(
                "translation".to_owned(),
                json!(Ahead::place(place.translation, way)),
            );
            node.insert(
                "rotation".to_owned(),
                json!(Ahead::turn(place.rotation, way)),
            );
            node.insert("scale".to_owned(), json!(place.scale));
        }
    }
    let mut new = Vec::new();
    for (i, movement) in out.list("animations").iter().enumerate() {
        let channels = movement.get("channels").and_then(Value::as_array);
        for (k, channel) in channels.into_iter().flatten().enumerate() {
            let target = |key: &str| channel.get("target").and_then(|it| it.get(key));
            let node = number(target("node"));
            if target("node").is_none() || !is_root(node) {
                continue;
            }
            let part = target("path").and_then(Value::as_str).unwrap_or_default();
            let mut tracks = document
                .animations
                .get(i)
                .into_iter()
                .flat_map(|it| &it.tracks);
            let values = tracks.find_map(|track| match (&track.values, part) {
                (GlbTrackValues::Translation(all), "translation") if track.node == node => {
                    let turned = all.iter().flat_map(|v| Ahead::place(*v, way));
                    Some((turned.collect::<Vec<f32>>(), Of::Three))
                }
                (GlbTrackValues::Rotation(all), "rotation") if track.node == node => {
                    let turned = all.iter().flat_map(|v| Ahead::turn(*v, way));
                    Some((turned.collect(), Of::Four))
                }
                _ => None,
            });
            new.extend(values.map(|values| (i, k, values)));
        }
    }
    for (i, k, (values, of)) in new {
        let output = out.floats(&values, of, false);
        let movement = &mut out.list("animations")[i];
        // Others may share the sampler that it had.
        let old = number(movement["channels"][k].get("sampler"));
        let mut sampler = movement["samplers"][old].clone();
        sampler["output"] = json!(output);
        if let Some(samplers) = movement["samplers"].as_array_mut() {
            samplers.push(sampler);
            movement["channels"][k]["sampler"] = json!(samplers.len() - 1);
        }
    }
}
