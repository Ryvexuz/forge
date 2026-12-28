//! The rows for the physics shape.

use game_editor::commands::parts::fit_breaking;

use super::*;

pub(super) fn collider(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let shapes = work.session.shapes().clone();
    let mut kinds = vec!["Box", "Ball", "Capsule"];
    // A mesh needs a model to take the triangles from.
    let meshes = work.all(|c| c.model.is_some() || matches!(shape(c), Some(Shape::Mesh(_))));
    if meshes {
        kinds.push("Model");
    }
    work.choice(
        rows,
        "Shape",
        &kinds,
        |parts| match shape(parts) {
            Some(Shape::Box(_)) | None => 0,
            Some(Shape::Sphere { .. }) => 1,
            Some(Shape::Capsule { .. }) => 2,
            Some(Shape::Mesh(_)) => 3,
        },
        |parts, kind| {
            let asset = parts.model.as_ref().map(|model| model.asset.clone());
            if let Some(collider) = &mut parts.collider {
                reshape(collider, SHAPES[kind], asset, |asset| {
                    bounds(&shapes, asset)
                });
            }
        },
    );
    if work.all(|c| matches!(shape(c), Some(Shape::Box(_)))) {
        work.vector(rows, "Sides", size(), None, |c| {
            match &mut c.collider.as_mut()?.shape {
                Shape::Box(sides) => Some(sides),
                _ => None,
            }
        });
    }
    work.number(rows, "Radius", size(), None, |c| {
        match &mut c.collider.as_mut()?.shape {
            Shape::Sphere { radius } | Shape::Capsule { radius, .. } => Some(radius),
            _ => None,
        }
    });
    work.number(rows, "Height", size(), None, |c| {
        match &mut c.collider.as_mut()?.shape {
            Shape::Capsule { height, .. } => Some(height),
            _ => None,
        }
    });
    work.vector(rows, "Offset", NumberSpec::length(), Some([0.0; 3]), |c| {
        Some(&mut c.collider.as_mut()?.offset)
    });
    work.choice(
        rows,
        "Moves",
        &BODIES,
        |parts| match parts.collider.as_ref().map(|c| c.body) {
            Some(Body::Static) | None => 0,
            Some(Body::Dynamic { .. }) => 1,
            Some(Body::Kinematic) => 2,
            Some(Body::Character { .. }) => 3,
            Some(Body::Sensor) => 4,
        },
        |parts, kind| {
            let Some(collider) = &mut parts.collider else {
                return;
            };
            let mass = match collider.body {
                Body::Dynamic { mass } | Body::Character { mass } => mass,
                _ => 10.0,
            };
            // Moving bodies cannot be made of triangles, and walkers are
            // upright capsules.
            let needed = match (kind, &collider.shape) {
                (1, Shape::Mesh(_)) => Some(0),
                (3, Shape::Box(_) | Shape::Sphere { .. } | Shape::Mesh(_)) => Some(2),
                _ => None,
            };
            if let Some(needed) = needed {
                reshape(collider, SHAPES[needed], None, |asset| {
                    bounds(&shapes, asset)
                });
            }
            collider.body = match kind {
                0 => Body::Static,
                1 => Body::Dynamic { mass },
                2 => Body::Kinematic,
                3 => Body::Character { mass },
                _ => Body::Sensor,
            };
            fit_breaking(parts);
        },
    );
    let mass = NumberSpec::default().unit(Unit::MASS);
    work.number(
        rows,
        "Mass",
        mass.range(0.001, 1e9),
        None,
        |c| match &mut c.collider.as_mut()?.body {
            Body::Dynamic { mass } | Body::Character { mass } => Some(mass),
            _ => None,
        },
    );
    if !work.all(|c| c.collider.as_ref().is_some_and(|c| c.body == Body::Sensor)) {
        let grip = from_zero(NumberSpec::default());
        work.number(rows, "Friction", grip, Some(0.5), |c| {
            Some(&mut c.collider.as_mut()?.friction)
        });
        work.number(rows, "Bounce", NumberSpec::percent(), Some(0.0), |c| {
            Some(&mut c.collider.as_mut()?.bounce)
        });
    }
}

/// In the words of what happens in the game.
const BODIES: [&str; 5] = ["Never", "By Physics", "By Scripts", "Walks", "Notices Only"];

/// The same in the words of commands, in the order of the choices.
const SHAPES: [&str; 4] = ["box", "sphere", "capsule", "mesh"];

/// The middle and the sides of a model.
fn bounds(shapes: &ModelShapes, asset: &str) -> Option<[[f32; 3]; 2]> {
    let bounds = shapes.model_bounds(asset)?;
    let short = |v: foundation::vec::DVec3| v.to_array().map(|v| v as f32);
    Some([short(bounds.center()), short(bounds.max - bounds.min)])
}

fn shape(parts: &Components) -> Option<&Shape> {
    Some(&parts.collider.as_ref()?.shape)
}
