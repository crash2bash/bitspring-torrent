//! Where we are, as others see us.
//!
//! A machine behind a router does not know the address the world sees it at, and has
//! to be told: by the router, by a tracker (BEP 24), by peers (`yourip`, BEP 10), and
//! by finding itself at the far end of a connection it made. What is told is kept
//! here, with who told it and when, and two things are made of it: a peer at one of
//! our addresses and our port is ourselves, and not gone to; and whoever shows how
//! things stand can say where we are seen, and whether anybody can come to us there.
//!
//! None of those who tell is believed alike, nor for the same thing. A torrent is
//! anybody's to write and names its own trackers, and a peer is anybody: so what a
//! tracker says, and what peers say when two of them on two networks say the same,
//! is said on to whoever looks at how things stand, and nothing more is made of it.
//! Were a peer passed over on their word, one torrent's tracker could hide a peer
//! from every other torrent. A peer is ourselves only where the router says we are,
//! at the port it lets in for us and for as long as it says so, the router being ours
//! to ask and nobody else's to answer; or at the very place a connection of ours came
//! back to us from, and no other port of that address, which may be another's. That
//! such a place is where we are seen is said only if, at that moment, somebody had
//! come to us as ourselves, which is the other end of it: one that sends our own name
//! back at us is at most never gone to again itself.

use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use crate::{
    reach::{Reach, reach},
    time::Time,
};

/// What is not heard again in so long is forgotten: addresses change.
pub const FORGOTTEN_AFTER: Duration = Duration::from_secs(60 * 60);
/// So many peers, on as many networks, must say the same for it to be believed.
pub const PEERS_TO_BELIEVE: usize = 2;
/// A connection of ours that comes back to us is answered within this long of our
/// having been come to as ourselves: the two are the two ends of one.
const MEANWHILE: Duration = Duration::from_secs(60);
/// No more addresses are kept than this, whoever says what.
const MOST: usize = 16;
/// No more peers' words are kept of one address than this.
const MOST_VOICES: usize = 8;
/// No more places are kept that answered as us than this.
const MOST_ANSWERED: usize = 32;

/// One of the addresses we are seen at, and who says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnAddress {
    pub ip: IpAddr,
    /// The router says it is its outside address.
    pub router: bool,
    /// A tracker saw us at it.
    pub tracker: bool,
    /// How many peers, each on a network of its own, say they see us at it.
    pub peers: usize,
    /// A connection to it came back to us, at one port of it or another.
    pub itself: bool,
}

impl OwnAddress {
    /// Whether it is an address of the internet, and not one of a provider's network or
    /// of another router: at such a one nobody outside can come to us, whatever the
    /// router lets in, unless whatever is before it lets the port in as well.
    pub fn outer(&self) -> bool {
        reach(self.ip) == Reach::World
    }

    fn weight(&self) -> usize {
        usize::from(self.router) * 4 + usize::from(self.tracker) * 2 + usize::from(self.itself) * 2 + self.peers.min(3)
    }

    /// Whose word it rests on: ours, a tracker's, or peers' alone.
    fn rank(&self) -> Rank {
        match () {
            () if self.router => Rank::Ours,
            () if self.tracker || self.itself => Rank::Tracker,
            () => Rank::Peers,
        }
    }
}

/// Whose word an address rests on, the least first: room is made for the word of one
/// by what rests on the word of those before it, and never the other way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Peers,
    Tracker,
    Ours,
}

/// The network an address is on, as far as one who has a network has all of it: two
/// peers on one are one voice, being as likely one hand.
fn network(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(ip) => IpAddr::V4((ip.to_bits() & 0xFFFF_FF00).into()),
        IpAddr::V6(ip) => IpAddr::V6((ip.to_bits() & (u128::MAX << 80)).into()),
    }
}

#[derive(Debug)]
struct Known {
    ip: IpAddr,
    router: Option<Time>,
    tracker: Option<Time>,
    itself: Option<Time>,
    /// The peers that say so, by the network each is on, and when it last did.
    voices: Vec<(IpAddr, Time)>,
}

fn fresh(at: Time, now: Time) -> bool {
    now.since(at) < FORGOTTEN_AFTER
}

impl Known {
    fn said(&self, now: Time) -> OwnAddress {
        let still = |at: Option<Time>| at.is_some_and(|at| fresh(at, now));
        OwnAddress {
            ip: self.ip,
            router: still(self.router),
            tracker: still(self.tracker),
            peers: self.voices.iter().filter(|(_, at)| fresh(*at, now)).count(),
            itself: still(self.itself),
        }
    }

    fn believed(&self, now: Time) -> bool {
        let said = self.said(now);
        said.router || said.tracker || said.itself || said.peers >= PEERS_TO_BELIEVE
    }
}

/// What is known of where we are.
#[derive(Debug, Default)]
pub struct OwnAddresses {
    known: Vec<Known>,
    /// Places a connection to which was answered by us: ours at whatever port, as one
    /// behind a port a router forwards is.
    answered: Vec<(SocketAddr, Time)>,
    /// When somebody last came to us as ourselves, and has not been matched with a
    /// connection of ours that came back.
    came: Option<Time>,
    passed_over: u64,
}

impl OwnAddresses {
    /// Forgets what has not been heard in a long time.
    fn forget(&mut self, now: Time) {
        self.answered.retain(|(_, at)| fresh(*at, now));
        for known in &mut self.known {
            known.voices.retain(|(_, at)| fresh(*at, now));
        }
        let heard = |known: &Known| {
            known.said(now) != OwnAddress { ip: known.ip, router: false, tracker: false, peers: 0, itself: false }
        };
        self.known.retain(heard);
    }

    /// Where what is said of an address is kept, if it is one anybody can be at and
    /// there is room, for one whose word is `by`. When there is none, room is made by
    /// what rests on a lesser word, the least of it first; and for a peer's, only by
    /// what nobody is believed about yet.
    fn of(&mut self, ip: IpAddr, by: Rank, now: Time) -> Option<&mut Known> {
        let ip = ip.to_canonical();
        if reach(ip) == Reach::Nowhere {
            return None;
        }
        if let Some(at) = self.known.iter().position(|known| known.ip == ip) {
            return self.known.get_mut(at);
        }
        if self.known.len() >= MOST {
            self.forget(now);
        }
        if self.known.len() >= MOST {
            let lesser = |known: &&Known| match by {
                Rank::Peers => !known.believed(now),
                by => known.said(now).rank() < by,
            };
            let least = |known: &Known| (known.said(now).rank(), known.voices.len());
            let at = self.known.iter().filter(lesser).min_by_key(|known| least(known)).map(|known| known.ip)?;
            self.known.retain(|known| known.ip != at);
        }
        self.known.push(Known { ip, router: None, tracker: None, itself: None, voices: Vec::new() });
        self.known.last_mut()
    }

    /// What the router says is its outside address, having let peers in at our port:
    /// that and no other from now on, or none, where it lets none in or does not say.
    pub fn router(&mut self, ip: Option<IpAddr>, now: Time) {
        self.known.iter_mut().for_each(|known| known.router = None);
        if let Some(known) = ip.and_then(|ip| self.of(ip, Rank::Ours, now)) {
            known.router = Some(now);
        }
    }

    /// A tracker says it saw us at this address.
    pub fn tracker(&mut self, ip: IpAddr, now: Time) {
        if let Some(known) = self.of(ip, Rank::Tracker, now) {
            known.tracker = Some(now);
        }
    }

    /// Somebody came to us saying it is ourselves: the far end of a connection of
    /// ours, if one comes back answered so within the moment.
    pub fn came_as_ourselves(&mut self, now: Time) {
        self.came = Some(now);
    }

    /// A connection we made to this place was answered as by ourselves. The place is
    /// not one to go to again, whoever answered so. That it is where we are seen is
    /// said only if we were come to as ourselves meanwhile, once for each: the name we
    /// go by is anybody's to send back at us.
    pub fn itself(&mut self, addr: SocketAddr, now: Time) {
        let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
        self.answered.retain(|(known, at)| *known != addr && fresh(*at, now));
        if self.answered.len() >= MOST_ANSWERED {
            self.answered.remove(0);
        }
        self.answered.push((addr, now));
        let came = self.came.take().is_some_and(|came| now.since(came) < MEANWHILE);
        if came && let Some(known) = self.of(addr.ip(), Rank::Tracker, now) {
            known.itself = Some(now);
        }
    }

    /// A peer at `from` says it sees us at `ip`. A network has one word, the last
    /// said from it; and one that is anybody on the internet is heard only of an
    /// address of the internet, having no way to see us anywhere else.
    pub fn peer_says(&mut self, from: IpAddr, ip: IpAddr, now: Time) {
        let (from, ip) = (from.to_canonical(), ip.to_canonical());
        if reach(from) == Reach::World && reach(ip) != Reach::World {
            return;
        }
        let from = network(from);
        for known in &mut self.known {
            known.voices.retain(|(voice, _)| *voice != from);
        }
        if let Some(known) = self.of(ip, Rank::Peers, now) {
            if known.voices.len() >= MOST_VOICES {
                known.voices.remove(0);
            }
            known.voices.push((from, now));
        }
    }

    /// The addresses we are said to be seen at, by one who is believed: IPv4 first,
    /// and of each kind the one most say first. For whoever looks at how things
    /// stand; which of them a peer is passed over at is [`OwnAddresses::is_ours`].
    pub fn believed(&self, now: Time) -> Vec<OwnAddress> {
        let mut said: Vec<OwnAddress> =
            self.known.iter().filter(|known| known.believed(now)).map(|known| known.said(now)).collect();
        said.sort_by_key(|own| (own.ip.is_ipv6(), std::cmp::Reverse(own.weight()), own.ip));
        said
    }

    /// Whether a peer said to be at `addr` is ourselves, we listening at `port`, which
    /// is the port the router lets in for us: it is where a connection was answered
    /// as by us, or at that port at the address the router says is its own. Not at one
    /// a tracker or peers say: their word hides nobody from us. Nor at another port of
    /// an address a connection came back from: that one may be another's.
    pub fn is_ours(&self, addr: SocketAddr, port: u16, now: Time) -> bool {
        let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
        let routers = |known: &Known| known.ip == addr.ip() && known.said(now).router;
        self.answered_as_us(addr, now) || (addr.port() == port && self.known.iter().any(routers))
    }

    /// Whether a connection to this very place was answered as by ourselves: all that
    /// is known of a place gone to in a way the router was not asked to let in.
    pub fn answered_as_us(&self, addr: SocketAddr, now: Time) -> bool {
        let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
        self.answered.iter().any(|(known, at)| *known == addr && fresh(*at, now))
    }

    /// A peer was not gone to, being ourselves.
    pub fn pass_over(&mut self) {
        self.passed_over += 1;
    }

    /// How many peers were not gone to, being ourselves.
    pub fn passed_over(&self) -> u64 {
        self.passed_over
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn at(minutes: u64) -> Time {
        Time::START + Duration::from_secs(minutes * 60)
    }

    #[test]
    fn the_router_and_a_tracker_are_taken_at_their_word_and_a_peer_only_with_another() {
        let mut own = OwnAddresses::default();
        own.router(Some(ip("203.0.114.7")), at(0));
        own.tracker(ip("2001:4860::7"), at(0));
        own.peer_says(ip("198.51.99.1"), ip("192.0.3.9"), at(0));
        let believed = own.believed(at(1));
        assert_eq!(believed.iter().map(|own| own.ip).collect::<Vec<_>>(), [ip("203.0.114.7"), ip("2001:4860::7")]);
        assert!(believed[0].router && !believed[0].tracker && believed[1].tracker && believed[0].outer());
        // The same peer saying it again is one peer still, and so is another on the
        // network it is on, which may be the same hand; one on another network is a
        // second, and then it is believed.
        own.peer_says(ip("198.51.99.1"), ip("192.0.3.9"), at(1));
        own.peer_says(ip("198.51.99.200"), ip("192.0.3.9"), at(1));
        own.peer_says(ip("2001:db8:1:2::1"), ip("192.0.3.9"), at(1));
        own.peer_says(ip("2001:db8:1:3::1"), ip("192.0.3.9"), at(1));
        assert_eq!(own.believed(at(1)).len(), 3);
        assert_eq!(own.believed(at(1))[1].peers, 2);
        // A network has one word: saying another address, it no longer says the first.
        own.peer_says(ip("2001:db8:1:4::1"), ip("192.0.3.10"), at(3));
        assert_eq!(own.believed(at(3)).len(), 2);
        own.peer_says(ip("198.51.100.2"), ip("192.0.3.10"), at(3));
        assert_eq!(own.believed(at(3)).len(), 3);
        // And nobody is passed over on their word, or on a tracker's: only shown.
        for addr in ["192.0.3.10:6881", "[2001:4860::7]:6881"] {
            assert!(!own.is_ours(addr.parse().unwrap(), 6881, at(3)), "{addr}");
        }
        assert!(own.is_ours("203.0.114.7:6881".parse().unwrap(), 6881, at(3)));
    }

    #[test]
    fn a_peer_at_our_address_and_port_is_ourselves_and_so_is_where_we_answered() {
        let mut own = OwnAddresses::default();
        let ours = |own: &OwnAddresses, addr: &str| own.is_ours(addr.parse().unwrap(), 6881, at(1));
        own.router(Some(ip("203.0.114.7")), at(0));
        assert!(ours(&own, "203.0.114.7:6881") && ours(&own, "[::ffff:203.0.114.7]:6881"));
        // Another at the same address, behind the same router, is not us. And the
        // port is let in over TCP for certain, which is not to say the other way too.
        assert!(!ours(&own, "203.0.114.7:6882") && !ours(&own, "203.0.114.8:6881"));
        assert!(!own.answered_as_us("203.0.114.7:6881".parse().unwrap(), at(1)));
        // A port a router sends on to us: found by going there, and ours from then
        // on, that port and no other of the address, which another may have. That
        // we are seen there is said, we being come to as ourselves at that moment.
        own.came_as_ourselves(at(0));
        own.itself("198.51.99.5:40000".parse().unwrap(), at(0));
        assert!(ours(&own, "198.51.99.5:40000") && own.answered_as_us("198.51.99.5:40000".parse().unwrap(), at(1)));
        assert!(!ours(&own, "198.51.99.5:6881") && !ours(&own, "198.51.99.5:40001"));
        // One that sends our name back at us, nobody having come to us so: the place
        // is not gone to again, and that is all. Nor twice on one coming, or a late one.
        own.itself("198.51.99.6:40000".parse().unwrap(), at(0));
        own.came_as_ourselves(at(0));
        own.itself("198.51.99.7:40000".parse().unwrap(), at(0));
        own.itself("198.51.99.8:40000".parse().unwrap(), at(0));
        own.came_as_ourselves(at(0));
        own.itself("198.51.99.9:40000".parse().unwrap(), at(2));
        assert!((6..=9).all(|place| ours(&own, &format!("198.51.99.{place}:40000"))));
        let came_back: Vec<IpAddr> = own.believed(at(3)).iter().filter(|own| own.itself).map(|own| own.ip).collect();
        assert_eq!(came_back, [ip("198.51.99.5"), ip("198.51.99.7")]);
        // The router says another address, or lets nobody in any more: the one it
        // said is not ours on its word from then.
        own.router(Some(ip("203.0.114.9")), at(3));
        assert!(!ours(&own, "203.0.114.7:6881") && ours(&own, "203.0.114.9:6881"));
        own.router(None, at(3));
        assert!(!ours(&own, "203.0.114.9:6881") && own.believed(at(3)).iter().all(|own| !own.router));
        own.pass_over();
        assert_eq!(own.passed_over(), 1);
    }

    #[test]
    fn what_is_not_heard_again_is_forgotten_and_what_cannot_be_is_not_heard() {
        let mut own = OwnAddresses::default();
        own.router(Some(ip("203.0.114.7")), at(0));
        own.tracker(ip("203.0.114.8"), at(30));
        assert_eq!(own.believed(at(59)).len(), 2);
        assert_eq!(own.believed(at(61)).iter().map(|own| own.ip).collect::<Vec<_>>(), [ip("203.0.114.8")]);
        assert!(!own.is_ours("203.0.114.7:6881".parse().unwrap(), 6881, at(61)));
        // Heard again, it is known again.
        own.router(Some(ip("203.0.114.7")), at(62));
        assert_eq!(own.believed(at(63)).len(), 2);

        // Nobody is at no address, or at one for many; and a stranger on the internet
        // has not seen us on a network of somebody's own, as one on that network has.
        let mut own = OwnAddresses::default();
        own.router(Some(ip("0.0.0.0")), at(0));
        own.tracker(ip("224.0.0.1"), at(0));
        for from in ["198.51.99.1", "198.51.99.2"] {
            own.peer_says(ip(from), ip("192.168.1.5"), at(0));
        }
        assert!(own.believed(at(1)).is_empty());
        for from in ["192.168.1.7", "192.168.2.8"] {
            own.peer_says(ip(from), ip("192.168.1.5"), at(0));
        }
        let believed = own.believed(at(1));
        assert_eq!((believed.len(), believed[0].peers, believed[0].outer()), (1, 2, false));
    }

    #[test]
    fn no_more_is_kept_than_so_much_and_what_is_believed_is_not_let_go_for_one_peers_word() {
        let mut own = OwnAddresses::default();
        own.router(Some(ip("203.0.114.7")), at(0));
        // One peer after another, each saying something else: none is believed, and
        // there are never more than so many kept.
        for n in 0..200u32 {
            let from = IpAddr::from([198, 51, (n % 250) as u8 + 1, 1]);
            own.peer_says(from, IpAddr::from([192, 0, 3 + (n / 250) as u8, (n % 250) as u8 + 1]), at(0));
            assert!(own.known.len() <= MOST);
        }
        assert_eq!(own.believed(at(1)).iter().map(|own| own.ip).collect::<Vec<_>>(), [ip("203.0.114.7")]);
        // With every place taken by what trackers say, a peer's word is not taken on,
        // nor another tracker's; the router's is, in place of one of theirs.
        let mut own = OwnAddresses::default();
        for n in 0..MOST as u8 {
            own.tracker(IpAddr::from([203, 0, 114, n + 1]), at(0));
        }
        own.peer_says(ip("198.51.99.1"), ip("192.0.3.9"), at(0));
        own.tracker(ip("192.0.3.11"), at(0));
        assert!(own.believed(at(1)).iter().all(|own| own.tracker));
        own.router(Some(ip("192.0.3.10")), at(0));
        let believed = own.believed(at(1));
        assert_eq!((believed.len(), believed[0].ip, believed[0].router), (MOST, ip("192.0.3.10"), true));
        assert!(own.is_ours("192.0.3.10:6881".parse().unwrap(), 6881, at(1)));
        for n in 0..100u16 {
            own.itself(SocketAddr::new(ip("198.51.99.5"), 1000 + n), at(0));
        }
        assert_eq!(own.answered.len(), MOST_ANSWERED);
    }
}
