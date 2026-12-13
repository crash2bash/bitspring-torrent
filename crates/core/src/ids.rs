//! The names things go by: a torrent's hash, a peer's id.

use std::fmt;

/// Twenty bytes of SHA-1: a v1 torrent's hash, a v1 piece's hash.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha1Digest(pub [u8; 20]);

/// Thirty-two bytes of SHA-256: a v2 torrent's hash, a block's hash, a file's root.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha256Digest(pub [u8; 32]);

impl Sha256Digest {
    /// The twenty bytes a v2 torrent goes by wherever there is room for twenty only:
    /// handshakes, trackers, the DHT.
    pub fn truncated(&self) -> [u8; 20] {
        let mut short = [0; 20];
        short.copy_from_slice(&self.0[..20]);
        short
    }
}

/// What a torrent is known by. A hybrid one is two torrents of the same files, one for
/// peers that know only v1 and one for those that know v2, and is known by both hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InfoHash {
    V1(Sha1Digest),
    V2(Sha256Digest),
    Hybrid { v1: Sha1Digest, v2: Sha256Digest },
}

impl InfoHash {
    pub fn v1(&self) -> Option<Sha1Digest> {
        match self {
            InfoHash::V1(v1) | InfoHash::Hybrid { v1, .. } => Some(*v1),
            InfoHash::V2(_) => None,
        }
    }

    pub fn v2(&self) -> Option<Sha256Digest> {
        match self {
            InfoHash::V2(v2) | InfoHash::Hybrid { v2, .. } => Some(*v2),
            InfoHash::V1(_) => None,
        }
    }

    /// The one name the rest of the program has for the torrent: its v1 hash if it has
    /// one, its shortened v2 hash if not. Forty hex digits either way, as the apps expect.
    pub fn id(&self) -> [u8; 20] {
        match self {
            InfoHash::V1(v1) | InfoHash::Hybrid { v1, .. } => v1.0,
            InfoHash::V2(v2) => v2.truncated(),
        }
    }

    /// The names it goes by among peers: one swarm for a plain torrent, two for a hybrid.
    pub fn swarms(&self) -> impl Iterator<Item = [u8; 20]> {
        let v1 = self.v1().map(|h| h.0);
        let v2 = self.v2().map(|h| h.truncated());
        v1.into_iter().chain(v2)
    }

    /// Whether a peer that names `swarm` in its handshake means this torrent, and if it
    /// does, whether it means the v2 one.
    pub fn answers_to(&self, swarm: &[u8; 20]) -> Option<Protocol> {
        if self.v1().is_some_and(|h| h.0 == *swarm) {
            Some(Protocol::V1)
        } else if self.v2().is_some_and(|h| h.truncated() == *swarm) {
            Some(Protocol::V2)
        } else {
            None
        }
    }
}

/// Which of a torrent's two forms a connection speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    V1,
    V2,
}

/// What a peer calls itself in a handshake. Ours says which client and version we are,
/// truthfully: trackers that keep a list of clients they let in go by it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(pub [u8; 20]);

impl PeerId {
    /// An id in the form most clients use, `-XXnnnn-` and twelve bytes of chance:
    /// `client` is two letters, `version` four digits, `random` whatever the caller drew.
    pub fn ours(client: [u8; 2], version: [u8; 4], random: [u8; 12]) -> PeerId {
        let mut id = [0; 20];
        id[0] = b'-';
        id[1..3].copy_from_slice(&client);
        id[3..7].copy_from_slice(&version);
        id[7] = b'-';
        id[8..].copy_from_slice(&random);
        PeerId(id)
    }

    /// What client goes by this id, where the id says so in the form most use
    /// (`-XXnnnn-`) and the two letters are ones known: its name, and its version as
    /// far as four characters say it. It is the peer's own word, and a peer may go by
    /// any id it likes: something to show a person, and nothing to go by.
    pub fn client(&self) -> Option<String> {
        let [b'-', a, b, version @ .., b'-'] = self.0.first_chunk::<8>()? else { return None };
        let name = match &[*a, *b] {
            b"AZ" => "Vuze",
            b"BC" => "BitComet",
            b"BI" => "BiglyBT",
            b"BS" => "BitSpring",
            b"BT" => "BitTorrent",
            b"DE" => "Deluge",
            b"FD" => "Free Download Manager",
            b"FG" => "FlashGet",
            b"KT" => "KTorrent",
            b"LT" => "libtorrent",
            b"lt" => "libTorrent",
            b"PI" => "PicoTorrent",
            b"qB" => "qBittorrent",
            b"SD" => "Thunder",
            b"TL" => "Tribler",
            b"TR" => "Transmission",
            b"UM" => "µTorrent Mac",
            b"UT" => "µTorrent",
            b"UW" => "µTorrent Web",
            b"WW" => "WebTorrent",
            b"XL" => "Xunlei",
            _ => return None,
        };
        // Three numbers, each a digit or a letter standing for more than nine; and a
        // fourth where it is a digit and not nought, which with most is a build.
        let [major, minor, patch, build] = version.map(|c| (c as char).to_digit(36));
        // Transmission before its fourth wrote a number and two digits after the point.
        if let (b"TR", Some(major @ 0..=3), Some(tens @ 0..=9), Some(ones @ 0..=9)) = (&[*a, *b], major, minor, patch) {
            return Some(format!("{name} {major}.{tens}{ones}"));
        }
        let (Some(major), Some(minor), Some(patch)) = (major, minor, patch) else { return Some(name.to_owned()) };
        let build = build.filter(|build| (1..=9).contains(build)).map(|build| format!(".{build}")).unwrap_or_default();
        Some(format!("{name} {major}.{minor}.{patch}{build}"))
    }
}

/// Bytes as hex digits, small letters.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// Exactly `N` bytes from `2 * N` hex digits, of either case.
pub fn from_hex<const N: usize>(hex: &str) -> Option<[u8; N]> {
    let hex = hex.as_bytes();
    if hex.len() != N * 2 {
        return None;
    }
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = [0; N];
    for (byte, [high, low]) in out.iter_mut().zip(hex.as_chunks::<2>().0) {
        *byte = digit(*high)? << 4 | digit(*low)?;
    }
    Some(out)
}

macro_rules! shown_as_hex {
    ($($name:ident),*) => {$(
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&to_hex(&self.0))
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), to_hex(&self.0))
            }
        }
    )*};
}
shown_as_hex!(Sha1Digest, Sha256Digest, PeerId);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_there_and_back() {
        let bytes: [u8; 20] = from_hex("08ADA5a7a6183aae1e09d831df6748d566095a10").unwrap();
        assert_eq!(to_hex(&bytes), "08ada5a7a6183aae1e09d831df6748d566095a10");
        assert_eq!(from_hex::<20>("08ada5"), None);
        assert_eq!(from_hex::<2>("zz00"), None);
        assert_eq!(from_hex::<2>("+f00"), None);
    }

    #[test]
    fn a_hybrid_torrent_is_in_two_swarms() {
        let v1 = Sha1Digest([1; 20]);
        let v2 = Sha256Digest([2; 32]);
        let hybrid = InfoHash::Hybrid { v1, v2 };
        assert_eq!(hybrid.swarms().collect::<Vec<_>>(), [[1; 20], [2; 20]]);
        assert_eq!(hybrid.id(), [1; 20]);
        assert_eq!(hybrid.answers_to(&[2; 20]), Some(Protocol::V2));
        assert_eq!(hybrid.answers_to(&[1; 20]), Some(Protocol::V1));
        assert_eq!(hybrid.answers_to(&[3; 20]), None);
        assert_eq!(InfoHash::V2(v2).id(), [2; 20]);
        assert_eq!(InfoHash::V2(v2).swarms().count(), 1);
        assert_eq!(InfoHash::V1(v1).answers_to(&[2; 20]), None);
    }

    #[test]
    fn our_peer_id() {
        let id = PeerId::ours(*b"BS", *b"0200", [b'x'; 12]);
        assert_eq!(&id.0, b"-BS0200-xxxxxxxxxxxx");
        assert_eq!(id.client().as_deref(), Some("BitSpring 0.2.0"));
    }

    #[test]
    fn a_client_is_known_by_its_id_where_the_id_says_and_the_letters_are_known() {
        let called = |id: &[u8; 20]| PeerId(*id).client();
        assert_eq!(called(b"-qB46A0-abcdefghijkl").as_deref(), Some("qBittorrent 4.6.10"));
        assert_eq!(called(b"-TR4040-abcdefghijkl").as_deref(), Some("Transmission 4.0.4"));
        assert_eq!(called(b"-TR2940-abcdefghijkl").as_deref(), Some("Transmission 2.94"));
        assert_eq!(called(b"-TR3000-abcdefghijkl").as_deref(), Some("Transmission 3.00"));
        assert_eq!(called(b"-UT355W-abcdefghijkl").as_deref(), Some("µTorrent 3.5.5"));
        assert_eq!(called(b"-lt0D80-abcdefghijkl").as_deref(), Some("libTorrent 0.13.8"));
        assert_eq!(called(b"-DE2112-abcdefghijkl").as_deref(), Some("Deluge 2.1.1.2"));
        // A version that is none is no reason not to say whose it is.
        assert_eq!(called(b"-AZ5.7!-abcdefghijkl").as_deref(), Some("Vuze"));
        // Letters nobody is known by, another form, and no form at all.
        assert_eq!(called(b"-ZZ1234-abcdefghijkl"), None);
        assert_eq!(called(b"M4-3-6--abcdefghijkl"), None);
        assert_eq!(called(b"-qB4630+abcdefghijkl"), None);
        assert_eq!(called(&[0; 20]), None);
    }
}
