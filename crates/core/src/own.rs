//! Where we are, as others see us.
//!
//! A machine behind a router does not know the address the world sees it at, and has
//! to be told: by the router, by a tracker (BEP 24), by peers (`yourip`, BEP 10), and
//! by finding itself at the far end of a connection it made. What is told is kept
//! here, with who told it and when, and two things are made of it: a peer at one of
//! our addresses and our port is ourselves, and not gone to; and whoever shows how
//! things stand can say where we are seen, and whether anybody can come to us there.
//!
//! None of those who tell is believed alike. The router and a tracker are taken at
//! their word, one being ours and the other chosen by the torrent; a peer is anybody,
//! and what one says is nothing until another, at another address, says the same.
//! Being believed costs little either way: an address taken for ours is one address,
//! at our own port, that is not gone to.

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
/// So many peers, at as many addresses, must say the same for it to be believed.
pub const PEERS_TO_BELIEVE: usize = 2;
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
    /// How many peers, each at an address of its own, say they see us at it.
    pub peers: usize,
    /// A connection to it reached us ourselves.
    pub itself: bool,
}

impl OwnAddress {
    /// Whether it is an address of the internet, and not one of a provider's network or
    /// of another router: at such a one nobody outside can come to us, whatever the
    /// router lets in.
    pub fn outer(&self) -> bool {
        reach(self.ip) == Reach::World
    }

    fn weight(&self) -> usize {
        usize::from(self.router) * 4 + usize::from(self.tracker) * 2 + usize::from(self.itself) * 2 + self.peers.min(3)
    }
}

#[derive(Debug)]
struct Known {
    ip: IpAddr,
    router: Option<Time>,
    tracker: Option<Time>,
    itself: Option<Time>,
    /// The peers that say so, by where each is, and when it last did.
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
    /// there is room: when there is none, what is believed is not let go for what one
    /// peer says.
    fn of(&mut self, ip: IpAddr, now: Time) -> Option<&mut Known> {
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
            // The one fewest say, of those nobody is believed about.
            let weakest = self.known.iter().enumerate().filter(|(_, known)| !known.believed(now));
            let (at, _) = weakest.min_by_key(|(_, known)| known.voices.len())?;
            self.known.swap_remove(at);
        }
        self.known.push(Known { ip, router: None, tracker: None, itself: None, voices: Vec::new() });
        self.known.last_mut()
    }

    /// The router says this is its outside address.
    pub fn router(&mut self, ip: IpAddr, now: Time) {
        if let Some(known) = self.of(ip, now) {
            known.router = Some(now);
        }
    }

    /// A tracker says it saw us at this address.
    pub fn tracker(&mut self, ip: IpAddr, now: Time) {
        if let Some(known) = self.of(ip, now) {
            known.tracker = Some(now);
        }
    }

    /// A connection we made to this place was answered by ourselves.
    pub fn itself(&mut self, addr: SocketAddr, now: Time) {
        let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
        self.answered.retain(|(known, at)| *known != addr && fresh(*at, now));
        if self.answered.len() >= MOST_ANSWERED {
            self.answered.remove(0);
        }
        self.answered.push((addr, now));
        if let Some(known) = self.of(addr.ip(), now) {
            known.itself = Some(now);
        }
    }

    /// A peer at `from` says it sees us at `ip`. It has one word, the last it said; and
    /// one that is anybody on the internet is heard only of an address of the internet,
    /// having no way to see us anywhere else.
    pub fn peer_says(&mut self, from: IpAddr, ip: IpAddr, now: Time) {
        let (from, ip) = (from.to_canonical(), ip.to_canonical());
        if reach(from) == Reach::World && reach(ip) != Reach::World {
            return;
        }
        for known in &mut self.known {
            known.voices.retain(|(voice, _)| *voice != from);
        }
        if let Some(known) = self.of(ip, now) {
            if known.voices.len() >= MOST_VOICES {
                known.voices.remove(0);
            }
            known.voices.push((from, now));
        }
    }

    /// The addresses we are taken to be seen at: IPv4 first, and of each kind the one
    /// most say first.
    pub fn believed(&self, now: Time) -> Vec<OwnAddress> {
        let mut said: Vec<OwnAddress> =
            self.known.iter().filter(|known| known.believed(now)).map(|known| known.said(now)).collect();
        said.sort_by_key(|own| (own.ip.is_ipv6(), std::cmp::Reverse(own.weight()), own.ip));
        said
    }

    /// Whether a peer said to be at `addr` is ourselves, we listening at `port`: it is
    /// at one of our addresses and our port, or where a connection was answered by us.
    pub fn is_ours(&self, addr: SocketAddr, port: u16, now: Time) -> bool {
        let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
        let answered = self.answered.iter().any(|(known, at)| *known == addr && fresh(*at, now));
        let at_ours = || self.known.iter().any(|known| known.ip == addr.ip() && known.believed(now));
        answered || (addr.port() == port && at_ours())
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
        own.router(ip("203.0.114.7"), at(0));
        own.tracker(ip("2001:4860::7"), at(0));
        own.peer_says(ip("198.51.99.1"), ip("192.0.3.9"), at(0));
        let believed = own.believed(at(1));
        assert_eq!(believed.iter().map(|own| own.ip).collect::<Vec<_>>(), [ip("203.0.114.7"), ip("2001:4860::7")]);
        assert!(believed[0].router && !believed[0].tracker && believed[1].tracker && believed[0].outer());
        // The same peer saying it again is one peer still; another at the same address
        // is the same peer; one somewhere else is a second, and then it is believed.
        own.peer_says(ip("198.51.99.1"), ip("192.0.3.9"), at(1));
        assert_eq!(own.believed(at(1)).len(), 2);
        own.peer_says(ip("198.51.99.2"), ip("192.0.3.9"), at(2));
        let believed = own.believed(at(2));
        assert_eq!((believed.len(), believed[1].ip, believed[1].peers), (3, ip("192.0.3.9"), 2));
        // A peer has one word: saying another address, it no longer says the first.
        own.peer_says(ip("198.51.99.2"), ip("192.0.3.10"), at(3));
        assert_eq!(own.believed(at(3)).len(), 2);
    }

    #[test]
    fn a_peer_at_our_address_and_port_is_ourselves_and_so_is_where_we_answered() {
        let mut own = OwnAddresses::default();
        let ours = |own: &OwnAddresses, addr: &str| own.is_ours(addr.parse().unwrap(), 6881, at(1));
        own.router(ip("203.0.114.7"), at(0));
        assert!(ours(&own, "203.0.114.7:6881") && ours(&own, "[::ffff:203.0.114.7]:6881"));
        // Another at the same address, behind the same router, is not us.
        assert!(!ours(&own, "203.0.114.7:6882") && !ours(&own, "203.0.114.8:6881"));
        // A port a router sends on to us: found by going there, and ours from then on.
        own.itself("198.51.99.5:40000".parse().unwrap(), at(0));
        assert!(ours(&own, "198.51.99.5:40000") && ours(&own, "198.51.99.5:6881") && !ours(&own, "198.51.99.5:40001"));
        assert!(own.believed(at(1)).iter().any(|own| own.ip == ip("198.51.99.5") && own.itself));
        own.pass_over();
        assert_eq!(own.passed_over(), 1);
    }

    #[test]
    fn what_is_not_heard_again_is_forgotten_and_what_cannot_be_is_not_heard() {
        let mut own = OwnAddresses::default();
        own.router(ip("203.0.114.7"), at(0));
        own.tracker(ip("203.0.114.8"), at(30));
        assert_eq!(own.believed(at(59)).len(), 2);
        assert_eq!(own.believed(at(61)).iter().map(|own| own.ip).collect::<Vec<_>>(), [ip("203.0.114.8")]);
        assert!(!own.is_ours("203.0.114.7:6881".parse().unwrap(), 6881, at(61)));
        // Heard again, it is known again.
        own.router(ip("203.0.114.7"), at(62));
        assert_eq!(own.believed(at(63)).len(), 2);

        // Nobody is at no address, or at one for many; and a stranger on the internet
        // has not seen us on a network of somebody's own, as one on that network has.
        let mut own = OwnAddresses::default();
        own.router(ip("0.0.0.0"), at(0));
        own.tracker(ip("224.0.0.1"), at(0));
        for from in ["198.51.99.1", "198.51.99.2"] {
            own.peer_says(ip(from), ip("192.168.1.5"), at(0));
        }
        assert!(own.believed(at(1)).is_empty());
        for from in ["192.168.1.7", "192.168.1.8"] {
            own.peer_says(ip(from), ip("192.168.1.5"), at(0));
        }
        let believed = own.believed(at(1));
        assert_eq!((believed.len(), believed[0].peers, believed[0].outer()), (1, 2, false));
    }

    #[test]
    fn no_more_is_kept_than_so_much_and_what_is_believed_is_not_let_go_for_one_peers_word() {
        let mut own = OwnAddresses::default();
        own.router(ip("203.0.114.7"), at(0));
        // One peer after another, each saying something else: none is believed, and
        // there are never more than so many kept.
        for n in 0..200u32 {
            let from = IpAddr::from([198, 51, 99, (n % 250) as u8 + 1]);
            own.peer_says(from, IpAddr::from([192, 0, 3 + (n / 250) as u8, (n % 250) as u8 + 1]), at(0));
            assert!(own.known.len() <= MOST);
        }
        assert_eq!(own.believed(at(1)).iter().map(|own| own.ip).collect::<Vec<_>>(), [ip("203.0.114.7")]);
        // With every place taken by what is believed, another is not taken on.
        let mut own = OwnAddresses::default();
        for n in 0..MOST as u8 {
            own.tracker(IpAddr::from([203, 0, 114, n + 1]), at(0));
        }
        own.peer_says(ip("198.51.99.1"), ip("192.0.3.9"), at(0));
        own.router(ip("192.0.3.10"), at(0));
        assert_eq!(own.believed(at(1)).len(), MOST);
        assert!(own.believed(at(1)).iter().all(|own| own.tracker));
        for n in 0..100u16 {
            own.itself(SocketAddr::new(ip("198.51.99.5"), 1000 + n), at(0));
        }
        assert_eq!(own.answered.len(), MOST_ANSWERED);
    }
}
