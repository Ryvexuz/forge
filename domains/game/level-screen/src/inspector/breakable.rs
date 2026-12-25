//! The rows for things that break.

use live_link::level_document::{BreakPattern, Breakable, Held, MAX_BREAK_AGAIN, MAX_BREAK_PIECES};

use super::*;

/// What something is made of, as a start for its numbers.
struct Stuff {
    name: &'static str,
    pattern: BreakPattern,
    again: u32,
    strength: f32,
    density: f32,
    inside: [f32; 3],
}

const STUFF: [Stuff; 5] = [
    Stuff {
        name: "Concrete",
        pattern: BreakPattern::Chunks(40),
        again: 4,
        strength: 600.0,
        density: 2400.0,
        inside: [0.42, 0.41, 0.39],
    },
    Stuff {
        name: "Bricks",
        pattern: BreakPattern::Bricks([0.25, 0.08, 0.12]),
        again: 1,
        strength: 300.0,
        density: 1800.0,
        inside: [0.38, 0.13, 0.07],
    },
    Stuff {
        name: "Wood",
        pattern: BreakPattern::Planks {
            width: 0.15,
            length: 0.8,
        },
        again: 1,
        strength: 450.0,
        density: 650.0,
        inside: [0.45, 0.27, 0.12],
    },
    Stuff {
        name: "Glass",
        pattern: BreakPattern::Shards(80),
        again: 1,
        strength: 150.0,
        density: 2500.0,
        inside: [0.55, 0.75, 0.7],
    },
    Stuff {
        name: "Stone",
        pattern: BreakPattern::Chunks(25),
        again: 5,
        strength: 1500.0,
        density: 2700.0,
        inside: [0.3, 0.29, 0.28],
    },
];

impl Stuff {
    fn is(&self, breakable: &Breakable) -> bool {
        breakable.pattern == self.pattern
            && breakable.again == self.again
            && breakable.strength == self.strength
            && breakable.density == self.density
            && breakable.inside_color == self.inside
    }

    fn put(&self, breakable: &mut Breakable) {
        breakable.pattern = self.pattern;
        breakable.again = self.again;
        breakable.strength = self.strength;
        breakable.density = self.density;
        breakable.inside_color = self.inside;
    }
}

const PATTERNS: [BreakPattern; 4] = [
    BreakPattern::Chunks(40),
    BreakPattern::Shards(80),
    BreakPattern::Planks {
        width: 0.15,
        length: 0.8,
    },
    BreakPattern::Bricks([0.25, 0.08, 0.12]),
];

const HOLDS: [Held; 3] = [Held::Bottom, Held::Top, Held::Edges];

fn stands(parts: &Components) -> bool {
    (parts.collider.as_ref()).is_some_and(|collider| collider.body == Body::Static)
}

/// What holds it, after what moves it has changed.
pub(super) fn fit(parts: &mut Components) {
    let stands = stands(parts);
    if let Some(breakable) = &mut parts.breakable {
        match (stands, breakable.held) {
            (true, Held::Loose) => breakable.held = Held::Bottom,
            (false, Held::Bottom | Held::Top | Held::Edges) => breakable.held = Held::Loose,
            _ => {}
        }
    }
}

/// Lets something break. It needs a shape for physics that stands or falls.
pub(super) fn add(parts: &mut Components, shapes: &ModelShapes) {
    let Some(model) = &parts.model else {
        return;
    };
    if parts.collider.is_none() {
        let sides = shapes.model_bounds(&model.asset);
        let mut collider = Collider::new(Shape::Mesh(model.asset.clone()), Body::Static);
        shape::reshape(&mut collider, 0, None, shapes);
        if sides.is_some() {
            parts.collider = Some(collider);
        }
    }
    if parts.breakable.is_none() {
        let mut breakable = Breakable::new(STUFF[0].pattern);
        STUFF[0].put(&mut breakable);
        parts.breakable = Some(breakable);
    }
    fit(parts);
}

fn count(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    name: &str,
    most: u32,
    mut field: impl FnMut(&mut Components) -> Option<&mut u32>,
) {
    let before = work.read(&mut field, |&number| f64::from(number));
    if before.len() != work.ids.len() {
        return;
    }
    let mut after = before.clone();
    let whole = NumberSpec::default().range(1.0, f64::from(most));
    let edit = rows.number(name, &mut after, whole.decimals(0, 0).speed(0.3), None);
    work.apply(name, edit, |at, parts| {
        if after[at] != before[at]
            && let Some(field) = field(parts)
        {
            *field = after[at].round() as u32;
        }
    });
}

pub(super) fn breakable(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let mut names = STUFF.map(|stuff| stuff.name).to_vec();
    names.push("Something Else");
    work.choice(
        rows,
        "Made of",
        &names,
        |c| {
            let made = |stuff: &Stuff| c.breakable.as_ref().is_some_and(|b| stuff.is(b));
            STUFF.iter().position(made).unwrap_or(STUFF.len())
        },
        |parts, chosen| {
            if let (Some(breakable), Some(stuff)) = (&mut parts.breakable, STUFF.get(chosen)) {
                stuff.put(breakable);
            }
        },
    );
    work.choice(
        rows,
        "Breaks into",
        &["Chunks", "Shards", "Planks", "Bricks"],
        |c| match c.breakable.as_ref().map(|b| b.pattern) {
            Some(BreakPattern::Chunks(_)) | None => 0,
            Some(BreakPattern::Shards(_)) => 1,
            Some(BreakPattern::Planks { .. }) => 2,
            Some(BreakPattern::Bricks(_)) => 3,
        },
        |parts, chosen| {
            if let (Some(breakable), Some(pattern)) = (&mut parts.breakable, PATTERNS.get(chosen)) {
                breakable.pattern = *pattern;
            }
        },
    );
    count(rows, work, "Pieces", MAX_BREAK_PIECES, |c| {
        match &mut c.breakable.as_mut()?.pattern {
            BreakPattern::Chunks(pieces) | BreakPattern::Shards(pieces) => Some(pieces),
            _ => None,
        }
    });
    work.number(rows, "Width", size(), None, |c| {
        match &mut c.breakable.as_mut()?.pattern {
            BreakPattern::Planks { width, .. } => Some(width),
            _ => None,
        }
    });
    work.number(rows, "Length", size(), None, |c| {
        match &mut c.breakable.as_mut()?.pattern {
            BreakPattern::Planks { length, .. } => Some(length),
            _ => None,
        }
    });
    let bricks = |c: &Components| {
        let pattern = c.breakable.as_ref().map(|b| b.pattern);
        matches!(pattern, Some(BreakPattern::Bricks(_)))
    };
    if work.all(bricks) {
        work.vector(rows, "Brick", size(), None, |c| {
            match &mut c.breakable.as_mut()?.pattern {
                BreakPattern::Bricks(sides) => Some(sides),
                _ => None,
            }
        });
    }
    count(rows, work, "Smaller ones", MAX_BREAK_AGAIN, |c| {
        Some(&mut c.breakable.as_mut()?.again)
    });
    let above = NumberSpec::default().range(0.001, f64::INFINITY);
    let usual = f64::from(Breakable::DEFAULT_STRENGTH);
    work.number(rows, "Strength", above.speed(5.0), Some(usual), |c| {
        Some(&mut c.breakable.as_mut()?.strength)
    });
    // What falls says its mass itself.
    if work.all(stands) {
        let usual = f64::from(Breakable::DEFAULT_DENSITY);
        let weight = above.speed(10.0);
        work.number(rows, "Kilograms per m³", weight, Some(usual), |c| {
            Some(&mut c.breakable.as_mut()?.density)
        });
        work.choice(
            rows,
            "Held at",
            &["Bottom", "Top", "All Edges"],
            |c| {
                let held = c.breakable.as_ref().map(|b| b.held);
                HOLDS.iter().position(|h| Some(*h) == held).unwrap_or(0)
            },
            |parts, chosen| {
                if let (Some(breakable), Some(held)) = (&mut parts.breakable, HOLDS.get(chosen)) {
                    breakable.held = *held;
                }
            },
        );
        work.choice(
            rows,
            "Own weight",
            &["Always Holds", "Can Bring It Down"],
            |c| usize::from(c.breakable.as_ref().is_some_and(|b| b.bears.is_some())),
            |parts, chosen| {
                if let Some(breakable) = &mut parts.breakable {
                    breakable.bears = (chosen == 1).then_some(BEARS);
                }
            },
        );
        work.number(rows, "Bears (pascals)", above.speed(1000.0), None, |c| {
            c.breakable.as_mut()?.bears.as_mut()
        });
    }
    let before = work.values(|c| Some(f64::from(c.breakable.as_ref()?.seed)));
    let mut after = before.clone();
    let whole = NumberSpec::default().range(0.0, f64::from(u32::MAX));
    let edit = rows.number(
        "Variant",
        &mut after,
        whole.decimals(0, 0).speed(0.1),
        Some(0.0),
    );
    work.apply("Variant", edit, |at, parts| {
        if after[at] != before[at]
            && let Some(breakable) = &mut parts.breakable
        {
            breakable.seed = after[at].round() as u32;
        }
    });
    work.color(rows, "Inside color", |c| {
        Some(&mut c.breakable.as_mut()?.inside_color)
    });
    work.file(
        rows,
        "Inside picture",
        AssetKind::Texture,
        |c| c.breakable.as_ref()?.inside.as_ref(),
        |parts, asset| {
            if let Some(breakable) = &mut parts.breakable {
                breakable.inside = asset;
            }
        },
    );
    work.file(
        rows,
        "Dust",
        AssetKind::Effect,
        |c| c.breakable.as_ref()?.dust.as_ref(),
        |parts, asset| {
            if let Some(breakable) = &mut parts.breakable {
                breakable.dust = asset;
            }
        },
    );
    work.file(
        rows,
        "Breaking sound",
        AssetKind::Sound,
        |c| c.breakable.as_ref()?.sound.as_ref(),
        |parts, asset| {
            if let Some(breakable) = &mut parts.breakable {
                breakable.sound = asset;
            }
        },
    );
}

/// About what the joints of a wall of weak concrete bear.
const BEARS: f32 = 200_000.0;
