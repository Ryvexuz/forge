//! Plays a level by a list of instructions, without a window: `broadsword-game --rehearse FILE`.
//!
//! It shows whoever makes a game, a person or a program, what the game does, and tests it again
//! after every change. `docs/WORLD.md` lists the instructions.

use std::f32::consts::{PI, TAU};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use foundation::vec::Vec3;
use game_script::{EntityId, GameHost as _, ScriptValue};
use gpu::scene::SceneCapture;
use window_input::desktop::DesktopEvent;
use window_input::events::{GamepadAxis, MouseButton};

use super::game::{Game, GameOptions, Outcome};
use super::input::{Binding, Control, WHEEL_NOTCH};
use super::overlay::Overlay;
use super::run::{Source, print_log};
use super::show::Show;
use super::sound::SoundCommand;
use super::state::STEP;

/// Images drawn before one that is kept, for what builds up over several.
const WARM_UP: usize = 4;
/// Steps that a single instruction may take, which is an hour.
const MOST_STEPS: u32 = 216_000;
/// How long somebody may take to go somewhere, and how near that is, in metres.
const GO_STEPS: u32 = 1_800;
const ARRIVED: f32 = 0.15;
/// Movements of the mouse to turn the camera, the steps after each, and the angle that is enough.
const AIM_TRIES: u32 = 40;
const AIM_SETTLES: u32 = 4;
const AIMED: f32 = 0.01;

/// One line of a rehearsal.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Wait(u32),
    /// Until a check is true, for this many steps at most.
    Until(u32, Check),
    Expect(Check),
    Hold(Binding, f32),
    LetGo(Binding),
    Tap(Binding),
    /// The mouse while the window holds it.
    Look(f32, f32),
    Point(i32, i32),
    Click(i32, i32),
    Type(String),
    /// Walks an entity to a place on the ground with the left stick. The stick goes along the axes
    /// of the world, or of the camera.
    Go {
        name: String,
        to: [f32; 2],
        by_camera: bool,
    },
    /// Turns the camera towards a place with the mouse.
    Aim([f32; 3]),
    Size(u32, u32),
    Picture(PathBuf),
    Show(String),
    /// Steps whose cost is printed.
    Measure(u32),
}

#[derive(Clone, Debug, PartialEq)]
enum Check {
    Won,
    Lost,
    Playing,
    Level(String),
    There(String),
    Gone(String),
    /// A property of an entity and how it should compare with a value.
    Property(String, String, Relation, String),
    Heard(String),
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

impl Check {
    fn parse(words: &[&str]) -> Result<Self, String> {
        Ok(match words {
            ["won"] => Self::Won,
            ["lost"] => Self::Lost,
            ["playing"] => Self::Playing,
            ["level", name] => Self::Level((*name).to_owned()),
            ["there", name] => Self::There((*name).to_owned()),
            ["gone", name] => Self::Gone((*name).to_owned()),
            ["heard", sound] => Self::Heard((*sound).to_owned()),
            [name, key, relation, value] => {
                let relation = match *relation {
                    "=" => Relation::Is,
                    "!=" => Relation::IsNot,
                    ">" => Relation::Above,
                    "<" => Relation::Below,
                    other => return Err(format!("`{other}` is not one of = != > <")),
                };
                if matches!(relation, Relation::Above | Relation::Below) {
                    number::<f64>(value)?;
                }
                let own = |text: &str| text.to_owned();
                Self::Property(own(name), own(key), relation, own(value))
            }
            _ => {
                return Err(
                    "expected won, lost, playing, level NAME, there NAME, gone NAME, heard SOUND \
                     or NAME KEY = VALUE"
                        .to_owned(),
                );
            }
        })
    }

    /// Why it is not true.
    fn fails(&self, game: &Game, heard: &[String]) -> Option<String> {
        let world = game.world();
        let outcome = |right: bool| (!right).then(|| format!("it is {:?}", game.outcome()));
        match self {
            Self::Won => outcome(matches!(game.outcome(), Outcome::Won(_))),
            Self::Lost => outcome(matches!(game.outcome(), Outcome::Lost(_))),
            Self::Playing => outcome(game.outcome() == Outcome::Playing),
            Self::Level(name) => {
                let now = game.level_name();
                (now != name).then(|| format!("the level is `{now}`"))
            }
            Self::There(name) => {
                let found = world.find_by_name(name);
                found.is_none().then(|| format!("there is no `{name}`"))
            }
            Self::Gone(name) => {
                let found = world.find_by_name(name);
                found.is_some().then(|| format!("`{name}` is there"))
            }
            Self::Heard(sound) => {
                let found = heard.contains(sound);
                (!found).then(|| format!("no `{sound}` since the last time, only {heard:?}"))
            }
            Self::Property(name, key, relation, value) => {
                let Some(id) = world.find_by_name(name) else {
                    return Some(format!("there is no `{name}`"));
                };
                let now = value_of(game, id, key);
                let says = |text: Option<&String>| text.is_some_and(|text| text == value);
                let far = |above: bool| {
                    let limit: f64 = value.parse().unwrap_or(f64::NAN);
                    let now = now.as_ref().and_then(|text| text.parse::<f64>().ok());
                    now.is_some_and(|now| if above { now > limit } else { now < limit })
                };
                let right = match relation {
                    Relation::Is => says(now.as_ref()),
                    Relation::IsNot => !says(now.as_ref()),
                    Relation::Above => far(true),
                    Relation::Below => far(false),
                };
                let now = now.unwrap_or_else(|| "nothing".to_owned());
                (!right).then(|| format!("{key} of `{name}` is {now}"))
            }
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
            ["aim", x, y, z] => Self::Aim([number(x)?, number(y)?, number(z)?]),
            ["type", text] => Self::Type(text.to_owned()),
            ["size", width, height] => {
                let (width, height) = (number(width)?, number(height)?);
                if !(16..=7680).contains(&width) || !(16..=4320).contains(&height) {
                    return Err("pictures are from 16 to 7680 wide and 16 to 4320 high".to_owned());
                }
                Self::Size(width, height)
            }
            ["picture", path] => Self::Picture(path.into()),
            ["show", name] => Self::Show(name.to_owned()),
            ["measure", count] => Self::Measure(steps(count)?.max(1)),
            [first, ..] => return Err(format!("`{first}` is not an instruction, or lacks words")),
        }))
    }
}

/// A control that can be held.
fn held(name: &str) -> Result<Binding, String> {
    let binding = Binding::parse(name)?;
    if binding.control.is_movement() {
        return Err(format!("`{name}` cannot be held; use look or tap"));
    }
    Ok(binding)
}

fn read(text: &str) -> Result<Vec<(usize, Act)>, String> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let act = Act::parse(line).map_err(|e| format!("line {}: {e}", index + 1))?;
        out.extend(act.map(|act| (index + 1, act)));
    }
    Ok(out)
}

struct Stage {
    capture: SceneCapture,
    show: Show,
    overlay: Overlay,
}

struct Rehearsal {
    game: Game,
    size: (u32, u32),
    steps: u64,
    pictures: usize,
    /// Sounds since the last check that asked for one.
    heard: Vec<String>,
    pointer: (i32, i32),
    /// Opened for the first picture, so that rehearsals without any need no GPU.
    stage: Option<Stage>,
}

/// Plays the instructions of a file. A script error and an expectation that is not met end it.
/// Nothing is saved.
pub fn rehearse(source: Source<'_>, instructions: &Path) -> Result<Rehearsed, String> {
    let name = instructions.display();
    let text = std::fs::read_to_string(instructions).map_err(|e| format!("{name}: {e}"))?;
    let acts = read(&text).map_err(|e| format!("{name}: {e}"))?;
    let (project, _) = source.open(true)?;
    let game = Game::new(project, GameOptions::default())?;
    let mut rehearsal = Rehearsal {
        game,
        size: (1280, 720),
        steps: 0,
        pictures: 0,
        heard: Vec::new(),
        pointer: (0, 0),
        stage: None,
    };
    rehearsal.resize((1280, 720));
    for (line, act) in acts {
        let done = rehearsal.act(act);
        done.map_err(|e| format!("{name}: line {line}, step {}: {e}", rehearsal.steps))?;
    }
    Ok(Rehearsed {
        level: rehearsal.game.level_name().to_owned(),
        steps: rehearsal.steps,
        pictures: rehearsal.pictures,
        outcome: rehearsal.game.outcome(),
        checksum: rehearsal.game.checksum(),
    })
}

impl Rehearsal {
    fn resize(&mut self, size: (u32, u32)) {
        self.size = size;
        self.game.set_window(size.0 as usize, size.1 as usize);
    }

    fn step(&mut self) -> Result<(), String> {
        self.game.frame(STEP)?;
        self.steps += 1;
        print_log(&mut self.game);
        if let Some(fault) = self.game.take_faults().first() {
            return Err(fault.to_string());
        }
        for command in self.game.take_sounds() {
            if let SoundCommand::Start(_, voice) = command {
                self.heard.push(voice.sound);
            }
        }
        Ok(())
    }

    fn act(&mut self, act: Act) -> Result<(), String> {
        match act {
            Act::Wait(count) => {
                for _ in 0..count {
                    self.step()?;
                }
            }
            Act::Until(count, check) => {
                for _ in 0..count {
                    if check.fails(&self.game, &self.heard).is_none() {
                        break;
                    }
                    self.step()?;
                }
                self.expect(&check)
                    .map_err(|e| format!("after {count} steps {e}"))?;
            }
            Act::Expect(check) => self.expect(&check)?,
            Act::Hold(binding, value) => self.control(binding, Some(value)),
            Act::LetGo(binding) => self.control(binding, None),
            Act::Tap(binding) => {
                self.control(binding, Some(1.0));
                self.step()?;
                self.control(binding, None);
                self.step()?;
            }
            Act::Look(dx, dy) => self.game.event(&DesktopEvent::MouseMotion { dx, dy }),
            Act::Point(x, y) => self.point(x, y),
            Act::Click(x, y) => {
                self.point(x, y);
                self.step()?;
                let left = Binding {
                    control: Control::Mouse(MouseButton::Left),
                    reversed: false,
                };
                self.act(Act::Tap(left))?;
            }
            Act::Type(text) => {
                for letter in text.chars() {
                    self.game.event(&DesktopEvent::Char(letter));
                    self.step()?;
                }
            }
            Act::Go {
                name,
                to,
                by_camera,
            } => self.go(&name, to, by_camera)?,
            Act::Aim(at) => self.aim(Vec3::from_array(at))?,
            Act::Size(width, height) => self.resize((width, height)),
            Act::Picture(path) => self.picture(&path)?,
            Act::Show(name) => println!("{}", self.describe(&name)),
            Act::Measure(count) => {
                let mut times = Vec::new();
                for _ in 0..count {
                    let start = Instant::now();
                    self.step()?;
                    times.push(start.elapsed().as_secs_f64() * 1e3);
                }
                times.sort_by(f64::total_cmp);
                let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
                println!(
                    "{count} steps: median {:.2} ms, 95 % below {:.2} ms, longest {:.2} ms",
                    at(0.5),
                    at(0.95),
                    at(1.0)
                );
            }
        }
        Ok(())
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
    fn go(&mut self, name: &str, [x, z]: [f32; 2], by_camera: bool) -> Result<(), String> {
        let level = self.game.level_name().to_owned();
        let outcome = self.game.outcome();
        let mut left = f32::INFINITY;
        for _ in 0..GO_STEPS {
            let world = self.game.world();
            let id = world.find_by_name(name);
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
                    let ahead = self.game.picture().view.forward;
                    let flat = Vec3::new(ahead.x, 0.0, ahead.z).try_normalize_scaled();
                    flat.ok_or("the camera looks straight down, so it has no way ahead")?
                }
                false => Vec3::new(0.0, 0.0, -1.0),
            };
            // To the right is where x goes when looking along -z.
            let right = Vec3::new(-ahead.z, 0.0, ahead.x);
            self.stick(way.dot(right), -way.dot(ahead));
            self.step()?;
            if self.game.level_name() != level || self.game.outcome() != outcome {
                left = 0.0;
                break;
            }
        }
        self.stick(0.0, 0.0);
        self.step()?;
        if left < ARRIVED {
            Ok(())
        } else {
            Err(format!("`{name}` did not get there, {left:.2} m are left"))
        }
    }

    /// Finds out by itself how far the camera turns for a pixel, and in which direction.
    fn aim(&mut self, at: Vec3) -> Result<(), String> {
        let angles = |game: &Game| {
            let view = game.picture().view;
            let to = (at - view.eye).normalize();
            let turned = view.forward.x.atan2(-view.forward.z);
            let wanted = to.x.atan2(-to.z);
            let around = (wanted - turned + PI).rem_euclid(TAU) - PI;
            let up = to.y.clamp(-1.0, 1.0).asin() - view.forward.y.clamp(-1.0, 1.0).asin();
            [around, up]
        };
        // Pixels for a radian: around to the right, and up.
        let mut gain = [300.0_f32, -300.0];
        let mut before = angles(&self.game);
        for _ in 0..AIM_TRIES {
            if before.iter().all(|off| off.abs() < AIMED) {
                return Ok(());
            }
            // Not all at once, because the camera may follow with a delay.
            let moved: [f32; 2] = std::array::from_fn(|i| {
                let most = before[i].clamp(-0.5, 0.5);
                (most * gain[i]).clamp(-400.0, 400.0)
            });
            self.act(Act::Look(moved[0], moved[1]))?;
            for _ in 0..AIM_SETTLES {
                self.step()?;
            }
            let now = angles(&self.game);
            for i in 0..2 {
                let turned = before[i] - now[i];
                if turned.abs() > 0.02 {
                    gain[i] = (moved[i] / turned).clamp(-5_000.0, 5_000.0);
                }
            }
            before = now;
        }
        let [around, up] = before.map(f32::to_degrees);
        Err(format!(
            "the camera did not get there, {around:.1} degrees around and {up:.1} up are left"
        ))
    }

    fn expect(&mut self, check: &Check) -> Result<(), String> {
        let wrong = check.fails(&self.game, &self.heard);
        if matches!(check, Check::Heard(_)) {
            self.heard.clear();
        }
        wrong.map_or(Ok(()), Err)
    }

    fn point(&mut self, x: i32, y: i32) {
        self.pointer = (x, y);
        self.game.event(&DesktopEvent::MouseMove {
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
                x: self.pointer.0,
                y: self.pointer.1,
                shift: false,
                t0_us: 0,
            },
            Control::Pad(button) => DesktopEvent::GamepadButton {
                gamepad: 0,
                button,
                down,
                t0_us: 0,
            },
            Control::PadAxis(axis) => DesktopEvent::GamepadAxis {
                gamepad: 0,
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
        self.game.event(&event);
    }

    fn describe(&self, name: &str) -> String {
        let world = self.game.world();
        let Some(id) = world.find_by_name(name) else {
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
                let value = value_of(&self.game, id, key).unwrap_or_default();
                let _ = write!(out, "\n  {key} = {value}");
            }
        }
        out
    }

    fn picture(&mut self, path: &Path) -> Result<(), String> {
        let wrong = |e: gpu::GpuError| format!("the picture: {e}");
        if self.stage.is_none() {
            self.stage = Some(Stage {
                capture: SceneCapture::new().map_err(wrong)?,
                show: Show::default(),
                overlay: Overlay::default(),
            });
        }
        let Some(stage) = &mut self.stage else {
            return Ok(());
        };
        let (width, height) = self.size;
        let seconds = self.steps as f32 * STEP as f32;
        let ctx = stage.capture.renderer().context().clone();
        let format = stage.capture.format();
        let picture = self.game.picture();
        let mut image = None;
        for _ in 0..WARM_UP {
            stage.show.sync(&self.game, stage.capture.renderer_mut())?;
            let (capture, overlay) = (&mut stage.capture, &mut stage.overlay);
            let game = &self.game;
            let drawn = stage.show.frame(&picture, seconds, |frame| {
                capture.capture_with(frame, width, height, |image, size| {
                    overlay.draw(game, &ctx, format, image, size)
                })
            });
            image = Some(drawn.map_err(wrong)?);
        }
        let notes = stage.show.take_notes().into_iter();
        for note in notes.chain(stage.overlay.take_notes()) {
            eprintln!("warning: {note}");
        }
        if let Some(image) = image {
            let mut rgba = image.rgba;
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
            let data = mediaio::export_rgba_png_bytes(width, height, &rgba)?;
            if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(folder)
                    .map_err(|e| format!("{}: {e}", folder.display()))?;
            }
            std::fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))?;
            self.pictures += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_are_read_and_wrong_ones_are_named() {
        let text = "# A remark\n\nwait 60\nhold w\nhold pad:left_x -0.5\nlet go w   # stop\n\
                    tap mouse:wheel\nlook 30 -4\npicture \"out/my picture.png\"\n\
                    until 90 there \"Big Door\"\nexpect Door open = true\nexpect Door x < 2.5\n";
        let acts = read(text).unwrap();
        assert_eq!(acts.len(), 10);
        assert_eq!(acts[0], (3, Act::Wait(60)));
        assert_eq!(acts[6].1, Act::Picture("out/my picture.png".into()));
        let there = Check::There("Big Door".to_owned());
        assert_eq!(acts[7].1, Act::Until(90, there));
        for (line, part) in [
            ("jump", "not an instruction"),
            ("wait long", "not a number"),
            ("wait 9999999", "an hour"),
            ("hold hyper", "no control `hyper`"),
            ("hold mouse:x", "cannot be held"),
            ("hold pad:left_x 3", "-1 to 1"),
            ("expect", "expected won"),
            ("expect Door x ~ 3", "not one of"),
            ("expect Door x > wide", "not a number"),
            ("size 1 1", "from 16"),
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
