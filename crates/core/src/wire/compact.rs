//! Addresses of peers packed end to end, six bytes for an IPv4 one and eighteen for an IPv6
//! one: how trackers, the DHT and peers themselves hand out lists of them.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

/// The IPv4 addresses in `bytes`, six bytes each: four of address, two of port. Bytes left
/// over at the end that make no whole address are passed by.
pub fn parse_compact_v4(bytes: &[u8]) -> impl Iterator<Item = SocketAddrV4> {
    let (entries, _) = bytes.as_chunks::<6>();
    entries
        .iter()
        .map(|&[a, b, c, d, high, low]| SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), u16::from_be_bytes([high, low])))
}

/// The IPv6 addresses in `bytes`, eighteen bytes each: sixteen of address, two of port.
/// Bytes left over at the end that make no whole address are passed by.
pub fn parse_compact_v6(bytes: &[u8]) -> impl Iterator<Item = SocketAddrV6> {
    let (entries, _) = bytes.as_chunks::<18>();
    entries.iter().map(|entry| {
        let mut ip = [0; 16];
        ip.copy_from_slice(&entry[..16]);
        SocketAddrV6::new(Ipv6Addr::from(ip), u16::from_be_bytes([entry[16], entry[17]]), 0, 0)
    })
}

/// Appends an address to the list it belongs in: `v4` if it is an IPv4 one, or an IPv4 one
/// written as IPv6, and `v6` otherwise.
pub fn push_compact(addr: &SocketAddr, v4: &mut Vec<u8>, v6: &mut Vec<u8>) {
    match normalised(*addr) {
        SocketAddr::V4(addr) => {
            v4.extend_from_slice(&addr.ip().octets());
            v4.extend_from_slice(&addr.port().to_be_bytes());
        }
        SocketAddr::V6(addr) => {
            v6.extend_from_slice(&addr.ip().octets());
            v6.extend_from_slice(&addr.port().to_be_bytes());
        }
    }
}

/// An address the one way we keep it: an IPv4 address written as an IPv6 one
/// (`::ffff:1.2.3.4`, as a socket that listens for both families reports its IPv4 peers) is
/// that IPv4 address. Otherwise one peer would be known as two.
pub fn normalised(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_peers_there_and_back() {
        let peers: Vec<SocketAddr> = vec![
            "10.1.2.3:6881".parse().unwrap(),
            "[2001:db8::1]:51413".parse().unwrap(),
            "192.168.0.255:1".parse().unwrap(),
            "[fe80::dead:beef]:65535".parse().unwrap(),
        ];
        let (mut v4, mut v6) = (Vec::new(), Vec::new());
        for peer in &peers {
            push_compact(peer, &mut v4, &mut v6);
        }
        assert_eq!(v4, [10, 1, 2, 3, 0x1a, 0xe1, 192, 168, 0, 255, 0, 1]);
        assert_eq!(v6.len(), 36);
        assert_eq!(&v6[..2], &[0x20, 0x01]);
        assert_eq!(&v6[16..18], &51413u16.to_be_bytes());
        let read_v4: Vec<SocketAddr> = parse_compact_v4(&v4).map(SocketAddr::V4).collect();
        let read_v6: Vec<SocketAddr> = parse_compact_v6(&v6).map(SocketAddr::V6).collect();
        assert_eq!(read_v4, [peers[0], peers[2]]);
        assert_eq!(read_v6, [peers[1], peers[3]]);
    }

    #[test]
    fn bytes_that_make_no_whole_address_are_passed_by() {
        assert_eq!(parse_compact_v4(&[1, 2, 3, 4, 0, 80, 9, 9, 9]).count(), 1);
        assert_eq!(parse_compact_v4(&[1, 2, 3, 4, 0]).count(), 0);
        assert_eq!(parse_compact_v4(&[]).count(), 0);
        assert_eq!(parse_compact_v6(&[7; 35]).count(), 1);
        assert_eq!(parse_compact_v6(&[7; 17]).count(), 0);
    }

    #[test]
    fn an_ipv4_address_written_as_ipv6_is_that_ipv4_address() {
        let mapped: SocketAddr = "[::ffff:203.0.113.7]:6881".parse().unwrap();
        let plain: SocketAddr = "203.0.113.7:6881".parse().unwrap();
        assert!(mapped.is_ipv6());
        assert_eq!(normalised(mapped), plain);
        assert_eq!(normalised(plain), plain);
        let (mut v4, mut v6) = (Vec::new(), Vec::new());
        push_compact(&mapped, &mut v4, &mut v6);
        assert_eq!(v4, [203, 0, 113, 7, 0x1a, 0xe1]);
        assert!(v6.is_empty());
        // A real IPv6 address stays one.
        let real: SocketAddr = "[2001:db8::7]:6881".parse().unwrap();
        assert_eq!(normalised(real), real);
    }
}
