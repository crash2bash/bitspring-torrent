//! Local Service Discovery (BEP 14): who on this network has a torrent, asked of the
//! network itself. Each client says now and then, to an address all of them listen at,
//! which torrents it has and at which port; whoever hears and has one of them goes there.
//!
//! ```text
//! BT-SEARCH * HTTP/1.1\r\n
//! Host: 239.192.152.143:6771\r\n
//! Port: 6881\r\n
//! Infohash: 0123456789abcdef0123456789abcdef01234567\r\n
//! cookie: 3f9a0c21\r\n
//! \r\n
//! \r\n
//! ```
//!
//! Nothing is sent or listened for here: [`Local`] is told the time and what came, and
//! says what to send and who was found. What comes is the word of whoever is on the
//! network: it is believed about where it came from and nowhere else, for the torrents
//! that are here and no others, and no faster than so many packets a second.

use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use crate::{
    ids,
    reach::{Reach, Trust, reach},
    time::Time,
};

/// Where everybody listens, over IPv4.
pub const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 192, 152, 143), 6771);
/// The longest packet that is read, and no packet of ours is longer.
pub const LONGEST_PACKET: usize = 1400;
/// The most torrents one packet names, of ours and of what is read of another's.
const MOST_IN_ONE: usize = 20;
/// How often a torrent is said to be here, and how far apart two packets are at least:
/// a network with many clients on it is not to be filled with this.
const EVERY: Duration = Duration::from_secs(5 * 60);
const APART: Duration = Duration::from_secs(60);
/// The packets heard in a second, and at once.
const HEARD_A_SECOND: u64 = 10;
const HEARD_AT_ONCE: u64 = 20;
/// One packet, in what the allowance is counted in: a millionth of one for each
/// microsecond, at one packet a second.
const WHOLE: u64 = 1_000_000;

/// What one says: the port it is come to at, and the torrents it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said<'a> {
    pub port: u16,
    pub hashes: Vec<[u8; 20]>,
    /// What it put in to know its own packets by.
    pub cookie: Option<&'a str>,
}

/// A packet saying that the torrents are here, at the port. No more than fit are named.
pub fn say(group: SocketAddrV4, port: u16, hashes: &[[u8; 20]], cookie: &str) -> Vec<u8> {
    let mut packet = format!("BT-SEARCH * HTTP/1.1\r\nHost: {group}\r\nPort: {port}\r\n");
    for hash in hashes.iter().take(MOST_IN_ONE) {
        packet.push_str(&format!("Infohash: {}\r\n", ids::to_hex(hash)));
    }
    packet.push_str(&format!("cookie: {cookie}\r\n\r\n\r\n"));
    packet.into_bytes()
}

/// Reads a packet, if it is one of these.
pub fn hear(packet: &[u8]) -> Option<Said<'_>> {
    if packet.len() > LONGEST_PACKET {
        return None;
    }
    let text = std::str::from_utf8(packet).ok()?;
    let mut lines = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
    if lines.next()? != "BT-SEARCH * HTTP/1.1" {
        return None;
    }
    let (mut port, mut hashes, mut cookie) = (None, Vec::new(), None);
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        if name.eq_ignore_ascii_case("port") {
            port = value.parse::<u16>().ok().filter(|port| *port != 0);
        } else if name.eq_ignore_ascii_case("infohash") {
            if let Some(hash) = ids::from_hex::<20>(value).filter(|_| hashes.len() < MOST_IN_ONE) {
                hashes.push(hash);
            }
        } else if name.eq_ignore_ascii_case("cookie") {
            cookie = Some(value);
        }
    }
    Some(Said { port: port?, hashes, cookie })
}

/// What a client says to its network and makes of what it hears there.
#[derive(Debug)]
pub struct Local {
    trust: Trust,
    group: SocketAddrV4,
    port: u16,
    cookie: String,
    /// The torrents that are here, and when each is next said to be: never, for one that
    /// is only listened for.
    torrents: BTreeMap<[u8; 20], Option<Time>>,
    sent: Option<Time>,
    /// What may still be heard for now, in millionths of a packet: time is counted as
    /// finely as it is told, or packets a moment apart would each add nothing.
    allowance: u64,
    allowed: Time,
}

impl Local {
    /// `port` is where peers come to us; `cookie` is anything nobody else would put in
    /// their packets, by which ours are known when they come back to us.
    pub fn new(trust: Trust, group: SocketAddrV4, port: u16, cookie: String, now: Time) -> Local {
        let cookie = cookie.chars().filter(char::is_ascii_alphanumeric).take(32).collect();
        let torrents = BTreeMap::new();
        Local { trust, group, port, cookie, torrents, sent: None, allowance: HEARD_AT_ONCE * WHOLE, allowed: now }
    }

    /// A torrent is here. With `said`, the network is told so, soon and then now and
    /// again; without, it is only listened for, and nothing is said of it.
    pub fn add(&mut self, info_hash: [u8; 20], said: bool, now: Time) {
        let when = self.torrents.entry(info_hash).or_default();
        *when = match (said, *when) {
            (false, _) => None,
            (true, None) => Some(now),
            (true, already) => already,
        };
    }

    pub fn remove(&mut self, info_hash: &[u8; 20]) {
        self.torrents.remove(info_hash);
    }

    /// Time has passed: a packet to send to everybody, if it is time for one. Those
    /// that have waited longest to be said are in it.
    pub fn tick(&mut self, now: Time) -> Option<Vec<u8>> {
        if self.sent.is_some_and(|sent| now.since(sent) < APART) {
            return None;
        }
        let mut due: Vec<(Time, [u8; 20])> = self
            .torrents
            .iter()
            .filter_map(|(hash, when)| when.filter(|when| *when <= now).map(|when| (when, *hash)))
            .collect();
        if due.is_empty() {
            return None;
        }
        due.sort_unstable();
        due.truncate(MOST_IN_ONE);
        let hashes: Vec<[u8; 20]> = due.into_iter().map(|(_, hash)| hash).collect();
        for hash in &hashes {
            self.torrents.insert(*hash, Some(Time::from_micros(now.micros() + EVERY.as_micros() as u64)));
        }
        self.sent = Some(now);
        Some(say(self.group, self.port, &hashes, &self.cookie))
    }

    /// A packet came, from there. Who it says has a torrent of ours, and where: itself,
    /// at the port it names, if that is somewhere to go on its word.
    pub fn packet(&mut self, from: SocketAddr, bytes: &[u8], now: Time) -> Vec<([u8; 20], SocketAddr)> {
        let passed = now.since(self.allowed).as_micros() as u64;
        self.allowance =
            (self.allowance.saturating_add(passed.saturating_mul(HEARD_A_SECOND))).min(HEARD_AT_ONCE * WHOLE);
        self.allowed = now;
        if self.allowance < WHOLE {
            return Vec::new();
        }
        self.allowance -= WHOLE;
        let Some(said) = hear(bytes) else { return Vec::new() };
        if said.cookie == Some(self.cookie.as_str()) {
            return Vec::new();
        }
        // What is said to a network comes from that network. The socket it comes to is
        // anybody's to send to, though: one far off that says it has a torrent would be
        // gone to, and would know by that which torrents are here. So nothing is taken
        // from an address that is anybody's to reach, as nothing sent to everybody on a
        // network of somebody's own could have come from one.
        let peer = SocketAddr::new(from.ip(), said.port);
        if reach(from.ip()) == Reach::World || !self.trust.worth_going(peer, Some(from.ip())) {
            return Vec::new();
        }
        let mut found: Vec<([u8; 20], SocketAddr)> =
            said.hashes.iter().filter(|hash| self.torrents.contains_key(*hash)).map(|hash| (*hash, peer)).collect();
        found.sort_unstable();
        found.dedup();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Time {
        Time::from_micros(millis * 1000)
    }

    fn local(port: u16, cookie: &str) -> Local {
        Local::new(Trust::default(), GROUP, port, cookie.to_owned(), at(0))
    }

    #[test]
    fn what_is_said_is_read_and_what_is_not_this_is_not() {
        let hashes = [[0x01; 20], [0xAB; 20]];
        let packet = say(GROUP, 6881, &hashes, "c00kie");
        let expected = "BT-SEARCH * HTTP/1.1\r\nHost: 239.192.152.143:6771\r\nPort: 6881\r\n\
                        Infohash: 0101010101010101010101010101010101010101\r\n\
                        Infohash: abababababababababababababababababababab\r\ncookie: c00kie\r\n\r\n\r\n";
        assert_eq!(std::str::from_utf8(&packet).unwrap(), expected);
        assert_eq!(hear(&packet), Some(Said { port: 6881, hashes: hashes.to_vec(), cookie: Some("c00kie") }));
        // As others write it: names in whatever case, no cookie, lines ended either way,
        // capitals in the hash, and things we do not know of.
        let theirs = b"BT-SEARCH * HTTP/1.1\nHOST: 239.192.152.143:6771\nport:51413\nX-New: 1\n\
                       infohash: ABABABABABABABABABABABABABABABABABABABAB\n\n\n";
        assert_eq!(hear(theirs), Some(Said { port: 51413, hashes: vec![[0xAB; 20]], cookie: None }));
        // No more torrents than fit are named, or read.
        let many: Vec<[u8; 20]> = (0..100u8).map(|which| [which; 20]).collect();
        let packet = say(GROUP, 1, &many, "x");
        assert!(packet.len() <= LONGEST_PACKET);
        assert_eq!(hear(&packet).unwrap().hashes, many[..MOST_IN_ONE]);
        let mut long = b"BT-SEARCH * HTTP/1.1\r\nPort: 7\r\n".to_vec();
        for which in 0..26u8 {
            long.extend_from_slice(format!("Infohash: {}\r\n", ids::to_hex(&[which; 20])).as_bytes());
        }
        assert_eq!(hear(&long).unwrap().hashes.len(), MOST_IN_ONE);

        for not_this in [
            &b""[..],
            b"GET / HTTP/1.1\r\nPort: 1\r\n\r\n",
            b"BT-SEARCH * HTTP/1.1\r\nInfohash: 0101010101010101010101010101010101010101\r\n\r\n",
            b"BT-SEARCH * HTTP/1.1\r\nPort: 0\r\n\r\n",
            b"BT-SEARCH * HTTP/1.1\r\nPort: 65536\r\n\r\n",
            b"BT-SEARCH * HTTP/1.1\r\nPort: -1\r\n\r\n",
            b"BT-SEARCH * HTTP/1.1\r\n\r\nPort: 6881\r\n",
            b"BT-SEARCH * HTTP/1.1\r\nPort: 6881\xFF\r\n\r\n",
        ] {
            assert_eq!(hear(not_this), None, "{:?}", String::from_utf8_lossy(not_this));
        }
        // A hash that is none is passed over, and the rest is read.
        let odd = b"BT-SEARCH * HTTP/1.1\r\nPort: 9\r\nInfohash: zz\r\nInfohash: 0101\r\n\r\n";
        assert_eq!(hear(odd), Some(Said { port: 9, hashes: vec![], cookie: None }));
        assert_eq!(hear(&vec![b'a'; LONGEST_PACKET + 1]), None);

        // Whatever comes, there is an answer to what it is.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let packet = say(GROUP, 6881, &hashes, "c00kie");
        for _ in 0..20_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut spoilt = packet.clone();
            let at = (state >> 20) as usize % spoilt.len();
            match state % 3 {
                0 => spoilt[at] = (state >> 8) as u8,
                1 => spoilt.truncate(at),
                _ => spoilt.insert(at, (state >> 8) as u8),
            }
            let _ = hear(&spoilt);
        }
    }

    #[test]
    fn torrents_are_said_now_and_again_and_no_oftener_than_so() {
        let mut local = local(6881, "ours");
        assert_eq!(local.tick(at(0)), None, "with nothing to say, nothing is said");
        local.add([1; 20], true, at(0));
        // One that is only listened for is never said.
        local.add([9; 20], false, at(0));
        let said = local.tick(at(10)).unwrap();
        assert_eq!(hear(&said), Some(Said { port: 6881, hashes: vec![[1; 20]], cookie: Some("ours") }));
        assert_eq!(local.tick(at(20)), None);
        // Another comes a moment later: it waits until a packet may be sent again.
        local.add([2; 20], true, at(1000));
        local.add([2; 20], true, at(1500));
        assert_eq!(local.tick(at(59_000)), None);
        assert_eq!(hear(&local.tick(at(60_010)).unwrap()).unwrap().hashes, [[2; 20]]);
        // Each is said again five minutes after it was, and not before.
        assert_eq!(local.tick(at(299_000)), None);
        assert_eq!(hear(&local.tick(at(300_010)).unwrap()).unwrap().hashes, [[1; 20]]);
        assert_eq!(hear(&local.tick(at(360_010)).unwrap()).unwrap().hashes, [[2; 20]]);
        // One that is to be said after all, is; one that is gone, is not.
        local.add([9; 20], true, at(400_000));
        local.remove(&[1; 20]);
        assert_eq!(hear(&local.tick(at(420_010)).unwrap()).unwrap().hashes, [[9; 20]]);
        local.add([9; 20], false, at(430_000));
        assert_eq!(local.tick(at(900_000)).map(|packet| hear(&packet).unwrap().hashes), Some(vec![[2; 20]]));

        // More than fit in a packet take their turns, the longest waiting first.
        let mut local = local_with(40);
        let first = hear(&local.tick(at(1)).unwrap()).unwrap().hashes;
        let second = hear(&local.tick(at(60_001)).unwrap()).unwrap().hashes;
        assert_eq!((first.len(), second.len()), (MOST_IN_ONE, MOST_IN_ONE));
        assert!(first.iter().all(|hash| !second.contains(hash)));
        assert_eq!(local.tick(at(120_001)), None);
    }

    fn local_with(torrents: u8) -> Local {
        let mut local = local(6881, "ours");
        for which in 0..torrents {
            local.add([which; 20], true, at(0));
        }
        local
    }

    #[test]
    fn what_is_heard_is_believed_of_where_it_came_from_and_for_what_is_here() {
        let mut local = local_with(3);
        local.add([7; 20], false, at(0));
        let neighbour: SocketAddr = "192.168.1.20:6771".parse().unwrap();
        let theirs = say(GROUP, 51413, &[[1; 20], [7; 20], [8; 20], [1; 20]], "theirs");
        // The torrents that are here, said or only listened for; at the address the
        // packet came from, whatever port it came from, at the port it names.
        let there: SocketAddr = "192.168.1.20:51413".parse().unwrap();
        assert_eq!(local.packet(neighbour, &theirs, at(1)), [([1; 20], there), ([7; 20], there)]);
        // Our own, come back to us: nothing.
        let ours = say(GROUP, 6881, &[[1; 20]], "ours");
        assert_eq!(local.packet(neighbour, &ours, at(2)), []);
        // From somewhere there is no going on anybody's word: this machine, the wire
        // itself, a port only the system's own programs have. And from far off, where
        // nothing said to this network comes from: one there that asks is asking which
        // torrents are here.
        for from in ["127.0.0.1:6771", "169.254.3.4:6771", "[fe80::1]:6771", "8.8.8.8:6771", "[2001:4860::1]:6771"] {
            assert_eq!(local.packet(from.parse().unwrap(), &theirs, at(3)), [], "{from}");
        }
        assert_eq!(local.packet(neighbour, &say(GROUP, 80, &[[1; 20]], "theirs"), at(4)), []);
        // Unless this machine is believed about itself, as when everything is tried on one.
        let trusting = Trust { this_machine: true };
        let mut here = Local::new(trusting, GROUP, 6881, "ours".to_owned(), at(0));
        here.add([1; 20], true, at(0));
        let found = here.packet("127.0.0.1:6771".parse().unwrap(), &theirs, at(1));
        assert_eq!(found, [([1; 20], "127.0.0.1:51413".parse().unwrap())]);

        // And no more than so many packets are heard at once, and then so many a second.
        let mut heard = 0;
        for _ in 0..1000 {
            heard += local.packet(neighbour, &theirs, at(5)).len() / 2;
        }
        assert!(heard as u64 <= HEARD_AT_ONCE, "{heard}");
        let mut more = 0;
        for _ in 0..1000 {
            more += local.packet(neighbour, &theirs, at(1005)).len() / 2;
        }
        assert_eq!(more as u64, HEARD_A_SECOND);
        // Packets that come thick, each a moment after the last, are heard at the same
        // rate: the moments between them add up. (Three seconds of them, from when
        // nothing more could be heard.)
        let (mut thick, from) = (0, 1_005_000);
        for moment in 0..10_000u64 {
            thick += local.packet(neighbour, &theirs, Time::from_micros(from + moment * 300)).len() / 2;
        }
        assert_eq!(thick as u64, 3 * HEARD_A_SECOND);
    }
}
