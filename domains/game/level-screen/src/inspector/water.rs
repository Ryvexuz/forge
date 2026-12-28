//! Properties of the sea, lakes and rivers.

use live_link::level_document::{Components, STEEPEST_WAVES, Water, WaterKind, Waves};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;

use super::{Work, degrees, from_zero, size};

/// Metres along the sides of a new lake.
const LAKE: f32 = 20.0;
/// Metres beside a new river in which the ground goes back to its own height.
const FADE: f32 = 4.0;
/// Metres from the lowest to the highest place of new waves, and from one to the next.
const WAVES: Waves = Waves {
    height: 0.3,
    length: 8.0,
    to: 0.0,
};

/// Water for an object: a river if it has a path, else a lake.
pub(super) fn add(parts: &mut Components) {
    let kind = match parts.path {
        Some(_) => WaterKind::River { bed: Some(FADE) },
        None => WaterKind::Lake([LAKE; 2]),
    };
    parts.water.get_or_insert_with(|| Water::new(kind));
}

/// Waves that break as they are become flatter.
fn calm(water: &mut Water) {
    if let Some(waves) = &mut water.waves {
        let most = waves.length * STEEPEST_WAVES;
        // What is written is not longer than what is allowed.
        waves.height = waves.height.min((most * 1000.0).floor() / 1000.0);
    }
}

pub(super) fn water(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let rivers = work.all(|c| c.path.is_some());
    let names = ["Sea", "Lake", "River"];
    let options = if rivers { &names[..] } else { &names[..2] };
    work.choice(
        rows,
        "Kind",
        options,
        |c| match c.water.as_ref().map(|water| water.kind) {
            Some(WaterKind::Sea) | None => 0,
            Some(WaterKind::Lake(_)) => 1,
            Some(WaterKind::River { .. }) => 2,
        },
        |parts, chosen| {
            let Some(water) = &mut parts.water else {
                return;
            };
            let kinds = [
                WaterKind::Sea,
                WaterKind::Lake([LAKE; 2]),
                WaterKind::River { bed: Some(FADE) },
            ];
            let usual = water.deep == Water::usual_depth(water.kind);
            water.kind = kinds[chosen];
            if usual {
                water.deep = Water::usual_depth(water.kind);
            }
            if water.is_river() {
                water.flow[1] = 0.0;
            }
        },
    );
    for (axis, name) in ["Size across", "Size along"].into_iter().enumerate() {
        work.number(rows, name, size(), None, |c| {
            match &mut c.water.as_mut()?.kind {
                WaterKind::Lake(size) => Some(&mut size[axis]),
                _ => None,
            }
        });
    }
    let of = |c: &Components| c.water.as_ref().map(|water| water.kind);
    if work
        .parts
        .iter()
        .all(|c| matches!(of(c), Some(WaterKind::River { .. })))
    {
        let mut digs: Vec<bool> = (work.parts.iter())
            .map(|c| c.water.as_ref().is_some_and(Water::digs))
            .collect();
        let edit = rows.toggle("Has a bed", &mut digs, None);
        work.apply("River Bed", edit, |at, parts| {
            if let Some(Water {
                kind: WaterKind::River { bed },
                ..
            }) = &mut parts.water
            {
                *bed = digs[at].then(|| bed.unwrap_or(FADE));
            }
        });
    }
    let length = || from_zero(NumberSpec::length());
    work.number(rows, "Slope beside it", length(), None, |c| {
        match &mut c.water.as_mut()?.kind {
            WaterKind::River { bed } => bed.as_mut(),
            _ => None,
        }
    });
    work.number(rows, "Depth", size(), None, |c| {
        Some(&mut c.water.as_mut()?.deep)
    });
    let speed = || NumberSpec::length().speed(0.05);
    work.number(rows, "Flows along /s", speed(), Some(0.0), |c| {
        let water = c.water.as_mut()?;
        water.is_river().then_some(&mut water.flow[0])
    });
    for (axis, name) in ["Flows right /s", "Flows back /s"].into_iter().enumerate() {
        work.number(rows, name, speed(), Some(0.0), |c| {
            let water = c.water.as_mut()?;
            (!water.is_river()).then_some(&mut water.flow[axis])
        });
    }
    waves(rows, work);
    work.color(rows, "Color", |c| Some(&mut c.water.as_mut()?.color));
    work.number(rows, "Clear for", size(), None, |c| {
        Some(&mut c.water.as_mut()?.clear)
    });
    let share = NumberSpec::percent().range(0.0, 1.0);
    work.number(rows, "Foam", share, None, |c| {
        Some(&mut c.water.as_mut()?.foam)
    });
}

fn waves(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let mut on: Vec<bool> = (work.parts.iter())
        .map(|c| c.water.as_ref().is_some_and(|water| water.waves.is_some()))
        .collect();
    let edit = rows.toggle("Has waves", &mut on, None);
    work.apply("Waves", edit, |at, parts| {
        if let Some(water) = &mut parts.water {
            let old = water.waves.take();
            water.waves = on[at].then(|| old.unwrap_or(WAVES));
        }
    });
    for (name, which) in [("Wave height", 0), ("Wave length", 1)] {
        let before: Vec<f64> = (work.parts.iter())
            .filter_map(|c| c.water.as_ref()?.waves)
            .map(|waves| super::tidy([waves.height, waves.length][which]))
            .collect();
        if before.len() != work.parts.len() {
            return;
        }
        let mut after = before.clone();
        let edit = rows.number(name, &mut after, size(), None);
        work.apply(name, edit, |at, parts| {
            let Some(water) = &mut parts.water else {
                return;
            };
            if let Some(waves) = &mut water.waves
                && before[at] != after[at]
            {
                match which {
                    0 => waves.height = after[at] as f32,
                    _ => waves.length = after[at] as f32,
                }
            }
            calm(water);
        });
    }
    work.number(rows, "Go left °", degrees(-360.0, 360.0), Some(0.0), |c| {
        Some(&mut c.water.as_mut()?.waves.as_mut()?.to)
    });
}
