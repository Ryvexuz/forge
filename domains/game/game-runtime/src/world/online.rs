//! Hosting and joining from the command line: addresses, keys and a server without a window.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead as _, ErrorKind, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use foundation::sha256::Sha256Hasher;
use game_net::{Conditions, Link, PublicKey, ServerKey, Shaped, UdpLink, random_secret};
use game_script::GameHost as _;

use super::game::{Game, GameOptions};
use super::net::{HostOptions, JoinOptions, Role};
use super::run::{Source, print_log};
use super::saves::{Saves, user_folder};
use super::state::STEP;
use super::window::seed;

/// Where servers listen if nothing else is said.
pub const USUAL_PORT: u16 = 7777;
/// The secret half of a server's key and the secret of a player, in the folder of the game.
const SERVER_KEY: &str = "server.key";
const PLAYER_KEY: &str = "player.key";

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
    pub(super) fn role(&self, folder: &Path) -> Result<Role, String> {
        let name = self.name.clone().unwrap_or_else(|| "Player".to_owned());
        match &self.company {
            Company::Alone => Ok(Role::Alone),
            Company::Host(at) => Ok(Role::Host(self.host(*at, folder, Some(name))?)),
            Company::Join(address) => {
                let (server, key) = find(address)?;
                // Nothing outside can reach a socket that only talks to this computer.
                let here: IpAddr = match (server.ip(), server.ip().is_loopback()) {
                    (IpAddr::V4(_), true) => Ipv4Addr::LOCALHOST.into(),
                    (IpAddr::V4(_), false) => Ipv4Addr::UNSPECIFIED.into(),
                    (IpAddr::V6(_), true) => Ipv6Addr::LOCALHOST.into(),
                    (IpAddr::V6(_), false) => Ipv6Addr::UNSPECIFIED.into(),
                };
                // Several players can use one computer, if their names differ.
                let mut secret = Sha256Hasher::new();
                secret.update(&player_secret(&folder.join(PLAYER_KEY))?);
                secret.update(name.as_bytes());
                Ok(Role::Join(JoinOptions {
                    link: self.link((here, 0).into())?,
                    server,
                    key,
                    name,
                    secret: secret.finalize(),
                    seed: None,
                }))
            }
        }
    }

    /// `player` is whoever plays at this computer.
    fn host(
        &self,
        at: SocketAddr,
        folder: &Path,
        player: Option<String>,
    ) -> Result<HostOptions, String> {
        Ok(HostOptions {
            link: self.link(at)?,
            key: server_key(&folder.join(SERVER_KEY))?,
            player,
            settings: None,
            seed: None,
        })
    }

    fn link(&self, at: SocketAddr) -> Result<Box<dyn Link>, String> {
        let link = UdpLink::bind(at).map_err(|e| format!("the address {at}: {e}"))?;
        Ok(match self.conditions {
            Some(conditions) => Box::new(Shaped::new(link, conditions, seed())),
            None => Box::new(link),
        })
    }
}

/// Reads `address[:port][#key]`.
fn find(text: &str) -> Result<(SocketAddr, Option<PublicKey>), String> {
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
    let options = GameOptions {
        saves: Saves::open(&folder, slot)?,
        seed: seed(),
        role: Role::Host(online.host(at, &folder, None)?),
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
