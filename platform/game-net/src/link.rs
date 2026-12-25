//! Where packets go and come from.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::Duration;

/// Sends and receives single packets, which may get lost, come twice or in another order.
pub trait Link {
    fn address(&self) -> SocketAddr;
    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]);
    /// Fills `buffer` with the next packet that has arrived by `now`.
    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)>;

    /// Whether it is certain that no program listens at an address any more. It takes several calls
    /// to find out, and most of the time there is no way to know.
    fn is_empty_at(&mut self, now: Duration, address: SocketAddr) -> bool {
        let _ = (now, address);
        false
    }
}

impl<L: Link + ?Sized> Link for Box<L> {
    fn address(&self) -> SocketAddr {
        (**self).address()
    }

    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]) {
        (**self).send(now, to, data);
    }

    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        (**self).receive(now, buffer)
    }

    fn is_empty_at(&mut self, now: Duration, address: SocketAddr) -> bool {
        (**self).is_empty_at(now, address)
    }
}

/// Time between two questions of a [`Probe`].
const ASK_EVERY: Duration = Duration::from_millis(250);
/// Refusals before a probe believes them.
const REFUSALS: u32 = 3;

/// Asks a computer whether anybody listens at a port. If not, most systems say so, but they tell it
/// only to a socket that is tied to that address, which the one of the game is not.
#[derive(Debug)]
struct Probe {
    socket: UdpSocket,
    address: SocketAddr,
    asked: Duration,
    refused: u32,
}

impl Probe {
    fn new(now: Duration, address: SocketAddr) -> std::io::Result<Self> {
        let any: SocketAddr = match address {
            SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
            SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
        };
        let socket = UdpSocket::bind(any)?;
        socket.set_nonblocking(true)?;
        socket.connect(address)?;
        let _ = socket.send(&[0]);
        Ok(Self {
            socket,
            address,
            asked: now,
            refused: 0,
        })
    }

    fn ask(&mut self, now: Duration) {
        if now.saturating_sub(self.asked) < ASK_EVERY {
            return;
        }
        self.asked = now;
        let refused = |error: &std::io::Error| {
            matches!(
                error.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
            )
        };
        let heard = self.socket.recv(&mut [0; 16]);
        // Sending reports the answer to an earlier packet, too.
        let sent = self.socket.send(&[0]);
        if heard.as_ref().is_err_and(refused) || sent.as_ref().is_err_and(refused) {
            self.refused += 1;
        }
    }
}

/// A UDP socket that never waits.
#[derive(Debug)]
pub struct UdpLink {
    socket: UdpSocket,
    address: SocketAddr,
    probe: Option<Probe>,
}

impl UdpLink {
    /// Port 0 takes any free one.
    pub fn bind(address: SocketAddr) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(address)?;
        socket.set_nonblocking(true)?;
        let address = socket.local_addr()?;
        Ok(Self {
            socket,
            address,
            probe: None,
        })
    }
}

impl Link for UdpLink {
    fn address(&self) -> SocketAddr {
        self.address
    }

    fn send(&mut self, _now: Duration, to: SocketAddr, data: &[u8]) {
        // A packet that cannot be sent is a lost packet, which the protocol handles.
        let _ = self.socket.send_to(data, to);
    }

    fn receive(&mut self, _now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        // Other errors concern single packets: Windows reports here that an earlier one found
        // nobody, or that one was too long. A few in a row are skipped.
        for _ in 0..16 {
            match self.socket.recv_from(buffer) {
                Ok(packet) => return Some(packet),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return None,
                Err(_) => {}
            }
        }
        None
    }

    fn is_empty_at(&mut self, now: Duration, address: SocketAddr) -> bool {
        // An old question says nothing about now.
        let fits = |probe: &&mut Probe| {
            probe.address == address && now.saturating_sub(probe.asked) < 4 * ASK_EVERY
        };
        if let Some(probe) = self.probe.as_mut().filter(fits) {
            probe.ask(now);
            return probe.refused >= REFUSALS;
        }
        self.probe = Probe::new(now, address).ok();
        false
    }
}
