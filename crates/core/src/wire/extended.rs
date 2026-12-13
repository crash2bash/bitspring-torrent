//! What is carried inside `extended` messages (BEP 10): the handshake in which each side
//! says which extensions it knows and by what number it wants them called, and the
//! extensions themselves: a torrent's description from peers, peers from peers, a piece
//! taken back, and help in reaching a peer behind a router.
//!
//! These are the payloads of [`super::Message::Extended`], after its id. Most are bencoded
//! dictionaries written by every client there ever was, so what is odd in them is passed
//! over where it can be: a field of the wrong kind is a field that was not sent.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use super::compact::{normalised, parse_compact_v4, parse_compact_v6, push_compact};
use crate::bencode::{self, Item, Limits, Node};

/// The id of the extended handshake, in [`super::Message::Extended`]. Every other id is
/// one the receiver chose for an extension, in its own handshake.
pub const EXTENDED_HANDSHAKE: u8 = 0;

/// A torrent's description, asked of peers piece by piece (BEP 9).
pub const UT_METADATA: &str = "ut_metadata";
/// Peers telling each other of the peers they are connected to (BEP 11).
pub const UT_PEX: &str = "ut_pex";
/// A peer both sides are connected to bringing them together through their routers (BEP 55).
pub const UT_HOLEPUNCH: &str = "ut_holepunch";
/// A peer saying that it wants nothing of anybody, or that it does again, after the
/// handshake that said so first: one byte, nought or not. It is libtorrent's, and what
/// clients made with it heed; to them a second handshake takes nothing back.
pub const LT_UPLOAD_ONLY: &str = "upload_only";
/// A piece a peer said it had and has no more (BEP 54).
pub const LT_DONTHAVE: &str = "lt_donthave";

/// What was wrong with the payload of an extension message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExtendedError {
    #[error("not bencoded: {0}")]
    Bencode(#[from] bencode::Error),
    #[error("a bencoded value that is not a dictionary")]
    NotDictionary,
    #[error("a message with no usable `{0}`")]
    Missing(&'static str),
    #[error("a message of type {0}, which is none we know")]
    UnknownType(i64),
    #[error("an address of kind {0}, which is neither IPv4 nor IPv6")]
    UnknownAddressType(u8),
    #[error("a message that ends before it should")]
    Truncated,
    #[error("{got} bytes, where the message is {expected}")]
    WrongLength { expected: usize, got: usize },
}

/// The dictionary `payload` begins with, and what follows it.
fn dictionary(payload: &[u8]) -> Result<(Node<'_>, &[u8]), ExtendedError> {
    let (document, rest) = bencode::decode_prefix(payload, Limits::MESSAGE)?;
    if document.root.as_dict().is_none() {
        return Err(ExtendedError::NotDictionary);
    }
    Ok((document.root, rest))
}

/// What each side says of itself once, right after the handshake proper, and may say again
/// to change it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtendedHandshake {
    /// The extensions the sender knows, and the id it wants each sent to it by. Zero is an
    /// extension it has turned off.
    pub m: Vec<(String, u8)>,
    /// The client's name and version, as it likes to be shown (`v`).
    pub client: Option<String>,
    /// The TCP port the sender listens on (`p`), which for a peer that connected to us is
    /// not the port it connected from.
    pub listen_port: Option<u16>,
    /// The address the sender sees us at (`yourip`): what we look like from outside our
    /// router.
    pub your_ip: Option<IpAddr>,
    /// The sender's other addresses, for reaching it another way (`ipv4`, `ipv6`).
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
    /// How many requests the sender keeps waiting for us before it drops more (`reqq`).
    pub request_queue: Option<u32>,
    /// The bytes of the torrent's `info` dictionary, if the sender has it (BEP 9). It is
    /// the sender's word and nothing more: whoever makes room for the dictionary holds
    /// this against the most it will read ([`crate::metainfo::Limits::max_bytes`]) first.
    pub metadata_size: Option<u32>,
    /// The sender wants nothing from us: it is a seed, or has all it chose to get (BEP 21).
    pub upload_only: bool,
    /// Whether the sender would sooner have its connections encrypted (`e`).
    pub encryption_preferred: Option<bool>,
}

impl ExtendedHandshake {
    /// No client has a use for more extensions than this; what a peer lists past them is
    /// not kept.
    const MAX_EXTENSIONS: usize = 64;
    /// The longest name of an extension that is kept.
    const MAX_NAME: usize = 64;
    /// The bytes of a client's name that are kept.
    const MAX_CLIENT: usize = 256;

    /// Reads a handshake. Only what is not a dictionary at all is an error: keys nobody
    /// knows are passed over, a field of the wrong kind or out of its range is as if it
    /// were not there, and so are bytes after the dictionary.
    pub fn decode(payload: &[u8]) -> Result<ExtendedHandshake, ExtendedError> {
        let (root, _) = dictionary(payload)?;
        let mut m: Vec<(String, u8)> = Vec::new();
        for (name, id) in root.get("m").and_then(Node::as_dict).unwrap_or_default() {
            if m.len() == Self::MAX_EXTENSIONS {
                break;
            }
            let (Ok(name), Some(id)) = (std::str::from_utf8(name), id.as_u64().and_then(|id| u8::try_from(id).ok()))
            else {
                continue;
            };
            // Of a name written twice the first, as everywhere in what is bencoded.
            if name.len() <= Self::MAX_NAME && !m.iter().any(|(known, _)| known == name) {
                m.push((name.to_owned(), id));
            }
        }
        let number = |key: &str| root.u64(key).and_then(|n| u32::try_from(n).ok());
        let flag = |key: &str| root.int(key).map(|n| n != 0);
        // A name from a stranger goes into a list on somebody's screen: not all of it if it
        // is long, and none of the characters that move a cursor.
        // The measure is taken of the text and not of the bytes it came as: every byte that
        // is no text becomes a character three bytes long, and a name of 256 such bytes
        // would be kept as 768. A character the measure falls in the middle of is read
        // whole first, so that it is left out and not broken in two.
        let client = root.bytes("v").map(|name| {
            let name = String::from_utf8_lossy(name.get(..Self::MAX_CLIENT + 3).unwrap_or(name));
            let mut name: String = name.chars().filter(|c| !c.is_control()).collect();
            name.truncate(name.floor_char_boundary(Self::MAX_CLIENT));
            name
        });
        Ok(ExtendedHandshake {
            m,
            client,
            listen_port: root.u64("p").and_then(|port| u16::try_from(port).ok()).filter(|port| *port != 0),
            your_ip: root.bytes("yourip").and_then(ip_of),
            ipv4: root.bytes("ipv4").and_then(|ip| <[u8; 4]>::try_from(ip).ok()).map(Ipv4Addr::from),
            ipv6: root.bytes("ipv6").and_then(|ip| <[u8; 16]>::try_from(ip).ok()).map(Ipv6Addr::from),
            request_queue: number("reqq"),
            metadata_size: number("metadata_size").filter(|size| *size != 0),
            upload_only: flag("upload_only").unwrap_or(false),
            encryption_preferred: flag("e"),
        })
    }

    /// The handshake as the payload of an extended message with id [`EXTENDED_HANDSHAKE`].
    /// `m` is always written, empty if need be; of the rest only what is set.
    pub fn encode(&self) -> Vec<u8> {
        self.written(false)
    }

    /// The handshake said again, because something of it has changed. A peer may take
    /// what a later handshake does not name to be as it was: so whether we want nothing
    /// of anybody is said either way, that it may be taken back.
    pub fn encode_again(&self) -> Vec<u8> {
        self.written(true)
    }

    fn written(&self, again: bool) -> Vec<u8> {
        let mut m = BTreeMap::new();
        for (name, id) in &self.m {
            m.entry(name.clone().into_bytes()).or_insert(Item::Int(i64::from(*id)));
        }
        let mut dict = Item::dict([("m", Item::Dict(m))]);
        if let Some(client) = &self.client {
            dict.insert("v", client.as_str());
        }
        if let Some(port) = self.listen_port.filter(|port| *port != 0) {
            dict.insert("p", u32::from(port));
        }
        match self.your_ip {
            Some(IpAddr::V4(ip)) => dict.insert("yourip", &ip.octets()[..]),
            Some(IpAddr::V6(ip)) => dict.insert("yourip", &ip.octets()[..]),
            None => {}
        }
        if let Some(ip) = self.ipv4 {
            dict.insert("ipv4", &ip.octets()[..]);
        }
        if let Some(ip) = self.ipv6 {
            dict.insert("ipv6", &ip.octets()[..]);
        }
        if let Some(requests) = self.request_queue {
            dict.insert("reqq", requests);
        }
        if let Some(size) = self.metadata_size.filter(|size| *size != 0) {
            dict.insert("metadata_size", size);
        }
        if self.upload_only || again {
            dict.insert("upload_only", u32::from(self.upload_only));
        }
        if let Some(preferred) = self.encryption_preferred {
            dict.insert("e", u32::from(preferred));
        }
        dict.encode()
    }

    /// The id the sender wants this extension sent to it by, if it knows the extension and
    /// has not turned it off.
    pub fn id_of(&self, name: &str) -> Option<u8> {
        self.m.iter().find(|(known, _)| known == name).map(|(_, id)| *id).filter(|id| *id != 0)
    }

    /// What this handshake says of an extension: nothing, which leaves it as an earlier
    /// handshake had it (a peer may send another that names only what has changed); or
    /// the id it is to be sent by from now on, which is none if it has been turned off.
    pub fn said_of(&self, name: &str) -> Option<Option<u8>> {
        self.m.iter().find(|(known, _)| known == name).map(|(_, id)| Some(*id).filter(|id| *id != 0))
    }
}

/// An address of four bytes or of sixteen. An IPv4 one written as IPv6 is that IPv4 one.
fn ip_of(bytes: &[u8]) -> Option<IpAddr> {
    if let Ok(v4) = <[u8; 4]>::try_from(bytes) {
        Some(IpAddr::V4(Ipv4Addr::from(v4)))
    } else if let Ok(v6) = <[u8; 16]>::try_from(bytes) {
        Some(IpAddr::V6(Ipv6Addr::from(v6)).to_canonical())
    } else {
        None
    }
}

/// A torrent's description, the `info` dictionary, asked of a peer in pieces of 16 KiB
/// (BEP 9): what somebody with only a magnet link begins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataMessage<'a> {
    Request {
        piece: u32,
    },
    /// A piece of the description. `total_size` is the bytes of all of it; `data` is what
    /// followed the dictionary, borrowed from the message.
    Data {
        piece: u32,
        total_size: u32,
        data: &'a [u8],
    },
    /// The peer does not have that piece, or will not give it.
    Reject {
        piece: u32,
    },
}

impl<'a> MetadataMessage<'a> {
    /// Reads a message: a dictionary and, after a piece's, the piece itself. A message of
    /// a type that came after this was written is [`ExtendedError::UnknownType`], which
    /// the extension asks to be passed over and not held against the peer.
    pub fn decode(payload: &'a [u8]) -> Result<MetadataMessage<'a>, ExtendedError> {
        let (root, data) = dictionary(payload)?;
        let kind = root.int("msg_type").ok_or(ExtendedError::Missing("msg_type"))?;
        let number =
            |key: &'static str| root.u64(key).and_then(|n| u32::try_from(n).ok()).ok_or(ExtendedError::Missing(key));
        match kind {
            0 => Ok(MetadataMessage::Request { piece: number("piece")? }),
            1 => Ok(MetadataMessage::Data { piece: number("piece")?, total_size: number("total_size")?, data }),
            2 => Ok(MetadataMessage::Reject { piece: number("piece")? }),
            other => Err(ExtendedError::UnknownType(other)),
        }
    }

    /// The message as the payload of an extended message.
    pub fn encode(&self) -> Vec<u8> {
        let (kind, piece) = match *self {
            MetadataMessage::Request { piece } => (0, piece),
            MetadataMessage::Data { piece, .. } => (1, piece),
            MetadataMessage::Reject { piece } => (2, piece),
        };
        let mut dict = Item::dict([("msg_type", Item::Int(kind)), ("piece", Item::from(piece))]);
        let mut out = Vec::new();
        if let MetadataMessage::Data { total_size, data, .. } = *self {
            dict.insert("total_size", total_size);
            out.reserve(64 + data.len());
            dict.encode_into(&mut out);
            out.extend_from_slice(data);
        } else {
            dict.encode_into(&mut out);
        }
        out
    }
}

/// What a peer says of another peer when it passes its address on (BEP 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct PexFlags(pub u8);

impl PexFlags {
    pub const PREFERS_ENCRYPTION: u8 = 0x01;
    pub const SEED: u8 = 0x02;
    pub const SUPPORTS_UTP: u8 = 0x04;
    pub const SUPPORTS_HOLEPUNCH: u8 = 0x08;
    pub const REACHABLE: u8 = 0x10;

    /// The peer would sooner have its connections encrypted.
    pub fn prefers_encryption(&self) -> bool {
        self.0 & Self::PREFERS_ENCRYPTION != 0
    }

    /// The peer is a seed, or wants nothing more: of no use to somebody who is one too.
    pub fn seed(&self) -> bool {
        self.0 & Self::SEED != 0
    }

    pub fn supports_utp(&self) -> bool {
        self.0 & Self::SUPPORTS_UTP != 0
    }

    /// The peer can be reached through its router with the help of one we both know.
    pub fn supports_holepunch(&self) -> bool {
        self.0 & Self::SUPPORTS_HOLEPUNCH != 0
    }

    /// The sender connected to the peer itself, so the address is one that answers.
    pub fn reachable(&self) -> bool {
        self.0 & Self::REACHABLE != 0
    }
}

/// The peers a peer has connected to and lost since it last said (BEP 11). IPv4 and IPv6
/// ones are sent as separate lists and are one list here, IPv4 first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PexMessage {
    pub added: Vec<(SocketAddr, PexFlags)>,
    pub dropped: Vec<SocketAddr>,
}

impl PexMessage {
    /// The most peers taken from any one list of a message. A message should add fifty at
    /// most; the first one from a peer, which tells of all it has, runs longer. What a
    /// list holds past this many is left unread.
    pub const MAX_PEERS: usize = 200;

    /// Reads a message. A list that is missing or is no string is empty, a peer with no
    /// flags sent for it has none, and bytes at the end of a list that make no whole
    /// address are passed by.
    pub fn decode(payload: &[u8]) -> Result<PexMessage, ExtendedError> {
        let (root, _) = dictionary(payload)?;
        let list = |key: &str| root.bytes(key).unwrap_or_default();
        let flags = |of: &[u8], at: usize| PexFlags(of.get(at).copied().unwrap_or(0));
        let mut message = PexMessage::default();

        let of = list("added.f");
        for (at, addr) in parse_compact_v4(list("added")).take(Self::MAX_PEERS).enumerate() {
            message.added.push((SocketAddr::V4(addr), flags(of, at)));
        }
        let of = list("added6.f");
        for (at, addr) in parse_compact_v6(list("added6")).take(Self::MAX_PEERS).enumerate() {
            message.added.push((normalised(SocketAddr::V6(addr)), flags(of, at)));
        }
        message.dropped.extend(parse_compact_v4(list("dropped")).take(Self::MAX_PEERS).map(SocketAddr::V4));
        let dropped6 = parse_compact_v6(list("dropped6")).take(Self::MAX_PEERS);
        message.dropped.extend(dropped6.map(|addr| normalised(SocketAddr::V6(addr))));
        Ok(message)
    }

    /// The message as the payload of an extended message. All six lists are written, the
    /// empty ones too, as the clients that came up with this do. How many peers go into
    /// one message is for whoever makes it to keep to.
    pub fn encode(&self) -> Vec<u8> {
        let (mut added, mut added_flags, mut added6, mut added6_flags) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (addr, flags) in &self.added {
            let v4_before = added.len();
            push_compact(addr, &mut added, &mut added6);
            if added.len() > v4_before { added_flags.push(flags.0) } else { added6_flags.push(flags.0) }
        }
        let (mut dropped, mut dropped6) = (Vec::new(), Vec::new());
        for addr in &self.dropped {
            push_compact(addr, &mut dropped, &mut dropped6);
        }
        Item::dict([
            ("added", Item::Bytes(added)),
            ("added.f", Item::Bytes(added_flags)),
            ("added6", Item::Bytes(added6)),
            ("added6.f", Item::Bytes(added6_flags)),
            ("dropped", Item::Bytes(dropped)),
            ("dropped6", Item::Bytes(dropped6)),
        ])
        .encode()
    }
}

/// Two peers behind routers cannot connect to each other, unless both try at the same
/// moment; a peer both are connected to can tell them when (BEP 55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolepunchMessage {
    /// To the peer in the middle: bring me and the peer at this address together.
    Rendezvous(SocketAddr),
    /// From the peer in the middle, to both: connect to the peer at this address, now.
    Connect(SocketAddr),
    /// From the peer in the middle: it cannot be done for the peer at this address, and
    /// why, as one of the codes below or one that came after them.
    Error { addr: SocketAddr, code: u32 },
}

impl HolepunchMessage {
    /// The address asked for is not one a peer could have.
    pub const NO_SUCH_PEER: u32 = 1;
    /// The peer in the middle is not connected to the one asked for.
    pub const NOT_CONNECTED: u32 = 2;
    /// The peer asked for does not know this extension.
    pub const NO_SUPPORT: u32 = 3;
    /// The peer asked for is the peer in the middle itself.
    pub const NO_SELF: u32 = 4;

    /// Reads a message: its type, the kind of address, the address, the port, and the
    /// error's code. Some clients leave the code out of the messages that are no error,
    /// where it means nothing; it is read only where it does.
    pub fn decode(payload: &[u8]) -> Result<HolepunchMessage, ExtendedError> {
        let [kind, family, rest @ ..] = payload else { return Err(ExtendedError::Truncated) };
        let (ip, rest) = match family {
            0 => {
                let (ip, rest) = rest.split_first_chunk::<4>().ok_or(ExtendedError::Truncated)?;
                (IpAddr::V4(Ipv4Addr::from(*ip)), rest)
            }
            1 => {
                let (ip, rest) = rest.split_first_chunk::<16>().ok_or(ExtendedError::Truncated)?;
                (IpAddr::V6(Ipv6Addr::from(*ip)).to_canonical(), rest)
            }
            other => return Err(ExtendedError::UnknownAddressType(*other)),
        };
        let (port, rest) = rest.split_first_chunk::<2>().ok_or(ExtendedError::Truncated)?;
        let addr = SocketAddr::new(ip, u16::from_be_bytes(*port));
        match kind {
            0 => Ok(HolepunchMessage::Rendezvous(addr)),
            1 => Ok(HolepunchMessage::Connect(addr)),
            2 => {
                let (code, _) = rest.split_first_chunk::<4>().ok_or(ExtendedError::Truncated)?;
                Ok(HolepunchMessage::Error { addr, code: u32::from_be_bytes(*code) })
            }
            other => Err(ExtendedError::UnknownType(i64::from(*other))),
        }
    }

    /// The message as the payload of an extended message: twelve bytes for an IPv4
    /// address, twenty-four for an IPv6 one. The code is always written, zero where there
    /// is no error, as the extension's description has it.
    pub fn encode(&self) -> Vec<u8> {
        let (kind, addr, code) = match *self {
            HolepunchMessage::Rendezvous(addr) => (0, addr, 0),
            HolepunchMessage::Connect(addr) => (1, addr, 0),
            HolepunchMessage::Error { addr, code } => (2, addr, code),
        };
        let mut out = Vec::with_capacity(24);
        out.push(kind);
        match normalised(addr).ip() {
            IpAddr::V4(ip) => {
                out.push(0);
                out.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                out.push(1);
                out.extend_from_slice(&ip.octets());
            }
        }
        out.extend_from_slice(&addr.port().to_be_bytes());
        out.extend_from_slice(&code.to_be_bytes());
        out
    }
}

/// A piece the sender said it had and has no more (BEP 54): thrown out of a cache, or
/// found bad on a second look. Requests for it will not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DontHave(pub u32);

impl DontHave {
    pub fn decode(payload: &[u8]) -> Result<DontHave, ExtendedError> {
        match <[u8; 4]>::try_from(payload) {
            Ok(piece) => Ok(DontHave(u32::from_be_bytes(piece))),
            Err(_) => Err(ExtendedError::WrongLength { expected: 4, got: payload.len() }),
        }
    }

    /// The message as the payload of an extended message.
    pub fn encode(&self) -> Vec<u8> {
        self.0.to_be_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn bytes(of: &[u8]) -> Item {
        Item::from(of)
    }

    const IPV6: [u8; 16] = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x42];

    #[test]
    fn a_handshake_as_a_client_sends_it() {
        let m = Item::dict([
            ("lt_donthave", Item::Int(7)),
            ("share_mode", Item::Int(8)),
            ("upload_only", Item::Int(3)),
            ("ut_holepunch", Item::Int(4)),
            ("ut_metadata", Item::Int(2)),
            ("ut_pex", Item::Int(1)),
        ]);
        let payload = Item::dict([
            ("complete_ago", Item::Int(-1)),
            ("e", Item::Int(0)),
            ("ipv4", bytes(&[198, 51, 100, 9])),
            ("ipv6", bytes(&IPV6)),
            ("m", m),
            ("metadata_size", Item::Int(31235)),
            ("p", Item::Int(6881)),
            ("reqq", Item::Int(2000)),
            ("upload_only", Item::Int(1)),
            ("v", Item::from("qBittorrent/4.6.2")),
            ("yourip", bytes(&[203, 0, 113, 7])),
        ])
        .encode();

        let handshake = ExtendedHandshake::decode(&payload).unwrap();
        assert_eq!(handshake.m.len(), 6);
        assert_eq!(handshake.m[0], ("lt_donthave".to_owned(), 7));
        assert_eq!(handshake.id_of(UT_METADATA), Some(2));
        assert_eq!(handshake.id_of(UT_PEX), Some(1));
        assert_eq!(handshake.id_of(UT_HOLEPUNCH), Some(4));
        assert_eq!(handshake.id_of(LT_DONTHAVE), Some(7));
        assert_eq!(handshake.id_of("ut_comment"), None);
        assert_eq!(handshake.client.as_deref(), Some("qBittorrent/4.6.2"));
        assert_eq!(handshake.listen_port, Some(6881));
        assert_eq!(handshake.your_ip, Some("203.0.113.7".parse().unwrap()));
        assert_eq!(handshake.ipv4, Some(Ipv4Addr::new(198, 51, 100, 9)));
        assert_eq!(handshake.ipv6, Some(Ipv6Addr::from(IPV6)));
        assert_eq!(handshake.request_queue, Some(2000));
        assert_eq!(handshake.metadata_size, Some(31235));
        assert!(handshake.upload_only);
        assert_eq!(handshake.encryption_preferred, Some(false));
    }

    #[test]
    fn a_handshake_that_says_next_to_nothing() {
        let handshake = ExtendedHandshake::decode(b"de").unwrap();
        assert_eq!(handshake, ExtendedHandshake::default());
        assert_eq!(handshake.id_of(UT_PEX), None);
        assert!(!handshake.upload_only);
        let handshake = ExtendedHandshake::decode(b"d1:mdee").unwrap();
        assert_eq!(handshake, ExtendedHandshake::default());
    }

    #[test]
    fn a_client_name_is_no_longer_than_it_may_be_whatever_it_is_made_of() {
        let named = |name: &[u8]| {
            let handshake = ExtendedHandshake::decode(&Item::dict([("v", bytes(name))]).encode()).unwrap();
            // And what was kept is kept the same when it is said again.
            assert_eq!(ExtendedHandshake::decode(&handshake.encode()).unwrap(), handshake);
            handshake.client.unwrap()
        };
        assert_eq!(named(b"a\x1b[2Jb\r\n"), "a[2Jb");
        // Bytes that are no text are three bytes each once they are text.
        assert_eq!(named(&[0xff; 300]), "\u{fffd}".repeat(85));
        assert_eq!(named(&[b'a'; 300]), "a".repeat(256));
        // A character across the mark is left out whole, not cut in two.
        let across = ["a".repeat(255), "\u{e9}".repeat(10)].concat();
        assert_eq!(named(across.as_bytes()), "a".repeat(255));
    }

    #[test]
    fn an_extension_turned_off_has_no_id() {
        let handshake = ExtendedHandshake::decode(b"d1:md11:ut_metadatai0e6:ut_pexi3eee").unwrap();
        assert_eq!(handshake.m, [("ut_metadata".to_owned(), 0), ("ut_pex".to_owned(), 3)]);
        assert_eq!(handshake.id_of(UT_METADATA), None);
        assert_eq!(handshake.id_of(UT_PEX), Some(3));
    }

    #[test]
    fn fields_of_the_wrong_kind_are_as_if_not_sent() {
        let mut m = Item::dict([
            ("ut_pex", Item::Int(1)),
            ("a_string", Item::from("2")),
            ("negative", Item::Int(-1)),
            ("too_large", Item::Int(256)),
            ("a_list", Item::list([])),
            ("largest", Item::Int(255)),
        ]);
        m.insert(&b"\xff\xfe"[..], Item::Int(5));
        let payload = Item::dict([
            ("m", m),
            ("v", Item::Int(7)),
            ("p", Item::from("6881")),
            ("yourip", bytes(&[1, 2, 3, 4, 5])),
            ("ipv4", bytes(&IPV6)),
            ("ipv6", bytes(&[1, 2, 3, 4])),
            ("reqq", Item::Int(-5)),
            ("metadata_size", Item::Int(1 << 40)),
            ("upload_only", Item::from("yes")),
            ("e", Item::list([Item::Int(1)])),
        ])
        .encode();
        let handshake = ExtendedHandshake::decode(&payload).unwrap();
        let expected =
            ExtendedHandshake { m: vec![("largest".into(), 255), ("ut_pex".into(), 1)], ..Default::default() };
        assert_eq!(handshake, expected);

        for odd in
            [&b"d1:mli1ee1:pi0ee"[..], b"d1:mi5e1:pi65536ee", b"d1:m0:1:pi-6881ee", b"d6:yourip0:13:metadata_sizei0ee"]
        {
            assert_eq!(
                ExtendedHandshake::decode(odd),
                Ok(ExtendedHandshake::default()),
                "{}",
                String::from_utf8_lossy(odd)
            );
        }
    }

    #[test]
    fn a_handshake_written_oddly_is_read_all_the_same() {
        // Keys out of order, one written twice, an address of ours written as IPv6 though
        // it is an IPv4 one, a name that is not UTF-8, and bytes after the dictionary.
        let mut payload = b"d1:v4:\xb5T\x1b[1:pi1e1:md6:ut_pexi1e6:ut_pexi9ee6:yourip16:".to_vec();
        payload.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 203, 0, 113, 7]);
        payload.extend_from_slice(b"1:ei1eejunk");
        let handshake = ExtendedHandshake::decode(&payload).unwrap();
        assert_eq!(handshake.m, [("ut_pex".to_owned(), 1)]);
        assert_eq!(handshake.client.as_deref(), Some("\u{fffd}T["));
        assert_eq!(handshake.listen_port, Some(1));
        assert_eq!(handshake.your_ip, Some("203.0.113.7".parse().unwrap()));
        assert_eq!(handshake.encryption_preferred, Some(true));
    }

    #[test]
    fn a_stranger_cannot_fill_a_handshake_without_end() {
        let m = Item::dict((0..500).map(|i| (format!("extension_{i:03}"), Item::Int(1))));
        let long = "x".repeat(65);
        let payload = Item::dict([("m", m), ("v", Item::from("y".repeat(1000)))]).encode();
        let handshake = ExtendedHandshake::decode(&payload).unwrap();
        assert_eq!(handshake.m.len(), 64);
        assert_eq!(handshake.client.unwrap().len(), 256);
        let payload = Item::dict([("m", Item::dict([(long.as_str(), Item::Int(1)), ("ok", Item::Int(2))]))]).encode();
        assert_eq!(ExtendedHandshake::decode(&payload).unwrap().m, [("ok".to_owned(), 2)]);
    }

    #[test]
    fn what_is_not_a_dictionary_is_no_handshake() {
        assert_eq!(ExtendedHandshake::decode(b"le"), Err(ExtendedError::NotDictionary));
        assert_eq!(ExtendedHandshake::decode(b"i5e"), Err(ExtendedError::NotDictionary));
        assert_eq!(ExtendedHandshake::decode(b"4:spam"), Err(ExtendedError::NotDictionary));
        assert!(matches!(ExtendedHandshake::decode(b""), Err(ExtendedError::Bencode(_))));
        assert!(matches!(ExtendedHandshake::decode(b"d1:md"), Err(ExtendedError::Bencode(_))));
        assert!(matches!(ExtendedHandshake::decode(b"\x00\x01"), Err(ExtendedError::Bencode(_))));
        let text = ExtendedHandshake::decode(b"").unwrap_err().to_string();
        assert_eq!(text, "not bencoded: the data ends in the middle of a value at byte 0");
    }

    #[test]
    fn our_handshake_there_and_back() {
        let ours = ExtendedHandshake {
            m: vec![
                (LT_DONTHAVE.to_owned(), 4),
                (UT_HOLEPUNCH.to_owned(), 3),
                (UT_METADATA.to_owned(), 1),
                (UT_PEX.to_owned(), 2),
            ],
            client: Some("BitSpring Torrent 0.2.0".to_owned()),
            listen_port: Some(51413),
            your_ip: Some(IpAddr::V6(Ipv6Addr::from(IPV6))),
            ipv4: Some(Ipv4Addr::new(192, 0, 2, 1)),
            ipv6: Some(Ipv6Addr::from(IPV6)),
            request_queue: Some(500),
            metadata_size: Some(123_456),
            upload_only: true,
            encryption_preferred: Some(true),
        };
        assert_eq!(ExtendedHandshake::decode(&ours.encode()), Ok(ours.clone()));
        let plain = ExtendedHandshake { your_ip: Some("10.0.0.1".parse().unwrap()), ..Default::default() };
        assert_eq!(ExtendedHandshake::decode(&plain.encode()), Ok(plain));
    }

    #[test]
    fn the_bytes_of_our_handshake() {
        let ours = ExtendedHandshake {
            m: vec![(UT_PEX.to_owned(), 2), (UT_METADATA.to_owned(), 1)],
            client: Some("BitSpring".to_owned()),
            listen_port: Some(6881),
            request_queue: Some(500),
            ..Default::default()
        };
        assert_eq!(ours.encode(), b"d1:md11:ut_metadatai1e6:ut_pexi2ee1:pi6881e4:reqqi500e1:v9:BitSpringe");
        assert_eq!(ExtendedHandshake::default().encode(), b"d1:mdee");
        let seed = ExtendedHandshake { upload_only: true, encryption_preferred: Some(false), ..Default::default() };
        assert_eq!(seed.encode(), b"d1:ei0e1:mde11:upload_onlyi1ee");
        // Said again, it says so either way: what was said can be taken back.
        assert_eq!(seed.encode_again(), seed.encode());
        let no_seed = ExtendedHandshake { upload_only: false, ..seed };
        assert_eq!(no_seed.encode(), b"d1:ei0e1:mdee");
        assert_eq!(no_seed.encode_again(), b"d1:ei0e1:mde11:upload_onlyi0ee");
    }

    #[test]
    fn asking_for_a_piece_of_the_description() {
        let request = MetadataMessage::Request { piece: 3 };
        assert_eq!(request.encode(), b"d8:msg_typei0e5:piecei3ee");
        assert_eq!(MetadataMessage::decode(b"d8:msg_typei0e5:piecei3ee"), Ok(request));
    }

    #[test]
    fn a_piece_of_the_description_follows_its_dictionary() {
        let piece: Vec<u8> = (0..16384u32).map(|i| (i % 251) as u8).collect();
        let data = MetadataMessage::Data { piece: 1, total_size: 40_000, data: &piece };
        let payload = data.encode();
        let dictionary = b"d8:msg_typei1e5:piecei1e10:total_sizei40000ee";
        assert_eq!(&payload[..dictionary.len()], dictionary);
        assert_eq!(&payload[dictionary.len()..], &piece[..]);
        assert_eq!(MetadataMessage::decode(&payload), Ok(data));
        // What follows the dictionary is the piece whatever it looks like, bencoded too.
        let decoded = MetadataMessage::decode(b"d8:msg_typei1e5:piecei0e10:total_sizei3eed1:").unwrap();
        assert_eq!(decoded, MetadataMessage::Data { piece: 0, total_size: 3, data: b"d1:" });
    }

    #[test]
    fn a_piece_of_the_description_refused() {
        let reject = MetadataMessage::Reject { piece: 9 };
        assert_eq!(reject.encode(), b"d8:msg_typei2e5:piecei9ee");
        assert_eq!(MetadataMessage::decode(&reject.encode()), Ok(reject));
        // Keys we do not know, and in no order.
        assert_eq!(MetadataMessage::decode(b"d5:piecei9e3:fooi1e8:msg_typei2ee"), Ok(reject));
    }

    #[test]
    fn metadata_messages_that_cannot_be_read() {
        let error = |payload: &[u8]| MetadataMessage::decode(payload).unwrap_err();
        assert_eq!(error(b"d5:piecei0ee"), ExtendedError::Missing("msg_type"));
        assert_eq!(error(b"d8:msg_typei0ee"), ExtendedError::Missing("piece"));
        assert_eq!(error(b"d8:msg_typei0e5:piecei-1ee"), ExtendedError::Missing("piece"));
        assert_eq!(error(b"d8:msg_typei2e5:piecei4294967296ee"), ExtendedError::Missing("piece"));
        assert_eq!(error(b"d8:msg_typei1e5:piecei0eeDATA"), ExtendedError::Missing("total_size"));
        assert_eq!(error(b"d8:msg_type1:05:piecei0ee"), ExtendedError::Missing("msg_type"));
        assert_eq!(error(b"d8:msg_typei3e5:piecei0ee"), ExtendedError::UnknownType(3));
        assert_eq!(error(b"d8:msg_typei-1e5:piecei0ee"), ExtendedError::UnknownType(-1));
        assert_eq!(error(b"li0ee"), ExtendedError::NotDictionary);
        assert!(matches!(error(b"d8:msg_typei0e5:piece"), ExtendedError::Bencode(_)));
        assert_eq!(error(b"d5:piecei0ee").to_string(), "a message with no usable `msg_type`");
    }

    #[test]
    fn peers_of_both_families_and_what_is_said_of_them() {
        let message = PexMessage {
            added: vec![
                (addr("10.0.0.1:6881"), PexFlags(PexFlags::PREFERS_ENCRYPTION | PexFlags::SEED)),
                (addr("10.0.0.2:51413"), PexFlags(PexFlags::SUPPORTS_UTP)),
                (addr("[2001:db8::42]:6881"), PexFlags(PexFlags::SUPPORTS_HOLEPUNCH | PexFlags::REACHABLE)),
            ],
            dropped: vec![addr("10.0.0.3:1"), addr("[2001:db8::43]:2")],
        };
        let payload = message.encode();
        let doc = bencode::decode(&payload, Limits::MESSAGE).unwrap();
        assert!(doc.canonical);
        assert_eq!(doc.root.bytes("added"), Some(&[10, 0, 0, 1, 0x1a, 0xe1, 10, 0, 0, 2, 0xc8, 0xd5][..]));
        assert_eq!(doc.root.bytes("added.f"), Some(&[0x03, 0x04][..]));
        assert_eq!(doc.root.bytes("added6").map(<[u8]>::len), Some(18));
        assert_eq!(doc.root.bytes("added6.f"), Some(&[0x18][..]));
        assert_eq!(doc.root.bytes("dropped"), Some(&[10, 0, 0, 3, 0, 1][..]));
        assert_eq!(doc.root.bytes("dropped6").map(<[u8]>::len), Some(18));
        assert_eq!(PexMessage::decode(&payload), Ok(message));
    }

    #[test]
    fn what_the_flags_of_a_peer_say() {
        let all = PexFlags(0x1f);
        assert!(all.prefers_encryption() && all.seed() && all.supports_utp());
        assert!(all.supports_holepunch() && all.reachable());
        let none = PexFlags::default();
        assert!(!none.prefers_encryption() && !none.seed() && !none.supports_utp());
        assert!(!none.supports_holepunch() && !none.reachable());
        assert!(PexFlags(0x01).prefers_encryption() && !PexFlags(0xfe).prefers_encryption());
        assert!(PexFlags(0x02).seed() && !PexFlags(0xfd).seed());
        assert!(PexFlags(0x04).supports_utp() && !PexFlags(0xfb).supports_utp());
        assert!(PexFlags(0x08).supports_holepunch() && !PexFlags(0xf7).supports_holepunch());
        assert!(PexFlags(0x10).reachable() && !PexFlags(0xef).reachable());
    }

    #[test]
    fn peers_with_no_flags_sent_have_none() {
        let two = [10, 0, 0, 1, 0, 80, 10, 0, 0, 2, 0, 81];
        let mut six = IPV6.to_vec();
        six.extend_from_slice(&[0, 82]);
        // No flags at all, and for the IPv4 ones in a second message fewer than there are peers.
        let payload = Item::dict([("added", bytes(&two)), ("added6", bytes(&six))]).encode();
        let message = PexMessage::decode(&payload).unwrap();
        assert_eq!(message.added.len(), 3);
        assert!(message.added.iter().all(|(_, flags)| *flags == PexFlags(0)));
        assert_eq!(message.added[2].0, addr("[2001:db8::42]:82"));
        assert!(message.dropped.is_empty());

        let payload = Item::dict([("added", bytes(&two)), ("added.f", bytes(&[0x12]))]).encode();
        let message = PexMessage::decode(&payload).unwrap();
        assert_eq!(message.added, [(addr("10.0.0.1:80"), PexFlags(0x12)), (addr("10.0.0.2:81"), PexFlags(0))]);
    }

    #[test]
    fn half_an_address_at_the_end_of_a_list_is_passed_by() {
        let mut six = IPV6.to_vec();
        six.extend_from_slice(&[0, 82, 0x20, 0x01, 0x0d]);
        let payload = Item::dict([
            ("added", bytes(&[10, 0, 0, 1, 0, 80, 10, 0, 0])),
            ("added.f", bytes(&[1, 2, 3])),
            ("added6", bytes(&six)),
            ("dropped", bytes(&[10, 0, 0, 9, 0, 80, 1])),
            ("dropped6", bytes(&six[..17])),
        ])
        .encode();
        let message = PexMessage::decode(&payload).unwrap();
        assert_eq!(message.added, [(addr("10.0.0.1:80"), PexFlags(1)), (addr("[2001:db8::42]:82"), PexFlags(0))]);
        assert_eq!(message.dropped, [addr("10.0.0.9:80")]);
    }

    #[test]
    fn a_peer_exchange_of_nothing_or_of_the_wrong_things() {
        assert_eq!(PexMessage::decode(b"de"), Ok(PexMessage::default()));
        assert_eq!(PexMessage::decode(b"d5:addedi5e7:added.fle7:droppedd1:ai1eee"), Ok(PexMessage::default()));
        assert_eq!(PexMessage::decode(b"le"), Err(ExtendedError::NotDictionary));
        assert!(matches!(PexMessage::decode(b"d5:added"), Err(ExtendedError::Bencode(_))));
        assert_eq!(
            PexMessage::default().encode(),
            b"d5:added0:7:added.f0:6:added60:8:added6.f0:7:dropped0:8:dropped60:e"
        );
    }

    #[test]
    fn no_more_peers_are_taken_from_a_message_than_a_few_hundred() {
        let many_v4: Vec<u8> = (0..1000u32).flat_map(|i| [10, 1, (i >> 8) as u8, i as u8, 0x1a, 0xe1]).collect();
        let many_v6: Vec<u8> =
            (0..1000u32).flat_map(|i| [&IPV6[..14], &[(i >> 8) as u8, i as u8, 0x1a, 0xe1]].concat()).collect();
        let payload = Item::dict([
            ("added", bytes(&many_v4)),
            ("added.f", bytes(&[2; 1000])),
            ("added6", bytes(&many_v6)),
            ("dropped", bytes(&many_v4)),
            ("dropped6", bytes(&many_v6)),
        ])
        .encode();
        let message = PexMessage::decode(&payload).unwrap();
        assert_eq!(message.added.len(), 2 * PexMessage::MAX_PEERS);
        assert_eq!(message.dropped.len(), 2 * PexMessage::MAX_PEERS);
        assert_eq!(message.added[199], (addr("10.1.0.199:6881"), PexFlags(2)));
        assert!(message.added[200].0.is_ipv6());
    }

    #[test]
    fn an_ipv4_peer_written_as_ipv6_is_an_ipv4_peer() {
        let mut mapped = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 203, 0, 113, 7, 0x1a, 0xe1];
        let payload = Item::dict([("added6", bytes(&mapped)), ("added6.f", bytes(&[4])), ("dropped6", bytes(&mapped))]);
        let message = PexMessage::decode(&payload.encode()).unwrap();
        assert_eq!(message.added, [(addr("203.0.113.7:6881"), PexFlags(4))]);
        assert_eq!(message.dropped, [addr("203.0.113.7:6881")]);

        // And goes out among the IPv4 ones, its flags with it.
        let ours = PexMessage {
            added: vec![(addr("[2001:db8::42]:1"), PexFlags(1)), (addr("[::ffff:203.0.113.7]:6881"), PexFlags(4))],
            dropped: vec![addr("[::ffff:203.0.113.7]:6881")],
        };
        let payload = ours.encode();
        let doc = bencode::decode(&payload, Limits::MESSAGE).unwrap();
        mapped.drain(..12);
        assert_eq!(doc.root.bytes("added"), Some(&mapped[..]));
        assert_eq!(doc.root.bytes("added.f"), Some(&[4][..]));
        assert_eq!(doc.root.bytes("added6.f"), Some(&[1][..]));
        assert_eq!(doc.root.bytes("dropped"), Some(&mapped[..]));
        assert_eq!(doc.root.bytes("dropped6"), Some(&[][..]));
    }

    #[test]
    fn holepunch_messages_for_an_ipv4_peer() {
        let peer = addr("10.0.0.1:6881");
        let rendezvous = HolepunchMessage::Rendezvous(peer);
        assert_eq!(rendezvous.encode(), [0, 0, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 0]);
        assert_eq!(HolepunchMessage::decode(&rendezvous.encode()), Ok(rendezvous));
        let connect = HolepunchMessage::Connect(peer);
        assert_eq!(connect.encode(), [1, 0, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 0]);
        assert_eq!(HolepunchMessage::decode(&connect.encode()), Ok(connect));
        let error = HolepunchMessage::Error { addr: peer, code: HolepunchMessage::NOT_CONNECTED };
        assert_eq!(error.encode(), [2, 0, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 2]);
        assert_eq!(HolepunchMessage::decode(&error.encode()), Ok(error));
    }

    #[test]
    fn holepunch_messages_for_an_ipv6_peer() {
        let peer = addr("[2001:db8::42]:51413");
        for message in [
            HolepunchMessage::Rendezvous(peer),
            HolepunchMessage::Connect(peer),
            HolepunchMessage::Error { addr: peer, code: HolepunchMessage::NO_SUPPORT },
            HolepunchMessage::Error { addr: peer, code: 77 },
        ] {
            let payload = message.encode();
            assert_eq!(payload.len(), 24);
            assert_eq!(payload[1], 1);
            assert_eq!(payload[2..18], IPV6);
            assert_eq!(payload[18..20], 51413u16.to_be_bytes());
            assert_eq!(HolepunchMessage::decode(&payload), Ok(message));
        }
        // An IPv4 address written as IPv6 goes out, and comes in, as the IPv4 one it is.
        let mapped = HolepunchMessage::Connect(addr("[::ffff:10.0.0.1]:6881"));
        assert_eq!(mapped.encode(), [1, 0, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 0]);
        let mut payload = vec![1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 0, 1, 0x1a, 0xe1];
        payload.extend_from_slice(&[0; 4]);
        assert_eq!(HolepunchMessage::decode(&payload), Ok(HolepunchMessage::Connect(addr("10.0.0.1:6881"))));
    }

    #[test]
    fn a_holepunch_message_with_its_code_left_out_where_it_means_nothing() {
        let peer = addr("10.0.0.1:6881");
        let short = [0, 0, 10, 0, 0, 1, 0x1a, 0xe1];
        assert_eq!(HolepunchMessage::decode(&short), Ok(HolepunchMessage::Rendezvous(peer)));
        let short = [1, 0, 10, 0, 0, 1, 0x1a, 0xe1];
        assert_eq!(HolepunchMessage::decode(&short), Ok(HolepunchMessage::Connect(peer)));
        // An error is nothing without it.
        let short = [2, 0, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0];
        assert_eq!(HolepunchMessage::decode(&short), Err(ExtendedError::Truncated));
    }

    #[test]
    fn holepunch_messages_that_cannot_be_read() {
        let error = |payload: &[u8]| HolepunchMessage::decode(payload).unwrap_err();
        assert_eq!(error(&[]), ExtendedError::Truncated);
        assert_eq!(error(&[0]), ExtendedError::Truncated);
        assert_eq!(error(&[0, 0]), ExtendedError::Truncated);
        assert_eq!(error(&[0, 0, 10, 0, 0]), ExtendedError::Truncated);
        assert_eq!(error(&[0, 0, 10, 0, 0, 1, 0x1a]), ExtendedError::Truncated);
        assert_eq!(error(&[1, 1, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 0]), ExtendedError::Truncated);
        assert_eq!(error(&[0, 2, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 0]), ExtendedError::UnknownAddressType(2));
        assert_eq!(error(&[3, 0, 10, 0, 0, 1, 0x1a, 0xe1, 0, 0, 0, 0]), ExtendedError::UnknownType(3));
        assert_eq!(error(&[0xff, 0xff]), ExtendedError::UnknownAddressType(0xff));
    }

    #[test]
    fn a_piece_a_peer_has_no_more() {
        assert_eq!(DontHave(0x0102_0304).encode(), [1, 2, 3, 4]);
        assert_eq!(DontHave::decode(&[1, 2, 3, 4]), Ok(DontHave(0x0102_0304)));
        assert_eq!(DontHave::decode(&DontHave(u32::MAX).encode()), Ok(DontHave(u32::MAX)));
        assert_eq!(DontHave::decode(&[1, 2, 3]), Err(ExtendedError::WrongLength { expected: 4, got: 3 }));
        assert_eq!(DontHave::decode(&[1, 2, 3, 4, 5]), Err(ExtendedError::WrongLength { expected: 4, got: 5 }));
        assert_eq!(DontHave::decode(&[]), Err(ExtendedError::WrongLength { expected: 4, got: 0 }));
    }
}
