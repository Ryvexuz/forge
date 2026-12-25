//! Playing together: one game is the server and decides, the others show it and send input.
//!
//! `docs/NETWORK.md` explains the design. [`Server`] and [`Client`] are the two ends, everything
//! else is what they share.

pub(super) mod apart;
pub(super) mod client;
mod clock;
#[cfg(test)]
mod hostile;
pub(super) mod party;
pub(super) mod past;
mod pushed;
pub(super) mod server;
mod settings;
mod slack;
pub(super) mod state;
pub(super) mod wire;

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Duration;

use foundation::sha256::Sha256Hasher;
use game_net::{Link, PublicKey, ServerKey};

use super::project::LoadedLevel;

pub use settings::{NETWORK_FILE, NetSettings};

/// What a game is for other computers.
#[derive(Default)]
pub enum Role {
    #[default]
    Alone,
    Host(HostOptions),
    Join(JoinOptions),
}

pub struct HostOptions {
    pub link: Box<dyn Link>,
    /// Players who know the public half can be sure that they reach this very server.
    pub key: ServerKey,
    /// Of the player at this computer. `None` is a dedicated server, where nobody plays.
    pub player: Option<String>,
    /// Instead of the project's `network.toml`.
    pub settings: Option<NetSettings>,
    /// Fixed random numbers for repeatable tests.
    pub seed: Option<u64>,
}

pub struct JoinOptions {
    pub link: Box<dyn Link>,
    pub server: SocketAddr,
    /// Without it, somebody between the two computers could pretend to be the server.
    pub key: Option<PublicKey>,
    pub name: String,
    /// Proves to servers that a player who comes back is the same. Never leaves this computer.
    pub secret: [u8; 32],
    pub seed: Option<u64>,
}

/// What this game has to do with others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Alone,
    Hosting,
    /// Looking for the server or loading its level.
    Joining,
    Playing,
    /// Why the server is gone. The game stands still.
    Ended(String),
}

/// How well a client does, counted since it joined.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NetReport {
    pub ping: Duration,
    /// Steps that the own player is ahead of the server, and the others behind it.
    pub ahead: f64,
    pub behind: f64,
    pub snapshots: u64,
    /// Bytes from the server and to it, without the headers of UDP and IP.
    pub received: u64,
    pub sent: u64,
    /// Steps whose outcome came back from the server and could be compared.
    pub compared: u64,
    /// How often the server saw a step differently.
    pub corrections: u64,
    /// By how many metres, all together and at most.
    pub corrected: f64,
    pub worst: f64,
    /// Steps that were played again for that and for what follows.
    pub replayed: u64,
    /// The same for things that the own player pushes, which fall here ahead of the server.
    pub pushed_compared: u64,
    pub pushed_corrections: u64,
    pub pushed_corrected: f64,
    pub pushed_worst: f64,
    /// The same for the cars of others near to that of the player.
    pub rivals_compared: u64,
    pub rivals_corrections: u64,
    pub rivals_corrected: f64,
    pub rivals_worst: f64,
}

/// Both sides need the same files, so both sides say what theirs are. A level lists the size and
/// hash of every asset.
fn fingerprint(level: &LoadedLevel) -> Result<[u8; 32], String> {
    let known = level.fingerprint;
    known.ok_or_else(|| "it was not loaded for several players".to_owned())
}

/// What a server knows a player by. Another server gets another one, so that it cannot pretend to
/// be the player.
fn identity(secret: &[u8; 32], server: &PublicKey) -> wire::Identity {
    let mut hash = Sha256Hasher::new();
    hash.update(b"forge player\0");
    hash.update(secret);
    hash.update(&server.0);
    hash.finalize()
}

/// Takes the first thing out of a queue if it is the right one.
fn take_first<T>(queue: &mut VecDeque<T>, right: impl FnOnce(&T) -> bool) -> Option<T> {
    queue
        .front()
        .is_some_and(right)
        .then(|| queue.pop_front())?
}
