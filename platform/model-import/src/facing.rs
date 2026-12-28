//! Which way a figure looks.
//!
//! Most programs let figures look towards +Z, but this is only a habit. Where the joints of the
//! left and of the right side are tells it for certain.
use std::collections::{HashMap, HashSet};

use ufbx::{CoordinateAxes, CoordinateAxis as Axis, Scene};

/// Where a figure looks that does not look towards -Z.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ahead {
    PlusZ,
    PlusX,
    MinusX,
}

/// The axes that make the figure in `scene` look towards -Z, as those of the engine do. `None` if it does so
/// already, or if there are no joints that say which side they are on.
pub fn axes(scene: &Scene) -> Option<CoordinateAxes> {
    // Some files do not mark their joints, and only surfaces that hang on them show what they are.
    let held = scene.skin_clusters.iter();
    let held: HashSet<u32> = held
        .filter_map(|it| Some(it.bone_node.as_ref()?.element.typed_id))
        .collect();
    let joints = scene.nodes.iter().filter(|node| {
        let is_held = held.contains(&node.element.typed_id);
        is_held || node.bone.is_some()
    });
    let joints = joints.map(|node| {
        let at = &node.node_to_world;
        (&*node.element.name, [at.m03, at.m23])
    });
    let (right, front) = match ahead(joints, 1)? {
        Ahead::PlusX => (Axis::NegativeZ, Axis::PositiveX),
        Ahead::MinusX => (Axis::PositiveZ, Axis::NegativeX),
        Ahead::PlusZ => (Axis::NegativeX, Axis::NegativeZ),
    };
    Some(CoordinateAxes {
        right,
        up: Axis::PositiveY,
        front,
    })
}

/// Where a figure looks, by the names of its joints and their places along X and Z. `None` for -Z, and if fewer
/// than `least` pairs of joints say it.
pub fn ahead<'a>(joints: impl Iterator<Item = (&'a str, [f64; 2])>, least: usize) -> Option<Ahead> {
    let mut sides: HashMap<Vec<String>, [Option<[f64; 2]>; 2]> = HashMap::new();
    for (name, at) in joints {
        if let Some((side, rest)) = side(name) {
            sides.entry(rest).or_default()[side].get_or_insert(at);
        }
    }
    let (mut x, mut z, mut pairs) = (0.0, 0.0, 0);
    for pair in sides.values() {
        if let [Some(left), Some(right)] = pair {
            // With Y up, what is ahead of somebody lies a quarter turn from their left.
            x -= left[1] - right[1];
            z += left[0] - right[0];
            pairs += 1;
        }
    }
    // Hands that are one above the other say nothing.
    if pairs < least || x.hypot(z) < 1e-3 {
        return None;
    }
    match x.abs() > z.abs() {
        true if x > 0.0 => Some(Ahead::PlusX),
        true => Some(Ahead::MinusX),
        false if z > 0.0 => Some(Ahead::PlusZ),
        false => None,
    }
}

/// 0 for a name of the left side and 1 for the right one, with what is left of the name.
fn side(name: &str) -> Option<(usize, Vec<String>)> {
    let mut words = words(name);
    let at = words.iter().position(|word| side_of(word).is_some())?;
    let side = side_of(&words.remove(at))?;
    Some((side, words))
}

fn side_of(word: &str) -> Option<usize> {
    match word {
        "l" | "left" => Some(0),
        "r" | "right" => Some(1),
        _ => None,
    }
}

/// `mixamorig:LeftUpLeg`, `thigh_l` and `Bip01 L Thigh` in small words.
fn words(name: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut before = ' ';
    for letter in name.chars() {
        let begins = letter.is_uppercase() && before.is_lowercase();
        if begins || !letter.is_alphanumeric() {
            out.push(String::new());
        }
        if letter.is_alphanumeric()
            && let Some(word) = out.last_mut()
        {
            word.extend(letter.to_lowercase());
        }
        before = letter;
    }
    out.retain(|word| !word.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::side;

    #[test]
    fn names_say_their_side() {
        for (left, right) in [
            ("mixamorig:LeftUpLeg", "mixamorig:RightUpLeg"),
            ("Bip01 L Thigh", "Bip01 R Thigh"),
            ("upperarm_l", "upperarm_r"),
            ("hand.L", "hand.R"),
            ("LEFT_WRIST", "RIGHT_WRIST"),
        ] {
            let (left, right) = (side(left).unwrap(), side(right).unwrap());
            assert_eq!((left.0, right.0), (0, 1));
            assert_eq!(left.1, right.1);
        }
        for middle in ["Hips", "lower_back", "Brightness", "Leftover", "spine_01"] {
            assert!(side(middle).is_none(), "{middle}");
        }
    }
}
