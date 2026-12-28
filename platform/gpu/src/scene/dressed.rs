//! Models with materials of nodes on them, for the flat pictures that stand in for plants far away.
//!
//! Those are drawn on the processor, where there are no shaders. So the nodes are followed here for a square of
//! the coordinates, and the model gets the picture that comes out in place of its own.
use super::decoded::PictureFile;
use super::graphs::kind_of;
use super::impostor::{Shrunk, lying, sum_of_image};
use super::model::{Image, Model, Picture};
use materials::{As, Blend, Compiled, Sides};
use picture_blocks::Sum;
use scene::gltf::{GlbAlphaMode, GlbMaterial, GlbSampler, GlbTextureInfo, GlbTextureTransform};
use std::sync::Arc;

/// Another one whenever the same nodes give another picture than before.
const VERSION: u32 = 1;
/// No picture that the nodes show needs more pixels along a side for that.
const MOST: u32 = 1024;
/// Pixels along a side of the picture of a material. The model is hardly larger where it is seen.
const WIDE: usize = 256;

/// A material of nodes, as [`Model::dressed`] needs it.
#[derive(Clone, Debug)]
pub struct Cloth {
    /// On this material of the model, or on all that have none of their own, as in [`super::Dress`].
    pub material: Option<u32>,
    pub compiled: Arc<Compiled>,
    /// For those that `compiled` lists. White is in place of missing ones.
    pub pictures: Vec<Option<Arc<PictureFile>>>,
}

impl Model {
    /// The same with these materials on it, as far as one can tell from a distance: with their colours and their
    /// holes. How a surface shines, what it gives off and what depends on where it is are left out.
    #[must_use]
    pub fn dressed(&self, cloths: &[Cloth]) -> Self {
        let mut out = self.clone();
        for at in 0..self.materials.len() {
            let own = cloths.iter().find(|c| c.material == Some(at as u32));
            let Some(cloth) = own.or_else(|| cloths.iter().find(|c| c.material.is_none())) else {
                continue;
            };
            if !self.parts.iter().any(|part| part.material == at) {
                continue;
            }
            let mut material = seen(&self.materials[at], &cloth.compiled);
            material.base_color_texture = Some(GlbTextureInfo {
                index: out.textures.len(),
                // Only what shows the model's own picture lies as that does.
                tex_coord: match self.materials[at].base_color_texture {
                    Some(map) if cloth.compiled.own => map.tex_coord,
                    _ => 0,
                },
                transform: GlbTextureTransform::default(),
            });
            out.textures.push(Some(out.images.len()));
            out.samplers.push(GlbSampler::default());
            let picture = Baked::new(self, at, cloth);
            let size = (WIDE as u32, WIDE as u32);
            // Its compressed form may be there, and then nobody has to draw it.
            let picture = PictureFile::drawn(&picture.name(), size, move || Ok(picture.draw()));
            out.images.push(Some(Image::Pixels(Arc::new(picture))));
            out.materials[at] = material;
            if cloth.compiled.own {
                continue;
            }
            // Colours of points belong to the material that is gone.
            for part in self.parts.iter().filter(|part| part.material == at) {
                let first = part.geometry.first_vertex as usize;
                let looks = &mut out.looks[first..first + part.geometry.vertices as usize];
                looks.iter_mut().for_each(|look| look.color = u32::MAX);
            }
        }
        out
    }
}

/// The material of a model in the distance that wears these nodes, still without its picture.
fn seen(own: &GlbMaterial, compiled: &Compiled) -> GlbMaterial {
    let (alpha_mode, alpha_cutoff) = match compiled.blend {
        Blend::Own => (own.alpha_mode, own.alpha_cutoff),
        Blend::Cut => (GlbAlphaMode::Mask, 0.5),
        Blend::Solid | Blend::Blended => (GlbAlphaMode::Opaque, 0.5),
    };
    GlbMaterial {
        metallic_factor: 0.0,
        roughness_factor: 0.8,
        double_sided: match compiled.sides {
            Sides::Own => own.double_sided,
            Sides::Front => false,
            Sides::Both => true,
        },
        alpha_mode,
        alpha_cutoff,
        ..GlbMaterial::default()
    }
}

/// What the picture of a material on one of the model is drawn from.
struct Baked {
    cloth: Cloth,
    /// Of the material of the model, as far as the nodes ask for it.
    color: [f32; 4],
    map: Option<(GlbTextureTransform, Image)>,
}

impl Baked {
    fn new(model: &Model, at: usize, cloth: &Cloth) -> Self {
        let own = &model.materials[at];
        let map = own.base_color_texture.filter(|_| cloth.compiled.own);
        Self {
            cloth: cloth.clone(),
            color: own.base_color_factor,
            map: map.and_then(|map| {
                let image = model.images[model.textures[map.index]?].as_ref();
                Some((map.transform, image?.clone()))
            }),
        }
    }

    /// Another one for each picture that can come out.
    fn name(&self) -> Vec<u8> {
        let sums = self
            .cloth
            .pictures
            .iter()
            .zip(&self.cloth.compiled.pictures);
        let sums = sums.map(|(picture, of)| {
            let sum = |picture: &Arc<PictureFile>| picture.sum(kind_of(of.shows), MOST).ok();
            picture.as_ref().and_then(sum)
        });
        let sums: Vec<_> = sums.collect();
        let map = self
            .map
            .as_ref()
            .map(|(way, image)| (way, sum_of_image(image)));
        let rest = (&self.cloth.compiled, sums, self.color, map);
        format!(
            "picture of nodes {VERSION} {:?}",
            Sum::of_all(&[format!("{rest:?}").as_bytes()])
        )
        .into_bytes()
    }

    /// What it looks like for coordinates from 0 to 1.
    fn draw(&self) -> Picture {
        let compiled = &*self.cloth.compiled;
        let across = 1.0 / WIDE as f32;
        let pictures: Vec<Option<Shrunk>> = (compiled.pictures.iter().enumerate())
            .map(|(at, of)| {
                let file = self.cloth.pictures.get(at)?.as_ref()?;
                let kind = kind_of(of.shows);
                let pixels = file.fewer(kind, MOST)?;
                Some(match of.shows {
                    As::Color => Shrunk::new(&pixels),
                    As::Data | As::Relief => Shrunk::of(&pixels, |v| f32::from(v) / 255.0),
                })
            })
            .collect();
        let map = self.map.as_ref();
        let map = map.map(|(way, image)| (way, Shrunk::new(image.colors())));
        let mut places = compiled.places(&compiled.rows);
        let picture = |which: usize, uv: Option<[f32; 2]>| {
            let Some(Some(picture)) = pictures.get(which) else {
                return [1.0; 4];
            };
            // Without coordinates it is as wide as all of the picture, and so one colour.
            picture.at(
                uv.unwrap_or_default(),
                if uv.is_some() { across } else { 1.0 },
            )
        };
        let mut rgba = Vec::with_capacity(WIDE * WIDE * 4);
        for y in 0..WIDE {
            for x in 0..WIDE {
                let uv = [x, y].map(|v| (v as f32 + 0.5) * across);
                let texel = match &map {
                    Some((way, shown)) => shown.at(lying(way, uv), across),
                    None => [1.0; 4],
                };
                let own: [f32; 4] = std::array::from_fn(|k| texel[k] * self.color[k]);
                let color = places.color(uv, own, &picture);
                let there = match compiled.blend {
                    Blend::Own => own[3],
                    _ => f32::from(u8::from(color.is_some())),
                };
                // As `Shrunk` reads it.
                let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba.extend(color.unwrap_or_default().map(|v| byte(v.sqrt())));
                rgba.push(byte(there));
            }
        }
        Picture::new((WIDE as u32, WIDE as u32, rgba))
    }
}
