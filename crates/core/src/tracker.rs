//! Trackers: what is asked of one and what it answers, over HTTP (BEP 3, 7, 23) and over
//! UDP (BEP 15).
//!
//! Nothing is sent from here. A request is made as the bytes to send, and an answer is
//! read from the bytes that came, which are a stranger's: how many peers are taken from
//! one answer is limited, how often it may tell us to come back is held between a minute
//! and a day, and what it says in words is cut to a line.

use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use crate::{
    bencode,
    ids::PeerId,
    reach::{Reach, Trust, reach},
    wire::{parse_compact_v4, parse_compact_v6},
};

/// Whether a tracker at this address is one to ask, the torrent having said to. A
/// torrent is anybody's to write, and names its trackers: one "at" this machine or a
/// network of somebody's own is a stranger's way to what only this machine can reach.
/// So one anybody can reach is asked; one on this machine, the wire it is on or a
/// network of somebody's own, only where whoever drives this has said so (`local`),
/// or, of this machine, where it is believed about itself; and nowhere, never.
pub fn somewhere_to_ask(ip: IpAddr, local: bool, trust: Trust) -> bool {
    match reach(ip) {
        Reach::World => true,
        Reach::Private | Reach::Link => local,
        Reach::Here => local || trust.this_machine,
        Reach::Nowhere => false,
    }
}

/// What has happened since the tracker was last told anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Event {
    /// Nothing: this is the regular word.
    #[default]
    None,
    /// The last piece wanted has just come. Said once, and not by one that started whole.
    Completed,
    /// This is the first word.
    Started,
    /// This is the last.
    Stopped,
    /// Nothing, by one that has all it wants and not all there is: it gives and takes
    /// no more, and is to be counted with neither those that have it all nor those
    /// still fetching (BEP 21). Said in place of the regular word for as long as it is so.
    Paused,
}

/// What a tracker is told. All of it is the truth: what a tracker counts by is what it
/// lets its peers in by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Announce {
    /// The swarm: a v1 hash, or the first twenty bytes of a v2 one.
    pub swarm: [u8; 20],
    pub peer_id: PeerId,
    /// The port peers reach us at.
    pub port: u16,
    pub uploaded: u64,
    pub downloaded: u64,
    /// Bytes still to come of what is wanted.
    pub left: u64,
    pub event: Event,
    /// How many peers we would like to hear of.
    pub want: u32,
    /// A number that stays ours when our address changes.
    pub key: u32,
}

/// What a tracker answered.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Answer {
    /// How long to leave it alone before the next regular word.
    pub interval: Duration,
    /// How long to leave it alone whatever happens, if it said.
    pub min_interval: Option<Duration>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub peers: Vec<SocketAddr>,
    /// Something it wanted said to the user, the answer being good all the same.
    pub warning: Option<String>,
    /// A word it wants said back to it the next time (HTTP only).
    pub tracker_id: Option<Vec<u8>>,
    /// The address it saw us at, if it said (`external ip`, BEP 24; HTTP only): what
    /// we look like from outside our router.
    pub seen_at: Option<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// It understood and will not: the torrent is not one of its, or we are not let in.
    #[error("the tracker refused: {0}")]
    Refused(String),
    /// What came is no answer of a tracker.
    #[error("not a tracker's answer: {0}")]
    NotAnAnswer(&'static str),
    /// An answer to something else we asked. Not a failure: the one waited for may yet come.
    #[error("an answer to another question")]
    AnotherTransaction,
    /// The web server answered, and not with the tracker's answer.
    #[error("the tracker's server answered {0}")]
    Status(u16),
}

/// The most peers taken from one answer.
pub const MOST_PEERS: usize = 2000;
/// The longest answer over HTTP that is read at all.
pub const LONGEST_ANSWER: usize = 1 << 20;
/// What is waited between words when a tracker does not say.
pub const USUAL_INTERVAL: Duration = Duration::from_secs(30 * 60);

const SHORTEST_INTERVAL: u64 = 60;
const LONGEST_INTERVAL: u64 = 24 * 60 * 60;
const LONGEST_WORDS: usize = 200;

fn interval(seconds: u64) -> Duration {
    Duration::from_secs(seconds.clamp(SHORTEST_INTERVAL, LONGEST_INTERVAL))
}

/// A stranger's words, fit to be shown: one line, not long, nothing that moves the cursor.
fn words(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.chars().filter(|c| !c.is_control()).take(LONGEST_WORDS).collect()
}

fn usable(addr: &SocketAddr) -> bool {
    addr.port() != 0 && !addr.ip().is_unspecified()
}

// ---- Addresses ----

/// A tracker's address over HTTP, taken apart. Only what can be put in a request safely
/// is an address: a name with a space or a line end in it is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpUrl<'a> {
    /// `https`.
    pub secure: bool,
    /// The name or address, an IPv6 one without its brackets.
    pub host: &'a str,
    pub port: u16,
    /// From the first `/` on, what it asks with included. `/` if there was nothing.
    pub path: &'a str,
}

fn host_and_port(authority: &str, usual: u16) -> Option<(&str, u16)> {
    // Somebody's name and password before the host are not ours to send.
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (host, after) = rest.split_once(']')?;
            // After the bracket, a port or nothing: anything else is not an address.
            (host, if after.is_empty() { None } else { Some(after.strip_prefix(':')?) })
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let port = match port {
        Some(port) if !port.is_empty() => port.parse().ok().filter(|port| *port != 0)?,
        Some(_) => return None,
        None => usual,
    };
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '%');
    (!host.is_empty() && host.len() <= 255 && host.chars().all(fits)).then_some((host, port))
}

impl<'a> HttpUrl<'a> {
    pub fn parse(url: &'a str) -> Option<HttpUrl<'a>> {
        let (scheme, rest) = url.split_once("://")?;
        let secure = match scheme {
            _ if scheme.eq_ignore_ascii_case("http") => false,
            _ if scheme.eq_ignore_ascii_case("https") => true,
            _ => return None,
        };
        let rest = rest.split('#').next().unwrap_or(rest);
        let (authority, path) = match rest.find(['/', '?']) {
            Some(at) => rest.split_at(at),
            None => (rest, "/"),
        };
        // Asked with and no path: the path is the root, which cannot be borrowed with it.
        if path.starts_with('?') {
            return None;
        }
        let (host, port) = host_and_port(authority, if secure { 443 } else { 80 })?;
        let printable = path.bytes().all(|byte| byte > b' ' && byte < 0x7f);
        (printable && path.len() <= 4096).then_some(HttpUrl { secure, host, port, path })
    }

    /// What goes in the `Host` line: the name, in brackets if it is an IPv6 address, and
    /// the port if it is not the usual one.
    pub fn host_line(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.to_owned() };
        if self.port == if self.secure { 443 } else { 80 } { host } else { format!("{host}:{}", self.port) }
    }
}

/// The name and port of a tracker spoken to over UDP, from `udp://name:port/announce`.
pub fn udp_host(url: &str) -> Option<(&str, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("udp") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // There is no usual port: one that names none cannot be reached.
    host_and_port(authority, 0).filter(|(_, port)| *port != 0)
}

// ---- Over HTTP ----

fn percent(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.extend(['%', HEX[(byte >> 4) as usize] as char, HEX[(byte & 15) as usize] as char]);
        }
    }
}

/// The request to send a tracker over HTTP, all of it: one that asks for the connection
/// to be closed after the answer, so that the answer is everything that comes.
pub fn http_request(url: &HttpUrl<'_>, announce: &Announce, tracker_id: Option<&[u8]>, agent: &str) -> Vec<u8> {
    let mut query = String::with_capacity(256);
    query.push_str("info_hash=");
    percent(&announce.swarm, &mut query);
    query.push_str("&peer_id=");
    percent(&announce.peer_id.0, &mut query);
    let Announce { port, uploaded, downloaded, left, want, key, .. } = announce;
    query.push_str(&format!("&port={port}&uploaded={uploaded}&downloaded={downloaded}&left={left}"));
    query.push_str(&format!("&compact=1&no_peer_id=1&numwant={want}&key={key:08X}"));
    match announce.event {
        Event::None => {}
        Event::Completed => query.push_str("&event=completed"),
        Event::Started => query.push_str("&event=started"),
        Event::Stopped => query.push_str("&event=stopped"),
        Event::Paused => query.push_str("&event=paused"),
    }
    if let Some(id) = tracker_id {
        query.push_str("&trackerid=");
        percent(id, &mut query);
    }
    // Many a tracker's address has something asked in it already: a passkey.
    let joint = if url.path.contains('?') { '&' } else { '?' };
    // One that does not say what it is says nothing, and not that it is nothing.
    let agent: String = agent.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').collect();
    let agent = if agent.trim().is_empty() { String::new() } else { format!("User-Agent: {agent}\r\n") };
    format!(
        "GET {}{joint}{query} HTTP/1.1\r\nHost: {}\r\n{agent}Accept-Encoding: identity\r\nConnection: close\r\n\r\n",
        url.path,
        url.host_line(),
    )
    .into_bytes()
}

/// What a web server sent back, as far as a tracker's client cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpReply {
    /// The answer, to be read with [`http_answer`].
    Body(Vec<u8>),
    /// The tracker has moved: ask there.
    Moved(String),
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then_some(value.trim())
    })
}

fn unchunked(mut rest: &[u8]) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    loop {
        let end = rest.windows(2).position(|pair| pair == b"\r\n").ok_or(Error::NotAnAnswer("cut short"))?;
        let size = std::str::from_utf8(&rest[..end]).ok().and_then(|line| {
            let digits = line.split(';').next()?.trim();
            usize::from_str_radix(digits, 16).ok()
        });
        let size = size.ok_or(Error::NotAnAnswer("a chunk with no length"))?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Ok(body);
        }
        let chunk = rest.get(..size).ok_or(Error::NotAnAnswer("cut short"))?;
        body.extend_from_slice(chunk);
        rest = rest.get(size + 2..).ok_or(Error::NotAnAnswer("cut short"))?;
    }
}

/// Whether what has come so far is all of a reply, for a reply that says where it ends:
/// there is no need then to wait for the server to hang up. One that does not say ends
/// when the connection does.
pub fn http_whole(bytes: &[u8]) -> bool {
    let Some(end) = bytes.windows(4).position(|four| four == b"\r\n\r\n") else { return false };
    // What is not even text will be refused as it is: nothing more is worth waiting for.
    let Ok(head) = std::str::from_utf8(&bytes[..end]) else { return true };
    let rest = &bytes[end + 4..];
    if header(head, "transfer-encoding").is_some_and(|coding| coding.eq_ignore_ascii_case("chunked")) {
        return unchunked(rest).is_ok();
    }
    header(head, "content-length")
        .and_then(|length| length.parse::<usize>().ok())
        .is_some_and(|length| rest.len() >= length)
}

/// Reads everything a web server sent before it closed the connection.
pub fn http_reply(bytes: &[u8]) -> Result<HttpReply, Error> {
    if bytes.len() > LONGEST_ANSWER {
        return Err(Error::NotAnAnswer("too long"));
    }
    let end = bytes.windows(4).position(|four| four == b"\r\n\r\n").ok_or(Error::NotAnAnswer("no HTTP in it"))?;
    let head = std::str::from_utf8(&bytes[..end]).map_err(|_| Error::NotAnAnswer("no HTTP in it"))?;
    let rest = &bytes[end + 4..];
    let status = head.strip_prefix("HTTP/1.").and_then(|line| line.get(2..5)).and_then(|code| code.parse::<u16>().ok());
    let status = status.ok_or(Error::NotAnAnswer("no HTTP in it"))?;
    match status {
        200 => {}
        301 | 302 | 303 | 307 | 308 => {
            let to = header(head, "location").filter(|to| !to.is_empty() && to.len() <= 4096);
            return to.map(|to| HttpReply::Moved(to.to_owned())).ok_or(Error::Status(status));
        }
        _ => return Err(Error::Status(status)),
    }
    if header(head, "transfer-encoding").is_some_and(|coding| coding.eq_ignore_ascii_case("chunked")) {
        return unchunked(rest).map(HttpReply::Body);
    }
    match header(head, "content-length").map(str::parse::<usize>) {
        Some(Ok(length)) => {
            rest.get(..length).map(|body| HttpReply::Body(body.to_vec())).ok_or(Error::NotAnAnswer("cut short"))
        }
        Some(Err(_)) => Err(Error::NotAnAnswer("a length that is no number")),
        None => Ok(HttpReply::Body(rest.to_vec())),
    }
}

/// How a swarm stands, as its tracker counts it when asked that and nothing else
/// (a "scrape", BEP 48): nobody is told of us for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scrape {
    /// Those that have all of it.
    pub seeders: u32,
    /// Those that have not.
    pub leechers: u32,
    /// How many times it was fetched whole, by the tracker's count.
    pub downloaded: u32,
}

/// Where a tracker over HTTP is asked how a swarm stands, by where it is told of us:
/// the last part of the path with `scrape` where it begins with `announce`, and all
/// else as it is, a passkey with it. Nothing for one whose address is not made so:
/// it has no such place.
pub fn scrape_url(announce: &str) -> Option<String> {
    let path_ends = announce.find(['?', '#']).unwrap_or(announce.len());
    let last = announce[..path_ends].rfind('/')? + 1;
    // After `://` and the name: the path, and not the two strokes before the name.
    let within = announce.find("://")? + 3;
    if last <= within {
        return None;
    }
    let rest = announce[last..].strip_prefix("announce")?;
    Some(format!("{}scrape{rest}", &announce[..last]))
}

/// The request to send a tracker over HTTP to be told how a swarm stands, all of it,
/// as [`http_request`] is: `url` is where that is asked ([`scrape_url`]).
pub fn http_scrape_request(url: &HttpUrl<'_>, swarm: &[u8; 20], agent: &str) -> Vec<u8> {
    let mut query = String::with_capacity(80);
    query.push_str("info_hash=");
    percent(swarm, &mut query);
    let joint = if url.path.contains('?') { '&' } else { '?' };
    let agent: String = agent.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').collect();
    let agent = if agent.trim().is_empty() { String::new() } else { format!("User-Agent: {agent}\r\n") };
    format!(
        "GET {}{joint}{query} HTTP/1.1\r\nHost: {}\r\n{agent}Accept-Encoding: identity\r\nConnection: close\r\n\r\n",
        url.path,
        url.host_line(),
    )
    .into_bytes()
}

/// Reads what a tracker said over HTTP of how a swarm stands. One that knows nothing
/// of the swarm has not answered what was asked.
pub fn http_scraped(body: &[u8], swarm: &[u8; 20]) -> Result<Scrape, Error> {
    let document = bencode::decode(body, bencode::Limits::MESSAGE).map_err(|_| Error::NotAnAnswer("not bencoded"))?;
    let root = &document.root;
    if root.as_dict().is_none() {
        return Err(Error::NotAnAnswer("not a dictionary"));
    }
    if let Some(reason) = root.bytes("failure reason") {
        return Err(Error::Refused(words(reason)));
    }
    let files =
        root.get("files").and_then(|files| files.as_dict()).ok_or(Error::NotAnAnswer("nothing of any swarm"))?;
    let (_, of_it) = files.iter().find(|(key, _)| *key == swarm).ok_or(Error::NotAnAnswer("nothing of this swarm"))?;
    let count = |key: &str| of_it.u64(key).map_or(0, |count| count.min(u64::from(u32::MAX)) as u32);
    Ok(Scrape { seeders: count("complete"), leechers: count("incomplete"), downloaded: count("downloaded") })
}

/// Reads a tracker's answer over HTTP.
pub fn http_answer(body: &[u8]) -> Result<Answer, Error> {
    let document = bencode::decode(body, bencode::Limits::MESSAGE).map_err(|_| Error::NotAnAnswer("not bencoded"))?;
    let root = &document.root;
    if root.as_dict().is_none() {
        return Err(Error::NotAnAnswer("not a dictionary"));
    }
    if let Some(reason) = root.bytes("failure reason") {
        return Err(Error::Refused(words(reason)));
    }
    let count = |key: &str| root.u64(key).map(|count| count.min(u64::from(u32::MAX)) as u32);
    let mut answer = Answer {
        interval: root.u64("interval").map_or(USUAL_INTERVAL, interval),
        min_interval: root.u64("min interval").map(interval),
        seeders: count("complete"),
        leechers: count("incomplete"),
        peers: Vec::new(),
        warning: root.bytes("warning message").map(words).filter(|warning| !warning.is_empty()),
        tracker_id: root.bytes("tracker id").filter(|id| id.len() <= 256).map(<[u8]>::to_vec),
        // As many bytes as an address has, and not written out.
        seen_at: root.bytes("external ip").and_then(|ip| match ip.len() {
            4 => <[u8; 4]>::try_from(ip).ok().map(IpAddr::from),
            16 => <[u8; 16]>::try_from(ip).ok().map(|ip| IpAddr::from(ip).to_canonical()),
            _ => None,
        }),
    };
    let peers = &mut answer.peers;
    match root.get("peers").map(|peers| (peers.as_bytes(), peers.as_list())) {
        Some((Some(compact), _)) => peers.extend(parse_compact_v4(compact).take(MOST_PEERS).map(SocketAddr::V4)),
        // The old way: a dictionary for each, with the address written out.
        Some((_, Some(list))) => {
            let each = |peer: &bencode::Node<'_>| {
                let ip: IpAddr = peer.str("ip")?.parse().ok()?;
                let port = u16::try_from(peer.u64("port")?).ok()?;
                Some(SocketAddr::new(ip, port))
            };
            peers.extend(list.iter().take(MOST_PEERS).filter_map(each));
        }
        _ => {}
    }
    if let Some(compact) = root.bytes("peers6") {
        let room = MOST_PEERS.saturating_sub(peers.len());
        peers.extend(parse_compact_v6(compact).take(room).map(SocketAddr::V6));
    }
    peers.retain(usable);
    Ok(answer)
}

// ---- Over UDP ----

/// The packets of BEP 15. A tracker is first asked for a number to speak under, which it
/// takes for a minute, and then told what an HTTP one is told.
pub mod udp {
    use super::*;

    const MAGIC: u64 = 0x0417_2710_1980;
    const CONNECT: u32 = 0;
    const ANNOUNCE: u32 = 1;
    const SCRAPE: u32 = 2;
    const ERROR: u32 = 3;

    /// How long a number a tracker gave may be spoken under.
    pub const CONNECTION_LASTS: Duration = Duration::from_secs(60);
    /// The longest packet a tracker may answer with that is read whole.
    pub const LONGEST_PACKET: usize = 20 + 18 * MOST_PEERS;

    /// Asks for a number to speak under.
    pub fn connect(transaction: u32) -> [u8; 16] {
        let mut packet = [0; 16];
        packet[..8].copy_from_slice(&MAGIC.to_be_bytes());
        packet[8..12].copy_from_slice(&CONNECT.to_be_bytes());
        packet[12..].copy_from_slice(&transaction.to_be_bytes());
        packet
    }

    /// The action of a packet and what follows its eight bytes of head, if it answers
    /// `transaction`; a refusal read as one.
    fn answer_to(packet: &[u8], transaction: u32, action: u32) -> Result<&[u8], Error> {
        let (head, rest) = packet.split_first_chunk::<8>().ok_or(Error::NotAnAnswer("too short"))?;
        let [a, b, c, d, transaction_bytes @ ..] = *head;
        if u32::from_be_bytes(transaction_bytes) != transaction {
            return Err(Error::AnotherTransaction);
        }
        match u32::from_be_bytes([a, b, c, d]) {
            ERROR => Err(Error::Refused(words(rest))),
            got if got == action => Ok(rest),
            _ => Err(Error::NotAnAnswer("an answer of another kind")),
        }
    }

    /// The number a tracker gave to speak under.
    pub fn connected(packet: &[u8], transaction: u32) -> Result<u64, Error> {
        let rest = answer_to(packet, transaction, CONNECT)?;
        rest.first_chunk::<8>().map(|id| u64::from_be_bytes(*id)).ok_or(Error::NotAnAnswer("too short"))
    }

    /// What a tracker is told, under the number it gave.
    pub fn announce(connection: u64, transaction: u32, announce: &Announce) -> [u8; 98] {
        let mut packet = [0; 98];
        let event: u32 = match announce.event {
            Event::None => 0,
            Event::Completed => 1,
            Event::Started => 2,
            Event::Stopped => 3,
            // No number was ever written down for it: this is the one those that
            // say it over UDP say, and trackers that count by it know.
            Event::Paused => 4,
        };
        packet[..8].copy_from_slice(&connection.to_be_bytes());
        packet[8..12].copy_from_slice(&ANNOUNCE.to_be_bytes());
        packet[12..16].copy_from_slice(&transaction.to_be_bytes());
        packet[16..36].copy_from_slice(&announce.swarm);
        packet[36..56].copy_from_slice(&announce.peer_id.0);
        packet[56..64].copy_from_slice(&announce.downloaded.to_be_bytes());
        packet[64..72].copy_from_slice(&announce.left.to_be_bytes());
        packet[72..80].copy_from_slice(&announce.uploaded.to_be_bytes());
        packet[80..84].copy_from_slice(&event.to_be_bytes());
        // Our address: nothing, for the one the packet comes from.
        packet[88..92].copy_from_slice(&announce.key.to_be_bytes());
        packet[92..96].copy_from_slice(&announce.want.min(i32::MAX as u32).to_be_bytes());
        packet[96..].copy_from_slice(&announce.port.to_be_bytes());
        packet
    }

    /// Asks how a swarm stands, under the number the tracker gave.
    pub fn scrape(connection: u64, transaction: u32, swarm: &[u8; 20]) -> [u8; 36] {
        let mut packet = [0; 36];
        packet[..8].copy_from_slice(&connection.to_be_bytes());
        packet[8..12].copy_from_slice(&SCRAPE.to_be_bytes());
        packet[12..16].copy_from_slice(&transaction.to_be_bytes());
        packet[16..].copy_from_slice(swarm);
        packet
    }

    /// What a tracker said of how the one swarm it was asked of stands.
    pub fn scraped(packet: &[u8], transaction: u32) -> Result<Scrape, Error> {
        let rest = answer_to(packet, transaction, SCRAPE)?;
        let counts = rest.first_chunk::<12>().ok_or(Error::NotAnAnswer("too short"))?;
        let number = |at: usize| u32::from_be_bytes([counts[at], counts[at + 1], counts[at + 2], counts[at + 3]]);
        Ok(Scrape { seeders: number(0), downloaded: number(4), leechers: number(8) })
    }

    /// What a tracker answered. The addresses are of the kind the tracker itself was
    /// reached at: `v6` says it was reached over IPv6.
    pub fn announced(packet: &[u8], transaction: u32, v6: bool) -> Result<Answer, Error> {
        let rest = answer_to(packet, transaction, ANNOUNCE)?;
        let (head, peers) = rest.split_first_chunk::<12>().ok_or(Error::NotAnAnswer("too short"))?;
        let number = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let mut answer = Answer {
            interval: interval(u64::from(number(0))),
            leechers: Some(number(4)),
            seeders: Some(number(8)),
            ..Answer::default()
        };
        if v6 {
            answer.peers.extend(parse_compact_v6(peers).take(MOST_PEERS).map(SocketAddr::V6));
        } else {
            answer.peers.extend(parse_compact_v4(peers).take(MOST_PEERS).map(SocketAddr::V4));
        }
        answer.peers.retain(usable);
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::bencode::Item;

    #[test]
    fn a_tracker_is_asked_how_a_swarm_stands_where_its_address_says_and_its_count_is_read() {
        // The last part of the path, where it begins as it does where we are told of.
        let made = |announce: &str| scrape_url(announce);
        assert_eq!(made("http://tracker.example/announce").as_deref(), Some("http://tracker.example/scrape"));
        assert_eq!(
            made("https://tracker.example:8443/a1b2c3/announce.php?passkey=x/y").as_deref(),
            Some("https://tracker.example:8443/a1b2c3/scrape.php?passkey=x/y")
        );
        assert_eq!(made("http://tracker.example/announce/a1b2c3"), None);
        assert_eq!(made("http://tracker.example/a/b"), None);
        assert_eq!(made("http://tracker.example"), None);
        assert_eq!(made("http://announce.example"), None);
        assert_eq!(made("announce"), None);

        let swarm = told().swarm;
        let url = HttpUrl::parse("http://tracker.example/scrape?passkey=abc").unwrap();
        let request = String::from_utf8(http_scrape_request(&url, &swarm, "BitSpring/0.2")).unwrap();
        assert!(request.starts_with("GET /scrape?passkey=abc&info_hash=%00%0D%1A%274A"), "{request}");
        assert!(request.contains("\r\nHost: tracker.example\r\nUser-Agent: BitSpring/0.2\r\n"), "{request}");
        assert!(!request.contains("peer_id"), "{request}");
        let nameless = String::from_utf8(http_scrape_request(&url, &swarm, "")).unwrap();
        assert!(!nameless.contains("User-Agent"), "{nameless}");

        let counts = Item::dict([
            ("complete", Item::from(5u32)),
            ("downloaded", Item::from(50u32)),
            ("incomplete", Item::from(7u32)),
        ]);
        let other = Item::dict([("complete", Item::from(1u32))]);
        let files = Item::dict([(vec![9; 20], other), (swarm.to_vec(), counts)]);
        let body = Item::dict([("files", files)]).encode();
        assert_eq!(http_scraped(&body, &swarm), Ok(Scrape { seeders: 5, leechers: 7, downloaded: 50 }));
        // One that knows nothing of it, or will not say, has not said how it stands.
        assert!(matches!(http_scraped(&body, &[8; 20]), Err(Error::NotAnAnswer(_))));
        let refused = Item::dict([("failure reason", Item::from("no scraping here"))]).encode();
        assert_eq!(http_scraped(&refused, &swarm), Err(Error::Refused("no scraping here".to_owned())));

        // Over UDP: asked under the number it gave, and three counts said back.
        let packet = udp::scrape(0x0102_0304_0506_0708, 77, &swarm);
        assert_eq!(&packet[..16], &[1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 2, 0, 0, 0, 77]);
        assert_eq!(&packet[16..], &swarm);
        let said = [&[0, 0, 0, 2, 0, 0, 0, 77][..], &[0, 0, 0, 5, 0, 0, 0, 50, 0, 0, 0, 7]].concat();
        assert_eq!(udp::scraped(&said, 77), Ok(Scrape { seeders: 5, leechers: 7, downloaded: 50 }));
        assert_eq!(udp::scraped(&said, 78), Err(Error::AnotherTransaction));
        assert!(matches!(udp::scraped(&said[..12], 77), Err(Error::NotAnAnswer(_))));
    }

    fn told() -> Announce {
        let mut swarm = [0; 20];
        for (at, byte) in swarm.iter_mut().enumerate() {
            *byte = (at as u8) * 13;
        }
        Announce {
            swarm,
            peer_id: PeerId::ours(*b"BS", *b"0200", *b"abcdefghijkl"),
            port: 6881,
            uploaded: 10,
            downloaded: 20,
            left: 30,
            event: Event::Started,
            want: 50,
            key: 0xBEEF,
        }
    }

    fn text(bytes: &[u8]) -> &str {
        std::str::from_utf8(bytes).unwrap()
    }

    #[test]
    fn an_address_is_taken_apart() {
        let url = HttpUrl::parse("http://tracker.example:6969/announce").unwrap();
        assert_eq!(url, HttpUrl { secure: false, host: "tracker.example", port: 6969, path: "/announce" });
        assert_eq!(url.host_line(), "tracker.example:6969");
        let url = HttpUrl::parse("HTTPS://tracker.example/a/b?passkey=1#x").unwrap();
        assert_eq!(url, HttpUrl { secure: true, host: "tracker.example", port: 443, path: "/a/b?passkey=1" });
        assert_eq!(url.host_line(), "tracker.example");
        let url = HttpUrl::parse("http://[2001:db8::1]:8080").unwrap();
        assert_eq!(
            (url.host, url.port, url.path, url.host_line().as_str()),
            ("2001:db8::1", 8080, "/", "[2001:db8::1]:8080")
        );
        assert_eq!(HttpUrl::parse("http://[::1]/x").unwrap().host_line(), "[::1]");

        for not_one in [
            "udp://tracker.example:80/announce",
            "tracker.example/announce",
            "http:///announce",
            "http://tracker.example:0/announce",
            "http://tracker.example:port/announce",
            "http://tracker.example:/announce",
            "http://user:word@tracker.example/announce",
            "http://tracker example/announce",
            "http://tracker.example/an nounce",
            "http://tracker.example/announce\r\nHost: other",
            "http://tracker.example\r\n/announce",
            "http://tracker.example?x=1",
            "http://[::1/announce",
            "http://[::1]junk/announce",
            "http://[::1]8080/announce",
        ] {
            assert_eq!(HttpUrl::parse(not_one), None, "{not_one:?}");
        }
    }

    #[test]
    fn a_tracker_over_udp_has_a_name_and_a_port() {
        assert_eq!(udp_host("udp://tracker.example:1337/announce"), Some(("tracker.example", 1337)));
        assert_eq!(udp_host("UDP://tracker.example:1337"), Some(("tracker.example", 1337)));
        assert_eq!(udp_host("udp://[2001:db8::2]:6969/announce"), Some(("2001:db8::2", 6969)));
        for not_one in ["udp://tracker.example/announce", "http://tracker.example:80/", "udp://:80", "udp://a b:80"] {
            assert_eq!(udp_host(not_one), None, "{not_one:?}");
        }
    }

    #[test]
    fn what_is_asked_over_http() {
        let url = HttpUrl::parse("http://tracker.example:6969/announce").unwrap();
        let request = http_request(&url, &told(), None, "BitSpring/0.2.0");
        let request = text(&request);
        let (line, rest) = request.split_once("\r\n").unwrap();
        assert_eq!(
            line,
            "GET /announce?info_hash=%00%0D%1A%274AN%5Bhu%82%8F%9C%A9%B6%C3%D0%DD%EA%F7\
             &peer_id=-BS0200-abcdefghijkl&port=6881&uploaded=10&downloaded=20&left=30\
             &compact=1&no_peer_id=1&numwant=50&key=0000BEEF&event=started HTTP/1.1"
        );
        assert_eq!(
            rest,
            "Host: tracker.example:6969\r\nUser-Agent: BitSpring/0.2.0\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
        );

        // An address that asks something already is added to, and the regular word has
        // no event; what the tracker wanted said back is said back.
        let url = HttpUrl::parse("http://tracker.example/announce?passkey=abc").unwrap();
        let quiet = Announce { event: Event::None, ..told() };
        let request = http_request(&url, &quiet, Some(b"id 1"), "Bit\r\nSpring");
        let request = text(&request);
        assert!(request.starts_with("GET /announce?passkey=abc&info_hash="), "{request}");
        assert!(request.contains("&key=0000BEEF&trackerid=id%201 HTTP/1.1\r\n"), "{request}");
        assert!(!request.contains("event="));
        assert!(request.contains("User-Agent: BitSpring\r\n"), "a line cannot be added by a name: {request}");
        // One that does not say what it is has no such line at all.
        let request = http_request(&url, &quiet, None, "");
        let request = text(&request);
        assert!(!request.contains("User-Agent") && request.contains("HTTP/1.1\r\nHost: tracker.example\r\nAccept-"));
        for (event, word) in [(Event::Completed, "completed"), (Event::Stopped, "stopped"), (Event::Paused, "paused")] {
            let request = http_request(&url, &Announce { event, ..told() }, None, "x");
            assert!(text(&request).contains(&format!("&event={word} HTTP/1.1")));
        }
    }

    #[test]
    fn what_a_web_server_sent_back() {
        let body = b"d8:intervali1800ee";
        let plain = [b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n".as_slice(), body].concat();
        assert_eq!(http_reply(&plain), Ok(HttpReply::Body(body.to_vec())));
        let counted = [b"HTTP/1.0 200 OK\r\ncontent-length: 18\r\n\r\n".as_slice(), body, b"and more"].concat();
        assert_eq!(http_reply(&counted), Ok(HttpReply::Body(body.to_vec())));
        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nd8:in\r\nd;x=1\r\ntervali1800ee\r\n0\r\n\r\n";
        assert_eq!(http_reply(chunked), Ok(HttpReply::Body(body.to_vec())));

        let moved = b"HTTP/1.1 301 Moved\r\nLocation: https://other.example/announce\r\n\r\n";
        assert_eq!(http_reply(moved), Ok(HttpReply::Moved("https://other.example/announce".to_owned())));
        assert_eq!(http_reply(b"HTTP/1.1 302 Found\r\n\r\n"), Err(Error::Status(302)));
        assert_eq!(http_reply(b"HTTP/1.1 404 Not Found\r\n\r\nno"), Err(Error::Status(404)));
        assert_eq!(http_reply(b"HTTP/1.1 503 Busy\r\nRetry-After: 5\r\n\r\n"), Err(Error::Status(503)));

        let short = b"HTTP/1.1 200 OK\r\nContent-Length: 19\r\n\r\nd8:intervali1800ee";
        assert_eq!(http_reply(short), Err(Error::NotAnAnswer("cut short")));
        assert_eq!(http_reply(&chunked[..chunked.len() - 12]), Err(Error::NotAnAnswer("cut short")));
        assert_eq!(
            http_reply(b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n"),
            Err(Error::NotAnAnswer("a length that is no number"))
        );
        for nothing in
            [b"".as_slice(), b"d8:intervali1800ee", b"HTTP/1.1 200 OK\r\n", b"SSH-2.0\r\n\r\n", b"HTTP/1.1 2\r\n\r\n"]
        {
            assert_eq!(http_reply(nothing), Err(Error::NotAnAnswer("no HTTP in it")), "{:?}", text(nothing));
        }
        assert_eq!(http_reply(&vec![b' '; LONGEST_ANSWER + 1]), Err(Error::NotAnAnswer("too long")));

        // A reply that says where it ends is known to be whole when it is, and not before.
        assert!(http_whole(&counted) && http_whole(chunked));
        assert!(!http_whole(&counted[..counted.len() - 9]) && !http_whole(&chunked[..chunked.len() - 5]));
        assert!(!http_whole(&plain) && !http_whole(b"HTTP/1.1 200 OK\r\nContent-Le"));
    }

    #[test]
    fn what_a_tracker_answers_over_http() {
        let v4 = [10, 0, 0, 1, 0x1A, 0xE1, 10, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0x1A, 0xE1];
        let mut v6 = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7).octets().to_vec();
        v6.extend([0x1A, 0xE2]);
        let answer = Item::dict([
            ("complete", Item::from(5u32)),
            ("incomplete", Item::from(7u32)),
            ("external ip", Item::from(&[203, 0, 113, 7][..])),
            ("interval", Item::from(1800u32)),
            ("min interval", Item::from(5u32)),
            ("peers", Item::from(&v4[..])),
            ("peers6", Item::from(&v6[..])),
            ("tracker id", Item::from("abc")),
            ("warning message", Item::from("slow\ndown")),
        ]);
        let answer = http_answer(&answer.encode()).unwrap();
        assert_eq!(answer.interval, Duration::from_secs(1800));
        // Sooner than a minute is not for a tracker to ask.
        assert_eq!(answer.min_interval, Some(Duration::from_secs(60)));
        assert_eq!((answer.seeders, answer.leechers), (Some(5), Some(7)));
        assert_eq!(answer.warning.as_deref(), Some("slowdown"));
        assert_eq!(answer.tracker_id.as_deref(), Some(b"abc".as_slice()));
        assert_eq!(answer.seen_at, Some(IpAddr::from([203, 0, 113, 7])));
        // A peer with no port, and one with no address, is no peer.
        let expected: [SocketAddr; 2] = ["10.0.0.1:6881".parse().unwrap(), "[2001:db8::7]:6882".parse().unwrap()];
        assert_eq!(answer.peers, expected);

        // The old way, and a tracker that says nothing of when to come back.
        let peer = |ip: &str, port: u32| Item::dict([("ip", Item::from(ip)), ("port", Item::from(port))]);
        let peers = [peer("10.0.0.3", 6881), peer("tracker.example", 1), peer("2001:db8::8", 70000), peer("::1", 9)];
        let answer = http_answer(&Item::dict([("peers", Item::list(peers))]).encode()).unwrap();
        assert_eq!(answer.interval, USUAL_INTERVAL);
        let expected: [SocketAddr; 2] = ["10.0.0.3:6881".parse().unwrap(), "[::1]:9".parse().unwrap()];
        assert_eq!(answer.peers, expected);
        // Where it saw us is so many bytes, or sixteen; written out, it is not read.
        let seen = |ip: &[u8]| http_answer(&Item::dict([("external ip", Item::from(ip))]).encode()).unwrap().seen_at;
        assert_eq!(seen(&Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7).octets()), "2001:db8::7".parse().ok());
        assert_eq!(seen(&Ipv4Addr::new(203, 0, 113, 7).to_ipv6_mapped().octets()), "203.0.113.7".parse().ok());
        assert_eq!((seen(b"203.0.113.7"), seen(b""), answer.seen_at), (None, None, None));

        let refused = Item::dict([("failure reason", Item::from("unregistered\r\ntorrent"))]).encode();
        assert_eq!(http_answer(&refused), Err(Error::Refused("unregisteredtorrent".to_owned())));
        assert_eq!(http_answer(b"<html>"), Err(Error::NotAnAnswer("not bencoded")));
        assert_eq!(http_answer(b"le"), Err(Error::NotAnAnswer("not a dictionary")));
        assert_eq!(http_answer(b"de").unwrap().peers, []);
    }

    #[test]
    fn no_more_peers_are_taken_than_a_swarm_could_use() {
        let many: Vec<u8> =
            (0..MOST_PEERS as u32 + 500).flat_map(|n| [10, (n >> 8) as u8, n as u8, 1, 0x1A, 0xE1]).collect();
        let answer = http_answer(&Item::dict([("peers", Item::from(many.clone()))]).encode()).unwrap();
        assert_eq!(answer.peers.len(), MOST_PEERS);
        let mut packet = vec![0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 7, 8, 0, 0, 0, 1, 0, 0, 0, 2];
        packet.extend(many);
        assert_eq!(udp::announced(&packet, 9, false).unwrap().peers.len(), MOST_PEERS);
    }

    #[test]
    fn what_is_said_over_udp() {
        assert_eq!(udp::connect(0x0102_0304), [0, 0, 4, 0x17, 0x27, 0x10, 0x19, 0x80, 0, 0, 0, 0, 1, 2, 3, 4]);
        let mut reply = vec![0, 0, 0, 0, 1, 2, 3, 4];
        reply.extend(0xAABB_CCDD_0011_2233u64.to_be_bytes());
        assert_eq!(udp::connected(&reply, 0x0102_0304), Ok(0xAABB_CCDD_0011_2233));
        assert_eq!(udp::connected(&reply, 5), Err(Error::AnotherTransaction));
        assert_eq!(udp::connected(&reply[..12], 0x0102_0304), Err(Error::NotAnAnswer("too short")));
        assert_eq!(udp::connected(&reply[..7], 0x0102_0304), Err(Error::NotAnAnswer("too short")));

        let packet = udp::announce(0xAABB_CCDD_0011_2233, 77, &told());
        assert_eq!(packet[..8], 0xAABB_CCDD_0011_2233u64.to_be_bytes());
        assert_eq!(packet[8..16], [0, 0, 0, 1, 0, 0, 0, 77]);
        assert_eq!(packet[16..36], told().swarm);
        assert_eq!(&packet[36..56], b"-BS0200-abcdefghijkl");
        // Downloaded, left, uploaded: not the order HTTP has them in.
        assert_eq!(packet[56..80], [0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0, 30, 0, 0, 0, 0, 0, 0, 0, 10]);
        assert_eq!(packet[80..84], [0, 0, 0, 2], "started is 2 here");
        let paused = udp::announce(0xAABB_CCDD_0011_2233, 77, &Announce { event: Event::Paused, ..told() });
        assert_eq!(paused[80..84], [0, 0, 0, 4], "and having all that is wanted of it, 4");
        assert_eq!(packet[84..88], [0; 4], "the address the packet comes from");
        assert_eq!(packet[88..], [0, 0, 0xBE, 0xEF, 0, 0, 0, 50, 0x1A, 0xE1]);
    }

    #[test]
    fn what_a_tracker_answers_over_udp() {
        let mut packet = vec![0, 0, 0, 1, 0, 0, 0, 77];
        packet.extend([0, 0, 7, 8, 0, 0, 0, 3, 0, 0, 0, 4]);
        packet.extend([10, 0, 0, 1, 0x1A, 0xE1, 10, 0, 0, 2, 0, 0, 10, 0]);
        let answer = udp::announced(&packet, 77, false).unwrap();
        assert_eq!(answer.interval, Duration::from_secs(1800));
        assert_eq!((answer.leechers, answer.seeders), (Some(3), Some(4)));
        assert_eq!(answer.peers, [SocketAddr::from((Ipv4Addr::new(10, 0, 0, 1), 6881))]);
        assert_eq!(udp::announced(&packet, 78, false), Err(Error::AnotherTransaction));
        assert_eq!(udp::announced(&packet[..19], 77, false), Err(Error::NotAnAnswer("too short")));
        // The same bytes from a tracker reached over IPv6 are other addresses: none whole here.
        assert_eq!(udp::announced(&packet, 77, true).unwrap().peers, []);

        let refused = [&[0, 0, 0, 3, 0, 0, 0, 77][..], b"not\x07 yours"].concat();
        assert_eq!(udp::announced(&refused, 77, false), Err(Error::Refused("not yours".to_owned())));
        assert_eq!(udp::connected(&refused, 77), Err(Error::Refused("not yours".to_owned())));
        // An answer to a connect where an announce was asked.
        let other = [0, 0, 0, 0, 0, 0, 0, 77, 1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(udp::announced(&other, 77, false), Err(Error::NotAnAnswer("an answer of another kind")));
    }

    #[test]
    fn whatever_a_tracker_sends() {
        // Answers that are right, with bytes changed, cut and added at every place: read
        // or refused, and never more peers than the limit.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let body =
            Item::dict([("interval", Item::from(1800u32)), ("peers", Item::from(&[10u8, 0, 0, 1, 0x1A, 0xE1][..]))])
                .encode();
        let http = [b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1e\r\n".as_slice(), &body, b"\r\n0\r\n\r\n"]
            .concat();
        let mut udp_packet = vec![0, 0, 0, 1, 0, 0, 0, 77, 0, 0, 7, 8, 0, 0, 0, 3, 0, 0, 0, 4];
        udp_packet.extend([10, 0, 0, 1, 0x1A, 0xE1]);
        for round in 0..20_000 {
            for good in [&body, &http, &udp_packet] {
                let mut bytes = good.clone();
                for _ in 0..=next() % 3 {
                    let at = (next() % bytes.len() as u64) as usize;
                    match next() % 4 {
                        0 => bytes[at] = next() as u8,
                        1 => bytes.truncate(at),
                        2 => bytes.insert(at, next() as u8),
                        _ => bytes[at] ^= 1 << (next() % 8),
                    }
                    if bytes.is_empty() {
                        break;
                    }
                }
                let peers = match round % 3 {
                    0 => http_answer(&bytes).map(|answer| answer.peers.len()).unwrap_or(0),
                    1 => match http_reply(&bytes) {
                        Ok(HttpReply::Body(body)) => http_answer(&body).map(|answer| answer.peers.len()).unwrap_or(0),
                        _ => 0,
                    },
                    _ => {
                        let _ = udp::connected(&bytes, 77);
                        udp::announced(&bytes, 77, next() % 2 == 0).map(|answer| answer.peers.len()).unwrap_or(0)
                    }
                };
                assert!(peers <= MOST_PEERS);
            }
        }
    }
}
