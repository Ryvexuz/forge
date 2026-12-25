//! Where a sequence is shown while it is made: a level, or a stand-in that only
//! knows what the sequence says.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::vec::Vec3;
use sequence::{Happening, PartNow, Sequence};

/// Where something is, next to what the sequence belongs to, or next to what it
/// holds on to at that time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub position: [f32; 3],
    /// Degrees around x, y and z.
    pub turn: [f32; 3],
    pub size: [f32; 3],
}

impl Default for Place {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            turn: [0.0; 3],
            size: [1.0; 3],
        }
    }
}

impl Place {
    /// Its nine numbers, in the order of the curves of a role.
    pub fn numbers(&self) -> [f32; 9] {
        let [a, b, c] = [self.position, self.turn, self.size];
        std::array::from_fn(|at| [a, b, c][at / 3][at % 3])
    }
}

/// The time to show.
#[derive(Clone, Copy, Debug)]
pub struct Now<'a> {
    pub sequence: &'a Arc<Sequence>,
    /// Seconds from the beginning.
    pub time: f64,
    /// The ways that the playhead went since the last time, while it plays, each
    /// with whether its beginning belongs to it. [`Sequence::between`] tells
    /// what is heard on them. Empty when someone puts the playhead somewhere.
    pub ways: &'a [(f64, f64, bool)],
    /// How fast it plays: 0 if it stands still.
    pub speed: f64,
    /// Whether the picture is that of the sequence's camera.
    pub through_camera: bool,
    /// Whether what somebody moves becomes keys. It is not to stay where it was
    /// put then, but to be where the sequence has it.
    pub recording: bool,
}

/// Something that changes and can have a track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueKind {
    /// Such as `light.intensity`.
    pub of: String,
    /// One for a number, three for a colour or a place.
    pub parts: usize,
}

/// Somebody moved what plays a role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub role: String,
    /// The same for everything that is one movement, and becomes one step.
    pub gesture: u64,
    /// They thought better of it, and it is back where it was.
    pub cancelled: bool,
}

/// What shows a sequence while it is made. The level screen has one that shows
/// it in the level.
pub trait Stage {
    /// Shows everything as it is at this time, until something else is shown.
    /// `None` puts everything back to how it was before.
    fn show(&mut self, now: Option<Now<'_>>);

    /// Where what plays this role is now, so that this can become keys. `None`
    /// if nothing plays it.
    fn place(&mut self, role: &str) -> Option<Place>;

    /// The roles whose things somebody moved since the last time this was
    /// asked, not those that moved because the sequence says so.
    fn moved(&mut self) -> Vec<Moved>;

    /// A value as it is now.
    fn value(&mut self, role: &str, of: &str) -> Option<Vec<f32>>;

    /// What can change about the thing that plays this role.
    fn values(&mut self, role: &str) -> Vec<ValueKind>;

    /// The clips of its figure, or of another model, with their lengths in
    /// seconds.
    fn clips(&mut self, role: &str, file: Option<&str>) -> Vec<(String, f32)>;

    /// The joints of its figure.
    fn joints(&mut self, role: &str) -> Vec<String>;

    /// Things in the level that could play a role, each with a name of its own.
    fn objects(&mut self) -> Vec<String>;

    /// Which of them plays which role.
    fn players(&mut self) -> BTreeMap<String, String>;

    /// Gives a role to one of them, or to nobody.
    fn set_player(&mut self, role: &str, object: Option<&str>);

    /// Puts a camera where somebody looks at the level from now, and says what
    /// it is called.
    fn add_camera(&mut self) -> Option<String>;

    /// Those of them that are selected in the level.
    fn selected(&mut self) -> Vec<String>;

    /// Selects what plays these roles.
    fn select(&mut self, roles: &[String]);

    /// From where somebody looks at the level now, for a camera to be there.
    fn eye(&mut self) -> Option<Place>;

    /// From where the sounds are heard now. `None` hears all of them from everywhere.
    fn ear(&mut self) -> Option<Ear>;

    /// Where in the world a role is that a sound comes from, next to nothing.
    fn sounds_at(&mut self, role: &str) -> Option<[f32; 3]>;
}

/// Somebody who hears, in the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ear {
    pub at: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
}

/// Shows nothing, but knows where everybody is, because the sequence says so.
/// For tests, and for files that no level is open for.
#[derive(Debug, Default)]
pub struct Rehearsal {
    /// Everything as it is without the sequence.
    pub things: BTreeMap<String, Thing>,
    /// Who plays a role of another name than their own. `None` for a role that
    /// nobody plays.
    pub cast: BTreeMap<String, Option<String>>,
    /// Everything as it is now.
    shown: BTreeMap<String, Thing>,
    /// What somebody moved. It stays there until another time shows.
    by_hand: BTreeMap<String, Place>,
    moved: Vec<Moved>,
    pub selected: Vec<String>,
    pub eye: Option<Place>,
    /// The time that shows.
    pub time: Option<f64>,
    pub speed: f64,
    pub through_camera: bool,
    pub recording: bool,
    /// What was heard and told since it was asked.
    pub happened: Vec<String>,
}

/// Something that could play a role.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thing {
    pub place: Place,
    pub values: BTreeMap<String, Vec<f32>>,
    pub clips: Vec<(String, f32)>,
    pub joints: Vec<String>,
}

impl Thing {
    /// As the sequence says. What it says nothing about stays.
    fn play(&mut self, part: &PartNow<'_>) {
        let Place {
            position,
            turn,
            size,
        } = &mut self.place;
        for (own, says) in [
            (position, part.position),
            (turn, part.turn),
            (size, part.size),
        ] {
            for (own, says) in own.iter_mut().zip(says) {
                *own = says.unwrap_or(*own);
            }
        }
        for (of, numbers) in &part.values {
            self.values.insert((*of).to_owned(), numbers.clone());
        }
    }
}

impl Rehearsal {
    /// Who plays a role: what was given to it, or what has its name.
    fn player(&self, role: &str) -> Option<&Thing> {
        let name = match self.cast.get(role) {
            Some(name) => name.as_deref()?,
            None => role,
        };
        self.things.get(name)
    }

    /// What plays this role as it is now.
    pub fn now(&self, role: &str) -> Option<&Thing> {
        self.shown.get(role).or_else(|| self.player(role))
    }

    /// Somebody moves a thing, as by its handles in a level.
    /// `gesture` is the same for one movement.
    pub fn carry(&mut self, role: &str, to: Place, gesture: u64) {
        let before = self.now(role).cloned().unwrap_or_default();
        let thing = Thing {
            place: to,
            ..before
        };
        self.shown.insert(role.to_owned(), thing);
        self.by_hand.insert(role.to_owned(), to);
        self.moved.push(Moved {
            role: role.to_owned(),
            gesture,
            cancelled: false,
        });
    }
}

impl Stage for Rehearsal {
    fn show(&mut self, now: Option<Now<'_>>) {
        self.shown.clear();
        let time = now.map(|now| now.time);
        if self.time != time || now.is_some_and(|now| now.recording) {
            self.by_hand.clear();
        }
        self.time = time;
        let Some(now) = now else {
            (self.speed, self.through_camera, self.recording) = (0.0, false, false);
            return;
        };
        self.recording = now.recording;
        (self.speed, self.through_camera) = (now.speed, now.through_camera);
        for role in now.sequence.roles() {
            let mut thing = match self.player(role) {
                Some(thing) => thing.clone(),
                None if now.sequence.spawns(role).is_some() => Thing::default(),
                None => continue,
            };
            thing.play(&now.sequence.part(role, now.time));
            if let Some(place) = self.by_hand.get(role) {
                thing.place = *place;
            }
            self.shown.insert(role.clone(), thing);
        }
        for &(from, to, first) in now.ways {
            let happened = now.sequence.between(from, to, first).into_iter();
            (self.happened).extend(happened.map(|(_, what)| match what {
                Happening::Sound(sound) => sound.sound.clone(),
                Happening::Mark(mark) => mark.name.clone(),
            }));
        }
    }

    fn ear(&mut self) -> Option<Ear> {
        let eye = self.eye?;
        let turned = {
            let [x, y, z] = eye.turn.map(f32::to_radians);
            Quat::from_euler_xyz(x, y, z)
        };
        Some(Ear {
            at: eye.position,
            forward: turned.rotate_vec(Vec3::Z * -1.0).to_array(),
            up: turned.rotate_vec(Vec3::Y).to_array(),
        })
    }

    fn sounds_at(&mut self, role: &str) -> Option<[f32; 3]> {
        self.now(role).map(|thing| thing.place.position)
    }

    fn place(&mut self, role: &str) -> Option<Place> {
        self.now(role).map(|thing| thing.place)
    }

    fn moved(&mut self) -> Vec<Moved> {
        std::mem::take(&mut self.moved)
    }

    fn value(&mut self, role: &str, of: &str) -> Option<Vec<f32>> {
        self.now(role)?.values.get(of).cloned()
    }

    fn values(&mut self, role: &str) -> Vec<ValueKind> {
        let values = self.player(role).map(|thing| &thing.values);
        let kinds = values.into_iter().flatten().map(|(of, now)| ValueKind {
            of: of.clone(),
            parts: now.len(),
        });
        kinds.collect()
    }

    fn clips(&mut self, role: &str, _file: Option<&str>) -> Vec<(String, f32)> {
        let thing = self.player(role);
        thing.map(|thing| thing.clips.clone()).unwrap_or_default()
    }

    fn joints(&mut self, role: &str) -> Vec<String> {
        let thing = self.player(role);
        thing.map(|thing| thing.joints.clone()).unwrap_or_default()
    }

    fn objects(&mut self) -> Vec<String> {
        self.things.keys().cloned().collect()
    }

    fn players(&mut self) -> BTreeMap<String, String> {
        let given = self.cast.iter();
        let given = given.filter_map(|(role, name)| Some((role.clone(), name.clone()?)));
        let own = self
            .things
            .keys()
            .filter(|name| !self.cast.contains_key(*name));
        given
            .chain(own.map(|name| (name.clone(), name.clone())))
            .collect()
    }

    fn set_player(&mut self, role: &str, object: Option<&str>) {
        self.cast.insert(role.to_owned(), object.map(str::to_owned));
    }

    fn add_camera(&mut self) -> Option<String> {
        let place = self.eye?;
        let name = (1..)
            .map(|number| match number {
                1 => "Camera".to_owned(),
                _ => format!("Camera {number}"),
            })
            .find(|name| !self.things.contains_key(name))?;
        let thing = Thing {
            place,
            ..Thing::default()
        };
        self.things.insert(name.clone(), thing);
        Some(name)
    }

    fn selected(&mut self) -> Vec<String> {
        self.selected.clone()
    }

    fn select(&mut self, roles: &[String]) {
        self.selected = roles.to_vec();
    }

    fn eye(&mut self) -> Option<Place> {
        self.eye
    }
}
