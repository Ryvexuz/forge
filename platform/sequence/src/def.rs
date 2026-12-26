//! What a sequence says, as plain data. Times are seconds from its beginning.

use std::collections::BTreeSet;

use crate::curve::{Curve, Ease, Handle};

/// The longest sequence, in seconds.
pub const MAX_SECONDS: f32 = 7200.0;
/// The most keys of all curves together.
pub const MAX_KEYS: usize = 200_000;
/// The most roles, and the most clips, cuts, sounds, marks, lines and shots of each kind.
const MAX_ITEMS: usize = 4096;
/// The most characters in a name or a line.
const MAX_TEXT: usize = 1000;

/// What a sequence wants a file for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileUse {
    /// A model with a clip.
    Clips,
    Sound,
    SoundBank,
    Sequence,
}

/// What happens at the end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ends {
    /// Everything goes back to how it was before.
    #[default]
    Back,
    /// Everything stays as it is at the end.
    Stay,
    /// It begins again.
    Again,
}

/// What a figure does before or after a clip, for as long as no other one has a say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fill {
    /// What it does without the cutscene.
    #[default]
    Nothing,
    /// It stands as at the edge of the clip.
    Stay,
    /// The clip goes on over its edge.
    On,
}

/// How a clip comes in while another one goes out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Blend {
    /// Slow at both ends.
    #[default]
    Soft,
    Even,
    /// Most of it at the beginning.
    Early,
    /// Most of it at the end.
    Late,
}

impl Blend {
    /// How much of the new one there is after this share of the time.
    pub fn at(self, share: f64) -> f64 {
        let t = share.clamp(0.0, 1.0);
        match self {
            Self::Soft => t * t * (3.0 - 2.0 * t),
            Self::Even => t,
            Self::Early => t * (2.0 - t),
            Self::Late => t * t,
        }
    }
}

/// Tracks of a role, to turn off or lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RoleTrack {
    /// All of them.
    All,
    Position,
    Turn,
    Size,
    Holds,
    Clips,
}

/// Tracks of the sequence itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Track {
    Cuts,
    Shots,
    Sounds,
    Marks,
    Lines,
    Fade,
    Bars,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SequenceDef {
    pub length: f32,
    /// Frames per second that it is made in. The game shows as many as it can.
    pub frames: f32,
    pub ends: Ends,
    pub roles: Vec<RoleDef>,
    pub cuts: Vec<CutDef>,
    pub sounds: Vec<SoundDef>,
    pub marks: Vec<MarkDef>,
    pub lines: Vec<LineDef>,
    pub shots: Vec<ShotDef>,
    /// How much of the picture is covered by `fade_color`, from 0 to 1.
    pub fade: Curve,
    pub fade_color: [f32; 3],
    /// How much of the picture's height the black bars above and below take together.
    pub bars: Curve,
    /// What is left out when it plays.
    pub off: Vec<Track>,
    /// What an editor does not change. The game takes no notice.
    pub locked: Vec<Track>,
    /// For the people who make it.
    pub notes: Vec<NoteDef>,
}

impl Default for SequenceDef {
    fn default() -> Self {
        Self {
            length: 10.0,
            frames: 30.0,
            ends: Ends::Back,
            roles: Vec::new(),
            cuts: Vec::new(),
            sounds: Vec::new(),
            marks: Vec::new(),
            lines: Vec::new(),
            shots: Vec::new(),
            fade: Curve::default(),
            fade_color: [0.0; 3],
            bars: Curve::default(),
            off: Vec::new(),
            locked: Vec::new(),
            notes: Vec::new(),
        }
    }
}

/// Somebody or something that takes part.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoleDef {
    pub name: String,
    /// The prefab to make for this, when nothing in the game plays the role.
    pub spawn: Option<String>,
    pub moves: Moves,
    pub holds: Vec<HoldDef>,
    pub clips: Vec<ClipDef>,
    pub values: Vec<ValueDef>,
    /// What is left out when it plays.
    pub off: Vec<RoleTrack>,
    /// What an editor does not change. The game takes no notice.
    pub locked: Vec<RoleTrack>,
    /// The folder that editors show it in, such as `Crowd/Left`.
    pub folder: String,
    /// The colour that editors show it with.
    pub color: Option<[f32; 3]>,
}

/// Where something is, next to what the sequence belongs to. An axis without keys is left alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Moves {
    pub position: [Curve; 3],
    /// Degrees around x, y and z, as everywhere in levels and scripts.
    pub turn: [Curve; 3],
    pub size: [Curve; 3],
}

impl Moves {
    pub fn curves(&self) -> impl Iterator<Item = &Curve> {
        self.position.iter().chain(&self.turn).chain(&self.size)
    }

    pub fn curves_mut(&mut self) -> impl Iterator<Item = &mut Curve> {
        (self.position.iter_mut())
            .chain(&mut self.turn)
            .chain(&mut self.size)
    }
}

/// For this time a role moves along with another one, and its place is next to that.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HoldDef {
    pub at: f32,
    /// To the end if it is `None`.
    pub length: Option<f32>,
    pub to: String,
    /// A joint of the other one's figure.
    pub joint: Option<String>,
}

/// A clip of a figure that plays for some time. Where two overlap, one goes over into the other.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipDef {
    pub at: f32,
    pub length: f32,
    pub clip: String,
    /// The model it is in, if that is not the figure's own.
    pub file: Option<String>,
    /// Where in the clip it begins, in seconds.
    pub start: f32,
    pub speed: f32,
    pub looping: bool,
    /// Seconds in which it takes over from what the figure does otherwise, and gives back.
    pub blend_in: f32,
    pub blend_out: f32,
    /// How it comes in, also when it takes over from another clip.
    pub blend: Blend,
    /// From the clip before it, or from the beginning.
    pub before: Fill,
    /// Up to the next clip, or for good.
    pub after: Fill,
}

impl Default for ClipDef {
    fn default() -> Self {
        Self {
            at: 0.0,
            length: 1.0,
            clip: String::new(),
            file: None,
            start: 0.0,
            speed: 1.0,
            looping: false,
            blend_in: 0.0,
            blend_out: 0.0,
            blend: Blend::Soft,
            before: Fill::Nothing,
            after: Fill::Nothing,
        }
    }
}

impl ClipDef {
    pub fn end(&self) -> f32 {
        self.at + self.length
    }
}

/// Something else that changes, such as `light.intensity`. The game knows the names.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ValueDef {
    pub of: String,
    /// One curve for a number, three for a colour or a place.
    pub parts: Vec<Curve>,
    pub off: bool,
    pub locked: bool,
}

/// From here on the picture is what this camera sees.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CutDef {
    pub at: f32,
    /// A role, or nothing for the camera of the game.
    pub camera: Option<String>,
    /// Seconds in which the view goes over from the camera before.
    pub blend: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SoundDef {
    pub at: f32,
    pub sound: String,
    /// For a sound bank: which of its events.
    pub event: Option<String>,
    /// The role it comes from. Without one it is everywhere.
    pub from: Option<String>,
    /// Where in the sound it begins, in seconds.
    pub start: f32,
    pub volume: f32,
    /// It fades out after this time. Without it, it plays to its end.
    pub length: Option<f32>,
    pub fade: f32,
}

impl Default for SoundDef {
    fn default() -> Self {
        Self {
            at: 0.0,
            sound: String::new(),
            event: None,
            from: None,
            start: 0.0,
            volume: 1.0,
            length: None,
            fade: 0.1,
        }
    }
}

/// Something that scripts hear of.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkDef {
    pub at: f32,
    pub name: String,
    /// The role that hears of it, besides what the sequence belongs to.
    pub to: Option<String>,
    /// Also when it is skipped, such as for a door that has to be open afterwards.
    pub always: bool,
}

/// A remark at a time. The game takes no notice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NoteDef {
    pub at: f32,
    pub text: String,
    pub color: Option<[f32; 3]>,
}

/// What somebody says, as text on the screen. Both texts can be live ones, see [`words::live`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineDef {
    pub at: f32,
    pub length: f32,
    pub who: Option<String>,
    pub text: String,
}

/// Another sequence that plays for some time as a part of this one. Roles with the same name are
/// the same in both, and what this one says about them counts.
#[derive(Clone, Debug, PartialEq)]
pub struct ShotDef {
    pub at: f32,
    pub length: f32,
    pub sequence: String,
    /// Where in the other sequence it begins, in seconds.
    pub start: f32,
    pub speed: f32,
}

impl Default for ShotDef {
    fn default() -> Self {
        Self {
            at: 0.0,
            length: 1.0,
            sequence: String::new(),
            start: 0.0,
            speed: 1.0,
        }
    }
}

type Checked = Result<(), String>;

fn time(what: &str, seconds: f32) -> Checked {
    match (0.0..=MAX_SECONDS).contains(&seconds) {
        true => Ok(()),
        false => Err(format!(
            "{what} is at {seconds} s, but has to be from 0 to {MAX_SECONDS}"
        )),
    }
}

fn length(what: &str, seconds: f32) -> Checked {
    match seconds > 0.0 && seconds <= MAX_SECONDS {
        true => Ok(()),
        false => Err(format!("{what} lasts {seconds} s, which cannot be")),
    }
}

fn some_time(what: &str, seconds: f32) -> Checked {
    match (0.0..=MAX_SECONDS).contains(&seconds) {
        true => Ok(()),
        false => Err(format!("{what} takes {seconds} s, which cannot be")),
    }
}

fn speed(what: &str, speed: f32) -> Checked {
    match (0.01..=100.0).contains(&speed) {
        true => Ok(()),
        false => Err(format!("{what} has speed {speed}, but needs 0.01 to 100")),
    }
}

fn text(what: &str, text: &str) -> Checked {
    match text.trim().is_empty() || text.chars().count() > MAX_TEXT {
        true => Err(format!("{what} is empty or too long")),
        false => Ok(()),
    }
}

fn many<T>(what: &str, items: &[T]) -> Checked {
    match items.len() > MAX_ITEMS {
        true => Err(format!("there are more than {MAX_ITEMS} {what}")),
        false => Ok(()),
    }
}

/// Things of one kind come in the order of their times.
fn rising(what: &str, mut times: impl Iterator<Item = f32>) -> Checked {
    let mut before = f32::NEG_INFINITY;
    match times.all(|at| std::mem::replace(&mut before, at) <= at) {
        true => Ok(()),
        false => Err(format!("{what} are not in the order of their times")),
    }
}

fn once<T: Ord + Copy>(what: &str, tracks: &[T]) -> Checked {
    match tracks.iter().collect::<BTreeSet<_>>().len() == tracks.len() {
        true => Ok(()),
        false => Err(format!("a track is twice in what is {what}")),
    }
}

fn color(what: &str, color: Option<[f32; 3]>) -> Checked {
    match (color.iter().flatten()).all(|part| (0.0..=1.0).contains(part)) {
        true => Ok(()),
        false => Err(format!("the colour of {what} has to be from 0 to 1")),
    }
}

impl Curve {
    fn check(&self, what: &str) -> Checked {
        let mut before = f32::NEG_INFINITY;
        for key in &self.0 {
            time(&format!("a key of {what}"), key.at)?;
            if key.at <= before {
                return Err(format!("{what} has keys that are not in the order of time"));
            }
            before = key.at;
            let handle = |h: Handle| h.slope.is_finite() && (0.0..=1.0).contains(&h.reach);
            let fine = match key.ease {
                Ease::Free { arrive, leave } => handle(arrive) && handle(leave),
                Ease::Into { arrive, .. } => handle(arrive),
                _ => true,
            };
            if !key.value.is_finite() || !fine {
                return Err(format!(
                    "{what} has a key at {} s that is no number",
                    key.at
                ));
            }
        }
        Ok(())
    }
}

impl SequenceDef {
    pub fn role(&self, name: &str) -> Option<&RoleDef> {
        self.roles.iter().find(|role| role.name == name)
    }

    /// The same without what is turned off. Everybody still has a role.
    pub(crate) fn heard(mut self) -> Self {
        for track in std::mem::take(&mut self.off) {
            match track {
                Track::Cuts => self.cuts.clear(),
                Track::Shots => self.shots.clear(),
                Track::Sounds => self.sounds.clear(),
                Track::Marks => self.marks.clear(),
                Track::Lines => self.lines.clear(),
                Track::Fade => self.fade = Curve::default(),
                Track::Bars => self.bars = Curve::default(),
            }
        }
        for role in &mut self.roles {
            for track in std::mem::take(&mut role.off) {
                let all = track == RoleTrack::All;
                if all || track == RoleTrack::Position {
                    role.moves.position = Default::default();
                }
                if all || track == RoleTrack::Turn {
                    role.moves.turn = Default::default();
                }
                if all || track == RoleTrack::Size {
                    role.moves.size = Default::default();
                }
                if all || track == RoleTrack::Holds {
                    role.holds.clear();
                }
                if all || track == RoleTrack::Clips {
                    role.clips.clear();
                }
                if all {
                    role.values.clear();
                }
            }
            role.values.retain(|value| !value.off);
        }
        self
    }

    fn curves(&self) -> impl Iterator<Item = &Curve> {
        let roles = self.roles.iter().flat_map(|role| {
            let values = role.values.iter().flat_map(|value| &value.parts);
            role.moves.curves().chain(values)
        });
        roles.chain([&self.fade, &self.bars])
    }

    /// Everything in its place, and names that lead somewhere.
    pub fn check(&self) -> Checked {
        length("the sequence", self.length)?;
        if !(1.0..=240.0).contains(&self.frames) {
            return Err(format!(
                "the sequence has {} frames a second, but needs 1 to 240",
                self.frames
            ));
        }
        many("notes", &self.notes)?;
        once("off", &self.off)?;
        once("locked", &self.locked)?;
        many("roles", &self.roles)?;
        many("cuts", &self.cuts)?;
        many("sounds", &self.sounds)?;
        many("marks", &self.marks)?;
        many("lines", &self.lines)?;
        many("shots", &self.shots)?;
        if self.curves().map(|curve| curve.0.len()).sum::<usize>() > MAX_KEYS {
            return Err(format!("there are more than {MAX_KEYS} keys"));
        }
        let mut names = BTreeSet::new();
        for role in &self.roles {
            text("the name of a role", &role.name)?;
            if !names.insert(role.name.as_str()) {
                return Err(format!("there are two roles called `{}`", role.name));
            }
            role.check()
                .map_err(|e| format!("role `{}`: {e}", role.name))?;
        }
        let known = |name: &Option<String>, what: &str| match name {
            Some(name) if !names.contains(name.as_str()) => Err(format!(
                "{what} names the role `{name}`, which is not there"
            )),
            _ => Ok(()),
        };
        // Roles of shots are only known there.
        let known = |name: &Option<String>, what: &str| match self.shots.is_empty() {
            true => known(name, what),
            false => Ok(()),
        };
        for role in &self.roles {
            for hold in &role.holds {
                known(&Some(hold.to.clone()), &format!("role `{}`", role.name))?;
            }
        }
        for cut in &self.cuts {
            time("a cut", cut.at)?;
            some_time("a cut", cut.blend)?;
            known(&cut.camera, "a cut")?;
        }
        rising("cuts", self.cuts.iter().map(|cut| cut.at))?;
        for sound in &self.sounds {
            text("the name of a sound", &sound.sound)?;
            let what = format!("the sound `{}`", sound.sound);
            time(&what, sound.at)?;
            time(&format!("the beginning in {what}"), sound.start)?;
            some_time(&format!("the fade of {what}"), sound.fade)?;
            sound.length.map_or(Ok(()), |l| length(&what, l))?;
            if !(0.0..=16.0).contains(&sound.volume) {
                return Err(format!("{what} has volume {}", sound.volume));
            }
            known(&sound.from, &what)?;
        }
        rising("sounds", self.sounds.iter().map(|sound| sound.at))?;
        for mark in &self.marks {
            text("the name of a mark", &mark.name)?;
            time(&format!("the mark `{}`", mark.name), mark.at)?;
            known(&mark.to, &format!("the mark `{}`", mark.name))?;
        }
        rising("marks", self.marks.iter().map(|mark| mark.at))?;
        for line in &self.lines {
            text("a line", &line.text)?;
            time("a line", line.at)?;
            length("a line", line.length)?;
        }
        rising("lines", self.lines.iter().map(|line| line.at))?;
        let mut end = 0.0;
        for shot in &self.shots {
            text("the name of a shot", &shot.sequence)?;
            let what = format!("the shot `{}`", shot.sequence);
            time(&what, shot.at)?;
            time(&what, shot.start)?;
            length(&what, shot.length)?;
            speed(&what, shot.speed)?;
            if shot.at < end {
                return Err(format!("{what} begins before the one before it ends"));
            }
            // A little less than the sum, which may be rounded up.
            end = (shot.at + shot.length) * (1.0 - 1e-6);
        }
        self.fade.check("the fade")?;
        self.bars.check("the bars")?;
        for note in &self.notes {
            text("a note", &note.text)?;
            time("a note", note.at)?;
            color("a note", note.color)?;
        }
        rising("notes", self.notes.iter().map(|note| note.at))?;
        color("the fade", Some(self.fade_color))
    }
}

impl RoleDef {
    fn check(&self) -> Checked {
        many("holds", &self.holds)?;
        many("clips", &self.clips)?;
        many("values", &self.values)?;
        if let Some(spawn) = &self.spawn {
            text("its prefab", spawn)?;
        }
        once("off", &self.off)?;
        once("locked", &self.locked)?;
        color("it", self.color)?;
        if self.folder.chars().count() > MAX_TEXT {
            return Err("the name of its folder is too long".to_owned());
        }
        let names = ["position", "turn", "size"];
        let axes = ["x", "y", "z"];
        for (at, curve) in self.moves.curves().enumerate() {
            curve.check(&format!("{} {}", names[at / 3], axes[at % 3]))?;
        }
        let mut end = 0.0;
        for hold in &self.holds {
            time("a hold", hold.at)?;
            hold.length.map_or(Ok(()), |l| length("a hold", l))?;
            if hold.to == self.name {
                return Err("it cannot hold on to itself".to_owned());
            }
            if hold.at < end {
                return Err("it cannot hold on to two at the same time".to_owned());
            }
            end = hold
                .length
                .map_or(f32::INFINITY, |l| (hold.at + l) * (1.0 - 1e-6));
        }
        for clip in &self.clips {
            text("the name of a clip", &clip.clip)?;
            let what = format!("the clip `{}`", clip.clip);
            time(&what, clip.at)?;
            time(&what, clip.start)?;
            length(&what, clip.length)?;
            speed(&what, clip.speed)?;
            some_time(&what, clip.blend_in)?;
            some_time(&what, clip.blend_out)?;
        }
        rising("clips", self.clips.iter().map(|clip| clip.at))?;
        let mut seen = BTreeSet::new();
        for value in &self.values {
            text("the name of a value", &value.of)?;
            if !seen.insert(&value.of) {
                return Err(format!("`{}` is there twice", value.of));
            }
            if !(1..=4).contains(&value.parts.len()) {
                return Err(format!("`{}` needs 1 to 4 curves", value.of));
            }
            for curve in &value.parts {
                curve.check(&format!("`{}`", value.of))?;
            }
        }
        Ok(())
    }
}

impl SequenceDef {
    /// Calls `with` for every file that is named here, so that it can name another.
    pub fn files_mut(
        &mut self,
        with: &mut dyn FnMut(FileUse, &mut String) -> Result<(), String>,
    ) -> Result<(), String> {
        let clips = self.roles.iter_mut().flat_map(|role| &mut role.clips);
        for file in clips.filter_map(|clip| clip.file.as_mut()) {
            with(FileUse::Clips, file)?;
        }
        for sound in &mut self.sounds {
            let what = match sound.event {
                Some(_) => FileUse::SoundBank,
                None => FileUse::Sound,
            };
            with(what, &mut sound.sound)?;
        }
        for shot in &mut self.shots {
            with(FileUse::Sequence, &mut shot.sequence)?;
        }
        Ok(())
    }

    /// The files that are named here, without repeats and without those of the shots.
    pub fn files(&self) -> BTreeSet<(FileUse, String)> {
        let mut files = BTreeSet::new();
        let seen = self.clone().files_mut(&mut |what, file| {
            files.insert((what, file.clone()));
            Ok(())
        });
        debug_assert!(seen.is_ok(), "nothing is refused");
        files
    }
}
