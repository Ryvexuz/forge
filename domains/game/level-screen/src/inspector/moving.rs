//! Properties of joints, vehicles, wheels and ragdolls.

use live_link::level_document::{BallLimits, Components, Drive, Guide, Joint, JointKind};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;

use super::values::named;
use super::{Work, degrees, from_zero, size};

const KINDS: [&str; 6] = ["Fixed", "Ball", "Hinge", "Slider", "Rope", "Spring"];
/// What an object field says for the world, or for the object itself.
const WORLD: &str = "World";
const ITSELF: &str = "Itself";

/// About the vertical, like a door.
const UP: [f32; 3] = [0.0, 1.0, 0.0];
/// The other end of a new rope.
const ABOVE: [f32; 3] = [0.0, 1.0, 0.0];
const HERTZ: f32 = 1.0;
const DAMPING: f32 = 0.5;
/// What a new motor has, in newtons or newton metres.
const FORCE: f32 = 1000.0;
/// What a new joint bears that can break, in newtons or newton metres.
const BEARS: f32 = 2000.0;
/// What a figure weighs that gets a weight of its own, in kilograms.
const WEIGHT: f32 = 75.0;

fn number_of(kind: &JointKind) -> usize {
    match kind {
        JointKind::Fixed => 0,
        JointKind::Ball(_) => 1,
        JointKind::Hinge(_) => 2,
        JointKind::Slider(_) => 3,
        JointKind::Rope { .. } => 4,
        JointKind::Spring { .. } => 5,
    }
}

/// Another kind of joint, which keeps what it has in common with this one.
fn turn_into(kind: &JointKind, wanted: usize) -> JointKind {
    let axis = match kind {
        JointKind::Hinge(guide) | JointKind::Slider(guide) => guide.axis,
        JointKind::Ball(Some(limits)) => limits.axis,
        _ => UP,
    };
    let (end, length) = match *kind {
        JointKind::Rope { end, length } | JointKind::Spring { end, length, .. } => (end, length),
        _ => (ABOVE, None),
    };
    match wanted {
        1 => JointKind::Ball(None),
        2 => JointKind::Hinge(Guide::new(axis)),
        3 => JointKind::Slider(Guide::new(axis)),
        4 => JointKind::Rope { end, length },
        5 => JointKind::Spring {
            end,
            length,
            hertz: HERTZ,
            damping: DAMPING,
        },
        _ => JointKind::Fixed,
    }
}

fn guide(joint: &mut Joint) -> Option<&mut Guide> {
    match &mut joint.kind {
        JointKind::Hinge(guide) | JointKind::Slider(guide) => Some(guide),
        _ => None,
    }
}

fn swing(joint: &mut Joint) -> Option<&mut BallLimits> {
    match &mut joint.kind {
        JointKind::Ball(limits) => limits.as_mut(),
        _ => None,
    }
}

/// The name of an object that a joint holds. `nothing` stands for none.
fn object(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    name: &str,
    nothing: &str,
    field: fn(&mut Joint) -> &mut Option<u64>,
) {
    let before = work.read(&mut |c| c.joint.as_mut().map(field), |id| *id);
    let editor = &work.session.editor;
    let shown = |id: &Option<u64>| match id {
        Some(id) => editor.name(*id).unwrap_or("Nothing").to_owned(),
        None => nothing.to_owned(),
    };
    let mut names: Vec<String> = before.iter().map(shown).collect();
    let edit = rows.whole_text(name, &mut names);
    if !edit.any() {
        return;
    }
    let wanted = match names.first().map(|name| name.trim()) {
        None | Some("") => None,
        Some(name) if name.eq_ignore_ascii_case(nothing) => None,
        Some(name) => match named(editor, name) {
            Ok(id) => Some(id),
            Err(problem) => {
                work.steps.problem = Some(problem);
                return;
            }
        },
    };
    work.apply(name, edit, |_, parts| {
        if let Some(joint) = &mut parts.joint {
            *field(joint) = wanted;
        }
    });
}

/// A switch, and below it the number that it gives when it is on.
fn optional(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    [switch, name]: [&str; 2],
    spec: NumberSpec,
    new: f32,
    field: fn(&mut Joint) -> Option<&mut Option<f32>>,
) {
    let get = |c: &mut Components| {
        let joint = c.joint.as_mut()?;
        field(joint).copied()
    };
    let before: Vec<Option<f32>> = (work.parts.iter())
        .filter_map(|parts| get(&mut parts.clone()))
        .collect();
    if before.len() != work.ids.len() {
        return;
    }
    let mut on: Vec<bool> = before.iter().map(Option::is_some).collect();
    let edit = rows.toggle(switch, &mut on, None);
    work.apply(switch, edit, |at, parts| {
        if on[at] != before[at].is_some()
            && let Some(value) = parts.joint.as_mut().and_then(field)
        {
            *value = on[at].then_some(new);
        }
    });
    work.number(rows, name, spec, None, |c| {
        field(c.joint.as_mut()?)?.as_mut()
    });
}

pub(super) fn joint(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let force = from_zero(NumberSpec::default());
    work.choice(
        rows,
        "Kind",
        &KINDS,
        |c| c.joint.as_ref().map_or(0, |joint| number_of(&joint.kind)),
        |parts, wanted| {
            if let Some(joint) = &mut parts.joint {
                joint.kind = turn_into(&joint.kind, wanted);
            }
        },
    );
    object(rows, work, "Fastened to", WORLD, |joint| &mut joint.to);
    object(rows, work, "Holds", ITSELF, |joint| &mut joint.of);
    let length = NumberSpec::length();
    work.vector(rows, "Joint at", length, Some([0.0; 3]), |c| {
        Some(&mut c.joint.as_mut()?.at)
    });
    let hinge = work.all(|c| matches!(&c.joint, Some(j) if matches!(j.kind, JointKind::Hinge(_))));
    let slider =
        work.all(|c| matches!(&c.joint, Some(j) if matches!(j.kind, JointKind::Slider(_))));
    if hinge || slider {
        one_way(rows, work, hinge);
    }
    if work.all(|c| matches!(&c.joint, Some(j) if matches!(j.kind, JointKind::Ball(_)))) {
        leaning(rows, work);
    }
    work.vector(rows, "Other end", length, None, |c| {
        match &mut c.joint.as_mut()?.kind {
            JointKind::Rope { end, .. } | JointKind::Spring { end, .. } => Some(end),
            _ => None,
        }
    });
    let names = ["Own length", "Length"];
    optional(rows, work, names, size(), 1.0, |joint| {
        match &mut joint.kind {
            JointKind::Rope { length, .. } | JointKind::Spring { length, .. } => Some(length),
            _ => None,
        }
    });
    work.number(rows, "Swings a second", swings(), None, |c| {
        match &mut c.joint.as_mut()?.kind {
            JointKind::Spring { hertz, .. } => Some(hertz),
            _ => None,
        }
    });
    work.number(rows, "Damping", damping(), None, |c| {
        match &mut c.joint.as_mut()?.kind {
            JointKind::Spring { damping, .. } => Some(damping),
            _ => None,
        }
    });
    let names = ["Can break", "Breaks at"];
    optional(rows, work, names, force, BEARS, |joint| {
        Some(&mut joint.break_force)
    });
    let names = ["Can be twisted off", "Twists off at"];
    optional(rows, work, names, force, BEARS, |joint| {
        Some(&mut joint.break_torque)
    });
    work.toggle(rows, "Both collide", |c| Some(&mut c.joint.as_mut()?.touch));
}

fn swings() -> NumberSpec {
    NumberSpec::default().range(0.01, 30.0)
}

fn damping() -> NumberSpec {
    NumberSpec::default().range(0.0, 10.0)
}

/// What a hinge or a slider leaves open, and what moves it.
fn one_way(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, turns: bool) {
    let most = if turns { 180.0 } else { 1.0e5 };
    let place = if turns {
        degrees(-most, most)
    } else {
        NumberSpec::length().range(-most, most)
    };
    work.vector(rows, "Axis", NumberSpec::default(), None, |c| {
        Some(&mut guide(c.joint.as_mut()?)?.axis)
    });
    let guides =
        |work: &Work<'_>| -> Vec<Guide> { work.values(|c| guide(&mut c.joint.clone()?).copied()) };
    let before = guides(work);
    let mut on: Vec<bool> = before.iter().map(|guide| guide.limits.is_some()).collect();
    let edit = rows.toggle("Has limits", &mut on, None);
    work.apply("Has limits", edit, |at, parts| {
        if on[at] != before[at].limits.is_some()
            && let Some(guide) = parts.joint.as_mut().and_then(guide)
        {
            let far = if turns { 90.0 } else { 1.0 };
            guide.limits = on[at].then_some([0.0, far]);
        }
    });
    for (end, name) in ["From", "To"].into_iter().enumerate() {
        work.number(rows, name, place, None, |c| {
            guide(c.joint.as_mut()?)?.limits.as_mut()?.get_mut(end)
        });
    }
    let moved = |guide: Option<&Guide>| match guide.and_then(|guide| guide.drive) {
        None => 0,
        Some(Drive::Motor { .. }) => 1,
        Some(Drive::Spring { .. }) => 2,
    };
    work.choice(
        rows,
        "Moved by",
        &["Nothing", "Motor", "Spring"],
        |c| {
            let mut joint = c.joint.clone();
            moved(joint.as_mut().and_then(guide).as_deref())
        },
        |parts, wanted| {
            if let Some(guide) = parts.joint.as_mut().and_then(guide) {
                guide.drive = match wanted {
                    1 => Some(Drive::Motor {
                        speed: if turns { 45.0 } else { 1.0 },
                        force: FORCE,
                    }),
                    2 => Some(Drive::Spring {
                        target: 0.0,
                        hertz: HERTZ,
                        damping: 1.0,
                        force: None,
                    }),
                    _ => None,
                };
            }
        },
    );
    let any = NumberSpec::default();
    work.number(rows, "Speed", any, None, |c| {
        match guide(c.joint.as_mut()?)?.drive.as_mut()? {
            Drive::Motor { speed, .. } => Some(speed),
            Drive::Spring { .. } => None,
        }
    });
    let force = from_zero(NumberSpec::default());
    work.number(rows, "Force", force, None, |c| {
        match guide(c.joint.as_mut()?)?.drive.as_mut()? {
            Drive::Motor { force, .. } => Some(force),
            Drive::Spring { .. } => None,
        }
    });
    work.number(rows, "Goes to", place, None, |c| {
        match guide(c.joint.as_mut()?)?.drive.as_mut()? {
            Drive::Spring { target, .. } => Some(target),
            Drive::Motor { .. } => None,
        }
    });
    work.number(rows, "Swings a second", swings(), None, |c| {
        match guide(c.joint.as_mut()?)?.drive.as_mut()? {
            Drive::Spring { hertz, .. } => Some(hertz),
            Drive::Motor { .. } => None,
        }
    });
    work.number(rows, "Damping", damping(), None, |c| {
        match guide(c.joint.as_mut()?)?.drive.as_mut()? {
            Drive::Spring { damping, .. } => Some(damping),
            Drive::Motor { .. } => None,
        }
    });
    let names = ["Force has a limit", "Most force"];
    optional(rows, work, names, force, FORCE, |joint| {
        match guide(joint)?.drive.as_mut()? {
            Drive::Spring { force, .. } => Some(force),
            Drive::Motor { .. } => None,
        }
    });
}

/// How far a ball joint turns.
fn leaning(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let limited =
        |c: &Components| matches!(&c.joint, Some(j) if matches!(j.kind, JointKind::Ball(Some(_))));
    let before: Vec<bool> = work.values(|c| Some(limited(c)));
    let mut on = before.clone();
    let edit = rows.toggle("Has limits", &mut on, None);
    work.apply("Has limits", edit, |at, parts| {
        if on[at] != before[at]
            && let Some(joint) = &mut parts.joint
        {
            joint.kind = JointKind::Ball(on[at].then_some(BallLimits {
                axis: UP,
                swing: 45.0,
                twist: [-45.0, 45.0],
            }));
        }
    });
    work.vector(rows, "Axis", NumberSpec::default(), None, |c| {
        Some(&mut swing(c.joint.as_mut()?)?.axis)
    });
    work.number(rows, "Leans by", degrees(0.0, 180.0), None, |c| {
        Some(&mut swing(c.joint.as_mut()?)?.swing)
    });
    for (end, name) in ["Turns from", "Turns to"].into_iter().enumerate() {
        work.number(rows, name, degrees(-180.0, 180.0), None, |c| {
            swing(c.joint.as_mut()?)?.twist.get_mut(end)
        });
    }
}

pub(super) fn falling(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let drag = from_zero(NumberSpec::default());
    work.number(rows, "Air drag", drag, None, |c| {
        Some(&mut c.falling.as_mut()?.drag)
    });
    work.number(rows, "Drag as it turns", drag, None, |c| {
        Some(&mut c.falling.as_mut()?.spin_drag)
    });
    work.number(rows, "Gravity", NumberSpec::default(), None, |c| {
        Some(&mut c.falling.as_mut()?.gravity)
    });
    let own = |c: &Components| c.falling.is_some_and(|falling| falling.center.is_some());
    let before = work.values(|c| Some(own(c)));
    let mut on = before.clone();
    let edit = rows.toggle("Own centre of mass", &mut on, None);
    work.apply("Own centre of mass", edit, |at, parts| {
        if on[at] != before[at]
            && let Some(falling) = &mut parts.falling
        {
            falling.center = on[at].then_some([0.0; 3]);
        }
    });
    if work.all(own) {
        work.vector(rows, "Centre", NumberSpec::default(), None, |c| {
            c.falling.as_mut()?.center.as_mut()
        });
    }
    let moves = ["Stays along X", "Stays along Y", "Stays along Z"];
    let turns = [
        "Does not turn about X",
        "Does not turn about Y",
        "Does not turn about Z",
    ];
    for (axis, name) in moves.into_iter().enumerate() {
        work.toggle(rows, name, move |c| c.falling.as_mut()?.hold.get_mut(axis));
    }
    for (axis, name) in turns.into_iter().enumerate() {
        work.toggle(rows, name, move |c| {
            c.falling.as_mut()?.hold_turn.get_mut(axis)
        });
    }
}

pub(super) fn vehicle(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let force = from_zero(NumberSpec::default());
    work.number(rows, "Drive force", force, None, |c| {
        Some(&mut c.vehicle.as_mut()?.force)
    });
    let speed = NumberSpec::default().range(0.1, 1000.0);
    work.number(rows, "Top speed", speed, None, |c| {
        Some(&mut c.vehicle.as_mut()?.top)
    });
    work.number(rows, "Brake force", force, None, |c| {
        Some(&mut c.vehicle.as_mut()?.brake)
    });
    work.number(rows, "Steers by", degrees(0.0, 80.0), None, |c| {
        Some(&mut c.vehicle.as_mut()?.steer)
    });
    work.number(rows, "Grip", force, None, |c| {
        Some(&mut c.vehicle.as_mut()?.grip)
    });
    work.number(rows, "Air drag", force, None, |c| {
        Some(&mut c.vehicle.as_mut()?.drag)
    });
    work.number(rows, "Pressed down", force, None, |c| {
        Some(&mut c.vehicle.as_mut()?.down)
    });
    let part = NumberSpec::default().range(0.0, 1.0);
    work.number(rows, "Leans by", part, None, |c| {
        Some(&mut c.vehicle.as_mut()?.roll)
    });
    work.number(rows, "Stabilizer", force, None, |c| {
        Some(&mut c.vehicle.as_mut()?.stabilizer)
    });
    work.number(rows, "Axle lock", part, None, |c| {
        Some(&mut c.vehicle.as_mut()?.lock)
    });
    let before = work.values(|c| Some(f64::from(c.vehicle.as_ref()?.gears)));
    let mut after = before.clone();
    let whole = NumberSpec::default().range(0.0, 12.0).decimals(0, 0);
    let edit = rows.number("Gears", &mut after, whole.speed(0.1), None);
    work.apply("Gears", edit, |at, parts| {
        if after[at] != before[at]
            && let Some(vehicle) = &mut parts.vehicle
        {
            vehicle.gears = after[at].round() as u8;
        }
    });
}

pub(super) fn wheel(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.number(rows, "Wheel radius", size(), None, |c| {
        Some(&mut c.wheel.as_mut()?.radius)
    });
    work.number(rows, "Moves up by", size(), None, |c| {
        Some(&mut c.wheel.as_mut()?.travel)
    });
    let bounces = NumberSpec::default().range(0.1, 30.0);
    work.number(rows, "Bounces a second", bounces, None, |c| {
        Some(&mut c.wheel.as_mut()?.hertz)
    });
    work.number(rows, "Damping", damping(), None, |c| {
        Some(&mut c.wheel.as_mut()?.damping)
    });
    work.toggle(rows, "Steers", |c| Some(&mut c.wheel.as_mut()?.steered));
    work.toggle(rows, "Drives", |c| Some(&mut c.wheel.as_mut()?.driven));
    work.toggle(rows, "Brakes", |c| Some(&mut c.wheel.as_mut()?.braked));
}

pub(super) fn ragdoll(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.toggle(rows, "Lies there from the start", |c| {
        Some(&mut c.ragdoll.as_mut()?.limp)
    });
    let own = |c: &Components| c.ragdoll.is_some_and(|ragdoll| ragdoll.mass.is_some());
    let before: Vec<bool> = work.values(|c| Some(own(c)));
    let mut on = before.clone();
    let edit = rows.toggle("Has its own weight", &mut on, None);
    work.apply("Has its own weight", edit, |at, parts| {
        if on[at] != before[at]
            && let Some(ragdoll) = &mut parts.ragdoll
        {
            ragdoll.mass = on[at].then_some(WEIGHT);
        }
    });
    let weight = NumberSpec::default().range(0.1, 100_000.0);
    work.number(rows, "Weight", weight, None, |c| {
        c.ragdoll.as_mut()?.mass.as_mut()
    });
}
