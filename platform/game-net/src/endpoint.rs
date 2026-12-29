//! Peers, their channels, and what happens to them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use bytes::{Buf as _, Bytes, BytesMut};
use quinn_proto::congestion::{Controller, ControllerFactory, NewReno, NewRenoConfig};
use quinn_proto::{
    ConnectionError, ConnectionHandle, DatagramEvent, Dir, IdleTimeout, Incoming, ReadError,
    ReadableError, StreamEvent, StreamId, TimeSource, TransportConfig, TransportErrorCode, VarInt,
    WriteError,
};

use crate::key::{PublicKey, ServerKey, client_config, server_config};
use crate::link::Link;
use crate::rate::Rate;
use crate::split::{Joiner, longest, split};

/// Reliable lanes. A long message holds up later ones in its own lane only.
pub const LANES: u8 = 4;
/// Longest packet that is ever sent or read. Every network has to let 1,200 bytes through.
const PACKET: usize = 1_500;
/// Packets read in one update. The rest waits for the next one.
const READ_AT_ONCE: usize = 8_192;
/// Bytes of a message's length in a lane.
const LENGTH: usize = 4;

/// Numbers are never used twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// Arrives, and in the order it was sent in the same lane, below [`LANES`].
    Reliable(u8),
    /// May get lost, come twice or in another order.
    Unreliable,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Peers a server takes at the same time.
    pub max_peers: usize,
    /// A peer that has not answered for this long is gone. It is asked every quarter of it.
    pub timeout: Duration,
    /// Longest reliable message.
    pub max_message: usize,
    /// Reliable bytes that may wait for a peer. One that falls behind further is dropped.
    pub max_backlog: usize,
    /// Bytes per second that a peer may send over a longer time. More ends the connection.
    pub max_receive_rate: f64,
    /// Bytes per second that are always sent when the game asks for it, even over a line that
    /// loses packets. The game has to keep its own budget below what players' lines can take.
    pub min_send_rate: u64,
    /// Fixed random numbers for repeatable tests. Leave it out in a game.
    pub seed: Option<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_peers: 64,
            timeout: Duration::from_secs(10),
            max_message: 256 * 1024,
            max_backlog: 1024 * 1024,
            max_receive_rate: 256.0 * 1024.0,
            min_send_rate: 256 * 1024,
            seed: None,
        }
    }
}

/// Why a connection ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The other side ended it and said why.
    Closed(String),
    /// Nothing came for too long, or nobody answers at the address.
    TimedOut,
    /// Nothing came for a while, and no program listens at the address of the server any more.
    Stopped,
    /// The server has no room, or no more time for new players right now.
    Full,
    /// Another server than expected answered.
    WrongKey,
    /// It sent more than it may.
    TooMuch,
    /// It takes messages more slowly than they come.
    TooSlow,
    /// It broke the rules of the protocol.
    Broken(String),
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed(why) if why.is_empty() => f.write_str("the other side left"),
            Self::Closed(why) => f.write_str(why),
            Self::TimedOut => f.write_str("there is no answer"),
            Self::Stopped => f.write_str("the server is not running any more"),
            Self::Full => f.write_str("the server is full"),
            Self::WrongKey => f.write_str("another server answers at this address"),
            Self::TooMuch => f.write_str("too much data"),
            Self::TooSlow => f.write_str("the connection is too slow"),
            Self::Broken(why) => write!(f, "the connection broke: {why}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connected {
        peer: PeerId,
        address: SocketAddr,
        /// Of the server, on the client's side.
        key: Option<PublicKey>,
    },
    Message {
        peer: PeerId,
        channel: Channel,
        data: Bytes,
    },
    /// The last event of a peer. Not sent for peers that [`Endpoint::disconnect`] ended.
    Disconnected { peer: PeerId, reason: Reason },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// There is no such peer, or its connection has ended.
    Gone,
    /// The message is longer than the channel takes.
    TooLong,
    /// The peer did not keep up and is dropped.
    TooSlow,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Gone => "the connection has ended",
            Self::TooLong => "the message is too long",
            Self::TooSlow => "the connection is too slow",
        })
    }
}

impl std::error::Error for SendError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectError(pub String);

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConnectError {}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeerStats {
    pub round_trip: Duration,
    pub packets_sent: u64,
    pub packets_lost: u64,
    /// With everything but the headers of UDP and IP.
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

/// One long message after another on a single QUIC stream.
#[derive(Default)]
struct Outgoing {
    stream: Option<StreamId>,
    waiting: VecDeque<Bytes>,
    bytes: usize,
}

#[derive(Default)]
struct IncomingLane {
    /// Known once the first byte is there.
    lane: Option<u8>,
    buffer: BytesMut,
}

struct Peer {
    handle: ConnectionHandle,
    connection: quinn_proto::Connection,
    connected: bool,
    /// The game has heard that it is gone.
    ended: bool,
    out: [Outgoing; LANES as usize],
    lanes: BTreeMap<StreamId, IncomingLane>,
    joiner: Joiner,
    next_split: u16,
    received: Rate,
    counted: u64,
    /// When something came for the last time.
    heard: Duration,
}

/// A server that said nothing for this long is asked in another way whether it still runs.
const QUIET: Duration = Duration::from_secs(1);

/// One side of any number of connections.
///
/// Call [`Self::update`] at the start of a step and [`Self::flush`] at its end.
pub struct Endpoint<L> {
    link: L,
    config: Config,
    /// Whether it is a client.
    dials: bool,
    transport: Arc<TransportConfig>,
    quic: quinn_proto::Endpoint,
    peers: BTreeMap<PeerId, Peer>,
    by_handle: BTreeMap<ConnectionHandle, PeerId>,
    next: u64,
    /// The moment that the caller calls zero.
    zero: Instant,
    /// When the last update was.
    now: Duration,
    /// The same for the tokens of those who want to come in.
    clock: Arc<Clock>,
    events: Vec<Event>,
    buffer: Vec<u8>,
}

/// The time of the caller. Without it, tokens would grow old by the clock of the computer, which
/// goes on while a game halts, and nobody who came just before that would get in.
struct Clock {
    zero: SystemTime,
    /// Nanoseconds since then.
    now: AtomicU64,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            zero: SystemTime::now(),
            now: AtomicU64::new(0),
        }
    }
}

impl TimeSource for Clock {
    fn now(&self) -> SystemTime {
        self.zero + Duration::from_nanos(self.now.load(Ordering::Relaxed))
    }
}

impl<L: Link> std::fmt::Debug for Endpoint<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("address", &self.link.address())
            .field("peers", &self.peers.len())
            .finish_non_exhaustive()
    }
}

impl<L: Link> Endpoint<L> {
    /// A server that others can connect to.
    pub fn listen(link: L, key: &ServerKey, config: Config) -> Result<Self, ConnectError> {
        let transport = transport(&config);
        let mut server = server_config(key).map_err(ConnectError)?;
        server.transport_config(transport.clone());
        // Packets of players who are not let in yet.
        server.max_incoming(256);
        server.incoming_buffer_size(16 * 1024);
        server.incoming_buffer_size_total(1024 * 1024);
        let clock = Arc::new(Clock::default());
        server.time_source(clock.clone());
        let mut endpoint = Self::new(link, config, transport, Some(Arc::new(server)));
        endpoint.clock = clock;
        Ok(endpoint)
    }

    /// A client, which nobody can connect to.
    pub fn dial(link: L, config: Config) -> Result<Self, ConnectError> {
        let transport = transport(&config);
        Ok(Self::new(link, config, transport, None))
    }

    fn new(
        link: L,
        config: Config,
        transport: Arc<TransportConfig>,
        server: Option<Arc<quinn_proto::ServerConfig>>,
    ) -> Self {
        let mut quic = quinn_proto::EndpointConfig::default();
        if let Some(seed) = config.seed {
            let mut bytes = [0; 32];
            bytes[..8].copy_from_slice(&seed.to_le_bytes());
            quic.rng_seed(Some(bytes));
        }
        Self {
            link,
            config,
            dials: server.is_none(),
            transport,
            // Without finding out longer packets: the socket does not forbid splitting them.
            quic: quinn_proto::Endpoint::new(Arc::new(quic), server, false, None),
            peers: BTreeMap::new(),
            by_handle: BTreeMap::new(),
            next: 1,
            zero: Instant::now(),
            now: Duration::ZERO,
            clock: Arc::default(),
            events: Vec::new(),
            buffer: Vec::with_capacity(PACKET),
        }
    }

    pub fn address(&self) -> SocketAddr {
        self.link.address()
    }

    /// Starts to connect. [`Event::Connected`] or [`Event::Disconnected`] follows. Messages can be
    /// sent right away.
    pub fn connect(
        &mut self,
        now: Duration,
        to: SocketAddr,
        expected: Option<PublicKey>,
    ) -> Result<PeerId, ConnectError> {
        let mut client = client_config(expected).map_err(ConnectError)?;
        client.transport_config(self.transport.clone());
        // Servers are known by their key. The name is only there because TLS wants one.
        let started = self.quic.connect(self.zero + now, client, to, "game");
        let (handle, connection) = started.map_err(|e| ConnectError(e.to_string()))?;
        Ok(self.add(handle, connection))
    }

    fn add(&mut self, handle: ConnectionHandle, connection: quinn_proto::Connection) -> PeerId {
        let peer = PeerId(self.next);
        self.next += 1;
        let rate = self.config.max_receive_rate;
        self.by_handle.insert(handle, peer);
        self.peers.insert(
            peer,
            Peer {
                handle,
                connection,
                connected: false,
                ended: false,
                out: std::array::from_fn(|_| Outgoing::default()),
                lanes: BTreeMap::new(),
                joiner: Joiner::default(),
                next_split: 0,
                received: Rate::new(rate, rate * 4.0),
                counted: 0,
                heard: self.now,
            },
        );
        peer
    }

    /// Reads what has arrived by `now` and lists what happened, in order.
    pub fn update(&mut self, now: Duration) -> Vec<Event> {
        self.now = now;
        let nanos = u64::try_from(now.as_nanos()).unwrap_or(u64::MAX);
        self.clock.now.store(nanos, Ordering::Relaxed);
        let at = self.zero + now;
        let mut packet = [0; PACKET];
        for _ in 0..READ_AT_ONCE {
            let Some((length, from)) = self.link.receive(now, &mut packet) else {
                break;
            };
            self.take_packet(now, from, &packet[..length]);
        }
        let ids: Vec<PeerId> = self.peers.keys().copied().collect();
        for id in ids {
            if let Some(peer) = self.peers.get_mut(&id)
                && peer.connection.poll_timeout().is_some_and(|due| due <= at)
            {
                peer.connection.handle_timeout(at);
            }
            self.serve(id, now);
        }
        std::mem::take(&mut self.events)
    }

    fn take_packet(&mut self, now: Duration, from: SocketAddr, packet: &[u8]) {
        let at = self.zero + now;
        self.buffer.clear();
        let data = BytesMut::from(packet);
        let event = self
            .quic
            .handle(at, from, None, None, data, &mut self.buffer);
        match event {
            None => {}
            Some(DatagramEvent::Response(answer)) => {
                self.link
                    .send(now, answer.destination, &self.buffer[..answer.size]);
            }
            Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                let peer = self.by_handle.get(&handle);
                if let Some(peer) = peer.and_then(|id| self.peers.get_mut(id)) {
                    peer.connection.handle_event(event);
                }
            }
            Some(DatagramEvent::NewConnection(incoming)) => self.greet(now, incoming),
        }
    }

    /// Decides about somebody new at the door.
    fn greet(&mut self, now: Duration, incoming: Incoming) {
        self.buffer.clear();
        // The first answer is a small token that the other side has to send back. So nobody can make
        // this server send packets to, or remember anything about, an address that is not theirs.
        let answer = if !incoming.remote_address_validated() {
            if !incoming.may_retry() {
                self.quic.ignore(incoming);
                return;
            }
            match self.quic.retry(incoming, &mut self.buffer) {
                Ok(answer) => answer,
                Err(error) => {
                    self.quic.ignore(error.into_incoming());
                    return;
                }
            }
        } else if self.peers.values().filter(|peer| !peer.ended).count() >= self.config.max_peers {
            self.quic.refuse(incoming, &mut self.buffer)
        } else {
            let at = self.zero + now;
            match self.quic.accept(incoming, at, &mut self.buffer, None) {
                Ok((handle, connection)) => {
                    self.add(handle, connection);
                    return;
                }
                Err(error) => match error.response {
                    Some(answer) => answer,
                    None => return,
                },
            }
        };
        self.link
            .send(now, answer.destination, &self.buffer[..answer.size]);
    }

    /// Carries news between a connection and its endpoint, and then to the game.
    fn serve(&mut self, id: PeerId, now: Duration) {
        let at = self.zero + now;
        let Some(peer) = self.peers.get_mut(&id) else {
            return;
        };
        while let Some(event) = peer.connection.poll_endpoint_events() {
            if let Some(event) = self.quic.handle_event(peer.handle, event) {
                peer.connection.handle_event(event);
            }
        }
        let mut readable = BTreeSet::new();
        let mut datagrams = false;
        let mut end = None;
        while let Some(event) = peer.connection.poll() {
            match event {
                quinn_proto::Event::HandshakeDataReady | quinn_proto::Event::DatagramsUnblocked => {
                }
                quinn_proto::Event::Connected => {
                    peer.connected = true;
                    self.events.push(Event::Connected {
                        peer: id,
                        address: peer.connection.remote_address(),
                        key: shown_key(&peer.connection),
                    });
                }
                quinn_proto::Event::ConnectionLost { reason } => end = Some(explain(&reason)),
                quinn_proto::Event::DatagramReceived => datagrams = true,
                quinn_proto::Event::Stream(StreamEvent::Opened { .. }) => {
                    while let Some(stream) = peer.connection.streams().accept(Dir::Uni) {
                        peer.lanes.insert(stream, IncomingLane::default());
                        readable.insert(stream);
                    }
                }
                quinn_proto::Event::Stream(StreamEvent::Readable { id: stream }) => {
                    readable.insert(stream);
                }
                quinn_proto::Event::Stream(_) => {}
            }
        }
        if peer.ended {
            if peer.connection.is_drained() {
                self.by_handle.remove(&peer.handle);
                self.peers.remove(&id);
            }
            return;
        }
        let received = peer.connection.stats().udp_rx.bytes;
        let new = (received - peer.counted) as f64;
        peer.counted = received;
        if new > 0.0 {
            peer.heard = now;
        } else if self.dials && peer.connected && now.saturating_sub(peer.heard) > QUIET {
            let address = peer.connection.remote_address();
            if self.link.is_empty_at(now, address) {
                end = end.or(Some(Reason::Stopped));
            }
        }
        if !peer.received.spend(now, new) {
            end = end.or(Some(Reason::TooMuch));
        }
        // What arrived before the end still counts.
        if end != Some(Reason::TooMuch) {
            let mut messages = Vec::new();
            let result = peer.read(&readable, datagrams, self.config.max_message, &mut messages);
            let messages = messages.into_iter().map(|(channel, data)| Event::Message {
                peer: id,
                channel,
                data,
            });
            self.events.extend(messages);
            if let Err(why) = result {
                end = end.or(Some(Reason::Broken(why.to_owned())));
            }
        }
        if let Some(reason) = end {
            peer.end(at, &reason.to_string());
            self.events.push(Event::Disconnected { peer: id, reason });
            if peer.connection.is_drained() {
                self.by_handle.remove(&peer.handle);
                self.peers.remove(&id);
            }
        }
    }

    /// How long a peer has said nothing.
    pub fn silence(&self, peer: PeerId) -> Option<Duration> {
        let peer = self.peers.get(&peer)?;
        Some(self.now.saturating_sub(peer.heard))
    }

    /// Queues a message. It leaves with the next [`Self::flush`].
    pub fn send(&mut self, to: PeerId, channel: Channel, data: &[u8]) -> Result<(), SendError> {
        let peer = self.peers.get_mut(&to).filter(|peer| !peer.ended);
        let peer = peer.ok_or(SendError::Gone)?;
        let Channel::Reliable(lane) = channel else {
            // Before the connection stands there is no size yet, and nobody expects it to arrive.
            let Some(room) = peer.connection.datagrams().max_size() else {
                return Ok(());
            };
            let packets = split(data, room, peer.next_split).ok_or(SendError::TooLong)?;
            peer.next_split = peer.next_split.wrapping_add(1);
            for packet in packets {
                // Old ones make room for new ones if the line is too slow.
                let sent = peer.connection.datagrams().send(packet, true);
                sent.map_err(|_| SendError::TooLong)?;
            }
            return Ok(());
        };
        if data.len() > self.config.max_message || lane >= LANES {
            return Err(SendError::TooLong);
        }
        let out = &mut peer.out[usize::from(lane)];
        if out.bytes + data.len() > self.config.max_backlog {
            peer.end(self.zero + self.now, &Reason::TooSlow.to_string());
            self.events.push(Event::Disconnected {
                peer: to,
                reason: Reason::TooSlow,
            });
            return Err(SendError::TooSlow);
        }
        let mut message = BytesMut::with_capacity(LENGTH + data.len());
        message.extend_from_slice(&(data.len() as u32).to_le_bytes());
        message.extend_from_slice(data);
        out.bytes += message.len();
        out.waiting.push_back(message.freeze());
        Ok(())
    }

    /// Puts everything that is queued on its way.
    pub fn flush(&mut self, now: Duration) {
        let at = self.zero + now;
        for peer in self.peers.values_mut() {
            peer.write();
            loop {
                self.buffer.clear();
                let Some(packet) = peer.connection.poll_transmit(at, 1, &mut self.buffer) else {
                    break;
                };
                self.link
                    .send(now, packet.destination, &self.buffer[..packet.size]);
            }
        }
    }

    /// Ends a connection and tells the other side why, if it can still be reached.
    pub fn disconnect(&mut self, now: Duration, peer: PeerId, why: &str) {
        if let Some(peer) = self.peers.get_mut(&peer).filter(|peer| !peer.ended) {
            // What was said before goes first.
            peer.write();
            peer.end(self.zero + now, why);
        }
    }

    /// Peers that are connected.
    pub fn peers(&self) -> impl Iterator<Item = PeerId> {
        let there = |(_, peer): &(&PeerId, &Peer)| peer.connected && !peer.ended;
        self.peers.iter().filter(there).map(|(id, _)| *id)
    }

    pub fn stats(&self, peer: PeerId) -> Option<PeerStats> {
        let stats = self.peers.get(&peer)?.connection.stats();
        Some(PeerStats {
            round_trip: stats.path.rtt,
            packets_sent: stats.path.sent_packets,
            packets_lost: stats.path.lost_packets,
            bytes_sent: stats.udp_tx.bytes,
            bytes_received: stats.udp_rx.bytes,
        })
    }

    /// Longest unreliable message that fits into a single packet.
    pub fn packet_room(&mut self, peer: PeerId) -> Option<usize> {
        let peer = self.peers.get_mut(&peer)?;
        Some(peer.connection.datagrams().max_size()?.saturating_sub(1))
    }

    /// Longest unreliable message at all.
    pub fn longest_unreliable(&mut self, peer: PeerId) -> Option<usize> {
        let peer = self.peers.get_mut(&peer)?;
        Some(longest(peer.connection.datagrams().max_size()?))
    }

    pub fn link(&self) -> &L {
        &self.link
    }
}

impl Peer {
    fn end(&mut self, at: Instant, why: &str) {
        self.ended = true;
        let why = Bytes::copy_from_slice(why.as_bytes());
        self.connection.close(at, VarInt::from_u32(0), why);
    }

    /// Hands waiting reliable messages to their streams, as far as the peer has room.
    fn write(&mut self) {
        for (lane, out) in self.out.iter_mut().enumerate() {
            if out.waiting.is_empty() {
                continue;
            }
            if out.stream.is_none() {
                // Before the connection stands no stream can be opened.
                let Some(stream) = self.connection.streams().open(Dir::Uni) else {
                    return;
                };
                out.stream = Some(stream);
                out.waiting
                    .push_front(Bytes::copy_from_slice(&[lane as u8]));
                out.bytes += 1;
            }
            let Some(stream) = out.stream else {
                continue;
            };
            while let Some(first) = out.waiting.front_mut() {
                match self.connection.send_stream(stream).write(first) {
                    Ok(written) => {
                        out.bytes -= written;
                        first.advance(written);
                        if first.is_empty() {
                            out.waiting.pop_front();
                        }
                    }
                    Err(WriteError::Blocked) => break,
                    // Only a peer that breaks the rules stops a stream. Its backlog ends it.
                    Err(WriteError::Stopped(_) | WriteError::ClosedStream) => break,
                }
            }
        }
    }

    fn read(
        &mut self,
        readable: &BTreeSet<StreamId>,
        datagrams: bool,
        max_message: usize,
        out: &mut Vec<(Channel, Bytes)>,
    ) -> Result<(), &'static str> {
        for &stream in readable {
            let Some(lane) = self.lanes.get_mut(&stream) else {
                continue;
            };
            let mut stream = self.connection.recv_stream(stream);
            let mut chunks = match stream.read(true) {
                Ok(chunks) => chunks,
                Err(ReadableError::ClosedStream | ReadableError::IllegalOrderedRead) => continue,
            };
            let result = loop {
                match chunks.next(usize::MAX) {
                    Ok(Some(chunk)) => {
                        lane.buffer.extend_from_slice(&chunk.bytes);
                        if let Err(error) = lane.messages(max_message, out) {
                            break Err(error);
                        }
                    }
                    Err(ReadError::Blocked) => break Ok(()),
                    Ok(None) | Err(ReadError::Reset(_)) => break Err("a lane was closed"),
                }
            };
            let _ = chunks.finalize();
            result?;
        }
        if datagrams {
            while let Some(packet) = self.connection.datagrams().recv() {
                let message = self.joiner.take(&packet);
                let message = message.map_err(|()| "an unreliable message is damaged")?;
                out.extend(message.map(|data| (Channel::Unreliable, data)));
            }
        }
        Ok(())
    }
}

impl IncomingLane {
    /// Takes complete messages out of the buffer.
    fn messages(
        &mut self,
        max_message: usize,
        out: &mut Vec<(Channel, Bytes)>,
    ) -> Result<(), &'static str> {
        let lane = match self.lane {
            Some(lane) => lane,
            None if self.buffer.is_empty() => return Ok(()),
            None => {
                let lane = self.buffer.get_u8();
                if lane >= LANES {
                    return Err("there is no such lane");
                }
                *self.lane.insert(lane)
            }
        };
        while let Some(length) = self.buffer.first_chunk::<LENGTH>() {
            let length = u32::from_le_bytes(*length) as usize;
            if length > max_message {
                return Err("a message is too long");
            }
            if self.buffer.len() < LENGTH + length {
                return Ok(());
            }
            self.buffer.advance(LENGTH);
            out.push((
                Channel::Reliable(lane),
                self.buffer.split_to(length).freeze(),
            ));
        }
        Ok(())
    }
}

fn shown_key(connection: &quinn_proto::Connection) -> Option<PublicKey> {
    use rustls::pki_types::CertificateDer;
    let identity = connection.crypto_session().peer_identity()?;
    let shown = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    PublicKey::from_spki(shown.first()?)
}

fn explain(error: &ConnectionError) -> Reason {
    match error {
        ConnectionError::ApplicationClosed(close) => {
            Reason::Closed(String::from_utf8_lossy(&close.reason).into_owned())
        }
        ConnectionError::ConnectionClosed(close)
            if close.error_code == TransportErrorCode::CONNECTION_REFUSED =>
        {
            Reason::Full
        }
        ConnectionError::TimedOut => Reason::TimedOut,
        ConnectionError::Reset => Reason::Closed("the other side has started anew".to_owned()),
        // The alert that rustls sends when `CheckKey` says no.
        ConnectionError::TransportError(error)
            if error.code == TransportErrorCode::crypto(ACCESS_DENIED) =>
        {
            Reason::WrongKey
        }
        other => Reason::Broken(other.to_string()),
    }
}

/// TLS alert `access_denied`.
const ACCESS_DENIED: u8 = 49;

fn transport(config: &Config) -> Arc<TransportConfig> {
    let mut transport = TransportConfig::default();
    // The clock of the timeout is much finer than any value that makes sense here.
    let timeout = IdleTimeout::try_from(config.timeout).ok();
    // A lane may have a whole message under way and the next one behind it.
    let window = VarInt::from_u32((config.max_message * 2).clamp(64 * 1024, 1 << 30) as u32);
    transport
        .max_idle_timeout(timeout)
        .keep_alive_interval(Some(config.timeout / 4))
        // The first packets of a connection are sent again after three times this.
        .initial_rtt(Duration::from_millis(100))
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(u32::from(LANES)))
        .stream_receive_window(window)
        .receive_window(window)
        .send_window(256 * 1024)
        .datagram_receive_buffer_size(Some(256 * 1024))
        .datagram_send_buffer_size(128 * 1024)
        .mtu_discovery_config(None)
        .congestion_controller_factory(Arc::new(SteadyConfig {
            rate: config.min_send_rate,
        }));
    Arc::new(transport)
}

/// New Reno with a lower limit. It would send ever less over a line that loses packets for other
/// reasons than being full, such as a radio, while a game needs its few bytes on time.
#[derive(Clone)]
struct Steady {
    inner: NewReno,
    rate: u64,
    round_trip: Duration,
}

struct SteadyConfig {
    rate: u64,
}

impl ControllerFactory for SteadyConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        let inner = Arc::new(NewRenoConfig::default());
        Box::new(Steady {
            inner: NewReno::new(inner, now, current_mtu),
            rate: self.rate,
            round_trip: Duration::from_millis(100),
        })
    }
}

impl Controller for Steady {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.round_trip = rtt.get();
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        // Twice a round trip, because acknowledgements take their time as well.
        let round_trip = self
            .round_trip
            .clamp(Duration::from_millis(50), Duration::from_secs(1));
        let least = (self.rate as f64 * round_trip.as_secs_f64() * 2.0) as u64;
        self.inner.window().max(least)
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Conditions, SimLink, SimNet};

    /// A client that speaks QUIC but not our protocol. Returns why the server ended it.
    fn hostile(act: impl Fn(&mut quinn_proto::Connection)) -> Vec<Event> {
        let net = SimNet::new(1, Conditions::default());
        let key = ServerKey::generate().unwrap();
        let config = Config::default();
        let mut server = Endpoint::listen(net.link(1), &key, config).unwrap();
        let mut client: Endpoint<SimLink> = Endpoint::dial(net.link(2), config).unwrap();
        let to = server.address();
        let peer = client.connect(Duration::ZERO, to, None).unwrap();
        let mut events = Vec::new();
        for step in 0..200 {
            let now = Duration::from_millis(10) * step;
            client.update(now);
            if let Some(peer) = client.peers.get_mut(&peer).filter(|p| p.connected) {
                act(&mut peer.connection);
            }
            client.flush(now);
            events.extend(server.update(now));
            server.flush(now);
        }
        events
    }

    fn on_a_lane(bytes: &'static [u8]) -> Vec<Event> {
        hostile(move |connection| {
            if let Some(stream) = connection.streams().open(Dir::Uni) {
                let _ = connection.send_stream(stream).write(bytes);
            }
        })
    }

    #[test]
    fn broken_messages_end_the_connection() {
        for bytes in [&[4_u8][..], &[0, 255, 255, 255, 255], &[1, 1, 0, 4, 0, 9]] {
            let events = on_a_lane(bytes);
            let last = events.last();
            let broken = |e: &Event| {
                matches!(
                    e,
                    Event::Disconnected {
                        reason: Reason::Broken(_),
                        ..
                    }
                )
            };
            assert!(last.is_some_and(broken), "{events:?}");
        }
        let events = hostile(|connection| {
            let packet = Bytes::from_static(&[40, 0, 0, 0, 1]);
            let _ = connection.datagrams().send(packet, true);
        });
        assert!(matches!(
            events.last(),
            Some(Event::Disconnected {
                reason: Reason::Broken(_),
                ..
            })
        ));
    }

    /// How long somebody at the door may take goes by the clock of the caller, like all else. By that
    /// of the computer, nobody would get in who comes just before a long halt.
    #[test]
    fn the_door_goes_by_the_clock_of_the_caller() {
        for (seconds, gets_in) in [(14, true), (16, false)] {
            let net = SimNet::new(1, Conditions::default());
            let key = ServerKey::generate().unwrap();
            let config = Config {
                timeout: Duration::from_secs(60),
                ..Config::default()
            };
            let mut server = Endpoint::listen(net.link(1), &key, config).unwrap();
            let mut client = Endpoint::dial(net.link(2), config).unwrap();
            client
                .connect(Duration::ZERO, server.address(), None)
                .unwrap();
            client.flush(Duration::ZERO);
            // The server answers with a token, and the client sends it back this much later.
            assert_eq!(server.update(Duration::ZERO), []);
            server.flush(Duration::ZERO);
            let mut events = Vec::new();
            for step in 0..20 {
                let now = Duration::from_secs(seconds) + Duration::from_millis(10) * step;
                events.extend(client.update(now));
                client.flush(now);
                server.update(now);
                server.flush(now);
            }
            let connected = matches!(events[..], [Event::Connected { .. }]);
            assert_eq!(connected, gets_in, "after {seconds} s: {events:?}");
        }
    }

    #[test]
    fn unfinished_messages_take_a_limited_amount_of_memory() {
        // A message of 256 KiB is announced on every lane, and then its bytes come one by one.
        let events = hostile(|connection| {
            while let Some(stream) = connection.streams().open(Dir::Uni) {
                let _ = connection.send_stream(stream).write(&[0, 0, 0, 4, 0]);
            }
        });
        assert!(
            matches!(events[..], [Event::Connected { .. }]),
            "{events:?}"
        );
        // A client may not open more lanes than there are, nor streams in both directions.
        hostile(|connection| {
            assert!(connection.streams().open(Dir::Bi).is_none());
            let mut opened = 0;
            while connection.streams().open(Dir::Uni).is_some() {
                opened += 1;
            }
            assert!(opened <= LANES);
        });
    }
}
