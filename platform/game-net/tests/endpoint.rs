//! Whole connections over simulated bad networks and over a real socket on this computer.

use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use foundation::rng::Rng;
use game_net::{
    Bytes, Channel, Conditions, Config, Endpoint, Event, Link, PeerId, Reason, SendError,
    ServerKey, SimLink, SimNet, UdpLink,
};

const STEP: Duration = Duration::from_micros(16_667);

fn bad() -> Conditions {
    "delay=100,jitter=20,loss=5,duplicate=1,reorder=1"
        .parse()
        .unwrap()
}

fn config() -> Config {
    Config {
        seed: Some(7),
        ..Config::default()
    }
}

struct Table {
    net: SimNet,
    now: Duration,
    key: ServerKey,
    server: Endpoint<SimLink>,
    /// What the server heard.
    heard: Vec<Event>,
    clients: Vec<Client>,
}

struct Client {
    end: Endpoint<SimLink>,
    server: PeerId,
    heard: Vec<Event>,
}

impl Table {
    fn new(conditions: Conditions, config: Config) -> Self {
        let net = SimNet::new(3, conditions);
        let key = ServerKey::generate().unwrap();
        Self {
            server: Endpoint::listen(net.link(1), &key, config).unwrap(),
            net,
            now: Duration::ZERO,
            key,
            heard: Vec::new(),
            clients: Vec::new(),
        }
    }

    fn join(&mut self) -> usize {
        self.join_as(config())
    }

    fn join_as(&mut self, config: Config) -> usize {
        let host = 10 + self.clients.len() as u16;
        let mut end = Endpoint::dial(self.net.link(host), config).unwrap();
        let to = self.server.address();
        let server = end.connect(self.now, to, Some(self.key.public())).unwrap();
        self.clients.push(Client {
            end,
            server,
            heard: Vec::new(),
        });
        self.clients.len() - 1
    }

    fn step(&mut self) {
        self.heard.extend(self.server.update(self.now));
        self.server.flush(self.now);
        for client in &mut self.clients {
            client.heard.extend(client.end.update(self.now));
            client.end.flush(self.now);
        }
        self.now += STEP;
    }

    fn run(&mut self, seconds: f64) {
        let end = self.now + Duration::from_secs_f64(seconds);
        while self.now < end {
            self.step();
        }
    }

    /// The server's name for a client.
    fn peer(&self, client: usize) -> PeerId {
        let from = self.clients[client].end.address();
        let peer = self.heard.iter().rev().find_map(|event| match event {
            Event::Connected { peer, address, .. } if *address == from => Some(*peer),
            _ => None,
        });
        peer.expect("the client is connected")
    }
}

fn messages(events: &[Event], from: Channel) -> Vec<Bytes> {
    let of = |event: &Event| match event {
        Event::Message { channel, data, .. } if *channel == from => Some(data.clone()),
        _ => None,
    };
    events.iter().filter_map(of).collect()
}

fn ends(events: &[Event]) -> Vec<Reason> {
    let of = |event: &Event| match event {
        Event::Disconnected { reason, .. } => Some(reason.clone()),
        _ => None,
    };
    events.iter().filter_map(of).collect()
}

/// Different content for every number, with a length up to `longest`.
fn message(number: u64, longest: u64) -> Vec<u8> {
    let mut rng = Rng::from_seed(number);
    let length = 8 + rng.next_u64() % (longest - 8);
    let mut out = number.to_le_bytes().to_vec();
    out.extend((8..length).map(|_| rng.next_u64() as u8));
    out
}

#[test]
fn everything_reliable_arrives_once_and_in_order_over_a_bad_network() {
    let mut table = Table::new(bad(), config());
    let client = table.join();
    // Sent before the connection stands.
    let server = table.clients[client].server;
    table.clients[client]
        .end
        .send(server, Channel::Reliable(0), &message(0, 3000))
        .unwrap();
    table.run(1.5);
    let peer = table.peer(client);
    let sent = 300;
    for number in 1..=sent {
        let lane = (number % 4) as u8;
        let data = message(number, 3000);
        let one = &mut table.clients[client];
        one.end
            .send(server, Channel::Reliable(lane), &data)
            .unwrap();
        one.end.send(server, Channel::Unreliable, &data).unwrap();
        table
            .server
            .send(peer, Channel::Reliable(lane), &data)
            .unwrap();
        table.server.send(peer, Channel::Unreliable, &data).unwrap();
        table.step();
    }
    table.run(3.0);
    for heard in [&table.heard, &table.clients[client].heard] {
        assert_eq!(ends(heard), []);
        let mut unreliable = 0;
        for lane in 0..4 {
            let mut expected: Vec<_> = (1..=sent)
                .filter(|n| n % 4 == lane)
                .map(|n| message(n, 3000))
                .collect();
            let got = messages(heard, Channel::Reliable(lane as u8));
            if lane == 0 && got.len() > expected.len() {
                expected.insert(0, message(0, 3000));
            }
            assert_eq!(got, expected, "lane {lane}");
        }
        for data in messages(heard, Channel::Unreliable) {
            let number = u64::from_le_bytes(data[..8].try_into().unwrap());
            assert_eq!(data, message(number, 3000), "undamaged");
            unreliable += 1;
        }
        // Up to three parts each, of which every one can get lost.
        assert!((230..=299).contains(&unreliable), "{unreliable}");
    }
}

#[test]
fn a_long_message_does_not_hold_up_other_lanes() {
    let mut table = Table::new(bad(), config());
    let client = table.join();
    table.run(1.5);
    let peer = table.peer(client);
    let long = vec![5; 250_000];
    table
        .server
        .send(peer, Channel::Reliable(1), &long)
        .unwrap();
    table.step();
    table
        .server
        .send(peer, Channel::Reliable(0), b"short")
        .unwrap();
    table.run(10.0);
    let got = |channel| {
        let is = |e: &Event| matches!(e, Event::Message { channel: c, .. } if *c == channel);
        table.clients[client].heard.iter().position(is)
    };
    assert!(got(Channel::Reliable(0)).unwrap() < got(Channel::Reliable(1)).unwrap());
    assert_eq!(
        messages(&table.clients[client].heard, Channel::Reliable(1))[0],
        long
    );
}

#[test]
fn messages_have_a_longest_length() {
    let mut table = Table::new(Conditions::default(), config());
    let client = table.join();
    table.run(0.5);
    let peer = table.peer(client);
    let server = &mut table.server;
    let one = server.packet_room(peer).unwrap();
    assert!((1_100..1_200).contains(&one), "{one}");
    let longest = server.longest_unreliable(peer).unwrap();
    assert!(longest > 32_000);
    for (channel, length) in [
        (Channel::Unreliable, longest),
        (Channel::Reliable(3), 256 * 1024),
    ] {
        let data = vec![1; length + 1];
        assert_eq!(server.send(peer, channel, &data[1..]), Ok(()));
        assert_eq!(server.send(peer, channel, &data), Err(SendError::TooLong));
    }
    let lane = server.send(peer, Channel::Reliable(4), b"x");
    assert_eq!(lane, Err(SendError::TooLong));
    let nobody = server.send(PeerId(99), Channel::Unreliable, b"x");
    assert_eq!(nobody, Err(SendError::Gone));
    table.run(1.0);
    let heard = &table.clients[client].heard;
    assert_eq!(messages(heard, Channel::Unreliable)[0].len(), longest);
    assert_eq!(messages(heard, Channel::Reliable(3))[0].len(), 256 * 1024);
}

#[test]
fn a_client_only_talks_to_the_server_it_expects() {
    let mut table = Table::new(Conditions::default(), config());
    let wrong = ServerKey::generate().unwrap().public();
    let right = table.key.public();
    for (expected, answer) in [(Some(right), true), (None, true), (Some(wrong), false)] {
        let client = table.join();
        let to = table.server.address();
        let one = &mut table.clients[client];
        // Another connection than the one that `join` starts.
        let peer = one.end.connect(table.now, to, expected).unwrap();
        table.run(1.0);
        let heard = &table.clients[client].heard;
        let connected = heard
            .iter()
            .any(|e| matches!(e, Event::Connected { peer: p, key, .. } if *p == peer && *key == Some(right)));
        assert_eq!(connected, answer);
        let refused = Event::Disconnected {
            peer,
            reason: Reason::WrongKey,
        };
        assert_eq!(heard.contains(&refused), !answer);
    }
}

#[test]
fn a_full_server_says_so_and_has_room_again_later() {
    let mut table = Table::new(
        Conditions::default(),
        Config {
            max_peers: 2,
            ..config()
        },
    );
    let clients = [(); 3].map(|()| table.join());
    table.run(1.0);
    assert_eq!(table.server.peers().count(), 2);
    assert_eq!(ends(&table.clients[clients[2]].heard), [Reason::Full]);
    let gone = table.peer(clients[0]);
    let why = "bye".to_owned();
    table.server.disconnect(table.now, gone, &why);
    let last = table.server.send(gone, Channel::Reliable(0), b"x");
    assert_eq!(last, Err(SendError::Gone));
    table.run(0.5);
    let told = ends(&table.clients[clients[0]].heard);
    assert_eq!(told, [Reason::Closed(why)]);
    let late = table.join();
    table.run(1.0);
    assert_eq!(ends(&table.clients[late].heard), []);
    assert_eq!(table.server.peers().count(), 2);
}

#[test]
fn silence_ends_a_connection_but_nothing_to_say_does_not() {
    let mut table = Table::new(Conditions::default(), config());
    let client = table.join();
    table.run(60.0);
    assert_eq!(table.server.peers().count(), 1, "nothing was said");
    // The cable is pulled.
    let lost = Conditions {
        loss: 1.0,
        ..Conditions::default()
    };
    table.net.set(lost);
    table.run(7.0);
    assert_eq!(table.server.peers().count(), 1);
    // The last question whether the other side is still there may have been sent just before.
    table.run(6.0);
    assert_eq!(ends(&table.heard), [Reason::TimedOut]);
    assert_eq!(ends(&table.clients[client].heard), [Reason::TimedOut]);
    // Nobody is there at all.
    let alone = table.join();
    table.run(13.0);
    assert_eq!(ends(&table.clients[alone].heard), [Reason::TimedOut]);
}

#[test]
fn too_much_and_too_slow_end_a_connection() {
    let mut table = Table::new(Conditions::default(), config());
    let (loud, quiet, slow) = (table.join(), table.join(), table.join());
    table.run(1.0);
    let sent = vec![0; 30_000];
    for _ in 0..120 {
        // 1.8 MB a second.
        let one = &mut table.clients[loud];
        let _ = one.end.send(one.server, Channel::Unreliable, &sent);
        table.step();
    }
    assert_eq!(ends(&table.heard), [Reason::TooMuch]);
    let told = Reason::Closed(Reason::TooMuch.to_string());
    assert_eq!(ends(&table.clients[loud].heard), [told]);

    let peer = table.peer(slow);
    let long = vec![0; 200_000];
    let mut result = Ok(());
    for _ in 0..10 {
        // Without a step in between, so nothing arrives.
        result = result.and(table.server.send(peer, Channel::Reliable(0), &long));
    }
    assert_eq!(result, Err(SendError::TooSlow));
    table.run(1.0);
    assert_eq!(ends(&table.heard), [Reason::TooMuch, Reason::TooSlow]);
    assert_eq!(table.server.peers().count(), 1);
    assert_eq!(ends(&table.clients[quiet].heard), []);
}

type Record = Rc<RefCell<Vec<(SocketAddr, SocketAddr, Vec<u8>)>>>;

/// Writes down what goes out.
struct Tapped<L>(L, Record);

impl<L: Link> Link for Tapped<L> {
    fn address(&self) -> SocketAddr {
        self.0.address()
    }

    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]) {
        let from = self.address();
        self.1.borrow_mut().push((from, to, data.to_vec()));
        self.0.send(now, to, data);
    }

    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        self.0.receive(now, buffer)
    }
}

/// Connects two sides and lets them talk. Returns everything on the wire.
fn overheard(net: &SimNet, seed: u64) -> (Endpoint<Tapped<SimLink>>, Vec<Event>, Record) {
    let record = Record::default();
    let key = ServerKey::generate().unwrap();
    let config = Config {
        seed: Some(seed),
        ..Config::default()
    };
    let tap = |host| Tapped(net.link(host), record.clone());
    let mut server = Endpoint::listen(tap(1), &key, config).unwrap();
    let mut client = Endpoint::dial(tap(2), config).unwrap();
    let to = client
        .connect(Duration::ZERO, server.address(), Some(key.public()))
        .unwrap();
    let mut events = Vec::new();
    for step in 0..200 {
        let now = STEP * step;
        for event in server.update(now) {
            if let Event::Message { peer, data, .. } = &event {
                server.send(*peer, Channel::Reliable(1), data).unwrap();
            }
            events.push(event);
        }
        server.flush(now);
        events.extend(client.update(now));
        if step % 4 == 0 {
            let text = format!("secret word {step}");
            client
                .send(to, Channel::Reliable(0), text.as_bytes())
                .unwrap();
            client
                .send(to, Channel::Unreliable, text.as_bytes())
                .unwrap();
        }
        client.flush(now);
    }
    (server, events, record)
}

#[test]
fn nobody_on_the_way_can_read_along() {
    let (_, events, record) = overheard(&SimNet::new(1, Conditions::default()), 1);
    assert!(messages(&events, Channel::Reliable(1)).len() > 40);
    let record = record.borrow();
    assert!(record.len() > 100);
    for (_, _, data) in record.iter() {
        assert!(!data.windows(6).any(|part| part == b"secret"));
    }
}

#[test]
fn the_same_seeds_give_the_same_run() {
    let run = |seed| {
        let (_, events, record) = overheard(&SimNet::new(seed, bad()), seed);
        let sizes: Vec<_> = record.borrow().iter().map(|r| (r.0, r.2.len())).collect();
        let heard: Vec<_> = [
            Channel::Reliable(0),
            Channel::Reliable(1),
            Channel::Unreliable,
        ]
        .map(|channel| messages(&events, channel))
        .to_vec();
        (sizes, heard)
    };
    assert_eq!(run(5), run(5));
    assert_ne!(run(5), run(6));
}

#[test]
fn noise_and_replayed_packets_change_nothing() {
    let net = SimNet::new(1, Conditions::default());
    let (mut server, _, record) = overheard(&net, 1);
    let to = server.address();
    let recorded = record.borrow().clone();
    let mut rng = Rng::from_seed(11);
    let start = STEP * 200;
    let mut now = start;
    let mut events = Vec::new();
    for round in 0..20_000 {
        let any = &recorded[rng.next_u64() as usize % recorded.len()];
        let mut data = any.2.clone();
        let from = if round % 3 == 0 {
            SocketAddr::from(([10, 9, 9, (round % 250) as u8], 5))
        } else {
            any.0
        };
        match round % 4 {
            0 => {}
            1 => {
                for _ in 0..1 + rng.next_u64() % 4 {
                    let at = rng.next_u64() as usize % data.len();
                    data[at] ^= 1 << (rng.next_u64() % 8);
                }
            }
            2 => data.truncate(rng.next_u64() as usize % data.len()),
            _ => {
                let length = rng.next_u64() as usize % 1_500;
                data = (0..length).map(|_| rng.next_u64() as u8).collect();
            }
        }
        net.forge(now, from, to, &data);
        if round % 100 == 99 {
            events.extend(server.update(now));
            server.flush(now);
            // Far below the timeout: the client says nothing any more.
            now += Duration::from_millis(5);
        }
    }
    assert_eq!(ends(&events), []);
    assert!(messages(&events, Channel::Reliable(0)).is_empty());
    assert_eq!(server.peers().count(), 1, "nobody new and nobody gone");
}

#[test]
fn a_wrong_sender_address_gets_little_and_costs_nothing() {
    let net = SimNet::new(1, Conditions::default());
    let record = Record::default();
    let key = ServerKey::generate().unwrap();
    let tapped = Tapped(net.link(1), record.clone());
    let mut server = Endpoint::listen(tapped, &key, config()).unwrap();
    // A real first packet, caught before it arrives.
    let first = Record::default();
    let mut client = Endpoint::dial(Tapped(net.link(2), first.clone()), config()).unwrap();
    client
        .connect(Duration::ZERO, SocketAddr::from(([10, 0, 9, 9], 1)), None)
        .unwrap();
    client.flush(Duration::ZERO);
    let first = first.borrow()[0].2.clone();
    let mut received = 0;
    for victim in 0..10_000_u32 {
        let [_, _, high, low] = victim.to_be_bytes();
        let from = SocketAddr::from(([10, 1, high, low], 7));
        let now = Duration::from_micros(u64::from(victim) * 100);
        net.forge(now, from, server.address(), &first);
        received += first.len();
        assert_eq!(server.update(now), []);
        server.flush(now);
    }
    let sent: usize = record.borrow().iter().map(|r| r.2.len()).sum();
    assert_eq!(record.borrow().len(), 10_000, "one token each");
    assert!(sent * 5 < received, "{sent} for {received}");
    assert_eq!(format!("{server:?}").matches("peers: 0").count(), 1);
}

#[test]
fn it_works_over_a_real_socket() {
    let local = SocketAddr::from(([127, 0, 0, 1], 0));
    let key = ServerKey::generate().unwrap();
    let bind = || UdpLink::bind(local).unwrap();
    let mut server = Endpoint::listen(bind(), &key, Config::default()).unwrap();
    let mut client = Endpoint::dial(bind(), Config::default()).unwrap();
    let start = Instant::now();
    let to = client
        .connect(Duration::ZERO, server.address(), Some(key.public()))
        .unwrap();
    let long = vec![9; 100_000];
    client.send(to, Channel::Reliable(2), &long).unwrap();
    let mut back = Vec::new();
    while messages(&back, Channel::Reliable(0)).is_empty() {
        let now = start.elapsed();
        assert!(now < Duration::from_secs(20), "{back:?}");
        for event in server.update(now) {
            if let Event::Message { peer, data, .. } = event {
                assert_eq!(data, long);
                server.send(peer, Channel::Reliable(0), b"thanks").unwrap();
            }
        }
        server.flush(now);
        back.extend(client.update(now));
        client.flush(now);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(client.stats(to).unwrap().bytes_sent > 100_000);
}
