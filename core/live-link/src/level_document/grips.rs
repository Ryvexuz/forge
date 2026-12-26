//! Where the hands of whoever carries something go: one `grip` line for each.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::MAX_GRIPS;
use super::text::{Line, Read, numbers, quoted};
use super::validate::{Checked, display_name, finite, limit};

/// A place on a thing that a hand holds on to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grip {
    /// In the space of the thing.
    pub at: [f32; 3],
    /// How the hand is turned next to the thing, in degrees around x, then y, then z. Without it as
    /// its arm has it.
    pub degrees: Option<[f32; 3]>,
}

/// Grips by the joints of whoever carries it, such as `hand.r`.
pub type Grips = BTreeMap<String, Grip>;

pub(super) fn grip_lines(grips: &Grips) -> impl Iterator<Item = String> {
    grips.iter().map(|(joint, grip)| {
        let mut line = format!("grip {} at {}", quoted(joint), numbers(&grip.at));
        if let Some(degrees) = &grip.degrees {
            let _ = write!(line, " degrees {}", numbers(degrees));
        }
        line
    })
}

pub(super) fn grip(line: &mut Line<'_>, grips: &mut Option<Grips>) -> Read<()> {
    let joint = line.text("the name of a joint")?;
    line.keyword("at")?;
    let at = line.floats("a place")?;
    let degrees = line.take("degrees").then(|| line.floats("three angles"));
    let grip = Grip {
        at,
        degrees: degrees.transpose()?,
    };
    let wrong = line.error(format!("the joint \"{joint}\" has two grips"));
    match grips.get_or_insert_default().insert(joint, grip) {
        Some(_) => Err(wrong),
        None => Ok(()),
    }
}

pub(super) fn check(at: &str, grips: &Grips) -> Checked {
    limit("grips", grips.len(), MAX_GRIPS)?;
    for (joint, grip) in grips {
        display_name(joint)?;
        finite(format_args!("{at} grip"), &grip.at)?;
        finite(
            format_args!("{at} grip degrees"),
            &grip.degrees.unwrap_or_default(),
        )?;
    }
    Ok(())
}
