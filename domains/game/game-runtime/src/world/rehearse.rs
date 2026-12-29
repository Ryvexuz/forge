//! Plays a level by a list of instructions, without a window: `broadsword-game --rehearse FILE`.
//!
//! It shows whoever makes a game, a person or a program, what the game does, and tests it again
//! after every change. `docs/WORLD.md` lists the instructions.

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::{PI, TAU};
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_net::{Conditions, PublicKey, ServerKey, SimNet};
use game_script::{Device, EntityId, GameHost as _, HostWish, LogLevel, ScriptValue};
use game_ui::Shown;
use gpu::scene::{CapturedImage, Detail, GpuTimes, Quality, SceneCapture, Smoothing};
use window_input::desktop::DesktopEvent;
use window_input::events::{GamepadAxis, MouseButton};
use window_input::gamepad::GamepadModel;

use super::game::{Game, GameOptions, Outcome};
use super::input::{Binding, Control, WHEEL_NOTCH};
use super::looks::{GpuTime, keep_to, smoothing};
use super::meet::Doors;
use super::nav_picture;
use super::net::{Connection, HostOptions, JoinOptions, Role};
use super::overlay::Overlay;
use super::project::Project;
use super::run::{Source, print_line};
use super::show::Show;
use super::sound::SoundCommand;
use super::speaker::is_mute;
use super::state::STEP;

/// Images drawn before one that is kept, for what builds up over several.
const WARM_UP: usize = 4;
/// The same where pictures are as in a window, with one sample each that add up.
const ADD_UP: usize = 16;
/// Pictures until a size that fits the time has been found.
const FITTING: u32 = 120;
const JOIN_STEPS: u32 = 1_800;
const FIGURE_STEPS: u32 = 120;
/// Steps that a single instruction may take, which is an hour.
const MOST_STEPS: u32 = 216_000;
/// How long somebody may take to go somewhere, and how near that is, in metres.
const GO_STEPS: u32 = 1_800;
const ARRIVED: f32 = 0.15;
/// Movements of the mouse to turn the camera, the steps after each, and the angle that is enough.
const AIM_TRIES: u32 = 40;
const AIM_SETTLES: u32 = 4;
const AIMED: f32 = 0.01;
/// How long a menu may take to show what is to be pressed.
const PRESS_STEPS: u32 = 60;
/// How long `until` goes on after the game was lost, for what comes then, such as a menu.
const LOST_STEPS: u32 = 300;

/// What `measure` does over and over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Steps,
    /// A step, then a picture of it.
    Both,
    /// Pictures of the same moment.
    Pictures,
}

/// One line of a rehearsal.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Wait(u32),
    /// Until a check is true, for this many steps at most.
    Until(u32, Check),
    /// Does these over and over until the check is true, for this many steps at most.
    Repeat(u32, Check, Vec<Line>),
    /// Where a `repeat` ends. Only while reading.
    End,
    Expect(Check),
    Hold(Binding, f32),
    LetGo(Binding),
    Tap(Binding),
    /// The mouse while the window holds it.
    Look(f32, f32),
    Point(i32, i32),
    Click(i32, i32),
    /// Clicks on the part of a menu with this text or key.
    Press(String),
    Type(String),
    /// Walks an entity to a place on the ground with the left stick. The stick goes along the axes
    /// of the world, or of the camera.
    Go {
        name: String,
        to: [f32; 2],
        by_camera: bool,
    },
    /// Turns the camera towards a place with the mouse.
    Aim(Target),
    /// Puts another gamepad in the place of the one that there was, or none.
    Gamepad(Option<GamepadModel>),
    Size(u32, u32),
    Quality(Quality),
    /// What the player reads from now on.
    Language(String),
    Smoothing(Option<Smoothing>),
    /// Whether pictures of models only have the sizes that are seen, as in a window.
    Fitted(bool),
    /// How long the GPU may take for a picture from now on.
    GpuTime(Option<f64>),
    Picture(PathBuf),
    /// The last of the pictures of so many steps.
    Film(PathBuf, u32),
    /// A picture with the walking surface of a navigation size drawn over it, and the ways of the
    /// walkers on it.
    NavigationPicture(PathBuf, Option<String>),
    Show(String),
    /// So often, to print what it costs.
    Measure(u32, What),
    /// Nobody plays at the computer that decides. Only as the first instruction.
    Serve,
    /// Somebody comes in from another computer.
    Join(String),
    /// Somebody starts the game at another computer, alone. The first computer is then alone too, and
    /// games are hosted and joined by their menus.
    Computer(String),
    Leave(String),
    Network(Conditions),
    /// Forgets the sounds until now.
    Listen,
    /// Writes down what a property is now, to compare it later.
    Note(String, String),
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Place([f32; 3]),
    /// An entity, and so many metres above it.
    Entity(String, f32),
}

#[derive(Clone, Debug, PartialEq)]
enum Check {
    Won,
    Lost,
    Playing,
    /// The program would end now.
    Quit,
    Level(String),
    There(String),
    Gone(String),
    /// A property of an entity and how it should compare with a value.
    Property(String, String, Relation, Than),
    Heard(String),
    /// A menu or display of that name is open.
    Open(String),
    Closed(String),
    /// These words are somewhere on the screen.
    Reads(String),
    /// One of these is enough.
    Any(Vec<Check>),
}

/// What a property is compared with.
#[derive(Clone, Debug, PartialEq)]
enum Than {
    Text(String),
    /// So much more than it was at the last `note`.
    Noted(f64),
}

/// What one player heard and wrote down.
#[derive(Default)]
struct Memory {
    heard: BTreeSet<String>,
    /// Numbers of properties, by the entity and the property.
    notes: BTreeMap<(String, String), f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Relation {
    Is,
    IsNot,
    Above,
    Below,
}

/// What a rehearsal came to.
#[derive(Clone, Debug, PartialEq)]
pub struct Rehearsed {
    pub level: String,
    pub steps: u64,
    pub pictures: usize,
    pub outcome: Outcome,
    pub checksum: u64,
}

impl std::fmt::Display for Rehearsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "rehearsed level={} steps={} pictures={} outcome={} checksum={:016x}",
            self.level,
            self.steps,
            self.pictures,
            match &self.outcome {
                Outcome::Playing => "playing",
                Outcome::Won(_) => "won",
                Outcome::Lost(_) => "lost",
            },
            self.checksum
        )
    }
}

/// Splits a line into words. Quotes keep spaces, and `#` begins a remark.
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() && !rest.starts_with('#') {
        let end;
        if let Some(quoted) = rest.strip_prefix('"') {
            let close = quoted.find('"').ok_or("a quote is not closed")?;
            out.push(quoted[..close].to_owned());
            end = close + 2;
        } else {
            end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            out.push(rest[..end].to_owned());
        }
        rest = rest[end..].trim_start();
    }
    Ok(out)
}

fn number<T: std::str::FromStr>(word: &str) -> Result<T, String> {
    word.parse()
        .map_err(|_| format!("`{word}` is not a number that fits here"))
}

fn steps(word: &str) -> Result<u32, String> {
    let steps = number(word)?;
    if steps > MOST_STEPS {
        return Err(format!("{steps} steps are more than an hour"));
    }
    Ok(steps)
}

/// What the player can read, for messages.
fn quoted<'a>(shown: impl IntoIterator<Item = &'a Shown>) -> String {
    let words = shown.into_iter().filter(|shown| !shown.text.is_empty());
    let words: Vec<String> = words.map(|shown| format!("`{}`", shown.text)).collect();
    if words.is_empty() {
        return "it is empty".to_owned();
    }
    format!("it has {}", words.join(", "))
}

impl Check {
    fn parse(words: &[&str]) -> Result<Self, String> {
        if words.contains(&"or") {
            let each = words.split(|word| *word == "or").map(Self::parse);
            return Ok(Self::Any(each.collect::<Result<_, _>>()?));
        }
        Ok(match words {
            ["won"] => Self::Won,
            ["lost"] => Self::Lost,
            ["playing"] => Self::Playing,
            ["quit"] => Self::Quit,
            ["level", name] => Self::Level((*name).to_owned()),
            ["there", name] => Self::There((*name).to_owned()),
            ["gone", name] => Self::Gone((*name).to_owned()),
            ["heard", sound] => Self::Heard((*sound).to_owned()),
            ["open", name] => Self::Open((*name).to_owned()),
            ["closed", name] => Self::Closed((*name).to_owned()),
            ["reads", text] => Self::Reads((*text).to_owned()),
            [name, key, relation, value @ ..] if !value.is_empty() => {
                let relation = match *relation {
                    "=" => Relation::Is,
                    "!=" => Relation::IsNot,
                    ">" => Relation::Above,
                    "<" => Relation::Below,
                    other => return Err(format!("`{other}` is not one of = != > <")),
                };
                let than = match value {
                    ["noted"] => Than::Noted(0.0),
                    ["noted", "+", more] => Than::Noted(number(more)?),
                    ["noted", "-", less] => Than::Noted(-number::<f64>(less)?),
                    [value] => Than::Text((*value).to_owned()),
                    _ => {
                        return Err(
                            "after the value there is only `noted + 5` or the like".to_owned()
                        );
                    }
                };
                if let (Relation::Above | Relation::Below, Than::Text(value)) = (relation, &than) {
                    number::<f64>(value)?;
                }
                let own = |text: &str| text.to_owned();
                Self::Property(own(name), own(key), relation, than)
            }
            _ => {
                return Err(
                    "expected won, lost, playing, quit, level NAME, there NAME, gone NAME, heard SOUND, \
                     open MENU, closed MENU, reads TEXT or NAME KEY = VALUE, and several with `or` between them"
                        .to_owned(),
                );
            }
        })
    }

    /// Why it is not true.
    fn fails(&self, game: &Game, memory: &Memory) -> Option<String> {
        let is_open = |name: &str| {
            let screen = game.world().screen();
            screen.is_open(name) || screen.menu().is_some_and(|(menu, _)| menu == name)
        };
        let outcome = |right: bool| (!right).then(|| format!("it is {:?}", game.outcome()));
        match self {
            Self::Won => outcome(matches!(game.outcome(), Outcome::Won(_))),
            Self::Lost => outcome(matches!(game.outcome(), Outcome::Lost(_))),
            Self::Playing => outcome(game.outcome() == Outcome::Playing),
            Self::Quit => (!game.wants_to_quit()).then(|| "the game goes on".to_owned()),
            Self::Level(name) => {
                let now = game.level_name();
                (now != name).then(|| format!("the level is `{now}`"))
            }
            Self::There(name) => {
                let found = find(game, name);
                found.is_none().then(|| format!("there is no `{name}`"))
            }
            Self::Gone(name) => {
                let found = find(game, name);
                found.is_some().then(|| format!("`{name}` is there"))
            }
            Self::Heard(sound) => {
                let heard = &memory.heard;
                if !heard.contains(sound) {
                    return Some(format!("no `{sound}` was heard, only {heard:?}"));
                }
                is_mute(game, sound)
            }
            Self::Open(name) => (!is_open(name)).then(|| format!("`{name}` is not open")),
            Self::Closed(name) => is_open(name).then(|| format!("`{name}` is open")),
            Self::Reads(text) => {
                let all = game.world().screen().ui().shown();
                let found = all.iter().any(|shown| shown.text.contains(text));
                (!found).then(|| format!("`{text}` is nowhere on the screen: {}", quoted(&all)))
            }
            Self::Property(name, key, relation, value) => {
                let Some(id) = find(game, name) else {
                    return Some(format!("there is no `{name}`"));
                };
                let now = value_of(game, id, key);
                let as_number = |text: &String| text.parse::<f64>().ok();
                let limit = match value {
                    Than::Text(value) => as_number(value).unwrap_or(f64::NAN),
                    Than::Noted(more) => {
                        let noted = memory.notes.get(&(name.clone(), key.clone()));
                        let Some(noted) = noted else {
                            return Some(format!("{key} of `{name}` was not noted before"));
                        };
                        noted + more
                    }
                };
                let says = match value {
                    Than::Text(value) => now.as_ref() == Some(value),
                    Than::Noted(_) => {
                        let now = now.as_ref().and_then(as_number);
                        now.is_some_and(|now| (now - limit).abs() < 1e-6)
                    }
                };
                let far = |above: bool| {
                    let now = now.as_ref().and_then(as_number);
                    now.is_some_and(|now| if above { now > limit } else { now < limit })
                };
                let right = match relation {
                    Relation::Is => says,
                    Relation::IsNot => !says,
                    Relation::Above => far(true),
                    Relation::Below => far(false),
                };
                let now = now.unwrap_or_else(|| "nothing".to_owned());
                (!right).then(|| format!("{key} of `{name}` is {now}"))
            }
            Self::Any(checks) => {
                let why: Option<Vec<String>> = (checks.iter())
                    .map(|check| check.fails(game, memory))
                    .collect();
                why.map(|why| why.join(", and "))
            }
        }
    }

    /// The next check for the same sound is about what comes from here on.
    fn forget(&self, heard: &mut BTreeSet<String>) {
        match self {
            Self::Heard(sound) => {
                heard.remove(sound);
            }
            Self::Any(checks) => checks.iter().for_each(|check| check.forget(heard)),
            _ => {}
        }
    }
}

/// A property as text, or `x`, `y` and `z` of the place, `speed` and `broken`, unless the entity has
/// properties of that name.
fn value_of(game: &Game, id: EntityId, key: &str) -> Option<String> {
    let world = game.world();
    if let Some(value) = world.property(id, key) {
        return Some(match value {
            ScriptValue::Text(text) => text,
            ScriptValue::Number(number) => number.to_string(),
            ScriptValue::Bool(value) => value.to_string(),
            other => other.to_json().ok()?,
        });
    }
    let place = world.transform(id)?.translation;
    let number = match key {
        "x" => place.x,
        "y" => place.y,
        "z" => place.z,
        "speed" => world.velocity(id)?.length(),
        "broken" => game_script::BreakHost::broken(world, id)?,
        _ => return None,
    };
    Some(number.to_string())
}

impl Act {
    fn parse(line: &str) -> Result<Option<Self>, String> {
        let words = words(line)?;
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        Ok(Some(match words[..] {
            [] => return Ok(None),
            ["wait", count] => Self::Wait(steps(count)?),
            ["until", count, ref check @ ..] => Self::Until(steps(count)?, Check::parse(check)?),
            ["repeat", count, "until", ref check @ ..] => {
                Self::Repeat(steps(count)?, Check::parse(check)?, Vec::new())
            }
            ["repeat", ..] => return Err("expected repeat STEPS until CHECK".to_owned()),
            ["end"] => Self::End,
            ["expect", ref check @ ..] => Self::Expect(Check::parse(check)?),
            ["hold", control] => Self::Hold(held(control)?, 1.0),
            ["hold", control, value] => {
                let value: f32 = number(value)?;
                if !(-1.0..=1.0).contains(&value) {
                    return Err("a stick goes from -1 to 1".to_owned());
                }
                Self::Hold(held(control)?, value)
            }
            ["let", "go", control] => Self::LetGo(held(control)?),
            ["tap", control] => Self::Tap(Binding::parse(control)?),
            ["look", x, y] => Self::Look(number(x)?, number(y)?),
            ["point", x, y] => Self::Point(number(x)?, number(y)?),
            ["click", x, y] => Self::Click(number(x)?, number(y)?),
            ["go", name, x, z, ref rest @ ..] => Self::Go {
                name: name.to_owned(),
                to: [number(x)?, number(z)?],
                by_camera: match rest {
                    [] => false,
                    ["by", "camera"] => true,
                    _ => return Err("after the place only `by camera` can follow".to_owned()),
                },
            },
            ["aim", name] => Self::Aim(Target::Entity(name.to_owned(), 0.0)),
            ["aim", name, above] => Self::Aim(Target::Entity(name.to_owned(), number(above)?)),
            ["aim", x, y, z] => Self::Aim(Target::Place([number(x)?, number(y)?, number(z)?])),
            ["gamepad", name] => Self::Gamepad(gamepad(name)?),
            ["listen"] => Self::Listen,
            ["note", name, key] => Self::Note(name.to_owned(), key.to_owned()),
            ["press", name] => Self::Press(name.to_owned()),
            ["type", text] => Self::Type(text.to_owned()),
            ["language", code] => Self::Language(code.to_owned()),
            ["size", width, height] => {
                let (width, height) = (number(width)?, number(height)?);
                if !(16..=7680).contains(&width) || !(16..=4320).contains(&height) {
                    return Err("pictures are from 16 to 7680 wide and 16 to 4320 high".to_owned());
                }
                Self::Size(width, height)
            }
            ["quality", level] => Self::Quality(quality(level, &[])?),
            ["quality", level, "without", ref parts @ ..] => Self::Quality(quality(level, parts)?),
            ["smoothing", "normal"] => Self::Smoothing(None),
            ["smoothing", way] => Self::Smoothing(Some(smoothing(way)?)),
            ["pictures", "whole"] => Self::Fitted(false),
            ["pictures", "fitted"] => Self::Fitted(true),
            ["gpu-time", ms] => Self::GpuTime(ms.parse::<GpuTime>()?.0),
            ["picture", path] => Self::Picture(path.into()),
            ["picture", path, "after", count] => Self::Film(path.into(), steps(count)?.max(1)),
            ["picture", path, "navigation"] => Self::NavigationPicture(path.into(), None),
            ["picture", path, "navigation", size] => {
                Self::NavigationPicture(path.into(), Some(size.to_owned()))
            }
            ["show", name] => Self::Show(name.to_owned()),
            ["serve"] => Self::Serve,
            ["join", name] => Self::Join(name.to_owned()),
            ["computer", name] => Self::Computer(name.to_owned()),
            ["leave", name] => Self::Leave(name.to_owned()),
            ["network", conditions] => Self::Network(conditions.parse()?),
            ["measure", count] => Self::Measure(steps(count)?.max(1), What::Steps),
            ["measure", count, "drawn"] => Self::Measure(steps(count)?.max(1), What::Both),
            ["measure", count, "still"] => Self::Measure(steps(count)?.max(1), What::Pictures),
            [first, ..] => return Err(format!("`{first}` is not an instruction, or lacks words")),
        }))
    }
}

const GAMEPADS: [(&str, Option<GamepadModel>); 9] = [
    ("xbox", Some(GamepadModel::Xbox)),
    ("xbox360", Some(GamepadModel::Xbox360)),
    ("playstation", Some(GamepadModel::PlayStation5)),
    ("playstation4", Some(GamepadModel::PlayStation4)),
    ("playstation3", Some(GamepadModel::PlayStation3)),
    ("nintendo", Some(GamepadModel::Switch)),
    ("gamecube", Some(GamepadModel::GameCube)),
    ("other", Some(GamepadModel::Other)),
    ("none", None),
];

fn gamepad(name: &str) -> Result<Option<GamepadModel>, String> {
    let known = GAMEPADS.iter().find(|(known, _)| *known == name);
    let model = known.map(|(_, model)| *model);
    model.ok_or_else(|| {
        let names = GAMEPADS.map(|(name, _)| name).join(", ");
        format!("there is no gamepad `{name}`, only {names}")
    })
}

/// A level of quality without some of its parts, to see what they cost.
fn quality(level: &str, without: &[&str]) -> Result<Quality, String> {
    let mut quality = Quality::named(level).ok_or_else(|| {
        let known = Quality::LEVELS.map(|(name, _)| name).join(", ");
        format!("`{level}` is not one of {known}")
    })?;
    for part in without {
        match *part {
            "soft-shadows" => quality.soft_shadows = false,
            "occlusion" => quality.occlusion = false,
            "bloom" => quality.bloom = false,
            "lamp-shadows" => quality.lamp_shadows = 0,
            "sharp-lamps" => quality.sharp_glows = 0,
            "simpler-models" => quality.models = 0,
            "bounce" => quality.bounce = 0,
            "mirrors" => quality.mirrors = 0,
            "mist" => quality.mist = 0,
            "depth" => quality.depth = false,
            "hiding" => quality.hiding = false,
            "large-pictures" => quality.pictures = 1024,
            "outlooks" => quality.outlooks = 0,
            "glances" => quality.glances = false,
            "ray-units" => quality.ray_units = false,
            "focus" => quality.focus = false,
            "shutter" => quality.shutter = false,
            _ => {
                return Err(format!(
                    "`{part}` is not one of soft-shadows, occlusion, bloom, lamp-shadows, sharp-lamps, \
                     simpler-models, bounce, mirrors, outlooks, glances, ray-units, mist, depth, hiding, \
                     large-pictures, focus, shutter"
                ));
            }
        }
    }
    Ok(quality)
}

/// A control that can be held.
fn held(name: &str) -> Result<Binding, String> {
    let binding = Binding::parse(name)?;
    if binding.control.is_movement() {
        return Err(format!("`{name}` cannot be held; use look or tap"));
    }
    Ok(binding)
}

/// An instruction with the number of its line and who carries it out, `None` for the first computer.
type Line = (usize, Option<String>, Act);

fn read(text: &str) -> Result<Vec<Line>, String> {
    // The lines of the file, and those of each `repeat` that is not closed yet.
    let mut blocks = vec![Vec::<Line>::new()];
    let mut names = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let wrong = |e: String| format!("line {}: {e}", index + 1);
        let (who, rest) = match line.split_once(": ") {
            Some((who, rest)) if names.iter().any(|name| name == who.trim()) => {
                (Some(who.trim().to_owned()), rest)
            }
            _ => (None, line),
        };
        let Some(act) = Act::parse(rest).map_err(wrong)? else {
            continue;
        };
        let first = matches!(&blocks[..], [lines] if lines.is_empty());
        match &act {
            Act::Serve
            | Act::Join(_)
            | Act::Computer(_)
            | Act::Leave(_)
            | Act::Network(_)
            | Act::Measure(..)
                if blocks.len() > 1 =>
            {
                let what = rest.split_whitespace().next().unwrap_or_default();
                return Err(wrong(format!("`{what}` cannot be in a `repeat`")));
            }
            Act::Serve if !first => {
                return Err(wrong("`serve` has to be the first instruction".to_owned()));
            }
            Act::Join(name) | Act::Computer(name) if names.contains(name) => {
                return Err(wrong(format!("there was a `{name}` before")));
            }
            Act::Join(name) | Act::Computer(name) => names.push(name.clone()),
            Act::Leave(name) if !names.contains(name) => {
                return Err(wrong(format!("no `{name}` has joined")));
            }
            _ => {}
        }
        if act == Act::End {
            let body = blocks.pop().filter(|_| !blocks.is_empty());
            let body = body.ok_or_else(|| wrong("there is no `repeat` to end".to_owned()))?;
            let begin = blocks.last_mut().and_then(|lines| lines.last_mut());
            if let Some((_, _, Act::Repeat(_, _, lines))) = begin {
                *lines = body;
            }
            continue;
        }
        let opens = matches!(act, Act::Repeat(..));
        if let Some(lines) = blocks.last_mut() {
            lines.push((index + 1, who, act));
        }
        if opens {
            blocks.push(Vec::new());
        }
    }
    let lines = blocks.swap_remove(0);
    if !blocks.is_empty() {
        // The outermost one is the last of the lines that are not in any.
        let line = lines.last().map_or(0, |(line, ..)| *line);
        return Err(format!("line {line}: this `repeat` has no `end`"));
    }
    Ok(lines)
}

/// Why an instruction did not go on.
#[derive(Debug)]
enum Stop {
    Wrong(String),
    /// The same, with the line that it happened in.
    At(usize, String),
    /// The check of the `repeat` at this depth is true.
    Over(usize),
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self::Wrong(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Self {
        Self::Wrong(why.to_owned())
    }
}

/// A `repeat` that is going on.
struct Round {
    line: usize,
    seat: usize,
    check: Check,
    /// Steps that it may take, and has taken.
    most: u32,
    passed: u32,
    lost: SinceLost,
}

/// How long ago the game was lost while something waited. Whoever asks for something after that
/// knows about it.
struct SinceLost {
    before: bool,
    steps: u32,
}

impl SinceLost {
    fn new(game: &Game) -> Self {
        Self {
            before: Self::is_lost(game),
            steps: 0,
        }
    }

    fn is_lost(game: &Game) -> bool {
        matches!(game.outcome(), Outcome::Lost(_))
    }

    /// After every step. Whether to give up.
    fn step(&mut self, game: &Game) -> bool {
        self.steps += u32::from(!self.before && Self::is_lost(game));
        self.steps >= LOST_STEPS
    }

    fn note(&self) -> &'static str {
        if self.steps > 0 {
            ", and the game is lost"
        } else {
            ""
        }
    }
}

struct Stage {
    capture: SceneCapture,
    show: Show,
    overlay: Overlay,
    /// Pictures get fewer pixels when they take too long.
    limited: bool,
}

/// A computer with somebody who plays, or the server.
struct Seat {
    /// Empty for the first.
    name: String,
    game: Game,
    size: (u32, u32),
    fitted: bool,
    /// Sounds that began since a check asked for them.
    memory: Memory,
    /// Controls that were pressed or let go since the last step.
    touched: Vec<Binding>,
    pointer: (i32, i32),
    /// Its number. The first is there without a word, and counts as an Xbox one.
    gamepad: Option<u32>,
    /// How many there were.
    gamepads: u32,
    /// Opened for the first picture, so that rehearsals without any need no GPU.
    stage: Option<Stage>,
}

impl Seat {
    fn new(
        name: &str,
        project: Project,
        role: Role,
        doors: Option<Box<dyn Doors>>,
    ) -> Result<Self, String> {
        let options = GameOptions {
            role,
            doors,
            ..GameOptions::default()
        };
        let mut seat = Self {
            name: name.to_owned(),
            game: Game::new(project, options)?,
            size: (1280, 720),
            fitted: false,
            memory: Memory::default(),
            touched: Vec::new(),
            pointer: (0, 0),
            gamepad: Some(0),
            gamepads: 1,
            stage: None,
        };
        seat.resize(seat.size);
        Ok(seat)
    }

    fn resize(&mut self, size: (u32, u32)) {
        self.size = size;
        self.game.set_window(size.0 as usize, size.1 as usize);
    }

    fn change_gamepad(&mut self, model: Option<GamepadModel>) {
        // The new one comes first, so that there is always one and the player stays with it.
        let new = model.map(|model| {
            let gamepad = self.gamepads;
            self.gamepads += 1;
            let kind = model.into();
            let event = DesktopEvent::GamepadConnected { gamepad, kind };
            self.game.event(&event);
            gamepad
        });
        if let Some(gamepad) = std::mem::replace(&mut self.gamepad, new) {
            self.game.event(&DesktopEvent::GamepadRemoved { gamepad });
        }
    }
}

/// Computers that are connected in memory, so that the same rehearsal gives the same game.
struct Network {
    net: SimNet,
    joined: u8,
}

impl Network {
    /// Another computer, with a number from 1.
    fn plug_in(&mut self) -> Result<SimDoors, String> {
        self.joined = self.joined.checked_add(1).ok_or("too many computers")?;
        Ok(SimDoors {
            net: self.net.clone(),
            number: self.joined,
            calls: 0,
        })
    }
}

/// The way of one computer to the others.
struct SimDoors {
    net: SimNet,
    number: u8,
    /// Every join takes a way of its own, as a program opens a new socket for each: the last one may
    /// still be saying goodbye.
    calls: u8,
}

impl Doors for SimDoors {
    fn host(&mut self, wish: &HostWish) -> Result<HostOptions, String> {
        let name = wish.name.clone();
        Ok(HostOptions {
            link: Box::new(self.net.link(self.number.into())),
            key: ServerKey::generate()?,
            player: Some(name.unwrap_or_else(|| "Host".to_owned())),
            settings: None,
            seed: Some(self.number.into()),
        })
    }

    fn join(
        &mut self,
        server: SocketAddr,
        key: Option<PublicKey>,
        name: Option<String>,
    ) -> Result<JoinOptions, String> {
        self.calls = self.calls.wrapping_add(1).max(1);
        let from = u16::from_be_bytes([self.calls, self.number]);
        Ok(JoinOptions {
            link: Box::new(self.net.link(from)),
            server,
            key,
            name: name.unwrap_or_else(|| "Player".to_owned()),
            secret: [self.number; 32],
            seed: Some(self.number.into()),
        })
    }
}

struct Rehearsal<'a> {
    source: Source<'a>,
    audience: &'a mut dyn Audience,
    seats: Vec<Seat>,
    /// Who carries out the instruction.
    at: usize,
    network: Option<Network>,
    /// The outermost first.
    rounds: Vec<Round>,
    steps: u64,
    pictures: usize,
    /// How long the level took to load, and the first picture to be there.
    took: [Duration; 2],
}

/// Whoever wants to know what happens in a rehearsal.
pub trait Audience {
    /// What scripts print and what was asked for with `show` or `measure`.
    fn hear(&mut self, level: LogLevel, line: &str);
    /// A picture as a PNG file, for the path that the instructions gave it.
    fn see(&mut self, path: &Path, png: Vec<u8>) -> Result<(), String>;
}

/// Prints lines and writes pictures to their files.
struct Console;

impl Audience for Console {
    fn hear(&mut self, level: LogLevel, line: &str) {
        print_line(level, line);
    }

    fn see(&mut self, path: &Path, png: Vec<u8>) -> Result<(), String> {
        if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        }
        std::fs::write(path, png).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Plays the instructions of a file. A script error and an expectation that is not met end it.
/// Nothing is saved.
pub fn rehearse(source: Source<'_>, instructions: &Path) -> Result<Rehearsed, String> {
    let name = instructions.display();
    let text = std::fs::read_to_string(instructions).map_err(|e| format!("{name}: {e}"))?;
    rehearse_for(source, &text, &mut Console).map_err(|e| format!("{name}: {e}"))
}

/// Plays instructions for somebody else than the console.
pub fn rehearse_for(
    source: Source<'_>,
    instructions: &str,
    audience: &mut dyn Audience,
) -> Result<Rehearsed, String> {
    let began = Instant::now();
    let acts = read(instructions)?;
    let (project, _) = source.open(true)?;
    let several = |act: &Act| matches!(act, Act::Serve | Act::Join(_) | Act::Computer(_));
    let by_menu = (acts.iter()).any(|(_, _, act)| matches!(act, Act::Computer(_)));
    let mut network = if acts.iter().any(|(_, _, act)| several(act)) {
        Some(Network {
            net: SimNet::new(1, Conditions::default()),
            joined: 0,
        })
    } else {
        None
    };
    let served = acts.first().is_some_and(|(_, _, act)| *act == Act::Serve);
    if served && by_menu {
        return Err("`serve` and `computer` do not go together".to_owned());
    }
    let mut doors = network.as_mut().map(Network::plug_in).transpose()?;
    let role = match &mut doors {
        Some(doors) if !by_menu => {
            let mut options = doors.host(&HostWish::default())?;
            options.player = options.player.filter(|_| !served);
            Role::Host(options)
        }
        _ => Role::Alone,
    };
    let doors = doors.map(|doors| Box::new(doors) as Box<dyn Doors>);
    let mut rehearsal = Rehearsal {
        source,
        audience,
        seats: vec![Seat::new("", project, role, doors)?],
        at: 0,
        network,
        rounds: Vec::new(),
        steps: 0,
        pictures: 0,
        took: [began.elapsed(), Duration::ZERO],
    };
    match rehearsal.play(&acts) {
        Ok(()) | Err(Stop::Over(_)) => {}
        Err(Stop::Wrong(why)) => return Err(why),
        Err(Stop::At(line, why)) => {
            let step = rehearsal.steps;
            return Err(format!("line {line}, step {step}: {why}"));
        }
    }
    let game = &rehearsal.seats[0].game;
    Ok(Rehearsed {
        level: game.level_name().to_owned(),
        steps: rehearsal.steps,
        pictures: rehearsal.pictures,
        outcome: game.outcome(),
        checksum: game.checksum(),
    })
}

/// Everything of a name, the oldest first.
fn find_all(game: &Game, name: &str) -> Vec<EntityId> {
    let all = game.world().entities().iter();
    all.filter(|(_, entity)| entity.name == name)
        .map(|(id, _)| id)
        .collect()
}

/// The entity of a name, the oldest if there are several. `Crate#2` is the second oldest. `me` is
/// what belongs to whoever plays there and hangs on nothing else.
fn find(game: &Game, name: &str) -> Option<EntityId> {
    let world = game.world();
    if name != "me" {
        return world.find_by_name(name).or_else(|| {
            let (name, number) = name.rsplit_once('#')?;
            let before = number.parse::<usize>().ok()?.checked_sub(1)?;
            find_all(game, name).get(before).copied()
        });
    }
    let me = world.local_player()?;
    let all = world.entities().iter();
    let mine = all.filter(|(id, entity)| entity.parent.is_none() && world.owner(*id) == Some(me));
    mine.map(|(id, _)| id).min()
}

impl Rehearsal<'_> {
    fn play(&mut self, lines: &[Line]) -> Result<(), Stop> {
        for (line, who, act) in lines {
            let done = self.take_seat(who.as_deref()).map_err(Stop::from);
            let done = done.and_then(|()| match act {
                Act::Repeat(most, check, body) => self.repeat(*line, *most, check, body),
                act => self.act(act),
            });
            done.map_err(|stop| match stop {
                Stop::Wrong(why) => Stop::At(*line, why),
                other => other,
            })?;
        }
        Ok(())
    }

    /// The check is looked at after every step, so it also ends what goes on just then.
    fn repeat(&mut self, line: usize, most: u32, check: &Check, body: &[Line]) -> Result<(), Stop> {
        let depth = self.rounds.len();
        let seat = self.at;
        self.rounds.push(Round {
            line,
            seat,
            check: check.clone(),
            most,
            passed: 0,
            lost: SinceLost::new(self.game()),
        });
        let done = loop {
            let now = &self.seats[seat];
            if check.fails(&now.game, &now.memory).is_none() {
                break Ok(());
            }
            let before = self.steps;
            match self.play(body) {
                Ok(()) if self.steps == before => {
                    break Err("nothing in this `repeat` takes a step".into());
                }
                Ok(()) => {}
                Err(Stop::Over(over)) if over == depth => break Ok(()),
                Err(stop) => break Err(stop),
            }
        };
        self.rounds.truncate(depth);
        done?;
        check.forget(&mut self.seats[seat].memory.heard);
        Ok(())
    }

    /// Whether a `repeat` is over after this step, or has gone on for too long.
    fn look_at_rounds(&mut self) -> Result<(), Stop> {
        for (depth, round) in self.rounds.iter_mut().enumerate() {
            let seat = &self.seats[round.seat];
            let Some(why) = round.check.fails(&seat.game, &seat.memory) else {
                return Err(Stop::Over(depth));
            };
            round.passed += 1;
            let lost = round.lost.step(&seat.game);
            if lost || round.passed >= round.most {
                let (passed, note) = (round.passed, round.lost.note());
                let why = format!("after {passed} steps {why}{note}");
                return Err(Stop::At(round.line, why));
            }
        }
        Ok(())
    }

    fn take_seat(&mut self, who: Option<&str>) -> Result<(), String> {
        let who = who.unwrap_or_default();
        let at = self.seats.iter().position(|seat| seat.name == who);
        self.at = at.ok_or_else(|| format!("`{who}` has left"))?;
        Ok(())
    }

    fn game(&self) -> &Game {
        &self.seats[self.at].game
    }

    fn game_mut(&mut self) -> &mut Game {
        &mut self.seats[self.at].game
    }

    fn join(&mut self, name: &str) -> Result<(), Stop> {
        let network = self.network.as_mut().ok_or("nobody can join here")?;
        let server = self.seats[0].game.server_address();
        let (server, key) = server.ok_or("nobody can join here")?;
        let mut doors = network.plug_in()?;
        let role = Role::Join(doors.join(server, Some(key), Some(name.to_owned()))?);
        self.sit_down(name, role, doors)?;
        let mut playing = 0;
        for _ in 0..JOIN_STEPS {
            self.step()?;
            let Some(game) = self.seats.last().map(|seat| &seat.game) else {
                break;
            };
            match game.connection() {
                // Their figure comes a little later. Some games have none.
                Connection::Playing if playing == FIGURE_STEPS || find(game, "me").is_some() => {
                    return Ok(());
                }
                Connection::Playing => playing += 1,
                Connection::Ended(why) => {
                    return Err(format!("`{name}` could not join: {why}").into());
                }
                _ => {}
            }
        }
        Err(format!("`{name}` is still joining after {JOIN_STEPS} steps").into())
    }

    fn sit_down(&mut self, name: &str, role: Role, doors: SimDoors) -> Result<(), String> {
        let (project, _) = self.source.open(false)?;
        let seat = Seat::new(name, project, role, Some(Box::new(doors)))?;
        self.seats.push(seat);
        Ok(())
    }

    fn leave(&mut self, name: &str) -> Result<(), Stop> {
        self.take_seat(Some(name))?;
        self.game_mut().leave();
        self.step()?;
        self.seats.remove(self.at);
        self.at = 0;
        Ok(())
    }

    /// A step for everybody.
    fn step(&mut self) -> Result<(), Stop> {
        self.steps += 1;
        for seat in &mut self.seats {
            seat.touched.clear();
            let who = match seat.name.as_str() {
                "" => String::new(),
                name => format!("{name}: "),
            };
            seat.game.frame(STEP).map_err(|e| format!("{who}{e}"))?;
            for (level, line) in seat.game.world_mut().take_log() {
                self.audience.hear(level, &format!("{who}{line}"));
            }
            if let Some(fault) = seat.game.take_faults().first() {
                return Err(format!("{who}{fault}").into());
            }
            for command in seat.game.take_sounds() {
                match command {
                    SoundCommand::Start(_, voice) => seat.memory.heard.insert(voice.sound),
                    SoundCommand::Music(music) => seat.memory.heard.insert(music.name),
                    _ => false,
                };
            }
        }
        self.look_at_rounds()
    }

    fn act(&mut self, act: &Act) -> Result<(), Stop> {
        match act {
            // `play` does the first one, and the second is only for reading.
            Act::Repeat(..) | Act::End => {}
            Act::Wait(count) => {
                for _ in 0..*count {
                    self.step()?;
                }
            }
            Act::Until(count, check) => {
                let mut lost = SinceLost::new(self.game());
                let mut passed = 0;
                while passed < *count {
                    let seat = &self.seats[self.at];
                    if check.fails(&seat.game, &seat.memory).is_none() {
                        break;
                    }
                    self.step()?;
                    passed += 1;
                    if lost.step(self.game()) {
                        break;
                    }
                }
                let note = lost.note();
                self.expect(check)
                    .map_err(|e| format!("after {passed} steps {e}{note}"))?;
            }
            Act::Expect(check) => self.expect(check)?,
            &Act::Hold(binding, value) => {
                self.finish(binding)?;
                self.control(binding, Some(value));
                self.seats[self.at].touched.push(binding);
            }
            &Act::LetGo(binding) => {
                self.finish(binding)?;
                self.control(binding, None);
                self.seats[self.at].touched.push(binding);
            }
            &Act::Tap(binding) => {
                self.finish(binding)?;
                self.control(binding, Some(1.0));
                let stepped = self.step();
                self.control(binding, None);
                if stepped.is_err() {
                    // The game has not seen yet that it was let go.
                    self.seats[self.at].touched.push(binding);
                }
                stepped?;
                self.step()?;
            }
            &Act::Look(dx, dy) => self.game_mut().event(&DesktopEvent::MouseMotion { dx, dy }),
            &Act::Point(x, y) => self.point(x, y),
            Act::Press(name) => {
                let [x, y] = self.wait_for(name)?;
                self.act(&Act::Click(x, y))?;
            }
            &Act::Click(x, y) => {
                self.point(x, y);
                self.step()?;
                let left = Binding {
                    control: Control::Mouse(MouseButton::Left),
                    reversed: false,
                };
                self.act(&Act::Tap(left))?;
            }
            Act::Type(text) => {
                for letter in text.chars() {
                    self.game_mut().event(&DesktopEvent::Char(letter));
                    self.step()?;
                }
            }
            Act::Go {
                name,
                to,
                by_camera,
            } => self.go(name, *to, *by_camera)?,
            Act::Aim(target) => self.aim(target)?,
            Act::Size(width, height) => {
                self.seats[self.at].resize((*width, *height));
                // Menus find their new places.
                self.step()?;
            }
            Act::Gamepad(model) => {
                self.seats[self.at].change_gamepad(*model);
                self.step()?;
            }
            Act::Listen => self.seats[self.at].memory.heard.clear(),
            Act::Quality(quality) => self.game_mut().set_quality(*quality),
            Act::Language(code) => {
                self.game_mut().set_language(Some(code))?;
                // Texts find their new places.
                self.step()?;
            }
            Act::Smoothing(way) => self.game_mut().set_smoothing(*way),
            Act::Fitted(fitted) => {
                self.seats[self.at].fitted = *fitted;
                self.add_up(false);
            }
            Act::GpuTime(ms) => {
                self.draw()?;
                let stage = self.seats[self.at].stage.as_mut();
                let stage = stage.ok_or("there is no picture to keep the time for")?;
                keep_to(stage.capture.renderer_mut(), *ms);
                stage.limited = ms.is_some();
            }
            Act::Serve => {}
            Act::Join(name) => self.join(name)?,
            Act::Computer(name) => {
                let network = self.network.as_mut().ok_or("there is no network")?;
                let doors = network.plug_in()?;
                self.sit_down(name, Role::Alone, doors)?;
            }
            Act::Leave(name) => self.leave(name)?,
            Act::Network(conditions) => {
                let network = self.network.as_ref();
                let network = network.ok_or("nobody joins here, so there is no network")?;
                network.net.set(*conditions);
            }
            Act::Picture(path) => self.picture(path, None)?,
            Act::Film(path, count) => self.film(path, *count)?,
            Act::NavigationPicture(path, size) => {
                self.picture(path, Some(size.as_deref()))?;
            }
            Act::Note(name, key) => self.note(name, key)?,
            Act::Show(name) => self.show(name),
            Act::Measure(count, what) => self.measure(*count, *what)?,
        }
        Ok(())
    }

    /// What was just done with a control has to be seen by the game before it is used again.
    fn finish(&mut self, binding: Binding) -> Result<(), Stop> {
        if binding.control.device() == Device::Gamepad && self.seats[self.at].gamepad.is_none() {
            return Err("there is no gamepad since `gamepad none`".into());
        }
        if self.seats[self.at].touched.contains(&binding) {
            self.step()?;
        }
        Ok(())
    }

    /// Where the part of a menu is that has this text or key. It may need some steps to appear.
    fn wait_for(&mut self, name: &str) -> Result<[i32; 2], Stop> {
        let named = |shown: &&Shown| shown.text == name || shown.key.as_deref() == Some(name);
        let mut left = PRESS_STEPS;
        loop {
            let mut all = self.game().world().screen().ui().shown();
            all.retain(|shown| shown.usable);
            if let Some(found) = all.iter().find(named) {
                return Ok(found.at.map(|at| at.round() as i32));
            }
            if left == 0 {
                let have = quoted(&all);
                return Err(format!("nothing to press is called `{name}`: {have}").into());
            }
            left -= 1;
            self.step()?;
        }
    }

    fn stick(&mut self, x: f32, y: f32) {
        for (axis, value) in [(GamepadAxis::LeftX, x), (GamepadAxis::LeftY, y)] {
            let binding = Binding {
                control: Control::PadAxis(axis),
                reversed: false,
            };
            self.control(binding, Some(value));
        }
    }

    /// Ends early when the level or the outcome changes.
    fn go(&mut self, name: &str, to: [f32; 2], by_camera: bool) -> Result<(), Stop> {
        let left = self.walk(name, to, by_camera);
        self.stick(0.0, 0.0);
        let left = left?;
        self.step()?;
        if left < ARRIVED {
            Ok(())
        } else {
            Err(format!("`{name}` did not get there, {left:.2} m are left").into())
        }
    }

    /// How far it is from there in the end. The stick stays as it is.
    fn walk(&mut self, name: &str, [x, z]: [f32; 2], by_camera: bool) -> Result<f32, Stop> {
        let level = self.game().level_name().to_owned();
        let outcome = self.game().outcome();
        let mut left = f32::INFINITY;
        for _ in 0..GO_STEPS {
            let world = self.game().world();
            let id = find(self.game(), name);
            let at = id.and_then(|id| world.transform(id));
            let at = at.ok_or_else(|| format!("there is no `{name}`"))?;
            let way = Vec3::new(x - at.translation.x, 0.0, z - at.translation.z);
            left = way.length();
            if left < ARRIVED {
                break;
            }
            let way = way * (1.0 / left);
            let ahead = match by_camera {
                true => {
                    let ahead = self.game().picture().view.forward;
                    let flat = Vec3::new(ahead.x, 0.0, ahead.z).try_normalize_scaled();
                    flat.ok_or("the camera looks straight down, so it has no way ahead")?
                }
                false => Vec3::new(0.0, 0.0, -1.0),
            };
            // To the right is where x goes when looking along -z.
            let right = Vec3::new(-ahead.z, 0.0, ahead.x);
            self.stick(way.dot(right), -way.dot(ahead));
            self.step()?;
            if self.game().level_name() != level || self.game().outcome() != outcome {
                left = 0.0;
                break;
            }
        }
        Ok(left)
    }

    /// Finds out by itself how far the camera turns for a pixel, and in which direction.
    fn aim(&mut self, target: &Target) -> Result<(), Stop> {
        let place = |game: &Game| -> Result<Vec3, String> {
            match target {
                Target::Place(at) => Ok(Vec3::from_array(*at)),
                Target::Entity(name, above) => {
                    let at = find(game, name).and_then(|id| game.world().transform(id));
                    let at = at.ok_or_else(|| format!("there is no `{name}`"))?;
                    Ok(at.translation + Vec3::Y * *above)
                }
            }
        };
        let angles = |game: &Game| -> Result<[f32; 2], String> {
            let at = place(game)?;
            let view = game.picture().view;
            let to = (at - view.eye).normalize();
            let turned = view.forward.x.atan2(-view.forward.z);
            let wanted = to.x.atan2(-to.z);
            let around = (wanted - turned + PI).rem_euclid(TAU) - PI;
            let up = to.y.clamp(-1.0, 1.0).asin() - view.forward.y.clamp(-1.0, 1.0).asin();
            Ok([around, up])
        };
        // Pixels for a radian: around to the right, and up.
        let mut gain = [300.0_f32, -300.0];
        let mut before = angles(self.game())?;
        let turned = |game: &Game| game.picture().view.forward;
        let between = |a: Vec3, b: Vec3| (a - b).length();
        let (mut most_turned, mut most_back) = (0.0_f32, 0.0_f32);
        for tries in 0..AIM_TRIES {
            if before.iter().all(|off| off.abs() < AIMED) {
                return Ok(());
            }
            // Not all at once, because the camera may follow with a delay.
            let moved: [f32; 2] = std::array::from_fn(|i| {
                let most = before[i].clamp(-0.5, 0.5);
                (most * gain[i]).clamp(-400.0, 400.0)
            });
            let from = turned(self.game());
            self.act(&Act::Look(moved[0], moved[1]))?;
            let mut furthest = 0.0_f32;
            for _ in 0..AIM_SETTLES {
                self.step()?;
                furthest = furthest.max(between(from, turned(self.game())));
            }
            let stays = between(from, turned(self.game()));
            most_turned = most_turned.max(furthest);
            // Only the last ones count, when the mouse is as good as it gets.
            if tries >= AIM_TRIES / 2 {
                most_back = most_back.max(furthest - stays);
            }
            let now = angles(self.game())?;
            for i in 0..2 {
                let turned = before[i] - now[i];
                if turned.abs() > 0.02 {
                    gain[i] = (moved[i] / turned).clamp(-5_000.0, 5_000.0);
                }
            }
            before = now;
        }
        let [around, up] = before.map(f32::to_degrees);
        // Now without the mouse.
        let from = turned(self.game());
        for _ in 0..AIM_SETTLES {
            self.step()?;
        }
        let by_itself = between(from, turned(self.game()));
        let why = if most_turned < AIMED {
            ". The mouse does not turn it: a menu may be open, or the game holds the camera"
        } else if by_itself.max(most_back) > AIMED {
            ". Something else turns it, too, such as help with aiming or a script. Let go of what \
             the game helps with before `aim`"
        } else {
            ""
        };
        Err(format!(
            "the camera did not get there, {around:.1} degrees around and {up:.1} up are left{why}"
        )
        .into())
    }

    fn note(&mut self, name: &str, key: &str) -> Result<(), String> {
        let game = self.game();
        let id = find(game, name).ok_or_else(|| format!("there is no `{name}`"))?;
        let now = value_of(game, id, key);
        let number = now.as_ref().and_then(|now| now.parse().ok());
        let number = number.ok_or_else(|| {
            let now = now.as_deref().unwrap_or("nothing");
            format!("{key} of `{name}` is {now}, and only numbers can be noted")
        })?;
        self.seats[self.at]
            .memory
            .notes
            .insert((name.to_owned(), key.to_owned()), number);
        Ok(())
    }

    fn expect(&mut self, check: &Check) -> Result<(), String> {
        let seat = &mut self.seats[self.at];
        let wrong = check.fails(&seat.game, &seat.memory);
        check.forget(&mut seat.memory.heard);
        wrong.map_or(Ok(()), Err)
    }

    fn point(&mut self, x: i32, y: i32) {
        self.seats[self.at].pointer = (x, y);
        self.game_mut().event(&DesktopEvent::MouseMove {
            x,
            y,
            lbutton: false,
            rbutton: false,
            mbutton: false,
            shift: false,
            t0_us: 0,
        });
    }

    /// Presses or moves a control, or lets it go.
    fn control(&mut self, binding: Binding, value: Option<f32>) {
        let down = value.is_some();
        let pointer = self.seats[self.at].pointer;
        // `finish` has seen to it that there is one.
        let gamepad = self.seats[self.at].gamepad.unwrap_or_default();
        let signed = value.unwrap_or(0.0) * if binding.reversed { -1.0 } else { 1.0 };
        let event = match binding.control {
            Control::Key(vk) if down => DesktopEvent::KeyDown {
                vk,
                is_repeat: false,
                ctrl: false,
                shift: false,
                t0_us: 0,
            },
            Control::Key(vk) => DesktopEvent::KeyUp { vk },
            Control::Mouse(button) => DesktopEvent::MouseButton {
                button,
                down,
                x: pointer.0,
                y: pointer.1,
                shift: false,
                t0_us: 0,
            },
            Control::Pad(button) => DesktopEvent::GamepadButton {
                gamepad,
                button,
                down,
                t0_us: 0,
            },
            Control::PadAxis(axis) => DesktopEvent::GamepadAxis {
                gamepad,
                axis,
                value: (signed * f32::from(i16::MAX)) as i16,
                normalized: signed,
                t0_us: 0,
            },
            Control::Wheel if down => DesktopEvent::MouseWheel {
                delta: (signed * WHEEL_NOTCH) as i16,
            },
            Control::MouseX if down => DesktopEvent::MouseMotion {
                dx: signed * 100.0,
                dy: 0.0,
            },
            Control::MouseY if down => DesktopEvent::MouseMotion {
                dx: 0.0,
                dy: signed * 100.0,
            },
            Control::Wheel | Control::MouseX | Control::MouseY => return,
        };
        self.game_mut().event(&event);
    }

    fn say(&mut self, line: String) {
        self.audience.hear(LogLevel::Info, &line);
    }

    fn show(&mut self, name: &str) {
        let count = find_all(self.game(), name).len();
        if count < 2 {
            return self.say(self.describe(name));
        }
        for number in 1..=count {
            self.say(self.describe(&format!("{name}#{number}")));
        }
    }

    fn describe(&self, name: &str) -> String {
        let world = self.game().world();
        let Some(id) = find(self.game(), name) else {
            return format!("there is no `{name}`");
        };
        let mut out = format!("`{name}` (entity {id})");
        if let Some(at) = world.transform(id) {
            let [x, y, z] = at.translation.to_array();
            let _ = write!(out, " at {x:.3} {y:.3} {z:.3}");
        }
        if let Some(velocity) = world.velocity(id) {
            let [x, y, z] = velocity.to_array();
            let _ = write!(out, ", moving {x:.2} {y:.2} {z:.2}");
        }
        if let Some(broken) = game_script::BreakHost::broken(world, id) {
            let _ = write!(out, ", broken {broken:.2}");
        }
        if let Some(entity) = world.entities().get(id) {
            for key in entity.properties.keys() {
                let value = value_of(self.game(), id, key).unwrap_or_default();
                let _ = write!(out, "\n  {key} = {value}");
            }
        }
        out
    }

    /// With `navigation`, the walking surface of that size is drawn over what is seen.
    fn picture(&mut self, path: &Path, navigation: Option<Option<&str>>) -> Result<(), String> {
        let drawing = match navigation {
            Some(size) => {
                let world = self.game().world();
                let size = world.navigation_size(size)?;
                let drawing = world.navigation_drawing(size);
                Some(drawing.ok_or("this level has no walking surface to show (yet)")?)
            }
            None => None,
        };
        let mut image = None;
        let fitted = self.seats[self.at].fitted;
        for _ in 0..if fitted { ADD_UP } else { WARM_UP } {
            image = Some(self.draw()?);
        }
        if let Some(mut image) = image {
            if let Some(drawing) = &drawing {
                let view = self.game().picture().view;
                let (width, height) = (image.width, image.height);
                nav_picture::draw(&mut image.rgba, width, height, view, drawing);
            }
            self.save(path, image)?;
        }
        Ok(())
    }

    fn save(&mut self, path: &Path, mut image: CapturedImage) -> Result<(), String> {
        for pixel in image.rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        let data = mediaio::export_rgba_png_bytes(image.width, image.height, &image.rgba)?;
        self.audience.see(path, data)?;
        self.pictures += 1;
        Ok(())
    }

    /// Plays so many steps with a picture of each, as in a window, and keeps the last.
    fn film(&mut self, path: &Path, count: u32) -> Result<(), Stop> {
        for _ in 0..WARM_UP {
            self.draw()?;
        }
        self.add_up(true);
        let mut last = self.play_drawn(count)?;
        self.add_up(false);
        // Those that somebody would see a moment later.
        let since = Instant::now();
        while self.waits_for_pictures() && since.elapsed() < Duration::from_secs(10) {
            last = self.draw()?;
        }
        self.save(path, last)?;
        Ok(())
    }

    fn play_drawn(&mut self, count: u32) -> Result<CapturedImage, Stop> {
        for _ in 1..count {
            self.step()?;
            self.draw_unread()?;
        }
        self.step()?;
        Ok(self.draw()?)
    }

    fn waits_for_pictures(&self) -> bool {
        let seat = &self.seats[self.at];
        let better = |stage: &Stage| stage.capture.renderer().has_better_pictures();
        seat.fitted && seat.stage.as_ref().is_some_and(better)
    }

    /// Whether the pictures from now on are one after the other, as in a window. Otherwise each stands
    /// alone, so that it does not matter what was drawn before.
    fn add_up(&mut self, add: bool) {
        let seat = &mut self.seats[self.at];
        if let Some(stage) = &mut seat.stage {
            stage
                .capture
                .renderer_mut()
                .set_stills(!add && !seat.fitted);
        }
    }

    fn draw(&mut self) -> Result<CapturedImage, String> {
        let wrong = |e: gpu::GpuError| format!("the picture: {e}");
        let start = Instant::now();
        let seconds = self.steps as f32 * STEP as f32;
        let seat = &mut self.seats[self.at];
        let stage = match &mut seat.stage {
            Some(stage) => stage,
            empty => {
                // As a window on this computer would draw it.
                let ctx = gpu::shared_context().map_err(wrong)?;
                let detail = Detail::suited_to(&ctx);
                let mut capture = SceneCapture::with_context(ctx, detail).map_err(wrong)?;
                capture.renderer_mut().set_stills(!seat.fitted);
                empty.insert(Stage {
                    capture,
                    show: Show::default(),
                    overlay: Overlay::default(),
                    limited: false,
                })
            }
        };
        let (width, height) = seat.size;
        let game = &seat.game;
        let ctx = stage.capture.renderer().context().clone();
        let format = stage.capture.format();
        stage.show.sync(game, stage.capture.renderer_mut())?;
        let (capture, overlay) = (&mut stage.capture, &mut stage.overlay);
        let drawn = stage.show.frame(&game.picture(), seconds, |frame| {
            capture.capture_with(frame, width, height, |image, size| {
                overlay.draw(game, &ctx, format, image, size)
            })
        });
        let notes = stage.show.take_notes().into_iter();
        for note in notes.chain(stage.overlay.take_notes()) {
            self.audience.hear(LogLevel::Warning, &note);
        }
        let drawn = drawn.map_err(wrong)?;
        if self.took[1].is_zero() {
            self.took[1] = start.elapsed();
        }
        Ok(drawn)
    }

    /// Draws without menus and without waiting for the pixels, so that the GPU is as busy as in a
    /// window. Otherwise it saves power and says that everything takes three times as long.
    /// Says how many milliseconds it took to prepare, too.
    fn draw_unread(&mut self) -> Result<(Option<GpuTimes>, f64), String> {
        let seconds = self.steps as f32 * STEP as f32;
        let seat = &mut self.seats[self.at];
        let Some(stage) = &mut seat.stage else {
            return Ok((None, 0.0));
        };
        let start = Instant::now();
        let (width, height) = seat.size;
        stage.show.sync(&seat.game, stage.capture.renderer_mut())?;
        let capture = &mut stage.capture;
        let picture = seat.game.picture();
        let drawn = stage.show.frame(&picture, seconds, |frame| {
            capture.draw(frame, width, height)
        });
        drawn.map_err(|e| format!("the picture: {e}"))?;
        let prepared = start.elapsed().as_secs_f64() * 1e3;
        gpu::wait_idle(&capture.renderer().context().device);
        profiler::frame();
        Ok((capture.renderer_mut().take_gpu_times(), prepared))
    }

    fn measure(&mut self, count: u32, what: What) -> Result<(), Stop> {
        let (plays, drawn) = (what != What::Pictures, what != What::Steps);
        let (mut pictures, mut prepared) = (Vec::new(), Vec::new());
        if drawn {
            // Loading is not what a player sees over and over.
            for _ in 0..WARM_UP {
                self.draw()?;
            }
        }
        self.add_up(drawn);
        if drawn {
            // Pictures that add up have shaders of their own, which are made with the first of them.
            self.draw_unread()?;
        }
        let limited = |seat: &Seat| seat.stage.as_ref().is_some_and(|s| s.limited);
        if drawn && limited(&self.seats[self.at]) {
            for _ in 0..FITTING {
                self.draw_unread()?;
            }
        }
        profiler::begin();
        self.game_mut().count_costs(true);
        let from = self.steps;
        let mut play = || -> Result<(), Stop> {
            for _ in 0..count {
                if plays {
                    self.step()?;
                }
                if drawn {
                    let (times, ms) = self.draw_unread()?;
                    pictures.extend(times);
                    prepared.push(ms);
                }
            }
            Ok(())
        };
        let played = play();
        let summed = profiler::summed(count as usize);
        let report = self.game_mut().take_costs();
        self.game_mut().count_costs(false);
        self.add_up(false);
        // A `repeat` around it may be over in the middle, and goes on with what comes after it.
        played?;
        if plays {
            self.say(format!(
                "measured from step {} of the rehearsal on",
                from + 1
            ));
            self.say(report.to_string());
        }
        if let Some(text) = summed {
            self.say(text);
        }
        let seat = &self.seats[self.at];
        let Some(stage) = seat.stage.as_ref().filter(|_| drawn) else {
            return Ok(());
        };
        let middle = |of: &dyn Fn(&GpuTimes) -> f64| {
            let mut all: Vec<f64> = pictures.iter().map(of).collect();
            all.sort_by(f64::total_cmp);
            let at = |share: f64| all.get(((all.len() as f64 - 1.0) * share) as usize);
            [at(0.5), at(0.95)].map(|ms| ms.copied().unwrap_or(f64::NAN))
        };
        let (width, height) = seat.size;
        let stats = stage.capture.renderer().stats();
        let [median, most] = middle(&|t| t.total_ms);
        let mut lines = Vec::new();
        lines.push(format!(
            "{} pictures of {width} x {height}: the GPU took {median:.2} ms, 95 % below {most:.2} ms",
            pictures.len()
        ));
        prepared.sort_by(f64::total_cmp);
        let at = |share: f64| prepared[((prepared.len() as f64 - 1.0) * share) as usize];
        lines.push(format!(
            "  {:.2} ms to prepare one on the processor, 95 % below {:.2} ms, longest {:.2} ms",
            at(0.5),
            at(0.95),
            at(1.0)
        ));
        let [level, first] = self.took.map(|took| took.as_secs_f64());
        lines.push(format!(
            "  {:.2} s to the first one: {level:.2} s for the level, {first:.2} s for the picture",
            level + first
        ));
        if let Some(bytes) = stage.capture.renderer().context().memory() {
            lines.push(format!(
                "  {:.0} MB on the graphics card",
                bytes as f64 / 1e6
            ));
            let fitted = stage.capture.renderer().fitted_bytes();
            if fitted > 0 {
                lines.push(format!(
                    "  {:.0} MB of it pictures of models",
                    fitted as f64 / 1e6
                ));
            }
        }
        let scale = stage.capture.renderer().scale();
        if scale < 1.0 {
            let [width, height] = [width, height].map(|v| (v as f32 * scale).round());
            lines.push(format!(
                "  drawn with {width} x {height} pixels to fit the time"
            ));
        }
        for (i, name) in GpuTimes::PARTS.iter().enumerate() {
            let [ms, _] = middle(&|t| t.part_ms[i]);
            if ms > 0.0 {
                lines.push(format!("  {ms:6.3} ms  {name}"));
            }
        }
        lines.push(format!(
            "  {} triangles, {} draws",
            stats.triangles, stats.draws
        ));
        for line in lines {
            self.say(line);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_can_say_who_does_it() {
        let text = "repeat 9 until won\nwait 1\nrepeat 5 until lost\ntap w\nend\nend\nwait 2";
        let acts = read(text).unwrap();
        assert_eq!(acts.len(), 2);
        let Act::Repeat(9, Check::Won, lines) = &acts[0].2 else {
            panic!("{:?}", acts[0]);
        };
        assert!(matches!(&lines[1].2, Act::Repeat(5, Check::Lost, lines) if lines[0].0 == 4));
        let acts = read("serve\njoin \"Bo B\"\nBo B: hold w\nleave \"Bo B\"").unwrap();
        assert_eq!(acts[2].1.as_deref(), Some("Bo B"));
        assert!(matches!(acts[2].2, Act::Hold(..)));
        for (text, part) in [
            ("wait 1\nserve", "line 2: `serve` has to be the first"),
            ("join Bo\njoin Bo", "line 2: there was a `Bo` before"),
            ("leave Bo", "line 1: no `Bo` has joined"),
            ("computer Bo\njoin Bo", "line 2: there was a `Bo` before"),
            ("Bo: hold w", "line 1: `Bo:` is not an instruction"),
            ("network fog=3", "line 1: there is no `fog`"),
            ("end", "line 1: there is no `repeat` to end"),
            (
                "wait 1\nrepeat 9 until won\nrepeat 9 until won\nend",
                "line 2: this `repeat` has no `end`",
            ),
            (
                "repeat 9 until won\njoin Bo\nend",
                "line 2: `join` cannot be in a `repeat`",
            ),
            (
                "repeat 9 won\nend",
                "line 1: expected repeat STEPS until CHECK",
            ),
        ] {
            let error = read(text).unwrap_err();
            assert!(error.contains(part), "{error}");
        }
    }

    #[test]
    fn instructions_are_read_and_wrong_ones_are_named() {
        let text = "# A remark\n\nwait 60\nhold w\nhold pad:left_x -0.5\nlet go w   # stop\n\
                    tap mouse:wheel\nlook 30 -4\npicture \"out/my picture.png\"\n\
                    until 90 there \"Big Door\"\nexpect Door open = true\nexpect Door x < 2.5\n\
                    picture a.png navigation\npicture b.png navigation \"big ones\"\n\
                    picture c.png after 30\nsmoothing samples\nsmoothing normal\n";
        let acts = read(text).unwrap();
        assert_eq!(acts.len(), 15);
        assert_eq!(acts[12].2, Act::Film("c.png".into(), 30));
        assert_eq!(acts[13].2, Act::Smoothing(Some(Smoothing::Samples)));
        assert_eq!(acts[14].2, Act::Smoothing(None));
        assert_eq!(acts[10].2, Act::NavigationPicture("a.png".into(), None));
        let big = Some("big ones".to_owned());
        assert_eq!(acts[11].2, Act::NavigationPicture("b.png".into(), big));
        assert_eq!(acts[0], (3, None, Act::Wait(60)));
        assert_eq!(acts[6].2, Act::Picture("out/my picture.png".into()));
        let either = read("until 9 won or gone \"Big Door\"").unwrap();
        let gone = Check::Gone("Big Door".to_owned());
        let any = Check::Any(vec![Check::Won, gone]);
        assert_eq!(either[0].2, Act::Until(9, any));
        let there = Check::There("Big Door".to_owned());
        assert_eq!(acts[7].2, Act::Until(90, there));
        for (line, part) in [
            ("jump", "not an instruction"),
            ("wait long", "not a number"),
            ("wait 9999999", "an hour"),
            ("hold hyper", "no control `hyper`"),
            ("hold mouse:x", "cannot be held"),
            ("hold pad:left_x 3", "-1 to 1"),
            (
                "gamepad sega",
                "no gamepad `sega`, only xbox, xbox360, playstation",
            ),
            ("expect", "expected won"),
            ("expect Door x ~ 3", "not one of"),
            ("expect Door x > wide", "not a number"),
            ("expect Door x > noted * 3", "`noted + 5`"),
            ("note Door", "lacks words"),
            ("size 1 1", "from 16"),
            ("press", "lacks words"),
            ("expect won or", "expected won"),
            ("aim Door high", "not a number"),
            ("gpu-time soon", "unlimited"),
            ("smoothing much", "samples or temporal"),
            ("go Me 1 2 by foot", "by camera"),
            ("show \"Door", "not closed"),
        ] {
            let error = read(&format!("wait 1\n{line}")).unwrap_err();
            assert!(
                error.starts_with("line 2: ") && error.contains(part),
                "{error}"
            );
        }
    }
}
