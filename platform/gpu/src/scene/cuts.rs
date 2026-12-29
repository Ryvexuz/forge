//! The simpler versions of models as files, for making them takes long: 9 seconds of processor time
//! for a street of 2.8 million triangles.
use super::levels::{self, Cut, CutPart, Level, STEPS, STRAYS};
use super::model::Model;
use adaptive_geom::{Bound, Piece};
use bytemuck::cast_slice;
use picture_blocks::{Store, Sum};
use std::ops::Range;
use std::sync::Arc;

/// Raise this when the same model gets other versions than before, or when the files change.
const VERSION: u32 = 3;
/// Numbers for each piece.
const PIECE: usize = 16;

/// The same as [`levels::make`], from `store` if somebody made them before.
pub(super) fn make(
    store: Option<&Arc<Store>>,
    model: &Model,
    indices: &mut Vec<u32>,
) -> (Vec<Level>, Option<Cut>) {
    let Some(store) = store.filter(|_| levels::worthwhile(model)) else {
        return levels::make(model, indices);
    };
    let sum = sum_of(model);
    if let Some(found) = store.find(sum).and_then(|file| read(&file, model, indices)) {
        return found;
    }
    let made = levels::make(model, indices);
    store.write_down(sum, written(model, indices, &made));
    made
}

/// Of all that the versions depend on.
fn sum_of(model: &Model) -> Sum {
    let mut parts = vec![VERSION, u32::from(model.flat)];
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
fn written(model: &Model, indices: &[u32], (levels, cut): &(Vec<Level>, Option<Cut>)) -> Vec<u8> {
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
fn read(file: &[u8], model: &Model, indices: &mut Vec<u32>) -> Option<(Vec<Level>, Option<Cut>)> {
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
    let own = if cut.is_some() {
        0
    } else {
        model.indices.len()
    };
    let all = own.checked_add(new)?;
    let within = |first: u32, count: u32| first as usize + count as usize <= all;
    let whole = from.0.len() == new
        && (from.0.iter()).all(|index| (*index as usize) < model.positions.len())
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
    Some((levels, cut))
}

#[cfg(test)]
pub(super) mod tests {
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
        for (squares, cut) in [(60, false), (130, true)] {
            let model = waves(squares);
            let mut indices = model.indices.clone();
            let made = levels::make(&model, &mut indices);
            assert!(made.0.len() > 2 && made.1.is_some() == cut);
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
        let other = (vec![first.0.0[0].clone()], None);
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
