//! How far an address reaches, and whether one heard of from a stranger is somewhere to go.
//!
//! An address a tracker gives is the tracker's word, and the user chose the tracker. An
//! address a peer gives, or a node of the DHT, is the word of whoever cared to connect:
//! and "go to 127.0.0.1:631" or "go to the router" is a thing such a one may say to have
//! us knock on doors it cannot reach itself. So what a stranger tells of is gone to only
//! if anybody could go there, or if it is on the stranger's own small network: peers in
//! one home do tell one another of their neighbours. This machine and the wire it is on
//! are nobody's to send us to.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// How far an address reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Nobody is there: no address at all, one for many at once, or one kept for writing
    /// examples and measuring with.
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
    let [a, b, c, _] = ip.octets();
    let kept_aside =
        matches!((a, b, c), (192, 0, 0) | (192, 0, 2) | (198, 18 | 19, _) | (198, 51, 100) | (203, 0, 113));
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || a == 0 || a >= 240 || kept_aside {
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

/// The IPv4 address an IPv6 one is another way of writing, where it is: one that would
/// be gone to by going to the other.
fn within(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let last = || Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
    match s {
        // Written as IPv6 the old way, and through a gateway to IPv4.
        [0, 0, 0, 0, 0, 0, _, _] if s[6] != 0 || s[7] > 1 => Some(last()),
        [0x64, 0xFF9B, 0, 0, 0, 0, _, _] | [0x64, 0xFF9B, 1, ..] => Some(last()),
        // Tunnelled over IPv4 to the address in the middle.
        [0x2002, high, low, ..] => Some(Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)),
        _ => None,
    }
}

fn v6(ip: Ipv6Addr) -> Reach {
    if let Some(inside) = within(ip) {
        return v4(inside);
    }
    let s = ip.segments();
    // Teredo, and the addresses examples are written with.
    let kept_aside = (s[0] == 0x2001 && s[1] == 0) || (s[0] == 0x2001 && s[1] == 0x0DB8);
    if ip.is_unspecified() || ip.is_multicast() || kept_aside {
        Reach::Nowhere
    } else if ip.is_loopback() {
        Reach::Here
    } else if s[0] & 0xFFC0 == 0xFE80 {
        Reach::Link
    } else if s[0] & 0xFE00 == 0xFC00 || s[0] & 0xFFC0 == 0xFEC0 {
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

/// Whether a name looks like one of a network of somebody's own, or of this machine:
/// a name with no dot in it, or one that ends as such names do. For when the name is
/// somebody else's to look up (a proxy's), and where it leads cannot be looked at: a
/// name can be made to lead anywhere, so this keeps out no one who means to get in,
/// only what a torrent names in passing.
pub fn local_by_its_look(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    const ENDS: [&str; 7] = ["localhost", "local", "lan", "home", "internal", "intranet", "home.arpa"];
    let ends = |end: &&str| name.strip_suffix(*end).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
    !name.contains('.') || ENDS.iter().any(ends)
}

/// Whether a name ends as a number does: its last part all digits, or `0x` and what
/// may follow that. No name anybody has ends so; but whoever looks names up may read
/// such a one as an address written short or in another base (`127.1`, `0x7f.0.0.1`,
/// `017700000001` are all this machine to some), which is not what it was looked at
/// as here.
pub fn ends_in_a_number(name: &str) -> bool {
    let last = name.trim_end_matches('.').rsplit('.').next().unwrap_or_default();
    let hex = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X"));
    let digits = !last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit());
    digits || hex.is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether two addresses are on one small network: the same 256 of IPv4, the same /64
/// of IPv6.
fn neighbours(a: IpAddr, b: IpAddr) -> bool {
    match (a.to_canonical(), b.to_canonical()) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
        (IpAddr::V6(a), IpAddr::V6(b)) => a.segments()[..4] == b.segments()[..4],
        _ => false,
    }
}

/// The lowest port a stranger's word is taken for. Below it are the ports of a system's
/// own services, where no peer listens and something else may.
pub const LOWEST_PORT: u16 = 1024;

/// Whose word is taken for where.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Trust {
    /// One on this machine is believed about this machine. For trying things out with
    /// everything on one machine, and for nothing else: behind a proxy on this machine,
    /// everybody is "on this machine".
    pub this_machine: bool,
}

impl Trust {
    /// Whether an address `teller` told of is somewhere to go. With no teller known,
    /// only what anybody could go to is.
    pub fn worth_going(&self, addr: SocketAddr, teller: Option<IpAddr>) -> bool {
        if addr.port() < LOWEST_PORT {
            return false;
        }
        match reach(addr.ip()) {
            Reach::World => true,
            Reach::Private => {
                teller.is_some_and(|teller| reach(teller) == Reach::Private && neighbours(teller, addr.ip()))
            }
            Reach::Here => self.this_machine && teller.is_some_and(|teller| reach(teller) == Reach::Here),
            Reach::Nowhere | Reach::Link => false,
        }
    }

    /// Whether one at `to` may be told that somebody is at `addr`. What is on a network
    /// of the user's own is told to its neighbours there and to nobody outside, who
    /// could not go there and has no business knowing what is.
    pub fn worth_telling(&self, addr: SocketAddr, to: Option<IpAddr>) -> bool {
        match reach(addr.ip()) {
            Reach::World => true,
            Reach::Private => to.is_some_and(|to| reach(to) == Reach::Private && neighbours(to, addr.ip())),
            Reach::Here => self.this_machine && to.is_some_and(|to| reach(to) == Reach::Here),
            Reach::Nowhere | Reach::Link => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_name_of_somebodys_own_network_and_one_that_may_be_read_as_an_address_are_told_by_their_look() {
        for local in
            ["localhost", "LOCALHOST.", "nas", "printer.local", "a.b.lan", "router.home", "x.home.arpa", "home.arpa"]
        {
            assert!(local_by_its_look(local), "{local}");
        }
        for not in ["example.com", "local.example.com", "lan.example", "mylocalhost.example", "internal.example.org."] {
            assert!(!local_by_its_look(not), "{not}");
        }
        for number in ["127.1", "2130706433", "0x7f.0.0.1", "0177.0.0.01", "10.0.0.1.", "example.0x", "a.b.0XfF"] {
            assert!(ends_in_a_number(number), "{number}");
        }
        for name in ["example.com", "1.example", "0x7f.example", "a1", "x0x1", "1e3.", "127.0.0.1a", ""] {
            assert!(!ends_in_a_number(name), "{name}");
        }
    }

    #[test]
    fn how_far_addresses_reach() {
        for (text, expected) in [
            ("0.0.0.0", Reach::Nowhere),
            ("0.1.2.3", Reach::Nowhere),
            ("255.255.255.255", Reach::Nowhere),
            ("224.0.0.1", Reach::Nowhere),
            ("240.0.0.1", Reach::Nowhere),
            ("192.0.0.8", Reach::Nowhere),
            ("192.0.2.1", Reach::Nowhere),
            ("198.18.0.1", Reach::Nowhere),
            ("198.19.255.1", Reach::Nowhere),
            ("198.20.0.1", Reach::World),
            ("203.0.113.9", Reach::Nowhere),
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
            ("2001:db8::1", Reach::Nowhere),
            ("2001:0:4136:e378::1", Reach::Nowhere),
            ("::1", Reach::Here),
            ("fe80::1", Reach::Link),
            ("fd00::1", Reach::Private),
            ("fec0::1", Reach::Private),
            ("2606:4700::1", Reach::World),
            // An IPv4 address written as IPv6, in each of the ways there are, is that
            // IPv4 address: going to the one is going to the other.
            ("::ffff:127.0.0.1", Reach::Here),
            ("::ffff:192.168.0.1", Reach::Private),
            ("::ffff:8.8.8.8", Reach::World),
            ("::127.0.0.1", Reach::Here),
            ("::10.0.0.1", Reach::Private),
            ("64:ff9b::127.0.0.1", Reach::Here),
            ("64:ff9b::192.168.1.1", Reach::Private),
            ("64:ff9b::8.8.8.8", Reach::World),
            ("64:ff9b:1::a00:1", Reach::Private),
            ("2002:7f00:1::1", Reach::Here),
            ("2002:c0a8:101::1", Reach::Private),
            ("2002:808:808::1", Reach::World),
        ] {
            assert_eq!(reach(ip(text)), expected, "{text}");
        }
    }

    #[test]
    fn a_strangers_word_is_taken_for_its_own_small_network_and_for_the_world() {
        let at = |text: &str, port: u16| SocketAddr::new(ip(text), port);
        let trust = Trust::default();
        // Anybody's to go to, whoever says so; but not to the ports of a system's own.
        assert!(trust.worth_going(at("8.8.8.8", 6881), None));
        assert!(trust.worth_going(at("8.8.8.8", 6881), Some(ip("10.0.0.1"))));
        assert!(!trust.worth_going(at("8.8.8.8", 443), Some(ip("9.9.9.9"))));
        assert!(!trust.worth_going(at("8.8.8.8", 0), None));
        // Somebody's own network: on the word of a neighbour there, and of nobody else.
        assert!(trust.worth_going(at("192.168.1.7", 6881), Some(ip("192.168.1.20"))));
        assert!(!trust.worth_going(at("192.168.1.1", 8080), Some(ip("8.8.8.8"))));
        assert!(!trust.worth_going(at("192.168.1.1", 8080), Some(ip("192.168.2.20"))));
        assert!(!trust.worth_going(at("192.168.1.1", 8080), Some(ip("10.8.0.2"))));
        assert!(!trust.worth_going(at("10.0.0.1", 8080), Some(ip("10.8.0.2"))));
        assert!(!trust.worth_going(at("192.168.1.7", 6881), None));
        assert!(trust.worth_going(at("fd00:1:2:3::7", 6881), Some(ip("fd00:1:2:3::9"))));
        assert!(!trust.worth_going(at("fd00:1:2:3::7", 6881), Some(ip("fd00:1:2:4::9"))));
        // This machine and its wire: on nobody's word, not even this machine's.
        assert!(!trust.worth_going(at("127.0.0.1", 6881), Some(ip("8.8.8.8"))));
        assert!(!trust.worth_going(at("127.0.0.1", 6881), Some(ip("127.0.0.1"))));
        assert!(!trust.worth_going(at("64:ff9b::127.0.0.1", 6881), Some(ip("2606:4700::1"))));
        assert!(!trust.worth_going(at("169.254.169.254", 8080), Some(ip("169.254.1.2"))));
        assert!(!trust.worth_going(at("224.0.0.1", 6881), Some(ip("224.0.0.1"))));
        // Unless everything is being tried out on one machine, and then only this machine's.
        let trying = Trust { this_machine: true };
        assert!(trying.worth_going(at("127.0.0.1", 6881), Some(ip("127.0.0.1"))));
        assert!(!trying.worth_going(at("127.0.0.1", 6881), Some(ip("8.8.8.8"))));
        assert!(!trying.worth_going(at("127.0.0.1", 80), Some(ip("127.0.0.1"))));
        assert!(!trying.worth_going(at("169.254.169.254", 8080), Some(ip("127.0.0.1"))));

        // And what is told is told to those who could go there: a port is nothing to that.
        assert!(trust.worth_telling(at("8.8.8.8", 443), Some(ip("9.9.9.9"))));
        assert!(trust.worth_telling(at("192.168.1.7", 6881), Some(ip("192.168.1.20"))));
        assert!(!trust.worth_telling(at("192.168.1.7", 6881), Some(ip("8.8.8.8"))));
        assert!(!trust.worth_telling(at("192.168.1.7", 6881), Some(ip("10.0.0.3"))));
        assert!(!trust.worth_telling(at("192.168.1.7", 6881), None));
        assert!(!trust.worth_telling(at("127.0.0.1", 6881), Some(ip("127.0.0.1"))));
        assert!(trying.worth_telling(at("127.0.0.1", 6881), Some(ip("127.0.0.1"))));
    }
}
