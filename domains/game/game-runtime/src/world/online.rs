//! Hosting and joining from the command line: addresses, keys and a server without a window.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead as _, ErrorKind, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use foundation::sha256::Sha256Hasher;
use game_net::{Conditions, Link, PublicKey, ServerKey, Shaped, UdpLink, random_secret};
use game_script::{FoundGame, GameHost as _, HostWish};

use super::game::{Game, GameOptions};
use super::meet::Doors;
use super::nearby::{Beacon, Card, Seeker, Sign};
use super::net::{Connection, HostOptions, JoinOptions, Role};
use super::run::{SmokeReport, Source, Watch, print_log};
use super::saves::{Saves, user_folder};
use super::state::STEP;
use super::window::seed;

/// Where servers listen if nothing else is said.
pub const USUAL_PORT: u16 = 7777;
/// The secret half of a server's key and the secret of a player, in the folder of the game.
const SERVER_KEY: &str = "server.key";
const PLAYER_KEY: &str = "player.key";
/// How long somebody may take to get into a game when nobody watches.
const JOIN_TIME: Duration = Duration::from_secs(60);

/// Who a game started by `broadsword-game` plays with.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Company {
    #[default]
    Alone,
    /// Others can join at this address.
    Host(SocketAddr),
    /// `address`, `address:port`, or either with `#` and the key of the server.
    Join(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Online {
    pub company: Company,
    /// How others see this player.
    pub name: Option<String>,
    /// Makes the line worse, to try a game under bad conditions.
    pub conditions: Option<Conditions>,
}

impl Online {
    /// `folder` is where the keys of this player are. Without one they are new every time.
    pub(super) fn ways(&self, game: &str, folder: Option<&Path>) -> Ways {
        Ways {
            game: game.to_owned(),
            folder: folder.map(Path::to_owned),
            name: self.name.clone(),
            conditions: self.conditions,
            sign: Sign::default(),
            card: None,
            seeker: None,
        }
    }

    pub(super) fn role(&self, ways: &mut Ways) -> Result<Role, String> {
        match &self.company {
            Company::Alone => Ok(Role::Alone),
            Company::Host(at) => {
                let name = ways.name_or(None);
                Ok(Role::Host(ways.open(*at, Some(name), false)?))
            }
            Company::Join(address) => {
                let (server, key) = find(address)?;
                Ok(Role::Join(ways.join(server, key, None)?))
            }
        }
    }
}

/// UDP and the keys in the folder of the game.
pub(super) struct Ways {
    game: String,
    folder: Option<PathBuf>,
    /// Of the player here, if a script does not say another one.
    name: Option<String>,
    conditions: Option<Conditions>,
    /// What those get to know who look for games.
    sign: Sign,
    /// What is on it, without what changes.
    card: Option<Card>,
    seeker: Option<Seeker>,
}

impl Ways {
    fn name_or(&self, name: Option<String>) -> String {
        let name = name.or_else(|| self.name.clone());
        name.unwrap_or_else(|| "Player".to_owned())
    }

    /// `player` is whoever plays at this computer.
    fn open(
        &mut self,
        at: SocketAddr,
        player: Option<String>,
        hidden: bool,
    ) -> Result<HostOptions, String> {
        let key = match &self.folder {
            Some(folder) => server_key(&folder.join(SERVER_KEY))?,
            None => ServerKey::generate()?,
        };
        self.sign = Sign::default();
        let link = self.link(at, Some(self.sign.clone()))?;
        self.card = (!hidden).then(|| Card {
            key: key.public(),
            name: player.clone().unwrap_or_default(),
            level: String::new(),
            players: 0,
            most: 0,
        });
        Ok(HostOptions {
            link,
            key,
            player,
            settings: None,
            seed: None,
        })
    }

    fn link(&self, at: SocketAddr, sign: Option<Sign>) -> Result<Box<dyn Link>, String> {
        let link = UdpLink::bind(at).map_err(|e| match e.kind() {
            ErrorKind::AddrInUse => {
                format!("the address {at} is already used by another game or program")
            }
            _ => format!("the address {at}: {e}"),
        })?;
        let mut link: Box<dyn Link> = Box::new(link);
        if let Some(sign) = sign {
            link = Box::new(Beacon::new(link, &self.game, sign));
        }
        Ok(match self.conditions {
            Some(conditions) => Box::new(Shaped::new(link, conditions, seed())),
            None => link,
        })
    }
}

impl Doors for Ways {
    fn host(&mut self, wish: &HostWish) -> Result<HostOptions, String> {
        let at = (Ipv4Addr::UNSPECIFIED, wish.port.unwrap_or(USUAL_PORT)).into();
        let name = self.name_or(wish.name.clone());
        self.open(at, Some(name), wish.hidden)
    }

    fn join(
        &mut self,
        server: SocketAddr,
        key: Option<PublicKey>,
        name: Option<String>,
    ) -> Result<JoinOptions, String> {
        // Nothing outside can reach a socket that only talks to this computer.
        let here: IpAddr = match (server.ip(), server.ip().is_loopback()) {
            (IpAddr::V4(_), true) => Ipv4Addr::LOCALHOST.into(),
            (IpAddr::V4(_), false) => Ipv4Addr::UNSPECIFIED.into(),
            (IpAddr::V6(_), true) => Ipv6Addr::LOCALHOST.into(),
            (IpAddr::V6(_), false) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let own = match &self.folder {
            Some(folder) => player_secret(&folder.join(PLAYER_KEY))?,
            None => random_secret()?.to_vec(),
        };
        let name = self.name_or(name);
        // Several players can use one computer, if their names differ.
        let mut secret = Sha256Hasher::new();
        secret.update(&own);
        secret.update(name.as_bytes());
        Ok(JoinOptions {
            link: self.link((here, 0).into(), None)?,
            server,
            key,
            name,
            secret: secret.finalize(),
            seed: None,
        })
    }

    fn seen_as(&self, own: SocketAddr) -> SocketAddr {
        if !own.ip().is_unspecified() {
            return own;
        }
        (
            own_address().unwrap_or(Ipv4Addr::LOCALHOST.into()),
            own.port(),
        )
            .into()
    }

    fn tell(&mut self, level: &str, players: usize, most: usize) {
        let card = self.card.as_ref().map(|card| Card {
            level: level.to_owned(),
            players,
            most,
            ..card.clone()
        });
        self.sign.replace(card);
    }

    fn nearby(&mut self) -> Vec<FoundGame> {
        if self.seeker.is_none() {
            // Without a socket there is nothing to find. It may work later.
            self.seeker = Seeker::everywhere(&self.game, USUAL_PORT).ok();
        }
        self.seeker.as_mut().map(Seeker::look).unwrap_or_default()
    }
}

/// Where this computer is in its network. Choosing a way to somewhere else says it without sending
/// anything. The address is one that is kept for examples.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let here = socket.local_addr().ok()?.ip();
    Some(here).filter(|here| !here.is_unspecified())
}

/// Reads `address[:port][#key]`.
pub(super) fn find(text: &str) -> Result<(SocketAddr, Option<PublicKey>), String> {
    let (address, key) = match text.split_once('#') {
        Some((address, key)) => (address, Some(key.parse()?)),
        None => (text, None),
    };
    let bare: Option<IpAddr> = address.trim_matches(['[', ']']).parse().ok();
    let port = address.rsplit_once(':').map(|(_, port)| port);
    let found = match (bare, port) {
        (Some(ip), _) => return Ok(((ip, USUAL_PORT).into(), key)),
        (None, Some(port)) if port.parse::<u16>().is_ok() => address.to_socket_addrs(),
        _ => (address, USUAL_PORT).to_socket_addrs(),
    };
    let mut found = found.map_err(|e| format!("the server `{address}` was not found: {e}"))?;
    let first = found.next();
    let first = first.ok_or_else(|| format!("the server `{address}` was not found"))?;
    Ok((first, key))
}

/// What players type to join.
pub fn invitation(address: SocketAddr, key: PublicKey) -> String {
    format!("{address}#{key}")
}

/// A file that only this user can read. It is made with `new` if there is none.
fn secret_file(path: &Path, new: fn() -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    let shown = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    match fs::read_to_string(path) {
        Ok(text) => {
            let text = text.trim();
            let digits = text.as_bytes().chunks(2).map(|pair| {
                let pair = std::str::from_utf8(pair)
                    .ok()
                    .filter(|pair| pair.len() == 2)?;
                u8::from_str_radix(pair, 16).ok()
            });
            digits
                .collect::<Option<_>>()
                .ok_or_else(|| shown(&"this is no key. Move the file away to get a new one"))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let secret = new()?;
            let mut text = String::new();
            for byte in &secret {
                let _ = write!(text, "{byte:02x}");
            }
            if let Some(folder) = path.parent() {
                fs::create_dir_all(folder).map_err(|e| shown(&e))?;
            }
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let written = options
                .open(path)
                .and_then(|mut file| writeln!(file, "{text}"));
            match written {
                Ok(()) => Ok(secret),
                // Another copy of the game was faster.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    secret_file(path, || Err("it comes and goes".to_owned()))
                }
                Err(error) => Err(shown(&error)),
            }
        }
        Err(error) => Err(shown(&error)),
    }
}

fn server_key(path: &Path) -> Result<ServerKey, String> {
    let secret = secret_file(path, || Ok(ServerKey::generate()?.secret().to_vec()))?;
    ServerKey::from_secret(&secret).map_err(|e| format!("{}: {e}", path.display()))
}

fn player_secret(path: &Path) -> Result<Vec<u8>, String> {
    secret_file(path, || Ok(random_secret()?.to_vec()))
}

/// Tells on the command line where players can join.
pub(super) fn announce(game: &Game) {
    if let Some((address, key)) = game.server_address() {
        println!("listening: {}", invitation(address, key));
    }
}

/// Runs a server without a window, sound or a player of its own, until `stop` is typed. The saved
/// game is the file `slot`, as in [`super::play`].
pub fn serve(source: Source<'_>, slot: &str, online: &Online) -> Result<(), String> {
    let Company::Host(at) = online.company else {
        return Err("a server needs an address to listen at".to_owned());
    };
    let (project, name) = source.open(true)?;
    let folder = user_folder(|key| std::env::var_os(key), &name)?;
    let mut ways = online.ways(&name, Some(&folder));
    let options = GameOptions {
        saves: Saves::open(&folder, slot)?,
        seed: seed(),
        role: Role::Host(ways.open(at, None, false)?),
        doors: Some(Box::new(ways)),
        smooth: true,
        ..GameOptions::default()
    };
    let mut game = Game::new(project, options)?;
    announce(&game);
    println!("type `stop` to end the server");
    let (typed, orders) = mpsc::channel();
    std::thread::spawn(move || {
        // A server that runs in the background has nothing to read and goes on without.
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if typed.send(line).is_err() {
                return;
            }
        }
    });
    let result = keep_time(&mut game, &orders);
    let saved = game.save();
    game.leave_and_wait();
    result.and(saved)
}

fn keep_time(game: &mut Game, orders: &mpsc::Receiver<String>) -> Result<(), String> {
    let step = Duration::from_secs_f64(STEP);
    let mut last = Instant::now();
    let mut due = last;
    let mut players = Vec::new();
    loop {
        let now = Instant::now();
        game.frame((now - last).as_secs_f64())?;
        last = now;
        print_log(game, "");
        game.take_faults();
        let here = names(game);
        for (player, name) in here.iter().filter(|line| !players.contains(*line)) {
            println!("player {player} is here: {name}");
        }
        for (player, name) in players.iter().filter(|line| !here.contains(line)) {
            println!("player {player} is gone: {name}");
        }
        players = here;
        match orders.try_recv() {
            Ok(order) if order.trim() == "stop" => return Ok(()),
            Ok(order) => println!("there is no order `{}`, only `stop`", order.escape_debug()),
            Err(_) => {}
        }
        due += step;
        match due.checked_duration_since(Instant::now()) {
            Some(rest) => std::thread::sleep(rest),
            // Too late to make up for.
            None => due = Instant::now(),
        }
    }
}

/// Plays `frames` frames with others in real time, without a window, input or sound. They are
/// counted from when the game has begun, and end early if a script ends the program. Nothing is
/// saved.
pub fn attend(source: Source<'_>, frames: usize, online: &Online) -> Result<SmokeReport, String> {
    let (project, name) = source.open(true)?;
    let mut ways = online.ways(&name, None);
    let options = GameOptions {
        role: online.role(&mut ways)?,
        doors: Some(Box::new(ways)),
        smooth: true,
        ..GameOptions::default()
    };
    let mut game = Game::new(project, options)?;
    announce(&game);
    let mut watch = Watch::default();
    let step = Duration::from_secs_f64(STEP);
    let start = Instant::now();
    let mut last = start;
    let mut frame = 0;
    let result = loop {
        let now = Instant::now();
        let passed = game.frame((now - last).as_secs_f64());
        last = now;
        if let Err(error) = passed.and_then(|_| watch.look(&mut game, frame)) {
            break Err(error);
        }
        match game.connection() {
            Connection::Ended(why) => break Err(format!("the connection has ended: {why}")),
            Connection::Joining if now - start > JOIN_TIME => {
                break Err("the server does not let this player in".to_owned());
            }
            Connection::Joining => {}
            _ => frame += 1,
        }
        if frame >= frames || game.wants_to_quit() {
            break Ok(());
        }
        std::thread::sleep((now + step).saturating_duration_since(Instant::now()));
    };
    let report = watch.report(&game, frame);
    game.leave_and_wait();
    result.map(|()| report)
}

/// Everybody who is connected.
fn names(game: &Game) -> Vec<(u32, String)> {
    let world = game.world();
    let players = world.players().into_iter();
    let known = players.filter_map(|player| Some((player, world.player(player)?)));
    known
        .filter(|(_, info)| info.connected)
        .map(|(player, info)| (player, info.name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_may_have_a_port_and_a_key() {
        let key = PublicKey([0xab; 32]);
        let at = |text: &str| find(text).map(|(at, key)| (at.to_string(), key));
        let plain = |text: &str| Ok((text.to_owned(), None));
        assert_eq!(at("127.0.0.1"), plain("127.0.0.1:7777"));
        assert_eq!(at("127.0.0.1:81"), plain("127.0.0.1:81"));
        assert_eq!(at("::1"), plain("[::1]:7777"));
        assert_eq!(at("[::1]:81"), plain("[::1]:81"));
        let text = invitation("127.0.0.1:9".parse().unwrap(), key);
        assert_eq!(at(&text), Ok(("127.0.0.1:9".to_owned(), Some(key))));
        assert!(at("127.0.0.1#12").unwrap_err().contains("64 hexadecimal"));
        assert!(at("127.0.0.1:99999").is_err());
    }

    #[test]
    fn keys_stay_the_same_and_belong_to_one_user() {
        let folder = std::env::temp_dir().join(format!("forge-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let (server, player) = (folder.join(SERVER_KEY), folder.join(PLAYER_KEY));
        let key = server_key(&server).unwrap().public();
        assert_eq!(server_key(&server).unwrap().public(), key);
        let secret = player_secret(&player).unwrap();
        assert_eq!(player_secret(&player).unwrap(), secret);
        assert_eq!(secret.len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&server).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::write(&server, "12 no key").unwrap();
        assert!(server_key(&server).unwrap_err().contains("server.key"));
        fs::remove_dir_all(&folder).unwrap();
    }
}
