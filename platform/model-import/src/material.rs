//! Materials, brought into the terms of glTF: colour, metal, roughness, bumps, holes and glow.
use std::collections::HashMap;
use std::path::Path;

use serde_json::{Map, Value, json};
use ufbx::{Material, MaterialMap, Scene, Texture};

use crate::glb::File;
use crate::picture::{Holes, Pictures, Slot};
use crate::{Options, shape::number};

/// Those that surfaces use, in the order in which they come up.
pub struct Materials<'a> {
    scene: &'a Scene,
    pictures: Pictures,
    places: HashMap<u32, usize>,
    list: Vec<u32>,
}

impl<'a> Materials<'a> {
    pub fn new(scene: &'a Scene, path: &Path, options: &Options) -> Self {
        Self {
            scene,
            pictures: Pictures::new(path, options.picture_side),
            places: HashMap::new(),
            list: Vec::new(),
        }
    }

    /// Where a material is in the new file.
    pub fn place(&mut self, material: &Material) -> usize {
        let id = material.element.typed_id;
        *self.places.entry(id).or_insert_with(|| {
            self.list.push(id);
            self.list.len() - 1
        })
    }

    pub fn write(&mut self, out: &mut File, notes: &mut Vec<String>) {
        for id in std::mem::take(&mut self.list) {
            let entry = self.one(&self.scene.materials[id as usize], out, notes);
            out.push("materials", entry);
        }
        self.pictures.tell(notes);
    }

    fn one(&mut self, material: &'a Material, out: &mut File, notes: &mut Vec<String>) -> Value {
        let pbr = &material.pbr;
        let name = &*material.element.name;
        let mut entry = Map::new();
        let mut surface = Map::new();
        entry.insert("name".to_owned(), json!(name));

        // ---- Colour and holes ----
        let factor = one_of(&pbr.base_factor, 1.0);
        let picture = picture_of(&pbr.base_color);
        // Where there is a picture most programs show it as it is, whatever the colour next to it says.
        let color = match picture {
            Some(_) => [1.0; 3],
            None => color_of(&pbr.base_color, [0.8; 3]).map(|v| v * factor),
        };
        let mut opacity = 1.0;
        let mut holes = None;
        // Older files say what one sees through, in the alpha of the same picture for the most part.
        match picture_of(&pbr.opacity).or_else(|| picture_of(&material.fbx.transparency_color)) {
            Some(mask) => holes = Some(mask),
            // Some files say 0 for things that are there, and mean that nothing shines through.
            None if pbr.opacity.has_value && !pbr.opacity.feature_disabled => {
                let value = pbr.opacity.value_vec4.x;
                if value > 0.0 {
                    opacity = value.min(1.0);
                }
            }
            None => {
                let named = ufbx::find_prop(&material.element.props, "Opacity");
                if let Some(value) = named.map(|it| it.value_vec4.x).filter(|value| *value > 0.0) {
                    opacity = value.min(1.0);
                }
            }
        }
        let mut mode = if opacity < 0.999 { "BLEND" } else { "OPAQUE" };
        if let Some(slot) = picture {
            let (place, kind) = self.pictures.color(slot, holes, out);
            if let Some(place) = place {
                surface.insert("baseColorTexture".to_owned(), at(place, slot));
            }
            match kind {
                Holes::None => {}
                Holes::Cut => mode = "MASK",
                Holes::Soft => mode = "BLEND",
            }
        } else if let Some(mask) = holes
            && let Some(place) = self.pictures.mask(mask, out)
        {
            surface.insert("baseColorTexture".to_owned(), at(place, mask));
            mode = "MASK";
        }
        let [r, g, b] = color.map(number);
        surface.insert(
            "baseColorFactor".to_owned(),
            json!([r, g, b, opacity as f32]),
        );
        if mode != "OPAQUE" {
            entry.insert("alphaMode".to_owned(), json!(mode));
        }
        let cut = mode != "OPAQUE";
        if material.features.double_sided.enabled || cut {
            entry.insert("doubleSided".to_owned(), json!(true));
        }

        // ---- Roughness and metal ----
        let metal_picture = picture_of(&pbr.metalness);
        let (rough_picture, glossy) = match picture_of(&pbr.roughness) {
            Some(slot) => (
                Some(slot),
                material.features.roughness_as_glossiness.enabled,
            ),
            None => (picture_of(&pbr.glossiness), true),
        };
        // Files from before there was roughness have a picture of highlights. Where they are bright it is smooth.
        let shine = if material.features.pbr.enabled {
            None
        } else {
            picture_of(&material.fbx.specular_color)
                .or_else(|| picture_of(&material.fbx.specular_factor))
        };
        let mut rough = 0.9;
        if pbr.roughness.has_value {
            rough = pbr.roughness.value_vec4.x.clamp(0.0, 1.0);
            if material.features.roughness_as_glossiness.enabled {
                rough = 1.0 - rough;
            }
        }
        let mut metal = one_of(&pbr.metalness, 0.0).clamp(0.0, 1.0);
        let slot = if rough_picture.is_some() || metal_picture.is_some() {
            self.pictures
                .surface(rough_picture.map(|slot| (slot, glossy)), metal_picture, out)
        } else {
            shine.and_then(|slot| self.pictures.shine(slot, out))
        };
        if let Some(place) = slot {
            let with = rough_picture.or(metal_picture).or(shine);
            surface.insert(
                "metallicRoughnessTexture".to_owned(),
                with.map_or(json!({"index": place}), |slot| at(place, slot)),
            );
            if rough_picture.is_some() || (shine.is_some() && metal_picture.is_none()) {
                rough = 1.0;
            }
            if metal_picture.is_some() {
                metal = 1.0;
            }
        }
        surface.insert("roughnessFactor".to_owned(), json!(rough as f32));
        surface.insert("metallicFactor".to_owned(), json!(metal as f32));
        entry.insert("pbrMetallicRoughness".to_owned(), Value::Object(surface));

        // ---- Bumps, shade and glow ----
        let bumps = picture_of(&pbr.normal_map).or_else(|| picture_of(&material.fbx.bump));
        if let Some(slot) = bumps
            && let Some(place) = self.pictures.bumps(slot, out)
        {
            entry.insert("normalTexture".to_owned(), at(place, slot));
        }
        if let Some(slot) = picture_of(&pbr.ambient_occlusion)
            && let Some(place) = self.pictures.plain(slot, out)
        {
            entry.insert("occlusionTexture".to_owned(), at(place, slot));
        }
        let strength = one_of(&pbr.emission_factor, 1.0);
        let glow_picture = picture_of(&pbr.emission_color).filter(|_| strength > 0.0);
        let glow = match glow_picture {
            Some(slot) => self
                .pictures
                .plain(slot, out)
                .map(|place| (Some(at(place, slot)), [strength; 3])),
            None => Some((
                None,
                color_of(&pbr.emission_color, [0.0; 3]).map(|v| v * strength),
            )),
        };
        if let Some((picture, color)) = glow {
            let most = color.into_iter().fold(0.0, f64::max);
            if most > 0.0 {
                let scale = most.max(1.0);
                entry.insert(
                    "emissiveFactor".to_owned(),
                    json!(color.map(|v| (v / scale) as f32)),
                );
                if let Some(picture) = picture {
                    entry.insert("emissiveTexture".to_owned(), picture);
                }
                if scale > 1.0 {
                    let bright = json!({"KHR_materials_emissive_strength": {"emissiveStrength": scale as f32}});
                    entry.insert("extensions".to_owned(), bright);
                }
            }
        }
        for (map, what) in [
            (&pbr.coat_factor, "lacquer"),
            (&pbr.sheen_factor, "fuzz"),
            (&pbr.transmission_factor, "glass"),
        ] {
            if (map.has_value && map.value_vec4.x > 0.0 && !map.feature_disabled)
                || picture_of(map).is_some()
            {
                notes.push(format!("{name}: {what} is left out"));
            }
        }
        Value::Object(entry)
    }
}

fn one_of(map: &MaterialMap, other: f64) -> f64 {
    if map.has_value {
        map.value_vec4.x
    } else {
        other
    }
}

fn color_of(map: &MaterialMap, other: [f64; 3]) -> [f64; 3] {
    let v = map.value_vec4;
    if !map.has_value {
        other
    } else if map.value_components == 1 {
        [v.x; 3]
    } else {
        [v.x, v.y, v.z].map(|v| v.max(0.0))
    }
}

/// The picture of a map. Of several that lie on each other it is the first with a file.
fn picture_of(map: &MaterialMap) -> Option<Slot<'_>> {
    let texture: &Texture = map.texture.as_ref().filter(|_| map.texture_enabled)?;
    let own = !texture.filename.is_empty() || !texture.content.is_empty();
    let texture = if own {
        texture
    } else {
        texture.file_textures.iter().next()?
    };
    Some(Slot(texture))
}

/// How a material names a picture.
fn at(place: usize, slot: Slot) -> Value {
    let mut out = json!({"index": place});
    let texture = slot.0;
    if texture.has_uv_transform {
        // From places on the surface to places in the picture. Those count from the top here.
        let m = &texture.uv_to_texture;
        let scale = [m.m00.hypot(m.m10), m.m01.hypot(m.m11)];
        let turn = m.m10.atan2(m.m00);
        let offset = [m.m03 + m.m01, 1.0 - m.m13 - m.m11];
        let plain = (scale[0] - 1.0).abs()
            + (scale[1] - 1.0).abs()
            + turn.abs()
            + offset[0].abs()
            + offset[1].abs()
            < 1e-6;
        if !plain {
            out["extensions"] = json!({"KHR_texture_transform": {
                "offset": offset.map(number), "rotation": turn as f32, "scale": scale.map(number)}});
        }
    }
    out
}
