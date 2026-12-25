//! Where packets go and come from.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

/// Sends and receives single packets, which may get lost, come twice or in another order.
pub trait Link {
    fn address(&self) -> SocketAddr;
    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]);
    /// Fills `buffer` with the next packet that has arrived by `now`.
    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)>;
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
}

/// A UDP socket that never waits.
#[derive(Debug)]
pub struct UdpLink {
    socket: UdpSocket,
    address: SocketAddr,
}

impl UdpLink {
    /// Port 0 takes any free one.
    pub fn bind(address: SocketAddr) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(address)?;
        socket.set_nonblocking(true)?;
        let address = socket.local_addr()?;
        Ok(Self { socket, address })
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
}
