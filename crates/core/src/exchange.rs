//! Peers telling one another of the peers they have (BEP 11).
//!
//! A peer is told, about once a minute, which peers have come and gone since it was last
//! told; and tells us the same of its own. What it tells is a list of addresses and no
//! more than that: somewhere to try, on its word, which may be nobody's at all. So one
//! peer is heard no more often than the extension lets it speak, and how much of what it
//! says is tried is for the driver to hold in bounds.
//!
//! A torrent marked private takes no part in this (BEP 27): its peers are its tracker's
//! to give.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use crate::{
    reach::Trust,
    time::Time,
    wire::{PexFlags, PexMessage},
};

/// The number peers are told to send their lists under.
pub const OUR_ID: u8 = 2;
/// How often a peer is told what has changed.
pub const EVERY: Duration = Duration::from_secs(60);
/// A peer that speaks again sooner than this is not heard: once a minute is what it may.
const NOT_SOONER: Duration = Duration::from_secs(30);
/// The most peers told of, and the most told gone, in one message.
const AT_ONCE: usize = 50;
/// The most peers one peer is remembered to have been told of.
const MOST_TOLD: usize = 2000;

/// What one peer has been told of the others, and when it spoke last.
#[derive(Debug, Default)]
pub struct Told {
    /// The number it wants our lists sent under, if it takes them.
    their_id: Option<u8>,
    told: BTreeSet<SocketAddr>,
    next: Option<Time>,
    heard: Option<Time>,
}

impl Told {
    /// The peer has said, in its handshake, whether it takes lists and under what number.
    /// It is told the first time at the next look.
    pub fn knows(&mut self, id: Option<u8>, now: Time) {
        if self.their_id.is_none() && id.is_some() {
            self.next = Some(now);
        }
        self.their_id = id;
    }

    /// Whether it is time to tell it.
    pub fn is_due(&self, now: Time) -> bool {
        self.their_id.is_some() && self.next.is_some_and(|next| now >= next)
    }

    /// What to tell it now: who of `there` it has not been told of, and who it was told
    /// of that is there no more. `for_it` says which of them are for this peer to know:
    /// not itself, and not what is on a network it is not on. One that was told and is
    /// not for it to know any more is told gone.
    /// The number to send under and the message; nothing if nothing has changed.
    pub fn tell(
        &mut self,
        there: &BTreeMap<SocketAddr, PexFlags>,
        for_it: impl Fn(&SocketAddr) -> bool,
        now: Time,
    ) -> Option<(u8, Vec<u8>)> {
        let id = self.their_id?;
        self.next = Some(now + EVERY);
        let mut message = PexMessage::default();
        for (addr, flags) in there {
            if message.added.len() == AT_ONCE || self.told.len() >= MOST_TOLD {
                break;
            }
            if for_it(addr) && self.told.insert(*addr) {
                message.added.push((*addr, *flags));
            }
        }
        let gone = |addr: &&SocketAddr| !there.contains_key(addr) || !for_it(addr);
        message.dropped.extend(self.told.iter().filter(gone).take(AT_ONCE));
        for addr in &message.dropped {
            self.told.remove(addr);
        }
        (!message.added.is_empty() || !message.dropped.is_empty()).then(|| (id, message.encode()))
    }

    /// The peer told us of peers: those it added, if it has not spoken too soon and what
    /// it sent is a list at all. `from` is where the peer itself is: what it tells of is
    /// kept only if anybody could go there, or it is on the peer's own small network
    /// ([`Trust::worth_going`]).
    pub fn heard(&mut self, payload: &[u8], from: Option<IpAddr>, trust: Trust, now: Time) -> Vec<SocketAddr> {
        self.heard_with(payload, from, trust, now).0.into_iter().map(|(addr, _)| addr).collect()
    }

    /// The same, with what the peer says of each of those it tells of; and those it
    /// says it is with no more.
    pub fn heard_with(
        &mut self,
        payload: &[u8],
        from: Option<IpAddr>,
        trust: Trust,
        now: Time,
    ) -> (Vec<(SocketAddr, PexFlags)>, Vec<SocketAddr>) {
        if self.heard.is_some_and(|heard| now.since(heard) < NOT_SOONER) {
            return (Vec::new(), Vec::new());
        }
        let Ok(message) = PexMessage::decode(payload) else { return (Vec::new(), Vec::new()) };
        self.heard = Some(now);
        let added = message.added.into_iter().filter(|(addr, _)| trust.worth_going(*addr, from)).collect();
        (added, message.dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Time {
        Time::from_micros(seconds * 1_000_000)
    }

    fn addr(last: u8) -> SocketAddr {
        ([10, 0, 0, last], 6881).into()
    }

    fn there(of: &[u8]) -> BTreeMap<SocketAddr, PexFlags> {
        of.iter().map(|last| (addr(*last), PexFlags(if *last % 2 == 0 { PexFlags::SEED } else { 0 }))).collect()
    }

    #[test]
    fn a_peer_is_told_what_has_changed_since_it_was_told() {
        let mut told = Told::default();
        // One that takes no lists is told nothing, ever.
        assert!(!told.is_due(at(0)));
        assert_eq!(told.tell(&there(&[1, 2]), |_| true, at(0)), None);
        told.knows(Some(7), at(1));
        assert!(told.is_due(at(1)));
        // Everybody there but itself, with what each is.
        let (id, payload) = told.tell(&there(&[1, 2, 3]), |it| *it != addr(3), at(1)).unwrap();
        let message = PexMessage::decode(&payload).unwrap();
        assert_eq!(id, 7);
        assert_eq!(message.added, [(addr(1), PexFlags(0)), (addr(2), PexFlags(PexFlags::SEED))]);
        assert_eq!(message.dropped, []);
        // Not again for a minute, and nothing when nothing has changed.
        assert!(!told.is_due(at(60)) && told.is_due(at(61)));
        assert_eq!(told.tell(&there(&[1, 2, 3]), |it| *it != addr(3), at(61)), None);
        assert!(!told.is_due(at(120)) && told.is_due(at(121)));
        // One came and one went.
        let (_, payload) = told.tell(&there(&[2, 3, 4]), |it| *it != addr(3), at(121)).unwrap();
        let message = PexMessage::decode(&payload).unwrap();
        assert_eq!((message.added, message.dropped), (vec![(addr(4), PexFlags(PexFlags::SEED))], vec![addr(1)]));
        // Saying again that it takes lists does not bring the next time forward.
        told.knows(Some(7), at(130));
        assert!(!told.is_due(at(130)));
    }

    #[test]
    fn no_more_than_fifty_at_a_time_and_the_rest_the_next_time() {
        let mut told = Told::default();
        told.knows(Some(1), at(0));
        let everybody: Vec<u8> = (1..=120).collect();
        let mut heard_of = BTreeSet::new();
        for (round, expected) in [(0, 50), (1, 50), (2, 20)] {
            let (_, payload) = told.tell(&there(&everybody), |_| true, at(round * 61)).unwrap();
            let message = PexMessage::decode(&payload).unwrap();
            assert_eq!(message.added.len(), expected);
            heard_of.extend(message.added.into_iter().map(|(addr, _)| addr));
        }
        assert_eq!(heard_of.len(), 120);
        assert_eq!(told.tell(&there(&everybody), |_| true, at(200)), None);
        // Everybody gone: fifty at a time as well.
        let (_, payload) = told.tell(&there(&[]), |_| true, at(300)).unwrap();
        assert_eq!(PexMessage::decode(&payload).unwrap().dropped.len(), 50);
    }

    #[test]
    fn a_peer_is_heard_once_in_a_while_and_only_of_somewhere() {
        let mut told = Told::default();
        let nowhere: SocketAddr = ([0, 0, 0, 0], 6881).into();
        let no_port: SocketAddr = ([10, 0, 0, 9], 0).into();
        let to_all: SocketAddr = ([224, 0, 0, 1], 6881).into();
        let this_machine: SocketAddr = ([127, 0, 0, 1], 6881).into();
        let abroad: SocketAddr = ([8, 8, 4, 4], 6881).into();
        let said = PexMessage {
            added: [addr(1), nowhere, no_port, to_all, this_machine, abroad].map(|addr| (addr, PexFlags(0))).to_vec(),
            dropped: vec![addr(5)],
        };
        // From one on a network of somebody's own: its neighbours, and whoever is abroad.
        let neighbour = Some(IpAddr::from([10, 0, 0, 77]));
        assert_eq!(told.heard(&said.encode(), neighbour, Trust::default(), at(0)), [addr(1), abroad]);
        // Again at once, and it is not listened to; what is no list does not count as speaking.
        assert_eq!(told.heard(&said.encode(), neighbour, Trust::default(), at(29)), []);
        assert_eq!(told.heard(&said.encode(), neighbour, Trust::default(), at(30)), [addr(1), abroad]);
        assert_eq!(told.heard(b"not a list", neighbour, Trust::default(), at(100)), []);
        // From one abroad, or from nobody knows where: only who is abroad.
        assert_eq!(told.heard(&said.encode(), Some(IpAddr::from([8, 8, 8, 8])), Trust::default(), at(101)), [abroad]);
        assert_eq!(told.heard(&said.encode(), None, Trust::default(), at(200)), [abroad]);
    }
}
