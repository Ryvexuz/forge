//! Surfaces in pieces of several sizes.
use adaptive_geom::simpler::Unfit;
use adaptive_geom::tree::Tree;
use adaptive_geom::{Bound, PIECE_TRIANGLES, Pieces, Surface};
use std::collections::HashMap;
use std::time::Instant;

/// How far a lumpy ball reaches in a direction of length one.
fn reach([x, y, z]: [f32; 3]) -> f32 {
    1.0 + 0.04 * (7.0 * x).sin() * (6.0 * y).cos() + 0.01 * (31.0 * z + 17.0 * x).sin()
}

/// Who makes the pieces: meshoptimizer, or we, with vertices that stay or that move.
#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    Meshopt,
    Us,
    UsMoving,
}

const ALL: [By; 3] = [By::Meshopt, By::Us, By::UsMoving];

#[derive(Clone)]
struct Ball {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// Six squares blown up to a ball, each with vertices of its own.
fn ball(side: u32) -> Ball {
    let mut out = Ball {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    for face in 0..6 {
        let (axis, sign) = (face % 3, if face < 3 { 1.0 } else { -1.0 });
        let first = out.positions.len() as u32;
        for i in 0..=side {
            for j in 0..=side {
                let [u, v] = [i, j].map(|k| k as f32 / side as f32);
                let mut p = [0.0; 3];
                p[axis] = sign;
                // The same numbers for both sides of an edge.
                p[(axis + 1) % 3] = (2.0 * i as f32 - side as f32) / side as f32;
                p[(axis + 2) % 3] = (2.0 * j as f32 - side as f32) / side as f32;
                let length = p.iter().map(|v| v * v).sum::<f32>().sqrt();
                let way = p.map(|v| v / length);
                out.positions.push(way.map(|v| v * reach(way)));
                out.normals.push(way);
                out.uvs.push([u, v]);
            }
        }
        for i in 0..side {
            for j in 0..side {
                let a = first + i * (side + 1) + j;
                let (b, c, d) = (a + side + 1, a + 1, a + side + 2);
                let two = if sign > 0.0 {
                    [a, b, d, a, d, c]
                } else {
                    [a, d, b, a, c, d]
                };
                out.indices.extend(two);
            }
        }
    }
    out
}

impl Ball {
    fn surface<'a>(&'a self, held: &'a [bool]) -> Surface<'a> {
        Surface {
            indices: &self.indices,
            positions: &self.positions,
            normals: &self.normals,
            uvs: &self.uvs,
            more: &[],
            held,
        }
    }

    /// The pieces, and the ball with all vertices that they have.
    fn pieces(&self, by: By, held: &[bool]) -> (Self, Pieces) {
        let surface = self.surface(held);
        let mut all = self.clone();
        if by == By::Meshopt {
            return (all, surface.pieces());
        }
        let Tree { pieces, new } = surface.tree(by == By::UsMoving).unwrap();
        assert!(by == By::UsMoving || new.positions.is_empty());
        for (i, was) in new.was.iter().enumerate() {
            assert!((*was as usize) < self.positions.len());
            let long: f32 = new.normals[i].iter().map(|v| v * v).sum();
            assert!((long - 1.0).abs() < 1e-4);
        }
        all.positions.extend(new.positions);
        all.normals.extend(new.normals);
        all.uvs.extend(new.uvs);
        assert_eq!(all.positions.len(), all.normals.len());
        assert_eq!(all.positions.len(), all.uvs.len());
        (all, pieces)
    }

    /// Edges between places that do not have as many triangles on one side as on the other.
    fn gaps(&self, indices: &[u32]) -> usize {
        let mut edges: HashMap<([u32; 3], [u32; 3]), i32> = HashMap::new();
        let place = |i: u32| self.positions[i as usize].map(|v| (v + 0.0).to_bits());
        for t in indices.as_chunks::<3>().0 {
            for k in 0..3 {
                let (a, b) = (place(t[k]), place(t[(k + 1) % 3]));
                if a < b {
                    *edges.entry((a, b)).or_default() += 1;
                } else {
                    *edges.entry((b, a)).or_default() -= 1;
                }
            }
        }
        edges.values().filter(|sides| **sides != 0).count()
    }

    /// How far the middles of these triangles are from the real surface, at most.
    fn strays(&self, indices: &[u32]) -> f32 {
        let far = |t: &[u32; 3]| {
            let at: [f32; 3] = std::array::from_fn(|k| {
                t.map(|i| self.positions[i as usize][k] / 3.0).iter().sum()
            });
            let length = at.iter().map(|v| v * v).sum::<f32>().sqrt();
            (length - reach(at.map(|v| v / length))).abs()
        };
        indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(far)
            .fold(0.0, f32::max)
    }
}

fn chosen(pieces: &Pieces, fine: impl Fn(&Bound) -> bool) -> Vec<u32> {
    let stands = pieces.all.iter().filter(|p| p.stands(&fine));
    let range = |first: u32, count: u32| first as usize..(first + count) as usize;
    stands
        .flat_map(|p| &pieces.indices[range(p.first, p.count)])
        .copied()
        .collect()
}

/// Whether it strays by less than that, seen from one metre away. What is further away may stray more.
fn from(eye: [f32; 3], allowed: f32) -> impl Fn(&Bound) -> bool {
    move |b| {
        let away: f32 = (0..3).map(|k| (b.center[k] - eye[k]).powi(2)).sum();
        b.error <= allowed * (away.sqrt() - b.radius).max(0.0)
    }
}

#[test]
fn the_finest_pieces_are_the_surface() {
    ALL.into_iter().for_each(finest_is_the_surface);
}

fn finest_is_the_surface(by: By) {
    let ball = ball(64);
    let (all, pieces) = ball.pieces(by, &[]);
    let sorted = |indices: &[u32]| {
        let mut all: Vec<[u32; 3]> = indices.as_chunks::<3>().0.to_vec();
        for t in &mut all {
            let least = (0..3).min_by_key(|k| t[*k]).unwrap();
            t.rotate_left(least);
        }
        all.sort_unstable();
        all
    };
    let own = chosen(&pieces, |_| false);
    assert_eq!(sorted(&own), sorted(&ball.indices));
    assert_eq!(own, pieces.indices[..pieces.finest]);
    for piece in &pieces.all {
        assert!(piece.count > 0 && piece.count as usize <= 3 * PIECE_TRIANGLES);
        assert!(piece.own.error <= piece.next.error);
        // What is around the next ones is around these too.
        let gap: f32 = (0..3)
            .map(|k| (piece.own.center[k] - piece.next.center[k]).powi(2))
            .sum();
        assert!(gap.sqrt() + piece.own.radius <= piece.next.radius + 1e-4);
        for i in &pieces.indices[piece.first as usize..][..piece.count as usize] {
            let p = all.positions[*i as usize];
            let gap: f32 = (0..3).map(|k| (p[k] - piece.center[k]).powi(2)).sum();
            assert!(gap.sqrt() <= piece.radius + 1e-4);
        }
    }
}

#[test]
fn no_gap_opens_between_fine_and_coarse() {
    ALL.into_iter().for_each(no_gap_opens);
}

fn no_gap_opens(by: By) {
    let ball = ball(96);
    let (ball, pieces) = ball.pieces(by, &[]);
    assert_eq!(ball.gaps(&ball.indices), 0);
    let whole = ball.indices.len();
    // The triangles that it is made of stray too.
    let own = ball.strays(&ball.indices);
    for allowed in [1e-4, 5e-4, 2e-3, 1e-2] {
        let everywhere = chosen(&pieces, |b| b.error <= allowed);
        assert_eq!(ball.gaps(&everywhere), 0, "{allowed} everywhere");
        let strays = ball.strays(&everywhere);
        assert!(
            strays < own + 1.5 * allowed,
            "{strays} instead of {allowed}"
        );
        let near = chosen(&pieces, from([1.06, 0.0, 0.0], allowed));
        assert_eq!(ball.gaps(&near), 0, "{allowed} from nearby");
        // Nothing is further away than this.
        let far = chosen(&pieces, |b| b.error <= allowed * 2.2);
        assert!(near.len() < whole && near.len() >= far.len());
        println!(
            "{by:?} {allowed}: {} of {} triangles, {} from nearby, strays {strays}",
            everywhere.len() / 3,
            whole / 3,
            near.len() / 3,
        );
    }
    let least = chosen(&pieces, |b| b.error < f32::MAX);
    assert!(least.len() < whole / 100, "{} are left", least.len() / 3);
}

#[test]
fn held_vertices_stay() {
    ALL.into_iter().for_each(held_stay);
}

fn held_stay(by: By) {
    let ball = ball(48);
    // As if another surface went on where the first of the squares ends.
    let first = 49 * 49;
    let held: Vec<bool> = (ball.positions.iter().enumerate())
        .map(|(i, _)| i < first && [0, 48].iter().any(|e| i / 49 == *e || i % 49 == *e))
        .collect();
    let one = Ball {
        indices: ball.indices[..48 * 48 * 6].to_vec(),
        ..ball
    };
    let (_, pieces) = one.pieces(by, &held);
    let least = chosen(&pieces, |b| b.error < f32::MAX);
    assert!(least.len() < one.indices.len() / 4);
    for (i, _) in held.iter().enumerate().filter(|(_, held)| **held) {
        assert!(least.contains(&(i as u32)));
    }
}

#[test]
fn versions_stay_within_their_errors() {
    let ball = ball(48);
    let own = ball.strays(&ball.indices);
    let errors = [0.001, 0.004, 0.016];
    for moving in [false, true] {
        let made = ball.surface(&[]).versions(moving, &errors).unwrap();
        assert_eq!(made.all.len(), errors.len());
        assert_eq!(made.new.was.is_empty(), !moving);
        let mut all = ball.clone();
        all.positions.extend(&made.new.positions);
        let mut before = ball.indices.len();
        for (version, error) in made.all.iter().zip(errors) {
            assert_eq!(all.gaps(version), 0);
            let strays = all.strays(version);
            assert!(strays < own + 1.5 * error, "{strays} instead of {error}");
            assert!(
                version.len() < before * 7 / 10,
                "{} are left",
                version.len()
            );
            before = version.len();
        }
    }
}

#[test]
fn nothing_comes_of_nothing() {
    let ball = ball(1);
    let empty = Ball {
        indices: Vec::new(),
        ..ball
    };
    for by in ALL {
        assert_eq!(empty.pieces(by, &[]).1, Pieces::default());
    }
}

#[test]
fn broken_input_is_an_error() {
    let ball = ball(4);
    let whole = ball.surface(&[]);
    let unfit = |surface: Surface| surface.tree(true).unwrap_err();
    let far = ball.positions.len() as u32;
    let indices = [0, 1, far];
    assert_eq!(
        unfit(Surface {
            indices: &indices,
            ..whole
        }),
        Unfit::Index(far)
    );
    assert_eq!(
        unfit(Surface {
            normals: &ball.normals[1..],
            ..whole
        }),
        Unfit::Lists
    );
    assert_eq!(
        unfit(Surface {
            uvs: &ball.uvs[1..],
            ..whole
        }),
        Unfit::Lists
    );
    let more = [0.0; 7];
    assert_eq!(
        unfit(Surface {
            more: &more,
            ..whole
        }),
        Unfit::Lists
    );
    assert_eq!(
        unfit(Surface {
            held: &[true],
            ..whole
        }),
        Unfit::Lists
    );
    // Numbers that are none do not stop it.
    let mut torn = ball.clone();
    for i in (0..torn.positions.len()).step_by(7) {
        torn.positions[i] = [f32::NAN, f32::INFINITY, 0.0];
    }
    for moving in [false, true] {
        let made = torn.surface(&[]).tree(moving);
        assert!(made.is_ok());
    }
}

#[test]
fn any_number_of_threads_makes_the_same_tree() {
    // More than are cut in one go.
    let ball = ball(80);
    let make = |threads| threads::Pool::new(threads).run(|| ball.surface(&[]).tree(true).unwrap());
    let one = make(1);
    assert!(one.pieces.finest > 3 * 32_768);
    for threads in [2, 5] {
        assert!(make(threads) == one);
    }
}

#[test]
#[ignore = "measures"]
fn how_long_large_surfaces_take() {
    for side in [128, 300, 650] {
        let ball = ball(side);
        for by in ALL {
            let start = Instant::now();
            let (_, pieces) = ball.pieces(by, &[]);
            println!(
                "{by:?}: {} triangles: {} pieces, {} indices in {} ms",
                ball.indices.len() / 3,
                pieces.all.len(),
                pieces.indices.len(),
                start.elapsed().as_millis()
            );
        }
    }
}
