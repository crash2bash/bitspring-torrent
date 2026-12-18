//! What nodes of the DHT say to one another (BEP 5): a question, an answer or an error,
//! each a bencoded dictionary in one UDP packet.
//!
//! Every packet is from a stranger, and its sender's address may not be its sender's:
//! nothing here is believed, only read. What is read is held in bounds: a list of nodes
//! or of peers is taken as far as a number and no further, a token or a transaction's
//! name as far as a length.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::bencode::{self, Item, Limits, Node};

/// What a node is known by, and what a torrent is looked for by: 160 bits of either.
pub type NodeId = [u8; 20];

/// The longest packet read. One that says where two hundred peers are is under two thousand.
pub const LONGEST_PACKET: usize = 4096;
/// The most nodes taken from one answer. Eight is what an answer should have; some send
/// sixteen.
pub const MOST_NODES: usize = 32;
/// The most peers taken from one answer.
pub const MOST_VALUES: usize = 200;
/// The longest token kept, and the longest name of a transaction answered.
pub const LONGEST_TOKEN: usize = 64;
const LONGEST_TRANSACTION: usize = 32;
/// The bytes of a method's name, or of an error's words, that are kept.
const LONGEST_WORD: usize = 100;

/// The errors nodes tell one another of.
pub const GENERIC: i64 = 201;
pub const SERVER: i64 = 202;
pub const PROTOCOL: i64 = 203;
pub const METHOD_UNKNOWN: i64 = 204;

/// What we are, for those who keep count of such things: two letters and a version.
const VERSION: &[u8] = b"BS\x00\x02";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    Ping,
    /// Who is nearest to `target`, of those you know?
    FindNode {
        target: NodeId,
    },
    /// Who has this torrent? Or, failing that, who is nearest to it?
    GetPeers {
        info_hash: NodeId,
    },
    /// I have this torrent, at this port; `token` is what you gave me when I asked you
    /// who has it. With `implied_port` the port is the one this packet came from.
    AnnouncePeer {
        info_hash: NodeId,
        port: u16,
        implied_port: bool,
        token: Vec<u8>,
    },
    /// A question of a kind that came after this was written.
    Unknown(String),
}

/// An answer. Which of these are there depends on what was asked; nothing says which
/// question an answer is to but the transaction it names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reply {
    pub id: NodeId,
    /// Nodes of either kind of address, as they were said: those over IPv4 as
    /// `nodes`, those over IPv6 as `nodes6` (BEP 32).
    pub nodes: Vec<(NodeId, SocketAddr)>,
    pub values: Vec<SocketAddr>,
    pub token: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// `read_only` is the asker saying it answers no questions itself, and is not one to
    /// be kept as a node (BEP 43).
    Query {
        id: NodeId,
        query: Query,
        read_only: bool,
    },
    Reply(Reply),
    Error {
        code: i64,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet<'a> {
    /// The transaction: made up by whoever asks, and said back by whoever answers.
    pub transaction: &'a [u8],
    pub body: Body,
}

/// Why a packet was not read. It is not answered, whatever it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a message of the DHT")]
    NotAMessage,
    #[error("a message of the DHT with {0} missing or wrong")]
    Missing(&'static str),
}

fn id_of(node: &Node<'_>, key: &'static str) -> Result<NodeId, Error> {
    node.bytes(key).and_then(|bytes| NodeId::try_from(bytes).ok()).ok_or(Error::Missing(key))
}

fn words(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(LONGEST_WORD)]).into_owned()
}

/// Reads a packet.
pub fn decode(bytes: &[u8]) -> Result<Packet<'_>, Error> {
    if bytes.len() > LONGEST_PACKET {
        return Err(Error::NotAMessage);
    }
    // Some clients put bytes after the dictionary, and are read all the same.
    let limits = Limits { depth: 6, items: 600 };
    let (document, _) = bencode::decode_prefix(bytes, limits).map_err(|_| Error::NotAMessage)?;
    let root = document.root;
    if root.as_dict().is_none() {
        return Err(Error::NotAMessage);
    }
    let transaction = root.bytes("t").filter(|t| t.len() <= LONGEST_TRANSACTION).ok_or(Error::Missing("t"))?;
    let body = match root.bytes("y") {
        Some(b"q") => {
            let args = root.get("a").filter(|a| a.as_dict().is_some()).ok_or(Error::Missing("a"))?;
            let id = id_of(args, "id")?;
            let query = match root.bytes("q").ok_or(Error::Missing("q"))? {
                b"ping" => Query::Ping,
                b"find_node" => Query::FindNode { target: id_of(args, "target")? },
                b"get_peers" => Query::GetPeers { info_hash: id_of(args, "info_hash")? },
                b"announce_peer" => {
                    let implied_port = args.int("implied_port").is_some_and(|implied| implied != 0);
                    let port = args.u64("port").and_then(|port| u16::try_from(port).ok());
                    let token = args.bytes("token").filter(|token| token.len() <= LONGEST_TOKEN);
                    Query::AnnouncePeer {
                        info_hash: id_of(args, "info_hash")?,
                        port: if implied_port { port.unwrap_or(0) } else { port.ok_or(Error::Missing("port"))? },
                        implied_port,
                        token: token.ok_or(Error::Missing("token"))?.to_vec(),
                    }
                }
                other => Query::Unknown(words(other)),
            };
            Body::Query { id, query, read_only: root.int("ro").is_some_and(|ro| ro != 0) }
        }
        Some(b"r") => {
            let answer = root.get("r").filter(|r| r.as_dict().is_some()).ok_or(Error::Missing("r"))?;
            let mut reply = Reply { id: id_of(answer, "id")?, ..Reply::default() };
            let (nodes, _) = answer.bytes("nodes").unwrap_or_default().as_chunks::<26>();
            for node in nodes.iter().take(MOST_NODES) {
                let (id, at) = node.split_at(20);
                let ip = Ipv4Addr::new(at[0], at[1], at[2], at[3]);
                let addr = SocketAddr::new(ip.into(), u16::from_be_bytes([at[4], at[5]]));
                reply.nodes.push((NodeId::try_from(id).unwrap_or_default(), addr));
            }
            let (nodes6, _) = answer.bytes("nodes6").unwrap_or_default().as_chunks::<38>();
            for node in nodes6.iter().take(MOST_NODES) {
                let (id, at) = node.split_at(20);
                let ip = <[u8; 16]>::try_from(&at[..16]).unwrap_or_default();
                let addr = SocketAddr::new(IpAddr::from(ip), u16::from_be_bytes([at[16], at[17]]));
                // One of the older kind written as one of the newer is none of these.
                if crate::wire::normalised(addr).is_ipv6() {
                    reply.nodes.push((NodeId::try_from(id).unwrap_or_default(), addr));
                }
            }
            for value in answer.get("values").and_then(Node::as_list).unwrap_or_default().iter().take(MOST_VALUES) {
                match value.as_bytes() {
                    Some(&[a, b, c, d, high, low]) => {
                        let addr = SocketAddr::new(IpAddr::from([a, b, c, d]), u16::from_be_bytes([high, low]));
                        reply.values.push(addr);
                    }
                    Some(bytes) if bytes.len() == 18 => {
                        let ip = <[u8; 16]>::try_from(&bytes[..16]).unwrap_or_default();
                        let addr = SocketAddr::new(IpAddr::from(ip), u16::from_be_bytes([bytes[16], bytes[17]]));
                        reply.values.push(crate::wire::normalised(addr));
                    }
                    _ => {}
                }
            }
            reply.token = answer.bytes("token").filter(|token| token.len() <= LONGEST_TOKEN).map(<[u8]>::to_vec);
            Body::Reply(reply)
        }
        Some(b"e") => {
            let error = root.get("e").and_then(Node::as_list).unwrap_or_default();
            let code = error.first().and_then(Node::as_int).unwrap_or(GENERIC);
            Body::Error { code, message: words(error.get(1).and_then(Node::as_bytes).unwrap_or_default()) }
        }
        _ => return Err(Error::Missing("y")),
    };
    Ok(Packet { transaction, body })
}

/// A question, as the packet to send. `read_only` says of us that we answer none.
pub fn question(transaction: &[u8], id: &NodeId, query: &Query, read_only: bool) -> Vec<u8> {
    let mut args = Item::dict([("id", Item::from(&id[..]))]);
    let method = match query {
        Query::Ping => "ping",
        Query::FindNode { target } => {
            args.insert("target", &target[..]);
            "find_node"
        }
        Query::GetPeers { info_hash } => {
            args.insert("info_hash", &info_hash[..]);
            "get_peers"
        }
        Query::AnnouncePeer { info_hash, port, implied_port, token } => {
            args.insert("info_hash", &info_hash[..]);
            args.insert("port", i64::from(*port));
            args.insert("implied_port", i64::from(*implied_port));
            args.insert("token", &token[..]);
            "announce_peer"
        }
        Query::Unknown(method) => method,
    };
    let mut packet = Item::dict([
        ("a", args),
        ("q", Item::from(method)),
        ("t", Item::from(transaction)),
        ("v", Item::from(VERSION)),
        ("y", Item::from("q")),
    ]);
    if read_only {
        packet.insert("ro", 1i64);
    }
    packet.encode()
}

/// An answer, as the packet to send. `to` is where the question came from, which the
/// asker is told: it may not know what it looks like from outside (BEP 42). `looked` is
/// for an answer to one that asked who is near: the nodes are said then, were there none.
pub fn answer(transaction: &[u8], reply: &Reply, to: SocketAddr, looked: bool) -> Vec<u8> {
    let mut answer = Item::dict([("id", Item::from(&reply.id[..]))]);
    // Each kind under its own name; and with none to say, to one that asked who is
    // near, none of the kind it asked over.
    let (mut nodes, mut nodes6) = (Vec::new(), Vec::new());
    for (id, addr) in &reply.nodes {
        let of_its_kind = match addr.ip() {
            IpAddr::V4(ip) => {
                nodes.extend_from_slice(id);
                nodes.extend_from_slice(&ip.octets());
                &mut nodes
            }
            IpAddr::V6(ip) => {
                nodes6.extend_from_slice(id);
                nodes6.extend_from_slice(&ip.octets());
                &mut nodes6
            }
        };
        of_its_kind.extend_from_slice(&addr.port().to_be_bytes());
    }
    let newer = crate::wire::normalised(to).is_ipv6();
    let none = looked && nodes.is_empty() && nodes6.is_empty();
    if !nodes.is_empty() || (none && !newer) {
        answer.insert("nodes", nodes);
    }
    if !nodes6.is_empty() || (none && newer) {
        answer.insert("nodes6", nodes6);
    }
    if !reply.values.is_empty() {
        answer.insert("values", Item::list(reply.values.iter().map(|addr| Item::from(compact(addr)))));
    }
    if let Some(token) = &reply.token {
        answer.insert("token", &token[..]);
    }
    Item::dict([
        ("ip", Item::from(compact(&to))),
        ("r", answer),
        ("t", Item::from(transaction)),
        ("v", Item::from(VERSION)),
        ("y", Item::from("r")),
    ])
    .encode()
}

/// An error, as the packet to send.
pub fn error(transaction: &[u8], code: i64, message: &str) -> Vec<u8> {
    Item::dict([
        ("e", Item::list([Item::Int(code), Item::from(message)])),
        ("t", Item::from(transaction)),
        ("v", Item::from(VERSION)),
        ("y", Item::from("e")),
    ])
    .encode()
}

fn compact(addr: &SocketAddr) -> Vec<u8> {
    let (mut v4, mut v6) = (Vec::new(), Vec::new());
    crate::wire::push_compact(addr, &mut v4, &mut v6);
    if v4.is_empty() { v6 } else { v4 }
}

/// A packet of ours, without what says what we are: for a node that keeps that to
/// itself. That is said right before the last thing a packet says, which is what kind
/// of packet it is, a letter long: so it is taken out of where it is, and the packet is
/// as one that never had it.
pub fn unnamed(mut packet: Vec<u8>) -> Vec<u8> {
    const KIND: usize = b"1:y1:qe".len();
    let named = [b"1:v", VERSION.len().to_string().as_bytes(), b":", VERSION].concat();
    if let Some(from) = packet.len().checked_sub(named.len() + KIND)
        && packet[from..from + named.len()] == named[..]
        && packet[from + named.len()..].starts_with(b"1:y1:")
    {
        packet.drain(from..from + named.len());
    }
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_without_what_we_are_is_the_same_packet_with_that_not_in_it() {
        let asked = question(b"ab", &US, &Query::Ping, true);
        let said = answer(b"ab", &Reply { id: US, ..Reply::default() }, "1.2.3.4:5".parse().unwrap(), false);
        let refused = error(b"ab", PROTOCOL, "no");
        for packet in [asked, said, refused] {
            let read = decode(&packet).unwrap();
            let without = unnamed(packet.clone());
            assert_eq!(without.len() + b"1:v4:".len() + VERSION.len(), packet.len());
            assert!(!without.windows(2).any(|two| two == b"BS"));
            let again = decode(&without).unwrap();
            assert_eq!((&again.transaction, &again.body), (&read.transaction, &read.body));
            assert_eq!(unnamed(without.clone()), without);
        }
    }

    const US: NodeId = *b"abcdefghij0123456789";
    const THEM: NodeId = *b"mnopqrstuvwxyz123456";

    fn asked(packet: &[u8]) -> (NodeId, Query) {
        match decode(packet).unwrap().body {
            Body::Query { id, query, read_only: false } => (id, query),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_messages_of_the_specification() {
        // As BEP 5 writes them out.
        let ping = b"d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe";
        assert_eq!(decode(ping).unwrap().transaction, b"aa");
        assert_eq!(asked(ping), (US, Query::Ping));
        let find = b"d1:ad2:id20:abcdefghij01234567896:target20:mnopqrstuvwxyz123456e1:q9:find_node1:t2:aa1:y1:qe";
        assert_eq!(asked(find), (US, Query::FindNode { target: THEM }));
        let get = b"d1:ad2:id20:abcdefghij01234567899:info_hash20:mnopqrstuvwxyz123456e1:q9:get_peers1:t2:aa1:y1:qe";
        assert_eq!(asked(get), (US, Query::GetPeers { info_hash: THEM }));
        let announce = b"d1:ad2:id20:abcdefghij012345678912:implied_porti1e9:info_hash20:mnopqrstuvwxyz1234564:porti6881e5:token8:aoeusnthe1:q13:announce_peer1:t2:aa1:y1:qe";
        let expected =
            Query::AnnouncePeer { info_hash: THEM, port: 6881, implied_port: true, token: b"aoeusnth".to_vec() };
        assert_eq!(asked(announce), (US, expected));

        let pong = b"d1:rd2:id20:mnopqrstuvwxyz123456e1:t2:aa1:y1:re";
        assert_eq!(decode(pong).unwrap().body, Body::Reply(Reply { id: THEM, ..Reply::default() }));
        let peers = b"d1:rd2:id20:abcdefghij01234567895:token8:aoeusnth6:valuesl6:axje.u6:idhtnmee1:t2:aa1:y1:re";
        let Body::Reply(reply) = decode(peers).unwrap().body else { panic!() };
        assert_eq!(reply.token.as_deref(), Some(&b"aoeusnth"[..]));
        assert_eq!(reply.values, ["97.120.106.101:11893".parse().unwrap(), "105.100.104.116:28269".parse().unwrap()]);
        let failed = b"d1:eli201e23:A Generic Error Ocurrede1:t2:aa1:y1:ee";
        let expected = Body::Error { code: 201, message: "A Generic Error Ocurred".to_owned() };
        assert_eq!(decode(failed).unwrap().body, expected);
    }

    #[test]
    fn what_is_written_is_read_back() {
        let queries = [
            Query::Ping,
            Query::FindNode { target: THEM },
            Query::GetPeers { info_hash: THEM },
            Query::AnnouncePeer { info_hash: THEM, port: 51413, implied_port: false, token: vec![1, 2, 3] },
            Query::Unknown("sample_infohashes".to_owned()),
        ];
        for query in queries {
            let packet = question(b"\x00\x07", &US, &query, false);
            assert_eq!(decode(&packet).unwrap().transaction, [0, 7]);
            assert_eq!(asked(&packet), (US, query));
        }
        let quiet = question(b"x", &US, &Query::Ping, true);
        assert_eq!(decode(&quiet).unwrap().body, Body::Query { id: US, query: Query::Ping, read_only: true });

        let reply = Reply {
            id: THEM,
            nodes: vec![(US, "10.0.0.1:6881".parse().unwrap()), (THEM, "10.0.0.2:1".parse().unwrap())],
            values: vec!["10.1.1.1:7000".parse().unwrap(), "[2001:db8::1]:7001".parse().unwrap()],
            token: Some(b"tok".to_vec()),
        };
        let packet = answer(b"tx", &reply, "203.0.113.5:4000".parse().unwrap(), true);
        assert_eq!(decode(&packet).unwrap(), Packet { transaction: b"tx", body: Body::Reply(reply) });
        // The asker is told where it was seen.
        let seen = bencode::decode(&packet, Limits::MESSAGE).unwrap().root.bytes("ip").unwrap().to_vec();
        assert_eq!(seen, [203, 0, 113, 5, 0x0F, 0xA0]);
        // One that was asked who is near says so, were it nobody; one that was not, does not.
        let nobody = Reply { id: THEM, ..Reply::default() };
        let said = |looked| answer(b"tx", &nobody, "203.0.113.5:4000".parse().unwrap(), looked);
        let has_nodes = |packet: &[u8]| {
            bencode::decode(packet, Limits::MESSAGE).unwrap().root.get("r").unwrap().bytes("nodes").is_some()
        };
        assert!(has_nodes(&said(true)) && !has_nodes(&said(false)));
        let packet = error(b"tx", METHOD_UNKNOWN, "no such question");
        let expected = Body::Error { code: 204, message: "no such question".to_owned() };
        assert_eq!(decode(&packet).unwrap(), Packet { transaction: b"tx", body: expected });
    }

    #[test]
    fn what_is_not_a_message_and_what_is_too_much_of_one() {
        for nothing in [&b""[..], b"hello", b"i5e", b"le", b"de", b"d1:t2:aae", b"d1:t2:aa1:y1:xe"] {
            assert!(decode(nothing).is_err(), "{:?}", String::from_utf8_lossy(nothing));
        }
        // A question with no id, with an id of the wrong length, with no target.
        assert_eq!(decode(b"d1:ade1:q4:ping1:t2:aa1:y1:qe"), Err(Error::Missing("id")));
        assert_eq!(decode(b"d1:ad2:id3:abce1:q4:ping1:t2:aa1:y1:qe"), Err(Error::Missing("id")));
        let no_target = b"d1:ad2:id20:abcdefghij0123456789e1:q9:find_node1:t2:aa1:y1:qe";
        assert_eq!(decode(no_target), Err(Error::Missing("target")));
        // A transaction's name too long to say back, and a packet too long to read.
        let long = Item::dict([("t", Item::from(vec![b'x'; 33])), ("y", Item::from("q"))]).encode();
        assert_eq!(decode(&long), Err(Error::Missing("t")));
        assert_eq!(decode(&vec![b'd'; LONGEST_PACKET + 1]), Err(Error::NotAMessage));

        // More nodes and more peers than are taken, and what is no whole node at the end.
        let mut nodes = vec![7u8; 26 * (MOST_NODES + 5) + 11];
        nodes[20..24].copy_from_slice(&[10, 0, 0, 1]);
        let values = Item::list((0..MOST_VALUES + 9).map(|_| Item::from(&[10u8, 0, 0, 2, 0x1A, 0xE1][..])));
        let odd = Item::list([Item::from("short"), Item::Int(5), Item::from(&[10u8, 0, 0, 3, 0, 80][..])]);
        for (values, expected) in [(values, MOST_VALUES), (odd, 1)] {
            let answer = Item::dict([
                ("id", Item::from(&THEM[..])),
                ("nodes", Item::from(nodes.clone())),
                ("token", Item::from(vec![1u8; LONGEST_TOKEN + 1])),
                ("values", values),
            ]);
            let packet = Item::dict([("r", answer), ("t", Item::from("aa")), ("y", Item::from("r"))]).encode();
            if packet.len() > LONGEST_PACKET {
                assert!(decode(&packet).is_err());
                continue;
            }
            let Body::Reply(reply) = decode(&packet).unwrap().body else { panic!() };
            assert_eq!((reply.nodes.len(), reply.values.len(), reply.token), (MOST_NODES, expected, None));
            assert_eq!(reply.nodes[0].1, "10.0.0.1:1799".parse().unwrap());
        }
    }

    #[test]
    fn whatever_a_node_sends() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut chance = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as usize % below.max(1)
        };
        let reply = Reply {
            id: THEM,
            nodes: vec![(US, "10.0.0.1:6881".parse().unwrap()); 8],
            values: vec!["10.1.1.1:7000".parse().unwrap(); 5],
            token: Some(b"token".to_vec()),
        };
        let announce = Query::AnnouncePeer { info_hash: THEM, port: 1, implied_port: true, token: vec![9; 8] };
        let good = [
            question(b"aa", &US, &Query::GetPeers { info_hash: THEM }, false),
            question(b"aa", &US, &announce, true),
            answer(b"aa", &reply, "10.0.0.9:9".parse().unwrap(), false),
            error(b"aa", PROTOCOL, "no"),
        ];
        for round in 0..20_000 {
            let mut packet = good[round % good.len()].clone();
            for _ in 0..1 + chance(4) {
                let at = chance(packet.len());
                match chance(4) {
                    0 => packet[at] = chance(256) as u8,
                    1 => packet.truncate(at),
                    2 => packet.insert(at, b"0123456789:deli"[chance(15)]),
                    _ => packet[at] ^= 1 << chance(8),
                }
                if packet.is_empty() {
                    break;
                }
            }
            // Read or not read; never more of it kept than is let.
            if let Ok(Packet { transaction, body }) = decode(&packet) {
                assert!(transaction.len() <= LONGEST_TRANSACTION);
                if let Body::Reply(reply) = body {
                    assert!(reply.nodes.len() <= MOST_NODES && reply.values.len() <= MOST_VALUES);
                    assert!(reply.token.is_none_or(|token| token.len() <= LONGEST_TOKEN));
                }
            }
        }
    }
}
