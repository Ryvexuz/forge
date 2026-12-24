//! Unreliable messages that are too long for one packet.
//!
//! A message starts with one byte. 0 stands for a whole message. Otherwise it is the number of
//! parts, and the number of the message (2 bytes) and of the part (1 byte) follow.

use bytes::Bytes;

/// Most parts of a message. The more there are, the likelier one gets lost.
pub const MAX_PARTS: usize = 32;
/// Messages of one peer that may be incomplete at the same time.
const OPEN: usize = 4;
const HEAD: usize = 4;

/// Longest message for packets that take `room` bytes.
pub fn longest(room: usize) -> usize {
    room.saturating_sub(HEAD) * MAX_PARTS
}

/// Cuts a message into packets of at most `room` bytes. `None` if it is too long.
pub fn split(message: &[u8], room: usize, number: u16) -> Option<Vec<Bytes>> {
    if message.len() < room {
        let mut packet = Vec::with_capacity(message.len() + 1);
        packet.push(0);
        packet.extend_from_slice(message);
        return Some(vec![packet.into()]);
    }
    if message.len() > longest(room) {
        return None;
    }
    let parts = message.chunks(room - HEAD);
    let count = parts.len() as u8;
    let packets = parts.enumerate().map(|(index, part)| {
        let mut packet = Vec::with_capacity(part.len() + HEAD);
        packet.push(count);
        packet.extend(number.to_le_bytes());
        packet.push(index as u8);
        packet.extend_from_slice(part);
        packet.into()
    });
    Some(packets.collect())
}

struct Open {
    number: u16,
    parts: Vec<Option<Bytes>>,
}

/// Puts messages together. Keeps at most a few incomplete ones, so that a peer that never finishes
/// any costs a fixed amount of memory.
#[derive(Default)]
pub struct Joiner {
    /// The oldest first.
    open: Vec<Open>,
}

impl Joiner {
    /// Takes a packet and returns the message that it completes. An error is a packet that
    /// [`split`] never makes.
    pub fn take(&mut self, packet: &Bytes) -> Result<Option<Bytes>, ()> {
        let count = usize::from(*packet.first().ok_or(())?);
        if count == 0 {
            return Ok(Some(packet.slice(1..)));
        }
        let [_, low, high, index, ..] = packet[..] else {
            return Err(());
        };
        let (number, index) = (u16::from_le_bytes([low, high]), usize::from(index));
        if !(2..=MAX_PARTS).contains(&count) || index >= count || packet.len() == HEAD {
            return Err(());
        }
        let at = self.open.iter().position(|open| open.number == number);
        let at = at.unwrap_or_else(|| {
            if self.open.len() == OPEN {
                self.open.remove(0);
            }
            self.open.push(Open {
                number,
                parts: vec![None; count],
            });
            self.open.len() - 1
        });
        let parts = &mut self.open[at].parts;
        if parts.len() != count {
            return Err(());
        }
        // Its own copy, because the packet it came in may be much larger.
        parts[index] = Some(Bytes::copy_from_slice(&packet[HEAD..]));
        if parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        let parts = self.open.remove(at).parts;
        Ok(Some(
            parts
                .into_iter()
                .flatten()
                .flatten()
                .collect::<Vec<u8>>()
                .into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[test]
    fn parts_come_together_in_any_order() {
        for length in [0, 1, 98, 99, 100, 500, longest(100)] {
            let message = message(length);
            let mut packets = split(&message, 100, 9).unwrap();
            assert!(packets.iter().all(|p| p.len() <= 100));
            packets.reverse();
            let mut joiner = Joiner::default();
            let last = packets.pop().unwrap();
            for packet in &packets {
                assert_eq!(joiner.take(packet), Ok(None));
                assert_eq!(joiner.take(packet), Ok(None), "twice");
            }
            assert_eq!(joiner.take(&last).unwrap().unwrap(), message);
            assert!(joiner.open.is_empty());
        }
        assert!(split(&message(longest(100) + 1), 100, 0).is_none());
    }

    #[test]
    fn unfinished_and_wrong_messages_do_not_pile_up() {
        let mut joiner = Joiner::default();
        for number in 0..1000 {
            let packets = split(&message(300), 100, number).unwrap();
            assert_eq!(joiner.take(&packets[1]), Ok(None));
        }
        assert_eq!(joiner.open.len(), OPEN);
        for wrong in [
            &[][..],
            &[2],
            &[2, 0, 0, 0],
            &[2, 0, 0, 2, 1],
            &[1, 0, 0, 0, 1],
            &[33, 0, 0, 0, 1],
            // Number 999 has four parts.
            &[3, 231, 3, 0, 1],
        ] {
            assert_eq!(
                joiner.take(&Bytes::copy_from_slice(wrong)),
                Err(()),
                "{wrong:?}"
            );
        }
    }
}
