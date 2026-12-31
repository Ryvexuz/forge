//! `stones [HOW MANY] [CORNERS …]`: what stones of many corners cost as pieces that are the whole shape, against one
//! hull that keeps the corners that matter most. A heap of them falls into a yard.

#[path = "../tests/common/mod.rs"]
mod common;

use std::error::Error;
use std::sync::Arc;
use std::time::Instant;

use bodies::hull::{Hull, Pieces};
use bodies::math::{Mat3, Vec3};
use bodies::shape::{Mass, Shape};
use bodies::tuning::MOST_HULL;
use bodies::world::{NewCollider, Weight};
use common::{DT, Dice, at, dynamic, heap, v, world};

fn main() -> Result<(), Box<dyn Error>> {
    let many = std::env::args().nth(1).map_or(Ok(100), |n| n.parse())?;
    println!("corners  as         pieces  to cut, ms   a step, us: best  middle  sinks, mm");
    let corners: Result<Vec<usize>, _> = std::env::args().skip(2).map(|n| n.parse()).collect();
    let corners = Some(corners?).filter(|all| !all.is_empty());
    for corners in corners.unwrap_or(vec![40, 200, 1000, 4096]) {
        let mut dice = Dice(corners as u64);
        let points: Vec<Vec3> = (0..corners)
            .map(|_| dice.turn().rotate_vec(Vec3::X) * v(0.35, 0.25, 0.3))
            .collect();
        for whole in [false, true] {
            let begun = Instant::now();
            let made = if whole {
                Hull::pieces(&points, MOST_HULL)?
            } else {
                let hull = Hull::of(&points)?;
                let (mass, centre, inertia) = (hull.volume, hull.centre, hull.inertia);
                Pieces {
                    hulls: vec![hull],
                    mass: Mass {
                        mass,
                        centre,
                        inertia,
                    },
                }
            };
            let cut = begun.elapsed().as_secs_f64() * 1e3;
            let mut took = Vec::new();
            let mut deepest = 0f32;
            for _ in 0..3 {
                let mut world = world();
                heap(&mut world, 0, Vec3::ZERO);
                let shapes: Vec<Shape> = made
                    .hulls
                    .iter()
                    .map(|h| Shape::Hull(Arc::new(h.clone())))
                    .collect();
                let mut stones = Vec::new();
                for i in 0..many {
                    let (x, z) = ((i % 5) as f32 - 2.0, (i / 5 % 5) as f32 - 2.0);
                    let body = world.add_body(&dynamic(at(x, 1.0 + (i / 25) as f32, z)))?;
                    for (k, shape) in shapes.iter().enumerate() {
                        let part = if k == 0 { 1000.0 } else { 0.0 };
                        let mass = Mass {
                            mass: made.mass.mass * part,
                            centre: made.mass.centre,
                            inertia: Mat3 {
                                cols: made.mass.inertia.cols.map(|c| c * part),
                            },
                        };
                        let collider = NewCollider {
                            weight: Weight::Exact(mass),
                            ..NewCollider::new(shape.clone())
                        };
                        world.add_collider(body, &collider)?;
                    }
                    stones.push(body);
                }
                let begun = Instant::now();
                for _ in 0..180 {
                    world.step(DT)?;
                }
                took.push(begun.elapsed().as_secs_f64() * 1e6 / 180.0);
                for body in stones.iter().filter_map(|&id| world.body(id)) {
                    let low = points.iter().map(|&p| body.pose.point(p).y);
                    deepest = deepest.max(-low.fold(f32::MAX, f32::min));
                }
            }
            took.sort_by(f64::total_cmp);
            println!(
                "{corners:7}  {:9}  {:6}  {cut:10.2}  {:17.1} {:7.1}  {:9.1}",
                if whole { "the whole" } else { "one hull" },
                made.hulls.len(),
                took[0],
                took[1],
                1e3 * deepest,
            );
        }
    }
    Ok(())
}
