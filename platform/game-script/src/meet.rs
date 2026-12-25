//! Hosting, joining and leaving games of several players, as menus do it.

use mlua::{Error, Table, Value};

use crate::api::{Library, Options, fail};
use crate::shared::{Phase, Shared};

/// What a script says about the game that others can join.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostWish {
    /// Where it goes on. `None` is the level that is being played.
    pub level: Option<String>,
    /// Of the player here.
    pub name: Option<String>,
    /// Most players, with the one here. `None` leaves it to the settings of the game.
    pub players: Option<usize>,
    pub port: Option<u16>,
    /// Does not answer to those who look for games in the local network.
    pub hidden: bool,
}

/// What a game has to do with others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Standing {
    #[default]
    Alone,
    Hosting,
    Joining,
    Playing,
    /// The server is gone, and the game stands still.
    Ended,
}

impl Standing {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alone => "alone",
            Self::Hosting => "hosting",
            Self::Joining => "joining",
            Self::Playing => "playing",
            Self::Ended => "ended",
        }
    }
}

/// Where others reach a game: the address, and what proves that it is this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invitation {
    pub address: String,
    pub key: String,
}

/// A game in the local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundGame {
    /// What `net.join` takes, with the key.
    pub address: String,
    /// Of the player who hosts it, or empty if nobody plays there.
    pub name: String,
    pub level: String,
    pub players: usize,
    pub most: usize,
}

/// How a game gets together with others. See [`crate::GameHost::meeting`].
///
/// What is asked for happens after the step. An error says why it cannot, for the player to read.
pub trait MeetHost: std::fmt::Debug {
    fn host(&mut self, wish: HostWish) -> Result<(), String>;
    fn join(&mut self, address: &str, name: Option<String>) -> Result<(), String>;
    fn leave(&mut self);
    /// How things are, and why the last connection ended or did not come about.
    fn standing(&self) -> (Standing, Option<String>);
    fn invitation(&self) -> Option<Invitation>;
    /// Games in the local network. It looks for them for as long as somebody keeps asking.
    fn nearby(&mut self) -> Vec<FoundGame>;
}

/// These concern the program at one computer, so whoever plays there asks for them, and only once.
fn need_player(s: &Shared, what: &str) -> mlua::Result<()> {
    match s.phase.get() {
        Phase::Client => Ok(()),
        Phase::Control => fail(format_args!(
            "`{what}` does not work in `control`, which may run a step again"
        )),
        _ => {
            s.need_step(what)?;
            if s.side.get().shows {
                Ok(())
            } else {
                fail(format_args!(
                    "`{what}` is for players, and nobody plays at this computer"
                ))
            }
        }
    }
}

/// `true`, or `false` and the reason.
type Answer = (bool, Option<String>);

fn ask(
    s: &Shared,
    run: impl FnOnce(&mut dyn MeetHost) -> Result<(), String>,
) -> mlua::Result<Answer> {
    let done = s.host(|host| match host.meeting() {
        Some(meeting) => run(meeting),
        None => Err("this game cannot be played with others".to_owned()),
    })?;
    Ok(match done {
        Ok(()) => (true, None),
        Err(why) => (false, Some(why)),
    })
}

/// Adds to the `net` library.
pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("host", |_, s, options: Option<Table>| {
        need_player(s, "net.host")?;
        let options = Options::new(options, &["level", "name", "players", "port", "hidden"])?;
        let whole = |key: &str, least: f64, most: f64| -> mlua::Result<Option<f64>> {
            match options.get::<f64>(key)? {
                Some(v) if !(least..=most).contains(&v) || v.fract() != 0.0 => fail(format_args!(
                    "option `{key}` must be a whole number from {least} to {most}"
                )),
                v => Ok(v),
            }
        };
        let wish = HostWish {
            level: options.get("level")?,
            name: options.get("name")?,
            players: whole("players", 1.0, 256.0)?.map(|v| v as usize),
            port: whole("port", 0.0, 65535.0)?.map(|v| v as u16),
            hidden: options.get("hidden")?.unwrap_or(false),
        };
        ask(s, |meeting| meeting.host(wish))
    })?;
    lib.add(
        "join",
        |_, s, (address, options): (String, Option<Table>)| {
            need_player(s, "net.join")?;
            let options = Options::new(options, &["name"])?;
            let name = options.get("name")?;
            ask(s, |meeting| meeting.join(&address, name))
        },
    )?;
    lib.add("leave", |_, s, ()| {
        need_player(s, "net.leave")?;
        s.host(|host| host.meeting().map(|meeting| meeting.leave()))?;
        Ok(())
    })?;
    lib.add("state", |_, s, ()| {
        let (standing, why) = s
            .host(|host| host.meeting().map(|meeting| meeting.standing()))?
            .unwrap_or_default();
        Ok((standing.as_str(), why))
    })?;
    lib.add("address", |_, s, ()| {
        let found = s.host(|host| host.meeting().and_then(|meeting| meeting.invitation()))?;
        Ok(found.map_or((None, None), |found| (Some(found.address), Some(found.key))))
    })?;
    lib.add("nearby", |lua, s, ()| {
        s.need_running("net.nearby")?;
        s.charge(lua, 200)?;
        let found = s.host(|host| host.meeting().map(|meeting| meeting.nearby()))?;
        let list = lua.create_table()?;
        for game in found.unwrap_or_default() {
            let table = lua.create_table_with_capacity(0, 5)?;
            table.raw_set("address", game.address)?;
            table.raw_set("name", game.name)?;
            table.raw_set("level", game.level)?;
            table.raw_set("players", game.players)?;
            table.raw_set("most", game.most)?;
            list.raw_push(Value::Table(table))?;
        }
        Ok::<_, Error>(list)
    })
}
