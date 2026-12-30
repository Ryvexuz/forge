//! Builds a scene of the engine benchmark in our engine, for the benchmark and the tests.

#[path = "../../../game-physics/bench/scene.rs"]
#[allow(dead_code)]
pub mod scene;

use std::sync::Arc;

use bodies::body::{BodyId, Kind};
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::joint::{Hinge, JointKind, SwingTwist};
use bodies::math::{Pose, Quat, Vec3};
use bodies::shape::{Capsule, Shape};
use bodies::surface::Mesh;
use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};
use scene::{FRICTION, GRAVITY, Joint, Scene, V3};
use threads::Pool;

pub type Any<T> = Result<T, Box<dyn std::error::Error>>;

pub fn v(p: V3) -> Vec3 {
    Vec3::from_array(p)
}

pub fn build(scene: &Scene, pool: Pool, substeps: u32) -> Any<(World, Vec<BodyId>)> {
    let mut world = World::new(Config {
        gravity: Vec3::new(0.0, GRAVITY, 0.0),
        pool,
        substeps,
        sleep: scene.sleep.is_some(),
        ..Config::default()
    })?;
    let mut shapes = Vec::new();
    for shape in &scene.shapes {
        shapes.push(match shape {
            scene::Shape::Box(half) => Shape::Hull(Arc::new(Hull::cube(v(*half))?)),
            scene::Shape::Capsule {
                half_height,
                radius,
            } => Shape::Capsule(Capsule {
                a: Vec3::Y * -*half_height,
                b: Vec3::Y * *half_height,
                radius: *radius,
            }),
            scene::Shape::Hull(points) => {
                let points: Vec<Vec3> = points.iter().copied().map(v).collect();
                Shape::Hull(Arc::new(Hull::of(&points)?))
            }
        });
    }
    let material = Material {
        friction: FRICTION,
        ..Material::default()
    };
    let [sleep_speed, sleep_after] = scene.sleep.unwrap_or([0.05, 0.5]);
    let mut ids = Vec::new();
    for body in &scene.bodies {
        let id = world.add_body(&NewBody {
            kind: if body.mass == 0.0 {
                Kind::Static
            } else {
                Kind::Dynamic
            },
            pose: Pose::new(v(body.position), Quat::from_xyzw(body.rotation)),
            velocity: v(body.velocity),
            spin: v(body.spin),
            // Rapier sleeps below twice its sleep speed, and the others do so here too.
            sleep_speed: 2.0 * sleep_speed,
            sleep_after,
            ..NewBody::default()
        })?;
        world.add_collider(
            id,
            &NewCollider {
                weight: Weight::Mass(body.mass),
                material,
                ..NewCollider::new(shapes[body.shape].clone())
            },
        )?;
        ids.push(id);
    }
    if !scene.mesh_vertices.is_empty() {
        let vertices: Vec<Vec3> = scene.mesh_vertices.iter().copied().map(v).collect();
        let ground = Shape::Mesh {
            mesh: Arc::new(Mesh::new(&vertices, &scene.mesh_triangles)?),
            scale: Vec3::ONE,
        };
        let id = world.add_body(&NewBody::default())?;
        let ground = NewCollider {
            material,
            ..NewCollider::new(ground)
        };
        world.add_collider(id, &ground)?;
    }
    for joint in &scene.joints {
        let (a, b, anchor) = joint.bodies();
        let (axis, kind) = match *joint {
            Joint::Swing {
                axis, swing, twist, ..
            } => (
                axis,
                JointKind::SwingTwist(SwingTwist::circular(swing, twist)),
            ),
            Joint::Hinge { axis, limits, .. } => {
                let mut hinge = Hinge::new();
                hinge.limits = Some(limits);
                (axis, JointKind::Hinge(hinge))
            }
        };
        // One frame in the world, seen from each body, so that both agree on where zero is.
        let frame = Pose::new(v(anchor), from_x_to(v(axis)));
        let within = |i: usize| {
            let body = &scene.bodies[i];
            Pose::new(v(body.position), Quat::from_xyzw(body.rotation)).seen(&frame)
        };
        let frames = [within(a), within(b)];
        world.add_joint(&NewJoint::new(Some(ids[a]), ids[b], frames, kind))?;
    }
    Ok((world, ids))
}

/// The shortest turn that takes `x` to a unit vector.
fn from_x_to(to: Vec3) -> Quat {
    let axis = Vec3::X.cross(to);
    let w = 1.0 + to.x;
    if w < 1e-6 {
        return Quat::new(0.0, 0.0, 1.0, 0.0);
    }
    Quat::new(w, axis.x, axis.y, axis.z).normalize()
}
