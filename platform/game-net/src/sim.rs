//! Bad networks on purpose: a whole one in memory for tests, and a layer over a real link to try a
//! game with.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::str::FromStr;
use std::time::Duration;

use foundation::rng::Rng;

use crate::link::Link;

/// What happens to packets on their way in one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Conditions {
    pub delay: Duration,
    /// Each packet takes up to this much more or less, so packets close together change places.
    pub jitter: Duration,
    /// Shares of all packets, from 0 to 1.
    pub loss: f32,
    pub duplicate: f32,
    /// These take one more `delay` and arrive after packets that were sent later.
    pub reorder: f32,
}

/// Reads `delay=100,jitter=20,loss=5,duplicate=1,reorder=1`: milliseconds and percent. What is
/// missing is zero.
impl FromStr for Conditions {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut out = Self::default();
        for part in text.split(',').filter(|part| !part.trim().is_empty()) {
            let (name, value) = part
                .split_once('=')
                .ok_or_else(|| format!("`{part}` needs the form name=number"))?;
            let number: f32 = value
                .trim()
                .parse()
                .ok()
                .filter(|v: &f32| v.is_finite() && (0.0..=10_000.0).contains(v))
                .ok_or_else(|| format!("`{value}` is no number from 0 to 10000"))?;
            let time = Duration::from_secs_f32(number / 1000.0);
            let share = || match number {
                0.0..=100.0 => Ok(number / 100.0),
                _ => Err(format!("`{}` is a percentage", name.trim())),
            };
            match name.trim() {
                "delay" => out.delay = time,
                "jitter" => out.jitter = time,
                "loss" => out.loss = share()?,
                "duplicate" => out.duplicate = share()?,
                "reorder" => out.reorder = share()?,
                other => {
                    return Err(format!(
                        "there is no `{other}`, only delay, jitter, loss, duplicate and reorder"
                    ));
                }
            }
        }
        Ok(out)
    }
}

impl Conditions {
    /// How long each copy of a packet takes. None if it is lost.
    fn copies(&self, rng: &mut Rng) -> impl Iterator<Item = Duration> + use<> {
        // The same number of random values for every packet, whatever happens to it.
        let mut draw = || rng.next_f32_unit();
        let lost = draw() < self.loss;
        let twice = draw() < self.duplicate;
        let late = draw() < self.reorder;
        let mut take = || {
            let jitter = self.jitter.as_secs_f64() * f64::from(draw() * 2.0 - 1.0);
            let base = self.delay.as_secs_f64() * if late { 2.0 } else { 1.0 };
            Duration::from_secs_f64((base + jitter).max(0.0))
        };
        let times = [take(), take()];
        let copies = match (lost, twice) {
            (true, _) => 0,
            (false, false) => 1,
            (false, true) => 2,
        };
        times.into_iter().take(copies)
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Flying {
    due: Duration,
    /// Breaks ties, so that equal times keep their order.
    number: u64,
    from: SocketAddr,
    to: SocketAddr,
    data: Vec<u8>,
}

/// Packets under way.
#[derive(Debug)]
struct Air {
    rng: Rng,
    flying: BinaryHeap<Reverse<Flying>>,
    sent: u64,
}

impl Air {
    fn new(seed: u64) -> Self {
        Self {
            rng: Rng::from_seed(seed),
            flying: BinaryHeap::new(),
            sent: 0,
        }
    }

    fn send(
        &mut self,
        conditions: &Conditions,
        now: Duration,
        (from, to): (SocketAddr, SocketAddr),
        data: &[u8],
    ) {
        for time in conditions.copies(&mut self.rng) {
            self.sent += 1;
            self.flying.push(Reverse(Flying {
                due: now + time,
                number: self.sent,
                from,
                to,
                data: data.to_vec(),
            }));
        }
    }

    fn landed(&mut self, now: Duration) -> Option<Flying> {
        if self.flying.peek()?.0.due > now {
            return None;
        }
        self.flying.pop().map(|Reverse(packet)| packet)
    }
}

#[derive(Debug)]
struct Net {
    air: Air,
    usual: Conditions,
    /// By the address of the sender, for packets that leave it.
    special: BTreeMap<SocketAddr, Conditions>,
    arrived: BTreeMap<SocketAddr, VecDeque<(SocketAddr, Vec<u8>)>>,
}

/// A network in memory. The same seed and the same packets at the same times give the same losses
/// and delays.
#[derive(Clone, Debug)]
pub struct SimNet(Rc<RefCell<Net>>);

impl SimNet {
    /// `conditions` hold for each direction, so a round trip takes twice the delay.
    pub fn new(seed: u64, conditions: Conditions) -> Self {
        Self(Rc::new(RefCell::new(Net {
            air: Air::new(seed),
            usual: conditions,
            special: BTreeMap::new(),
            arrived: BTreeMap::new(),
        })))
    }

    /// A link at the address `10.0.0.0` plus `host`. Packets to an address without a link get lost.
    pub fn link(&self, host: u16) -> SimLink {
        let [high, low] = host.to_be_bytes();
        let address = SocketAddr::from((Ipv4Addr::new(10, 0, high, low), 7777));
        self.0.borrow_mut().arrived.insert(address, VecDeque::new());
        SimLink {
            net: self.0.clone(),
            address,
        }
    }

    pub fn set(&self, conditions: Conditions) {
        self.0.borrow_mut().usual = conditions;
    }

    /// Other conditions for what one address sends. `None` goes back to the usual ones.
    pub fn set_from(&self, sender: SocketAddr, conditions: Option<Conditions>) {
        let special = &mut self.0.borrow_mut().special;
        match conditions {
            Some(conditions) => special.insert(sender, conditions),
            None => special.remove(&sender),
        };
    }

    /// Puts a packet into the network that claims to come from `from`.
    pub fn forge(&self, now: Duration, from: SocketAddr, to: SocketAddr, data: &[u8]) {
        self.0
            .borrow_mut()
            .air
            .send(&Conditions::default(), now, (from, to), data);
    }
}

/// An address in a [`SimNet`].
#[derive(Debug)]
pub struct SimLink {
    net: Rc<RefCell<Net>>,
    address: SocketAddr,
}

impl Link for SimLink {
    fn address(&self) -> SocketAddr {
        self.address
    }

    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]) {
        let net = &mut *self.net.borrow_mut();
        let conditions = net.special.get(&self.address).unwrap_or(&net.usual);
        net.air.send(conditions, now, (self.address, to), data);
    }

    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        let net = &mut *self.net.borrow_mut();
        while let Some(packet) = net.air.landed(now) {
            if let Some(queue) = net.arrived.get_mut(&packet.to) {
                queue.push_back((packet.from, packet.data));
            }
        }
        let (from, data) = net.arrived.get_mut(&self.address)?.pop_front()?;
        let length = data.len().min(buffer.len());
        buffer[..length].copy_from_slice(&data[..length]);
        Some((length, from))
    }
}

impl Drop for SimLink {
    fn drop(&mut self) {
        self.net.borrow_mut().arrived.remove(&self.address);
    }
}

/// Makes a link worse in both directions, so that a game can be tried under bad conditions on one
/// computer.
#[derive(Debug)]
pub struct Shaped<L> {
    link: L,
    conditions: Conditions,
    out: Air,
    back: Air,
}

impl<L: Link> Shaped<L> {
    pub fn new(link: L, conditions: Conditions, seed: u64) -> Self {
        Self {
            link,
            conditions,
            out: Air::new(seed),
            back: Air::new(!seed),
        }
    }

    fn post(&mut self, now: Duration) {
        while let Some(packet) = self.out.landed(now) {
            self.link.send(now, packet.to, &packet.data);
        }
    }
}

impl<L: Link> Link for Shaped<L> {
    fn address(&self) -> SocketAddr {
        self.link.address()
    }

    fn send(&mut self, now: Duration, to: SocketAddr, data: &[u8]) {
        let way = (self.link.address(), to);
        self.out.send(&self.conditions, now, way, data);
        self.post(now);
    }

    fn receive(&mut self, now: Duration, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        self.post(now);
        while let Some((length, from)) = self.link.receive(now, buffer) {
            let way = (from, self.link.address());
            self.back
                .send(&self.conditions, now, way, &buffer[..length]);
        }
        let packet = self.back.landed(now)?;
        let length = packet.data.len().min(buffer.len());
        buffer[..length].copy_from_slice(&packet.data[..length]);
        Some((length, packet.from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Sends 10,000 numbered packets, one per millisecond, and lists what arrives and when.
    fn run(conditions: Conditions, seed: u64) -> Vec<(u64, u32)> {
        let net = SimNet::new(seed, conditions);
        let (mut a, mut b) = (net.link(1), net.link(2));
        let mut got = Vec::new();
        let mut buffer = [0; 8];
        for ms in 0..11_000 {
            if ms < 10_000 {
                a.send(MS(ms), b.address(), &(ms as u32).to_le_bytes());
            }
            while let Some((4, from)) = b.receive(MS(ms), &mut buffer) {
                assert_eq!(from, a.address());
                got.push((ms, u32::from_le_bytes(buffer[..4].try_into().unwrap())));
            }
        }
        got
    }

    #[test]
    fn a_perfect_network_only_takes_time() {
        let got = run(
            Conditions {
                delay: MS(100),
                ..Conditions::default()
            },
            1,
        );
        assert_eq!(got.len(), 10_000);
        assert!(got.iter().all(|(at, sent)| *at == u64::from(*sent) + 100));
    }

    #[test]
    fn bad_conditions_are_as_bad_as_asked() {
        let conditions: Conditions = "delay=100, jitter=20, loss=5, duplicate=2, reorder=1"
            .parse()
            .unwrap();
        let got = run(conditions, 3);
        let mut numbers: Vec<u32> = got.iter().map(|(_, sent)| *sent).collect();
        let out_of_order = numbers.windows(2).filter(|pair| pair[1] < pair[0]).count();
        assert!(out_of_order > 1_000, "{out_of_order}");
        let arrived = numbers.len();
        numbers.sort_unstable();
        numbers.dedup();
        let lost = 10_000 - numbers.len();
        assert!((400..600).contains(&lost), "lost {lost}");
        let twice = arrived - numbers.len();
        assert!((130..260).contains(&twice), "twice {twice}");
        let late = got.iter().filter(|(at, sent)| at - u64::from(*sent) > 121);
        let late = late.count();
        assert!((60..140).contains(&late), "late {late}");
        assert_eq!(got, run(conditions, 3), "the same seed");
        assert_ne!(got, run(conditions, 4), "another seed");
    }

    #[test]
    fn mistakes_in_conditions_are_named() {
        for (text, part) in [
            ("lag=5", "`lag`"),
            ("delay", "`delay`"),
            ("delay=x", "`x`"),
            ("loss=101", "percentage"),
            ("delay=-1", "`-1`"),
        ] {
            let error = text.parse::<Conditions>().unwrap_err();
            assert!(error.contains(part), "{text}: {error}");
        }
    }
}
