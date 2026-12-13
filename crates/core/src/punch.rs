//! Two peers behind routers, brought together by one that both are connected to (BEP 55).
//!
//! A router lets back in what answers something sent out, and nothing else. Two peers
//! each behind one cannot reach one another: unless each sends to the other at the one
//! moment, so that what comes from the other is, to each router, an answer. A peer both
//! are connected to can tell them when. One that could not be reached is asked for of
//! the peer that told of it ([`HolepunchMessage::Rendezvous`]); that peer tells both to
//! go to one another now ([`HolepunchMessage::Connect`]), and each does, over uTP,
//! which is what goes through a hole made so.
//!
//! All three of them take somebody's word for something, so each is held in bounds:
//!
//! - **Asking.** Only a peer that told of the one that could not be reached is asked,
//!   and only if that one was said to know this; an address is asked for once in a long
//!   while, and a few are asked for at a time.
//! - **Going where told.** Where it was asked for, yes. Where it was not, this is the
//!   one that could not be reached, and the peer in the middle says so on its own word:
//!   it could send us to anybody. So a peer may tell us to go to a few in a minute and
//!   no more, and what is sent is a few small packets.
//! - **Being in the middle.** Only for two that are both connected here and both know
//!   this, and a few times a minute for any one that asks: [`Sometimes`] is that.
//!
//! What is kept here is who told of whom and what was asked; the rest is the torrent's
//! (`torrent`), which knows its peers.

use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    time::Duration,
};

use crate::{picker::PeerKey, time::Time};

/// The number peers are told to send these messages under.
pub const OUR_ID: u8 = 3;
/// An address that was asked for is not asked for again sooner than this.
const AGAIN: Duration = Duration::from_secs(10 * 60);
/// How long the peer in the middle has to say to go, for that to be what was asked.
const ANSWERED_WITHIN: Duration = Duration::from_secs(30);
/// The most addresses remembered as asked for.
const MOST_ASKED: usize = 64;
/// The most addresses of which it is remembered who told of them, and how many of
/// those who told of each.
const MOST_HEARD_OF: usize = 2000;
const MOST_TELLERS: usize = 4;
/// How many times a minute one peer may have something done at its word.
const A_MINUTE: u8 = 10;

/// Something that is done at somebody's word a few times a minute, and no more.
#[derive(Debug, Default, Clone, Copy)]
pub struct Sometimes {
    since: Option<Time>,
    times: u8,
}

impl Sometimes {
    /// Whether it may be done now; if so, it is counted as done.
    pub fn may(&mut self, now: Time) -> bool {
        if self.since.is_none_or(|since| now.since(since) >= Duration::from_secs(60)) {
            (self.since, self.times) = (Some(now), 0);
        }
        let may = self.times < A_MINUTE;
        self.times += u8::from(may);
        may
    }
}

#[derive(Debug, Clone, Copy)]
struct Asked {
    of: PeerKey,
    at: Time,
    /// The peer in the middle has answered, one way or the other.
    answered: bool,
}

/// Who told of whom, and what was asked of whom.
#[derive(Debug, Default)]
pub struct Punch {
    heard_of: HashMap<SocketAddr, Vec<PeerKey>>,
    /// The addresses heard of, the one heard of longest ago first.
    order: VecDeque<SocketAddr>,
    asked: HashMap<SocketAddr, Asked>,
}

impl Punch {
    /// A peer that knows this told of a peer at `addr`, and said that one knows it too.
    pub fn heard_of(&mut self, addr: SocketAddr, from: PeerKey) {
        if !self.heard_of.contains_key(&addr) {
            if self.order.len() >= MOST_HEARD_OF
                && let Some(oldest) = self.order.pop_front()
            {
                self.heard_of.remove(&oldest);
            }
            self.order.push_back(addr);
        }
        let tellers = self.heard_of.entry(addr).or_default();
        if !tellers.contains(&from) && tellers.len() < MOST_TELLERS {
            tellers.push(from);
        }
    }

    /// A peer that told of the peer at `addr` says it is with it no more: it is not
    /// the one to ask, and its place is for another that tells of that one.
    pub fn parted(&mut self, addr: SocketAddr, from: PeerKey) {
        if let Some(tellers) = self.heard_of.get_mut(&addr) {
            tellers.retain(|teller| *teller != from);
        }
    }

    /// A peer has gone: it is nobody to ask, and nothing is waited for from it.
    pub fn gone(&mut self, key: PeerKey) {
        self.heard_of.values_mut().for_each(|tellers| tellers.retain(|teller| *teller != key));
        self.asked.values_mut().filter(|asked| asked.of == key).for_each(|asked| asked.answered = true);
    }

    /// The peer at `addr` could not be reached. Who to ask to bring us together, if
    /// anybody: one that told of it and, as `there` has it, is still here to ask.
    pub fn unreachable(&mut self, addr: SocketAddr, now: Time, there: impl Fn(PeerKey) -> bool) -> Option<PeerKey> {
        self.asked.retain(|_, asked| now.since(asked.at) < AGAIN);
        if self.asked.contains_key(&addr) || self.asked.len() >= MOST_ASKED {
            return None;
        }
        let of = self.heard_of.get(&addr)?.iter().copied().find(|teller| there(*teller))?;
        self.asked.insert(addr, Asked { of, at: now, answered: false });
        Some(of)
    }

    /// A peer says to go to `addr` now. Whether that is what was asked of it, a while
    /// ago at the most: it is so once. The one asked for may be at another port than
    /// the one it was asked for at, which is where it listens: the peer in the middle
    /// says where it was seen, and that is the far side of its router.
    pub fn told(&mut self, addr: SocketAddr, from: PeerKey, now: Time) -> bool {
        let ours = |asked: &Asked| asked.of == from && !asked.answered && now.since(asked.at) < ANSWERED_WITHIN;
        let asked = match self.asked.get(&addr) {
            Some(asked) => ours(asked).then_some(addr),
            None => self.asked.iter().find(|(at, asked)| at.ip() == addr.ip() && ours(asked)).map(|(at, _)| *at),
        };
        if let Some(asked) = asked.and_then(|at| self.asked.get_mut(&at)) {
            asked.answered = true;
        }
        asked.is_some()
    }

    /// The peer in the middle says it cannot bring us and `addr` together. Another
    /// that told of it may: it is not asked of this one again, and may be asked for
    /// anew, of somebody else, at once. That is so of what was asked of it a while ago
    /// at the most, as it is of its saying to go.
    pub fn refused(&mut self, addr: SocketAddr, from: PeerKey, now: Time) -> bool {
        let ours = |asked: &Asked| asked.of == from && !asked.answered && now.since(asked.at) < ANSWERED_WITHIN;
        if !self.asked.get(&addr).is_some_and(ours) {
            return false;
        }
        self.asked.remove(&addr);
        if let Some(tellers) = self.heard_of.get_mut(&addr) {
            tellers.retain(|teller| *teller != from);
        }
        true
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

    #[test]
    fn what_is_done_at_a_peers_word_is_done_a_few_times_a_minute() {
        let mut sometimes = Sometimes::default();
        let done = |sometimes: &mut Sometimes, now| (0..50).filter(|_| sometimes.may(at(now))).count();
        assert_eq!(done(&mut sometimes, 0), usize::from(A_MINUTE));
        assert_eq!(done(&mut sometimes, 59), 0);
        assert_eq!(done(&mut sometimes, 60), usize::from(A_MINUTE));
    }

    #[test]
    fn one_that_could_not_be_reached_is_asked_for_of_one_that_told_of_it_and_once() {
        let mut punch = Punch::default();
        let all = |_| true;
        // Nobody told of it: there is nobody to ask.
        assert_eq!(punch.unreachable(addr(1), at(0), all), None);
        punch.heard_of(addr(1), PeerKey(7));
        punch.heard_of(addr(1), PeerKey(8));
        punch.heard_of(addr(1), PeerKey(7));
        // The first that told of it and is still here is asked, and nobody again for
        // a long while.
        assert_eq!(punch.unreachable(addr(1), at(0), |key| key != PeerKey(7)), Some(PeerKey(8)));
        assert_eq!(punch.unreachable(addr(1), at(1), all), None);
        // What it says is what was asked only from it, in time, and once.
        assert!(!punch.told(addr(1), PeerKey(7), at(2)));
        assert!(!punch.told(addr(2), PeerKey(8), at(2)));
        assert!(punch.told(addr(1), PeerKey(8), at(2)));
        assert!(!punch.told(addr(1), PeerKey(8), at(3)));
        assert_eq!(punch.unreachable(addr(1), at(599), all), None);
        assert_eq!(punch.unreachable(addr(1), at(600), all), Some(PeerKey(7)));
        assert!(!punch.told(addr(1), PeerKey(7), at(630)));
        // At another port of the one asked for, it is what was asked all the same:
        // once, and from the one that was asked.
        let elsewhere = SocketAddr::new(addr(7).ip(), 40_000);
        punch.heard_of(addr(7), PeerKey(8));
        assert_eq!(punch.unreachable(addr(7), at(640), all), Some(PeerKey(8)));
        assert!(!punch.told(elsewhere, PeerKey(7), at(641)));
        assert!(punch.told(elsewhere, PeerKey(8), at(641)));
        assert!(!punch.told(elsewhere, PeerKey(8), at(641)) && !punch.told(addr(7), PeerKey(8), at(641)));

        // One that says it cannot is not asked again, and another is at once.
        punch.heard_of(addr(2), PeerKey(7));
        punch.heard_of(addr(2), PeerKey(8));
        assert_eq!(punch.unreachable(addr(2), at(700), all), Some(PeerKey(7)));
        assert!(!punch.refused(addr(2), PeerKey(8), at(700)));
        assert!(punch.refused(addr(2), PeerKey(7), at(700)));
        assert!(!punch.refused(addr(2), PeerKey(7), at(700)));
        assert_eq!(punch.unreachable(addr(2), at(701), all), Some(PeerKey(8)));
        assert!(punch.refused(addr(2), PeerKey(8), at(701)));
        assert_eq!(punch.unreachable(addr(2), at(702), all), None);
        // Said too late, it is said of nothing: the one asked for is not asked for anew.
        punch.heard_of(addr(5), PeerKey(7));
        punch.heard_of(addr(5), PeerKey(8));
        assert_eq!(punch.unreachable(addr(5), at(710), all), Some(PeerKey(7)));
        assert!(!punch.refused(addr(5), PeerKey(7), at(740)));
        assert_eq!(punch.unreachable(addr(5), at(741), all), None);
        // One that says it is with a peer no more is not the one to ask for it.
        punch.heard_of(addr(6), PeerKey(7));
        punch.heard_of(addr(6), PeerKey(8));
        punch.parted(addr(6), PeerKey(7));
        punch.parted(addr(9), PeerKey(7));
        assert_eq!(punch.unreachable(addr(6), at(750), all), Some(PeerKey(8)));

        // One that has gone is nobody to ask, and what it says later is nothing.
        punch.heard_of(addr(3), PeerKey(9));
        punch.heard_of(addr(4), PeerKey(9));
        assert_eq!(punch.unreachable(addr(3), at(800), all), Some(PeerKey(9)));
        punch.gone(PeerKey(9));
        assert!(!punch.told(addr(3), PeerKey(9), at(801)));
        assert_eq!(punch.unreachable(addr(4), at(801), all), None);
    }

    #[test]
    fn no_more_is_remembered_than_so_much_whatever_is_told() {
        let mut punch = Punch::default();
        let far = |at: usize| SocketAddr::from(([10, 1, (at >> 8) as u8, at as u8], 6881));
        for at in 0..MOST_HEARD_OF + 500 {
            for teller in 0..10 {
                punch.heard_of(far(at), PeerKey(teller));
            }
        }
        assert_eq!((punch.heard_of.len(), punch.order.len()), (MOST_HEARD_OF, MOST_HEARD_OF));
        assert!(punch.heard_of.values().all(|tellers| tellers.len() == MOST_TELLERS));
        // The ones told of longest ago are the ones forgotten.
        assert!(!punch.heard_of.contains_key(&far(0)) && punch.heard_of.contains_key(&far(MOST_HEARD_OF + 499)));
        // And no more are asked for at a time than so many.
        let asked = (500..MOST_HEARD_OF).filter(|at| punch.unreachable(far(*at), self::at(0), |_| true).is_some());
        assert_eq!(asked.count(), MOST_ASKED);
    }
}
