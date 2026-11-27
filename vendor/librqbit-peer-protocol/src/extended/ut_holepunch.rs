//! The holepunch extension (BEP 55): two peers that cannot be connected to, each behind a
//! NAT or a firewall, are told by a third that is connected to both to connect to each other
//! at the same moment over uTP, and each one's own packet opens its side for the other's.
//!
//! (Not in the published crate: added for BitSpring Torrent.)

use std::{
    io::Write,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use byteorder::{BE, WriteBytesExt};

use crate::{DoubleBufHelper, MessageDeserializeError, SerializeError};

/// Why a relay could not do what a rendezvous asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolepunchError {
    /// The target endpoint is invalid.
    NoSuchPeer,
    /// The relay is not connected to the target.
    NotConnected,
    /// The target does not do holepunch.
    NoSupport,
    /// The target is the relay itself.
    NoSelf,
    /// A code the specification does not name.
    Other(u32),
}

impl HolepunchError {
    fn code(self) -> u32 {
        match self {
            HolepunchError::NoSuchPeer => 1,
            HolepunchError::NotConnected => 2,
            HolepunchError::NoSupport => 3,
            HolepunchError::NoSelf => 4,
            HolepunchError::Other(code) => code,
        }
    }

    fn from_code(code: u32) -> Self {
        match code {
            1 => HolepunchError::NoSuchPeer,
            2 => HolepunchError::NotConnected,
            3 => HolepunchError::NoSupport,
            4 => HolepunchError::NoSelf,
            code => HolepunchError::Other(code),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolepunchKind {
    /// To a relay: tell the peer at this address and me to connect to each other.
    Rendezvous,
    /// From a relay: connect to the peer at this address over uTP, now.
    Connect,
    /// From a relay: the rendezvous for this address was not done.
    Error(HolepunchError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtHolepunch {
    pub kind: HolepunchKind,
    pub addr: SocketAddr,
}

impl UtHolepunch {
    pub fn rendezvous(target: SocketAddr) -> Self {
        Self { kind: HolepunchKind::Rendezvous, addr: target }
    }

    pub fn connect(to: SocketAddr) -> Self {
        Self { kind: HolepunchKind::Connect, addr: to }
    }

    pub fn error(target: SocketAddr, error: HolepunchError) -> Self {
        Self { kind: HolepunchKind::Error(error), addr: target }
    }

    /// The type, the address family, the address, the port and the error code, as the
    /// specification has them: the code is there in every message, zero where there is no error.
    pub fn serialize(&self, out: &mut impl Write) -> Result<(), SerializeError> {
        let (kind, code) = match self.kind {
            HolepunchKind::Rendezvous => (0, 0),
            HolepunchKind::Connect => (1, 0),
            HolepunchKind::Error(e) => (2, e.code()),
        };
        out.write_u8(kind)?;
        // An IPv4 address in IPv6 clothes (as a socket for both families reports them) is IPv4.
        match self.addr.ip().to_canonical() {
            IpAddr::V4(ip) => {
                out.write_u8(0)?;
                out.write_all(&ip.octets())?;
            }
            IpAddr::V6(ip) => {
                out.write_u8(1)?;
                out.write_all(&ip.octets())?;
            }
        }
        out.write_u16::<BE>(self.addr.port())?;
        out.write_u32::<BE>(code)?;
        Ok(())
    }

    pub fn deserialize(mut buf: DoubleBufHelper<'_>) -> Result<Self, MessageDeserializeError> {
        let mut byte = || buf.read_u8().ok_or(MessageDeserializeError::UtHolepunchTruncated);
        let kind = byte()?;
        let ip: IpAddr = match byte()? {
            0 => {
                let mut ip = [0u8; 4];
                for b in &mut ip {
                    *b = byte()?;
                }
                Ipv4Addr::from(ip).into()
            }
            1 => {
                let mut ip = [0u8; 16];
                for b in &mut ip {
                    *b = byte()?;
                }
                Ipv6Addr::from(ip).into()
            }
            family => return Err(MessageDeserializeError::UtHolepunchUnknown("address family", family)),
        };
        let port = u16::from_be_bytes([byte()?, byte()?]);
        // libtorrent, which the specification was read off, sends the code only with an error;
        // others send it always. Both are taken, and a missing one is no error.
        let code = match (byte(), byte(), byte(), byte()) {
            (Ok(a), Ok(b), Ok(c), Ok(d)) => u32::from_be_bytes([a, b, c, d]),
            _ => 0,
        };
        let kind = match kind {
            0 => HolepunchKind::Rendezvous,
            1 => HolepunchKind::Connect,
            2 => HolepunchKind::Error(HolepunchError::from_code(code)),
            kind => return Err(MessageDeserializeError::UtHolepunchUnknown("message type", kind)),
        };
        Ok(Self { kind, addr: SocketAddr::new(ip, port) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Message,
        extended::{ExtendedMessage, PeerExtendedMessageIds},
    };

    fn wire(m: UtHolepunch) -> Vec<u8> {
        let mut out = Vec::new();
        m.serialize(&mut out).unwrap();
        out
    }

    fn read(bytes: &[u8]) -> Result<UtHolepunch, MessageDeserializeError> {
        UtHolepunch::deserialize(DoubleBufHelper::new(bytes, &[]))
    }

    #[test]
    fn as_the_specification_writes_them() {
        let v4: SocketAddr = "203.0.113.7:51413".parse().unwrap();
        assert_eq!(wire(UtHolepunch::rendezvous(v4)), [0, 0, 203, 0, 113, 7, 0xc8, 0xd5, 0, 0, 0, 0]);
        assert_eq!(wire(UtHolepunch::connect(v4)), [1, 0, 203, 0, 113, 7, 0xc8, 0xd5, 0, 0, 0, 0]);
        assert_eq!(
            wire(UtHolepunch::error(v4, HolepunchError::NotConnected)),
            [2, 0, 203, 0, 113, 7, 0xc8, 0xd5, 0, 0, 0, 2]
        );

        let v6: SocketAddr = "[2001:db8::1]:6881".parse().unwrap();
        let bytes = wire(UtHolepunch::connect(v6));
        assert_eq!(bytes.len(), 1 + 1 + 16 + 2 + 4);
        assert_eq!((bytes[0], bytes[1], &bytes[18..20]), (1, 1, &[0x1a, 0xe1][..]));

        // An IPv4 peer as a two-family socket names it goes out as IPv4.
        let mapped: SocketAddr = "[::ffff:203.0.113.7]:51413".parse().unwrap();
        assert_eq!(wire(UtHolepunch::connect(mapped)), wire(UtHolepunch::connect(v4)));
    }

    #[test]
    fn read_back() {
        for addr in ["203.0.113.7:51413", "[2001:db8::1]:6881"] {
            let addr: SocketAddr = addr.parse().unwrap();
            for m in [
                UtHolepunch::rendezvous(addr),
                UtHolepunch::connect(addr),
                UtHolepunch::error(addr, HolepunchError::NoSuchPeer),
                UtHolepunch::error(addr, HolepunchError::NoSupport),
                UtHolepunch::error(addr, HolepunchError::NoSelf),
                UtHolepunch::error(addr, HolepunchError::Other(77)),
            ] {
                assert_eq!(read(&wire(m)).unwrap(), m);
            }
        }
    }

    #[test]
    fn as_libtorrent_writes_them() {
        // No error code after the port where there is no error.
        let m = read(&[1, 0, 203, 0, 113, 7, 0xc8, 0xd5]).unwrap();
        assert_eq!(m, UtHolepunch::connect("203.0.113.7:51413".parse().unwrap()));
    }

    #[test]
    fn what_is_not_one() {
        assert!(matches!(read(&[]), Err(MessageDeserializeError::UtHolepunchTruncated)));
        assert!(matches!(read(&[1, 0, 203, 0, 113]), Err(MessageDeserializeError::UtHolepunchTruncated)));
        assert!(matches!(read(&[1, 0, 203, 0, 113, 7, 0xc8]), Err(MessageDeserializeError::UtHolepunchTruncated)));
        assert!(matches!(read(&[9, 0, 203, 0, 113, 7, 0xc8, 0xd5]), Err(MessageDeserializeError::UtHolepunchUnknown("message type", 9))));
        assert!(matches!(read(&[1, 2, 203, 0, 113, 7, 0xc8, 0xd5]), Err(MessageDeserializeError::UtHolepunchUnknown("address family", 2))));
    }

    #[test]
    fn inside_a_peer_message() {
        let m = UtHolepunch::rendezvous("203.0.113.7:51413".parse().unwrap());
        let mut buf = [0u8; 64];
        // The peer's own number for the message is what goes on the wire...
        let theirs = || PeerExtendedMessageIds { ut_holepunch: Some(9), ..Default::default() };
        let len = Message::Extended(ExtendedMessage::UtHolepunch(m)).serialize(&mut buf, &theirs).unwrap();
        assert_eq!(&buf[..6], [0, 0, 0, 14, 20, 9]);
        assert_eq!(len, 4 + 2 + 12);
        // ...and a peer that has not said it does holepunch is not sent one.
        let none = PeerExtendedMessageIds::default;
        assert!(Message::Extended(ExtendedMessage::UtHolepunch(m)).serialize(&mut buf, &none).is_err());

        // What comes to us comes under our number, and in two pieces as often as in one.
        let mut ours = [0u8; 64];
        let my = PeerExtendedMessageIds::my;
        let len = Message::Extended(ExtendedMessage::UtHolepunch(m)).serialize(&mut ours, &my).unwrap();
        for split in 0..len {
            let (a, b) = ours[..len].split_at(split);
            let (read, size) = Message::deserialize(a, b).unwrap();
            assert_eq!(size, len);
            assert!(matches!(read, Message::Extended(ExtendedMessage::UtHolepunch(got)) if got == m), "split at {split}");
        }
    }
}
