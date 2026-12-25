//! Hosting, joining and leaving while the program runs, as scripts ask for it with `net.host`,
//! `net.join` and `net.leave`.
//!
//! Whoever joins goes on playing alone until the server has answered, so that a wrong address costs
//! nothing. When a game with others is over, the player is alone again in the first level of the
//! project, and `net.state` says why.

use std::net::SocketAddr;
use std::time::Duration;

use game_net::PublicKey;
use game_script::{FoundGame, GameHost as _, HostWish, Invitation, MeetHost, Standing};

use super::crew::Task;
use super::game::{GOODBYE, Game, Line};
use super::net::client::{Client, Wish as Next};
use super::net::party::Party;
use super::net::server::Server;
use super::net::{Connection, HostOptions, JoinOptions};
use super::online::find;
use super::state::World;

/// The ways from this program to other computers. A game without them cannot be hosted or joined by
/// its scripts.
pub trait Doors {
    /// Opens a game to others.
    fn host(&mut self, wish: &HostWish) -> Result<HostOptions, String>;
    fn join(
        &mut self,
        server: SocketAddr,
        key: Option<PublicKey>,
        name: Option<String>,
    ) -> Result<JoinOptions, String>;

    /// The address that others type to get to `own`.
    fn seen_as(&self, own: SocketAddr) -> SocketAddr {
        own
    }

    /// What to tell those who look for games.
    fn tell(&mut self, level: &str, players: usize, most: usize) {
        let _ = (level, players, most);
    }

    fn nearby(&mut self) -> Vec<FoundGame> {
        Vec::new()
    }
}

type Found = Result<(SocketAddr, Option<PublicKey>), String>;

enum Wish {
    Host(Box<HostOptions>, HostWish),
    Join(Box<JoinOptions>),
    Leave,
}

/// What scripts asked for, and what they get to know.
#[derive(Default)]
pub(super) struct Meet {
    doors: Option<Box<dyn Doors>>,
    wish: Option<Wish>,
    /// An address that is still being looked up, and the name to join with.
    asked: Option<(Task<Found>, Option<String>)>,
    standing: Standing,
    why: Option<String>,
    invitation: Option<Invitation>,
    /// A line that says goodbye: since when it was there, and until when it goes on.
    parting: Option<(Line, Duration, Duration)>,
}

impl std::fmt::Debug for Meet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Meet")
            .field("standing", &self.standing)
            .field("why", &self.why)
            .finish_non_exhaustive()
    }
}

impl Meet {
    pub fn new(doors: Option<Box<dyn Doors>>) -> Self {
        Self {
            doors,
            ..Self::default()
        }
    }

    fn doors(&mut self) -> Result<&mut Box<dyn Doors>, String> {
        let none = "playing together is not possible here: this game runs as a test, without other computers";
        self.doors.as_mut().ok_or_else(|| none.to_owned())
    }

    fn need_alone(&self, what: &str) -> Result<(), String> {
        match self.standing {
            Standing::Alone | Standing::Joining if !matches!(self.wish, Some(Wish::Host(..))) => {
                Ok(())
            }
            _ => Err(format!(
                "this game is already played with others; leave it before you {what} another one"
            )),
        }
    }

    /// Something new begins, and what was before does not matter any more.
    fn begin(&mut self, standing: Standing) {
        self.standing = standing;
        self.why = None;
        self.asked = None;
        self.wish = None;
    }

    fn fail(&mut self, why: String) {
        self.begin(Standing::Alone);
        self.why = Some(why);
    }

    fn dial(&mut self, found: Found, name: Option<String>) -> Result<(), String> {
        let (server, key) = found?;
        let options = self.doors()?.join(server, key, name)?;
        self.begin(Standing::Joining);
        self.wish = Some(Wish::Join(Box::new(options)));
        Ok(())
    }

    /// The next thing to do. An address may have been found by now.
    fn take_wish(&mut self) -> Option<Wish> {
        if let Some((task, _)) = &self.asked
            && let Some(found) = task.poll()
        {
            let name = self.asked.take().and_then(|(_, name)| name);
            let done = found.and_then(|found| self.dial(found, name));
            if let Err(why) = done {
                self.fail(why);
            }
        }
        self.wish.take()
    }
}

impl MeetHost for World {
    fn host(&mut self, wish: HostWish) -> Result<(), String> {
        self.meet.need_alone("host")?;
        if let Some(name) = &wish.level {
            self.can_play(name)?;
        }
        // It may still have the port.
        self.meet.parting = None;
        let options = self.meet.doors()?.host(&wish)?;
        self.meet.begin(Standing::Alone);
        self.meet.wish = Some(Wish::Host(Box::new(options), wish));
        Ok(())
    }

    fn join(&mut self, address: &str, name: Option<String>) -> Result<(), String> {
        self.meet.need_alone("join")?;
        self.meet.doors()?;
        let address = address.trim().to_owned();
        if address.is_empty() {
            return Err("an address is missing".to_owned());
        }
        // Asking for a name can take seconds, a number is just read.
        let is_number = address.split('#').next().is_some_and(|address| {
            address.parse::<SocketAddr>().is_ok()
                || address
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok()
        });
        if is_number || !self.stream.is_smooth() {
            return self.meet.dial(find(&address), name);
        }
        self.meet.begin(Standing::Joining);
        let task = self.crew.run(move || find(&address));
        self.meet.asked = Some((task, name));
        Ok(())
    }

    fn leave(&mut self) {
        let standing = match self.meet.standing {
            // Nothing has changed for the game yet.
            Standing::Joining => Standing::Alone,
            standing => standing,
        };
        self.meet.begin(standing);
        self.meet.wish = Some(Wish::Leave);
    }

    fn standing(&self) -> (Standing, Option<String>) {
        (self.meet.standing, self.meet.why.clone())
    }

    fn invitation(&self) -> Option<Invitation> {
        self.meet.invitation.clone()
    }

    fn nearby(&mut self) -> Vec<FoundGame> {
        let doors = self.meet.doors.as_mut();
        doors.map(|doors| doors.nearby()).unwrap_or_default()
    }
}

/// A line that has not become the one of the game yet.
pub(super) struct Guest {
    client: Box<Client>,
    party: Party,
    since: Duration,
}

/// What a game knows about others apart from the line it is on.
#[derive(Default)]
pub(super) struct Company {
    /// Knocks at a server while the game goes on alone.
    guest: Option<Guest>,
    /// Takes the place of the line and the party when the next level begins.
    next: Option<(Line, Party)>,
    /// Scripts joined the game that is played, so they can go home from it.
    visits: bool,
}

impl Company {
    /// Whether the next level is for several players, if that is about to change.
    pub fn next_is_linked(&self) -> Option<bool> {
        let (line, _) = self.next.as_ref()?;
        Some(!matches!(line, Line::None))
    }

    pub fn take_next(&mut self) -> Option<(Line, Party)> {
        self.next.take()
    }

    pub fn is_joining(&self) -> bool {
        self.guest.is_some()
    }

    /// Ends everything besides the line of the game.
    pub fn leave(&mut self) {
        if let Some(mut guest) = self.guest.take() {
            guest.client.leave();
        }
    }
}

impl Game {
    /// Does what scripts asked for since the last frame.
    pub(super) fn meet(&mut self) -> Result<(), String> {
        self.say_goodbye();
        match self.world.meet.take_wish() {
            None => {}
            Some(Wish::Leave) => {
                self.company.leave();
                if !matches!(self.line, Line::None) {
                    self.go_home()?;
                }
            }
            Some(Wish::Join(options)) => {
                self.company.leave();
                match Client::new(*options) {
                    Ok((client, party)) => {
                        self.company.guest = Some(Guest {
                            client: Box::new(client),
                            party,
                            since: self.clock,
                        });
                    }
                    Err(why) => self.world.meet.fail(why),
                }
            }
            Some(Wish::Host(options, wish)) => self.open(*options, wish)?,
        }
        self.knock()?;
        if self.company.visits
            && let Connection::Ended(why) = self.connection()
        {
            self.go_home()?;
            self.world.meet.why = Some(why);
        }
        self.tell_standing();
        Ok(())
    }

    /// Lets others into a level, which begins again for that unless it is another one.
    fn open(&mut self, mut options: HostOptions, wish: HostWish) -> Result<(), String> {
        self.company.leave();
        let mut settings = options.settings.take().unwrap_or(self.project.network);
        settings.max_players = wish.players.unwrap_or(settings.max_players);
        match Server::new(options, settings, &self.project.input) {
            Ok((server, party)) => {
                self.world.remember(&self.scripts);
                self.company.next = Some((Line::Server(Box::new(server)), party));
                let level = wish.level.unwrap_or_else(|| self.level_name().to_owned());
                self.load(&level)
            }
            Err(why) => {
                self.world.meet.fail(why);
                Ok(())
            }
        }
    }

    /// Hears what a server says that the player wants to join, and follows it when it opens.
    fn knock(&mut self) -> Result<(), String> {
        let Some(mut guest) = self.company.guest.take() else {
            return Ok(());
        };
        let now = self.clock.saturating_sub(guest.since);
        // What the server says is about its own players.
        std::mem::swap(&mut self.world.party, &mut guest.party);
        let next = guest.client.receive(now, &mut self.world);
        std::mem::swap(&mut self.world.party, &mut guest.party);
        if let Connection::Ended(why) = guest.client.connection() {
            self.world.meet.fail(why);
        } else if let Some(Next::Enter(name)) = next {
            if let Err(error) = self.save() {
                self.world.log(game_script::LogLevel::Error, &error);
            }
            self.set_line(Line::Client(guest.client), guest.since);
            self.world.party = guest.party;
            self.company.visits = true;
            self.follow(&name);
        } else {
            guest.client.flush(now);
            self.company.guest = Some(guest);
        }
        Ok(())
    }

    /// Leaves the others and goes to the first level alone.
    fn go_home(&mut self) -> Result<(), String> {
        self.world.remember(&self.scripts);
        self.leave();
        let since = self.line_since;
        let line = self.set_line(Line::None, self.clock);
        self.world.meet.parting = Some((line, since, self.clock + GOODBYE));
        self.company.visits = false;
        self.company.next = Some((Line::None, Party::alone()));
        self.world.meet.begin(Standing::Alone);
        let first = self.project.first.clone();
        self.load(&first)
    }

    fn say_goodbye(&mut self) {
        let Some((line, since, until)) = &mut self.world.meet.parting else {
            return;
        };
        let now = self.clock.saturating_sub(*since);
        match line {
            Line::None => {}
            Line::Server(server) => server.fade(now),
            Line::Client(client) => client.fade(now),
        }
        if self.clock >= *until {
            self.world.meet.parting = None;
        }
    }

    /// Scripts and those who look for games get to know how things are.
    fn tell_standing(&mut self) {
        let meet = &mut self.world.meet;
        // An address is being looked up, or somebody has just asked.
        let begins = meet.asked.is_some() || matches!(meet.wish, Some(Wish::Join(_)));
        let mut invitation = None;
        meet.standing = match &self.line {
            Line::None if begins || self.company.is_joining() => Standing::Joining,
            Line::None => Standing::Alone,
            Line::Server(server) => {
                let mut address = server.address();
                if let Some(doors) = &mut meet.doors {
                    address = doors.seen_as(address);
                    let players = self.world.party.players.values();
                    let here = players.filter(|player| player.connected).count();
                    doors.tell(&self.world.level.name, here, server.most_players());
                }
                invitation = Some(Invitation {
                    address: address.to_string(),
                    key: server.key().to_string(),
                });
                Standing::Hosting
            }
            Line::Client(client) => match client.connection() {
                Connection::Ended(why) => {
                    meet.why = Some(why);
                    Standing::Ended
                }
                Connection::Joining => Standing::Joining,
                _ => Standing::Playing,
            },
        };
        meet.invitation = invitation;
    }
}
