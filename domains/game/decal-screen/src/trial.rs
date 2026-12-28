//! The decal as it lies on the ground while it is made.

use std::collections::BTreeMap;
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use decals::{DecalDef, Spot, Track, TrackPoint};
use effect_screen::{Light, Pictures};
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{LoadedDecal, ShownDecal, ShownTrack};
use live_link::level_document::Terrain;
use preview_stage::{Scene, View};
use studio_ui::Context;

/// Marks that lie there together, on each side.
const MANY: usize = 5;

/// What there is to see of the decal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lies {
    #[default]
    One,
    Many,
    Track,
}

impl Lies {
    pub const ALL: [(&'static str, Self); 3] = [
        ("One Mark", Self::One),
        ("Many Marks", Self::Many),
        ("A Track", Self::Track),
    ];
}

/// What someone sets to try the decal. None of it is in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Setting {
    pub lies: Lies,
    pub night: bool,
}

/// What a trial depends on: the content of the document and what was read.
type Looked = (u64, u64);

pub struct Trial {
    pub view: View,
    pub setting: Setting,
    /// Why a picture does not show.
    pub problem: Option<String>,
    looked: Option<Looked>,
    waiting: bool,
    loaded: Option<LoadedDecal>,
    track: Track,
    pictures: BTreeMap<String, Arc<gpu::scene::PictureFile>>,
    floor: Terrain,
    seed: u32,
    framed: bool,
}

impl Default for Trial {
    fn default() -> Self {
        Self {
            view: View::default(),
            setting: Setting::default(),
            problem: None,
            looked: None,
            waiting: false,
            loaded: None,
            track: Track::default(),
            pictures: BTreeMap::new(),
            floor: Terrain {
                size: 5000.0,
                height_scale: 1.0,
                surface: "grass".to_owned(),
                layers: Vec::new(),
                mix: None,
                plants: Vec::new(),
                clearings: Vec::new(),
                heightfield: None,
                file: None,
                land: None,
                stamps: Vec::new(),
            },
            seed: 1,
            framed: false,
        }
    }
}

/// Round a bend, as the wheel of a car might go.
fn track(def: &DecalDef) -> Track {
    let mut track = Track::default();
    for step in 0..=120 {
        let way = step as f32 * 0.05;
        let (sin, cos) = (way * 0.4).sin_cos();
        let point = TrackPoint {
            at: Vec3::new(2.5 * (1.0 - cos) - 1.5, 0.0, 2.0 - 2.5 * sin),
            normal: Vec3::Y,
            width: def.size[0],
            opacity: 1.0,
        };
        track.extend(def, point, 0.0);
    }
    track.finish(0.0);
    track
}

impl Trial {
    pub fn waiting(&self) -> bool {
        self.waiting
    }

    pub fn set(&mut self, setting: Setting) {
        if setting != self.setting {
            let other = setting.lies != self.setting.lies;
            self.setting = setting;
            self.view.changes += 1;
            if other {
                self.look_at_all();
            }
        }
    }

    /// Another picture, turn and size, where the file allows them.
    pub fn another(&mut self) {
        self.seed = self.seed.wrapping_add(1);
        self.view.changes += 1;
    }

    /// Follow the document.
    pub fn update(
        &mut self,
        ctx: &Context,
        library: &mut Pictures,
        path: &str,
        def: &DecalDef,
        revision: u64,
    ) {
        library.update();
        self.follow(ctx, library, path, def, revision);
        // How large the picture is shows after the first frame.
        if !self.framed && self.loaded.is_some() && self.view.pixels() != [1, 1] {
            self.framed = true;
            self.look_at_all();
        }
    }

    /// The next picture is of all of it, whatever its size will be.
    pub fn look_again(&mut self) {
        self.framed = false;
    }

    fn follow(
        &mut self,
        ctx: &Context,
        library: &mut Pictures,
        path: &str,
        def: &DecalDef,
        revision: u64,
    ) {
        let looked = (revision, library.version());
        if self.looked == Some(looked) {
            return;
        }
        self.looked = Some(looked);
        self.waiting = false;
        self.problem = None;
        self.pictures.clear();
        self.view.changes += 1;
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let loaded = LoadedDecal::of(def.clone(), |file| {
            resolve_uri(folder, file).ok_or_else(|| format!("`{file}` points outside the project"))
        });
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(problem) => {
                self.problem = Some(problem);
                return;
            }
        };
        for path in loaded.pictures.iter().flatten() {
            match library.get(ctx, path) {
                Some(Ok(picture)) => {
                    self.pictures.insert(path.clone(), picture);
                }
                Some(Err(error)) => self.problem = Some(format!("`{path}`: {error}")),
                None => self.waiting = true,
            }
        }
        self.track = track(def);
        self.loaded = Some(loaded);
    }

    /// Metres between two of many marks.
    fn apart(&self) -> f32 {
        let size = self.loaded.as_ref().map_or([1.0; 2], |l| l.def.size);
        size[0].max(size[1]) * 1.3
    }

    pub fn look_at_all(&mut self) {
        let radius = match self.setting.lies {
            Lies::One => self.apart() * 0.6,
            Lies::Many => self.apart() * MANY as f32 * 0.6,
            Lies::Track => 3.0,
        };
        let size = self.view.pixels().map(f64::from);
        self.view.camera.frame(DVec3::ZERO, radius.into(), size);
        self.view.changes += 1;
    }

    /// The marks that lie there, unless a track is shown.
    pub fn marks(&self) -> Vec<ShownDecal<'_>> {
        let Some(decal) = &self.loaded else {
            return Vec::new();
        };
        let side = match self.setting.lies {
            Lies::One => 1,
            Lies::Many => MANY,
            Lies::Track => 0,
        };
        let middle = (side.max(1) - 1) as f32 / 2.0;
        let marks = (0..side * side).map(|n| {
            let place = |n: usize| (n as f32 - middle) * self.apart();
            let spot = Spot {
                at: Vec3::new(place(n % side), 0.0, place(n / side)),
                normal: Vec3::Y,
                turn: 0.0,
                size: 1.0,
            };
            let mark = decal.def.mark(spot, self.seed.wrapping_add(n as u32));
            ShownDecal {
                decal,
                place: Transform {
                    translation: mark.at,
                    rotation: mark.rotation,
                    scale: decal.def.sides(mark.size),
                },
                part: decal.def.part(mark.picture),
                tint: [1.0; 4],
            }
        });
        marks.collect()
    }

    pub fn tracks(&self) -> Vec<ShownTrack<'_>> {
        let decal = self.loaded.as_ref();
        let decal = decal.filter(|_| self.setting.lies == Lies::Track);
        let pieces = self.track.pieces.iter();
        // A change makes another track, and points must not change under one key.
        let whole = self.looked.map_or(0, |(revision, _)| revision);
        pieces
            .filter_map(|piece| {
                Some(ShownTrack {
                    decal: decal?,
                    key: (whole, piece.number),
                    points: &piece.points,
                    tint: [1.0; 4],
                })
            })
            .collect()
    }

    /// What there is to see.
    pub fn scene(&self) -> Option<Scene<'_>> {
        self.loaded.as_ref()?;
        let light = match self.setting.night {
            true => Light::Night,
            false => Light::Day,
        };
        let (sky, sun) = light.around();
        Some(Scene {
            view: &self.view,
            sky,
            sun: Some(sun),
            ground: Some(&self.floor),
            figure: None,
            effects: Vec::new(),
            decals: self.marks(),
            tracks: self.tracks(),
            materials: Vec::new(),
            seconds: 0.0,
            pictures: (self.pictures.iter())
                .map(|(path, picture)| (path.as_str(), picture))
                .collect(),
        })
    }
}
