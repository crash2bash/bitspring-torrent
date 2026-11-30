//! Ours (not rqbit's): the addresses this session is reached at, so that it does not
//! connect to itself.
//!
//! Every tracker and the DHT hand our own address back among the peers of a torrent we
//! announced, and a peer on the local network may hand on our address there. Connecting
//! to it takes a connection slot, a handshake both ways and, since it fails, a place in
//! the queue to be tried again. rqbit noticed only once a handshake came back with our
//! own peer id, and the side that was connected to closed the connection without saying
//! why, so the side that connected never heard and kept trying.
//!
//! What is known of our addresses comes from several places, none of them sure alone:
//! the machine's own network interfaces; the router, which says its outside address over
//! UPnP (behind a provider's NAT that is an address of the provider's network, which
//! miniupnpd, on most routers, does not say at all: it answers with none); trackers
//! that say what address they saw us at (BEP 24); peers that say the same in their
//! extended handshake (BEP 10's `yourip`), taken once two of them agree, as any one may be
//! wrong or lie; and a connection answered with our own peer id, which is certain. A peer
//! is ours when it is at one of those addresses and at our port, or at an address that
//! answered as us. Another machine behind the same NAT shares the address but not the
//! port, and is still connected to.
//!
//! Addresses change (a laptop moves to another network, a provider hands out another), so
//! what is not heard again within an hour is forgotten.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use parking_lot::Mutex;

/// How long what was learned of an address holds without being heard again.
const HOLDS_FOR: Duration = Duration::from_secs(60 * 60);
/// How many peers have to say an address is ours before it is taken for ours.
const PEERS_AGREEING: usize = 2;
/// How many peers that said so are remembered for each address: enough to count.
const PEERS_KEPT: usize = 16;
/// How often the machine's network interfaces are listed again.
const INTERFACES_EVERY: Duration = Duration::from_secs(30);

/// One of our addresses as known: what said it is ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnAddress {
    pub ip: IpAddr,
    /// The router says it is its outside address (UPnP).
    pub router: bool,
    /// A tracker saw us at it (BEP 24).
    pub tracker: bool,
    /// How many peers said they saw us at it.
    pub peers: usize,
    /// A connection to it was answered by this session itself.
    pub itself: bool,
}

#[derive(Default)]
struct Heard {
    router: Option<Instant>,
    tracker: Option<Instant>,
    itself: Option<Instant>,
    peers: HashMap<IpAddr, Instant>,
}

impl Heard {
    /// Forgets what no longer holds; whether anything is left.
    fn keep_fresh(&mut self, now: Instant) -> bool {
        let fresh = |at: &Option<Instant>| at.filter(|at| now.duration_since(*at) < HOLDS_FOR);
        self.router = fresh(&self.router);
        self.tracker = fresh(&self.tracker);
        self.itself = fresh(&self.itself);
        self.peers.retain(|_, at| now.duration_since(*at) < HOLDS_FOR);
        self.router.is_some() || self.tracker.is_some() || self.itself.is_some() || !self.peers.is_empty()
    }

    fn taken_for_ours(&self) -> bool {
        self.router.is_some()
            || self.tracker.is_some()
            || self.itself.is_some()
            || self.peers.len() >= PEERS_AGREEING
    }

    fn last(&self) -> Option<Instant> {
        [self.router, self.tracker, self.itself]
            .into_iter()
            .flatten()
            .chain(self.peers.values().copied())
            .max()
    }
}

#[derive(Default)]
struct Inner {
    ips: HashMap<IpAddr, Heard>,
    /// Addresses whose connection was answered with our own peer id, at whatever port.
    selves: HashMap<SocketAddr, Instant>,
    interfaces: HashSet<IpAddr>,
    interfaces_at: Option<Instant>,
    /// When the router last answered with no outside address.
    router_hides: Option<Instant>,
}

pub struct OwnAddresses {
    /// The ports peers reach us at: the one listened on and the one announced.
    ports: Vec<u16>,
    inner: Mutex<Inner>,
    passed_over: AtomicU64,
    list_interfaces: fn() -> Vec<IpAddr>,
}

impl std::fmt::Debug for OwnAddresses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnAddresses")
            .field("ports", &self.ports)
            .field("known", &self.known())
            .finish()
    }
}

fn interfaces() -> Vec<IpAddr> {
    use network_interface::{NetworkInterface, NetworkInterfaceConfig};
    match NetworkInterface::show() {
        Ok(nics) => nics
            .iter()
            .flat_map(|n| n.addr.iter().map(|a| a.ip()))
            .collect(),
        Err(e) => {
            tracing::debug!("could not list the network interfaces: {e:#}");
            Vec::new()
        }
    }
}

impl OwnAddresses {
    pub fn new(ports: impl IntoIterator<Item = u16>) -> Self {
        Self::with_interfaces(ports, interfaces)
    }

    fn with_interfaces(ports: impl IntoIterator<Item = u16>, list_interfaces: fn() -> Vec<IpAddr>) -> Self {
        let mut ports: Vec<u16> = ports.into_iter().filter(|p| *p != 0).collect();
        ports.sort_unstable();
        ports.dedup();
        Self {
            ports,
            inner: Mutex::new(Inner::default()),
            passed_over: AtomicU64::new(0),
            list_interfaces,
        }
    }

    fn heard(&self, ip: IpAddr, f: impl FnOnce(&mut Heard, Instant)) {
        let ip = ip.to_canonical();
        if ip.is_unspecified() || ip.is_multicast() {
            return;
        }
        let now = Instant::now();
        let mut g = self.inner.lock();
        let heard = g.ips.entry(ip).or_default();
        f(heard, now);
    }

    /// The router says this is its outside address; `None`: it answered with none.
    pub fn router_says(&self, ip: Option<IpAddr>) {
        match ip {
            Some(ip) => {
                self.inner.lock().router_hides = None;
                self.heard(ip, |h, now| h.router = Some(now));
            }
            None => self.inner.lock().router_hides = Some(Instant::now()),
        }
    }

    /// Whether the router, asked for its outside address, lately answered with none. A
    /// router that is connected does that when its address is not of the internet: it is
    /// behind another NAT, a provider's as a rule.
    pub fn router_hides_its_address(&self) -> bool {
        self.inner
            .lock()
            .router_hides
            .is_some_and(|at| at.elapsed() < HOLDS_FOR)
    }

    /// A tracker says it saw us at this address.
    pub fn tracker_says(&self, ip: IpAddr) {
        self.heard(ip, |h, now| h.tracker = Some(now));
    }

    /// A peer (at `peer`) says it sees us at this address.
    pub fn peer_says(&self, ip: IpAddr, peer: IpAddr) {
        let peer = peer.to_canonical();
        self.heard(ip, |h, now| {
            if h.peers.len() >= PEERS_KEPT && !h.peers.contains_key(&peer) {
                // Make room by the one heard from longest ago.
                if let Some(oldest) = h.peers.iter().min_by_key(|(_, at)| **at).map(|(p, _)| *p) {
                    h.peers.remove(&oldest);
                }
            }
            h.peers.insert(peer, now);
        });
    }

    /// A connection to this address was answered with our own peer id.
    pub fn answered_by_ourselves(&self, addr: SocketAddr) {
        let addr = canonical(addr);
        tracing::debug!(%addr, "this address is our own");
        self.heard(addr.ip(), |h, now| h.itself = Some(now));
        self.inner.lock().selves.insert(addr, Instant::now());
    }

    /// Whether a peer at this address would be ourselves.
    pub fn is_own(&self, addr: SocketAddr) -> bool {
        let addr = canonical(addr);
        let ip = addr.ip();
        let now = Instant::now();
        let mut g = self.inner.lock();
        if let Some(at) = g.selves.get(&addr) {
            if now.duration_since(*at) < HOLDS_FOR {
                return true;
            }
            g.selves.remove(&addr);
        }
        if !self.ports.contains(&addr.port()) {
            return false;
        }
        if ip.is_loopback() || ip.is_unspecified() {
            return true;
        }
        if g.interfaces_at.is_none_or(|at| now.duration_since(at) >= INTERFACES_EVERY) {
            g.interfaces = (self.list_interfaces)().into_iter().map(|ip| ip.to_canonical()).collect();
            g.interfaces_at = Some(now);
        }
        if g.interfaces.contains(&ip) {
            return true;
        }
        match g.ips.get_mut(&ip) {
            Some(heard) => {
                if !heard.keep_fresh(now) {
                    g.ips.remove(&ip);
                    return false;
                }
                heard.taken_for_ours()
            }
            None => false,
        }
    }

    /// Whether a peer at this address would be ourselves; one that would is counted as
    /// passed over.
    pub fn pass_over(&self, addr: SocketAddr) -> bool {
        let own = self.is_own(addr);
        if own {
            self.passed_over.fetch_add(1, Ordering::Relaxed);
        }
        own
    }

    /// How many peers were not connected to as they were ourselves.
    pub fn passed_over(&self) -> u64 {
        self.passed_over.load(Ordering::Relaxed)
    }

    /// The addresses taken for ours, other than those of the machine's own interfaces:
    /// the ones the world sees us at. IPv4 first; of each, the best attested first.
    pub fn known(&self) -> Vec<OwnAddress> {
        let now = Instant::now();
        let mut g = self.inner.lock();
        g.ips.retain(|_, h| h.keep_fresh(now));
        let mut known: Vec<(OwnAddress, Option<Instant>)> = g
            .ips
            .iter()
            .filter(|(_, h)| h.taken_for_ours())
            .map(|(ip, h)| {
                (
                    OwnAddress {
                        ip: *ip,
                        router: h.router.is_some(),
                        tracker: h.tracker.is_some(),
                        peers: h.peers.len(),
                        itself: h.itself.is_some(),
                    },
                    h.last(),
                )
            })
            .collect();
        let weight = |a: &OwnAddress| {
            usize::from(a.itself) * 4 + usize::from(a.tracker) * 2 + usize::from(a.router) + a.peers.min(PEERS_KEPT)
        };
        known.sort_by(|(a, at), (b, bt)| {
            a.ip.is_ipv6()
                .cmp(&b.ip.is_ipv6())
                .then(weight(b).cmp(&weight(a)))
                .then(bt.cmp(at))
        });
        known.into_iter().map(|(a, _)| a).collect()
    }
}

fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan() -> Vec<IpAddr> {
        vec!["192.168.1.20".parse().unwrap(), "fe80::1".parse().unwrap()]
    }

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn our_interfaces_and_loopback_at_our_port() {
        let own = OwnAddresses::with_interfaces([4240], lan);
        assert!(own.is_own(at("192.168.1.20:4240")));
        assert!(own.is_own(at("127.0.0.1:4240")));
        assert!(own.is_own(at("[::ffff:192.168.1.20]:4240")));
        // Another program on this machine, or another machine on the network.
        assert!(!own.is_own(at("192.168.1.20:6881")));
        assert!(!own.is_own(at("192.168.1.21:4240")));
    }

    #[test]
    fn what_the_router_and_trackers_say_is_taken_at_once() {
        let own = OwnAddresses::with_interfaces([4240], Vec::new);
        assert!(!own.is_own(at("100.72.14.9:4240")));
        own.router_says(Some("100.72.14.9".parse().unwrap()));
        own.tracker_says("93.184.216.34".parse().unwrap());
        assert!(own.is_own(at("100.72.14.9:4240")));
        assert!(own.is_own(at("93.184.216.34:4240")));
        // Somebody else behind the same NAT.
        assert!(!own.is_own(at("93.184.216.34:51413")));
    }

    #[test]
    fn peers_are_believed_when_two_agree() {
        let own = OwnAddresses::with_interfaces([4240], Vec::new);
        let ip: IpAddr = "93.184.216.34".parse().unwrap();
        own.peer_says(ip, "1.1.1.1".parse().unwrap());
        own.peer_says(ip, "1.1.1.1".parse().unwrap());
        assert!(!own.is_own(at("93.184.216.34:4240")), "one peer, twice");
        own.peer_says(ip, "8.8.8.8".parse().unwrap());
        assert!(own.is_own(at("93.184.216.34:4240")));
        assert_eq!(own.known()[0].peers, 2);
    }

    #[test]
    fn an_address_that_answered_as_us_at_any_port() {
        let own = OwnAddresses::with_interfaces([4240], Vec::new);
        // A NAT that maps our port to another outside.
        own.answered_by_ourselves(at("93.184.216.34:61002"));
        assert!(own.is_own(at("93.184.216.34:61002")));
        assert!(own.is_own(at("[::ffff:93.184.216.34]:61002")));
        // And the address is ours at our own port too.
        assert!(own.is_own(at("93.184.216.34:4240")));
        assert!(!own.is_own(at("93.184.216.34:61003")));
        assert!(own.known()[0].itself);
    }

    #[test]
    fn the_best_attested_first_and_ipv4_before_ipv6() {
        let own = OwnAddresses::with_interfaces([4240], Vec::new);
        own.tracker_says("2001:db8::7".parse().unwrap());
        own.router_says(Some("100.72.14.9".parse().unwrap()));
        own.tracker_says("93.184.216.34".parse().unwrap());
        own.peer_says("93.184.216.34".parse().unwrap(), "1.1.1.1".parse().unwrap());
        // A single peer's word is not shown.
        own.peer_says("5.5.5.5".parse().unwrap(), "1.1.1.1".parse().unwrap());
        let ips: Vec<String> = own.known().iter().map(|a| a.ip.to_string()).collect();
        assert_eq!(ips, ["93.184.216.34", "100.72.14.9", "2001:db8::7"]);
    }

    #[test]
    fn a_router_that_will_not_say_its_address() {
        let own = OwnAddresses::with_interfaces([4240], Vec::new);
        assert!(!own.router_hides_its_address());
        own.router_says(None);
        assert!(own.router_hides_its_address());
        assert!(own.known().is_empty());
        own.router_says(Some("93.184.216.34".parse().unwrap()));
        assert!(!own.router_hides_its_address());
    }

    #[test]
    fn passed_over_peers_are_counted() {
        let own = OwnAddresses::with_interfaces([4240, 4241], lan);
        assert!(own.pass_over(at("192.168.1.20:4241")));
        assert!(!own.pass_over(at("192.168.1.30:4241")));
        assert_eq!(own.passed_over(), 1);
    }

    #[test]
    fn a_peer_cannot_fill_the_list_with_its_friends() {
        let own = OwnAddresses::with_interfaces([4240], Vec::new);
        let ip: IpAddr = "93.184.216.34".parse().unwrap();
        for i in 0..100u8 {
            own.peer_says(ip, IpAddr::from([10, 0, 0, i]));
        }
        assert_eq!(own.known()[0].peers, PEERS_KEPT);
    }
}
