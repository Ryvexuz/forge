//! Materials of nodes, as a level has them and as the renderer gets them.
//!
//! What a thing wears is in `look.rs`, because scripts and cutscenes change that.

use foundation::file_bytes::FileBytes;
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use gpu::scene::{
    self as scene, Cloth, Dress, GraphId, GraphPicture, GraphState, GraphValue, SceneRenderer,
};
use live_link::level_document::GroundLayer;
use materials::{As, Compiled, Fault, MaterialDef, ParameterKind, Touch};

/// A material of the level with what it needs.
#[derive(Debug)]
pub struct LoadedMaterial {
    /// With the nodes and values of what it is an instance of.
    pub def: MaterialDef,
    pub compiled: Arc<Compiled>,
    /// Asset names, in the order of [`Compiled::pictures`].
    pub pictures: Vec<Option<String>>,
    /// Its sounds and its dust as asset names.
    pub touch: Touch,
}

impl LoadedMaterial {
    /// `name` finds the asset for a path as it is in `def`. With `live` no number in a node needs
    /// another shader, for somebody who edits them.
    pub fn new(
        def: MaterialDef,
        live: bool,
        name: impl Fn(&str) -> Result<String, String>,
    ) -> Result<Self, Fault> {
        let wrong = |text| Fault { node: None, text };
        let compiled = materials::compile(&def, live)?;
        let pictures = compiled.pictures.iter();
        let pictures = pictures.map(|of| of.file.as_deref().map(&name).transpose());
        let pictures = pictures.collect::<Result<_, _>>();
        let named = |file: &Option<String>| file.as_deref().map(&name).transpose();
        Ok(Self {
            pictures: pictures.map_err(wrong)?,
            touch: Touch {
                grip: def.touch.grip,
                step: named(&def.touch.step).map_err(wrong)?,
                hit: named(&def.touch.hit).map_err(wrong)?,
                dust: named(&def.touch.dust).map_err(wrong)?,
            },
            compiled: Arc::new(compiled),
            def,
        })
    }

    /// Gives a layer of the ground, or what stands for one, all that it does not say itself about how
    /// it is to touch.
    pub fn fill(&self, layer: &mut GroundLayer) {
        let touch = self.touch.clone();
        layer.grip = layer.grip.or(touch.grip);
        for (to, from) in [
            (&mut layer.step, touch.step),
            (&mut layer.hit, touch.hit),
            (&mut layer.dust, touch.dust),
        ] {
            *to = to.take().or(from);
        }
    }

    /// How the ground lays it, with its pictures. `picture` finds one by its asset name.
    pub fn laid<'a>(
        &self,
        picture: impl Fn(&str) -> Option<GroundPicture<'a>>,
    ) -> Option<LaidMaterial<'a>> {
        let laying = self.def.laying()?;
        let used = || self.compiled.pictures.iter().zip(&self.pictures);
        let pictures = std::array::from_fn(|i| {
            let file = Some(&laying.pictures[i]);
            let found = used().find(|(of, _)| of.file.as_ref() == file)?;
            picture(found.1.as_deref()?)
        });
        Some(LaidMaterial { laying, pictures })
    }

    /// Whether a parameter takes so many numbers, or what it has to say about that.
    pub(super) fn takes(&self, parameter: &str, numbers: &[f32]) -> Result<(), String> {
        let found = self.def.parameter(parameter);
        let found = found.filter(|p| !matches!(p.kind, ParameterKind::Picture(_)));
        let Some(found) = found else {
            let all = self.def.parameters.iter();
            let all = all.filter(|p| !matches!(p.kind, ParameterKind::Picture(_)));
            let all: Vec<_> = all.map(|p| format!("`{}`", p.name)).collect();
            let all = match all.is_empty() {
                true => "and none that a script can change".to_owned(),
                false => format!("only {}", all.join(", ")),
            };
            return Err(format!("no parameter `{parameter}`, {all}"));
        };
        if found.kind.clone().give(&materials::Value::of(numbers)) {
            return Ok(());
        }
        let needs = match found.kind {
            ParameterKind::Color { .. } => "one, three or four numbers",
            ParameterKind::Vector { .. } => "one or three numbers",
            _ => "one number",
        };
        Err(format!(
            "a parameter `{parameter}` that takes {needs}, not {}",
            numbers.len()
        ))
    }

    /// What a parameter is if nobody changes it, and how many numbers it has.
    pub(super) fn usual(&self, parameter: &str) -> Option<([f32; 4], usize)> {
        Some(match self.def.parameter(parameter)?.kind {
            ParameterKind::Number { value, .. } => ([value, 0.0, 0.0, 0.0], 1),
            ParameterKind::Color { value } => (value, 4),
            ParameterKind::Vector { value: [x, y, z] } => ([x, y, z, 0.0], 3),
            ParameterKind::Picture(_) => return None,
        })
    }
}

/// A picture of a layer of the ground: its file, or what was in one.
#[derive(Clone, Copy, Debug)]
pub enum GroundPicture<'a> {
    File(&'a FileBytes),
    Read(&'a Arc<scene::PictureFile>),
}

/// A material as the ground wears it.
#[derive(Clone, Debug)]
pub struct LaidMaterial<'a> {
    pub laying: materials::Laying,
    /// Colour, relief, and occlusion with roughness and height.
    pub pictures: [Option<GroundPicture<'a>>; 3],
}

/// What a model wears at the moment of a picture.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownDress<'a> {
    /// The number of the material of the model that it is in place of, or all others.
    pub part: Option<u32>,
    /// Asset name, a key of [`super::LoadedLevel::materials`].
    pub material: &'a str,
    /// Parameters that are not as in the file.
    pub values: Vec<GraphValue>,
}

struct Known {
    from: Arc<LoadedMaterial>,
    /// Those that it was made with. `None` for one that is not there.
    pictures: Vec<Option<Weak<scene::PictureFile>>>,
    /// The same, for somebody who follows the nodes on the processor.
    files: Vec<Option<Arc<scene::PictureFile>>>,
    id: GraphId,
    /// The renderer has said what is wrong with it.
    told: bool,
}

/// For each picture of a material what it was made of, and what the graphics card has.
type Given = Vec<(Option<Arc<scene::PictureFile>>, Option<GraphPicture>)>;
/// By the name of the asset, and whether they are colours.
type Pictures = BTreeMap<(String, As), (Weak<scene::PictureFile>, GraphPicture)>;

/// Brings the pictures of these materials to the graphics card that it does not have yet, many at a
/// time. Leaves out those that fail.
fn bring<'a>(
    materials: &[(&str, &Arc<LoadedMaterial>)],
    kept: &mut Pictures,
    picture: &impl Fn(&str) -> Option<&'a Arc<scene::PictureFile>>,
    renderer: &SceneRenderer,
) {
    let mut missing = BTreeMap::new();
    for (_, material) in materials {
        for (file, of) in material.pictures.iter().zip(&material.compiled.pictures) {
            let Some((file, found)) = file.as_ref().and_then(|f| Some((f, picture(f)?))) else {
                continue;
            };
            let key = (file.clone(), of.kept());
            let known = kept.get(&key).map(|(of, _)| of);
            if known.is_none_or(|of| !of.ptr_eq(&Arc::downgrade(found))) {
                missing.insert(key, found);
            }
        }
    }
    let missing: Vec<_> = missing.into_iter().collect();
    let loader = renderer.loader();
    let made = threads::each(missing.len(), |at| {
        let ((_, shows), found) = &missing[at];
        loader.graph_picture(found, *shows).ok()
    });
    for ((key, found), made) in missing.into_iter().zip(made) {
        if let Some(made) = made {
            kept.insert(key, (Arc::downgrade(found), made));
        }
    }
}

/// The materials that the renderer has.
#[derive(Default)]
pub struct Wardrobe {
    known: BTreeMap<String, Known>,
    pictures: Pictures,
}

impl Wardrobe {
    /// Gives the renderer the materials that it does not have yet or that are others now, and frees
    /// those that are gone. Pictures that `picture` does not know are white or flat for now.
    /// Returns the names of pictures that the renderer refused.
    pub fn set<'a>(
        &mut self,
        materials: impl Iterator<Item = (&'a str, &'a Arc<LoadedMaterial>)>,
        picture: impl Fn(&str) -> Option<&'a Arc<scene::PictureFile>>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        let mut old = std::mem::take(&mut self.known);
        let mut kept = std::mem::take(&mut self.pictures);
        let mut failed = Vec::new();
        let materials: Vec<_> = materials.collect();
        bring(&materials, &mut kept, &picture, renderer);
        for (name, material) in materials {
            let before = old.remove(name);
            let given = self.given(material, &mut kept, &picture, renderer, &mut failed);
            self.make(name, material, before, given, renderer);
        }
        for gone in old.into_values() {
            renderer.remove_graph(gone.id);
        }
        failed
    }

    /// The same for one more or another one in the place of one that is there, which can be in every
    /// frame. A picture that `picture` does not know is the one of its name that is there already.
    pub(super) fn put<'a>(
        &mut self,
        name: &str,
        material: &Arc<LoadedMaterial>,
        picture: impl Fn(&str) -> Option<&'a Arc<scene::PictureFile>>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        let mut failed = Vec::new();
        let before = self.known.remove(name);
        let mut kept = self.pictures.clone();
        let given = self.given(material, &mut kept, &picture, renderer, &mut failed);
        self.make(name, material, before, given, renderer);
        failed
    }

    /// The pictures of a material on the graphics card, and those that they were made of.
    fn given<'a>(
        &mut self,
        material: &LoadedMaterial,
        kept: &mut Pictures,
        picture: &impl Fn(&str) -> Option<&'a Arc<scene::PictureFile>>,
        renderer: &SceneRenderer,
        failed: &mut Vec<(String, String)>,
    ) -> Given {
        let mut given = Given::default();
        for (file, of) in material.pictures.iter().zip(&material.compiled.pictures) {
            let Some(file) = file else {
                given.push((None, None));
                continue;
            };
            let key = (file.clone(), of.kept());
            let found = picture(file);
            if let Some(found) = found {
                let same =
                    |known: &(Weak<scene::PictureFile>, _)| known.0.ptr_eq(&Arc::downgrade(found));
                if let Some(known) = kept.remove(&key).filter(same) {
                    self.pictures.insert(key.clone(), known);
                } else if !self.pictures.get(&key).is_some_and(same) {
                    match renderer.loader().graph_picture(found, of.kept()) {
                        Ok(made) => {
                            let made = (Arc::downgrade(found), made);
                            self.pictures.insert(key.clone(), made);
                        }
                        Err(error) => failed.push((file.clone(), error.to_string())),
                    }
                }
            }
            let made = self.pictures.get(&key).map(|(_, made)| made.clone());
            given.push((found.cloned(), made));
        }
        given
    }

    fn make(
        &mut self,
        name: &str,
        material: &Arc<LoadedMaterial>,
        before: Option<Known>,
        given: Given,
        renderer: &mut SceneRenderer,
    ) {
        let (files, given): (Vec<_>, Vec<_>) = given.into_iter().unzip();
        let pictures: Vec<_> = files
            .iter()
            .map(|f| f.as_ref().map(Arc::downgrade))
            .collect();
        let compiled = &material.compiled;
        // One that was not named is as it was.
        let kept = |at: usize| {
            let (known, name) = (before.as_ref()?, material.pictures[at].as_ref()?);
            let mut old = known.from.pictures.iter().zip(&known.files);
            let old = old.find(|(of, _)| of.as_ref() == Some(name))?;
            old.1.clone()
        };
        let files = files.iter().enumerate().map(|(at, file)| match file {
            Some(file) => Some(file.packed()),
            None => kept(at),
        });
        let files: Vec<_> = files.collect();
        let known = match before {
            Some(known) => {
                let same = known.pictures.len() == pictures.len()
                    && (known.pictures.iter().zip(&pictures)).all(|pair| match pair {
                        (Some(a), Some(b)) => a.ptr_eq(b),
                        (None, None) => true,
                        _ => false,
                    });
                let same = same && Arc::ptr_eq(&known.from, material);
                if !same {
                    renderer.replace_graph(known.id, compiled.clone(), &given);
                }
                Known {
                    from: material.clone(),
                    pictures,
                    files: if same { known.files } else { files },
                    told: known.told && same,
                    ..known
                }
            }
            None => Known {
                from: material.clone(),
                pictures,
                files,
                id: renderer.add_graph(compiled.clone(), &given),
                told: false,
            },
        };
        self.known.insert(name.to_owned(), known);
    }

    /// Whether shaders of materials are still being made, so that the same picture will be another
    /// one later.
    pub fn waits(&self, renderer: &SceneRenderer) -> bool {
        let mut known = self.known.values();
        known.any(|known| renderer.graph_state(known.id) == Some(GraphState::Compiling))
    }

    /// What is wrong with materials, each once.
    pub fn faults(&mut self, renderer: &SceneRenderer) -> Vec<(String, Fault)> {
        let mut out = Vec::new();
        for (name, known) in self.known.iter_mut().filter(|(_, known)| !known.told) {
            if let Some(GraphState::Wrong(fault)) = renderer.graph_state(known.id) {
                known.told = true;
                out.push((name.clone(), fault));
            }
        }
        out
    }

    pub fn id(&self, name: &str) -> Option<GraphId> {
        self.known.get(name).map(|known| known.id)
    }

    /// The same with what somebody needs who draws it on the processor, on all of a model.
    pub(super) fn cloth(&self, name: &str) -> Option<(GraphId, Cloth)> {
        let known = self.known.get(name)?;
        let cloth = Cloth {
            material: None,
            compiled: known.from.compiled.clone(),
            pictures: known.files.clone(),
        };
        Some((known.id, cloth))
    }

    /// What the renderer is told about one model.
    pub(super) fn dresses<'a>(
        &self,
        shown: &'a [ShownDress<'_>],
    ) -> impl Iterator<Item = Dress<'a>> {
        shown.iter().filter_map(|dress| {
            Some(Dress {
                material: dress.part,
                graph: self.id(dress.material)?,
                values: &dress.values,
            })
        })
    }

    /// Starts over, for a new renderer.
    pub fn forget(&mut self) {
        self.known.clear();
        self.pictures.clear();
    }
}
