//! `add_bench [HOW MANY …]`: where the time goes when bodies are added to a world that has a floor, and what the
//! first step after it costs, which has to find out what touches. In nanoseconds for each body.

#[path = "../tests/common/mod.rs"]
mod common;

use std::error::Error;
use std::hint::black_box;
use std::time::Instant;

use bodies::body::BodyId;
use bodies::hull::Hull;
use bodies::shape::Shape;
use bodies::world::{NewBody, NewCollider, World};
use common::{DT, Dice, at, dynamic, floor, v, world};

/// Rubble: boxes that nearly touch, in the order in which a game would name them.
fn rubble(count: usize) -> Vec<NewBody> {
    let mut dice = Dice(count as u64);
    let side = (count as f32).cbrt().ceil() as usize;
    let place = |i: usize| [i % side, i / side / side, i / side % side].map(|k| k as f32);
    (0..count)
        .map(|i| {
            let [x, y, z] = place(i);
            let mut pose = at(0.42 * x, 0.3 + 0.42 * y, 0.42 * z);
            pose.turn = dice.turn();
            dynamic(pose)
        })
        .collect()
}

fn middle(all: &mut [f64], count: usize) -> f64 {
    all.sort_by(f64::total_cmp);
    all[all.len() / 4] * 1e9 / count as f64
}

fn main() -> Result<(), Box<dyn Error>> {
    let counts: Result<Vec<usize>, _> = std::env::args().skip(1).map(|n| n.parse()).collect();
    println!("  many    hull    body  collider  all three    at once   first step   the next");
    for count in Some(counts?)
        .filter(|c| !c.is_empty())
        .unwrap_or(vec![200, 1000, 4000])
    {
        let bodies = rubble(count);
        let half = v(0.2, 0.15, 0.18);
        let mut took: [Vec<f64>; 7] = Default::default();
        for _ in 0..(40_000 / count).clamp(9, 60) {
            let begun = Instant::now();
            let shapes: Vec<Shape> = (0..count)
                .map(|_| Ok(Shape::Hull(Hull::cube(black_box(half))?.into())))
                .collect::<Result<_, Box<dyn Error>>>()?;
            took[0].push(begun.elapsed().as_secs_f64());

            let mut parts = [ready(), ready(), ready()];
            let begun = Instant::now();
            let ids: Vec<BodyId> = (bodies.iter())
                .map(|body| parts[0].add_body(body))
                .collect::<Result<_, _>>()?;
            took[1].push(begun.elapsed().as_secs_f64());
            let begun = Instant::now();
            for (&id, shape) in ids.iter().zip(&shapes) {
                parts[0].add_collider(id, &NewCollider::new(shape.clone()))?;
            }
            took[2].push(begun.elapsed().as_secs_f64());

            let begun = Instant::now();
            for body in &bodies {
                let id = parts[1].add_body(body)?;
                let shape = Shape::Hull(Hull::cube(black_box(half))?.into());
                parts[1].add_collider(id, &NewCollider::new(shape))?;
            }
            took[3].push(begun.elapsed().as_secs_f64());
            let begun = Instant::now();
            let made: Vec<NewCollider> = (0..count)
                .map(|_| {
                    Ok(NewCollider::new(Shape::Hull(
                        Hull::cube(black_box(half))?.into(),
                    )))
                })
                .collect::<Result<_, Box<dyn Error>>>()?;
            let all: Vec<_> = (bodies.iter().zip(&made))
                .map(|(body, part)| (body.clone(), std::slice::from_ref(part)))
                .collect();
            parts[2].add_bodies(&all)?;
            took[4].push(begun.elapsed().as_secs_f64());
            for step in &mut took[5..] {
                let begun = Instant::now();
                parts[2].step(DT)?;
                step.push(begun.elapsed().as_secs_f64());
            }
        }
        let [hull, body, collider, all, once, first, next] =
            took.each_mut().map(|t| middle(t, count));
        println!(
            "{count:6} {hull:7.0} {body:7.0} {collider:9.0} {all:10.0} {once:10.0} {first:12.0} {next:10.0}"
        );
    }
    Ok(())
}

fn ready() -> World {
    let mut world = world();
    floor(&mut world);
    world
}
