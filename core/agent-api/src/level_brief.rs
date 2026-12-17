//! Compile a bounded, line-oriented level brief into explicit public editor actions.
//! This planner has no filesystem or editor access. The caller supplies the grant.

use crate::{PermissionScope, PolicyBudget};
use std::collections::BTreeSet;

pub const MAX_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Object {
    Spawn,
    Crystal,
    Prop,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Place(Object, String, [f64; 2]),
    Move(String, [f64; 2]),
    Hill([f64; 2], f32, f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LevelPlan {
    pub title: String,
    pub edits: Vec<Edit>,
    pub hero: [u8; 3],
    pub sprint_after: usize,
    pub controls: String,
}

fn position(x: &str, z: &str) -> Result<[f64; 2], &'static str> {
    let number = |s: &str| {
        s.parse::<f64>()
            .ok()
            .filter(|v| (-46.0..=46.0).contains(v))
            .ok_or("expected ground coordinates in [-46,46]")
    };
    Ok([number(x)?, number(z)?])
}

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _-".contains(&b))
}

/// An edit or control line consumes one command. Generated rows consume one
/// command per placement. No action is returned on partial or ambiguous input.
pub fn plan(
    brief: &str,
    scope: PermissionScope,
    budget: &PolicyBudget,
) -> Result<LevelPlan, String> {
    plan_with_cost(brief, scope, budget).map(|(plan, _)| plan)
}

/// Like [`plan`], also returning the number of commands the plan consumed so a host
/// can charge a session-wide budget. The cost never exceeds `budget.max_commands`.
pub fn plan_with_cost(
    brief: &str,
    scope: PermissionScope,
    budget: &PolicyBudget,
) -> Result<(LevelPlan, usize), String> {
    if scope != PermissionScope::SceneMutate {
        return Err("level authoring needs scene_mutate".into());
    }
    if brief.len() > MAX_BYTES || !brief.is_ascii() {
        return Err("expected at most 16 KiB of ASCII level instructions".into());
    }
    let limit = budget.max_commands.min(128);
    let mut remaining = limit;
    let mut names = BTreeSet::new();
    let mut spawn = false;
    let mut crystals = 0;
    let mut ticks = 0usize;
    let mut title = None;
    let mut hero = None;
    let mut sprint = None;
    let mut edits = Vec::new();
    let mut controls = String::new();
    for (index, raw) in brief.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        let mut parse = || -> Result<(), &'static str> {
            if ticks != 0 && words[0] != "Play" {
                return Err("finish authoring before playback");
            }
            let mut charge = |name: &str| {
                if budget.denied_commands.contains(name) {
                    return Err("operation denied by policy");
                }
                remaining = remaining.checked_sub(1).ok_or("command budget exhausted")?;
                Ok(())
            };
            match words.as_slice() {
                ["Create", rest @ ..] if title.is_none() => {
                    charge("create")?;
                    let name = rest.join(" ");
                    if !label(&name) {
                        return Err("invalid level title");
                    }
                    title = Some(name);
                }
                _ if title.is_none() => return Err("first instruction must create the level"),
                ["Paint", "hero", rgb] if hero.is_none() => {
                    charge("paint")?;
                    if rgb.len() != 6 || !rgb.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("expected six hex digits for the hero");
                    }
                    let color = u32::from_str_radix(rgb, 16).map_err(|_| "invalid color")?;
                    let [_, r, g, b] = color.to_be_bytes();
                    hero = Some([r, g, b]);
                }
                ["Sprint", "after", n] if sprint.is_none() => {
                    charge("sprint")?;
                    sprint = Some(n.parse::<usize>().map_err(|_| "invalid sprint threshold")?);
                }
                ["Play", direction, "for", n, "ticks"] => {
                    charge("play")?;
                    let key = match *direction {
                        "forward" => "W",
                        "backward" => "S",
                        "left" => "A",
                        "right" => "D",
                        "sprint" => "W+",
                        _ => return Err("unsupported movement"),
                    };
                    let n = n.parse::<usize>().map_err(|_| "invalid tick count")?;
                    if n == 0 || n > 3600 - ticks {
                        return Err("playback must total 1 to 3600 ticks");
                    }
                    ticks += n;
                    controls.push_str(&format!("{n} {key}\n"));
                }
                ["Move", name, "to", x, z] => {
                    charge("move")?;
                    if !names.contains(*name) {
                        return Err("move names an unknown object");
                    }
                    edits.push(Edit::Move(name.to_string(), position(x, z)?));
                }
                ["Hill", "at", x, z, "radius", r, "height", h] => {
                    charge("hill")?;
                    let metres = |s: &str| {
                        s.parse::<f32>()
                            .ok()
                            .filter(|v| (0.01..=46.).contains(v))
                            .ok_or("invalid hill dimensions")
                    };
                    edits.push(Edit::Hill(position(x, z)?, metres(r)?, metres(h)?));
                }
                _ => {
                    let mut place = |kind, name: String, pos| {
                        charge("place")?;
                        if names.len() >= budget.max_entities.min(64) {
                            return Err("entity budget exhausted");
                        }
                        if !label(&name) || !names.insert(name.clone()) {
                            return Err("duplicate or invalid object name");
                        }
                        match kind {
                            Object::Spawn if spawn => return Err("multiple starts"),
                            Object::Spawn => spawn = true,
                            Object::Crystal => crystals += 1,
                            Object::Prop => {}
                        }
                        edits.push(Edit::Place(kind, name, pos));
                        Ok(())
                    };
                    match words.as_slice() {
                        ["Start", "at", x, z] => {
                            place(Object::Spawn, "start".into(), position(x, z)?)?
                        }
                        ["Place", kind, name, "at", x, z] => {
                            let kind = match *kind {
                                "crystal" => Object::Crystal,
                                "prop" => Object::Prop,
                                _ => return Err("unsupported object"),
                            };
                            place(kind, name.to_string(), position(x, z)?)?;
                        }
                        ["Line", n, "crystals", "from", x, z, "to", u, v] => {
                            let count = n
                                .parse::<usize>()
                                .ok()
                                .filter(|n| (2..=63).contains(n))
                                .ok_or("expected 2 to 63 crystals")?;
                            let a = position(x, z)?;
                            let b = position(u, v)?;
                            if a == b {
                                return Err("a crystal line needs distinct endpoints");
                            }
                            for i in 0..count {
                                let t = i as f64 / (count - 1) as f64;
                                let pos = std::array::from_fn(|j| a[j] + (b[j] - a[j]) * t);
                                place(Object::Crystal, format!("crystal-{}", i + 1), pos)?;
                            }
                        }
                        _ => return Err("unsupported or repeated instruction"),
                    }
                }
            }
            Ok(())
        };
        parse().map_err(|cause| format!("line {}: {cause}", index + 1))?;
    }
    if !spawn || crystals == 0 || ticks == 0 {
        return Err("a start, at least one crystal and play instructions are required".into());
    }
    let sprint_after = sprint.unwrap_or(1);
    if sprint_after > crystals {
        return Err("sprint threshold exceeds the number of crystals".into());
    }
    Ok((
        LevelPlan {
            title: title.ok_or("missing level title")?,
            edits,
            hero: hero.unwrap_or([48, 170, 187]),
            sprint_after,
            controls,
        },
        limit - remaining,
    ))
}
