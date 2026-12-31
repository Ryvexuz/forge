//! What somebody sees change while they walk towards a model: at each step the picture that is shown there next to the one
//! that the step before would have shown at the same place, so that nothing differs but the choice of versions or pieces.
use crate::methods::{Maker, Method, stages};
use crate::models::{Shape, Vertex};
use crate::picture::{Seen, VIEWS, compare, draw};

/// The model is so many pixels large at the first and at the last step, and grows by this at each.
const SIZES: [f32; 2] = [24.0, 1000.0];
const STEP: f32 = 1.05;
/// So many pixels anything may stray, as in the renderer in high quality.
const LIMIT: f32 = 1.0;
const SMALL: usize = 64;
/// How many sides it is looked at from.
const SIDES: usize = 3;

/// What it is shown as when nothing strays further than some length.
type Shown<'a> = Box<dyn Fn(f32) -> Vec<u32> + Sync + 'a>;

fn walk(shape: &Shape, vertices: &[Vertex], shown: &Shown) -> (Vec<(usize, Seen)>, usize, usize) {
    let mut sizes = vec![SIZES[0]];
    while sizes[sizes.len() - 1] * STEP < SIZES[1] {
        sizes.push(sizes[sizes.len() - 1] * STEP);
    }
    // The radius is one, and a picture is 2.1 of them wide.
    let versions = threads::each(sizes.len(), |i| shown(LIMIT * 2.1 / sizes[i]));
    let steps = threads::each(sizes.len() - 1, |i| {
        let (before, now) = (&versions[i], &versions[i + 1]);
        if before == now {
            return None;
        }
        let size = sizes[i + 1] as usize;
        let seen = VIEWS[..SIDES].iter().map(|view| {
            let [a, b] = [now, before].map(|own| draw(shape, vertices, own, *view, size));
            compare(&a, &b)
        });
        Some((size, Seen::mean(&seen.collect::<Vec<_>>())))
    });
    let drawn = versions.iter().map(|v| v.len() / 3).sum();
    (
        steps.into_iter().flatten().collect(),
        sizes.len() - 1,
        drawn,
    )
}

pub fn compare_all(shape: &Shape) {
    let cut = Method::Pieces.suits(shape);
    let methods = if cut {
        [Method::Pieces, Method::OursPiecesMoved]
    } else {
        [Method::Versions, Method::OursMoved]
    };
    for method in methods {
        let maker;
        let made;
        let vertices;
        let shown: Shown = if cut {
            maker = Maker::new(method, shape);
            vertices = maker.vertices(shape);
            Box::new(|error| maker.within(error))
        } else {
            made = stages(shape, method == Method::OursMoved);
            vertices = made.0.clone();
            Box::new(|error| {
                let fits = made.1.iter().rev().find(|(own, _)| *own < error);
                fits.map_or_else(|| shape.indices.clone(), |(_, own)| own.clone())
            })
        };
        let (steps, all, drawn) = walk(shape, &vertices, &shown);
        // What is smaller than this on a screen is hardly looked at.
        let (small, large): (Vec<_>, Vec<_>) = steps.iter().partition(|s| s.0 < SMALL);
        type Part = fn(&Seen) -> f32;
        let most =
            |all: &[&(usize, Seen)], of: Part| all.iter().map(|s| of(&s.1)).fold(0.0, f32::max);
        let sum = |all: &[&(usize, Seen)], of: Part| all.iter().map(|s| of(&s.1)).sum::<f32>();
        let mut line = format!(
            "{}|{}|{}|{}",
            shape.name,
            method.name(),
            steps.len(),
            drawn / (all + 1)
        );
        let parts: [Part; 3] = [|s| s.color, |s| s.outline, |s| s.structure];
        for of in parts {
            line += &format!(
                "|{:.1}|{:.1}|{:.1}",
                most(&small, of),
                most(&large, of),
                sum(&large, of)
            );
        }
        println!("{line}");
    }
}
