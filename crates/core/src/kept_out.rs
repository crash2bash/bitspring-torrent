//! Those kept out: addresses nobody is gone to at, and nobody is taken from.
//!
//! A person keeps addresses out by naming them, one at a time (a peer that is not
//! wanted), or by a list somebody else keeps of those not to have to do with: such
//! lists are files of ranges of addresses, a quarter of a million lines of them and
//! more, in one of a few ways of writing a line that grew up with the clients that
//! read them. All of them are read here, each line by itself, as whichever it is:
//!
//! - `Some name:1.2.3.4-1.2.3.255`, as PeerGuardian wrote them (`.p2p`);
//! - `001.002.003.004 - 001.002.003.255 , 000 , Some name`, as eMule did (`.dat`),
//!   the number in the middle being how far those are let in: up to 127 not at all,
//!   and above that as anybody, so that such a line keeps nobody out;
//! - a range by itself, an address by itself, or a network as `1.2.3.0/24`.
//!
//! Addresses of IPv6 are read in each of them. A line that begins with `#` or `//`
//! says nothing, and one that is none of these is counted, for whoever gave the list
//! to be told that it was not all read.
//!
//! What is kept is the ranges in order, none touching another: whether an address is
//! in one is asked for every peer heard of, and is a search among them.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A range of addresses, both ends in it: of one kind of address.
pub type Range = (IpAddr, IpAddr);

/// The addresses kept out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptOut {
    /// Each from its first to its last, in order, with at least one address that is
    /// not kept out between one and the next.
    older: Vec<(u32, u32)>,
    newer: Vec<(u128, u128)>,
}

impl KeptOut {
    /// These ranges, and nothing else. One whose ends are of two kinds of address, or
    /// the wrong way round, is no range and keeps nobody out.
    pub fn of(ranges: impl IntoIterator<Item = Range>) -> KeptOut {
        let (mut older, mut newer) = (Vec::new(), Vec::new());
        for range in ranges {
            match (canonical(range.0), canonical(range.1)) {
                (IpAddr::V4(first), IpAddr::V4(last)) if first <= last => older.push((first.to_bits(), last.to_bits())),
                (IpAddr::V6(first), IpAddr::V6(last)) if first <= last => newer.push((first.to_bits(), last.to_bits())),
                _ => {}
            }
        }
        KeptOut { older: joined(older), newer: joined(newer) }
    }

    /// Whether nobody is taken from this address or gone to at it. An address of the
    /// older kind written as one of the newer is the older one it is.
    pub fn has(&self, ip: IpAddr) -> bool {
        match canonical(ip) {
            IpAddr::V4(ip) => within(&self.older, ip.to_bits()),
            IpAddr::V6(ip) => within(&self.newer, ip.to_bits()),
        }
    }

    /// How many ranges there are, those that touched being one.
    pub fn ranges(&self) -> usize {
        self.older.len() + self.newer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges() == 0
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// Ranges in order, those that overlap or follow straight on one another made one.
fn joined<T: Ord + Copy + Next>(mut ranges: Vec<(T, T)>) -> Vec<(T, T)> {
    ranges.sort_unstable();
    let mut joined: Vec<(T, T)> = Vec::with_capacity(ranges.len());
    for (first, last) in ranges {
        match joined.last_mut() {
            Some((_, before)) if before.next().is_none_or(|next| first <= next) => *before = (*before).max(last),
            _ => joined.push((first, last)),
        }
    }
    joined.shrink_to_fit();
    joined
}

/// The address after one, if there is one.
trait Next: Sized {
    fn next(&self) -> Option<Self>;
}

impl Next for u32 {
    fn next(&self) -> Option<u32> {
        self.checked_add(1)
    }
}

impl Next for u128 {
    fn next(&self) -> Option<u128> {
        self.checked_add(1)
    }
}

fn within<T: Ord + Copy>(ranges: &[(T, T)], ip: T) -> bool {
    // The last range that begins at or before it is the only one it can be in.
    let after = ranges.partition_point(|(first, _)| *first <= ip);
    after.checked_sub(1).is_some_and(|at| ip <= ranges[at].1)
}

/// What a list came to: the ranges it names, and how many of its lines were neither
/// one of those nor a line that says nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Read {
    pub ranges: Vec<Range>,
    pub not_read: usize,
}

/// Reads a list of those to keep out, in any of the ways such lists are written.
/// What is not text is read as far as it is: a name in a list may be in any writing
/// of its time, and it is the addresses that are wanted.
pub fn read(list: &[u8]) -> Read {
    let mut read = Read::default();
    for line in list.split(|byte| matches!(byte, b'\n' | b'\r')) {
        match line_of(&String::from_utf8_lossy(line)) {
            Line::Range(range) => read.ranges.push(range),
            Line::Nothing => {}
            Line::NotRead => read.not_read += 1,
        }
    }
    read
}

enum Line {
    Range(Range),
    /// A line that says nothing, or lets in those it names.
    Nothing,
    NotRead,
}

/// How far those of a line are let in, at the most, for the line to keep them out.
const KEPT_OUT_UP_TO: u32 = 127;

fn line_of(line: &str) -> Line {
    let line = line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
        return Line::Nothing;
    }
    // A range, an address or a network by itself; or one of those with how far they
    // are let in and a name after it, each after a comma.
    let mut parts = line.splitn(3, ',');
    let first = parts.next().unwrap_or(line);
    if let Some(found) = range(first) {
        return match parts.next().map(|level| level.trim().parse::<u32>()) {
            Some(Ok(level)) if level > KEPT_OUT_UP_TO => Line::Nothing,
            _ => Line::Range(found),
        };
    }
    // Addresses that make no range, their ends being the wrong way round or of two
    // kinds, are that and nothing else: not a name with a range after it, which the
    // end of an address of the newer kind and what follows could be taken for.
    if of_addresses(first) {
        return Line::NotRead;
    }
    // A name, and a range after it: after the first colon that has addresses after
    // it, a name being free to have colons in it and an address of the newer kind
    // made of them. Whether they make a range is asked of those and of no later
    // part of them. A range is no longer than two addresses are: what is further than
    // that from the end of the line is not looked at, or a long line of colons would
    // be gone through once for each of them.
    let near = |length: &usize| *length <= LONGEST_RANGE;
    let colons = line.match_indices(':').map(|(at, _)| &line[at + 1..]).skip_while(|rest| !near(&rest.len()));
    let written = |rest: &&str| of_addresses(rest) || address(rest).is_some();
    let after_a_name = colons.take(COLONS_TRIED).find(written).and_then(range);
    after_a_name.map_or(Line::NotRead, Line::Range)
}

/// How long a range is at the most, as text: two addresses of the newer kind, each
/// written at its longest, with what is between and around them.
const LONGEST_RANGE: usize = 128;
/// After how many colons of a line, at the most, a range is looked for.
const COLONS_TRIED: usize = 32;

/// Whether this is two addresses with a dash between them, or an address with
/// something after a stroke: what a range is written as, whether or not it is one.
fn of_addresses(text: &str) -> bool {
    let two = text.split_once('-').is_some_and(|(first, last)| address(first).is_some() && address(last).is_some());
    two || text.split_once('/').is_some_and(|(of, _)| address(of).is_some())
}

/// A range as a person writes one: `first-last`, an address by itself, or a network
/// as `address/bits`. Nothing if it is none of them, or its ends are the wrong way
/// round or of two kinds.
pub fn range(text: &str) -> Option<Range> {
    let text = text.trim();
    if let Some((first, last)) = text.split_once('-') {
        let (first, last) = (address(first)?, address(last)?);
        let in_order = match (first, last) {
            (IpAddr::V4(first), IpAddr::V4(last)) => first <= last,
            (IpAddr::V6(first), IpAddr::V6(last)) => first <= last,
            _ => false,
        };
        return in_order.then_some((first, last));
    }
    if let Some((of, bits)) = text.split_once('/') {
        let bits: u32 = bits.trim().parse().ok()?;
        // As it is written, an older address written as a newer one being a network
        // of the newer kind by its bits: its ends are what they come to afterwards.
        return match written(of)? {
            IpAddr::V4(of) if bits <= 32 => {
                let rest = u32::MAX.checked_shr(bits).unwrap_or(0);
                let first = of.to_bits() & !rest;
                Some((Ipv4Addr::from_bits(first).into(), Ipv4Addr::from_bits(first | rest).into()))
            }
            IpAddr::V6(of) if bits <= 128 => {
                let rest = u128::MAX.checked_shr(bits).unwrap_or(0);
                let first = of.to_bits() & !rest;
                let ends = [first, first | rest].map(|end| IpAddr::V6(Ipv6Addr::from_bits(end)).to_canonical());
                (ends[0].is_ipv4() == ends[1].is_ipv4()).then_some((ends[0], ends[1]))
            }
            _ => None,
        };
    }
    address(text).map(|one| (one, one))
}

/// An address, with whatever zeros a list wrote before the numbers of an older one
/// (`001.009.096.105`), which are not eights: lists are written so to be put in order
/// as text.
fn address(text: &str) -> Option<IpAddr> {
    written(text).map(|ip| ip.to_canonical())
}

/// An address as it is written: an older one written as a newer one is a newer one.
fn written(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    if text.contains(':') {
        let text = text.strip_prefix('[').and_then(|text| text.strip_suffix(']')).unwrap_or(text);
        return text.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    let mut parts = text.split('.');
    let mut numbers = [0u8; 4];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then(|| Ipv4Addr::from(numbers).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_list_is_read_however_its_lines_are_written() {
        let list = "\u{feff}# those not to have to do with\r\n\
            Some outfit, inc:1.2.3.0-1.2.3.255\r\n\
            Another: with a colon:10.0.0.1-10.0.0.9\n\
            001.009.096.105 - 001.009.096.200 , 000 , Some other outfit\n\
            005.000.000.000 - 005.255.255.255 , 200 , Let in as anybody\n\
            006.000.000.000 - 006.000.000.255 , 127 , Kept out, just\n\
            // nothing\n\
            \n\
            192.168.7.0/24\n\
            8.8.8.8\n\
            2001:db8::-2001:db8::ffff\n\
            Of the newer kind:2001:db9::1-2001:db9::2\n\
            [2001:dba::1]\n\
            2001:dbb::/32\n\
            not a line of any kind\n\
            9.9.9.9-9.9.9.1\n\
            2001:dbc::2-2001:dbc::1\n\
            The wrong way round:2001:dbc::2-2001:dbc::1\n\
            ::ffff:192.0.2.0/120\n\
            300.1.1.1\n";
        let read = read(list.as_bytes());
        // Ends the wrong way round make no range: nor does what is left of them
        // with the beginning of the first taken for a name.
        assert_eq!(read.not_read, 5);
        assert!(!read.ranges.iter().any(|(first, _)| *first == ip("dbc::2")));
        // A line of nothing but colons, however long, is gone through once.
        let long = ":".repeat(1 << 20);
        let began = std::time::Instant::now();
        assert_eq!(super::read(long.as_bytes()).not_read, 1);
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        let out = KeptOut::of(read.ranges);
        for kept_out in [
            "1.2.3.0",
            "1.2.3.255",
            "10.0.0.5",
            "1.9.96.105",
            "1.9.96.200",
            "6.0.0.255",
            "192.168.7.77",
            "8.8.8.8",
            "2001:db8::1",
            "2001:db8::ffff",
            "2001:db9::2",
            "2001:dba::1",
            "2001:dbb:ffff::1",
            "::ffff:8.8.8.8",
            "192.0.2.0",
            "192.0.2.255",
        ] {
            assert!(out.has(ip(kept_out)), "{kept_out}");
        }
        for let_in in [
            "1.2.4.0",
            "1.2.2.255",
            "10.0.0.10",
            "1.9.96.104",
            "5.1.2.3",
            "6.0.1.0",
            "192.168.8.1",
            "8.8.8.9",
            "2001:db8::1:0",
            "2001:db9::3",
            "2001:dbc::",
            "9.9.9.5",
        ] {
            assert!(!out.has(ip(let_in)), "{let_in}");
        }
        assert!(!KeptOut::default().has(ip("1.2.3.4")) && KeptOut::default().is_empty());
    }

    #[test]
    fn ranges_that_touch_are_one_and_the_ends_of_all_addresses_are_ends() {
        let range = |text: &str| range(text).unwrap();
        let out = KeptOut::of([range("1.0.0.0-1.0.0.9"), range("1.0.0.10-1.0.0.20"), range("1.0.0.5-1.0.0.7")]);
        assert_eq!(out.ranges(), 1);
        assert!(out.has(ip("1.0.0.20")) && !out.has(ip("1.0.0.21")) && !out.has(ip("0.255.255.255")));
        let all = KeptOut::of([range("0.0.0.0/0"), range("255.255.255.255"), range("::/0"), range("ffff::/16")]);
        assert_eq!(all.ranges(), 2);
        assert!(
            all.has(ip("0.0.0.0")) && all.has(ip("255.255.255.255")) && all.has(ip("::1")) && all.has(ip("ffff::"))
        );
        let ends = KeptOut::of([range("255.255.255.255"), range("0.0.0.0"), range("1.1.1.1/32"), range("::1/128")]);
        assert_eq!(ends.ranges(), 4);
        assert!(ends.has(ip("0.0.0.0")) && !ends.has(ip("0.0.0.1")) && ends.has(ip("::1")) && !ends.has(ip("::2")));
        assert!(super::range("1.2.3.4/33").is_none() && super::range("::/129").is_none() && super::range("").is_none());
        assert_eq!(super::range(" 010.001.002.003 "), Some((ip("10.1.2.3"), ip("10.1.2.3"))));
    }
}
