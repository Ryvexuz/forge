//! The rows for the physics shape.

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
                reshape(collider, kind, asset, &shapes);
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
                reshape(collider, needed, None, &shapes);
            }
            collider.body = match kind {
                0 => Body::Static,
                1 => Body::Dynamic { mass },
                2 => Body::Kinematic,
                3 => Body::Character { mass },
                _ => Body::Sensor,
            };
            breakable::fit(parts);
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

fn shape(parts: &Components) -> Option<&Shape> {
    Some(&parts.collider.as_ref()?.shape)
}

/// Turn a collider into another kind of shape that takes up the same room.
pub(super) fn reshape(
    collider: &mut Collider,
    kind: usize,
    model: Option<String>,
    shapes: &ModelShapes,
) {
    let sides = match &collider.shape {
        Shape::Box(sides) => *sides,
        Shape::Sphere { radius } => [radius * 2.0; 3],
        Shape::Capsule { radius, height } => [radius * 2.0, *height, radius * 2.0],
        Shape::Mesh(asset) => match shapes.model_bounds(asset) {
            Some(bounds) => {
                collider.offset = bounds.center().to_array().map(|v| v as f32);
                let full = bounds.max - bounds.min;
                full.to_array().map(|v| (v as f32).max(0.01))
            }
            None => [1.0; 3],
        },
    };
    let wide = sides[0].max(sides[2]) * 0.5;
    collider.shape = match (kind, model) {
        (1, _) => Shape::Sphere {
            radius: wide.max(sides[1] * 0.5),
        },
        (2, _) => Shape::Capsule {
            radius: wide,
            height: sides[1].max(wide * 2.0),
        },
        (3, Some(model)) => {
            collider.offset = [0.0; 3];
            Shape::Mesh(model)
        }
        _ => Shape::Box(sides),
    };
}
