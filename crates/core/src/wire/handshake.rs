//! The sixty-eight bytes a connection opens with: the protocol's name, eight bytes saying
//! what the peer can do, the torrent it came for, and what it calls itself.

use crate::ids::PeerId;

/// The bytes of a handshake.
pub const HANDSHAKE_LEN: usize = 68;

/// What every handshake begins with: a length of nineteen, then the protocol's name.
const PROTOCOL: &[u8; 20] = b"\x13BitTorrent protocol";

/// The eight bytes of a handshake that say which additions to the protocol a peer knows.
/// A bit is one addition; the ones nobody has given a meaning are left as they came.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Reserved(pub [u8; 8]);

impl Reserved {
    /// What we say of ourselves: always the extension protocol and the fast extension, the
    /// DHT if we run one, and `v2` when the torrent is a hybrid one we name by its v1 hash,
    /// to say the connection could as well be a v2 one.
    pub fn ours(dht: bool, v2: bool) -> Reserved {
        let mut bytes = [0; 8];
        bytes[5] |= 0x10;
        bytes[7] |= 0x04;
        if dht {
            bytes[7] |= 0x01;
        }
        if v2 {
            bytes[7] |= 0x10;
        }
        Reserved(bytes)
    }

    /// Extension messages (BEP 10): metadata from peers, peer exchange, holepunching.
    pub fn extension_protocol(&self) -> bool {
        self.0[5] & 0x10 != 0
    }

    /// The fast extension (BEP 6): `have all`, `have none`, `reject request`, `allowed fast`.
    pub fn fast(&self) -> bool {
        self.0[7] & 0x04 != 0
    }

    /// The peer is a node of the DHT, and will say on which port (BEP 5).
    pub fn dht(&self) -> bool {
        self.0[7] & 0x01 != 0
    }

    /// The peer knows v2 torrents (BEP 52), though it named this hybrid one by its v1 hash.
    pub fn v2(&self) -> bool {
        self.0[7] & 0x10 != 0
    }
}

/// What a connection opens with, from either side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handshake {
    pub reserved: Reserved,
    /// The torrent the peer came for: a v1 hash, or the first twenty bytes of a v2 one.
    pub info_hash: [u8; 20],
    pub peer_id: PeerId,
}

/// Bytes that are not the start of a BitTorrent connection: an encrypted one, a browser,
/// a port scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandshakeError {
    #[error("a first byte of {0}, where a BitTorrent handshake has 19")]
    ProtocolLength(u8),
    #[error("a handshake of some protocol that is not BitTorrent")]
    ProtocolName,
}

impl Handshake {
    /// Appends the sixty-eight bytes.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.reserve(HANDSHAKE_LEN);
        out.extend_from_slice(PROTOCOL);
        out.extend_from_slice(&self.reserved.0);
        out.extend_from_slice(&self.info_hash);
        out.extend_from_slice(&self.peer_id.0);
    }

    /// Reads a handshake from the first bytes of a connection. `None` is "not all here
    /// yet". What is not BitTorrent is told from as few bytes as show it, the first one
    /// most often, so nobody waits for sixty-eight bytes of a connection that is encrypted
    /// or is not for us at all. Bytes past the sixty-eighth are the first message and are
    /// not looked at.
    pub fn decode(bytes: &[u8]) -> Result<Option<Handshake>, HandshakeError> {
        if let Some(&first) = bytes.first()
            && first != PROTOCOL[0]
        {
            return Err(HandshakeError::ProtocolLength(first));
        }
        if bytes.iter().zip(PROTOCOL).any(|(got, expected)| got != expected) {
            return Err(HandshakeError::ProtocolName);
        }
        let Some((_, rest)) = bytes.split_first_chunk::<20>() else { return Ok(None) };
        let Some((reserved, rest)) = rest.split_first_chunk::<8>() else { return Ok(None) };
        let Some((info_hash, rest)) = rest.split_first_chunk::<20>() else { return Ok(None) };
        let Some((peer_id, _)) = rest.split_first_chunk::<20>() else { return Ok(None) };
        Ok(Some(Handshake { reserved: Reserved(*reserved), info_hash: *info_hash, peer_id: PeerId(*peer_id) }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Handshake {
        let mut info_hash = [0; 20];
        for (i, byte) in info_hash.iter_mut().enumerate() {
            *byte = i as u8 * 7;
        }
        Handshake {
            reserved: Reserved::ours(true, false),
            info_hash,
            peer_id: PeerId::ours(*b"BS", *b"0200", *b"abcdefghijkl"),
        }
    }

    #[test]
    fn a_handshake_there_and_back() {
        let handshake = sample();
        let mut bytes = Vec::new();
        handshake.encode(&mut bytes);
        assert_eq!(bytes.len(), HANDSHAKE_LEN);
        assert_eq!(&bytes[..20], b"\x13BitTorrent protocol");
        assert_eq!(&bytes[20..28], &[0, 0, 0, 0, 0, 0x10, 0, 0x05]);
        assert_eq!(&bytes[28..48], &handshake.info_hash);
        assert_eq!(&bytes[48..], b"-BS0200-abcdefghijkl");
        assert_eq!(Handshake::decode(&bytes), Ok(Some(handshake)));
    }

    #[test]
    fn the_first_message_after_a_handshake_is_not_looked_at() {
        let mut bytes = Vec::new();
        sample().encode(&mut bytes);
        bytes.extend_from_slice(&[0xff; 9]);
        assert_eq!(Handshake::decode(&bytes), Ok(Some(sample())));
    }

    #[test]
    fn a_handshake_that_is_not_all_here_yet() {
        let mut bytes = Vec::new();
        sample().encode(&mut bytes);
        for len in 0..HANDSHAKE_LEN {
            assert_eq!(Handshake::decode(&bytes[..len]), Ok(None), "{len} bytes");
        }
    }

    #[test]
    fn what_is_not_bittorrent_is_known_from_its_first_byte() {
        // An encrypted connection opens with a key, which is any bytes at all; TLS opens
        // with 0x16, a browser with a letter.
        assert_eq!(Handshake::decode(&[0x16]), Err(HandshakeError::ProtocolLength(0x16)));
        assert_eq!(Handshake::decode(b"GET / HTTP/1.1\r\n"), Err(HandshakeError::ProtocolLength(b'G')));
        assert_eq!(Handshake::decode(&[0]), Err(HandshakeError::ProtocolLength(0)));
        assert_eq!(Handshake::decode(&[19]), Ok(None));
    }

    #[test]
    fn another_protocol_is_known_from_the_first_letter_that_differs() {
        assert_eq!(Handshake::decode(b"\x13BitTorrent protoco"), Ok(None));
        assert_eq!(Handshake::decode(b"\x13Bix"), Err(HandshakeError::ProtocolName));
        assert_eq!(Handshake::decode(b"\x13b"), Err(HandshakeError::ProtocolName));
        let mut bytes = Vec::new();
        sample().encode(&mut bytes);
        bytes[19] = b'L';
        assert_eq!(Handshake::decode(&bytes), Err(HandshakeError::ProtocolName));
    }

    #[test]
    fn what_the_reserved_bytes_say() {
        // What libtorrent sends: extension protocol, fast extension, DHT.
        let libtorrent = Reserved([0, 0, 0, 0, 0, 0x10, 0, 0x05]);
        assert!(libtorrent.extension_protocol() && libtorrent.fast() && libtorrent.dht() && !libtorrent.v2());
        // The same for a hybrid torrent it could speak v2 of.
        let hybrid = Reserved([0, 0, 0, 0, 0, 0x10, 0, 0x15]);
        assert!(hybrid.extension_protocol() && hybrid.fast() && hybrid.dht() && hybrid.v2());
        let plain = Reserved([0; 8]);
        assert!(!plain.extension_protocol() && !plain.fast() && !plain.dht() && !plain.v2());
        // Each is its own bit, and bits nobody named mean nothing.
        assert!(Reserved([0, 0, 0, 0, 0, 0x10, 0, 0]).extension_protocol());
        assert!(Reserved([0, 0, 0, 0, 0, 0, 0, 0x04]).fast());
        assert!(Reserved([0, 0, 0, 0, 0, 0, 0, 0x01]).dht());
        assert!(Reserved([0, 0, 0, 0, 0, 0, 0, 0x10]).v2());
        let others = Reserved([0xff, 0xff, 0xff, 0xff, 0xff, 0xef, 0xff, 0xea]);
        assert!(!others.extension_protocol() && !others.fast() && !others.dht() && !others.v2());
    }

    #[test]
    fn what_we_say_of_ourselves() {
        assert_eq!(Reserved::ours(false, false).0, [0, 0, 0, 0, 0, 0x10, 0, 0x04]);
        assert_eq!(Reserved::ours(true, false).0, [0, 0, 0, 0, 0, 0x10, 0, 0x05]);
        assert_eq!(Reserved::ours(false, true).0, [0, 0, 0, 0, 0, 0x10, 0, 0x14]);
        assert_eq!(Reserved::ours(true, true).0, [0, 0, 0, 0, 0, 0x10, 0, 0x15]);
    }
}
