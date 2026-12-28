//! Hands the decals and tracks of a [`Picture`](super::Picture) to the renderer: what they look
//! like, and their pictures.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::{Arc, Weak};

use gpu::scene::{self as scene, DecalPicture, DecalPictureId, DecalSource, SceneRenderer};

use super::decals::{LoadedDecal, ShownDecal, ShownTrack};
use super::picture::rows;

/// The names of the pictures of a decal, as in [`LoadedDecal::pictures`]. Several decals can have
/// the same.
type Names = [Option<String>; 4];

/// One set of pictures at the renderer.
struct Known {
    from: [Option<Weak<scene::PictureFile>>; 4],
    /// `None` if the renderer refused it.
    id: Option<DecalPictureId>,
}

/// What the points of a track belong to.
struct Laid {
    look: scene::Decal,
    key: u64,
    length: f32,
    depth: f32,
    points: Range<usize>,
}

#[derive(Default)]
pub struct Marks {
    pictures: BTreeMap<Names, Known>,
    pub decals: Vec<scene::Decal>,
    points: Vec<scene::TrackPoint>,
    laid: Vec<Laid>,
}

impl Marks {
    /// Uploads the pictures that the renderer does not have yet and frees the others. Decals of
    /// which `picture` does not know every one yet are left out until it does. Returns those that
    /// the renderer refused.
    pub fn set_pictures<'a>(
        &mut self,
        decals: impl Iterator<Item = &'a LoadedDecal>,
        picture: impl Fn(&str) -> Option<&'a Arc<scene::PictureFile>>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        let mut old = std::mem::take(&mut self.pictures);
        let mut failed = Vec::new();
        let all: BTreeSet<&Names> = decals.map(|decal| &decal.pictures).collect();
        for names in all {
            let found = names.each_ref().map(|name| picture(name.as_deref()?));
            if names
                .iter()
                .zip(found)
                .any(|(a, b)| a.is_some() != b.is_some())
            {
                continue;
            }
            let same = |known: &Known| {
                let pairs = known.from.iter().zip(found);
                pairs.into_iter().all(|(known, now)| match (known, now) {
                    (Some(known), Some(now)) => known.ptr_eq(&Arc::downgrade(now)),
                    (None, None) => true,
                    _ => false,
                })
            };
            let known = match old.remove(names) {
                Some(known) if same(&known) => known,
                before => {
                    remove(before, renderer);
                    let from = found.map(|picture| picture.map(Arc::downgrade));
                    let id = add(found, renderer);
                    let id = id.map_err(|error| {
                        let name = names.iter().flatten().next();
                        failed.push((name.cloned().unwrap_or_default(), error));
                    });
                    Known { from, id: id.ok() }
                }
            };
            self.pictures.insert(names.clone(), known);
        }
        for gone in old.into_values() {
            remove(Some(gone), renderer);
        }
        failed
    }

    /// Starts over, for a new renderer.
    pub fn forget(&mut self) {
        self.pictures.clear();
    }

    /// Takes what there is to see.
    pub fn collect(&mut self, decals: &[ShownDecal<'_>], tracks: &[ShownTrack<'_>]) {
        self.decals.clear();
        self.points.clear();
        self.laid.clear();
        for shown in decals {
            let look = self.look(shown.decal, shown.tint);
            self.decals.extend(look.map(|look| scene::Decal {
                transform: rows(shown.place),
                part: shown.part,
                ..look
            }));
        }
        for shown in tracks {
            let Some(look) = self.look(shown.decal, shown.tint) else {
                continue;
            };
            let from = self.points.len();
            let points = shown.points.iter().map(|point| scene::TrackPoint {
                position: point.at.to_array(),
                normal: point.normal.to_array(),
                width: point.width,
                opacity: point.opacity,
            });
            self.points.extend(points);
            let def = &shown.decal.def;
            let (handle, piece) = shown.key;
            self.laid.push(Laid {
                look,
                key: handle << 32 | u64::from(piece),
                length: def.repeat,
                depth: def.depth,
                points: from..self.points.len(),
            });
        }
    }

    pub fn tracks(&self) -> Vec<scene::Track<'_>> {
        let tracks = self.laid.iter().map(|laid| {
            let look = &laid.look;
            scene::Track {
                length: laid.length,
                depth: laid.depth,
                tint: look.tint,
                opacity: look.opacity,
                metallic: look.metallic,
                roughness: look.roughness,
                relief: look.relief,
                glow: look.glow,
                angle_fade: look.angle_fade,
                end_fade: look.end_fade,
                order: look.order,
                on: look.on,
                ..scene::Track::new(laid.key, look.picture, &self.points[laid.points.clone()])
            }
        });
        tracks.collect()
    }

    /// Everything but where it is, or `None` while its pictures are not there.
    fn look(&self, decal: &LoadedDecal, [r, g, b, opacity]: [f32; 4]) -> Option<scene::Decal> {
        let picture = self.pictures.get(&decal.pictures)?.id?;
        let def = &decal.def;
        // Without a picture of its light a decal does not shine.
        let shines = match def.glow {
            Some(_) => def.glow_strength,
            None => 0.0,
        };
        Some(scene::Decal {
            tint: [def.tint[0] * r, def.tint[1] * g, def.tint[2] * b],
            opacity: (def.opacity * opacity).clamp(0.0, 1.0),
            metallic: def.metallic,
            roughness: def.roughness,
            relief: def.relief,
            glow: [shines; 3],
            angle_fade: def.angle_fade.map(f32::to_radians),
            end_fade: def.end_fade,
            order: def.order,
            on: def.on.bits(),
            ..scene::Decal::new(picture, [[0.0; 4]; 3])
        })
    }
}

fn add(
    [color, normal, surface, glow]: [Option<&Arc<scene::PictureFile>>; 4],
    renderer: &mut SceneRenderer,
) -> Result<DecalPictureId, String> {
    // One without any picture is filled with its tint.
    let plain = scene::Picture {
        width: 1,
        height: 1,
        rgba: vec![255; 4],
    };
    let none = [color, normal, surface, glow].iter().all(Option::is_none);
    // As files, so that one of which the renderer has kept what it needs is not unpacked.
    fn source(file: Option<&Arc<scene::PictureFile>>) -> Option<&dyn DecalSource> {
        file.map(|file| file.as_ref() as &dyn DecalSource)
    }
    let picture = DecalPicture {
        color: source(color).or(none.then_some(&plain as &dyn DecalSource)),
        normal: source(normal),
        metal_rough: source(surface),
        glow: source(glow),
    };
    (renderer.add_decal_picture(&picture)).map_err(|error| error.to_string())
}

fn remove(known: Option<Known>, renderer: &mut SceneRenderer) {
    if let Some(id) = known.and_then(|known| known.id) {
        renderer.remove_decal_picture(id);
    }
}
