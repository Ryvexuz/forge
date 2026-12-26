//! The messages between a server and its players.
//!
//! Reliable ones set up the game and carry what must not get lost. Commands of players and
//! snapshots of the server go out all the time and replace each other.

use std::collections::BTreeMap;
use std::rc::Rc;

use foundation::quat::Quat;
use game_net::{BitReader, BitWriter, OutOfBits};
use game_script::{
    Blow, Call, EffectRequest, EntityId, MusicRequest, MusicSync, PlayerId, Push, ScriptValue,
    SoundRequest, StingerRequest,
};

use super::super::bank::MAX_PARAMS;
use live_link::level_document::{Clearing, MAX_CLEARING};

use super::super::decals::Stuck;
use super::state::{
    Read, Step, finite, read_id, read_step, read_value, read_vec, write_id, write_value, write_vec,
};

/// Both sides have to be built from the same version of all this.
pub const VERSION: u32 = 27;

pub const MAX_NAME: usize = 32;
/// Commands in one packet, a third of a second.
pub const MAX_COMMANDS: usize = 20;
/// Commands and calls count actions, not more than this.
const MAX_ACTIONS: usize = 256;
const MAX_ARGS: usize = 16;
/// Input values are sent in parts of 1.
const PER_ONE: f32 = 1024.0;

pub type Identity = [u8; 32];

/// What a player's computer says and does not repeat.
#[derive(Clone, Debug, PartialEq)]
pub enum FromPlayer {
    Hello {
        version: u32,
        name: String,
        /// Proves to this server that a player who comes back is the same.
        identity: Identity,
    },
    /// The level of this round is loaded.
    Ready { round: u32 },
    Call {
        round: u32,
        /// It belongs to the command of this step and to what was on the screen then.
        step: Step,
        call: Call,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerLine {
    pub player: PlayerId,
    pub name: String,
    pub connected: bool,
    pub ping_ms: u16,
}

/// A sound that the server started.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundLine {
    pub round: u32,
    /// Of the server, to stop it.
    pub handle: u64,
    pub step: Step,
    pub is_loop: bool,
    pub request: SoundRequest,
}

impl SoundLine {
    pub fn set_param(&mut self, name: String, value: f32) {
        set(&mut self.request.params, name, value);
    }

    pub fn set_state(&mut self, name: String, value: String) {
        set(&mut self.request.states, name, value);
    }
}

fn set<T>(list: &mut Vec<(String, T)>, name: String, value: T) {
    if let Some((_, slot)) = list.iter_mut().find(|(known, _)| *known == name) {
        *slot = value;
    } else if list.len() < MAX_PARAMS {
        // No bank has more, so nothing would listen to it.
        list.push((name, value));
    }
}

/// Interactive music set by the server for all players.
#[derive(Clone, Debug, PartialEq)]
pub struct MusicLine {
    pub round: u32,
    pub step: Step,
    pub request: MusicRequest,
}

/// Particles that the server started.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectLine {
    pub round: u32,
    /// Of the server, to stop it.
    pub handle: u64,
    pub step: Step,
    /// Whether it goes on until it is stopped.
    pub goes_on: bool,
    pub request: EffectRequest,
}

/// A mark on something.
#[derive(Clone, Debug, PartialEq)]
pub struct DecalLine {
    pub round: u32,
    /// Of the server, to remove it.
    pub handle: u64,
    /// When it was made.
    pub step: Step,
    pub stuck: Stuck,
}

/// A blow on somebody who stood.
#[derive(Clone, Debug, PartialEq)]
pub struct BlowLine {
    pub round: u32,
    pub step: Step,
    pub entity: EntityId,
    pub blow: Blow,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FromServer {
    Welcome {
        player: PlayerId,
        /// Steps between two snapshots.
        interval: u8,
        /// Commands list the actions in this order.
        actions: Vec<String>,
    },
    Level {
        round: u32,
        name: String,
        /// The files of both sides have to be the same.
        fingerprint: [u8; 32],
        /// When the level started.
        start: Step,
    },
    Players(Vec<PlayerLine>),
    Outcome {
        round: u32,
        won: bool,
        text: String,
    },
    Call {
        round: u32,
        call: Call,
    },
    Sound(SoundLine),
    StopSound {
        round: u32,
        handle: u64,
        fade: Option<f32>,
    },
    SoundParam {
        round: u32,
        handle: Option<u64>,
        name: String,
        value: f32,
    },
    SoundState {
        round: u32,
        handle: Option<u64>,
        name: String,
        value: String,
    },
    Music(MusicLine),
    StopMusic {
        round: u32,
        fade: Option<f32>,
    },
    Stinger {
        round: u32,
        request: StingerRequest,
    },
    Effect(EffectLine),
    Blow(BlowLine),
    StopEffect {
        round: u32,
        handle: u64,
    },
    Decal(DecalLine),
    RemoveDecal {
        round: u32,
        handle: u64,
    },
    /// Places where plants were taken away.
    Clear {
        round: u32,
        step: Step,
        places: Vec<Clearing>,
    },
    /// Which layers of the level are on.
    Layers {
        round: u32,
        layers: Vec<(String, bool)>,
    },
}

/// Begins what a player says.
fn head(kind: u64) -> BitWriter {
    let mut out = BitWriter::new();
    out.bits(kind, 4);
    out
}

/// Begins what a server says.
fn news(kind: u64) -> BitWriter {
    let mut out = BitWriter::new();
    out.bits(kind, 5);
    out
}

impl FromPlayer {
    pub fn write(&self) -> Vec<u8> {
        let mut out;
        match self {
            Self::Hello {
                version,
                name,
                identity,
            } => {
                out = head(0);
                out.bits(u64::from(*version), 32);
                out.text(name);
                out.raw(identity);
            }
            Self::Ready { round } => {
                out = head(1);
                out.varint(u64::from(*round), 6);
            }
            Self::Call { round, step, call } => {
                out = head(2);
                out.varint(u64::from(*step), 8);
                write_call(&mut out, *round, call);
            }
        }
        out.into_bytes()
    }

    pub fn read(data: &[u8]) -> Read<Self> {
        let mut input = BitReader::new(data);
        Ok(match input.bits(4)? {
            0 => Self::Hello {
                version: input.bits(32)? as u32,
                // Of another version everything else may look different.
                name: input.text().unwrap_or_default(),
                identity: read_key(&mut input).unwrap_or_default(),
            },
            1 => Self::Ready {
                round: read_round(&mut input)?,
            },
            2 => {
                let step = read_step(&mut input)?;
                let (round, call) = read_call(&mut input)?;
                Self::Call { round, step, call }
            }
            _ => return Err(OutOfBits),
        })
    }
}

impl FromServer {
    pub fn write(&self) -> Vec<u8> {
        let mut out;
        match self {
            Self::Welcome {
                player,
                interval,
                actions,
            } => {
                out = news(0);
                out.varint(u64::from(*player), 6);
                out.bits(u64::from(*interval), 8);
                out.varint(actions.len() as u64, 6);
                for action in actions {
                    out.text(action);
                }
            }
            Self::Level {
                round,
                name,
                fingerprint,
                start,
            } => {
                out = news(1);
                out.varint(u64::from(*round), 6);
                out.text(name);
                out.raw(fingerprint);
                out.varint(u64::from(*start), 8);
            }
            Self::Players(players) => {
                out = news(2);
                out.varint(players.len() as u64, 6);
                for line in players {
                    out.varint(u64::from(line.player), 6);
                    out.text(&line.name);
                    out.flag(line.connected);
                    out.varint(u64::from(line.ping_ms), 6);
                }
            }
            Self::Outcome { round, won, text } => {
                out = news(3);
                out.varint(u64::from(*round), 6);
                out.flag(*won);
                out.text(text);
            }
            Self::Call { round, call } => {
                out = news(4);
                write_call(&mut out, *round, call);
            }
            Self::Sound(line) => {
                out = news(5);
                out.varint(u64::from(line.round), 6);
                out.varint(line.handle, 8);
                out.varint(u64::from(line.step), 8);
                out.flag(line.is_loop);
                let request = &line.request;
                out.text(&request.sound);
                out.flag(request.at.is_some());
                if let Some(at) = request.at {
                    write_vec(&mut out, at);
                }
                out.flag(request.on.is_some());
                if let Some(on) = request.on {
                    write_id(&mut out, on);
                }
                out.f32(request.volume);
                out.f32(request.pitch);
                out.flag(request.looping);
                out.flag(request.start != 0.0);
                if request.start != 0.0 {
                    out.f64(request.start);
                }
                out.bits(request.seed, 64);
                out.varint(request.params.len() as u64, 4);
                for (k, v) in &request.params {
                    out.text(k);
                    out.f32(*v);
                }
                out.varint(request.states.len() as u64, 4);
                for (k, v) in &request.states {
                    out.text(k);
                    out.text(v);
                }
            }
            Self::StopSound {
                round,
                handle,
                fade,
            } => {
                out = news(6);
                out.varint(u64::from(*round), 6);
                out.varint(*handle, 8);
                write_opt_f32(&mut out, *fade);
            }
            Self::SoundParam {
                round,
                handle,
                name,
                value,
            } => {
                out = news(7);
                out.varint(u64::from(*round), 6);
                out.flag(handle.is_some());
                if let Some(h) = handle {
                    out.varint(*h, 8);
                }
                out.text(name);
                out.f32(*value);
            }
            Self::SoundState {
                round,
                handle,
                name,
                value,
            } => {
                out = news(8);
                out.varint(u64::from(*round), 6);
                out.flag(handle.is_some());
                if let Some(h) = handle {
                    out.varint(*h, 8);
                }
                out.text(name);
                out.text(value);
            }
            Self::Music(line) => {
                out = news(9);
                out.varint(u64::from(line.round), 6);
                out.varint(u64::from(line.step), 8);
                out.text(&line.request.name);
                write_opt_f32(&mut out, line.request.fade);
                out.flag(line.request.sync.is_some());
                if let Some(sync) = line.request.sync {
                    write_music_sync(&mut out, sync);
                }
                out.flag(line.request.stinger.is_some());
                if let Some(ref stinger) = line.request.stinger {
                    out.text(stinger);
                }
            }
            Self::StopMusic { round, fade } => {
                out = news(10);
                out.varint(u64::from(*round), 6);
                write_opt_f32(&mut out, *fade);
            }
            Self::Stinger { round, request } => {
                out = news(11);
                out.varint(u64::from(*round), 6);
                out.text(&request.sound);
                write_music_sync(&mut out, request.sync);
                out.f32(request.volume);
            }
            Self::Effect(line) => {
                out = news(12);
                out.varint(u64::from(line.round), 6);
                out.varint(line.handle, 8);
                out.varint(u64::from(line.step), 8);
                out.flag(line.goes_on);
                let request = &line.request;
                out.text(&request.effect);
                out.flag(request.entity.is_some());
                if let Some(entity) = request.entity {
                    out.varint(entity, 8);
                }
                write_vec(&mut out, request.at);
                let changes = [request.amount, request.size, request.speed];
                let rotation = request.rotation.to_xyzw();
                for value in (rotation.into_iter().chain(changes)).chain(request.tint) {
                    out.f32(value);
                }
            }
            Self::Blow(line) => {
                out = news(15);
                out.varint(u64::from(line.round), 6);
                out.varint(u64::from(line.step), 8);
                write_id(&mut out, line.entity);
                write_vec(&mut out, line.blow.push.impulse);
                out.flag(line.blow.push.at.is_some());
                if let Some(at) = line.blow.push.at {
                    write_vec(&mut out, at);
                }
                out.f32(line.blow.stiff);
                out.flag(line.blow.balance);
            }
            Self::StopEffect { round, handle } => {
                out = news(13);
                out.varint(u64::from(*round), 6);
                out.varint(*handle, 8);
            }
            Self::Decal(line) => {
                out = news(16);
                out.varint(u64::from(line.round), 6);
                out.varint(line.handle, 8);
                out.varint(u64::from(line.step), 8);
                let Stuck {
                    decal,
                    entity,
                    mark,
                    tint,
                    seconds,
                } = &line.stuck;
                out.text(decal);
                out.flag(entity.is_some());
                if let Some(entity) = entity {
                    write_id(&mut out, *entity);
                }
                write_vec(&mut out, mark.at);
                for part in mark.rotation.to_xyzw() {
                    out.f32(part);
                }
                out.f32(mark.size);
                out.varint(u64::from(mark.picture), 4);
                out.flag(*tint != [1.0; 4]);
                if *tint != [1.0; 4] {
                    tint.iter().for_each(|&part| out.f32(part));
                }
                out.flag(seconds.is_some());
                if let Some(seconds) = seconds {
                    out.f32(*seconds);
                }
            }
            Self::RemoveDecal { round, handle } => {
                out = news(17);
                out.varint(u64::from(*round), 6);
                out.varint(*handle, 8);
            }
            Self::Clear {
                round,
                step,
                places,
            } => {
                out = news(18);
                out.varint(u64::from(*round), 6);
                out.varint(u64::from(*step), 8);
                out.varint(places.len() as u64, 6);
                for Clearing { at, radius, of } in places {
                    [at[0], at[1], *radius].iter().for_each(|v| out.f32(*v));
                    out.flag(of.is_some());
                    if let Some(of) = of {
                        out.text(of);
                    }
                }
            }
            Self::Layers { round, layers } => {
                out = news(14);
                out.varint(u64::from(*round), 6);
                out.varint(layers.len() as u64, 6);
                for (name, on) in layers {
                    out.text(name);
                    out.flag(*on);
                }
            }
        }
        out.into_bytes()
    }

    pub fn read(data: &[u8]) -> Read<Self> {
        let mut input = BitReader::new(data);
        let input = &mut input;
        Ok(match input.bits(5)? {
            0 => Self::Welcome {
                player: read_round(input)?,
                interval: input.bits(8)? as u8,
                actions: read_list(input, |input| input.text())?,
            },
            1 => Self::Level {
                round: read_round(input)?,
                name: input.text()?,
                fingerprint: read_key(input)?,
                start: read_step(input)?,
            },
            2 => Self::Players(read_list(input, |input| {
                Ok(PlayerLine {
                    player: read_round(input)?,
                    name: input.text()?,
                    connected: input.flag()?,
                    ping_ms: input.varint(6)?.min(u64::from(u16::MAX)) as u16,
                })
            })?),
            3 => Self::Outcome {
                round: read_round(input)?,
                won: input.flag()?,
                text: input.text()?,
            },
            4 => {
                let (round, call) = read_call(input)?;
                Self::Call { round, call }
            }
            5 => Self::Sound(SoundLine {
                round: read_round(input)?,
                handle: input.varint(8)?,
                step: read_step(input)?,
                is_loop: input.flag()?,
                request: SoundRequest {
                    sound: input.text()?,
                    at: match input.flag()? {
                        true => Some(read_vec(input)?),
                        false => None,
                    },
                    on: match input.flag()? {
                        true => Some(read_id(input)?),
                        false => None,
                    },
                    volume: finite(input.f32()?)?,
                    pitch: finite(input.f32()?)?,
                    looping: input.flag()?,
                    start: match input.flag()? {
                        true => Some(input.f64()?)
                            .filter(|start| start.is_finite() && *start >= 0.0)
                            .ok_or(OutOfBits)?,
                        false => 0.0,
                    },
                    seed: input.bits(64)?,
                    params: {
                        let n = input.varint(4)? as usize;
                        if n > MAX_PARAMS {
                            return Err(OutOfBits);
                        }
                        let mut list = Vec::with_capacity(n);
                        for _ in 0..n {
                            list.push((input.text()?, finite(input.f32()?)?));
                        }
                        list
                    },
                    states: {
                        let n = input.varint(4)? as usize;
                        if n > MAX_PARAMS {
                            return Err(OutOfBits);
                        }
                        let mut list = Vec::with_capacity(n);
                        for _ in 0..n {
                            list.push((input.text()?, input.text()?));
                        }
                        list
                    },
                    everyone: true,
                },
            }),
            6 => Self::StopSound {
                round: read_round(input)?,
                handle: input.varint(8)?,
                fade: read_opt_f32(input)?,
            },
            7 => Self::SoundParam {
                round: read_round(input)?,
                handle: match input.flag()? {
                    true => Some(input.varint(8)?),
                    false => None,
                },
                name: input.text()?,
                value: finite(input.f32()?)?,
            },
            8 => Self::SoundState {
                round: read_round(input)?,
                handle: match input.flag()? {
                    true => Some(input.varint(8)?),
                    false => None,
                },
                name: input.text()?,
                value: input.text()?,
            },
            9 => Self::Music(MusicLine {
                round: read_round(input)?,
                step: read_step(input)?,
                request: MusicRequest {
                    name: input.text()?,
                    fade: read_opt_f32(input)?,
                    sync: match input.flag()? {
                        true => Some(read_music_sync(input)?),
                        false => None,
                    },
                    stinger: match input.flag()? {
                        true => Some(input.text()?),
                        false => None,
                    },
                    everyone: true,
                },
            }),
            10 => Self::StopMusic {
                round: read_round(input)?,
                fade: read_opt_f32(input)?,
            },
            11 => Self::Stinger {
                round: read_round(input)?,
                request: StingerRequest {
                    sound: input.text()?,
                    sync: read_music_sync(input)?,
                    volume: finite(input.f32()?)?,
                    everyone: true,
                },
            },
            12 => {
                let round = read_round(input)?;
                let handle = input.varint(8)?;
                let step = read_step(input)?;
                let goes_on = input.flag()?;
                let effect = input.text()?;
                let entity = match input.flag()? {
                    true => Some(input.varint(8)?),
                    false => None,
                };
                let at = read_vec(input)?;
                let mut values = [0.0; 11];
                for value in &mut values {
                    *value = finite(input.f32()?)?;
                }
                let [x, y, z, w, amount, size, speed, r, g, b, a] = values;
                Self::Effect(EffectLine {
                    round,
                    handle,
                    step,
                    goes_on,
                    request: EffectRequest {
                        effect,
                        entity,
                        at,
                        rotation: Quat::from_xyzw([x, y, z, w])
                            .try_normalize(1e-6)
                            .ok_or(OutOfBits)?,
                        amount: amount.max(0.0),
                        size: size.max(0.0),
                        speed: speed.max(0.0),
                        tint: [r, g, b, a].map(|v| v.max(0.0)),
                        everyone: true,
                    },
                })
            }
            13 => Self::StopEffect {
                round: read_round(input)?,
                handle: input.varint(8)?,
            },
            14 => Self::Layers {
                round: read_round(input)?,
                layers: read_list(input, |input| Ok((input.text()?, input.flag()?)))?,
            },
            16 => Self::Decal(DecalLine {
                round: read_round(input)?,
                handle: input.varint(8)?,
                step: read_step(input)?,
                stuck: read_stuck(input)?,
            }),
            18 => Self::Clear {
                round: read_round(input)?,
                step: read_step(input)?,
                places: read_list(input, |input| {
                    let at = [finite(input.f32()?)?, finite(input.f32()?)?];
                    let radius = finite(input.f32()?)?;
                    if !(radius > 0.0 && radius <= MAX_CLEARING) {
                        return Err(OutOfBits);
                    }
                    let of = if input.flag()? {
                        Some(input.text()?)
                    } else {
                        None
                    };
                    Ok(Clearing { at, radius, of })
                })?,
            },
            17 => Self::RemoveDecal {
                round: read_round(input)?,
                handle: input.varint(8)?,
            },
            15 => {
                let round = read_round(input)?;
                let step = read_step(input)?;
                let entity = read_id(input)?;
                let impulse = read_vec(input)?;
                let at = match input.flag()? {
                    true => Some(read_vec(input)?),
                    false => None,
                };
                Self::Blow(BlowLine {
                    round,
                    step,
                    entity,
                    blow: Blow {
                        push: Push { impulse, at },
                        stiff: finite(input.f32()?)?.clamp(0.0, 1.0),
                        balance: input.flag()?,
                    },
                })
            }
            _ => return Err(OutOfBits),
        })
    }
}

fn read_stuck(input: &mut BitReader<'_>) -> Read<Stuck> {
    let number = |input: &mut BitReader<'_>| finite(input.f32()?);
    let decal = input.text()?;
    let entity = match input.flag()? {
        true => Some(read_id(input)?),
        false => None,
    };
    let at = read_vec(input)?;
    let mut turn = [0.0; 4];
    for part in &mut turn {
        *part = number(input)?;
    }
    let rotation = Quat::from_xyzw(turn).try_normalize(1e-6);
    let size = number(input)?.max(0.0);
    let picture = input.varint(4)?.try_into().map_err(|_| OutOfBits)?;
    let mut tint = [1.0; 4];
    if input.flag()? {
        for part in &mut tint {
            *part = number(input)?.max(0.0);
        }
    }
    Ok(Stuck {
        decal,
        entity,
        mark: decals::Mark {
            at,
            rotation: rotation.ok_or(OutOfBits)?,
            size,
            picture,
        },
        tint,
        seconds: match input.flag()? {
            true => Some(number(input)?.max(0.0)),
            false => None,
        },
    })
}

fn write_opt_f32(out: &mut BitWriter, value: Option<f32>) {
    out.flag(value.is_some());
    if let Some(v) = value {
        out.f32(v);
    }
}

fn read_opt_f32(input: &mut BitReader<'_>) -> Read<Option<f32>> {
    Ok(match input.flag()? {
        true => Some(finite(input.f32()?)?),
        false => None,
    })
}

fn write_music_sync(out: &mut BitWriter, sync: MusicSync) {
    match sync {
        MusicSync::Immediate => out.bits(0, 3),
        MusicSync::NextBeat => out.bits(1, 3),
        MusicSync::NextBar => out.bits(2, 3),
        MusicSync::Grid(div) => {
            out.bits(3, 3);
            out.varint(u64::from(div), 4);
        }
        MusicSync::Marker(id) => {
            out.bits(4, 3);
            out.varint(u64::from(id), 6);
        }
        MusicSync::SegmentEnd => out.bits(5, 3),
    }
}

fn read_music_sync(input: &mut BitReader<'_>) -> Read<MusicSync> {
    Ok(match input.bits(3)? {
        0 => MusicSync::Immediate,
        1 => MusicSync::NextBeat,
        2 => MusicSync::NextBar,
        3 => MusicSync::Grid(u32::try_from(input.varint(4)?).map_err(|_| OutOfBits)?),
        4 => MusicSync::Marker(u32::try_from(input.varint(6)?).map_err(|_| OutOfBits)?),
        5 => MusicSync::SegmentEnd,
        _ => return Err(OutOfBits),
    })
}

fn read_list<T>(
    input: &mut BitReader<'_>,
    read: impl Fn(&mut BitReader<'_>) -> Read<T>,
) -> Read<Vec<T>> {
    let count = input.varint(6)?;
    // Every item takes bits, so a wrong count ends where the message does.
    (0..count).map(|_| read(input)).collect()
}

fn read_key(input: &mut BitReader<'_>) -> Read<[u8; 32]> {
    input.raw(32)?.try_into().map_err(|_| OutOfBits)
}

fn read_round(input: &mut BitReader<'_>) -> Read<u32> {
    u32::try_from(input.varint(6)?).map_err(|_| OutOfBits)
}

fn write_call(out: &mut BitWriter, round: u32, call: &Call) {
    out.varint(u64::from(round), 6);
    write_id(out, call.entity);
    out.text(&call.name);
    write_args(out, &call.args);
}

pub fn write_args(out: &mut BitWriter, args: &[Option<ScriptValue>]) {
    out.varint(args.len() as u64, 3);
    for arg in args {
        out.flag(arg.is_some());
        if let Some(arg) = arg {
            write_value(out, arg);
        }
    }
}

/// Who called is for the server to know, not for the message to say.
fn read_call(input: &mut BitReader<'_>) -> Read<(u32, Call)> {
    let round = read_round(input)?;
    let entity: EntityId = read_id(input)?;
    let name = input.text()?;
    let count = input.varint(3)? as usize;
    if count > MAX_ARGS {
        return Err(OutOfBits);
    }
    let mut args = Vec::new();
    for _ in 0..count {
        args.push(match input.flag()? {
            true => Some(read_value(input, 0)?),
            false => None,
        });
    }
    let call = Call {
        entity,
        name,
        args,
        from: None,
        late: 0,
    };
    Ok((round, call))
}

/// What comes in packets that may get lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loose {
    /// Of the server.
    Snapshot,
    /// Of a player.
    Commands,
    /// [`FromPlayer`] or [`FromServer`], where being late is as bad as being lost.
    Message,
}

pub fn start_loose(kind: Loose) -> BitWriter {
    let mut out = BitWriter::new();
    out.bits(kind as u64, 2);
    out
}

pub fn read_loose(input: &mut BitReader<'_>) -> Read<Loose> {
    Ok(match input.bits(2)? {
        0 => Loose::Snapshot,
        1 => Loose::Commands,
        2 => Loose::Message,
        _ => return Err(OutOfBits),
    })
}

/// The values of all actions in one step, rounded as they are sent, so that both sides use the
/// very same numbers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    pub values: Vec<i16>,
}

impl Command {
    pub fn new(values: impl Iterator<Item = f32>) -> Self {
        let round = |x: f32| (x * PER_ONE).round() as i16;
        Self {
            values: values.take(MAX_ACTIONS).map(round).collect(),
        }
    }

    /// Keys and sticks end at 1 for everybody. Only the mouse can go further in a step.
    pub fn limit(&mut self, movements: &[bool]) {
        for (value, movement) in self.values.iter_mut().zip(movements) {
            if !movement {
                *value = (*value).clamp(-(PER_ONE as i16), PER_ONE as i16);
            }
        }
    }

    pub fn value(&self, index: usize) -> f32 {
        f32::from(self.values.get(index).copied().unwrap_or(0)) / PER_ONE
    }

    fn write(&self, out: &mut BitWriter, before: &Self) {
        out.flag(self == before);
        if self == before {
            return;
        }
        for (index, value) in self.values.iter().enumerate() {
            let same = before.values.get(index) == Some(value);
            out.flag(same);
            if !same {
                out.signed(i64::from(*value), 5);
            }
        }
    }

    fn read(input: &mut BitReader<'_>, before: &Self) -> Read<Self> {
        let mut out = before.clone();
        if input.flag()? {
            return Ok(out);
        }
        for value in &mut out.values {
            if !input.flag()? {
                *value = i16::try_from(input.signed(5)?).map_err(|_| OutOfBits)?;
            }
        }
        Ok(out)
    }
}

/// The commands of a player for some steps in a row, and which snapshots have arrived.
#[derive(Clone, Debug, PartialEq)]
pub struct Commands {
    pub round: u32,
    /// Number of the newest snapshot packet that has arrived, 0 for none, and which of the 32
    /// before it.
    pub seen: u32,
    pub mask: u32,
    /// The step of the newest command.
    pub newest: Step,
    /// How many steps before `newest` the things were that the player saw at that time.
    pub behind: f32,
    /// Oldest first.
    pub list: Vec<Command>,
}

impl Commands {
    pub fn write(&self, actions: usize) -> Vec<u8> {
        let mut out = start_loose(Loose::Commands);
        out.varint(u64::from(self.round), 4);
        out.varint(u64::from(self.seen), 8);
        out.bits(u64::from(self.mask), 32);
        out.varint(u64::from(self.newest), 8);
        out.varint((self.behind.clamp(0.0, 1000.0) * 16.0).round() as u64, 8);
        out.bits(self.list.len() as u64, 5);
        let mut before = Command {
            values: vec![0; actions],
        };
        for command in &self.list {
            command.write(&mut out, &before);
            before = command.clone();
        }
        out.into_bytes()
    }

    /// `input` is what comes after the kind.
    pub fn read(input: &mut BitReader<'_>, actions: usize) -> Read<Self> {
        let mut out = Self {
            round: u32::try_from(input.varint(4)?).map_err(|_| OutOfBits)?,
            seen: read_step(input)?,
            mask: input.bits(32)? as u32,
            newest: read_step(input)?,
            behind: input.varint(8)?.min(16_000) as f32 / 16.0,
            list: Vec::new(),
        };
        let count = input.bits(5)? as usize;
        if count > MAX_COMMANDS || count > out.newest as usize {
            return Err(OutOfBits);
        }
        let mut before = Command {
            values: vec![0; actions.min(MAX_ACTIONS)],
        };
        for _ in 0..count {
            before = Command::read(input, &before)?;
            out.list.push(before.clone());
        }
        Ok(out)
    }
}

/// The start of a snapshot packet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapshotHead {
    pub round: u32,
    /// Counts packets, from 1.
    pub number: u32,
    /// What it shows is how things are after this step.
    pub step: Step,
    /// The newest command that has arrived from the player, 0 for none, and how many steps before
    /// it was needed that was.
    pub newest: Step,
    pub margin: i32,
}

impl SnapshotHead {
    pub fn write(&self, out: &mut BitWriter) {
        out.varint(u64::from(self.round), 4);
        out.varint(u64::from(self.number), 8);
        out.varint(u64::from(self.step), 8);
        out.flag(self.newest != 0);
        if self.newest != 0 {
            out.signed(i64::from(self.newest) - i64::from(self.step), 5);
            out.signed(i64::from(self.margin), 4);
        }
    }

    pub fn read(input: &mut BitReader<'_>) -> Read<Self> {
        let round = u32::try_from(input.varint(4)?).map_err(|_| OutOfBits)?;
        let number = read_step(input)?;
        let step = read_step(input)?;
        let (mut newest, mut margin) = (0, 0);
        if input.flag()? {
            let ahead = input.signed(5)?;
            let at = i64::from(step).checked_add(ahead).ok_or(OutOfBits)?;
            newest = Step::try_from(at).map_err(|_| OutOfBits)?;
            margin = i32::try_from(input.signed(4)?).map_err(|_| OutOfBits)?;
        }
        Ok(Self {
            round,
            number,
            step,
            newest,
            margin,
        })
    }
}

/// Names of players as others may see them: short, visible and on one line.
pub fn clean_name(name: &str) -> String {
    let plain = name.chars().filter(|c| !c.is_control());
    let name: String = plain.take(MAX_NAME).collect();
    let name = name.trim();
    if name.is_empty() {
        "Player".to_owned()
    } else {
        name.to_owned()
    }
}

/// The input of whoever steers something in a step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Steering {
    /// Where the actions are in the commands.
    pub places: Rc<BTreeMap<String, usize>>,
    pub now: Rc<Command>,
    pub before: Rc<Command>,
}

#[cfg(test)]
mod tests {
    use foundation::rng::Rng;
    use foundation::vec::Vec3;

    use super::*;

    fn call() -> Call {
        Call {
            entity: 12,
            name: "open".to_owned(),
            args: vec![None, Some(ScriptValue::Number(3.0))],
            from: None,
            late: 0,
        }
    }

    fn from_players() -> Vec<FromPlayer> {
        vec![
            FromPlayer::Hello {
                version: VERSION,
                name: "Ada".to_owned(),
                identity: [7; 32],
            },
            FromPlayer::Ready { round: 300 },
            FromPlayer::Call {
                round: 2,
                step: 4000,
                call: call(),
            },
        ]
    }

    fn from_servers() -> Vec<FromServer> {
        vec![
            FromServer::Welcome {
                player: 4,
                interval: 2,
                actions: vec!["jump".to_owned(), "move_x".to_owned()],
            },
            FromServer::Level {
                round: 3,
                name: "gate".to_owned(),
                fingerprint: [9; 32],
                start: 123_456,
            },
            FromServer::Players(vec![PlayerLine {
                player: 1,
                name: "Bo".to_owned(),
                connected: false,
                ping_ms: 104,
            }]),
            FromServer::Outcome {
                round: 3,
                won: true,
                text: "Yes".to_owned(),
            },
            FromServer::Call {
                round: 1,
                call: call(),
            },
            FromServer::Sound(SoundLine {
                round: 1,
                handle: 77,
                step: 99,
                is_loop: true,
                request: SoundRequest {
                    sound: "alarm".to_owned(),
                    at: Some(Vec3::new(1.0, 2.0, 3.0)),
                    on: Some(12),
                    volume: 0.5,
                    pitch: 1.0,
                    looping: true,
                    start: 1.25,
                    params: vec![("heat".to_owned(), 0.75)],
                    states: vec![("surface".to_owned(), "metal".to_owned())],
                    seed: 0x1234_5678_9abc_def0,
                    everyone: true,
                },
            }),
            FromServer::StopSound {
                round: 1,
                handle: 77,
                fade: Some(0.25),
            },
            FromServer::SoundParam {
                round: 1,
                handle: Some(77),
                name: "heat".to_owned(),
                value: 0.9,
            },
            FromServer::SoundState {
                round: 1,
                handle: None,
                name: "surface".to_owned(),
                value: "wood".to_owned(),
            },
            FromServer::Music(MusicLine {
                round: 1,
                step: 100,
                request: MusicRequest {
                    name: "combat".to_owned(),
                    fade: Some(0.5),
                    sync: Some(MusicSync::NextBar),
                    stinger: Some("sting".to_owned()),
                    everyone: true,
                },
            }),
            FromServer::StopMusic {
                round: 1,
                fade: Some(1.0),
            },
            FromServer::Stinger {
                round: 1,
                request: StingerRequest {
                    sound: "sting".to_owned(),
                    sync: MusicSync::NextBeat,
                    volume: 0.8,
                    everyone: true,
                },
            },
            FromServer::Effect(EffectLine {
                round: 1,
                handle: 78,
                step: 99,
                goes_on: true,
                request: EffectRequest {
                    effect: "fire".to_owned(),
                    entity: Some(12),
                    at: Vec3::new(1.0, 2.0, 3.0),
                    rotation: Quat::IDENTITY,
                    amount: 0.5,
                    size: 1.0,
                    speed: 2.0,
                    tint: [1.0, 0.5, 0.0, 0.75],
                    everyone: true,
                },
            }),
            FromServer::Blow(BlowLine {
                round: 2,
                step: 4_000,
                entity: 77,
                blow: Blow {
                    push: Push {
                        impulse: Vec3::new(1.0, -20.0, 300.5),
                        at: Some(Vec3::new(0.25, 1.5, -9.0)),
                    },
                    stiff: 0.4,
                    balance: true,
                },
            }),
            FromServer::StopEffect {
                round: 1,
                handle: 78,
            },
            FromServer::Decal(DecalLine {
                round: 3,
                handle: 5_000,
                step: 100,
                stuck: Stuck {
                    decal: "hole".to_owned(),
                    entity: Some(12),
                    mark: decals::Mark {
                        at: Vec3::new(1.0, -2.0, 3.0),
                        rotation: Quat::from_xyzw([0.5, 0.5, -0.5, 0.5]),
                        size: 1.5,
                        picture: 3,
                    },
                    tint: [1.0, 0.5, 0.0, 0.75],
                    seconds: Some(4.0),
                },
            }),
            FromServer::RemoveDecal {
                round: 3,
                handle: 5_000,
            },
            FromServer::Clear {
                round: 3,
                step: 812,
                places: vec![
                    Clearing {
                        at: [12.5, -300.0],
                        radius: 0.1,
                        of: Some("Pine".to_owned()),
                    },
                    Clearing {
                        at: [0.0, 4.0],
                        radius: 30.0,
                        of: None,
                    },
                ],
            },
        ]
    }

    fn commands() -> Commands {
        let command = |x: f32| Command::new([x, 0.0, -1.0].into_iter());
        Commands {
            round: 1,
            seen: 1000,
            mask: 0xdead_beef,
            newest: 5000,
            behind: 12.5,
            list: vec![command(0.0), command(0.25), command(0.25), command(-31.0)],
        }
    }

    #[test]
    fn messages_arrive_as_they_were_sent() {
        for message in from_players() {
            assert_eq!(FromPlayer::read(&message.write()), Ok(message));
        }
        for message in from_servers() {
            assert_eq!(FromServer::read(&message.write()), Ok(message));
        }
        let sent = commands();
        let bytes = sent.write(3);
        let mut input = BitReader::new(&bytes);
        assert_eq!(read_loose(&mut input), Ok(Loose::Commands));
        assert_eq!(Commands::read(&mut input, 3), Ok(sent));
        for (newest, margin) in [(0, 0), (90, -3), (120, 7)] {
            let head = SnapshotHead {
                round: 5,
                number: 70_000,
                step: 100,
                newest,
                margin,
            };
            let mut out = BitWriter::new();
            head.write(&mut out);
            let read = SnapshotHead::read(&mut BitReader::new(out.as_bytes()));
            assert_eq!(read, Ok(head));
        }
    }

    #[test]
    fn damaged_messages_are_refused_without_harm() {
        let mut rng = Rng::from_seed(11);
        let players = from_players().into_iter().map(|m| m.write());
        let servers = from_servers().into_iter().map(|m| m.write());
        let all: Vec<Vec<u8>> = players
            .chain(servers)
            .chain([commands().write(3)])
            .collect();
        for _ in 0..200_000 {
            let mut data = all[rng.next_u64() as usize % all.len()].clone();
            for _ in 0..1 + rng.next_u64() % 4 {
                let at = rng.next_u64() as usize % data.len();
                data[at] = rng.next_u64() as u8;
            }
            data.truncate(rng.next_u64() as usize % (data.len() + 1));
            let _ = FromPlayer::read(&data);
            let _ = FromServer::read(&data);
            let mut input = BitReader::new(&data);
            if read_loose(&mut input).is_ok() {
                let _ = Commands::read(&mut input.clone(), 3);
                let _ = SnapshotHead::read(&mut input);
            }
        }
    }

    #[test]
    fn names_are_made_fit_to_show() {
        assert_eq!(clean_name("  Ada\n\u{7}Lovelace "), "AdaLovelace");
        assert_eq!(clean_name("\n"), "Player");
        assert_eq!(clean_name(&"x".repeat(500)).len(), MAX_NAME);
    }
}
