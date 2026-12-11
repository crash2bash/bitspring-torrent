//! How far an address reaches, and whether one heard of from a stranger is somewhere to go.
//!
//! An address a tracker gives is the tracker's word, and the user chose the tracker. An
//! address a peer gives, or a node of the DHT, is the word of whoever cared to connect:
//! and "go to 127.0.0.1:631" or "go to the router" is a thing such a one may say to have
//! us knock on doors it cannot reach itself. So what a stranger tells of is gone to only
//! if anybody could go there, or if the stranger is itself from the same kind of place:
//! peers on one home network do tell one another of their neighbours.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// How far an address reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Nobody is there: no address at all, or one for many at once.
    Nowhere,
    /// This machine.
    Here,
    /// The wire this machine is on.
    Link,
    /// A network of somebody's own.
    Private,
    /// Anybody's to go to.
    World,
}

fn v4(ip: Ipv4Addr) -> Reach {
    let [a, b, ..] = ip.octets();
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || a == 0 || a >= 240 {
        Reach::Nowhere
    } else if ip.is_loopback() {
        Reach::Here
    } else if ip.is_link_local() {
        Reach::Link
    } else if ip.is_private() || (a == 100 && (64..128).contains(&b)) {
        // The second is what a provider puts many of its customers behind.
        Reach::Private
    } else {
        Reach::World
    }
}

fn v6(ip: Ipv6Addr) -> Reach {
    let first = ip.segments()[0];
    if ip.is_unspecified() || ip.is_multicast() {
        Reach::Nowhere
    } else if ip.is_loopback() {
        Reach::Here
    } else if first & 0xFFC0 == 0xFE80 {
        Reach::Link
    } else if first & 0xFE00 == 0xFC00 {
        Reach::Private
    } else {
        Reach::World
    }
}

pub fn reach(ip: IpAddr) -> Reach {
    match ip.to_canonical() {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => v6(ip),
    }
}

/// The lowest port a stranger's word is taken for. Below it are the ports of a system's
/// own services, where no peer listens and something else may.
pub const LOWEST_PORT: u16 = 1024;

/// Whether an address `teller` told of is somewhere to go. With no teller known, only
/// what anybody could go to is.
pub fn worth_going(addr: SocketAddr, teller: Option<IpAddr>) -> bool {
    if addr.port() < LOWEST_PORT {
        return false;
    }
    match reach(addr.ip()) {
        Reach::Nowhere => false,
        Reach::World => true,
        near => teller.is_some_and(|teller| reach(teller) == near),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn how_far_addresses_reach() {
        for (text, expected) in [
            ("0.0.0.0", Reach::Nowhere),
            ("0.1.2.3", Reach::Nowhere),
            ("255.255.255.255", Reach::Nowhere),
            ("224.0.0.1", Reach::Nowhere),
            ("240.0.0.1", Reach::Nowhere),
            ("127.0.0.1", Reach::Here),
            ("127.9.9.9", Reach::Here),
            ("169.254.1.1", Reach::Link),
            ("10.1.2.3", Reach::Private),
            ("172.16.0.1", Reach::Private),
            ("172.32.0.1", Reach::World),
            ("192.168.1.1", Reach::Private),
            ("100.64.0.1", Reach::Private),
            ("100.128.0.1", Reach::World),
            ("8.8.8.8", Reach::World),
            ("::", Reach::Nowhere),
            ("ff02::1", Reach::Nowhere),
            ("::1", Reach::Here),
            ("fe80::1", Reach::Link),
            ("fd00::1", Reach::Private),
            ("2001:db8::1", Reach::World),
            // An IPv4 address written as IPv6 is that IPv4 address.
            ("::ffff:127.0.0.1", Reach::Here),
            ("::ffff:192.168.0.1", Reach::Private),
            ("::ffff:8.8.8.8", Reach::World),
        ] {
            assert_eq!(reach(ip(text)), expected, "{text}");
        }
    }

    #[test]
    fn a_strangers_word_is_taken_for_where_it_could_itself_be() {
        let at = |text: &str, port: u16| SocketAddr::new(ip(text), port);
        // Anybody's to go to, whoever says so; but not to the ports of a system's own.
        assert!(worth_going(at("8.8.8.8", 6881), None));
        assert!(worth_going(at("8.8.8.8", 6881), Some(ip("10.0.0.1"))));
        assert!(!worth_going(at("8.8.8.8", 443), Some(ip("9.9.9.9"))));
        assert!(!worth_going(at("8.8.8.8", 0), None));
        // This machine and somebody's own network: only on the word of one from there.
        assert!(!worth_going(at("127.0.0.1", 6881), Some(ip("8.8.8.8"))));
        assert!(!worth_going(at("127.0.0.1", 6881), None));
        assert!(worth_going(at("127.0.0.1", 6881), Some(ip("127.0.0.1"))));
        assert!(!worth_going(at("192.168.1.1", 8080), Some(ip("8.8.8.8"))));
        assert!(worth_going(at("192.168.1.7", 6881), Some(ip("10.0.0.2"))));
        assert!(!worth_going(at("192.168.1.7", 6881), Some(ip("127.0.0.1"))));
        assert!(!worth_going(at("169.254.169.254", 8080), Some(ip("10.0.0.2"))));
        assert!(!worth_going(at("224.0.0.1", 6881), Some(ip("224.0.0.1"))));
    }
}
