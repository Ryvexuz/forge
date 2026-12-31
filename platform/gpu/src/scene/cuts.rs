//! The simpler versions of models as files, for making them takes long: 9 seconds of processor time
//! for a street of 2.8 million triangles.
use super::levels::{self, Added, BY, Cut, CutPart, Level, STEPS, STRAYS, Simpler};
use super::model::Model;
use adaptive_geom::{Bound, Piece};
use bytemuck::cast_slice;
use picture_blocks::{Store, Sum};
use std::ops::Range;
use std::sync::Arc;

/// Raise this when the same model gets other versions than before, or when the files change.
const VERSION: u32 = 5;
/// Numbers for each piece.
const PIECE: usize = 16;

/// The same as [`levels::make`], from `store` if somebody made them before.
pub(super) fn make(store: Option<&Arc<Store>>, model: &Model, indices: &mut Vec<u32>) -> Simpler {
    let Some(store) = store.filter(|_| levels::worthwhile(model)) else {
        return levels::make(BY, model, indices);
    };
    let sum = sum_of(model);
    if let Some(found) = store.find(sum).and_then(|file| read(&file, model, indices)) {
        return found;
    }
    let made = levels::make(BY, model, indices);
    store.write_down(sum, written(model, indices, &made));
    made
}

/// Of all that the versions depend on.
fn sum_of(model: &Model) -> Sum {
    let mut parts = vec![VERSION, BY as u32, u32::from(model.flat)];
    parts.extend(STRAYS.iter().chain(&STEPS).map(|v| v.to_bits()));
    for part in &model.parts {
        let shape = &part.geometry;
        parts.extend([
            shape.first_index,
            shape.indices,
            shape.first_vertex,
            shape.vertices,
            shape.targets,
            shape.deltas,
            shape.radius.to_bits(),
            u32::from(part.skinned),
        ]);
        parts.extend(part.transform.as_flattened().iter().map(|v| v.to_bits()));
        parts.push(shape.joints.len() as u32);
        parts.extend(shape.joints.iter().map(|(joint, ..)| joint));
    }
    Sum::of_all(&[
        cast_slice(&parts),
        cast_slice(&model.indices),
        cast_slice(&model.positions),
        cast_slice(&model.frames),
        cast_slice(&model.looks),
        cast_slice(&model.skin),
        cast_slice(&model.deltas),
        cast_slice(&model.rest),
    ])
}

/// All indices where the model is cut into pieces, for its own may have changed places, and
/// otherwise those after its own.
fn written(model: &Model, indices: &[u32], made: &Simpler) -> Vec<u8> {
    let Simpler { levels, cut, added } = made;
    let new = &indices[if cut.is_some() {
        0
    } else {
        model.indices.len()
    }..];
    let mut out = vec![new.len() as u32, levels.len() as u32];
    for level in levels {
        out.extend([level.error.to_bits(), level.count as u32]);
        out.extend(
            level
                .parts
                .iter()
                .flat_map(|(first, count)| [*first, *count]),
        );
    }
    out.push(u32::from(cut.is_some()));
    if let Some(cut) = cut {
        out.push(cut.pieces.len() as u32);
        out.extend(cut.pieces.iter().flat_map(numbers));
        for part in &cut.parts {
            out.extend([part.pieces.start, part.pieces.end, part.most.len() as u32]);
            out.extend(
                part.most
                    .iter()
                    .flat_map(|(error, count)| [error.to_bits(), *count]),
            );
        }
    }
    out.push(added.was.len() as u32);
    out.extend(added.was.iter().chain(&added.normals).chain(&added.colors));
    let reals = added.positions.as_flattened().iter();
    out.extend(reals.chain(added.uvs.as_flattened()).map(|v| v.to_bits()));
    out.extend(new);
    out.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn numbers(piece: &Piece) -> [u32; PIECE] {
    let bound = |b: &Bound| [b.center[0], b.center[1], b.center[2], b.radius, b.error];
    let mut out = [0; PIECE];
    let [x, y, z] = piece.center;
    let reals = [x, y, z, piece.radius].into_iter();
    let reals = reals.chain(bound(&piece.own)).chain(bound(&piece.next));
    out.iter_mut()
        .zip(reals)
        .for_each(|(to, v)| *to = v.to_bits());
    out[14..].copy_from_slice(&[piece.first, piece.count]);
    out
}

fn piece_of(from: &[u32]) -> Piece {
    let real = |at: usize| f32::from_bits(from[at]);
    let bound = |at: usize| Bound {
        center: [real(at), real(at + 1), real(at + 2)],
        radius: real(at + 3),
        error: real(at + 4),
    };
    Piece {
        center: [real(0), real(1), real(2)],
        radius: real(3),
        own: bound(4),
        next: bound(9),
        first: from[14],
        count: from[15],
    }
}

/// Numbers one after the other.
struct Numbers<'a>(&'a [u32]);

impl<'a> Numbers<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u32]> {
        let (now, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(now)
    }

    fn one(&mut self) -> Option<usize> {
        Some(self.take(1)?[0] as usize)
    }
}

/// `None`, and no change to `indices`, if this does not belong to the model.
fn read(file: &[u8], model: &Model, indices: &mut Vec<u32>) -> Option<Simpler> {
    let (words, []) = file.as_chunks::<4>() else {
        return None;
    };
    let words: Vec<u32> = words.iter().map(|word| u32::from_le_bytes(*word)).collect();
    let mut from = Numbers(&words);
    let new = from.one()?;
    let mut levels = Vec::new();
    for _ in 0..from.one()? {
        let [error, count] = *from.take(2)? else {
            return None;
        };
        let parts = from.take(model.parts.len() * 2)?.as_chunks().0;
        levels.push(Level {
            error: f32::from_bits(error),
            count: count as usize,
            parts: parts
                .iter()
                .map(|[first, count]| (*first, *count))
                .collect(),
        });
    }
    let cut = match from.one()? {
        0 => None,
        _ => {
            let count = from.one()?;
            let pieces = from.take(count.checked_mul(PIECE)?)?.chunks(PIECE);
            let mut parts = Vec::new();
            for _ in &model.parts {
                let [start, end, most] = *from.take(3)? else {
                    return None;
                };
                let most = from.take((most as usize).checked_mul(2)?)?.as_chunks().0;
                parts.push(CutPart {
                    pieces: start..end,
                    most: (most.iter())
                        .map(|[error, count]| (f32::from_bits(*error), *count))
                        .collect(),
                });
            }
            Some(Cut {
                pieces: pieces.map(piece_of).collect(),
                parts,
            })
        }
    };
    let more = from.one()?;
    let mut list = |wide: usize| from.take(more.checked_mul(wide)?);
    let [was, normals, colors] = [list(1)?, list(1)?, list(1)?].map(<[u32]>::to_vec);
    let positions = list(3)?.as_chunks().0.iter();
    let uvs = list(2)?.as_chunks().0.iter();
    let added = Added {
        was,
        normals,
        colors,
        positions: positions.map(|p| p.map(f32::from_bits)).collect(),
        uvs: uvs.map(|uv| uv.map(f32::from_bits)).collect(),
    };
    let own = if cut.is_some() {
        0
    } else {
        model.indices.len()
    };
    let vertices = model.positions.len();
    let all = own.checked_add(new)?;
    let within = |first: u32, count: u32| first as usize + count as usize <= all;
    let whole = from.0.len() == new
        && (added.was.iter()).all(|index| (*index as usize) < vertices)
        && (from.0.iter()).all(|index| (*index as usize) < vertices + more)
        && (levels.iter()).all(|level| level.parts.iter().all(|(first, n)| within(*first, *n)))
        && cut.as_ref().is_none_or(|cut| {
            new >= model.indices.len()
                && cut
                    .pieces
                    .iter()
                    .all(|piece| within(piece.first, piece.count))
                && (cut.parts.iter()).all(|part| {
                    let Range { start, end } = part.pieces.clone();
                    start <= end && end as usize <= cut.pieces.len() && !part.most.is_empty()
                })
        });
    if !whole {
        return None;
    }
    indices.truncate(own);
    indices.extend(from.0);
    Some(Simpler { levels, cut, added })
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::levels::By;
    use super::super::renderer::unorm8x4;
    use super::*;
    use scene::gltf::{GlbDocument, GlbMesh, GlbNode, GlbPlace, GlbPrimitive};

    /// A sheet with waves of so many squares in both directions.
    pub fn waves(squares: u32) -> Model {
        let (mut positions, mut normals, mut texcoords) = (Vec::new(), Vec::new(), Vec::new());
        let row = squares + 1;
        for at in 0..row * row {
            let [u, v] = [at % row, at / row].map(|i| i as f32 / squares as f32);
            positions.push([u, (u * 9.0).sin() * (v * 7.0).cos() * 0.1, v]);
            normals.push([0.0, 1.0, 0.0]);
            texcoords.push([u, v]);
        }
        let corners = (0..squares * squares).flat_map(|at| {
            let [a, b] = [0, row].map(|below| at / squares * row + at % squares + below);
            [a, b, a + 1, a + 1, b, b + 1]
        });
        let sheet = GlbPrimitive {
            positions,
            normals,
            texcoords,
            texcoords_1: Vec::new(),
            colors: Vec::new(),
            tangents: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: corners.collect(),
            material: None,
            morph_targets: Vec::new(),
        };
        let still: [[f64; 4]; 4] =
            std::array::from_fn(|r| std::array::from_fn(|c| f64::from(u8::from(r == c))));
        let document = GlbDocument {
            meshes: vec![GlbMesh {
                name: None,
                primitives: vec![sheet],
                morph_weights: Vec::new(),
            }],
            nodes: vec![GlbNode {
                name: None,
                parent: None,
                mesh: Some(0),
                skin: None,
                morph_weights: None,
                simpler: Vec::new(),
                place: GlbPlace {
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                },
                local_matrix: still,
                world_matrix: still,
            }],
            materials: Vec::new(),
            textures: Vec::new(),
            samplers: Vec::new(),
            images: Vec::new(),
            skins: Vec::new(),
            animations: Vec::new(),
            shown: vec![true],
            vrm: None,
        };
        Model::from_document(&document).unwrap()
    }

    #[test]
    fn what_was_written_down_is_what_was_made() {
        // The second one is large enough for pieces.
        let sizes = [(60, false), (130, true)];
        let all = [By::Meshoptimizer, By::Us].map(|by| sizes.map(|size| (by, size)));
        for (by, (squares, cut)) in all.into_iter().flatten() {
            let model = waves(squares);
            let mut indices = model.indices.clone();
            let made = levels::make(by, &model, &mut indices);
            assert!(made.levels.len() > 2 && made.cut.is_some() == cut);
            assert_eq!(made.added.was.is_empty(), by == By::Meshoptimizer);
            // Every new vertex is there, looks like something, and has a triangle.
            let all = levels::AllVertices::of(&model, &made.added);
            let count = model.positions.len() + made.added.was.len();
            assert_eq!(all.positions.len(), count);
            assert_eq!((all.frames.len(), all.looks.len()), (count, count));
            let used: std::collections::HashSet<u32> = indices.iter().copied().collect();
            assert!((0..count as u32).all(|i| used.contains(&i)));
            // They are where the sheet is, which goes from 0 to 1 and 0.1 up and down. Where few are left, one stands a
            // little above the top of a wave to fit its slopes.
            for [x, y, z] in &all.positions[model.positions.len()..] {
                assert!((-0.03..1.03).contains(x) && (-0.03..1.03).contains(z) && y.abs() < 0.13);
            }
            let file = written(&model, &indices, &made);
            let mut read_back = model.indices.clone();
            assert_eq!(read(&file, &model, &mut read_back), Some(made));
            assert_eq!(read_back, indices);

            // A file that is too short, or has a number that is not among the vertices.
            let mut fresh = model.indices.clone();
            for damaged in [
                &file[..file.len() - 4],
                &file[..40],
                &[&file[..file.len() - 4], &[255; 4]].concat(),
            ] {
                assert_eq!(read(damaged, &model, &mut fresh), None);
            }
            // Or one of another model.
            assert_eq!(read(&file, &waves(20), &mut fresh), None);
            assert_eq!(fresh, model.indices);
        }
    }

    /// Many models have their shade in the colours of their vertices.
    #[test]
    fn simpler_versions_are_painted_as_the_model() {
        // From dark on one side to bright on the other, one third of the way wide.
        let shade = |x: f32| (x * 3.0 - 1.0).clamp(0.0, 1.0);
        for squares in [60, 130] {
            let mut model = waves(squares);
            // Without waves nothing but the colours needs any triangles.
            model.positions.iter_mut().for_each(|p| p[1] = 0.0);
            for (look, [x, ..]) in model.looks.iter_mut().zip(&model.positions) {
                look.color = unorm8x4([shade(*x), 1.0, 1.0, 1.0]);
            }
            for by in [By::Meshoptimizer, By::Us] {
                let mut indices = model.indices.clone();
                let made = levels::make(by, &model, &mut indices);
                let all = levels::AllVertices::of(&model, &made.added);
                let red = |i: u32| f32::from(all.looks[i as usize].color.to_le_bytes()[0]) / 255.0;
                for level in made.levels.iter().take(3) {
                    let (first, count) = level.parts[0];
                    let own = &indices[first as usize..(first + count) as usize];
                    let (mut wrong, mut whole) = (0.0, 0.0);
                    for t in own.as_chunks::<3>().0 {
                        let [a, b, c] = t.map(|i| all.positions[i as usize]);
                        let area = (b[0] - a[0]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[0] - a[0]);
                        let mean = t.map(red).iter().sum::<f32>() / 3.0;
                        wrong += (mean - shade((a[0] + b[0] + c[0]) / 3.0)).abs() * area.abs();
                        whole += area.abs();
                    }
                    assert!(wrong < 0.02 * whole, "{by:?} {squares}: {}", wrong / whole);
                }
            }
        }
    }

    #[test]
    fn another_model_has_another_name() {
        let model = waves(20);
        let same = sum_of(&model);
        assert_eq!(same, sum_of(&model.clone()));
        let mut moved = model.clone();
        moved.positions[7][1] += 1e-4;
        let mut larger = model.clone();
        larger.parts[0].transform[0][0] = 2.0;
        let mut turned = model;
        turned.indices.swap(0, 1);
        for other in [moved, larger, turned] {
            assert_ne!(sum_of(&other), same);
        }
    }

    #[test]
    fn the_next_start_finds_them() {
        let folder = std::env::temp_dir().join(format!("cuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let model = waves(60);
        let cut = |store: &Arc<Store>| {
            let mut indices = model.indices.clone();
            let made = make(Some(store), &model, &mut indices);
            store.finish();
            (made, indices)
        };
        let fresh = || Arc::new(Store::new([folder.clone()]));
        let first = cut(&fresh());
        let store = fresh();
        assert_eq!(cut(&store), first);
        let (files, missing) = store.wanted();
        assert_eq!((files.len(), missing), (1, 0));
        // Something else of that name with a right sum shows that the file is what counts.
        let other = Simpler {
            levels: vec![first.0.levels[0].clone()],
            ..Simpler::default()
        };
        store.write_down(sum_of(&model), written(&model, &first.1, &other));
        store.finish();
        assert_eq!(cut(&fresh()).0, other);
        // A damaged file is made again.
        std::fs::write(&files[0], b"something else").unwrap();
        assert_eq!(cut(&fresh()), first);
        assert!(std::fs::metadata(&files[0]).unwrap().len() > 100);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
