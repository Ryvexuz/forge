//! Finding games in the local network.
//!
//! Whoever looks asks everybody there at the usual port, and a game that is hosted answers from the
//! same socket that it plays over. Nothing goes beyond the local network, and nobody sends anything
//! without being asked.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::rc::Rc;
use std::time::{Duration, Instant};

use foundation::sha256::sha256;
use game_net::{Link, PublicKey};
use game_script::FoundGame;

use super::net::wire::clean_name;

const QUESTION: &[u8; 8] = b"\0FORGE?1";
const ANSWER: &[u8; 8] = b"\0FORGE!1";
/// Of every question. An answer is never longer, so that nobody can use games to flood others.
const LENGTH: usize = 256;
const HEAD: usize = 16;
/// Bytes of a name in an answer.
const MOST_TEXT: usize = 90;
/// Between two questions.
const ASK_EVERY: Duration = Duration::from_secs(1);
/// A game that has not answered for this long is gone.
const FORGET: Duration = Duration::from_millis(3_500);
/// Answers in one second.
const MOST_ANSWERS: u32 = 50;
const MOST_FOUND: usize = 64;

/// What a game says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Card {
    pub key: PublicKey,
    /// Of the player who hosts it.
    pub name: String,
    pub level: String,
    pub players: usize,
    pub most: usize,
}

/// Tells games apart, so that nobody finds one that they do not have.
fn mark(game: &str) -> [u8; 8] {
    let hash = sha256(game.as_bytes());
    std::array::from_fn(|i| hash[i])
}

fn head(kind: &[u8; 8], game: &str) -> Vec<u8> {
    [kind.as_slice(), &mark(game)].concat()
}

fn question(game: &str) -> Vec<u8> {
    let mut out = head(QUESTION, game);
    out.resize(LENGTH, 0);
    out
}

/// As much of a text as fits.
fn cut(text: &str) -> &str {
    let mut end = text.len().min(MOST_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Card {
    fn write(&self, game: &str) -> Vec<u8> {
        let mut out = head(ANSWER, game);
        out.extend(self.key.0);
        for count in [self.players, self.most] {
            out.extend(u16::try_from(count).unwrap_or(u16::MAX).to_le_bytes());
        }
        for text in [&self.name, &self.level] {
            let text = cut(text);
            out.push(text.len() as u8);
            out.extend(text.as_bytes());
        }
        out
    }

    /// Whatever comes from the network may be nonsense.
    fn read(data: &[u8], game: &str) -> Option<Self> {
        let rest = data.strip_prefix(head(ANSWER, game).as_slice())?;
        let (key, rest) = rest.split_first_chunk::<32>()?;
        let (players, rest) = rest.split_first_chunk::<2>()?;
        let (most, rest) = rest.split_first_chunk::<2>()?;
        let text = |data: &'_ [u8]| -> Option<(String, usize)> {
            let length = usize::from(*data.first()?);
            let text = std::str::from_utf8(data.get(1..=length)?).ok()?;
            Some((text.to_owned(), 1 + length))
        };
        let (name, end) = text(rest)?;
        let (level, _) = text(rest.get(end..)?)?;
        Some(Self {
            key: PublicKey(*key),
            name: if name.is_empty() {
                name
            } else {
                clean_name(&name)
            },
            level: clean_name(&level),
            players: u16::from_le_bytes(*players).into(),
            most: u16::from_le_bytes(*most).into(),
        })
    }
}

/// The card of a game that is hosted, or nothing while it does not want to be found.
pub(super) type Sign = Rc<RefCell<Option<Card>>>;

/// Answers questions that arrive at the socket of a game. Everything else goes through.
pub(super) struct Beacon {
    link: Box<dyn Link>,
    game: String,
    sign: Sign,
    second: Duration,
    answers: u32,
}

impl Beacon {
    pub fn new(link: Box<dyn Link>, game: &str, sign: Sign) -> Self {
        Self {
            link,
            game: game.to_owned(),
            sign,
            second: Duration::ZERO,
            answers: 0,
        }
    }

    fn answer(&mut self, now: Duration, to: SocketAddr) {
        if now.saturating_sub(self.second) >= Duration::from_secs(1) {
            self.second = now;
            self.answers = 0;
        }
        self.answers += 1;
        if self.answers > MOST_ANSWERS {
            return;
        }
        let text = self.sign.borrow().as_ref().map(|c| c.write(&self.game));
        if let Some(text) = text {
            self.link.send(now, to, &text);
        }
    }
}

impl Link for Beacon {
    fn address(&self) -> SocketAddr {
        self.link.address()
    }

    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]) {
        self.link.send(now, to, data);
    }

    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        loop {
            let (length, from) = self.link.receive(now, buffer)?;
            let data = &buffer[..length];
            if !data.starts_with(QUESTION) {
                return Some((length, from));
            }
            if length == LENGTH && data[8..HEAD] == mark(&self.game) {
                self.answer(now, from);
            }
        }
    }

    fn is_empty_at(&mut self, now: Duration, address: SocketAddr) -> bool {
        self.link.is_empty_at(now, address)
    }
}

/// Looks for games while somebody asks what there is.
pub(super) struct Seeker {
    socket: UdpSocket,
    game: String,
    places: Vec<SocketAddr>,
    asked: Option<Instant>,
    found: BTreeMap<[u8; 32], (SocketAddr, Card, Instant)>,
}

impl Seeker {
    /// Everybody in the local network, and this computer, which may have no network.
    pub fn everywhere(game: &str, port: u16) -> std::io::Result<Self> {
        let places = [Ipv4Addr::BROADCAST, Ipv4Addr::LOCALHOST];
        Self::new(game, places.map(|place| (place, port).into()).into())
    }

    pub fn new(game: &str, places: Vec<SocketAddr>) -> std::io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_nonblocking(true)?;
        socket.set_broadcast(true)?;
        Ok(Self {
            socket,
            game: game.to_owned(),
            places,
            asked: None,
            found: BTreeMap::new(),
        })
    }

    pub fn look(&mut self) -> Vec<FoundGame> {
        let now = Instant::now();
        if self.asked.is_none_or(|asked| now - asked >= ASK_EVERY) {
            self.asked = Some(now);
            for place in &self.places {
                // Without a network there is nobody to find.
                let _ = self.socket.send_to(&question(&self.game), place);
            }
        }
        let mut buffer = [0; LENGTH];
        for _ in 0..MOST_FOUND {
            let (length, from) = match self.socket.recv_from(&mut buffer) {
                Ok(packet) => packet,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => continue,
            };
            if let Some(card) = Card::read(&buffer[..length], &self.game)
                && (self.found.len() < MOST_FOUND || self.found.contains_key(&card.key.0))
            {
                // It may answer at several addresses, and the first one works.
                let from = self.found.get(&card.key.0).map_or(from, |(at, ..)| *at);
                self.found.insert(card.key.0, (from, card, now));
            }
        }
        self.found.retain(|_, (_, _, at)| now - *at < FORGET);
        let found = self.found.values().map(|(from, card, _)| FoundGame {
            address: super::online::invitation(*from, card.key),
            name: card.name.clone(),
            level: card.level.clone(),
            players: card.players,
            most: card.most,
        });
        found.collect()
    }
}

#[cfg(test)]
mod tests {
    use game_net::UdpLink;

    use super::*;

    fn card() -> Card {
        Card {
            key: PublicKey([7; 32]),
            name: "Ada".to_owned(),
            level: "yard".to_owned(),
            players: 2,
            most: 4,
        }
    }

    #[test]
    fn a_card_is_read_as_it_was_written_and_nonsense_is_not() {
        let long = Card {
            name: "ä".repeat(200),
            level: "x".repeat(200),
            ..card()
        };
        let data = long.write("game");
        assert!(data.len() <= LENGTH, "{}", data.len());
        assert!(Card::read(&data, "game").unwrap().level.starts_with("xxx"));
        let data = card().write("game");
        assert_eq!(Card::read(&data, "game"), Some(card()));
        assert_eq!(Card::read(&data, "another"), None);
        for length in 0..data.len() {
            assert_eq!(Card::read(&data[..length], "game"), None);
        }
    }

    #[test]
    fn a_hosted_game_is_found_and_other_packets_get_through() {
        let link = UdpLink::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let at = link.address();
        let sign = Sign::default();
        let mut beacon = Beacon::new(Box::new(link), "game", sign.clone());
        let mut seeker = Seeker::new("game", vec![at]).unwrap();
        let mut other = Seeker::new("another", vec![at]).unwrap();
        let mut buffer = [0; 1500];
        let mut until = |seeker: &mut Seeker, times: usize| {
            for _ in 0..times {
                let found = seeker.look();
                if !found.is_empty() {
                    return found;
                }
                assert_eq!(beacon.receive(Duration::ZERO, &mut buffer), None);
                std::thread::sleep(Duration::from_millis(5));
            }
            Vec::new()
        };
        assert!(until(&mut seeker, 20).is_empty(), "it is hidden");
        *sign.borrow_mut() = Some(card());
        assert!(until(&mut other, 20).is_empty(), "that is another game");
        let found = until(&mut seeker, 600);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].address, format!("{at}#{}", card().key));
        assert_eq!((found[0].players, found[0].most), (2, 4));

        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.send_to(b"hello", at).unwrap();
        let start = Instant::now();
        let got = loop {
            if let Some(got) = beacon.receive(Duration::ZERO, &mut buffer) {
                break got;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
        };
        assert_eq!(got, (5, socket.local_addr().unwrap()));
    }
}
