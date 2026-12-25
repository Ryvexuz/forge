//! Connections between the computers of a multiplayer game.
//!
//! An [`Endpoint`] talks to any number of peers over a [`Link`], which is a UDP socket
//! ([`UdpLink`]) or an address in a simulated network ([`SimNet`]). Each peer has reliable, ordered
//! lanes and an unreliable channel. Everything is encrypted, and a server answers an address only
//! after that address has proved that it can receive packets.
//!
//! The protocol is QUIC, from `quinn-proto`. That crate does no input or output and reads no clock,
//! so the caller says what time it is and a simulated network can run faster than a real one.
//!
//! ```
//! use std::time::Duration;
//! use game_net::{Channel, Conditions, Config, Endpoint, Event, ServerKey, SimNet};
//!
//! let net = SimNet::new(1, Conditions { delay: Duration::from_millis(50), ..Conditions::default() });
//! let key = ServerKey::generate().unwrap();
//! let mut server = Endpoint::listen(net.link(1), &key, Config::default()).unwrap();
//! let mut client = Endpoint::dial(net.link(2), Config::default()).unwrap();
//! let peer = client.connect(Duration::ZERO, server.address(), Some(key.public())).unwrap();
//! client.send(peer, Channel::Reliable(0), b"hello").unwrap();
//! let heard = (0..1000).any(|ms| {
//!     let now = Duration::from_millis(ms);
//!     let events = server.update(now);
//!     server.flush(now);
//!     client.update(now);
//!     client.flush(now);
//!     events.iter().any(|e| matches!(e, Event::Message { data, .. } if &data[..] == b"hello"))
//! });
//! assert!(heard);
//! ```

mod bits;
mod endpoint;
mod key;
mod link;
mod rate;
mod sim;
mod split;

pub use bits::{BitReader, BitWriter, OutOfBits};
pub use bytes::Bytes;
pub use endpoint::{
    Channel, Config, ConnectError, Endpoint, Event, LANES, PeerId, PeerStats, Reason, SendError,
};
pub use key::{PublicKey, ServerKey, random_secret};
pub use link::{Link, UdpLink};
pub use rate::Rate;
pub use sim::{Conditions, Shaped, SimLink, SimNet};
