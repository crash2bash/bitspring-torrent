//! Magnet links: a torrent named by its hash alone, with some hints on where to look for it.
//!
//! A link is `magnet:?` and parameters in the manner of a web address. The one that matters
//! is `xt`, the hash: `urn:btih:` and forty hex digits (or thirty-two letters of base32, as
//! older links have it) for a v1 torrent, `urn:btmh:1220` and sixty-four hex digits for a v2
//! one, and both for a hybrid. The rest are hints, and links are pasted from anywhere, so a
//! hint that makes no sense is passed over and only a link with no usable hash is refused.

use std::collections::HashSet;

use crate::ids::{InfoHash, Sha1Digest, Sha256Digest, from_hex};

/// The most files a link's `so` is let name. The list is written as ranges, so a link of a
/// few bytes (`so=0-4000000000`) can ask for gigabytes of it; past this many, the lowest
/// are kept and the rest dropped. No torrent read with [`crate::metainfo::Limits`] as they
/// come has more files than this.
pub const MAX_SELECTED: usize = 1_000_000;

/// What a magnet link says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Magnet {
    /// The torrent: its v1 hash, its v2 hash, or both when the link has both.
    pub info_hash: InfoHash,
    /// `dn`, a name to show until the torrent's own is known. It is whatever the link's
    /// maker typed, less the characters that would move a cursor in whatever shows it, and
    /// is not a name to save anything under as it is.
    pub name: Option<String>,
    /// `tr`, trackers, in the order written and each once.
    pub trackers: Vec<String>,
    /// `ws`, web seeds: those of `http`, `https` and `ftp`, as in a `.torrent` file.
    pub web_seeds: Vec<String>,
    /// `xs`, where the `.torrent` file itself may be had: over `http` or `https` only. A
    /// link comes from anywhere, and what it names here is fetched without anybody having
    /// looked at it; `file:` and whatever else a fetcher understands are not for it to say.
    pub exact_sources: Vec<String>,
    /// `x.pe`, peers to try first, as `host:port`. Only those with a port are kept; the
    /// host is as written, a name or an address, an IPv6 one in square brackets.
    pub peers: Vec<String>,
    /// `so`, the files wanted, by their number in the torrent: sorted, each once, and no
    /// more than [`MAX_SELECTED`]. `None` when the link does not choose, which is all of
    /// them.
    pub select_only: Option<Vec<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a magnet link")]
    NotAMagnet,
    #[error("neither a magnet link nor a torrent's hash")]
    NotALinkOrHash,
    #[error("a magnet link that names no torrent")]
    NoHash,
    #[error("a torrent's hash that is neither forty hex digits nor thirty-two letters of base32")]
    BadHash,
    #[error("a v2 hash that is not sixty-four hex digits after its `1220`")]
    BadV2Hash,
    #[error("a v2 hash of some kind other than SHA-256, which is the only kind there is")]
    UnknownMultihash,
    #[error("a magnet link that names two different torrents")]
    TwoTorrents,
}

impl Magnet {
    /// A link that is a hash and nothing else.
    pub fn bare(info_hash: InfoHash) -> Magnet {
        Magnet {
            info_hash,
            name: None,
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            exact_sources: Vec::new(),
            peers: Vec::new(),
            select_only: None,
        }
    }

    /// Reads a link. The scheme and the names of parameters are of either case; a parameter
    /// may be numbered (`tr.1`, `tr.2`); a `+` in a value is a space and `%41` an `A`, and
    /// a `%` that is followed by no two hex digits is left as the `%` it is. Parameters
    /// that are empty, unknown, or make no sense are passed over, as is an `xt` that is not
    /// BitTorrent's (`urn:sha1:`, `urn:ed2k:`) beside one that is.
    pub fn parse(link: &str) -> Result<Magnet, Error> {
        let link = link.trim();
        let query = match link.as_bytes().get(..8) {
            Some(scheme) if scheme.eq_ignore_ascii_case(b"magnet:?") => link.get(8..).unwrap_or_default(),
            _ => return Err(Error::NotAMagnet),
        };
        let (mut v1, mut v2) = (None, None);
        let mut magnet = Magnet::bare(InfoHash::V1(Sha1Digest([0; 20])));
        let mut ranges = Vec::new();
        for parameter in query.split('&') {
            let Some((key, value)) = parameter.split_once('=') else { continue };
            let value = unescape(value);
            if value.is_empty() {
                continue;
            }
            match unnumbered(&key.to_ascii_lowercase()) {
                "xt" => match topic(&value)? {
                    Some(InfoHash::V1(hash)) => only(&mut v1, hash)?,
                    Some(InfoHash::V2(hash)) => only(&mut v2, hash)?,
                    _ => {}
                },
                "dn" if magnet.name.is_none() => {
                    let name: String = value.chars().filter(|c| !c.is_control()).collect();
                    magnet.name = Some(name).filter(|name| !name.is_empty());
                }
                "tr" => magnet.trackers.extend(address(&value)),
                "ws" => magnet.web_seeds.extend(address(&value).filter(|seed| is_of(seed, &["http", "https", "ftp"]))),
                "xs" => magnet.exact_sources.extend(address(&value).filter(|source| is_of(source, &["http", "https"]))),
                "x.pe" => magnet.peers.extend(address(&value).filter(|peer| has_port(peer))),
                "so" => read_ranges(&value, &mut ranges),
                _ => {}
            }
        }
        magnet.info_hash = match (v1, v2) {
            (Some(v1), Some(v2)) => InfoHash::Hybrid { v1, v2 },
            (Some(v1), None) => InfoHash::V1(v1),
            (None, Some(v2)) => InfoHash::V2(v2),
            (None, None) => return Err(Error::NoHash),
        };
        for list in [&mut magnet.trackers, &mut magnet.web_seeds, &mut magnet.exact_sources, &mut magnet.peers] {
            let mut seen = HashSet::new();
            list.retain(|item| seen.insert(item.clone()));
        }
        magnet.select_only = selected(ranges);
        Ok(magnet)
    }

    /// The link written the one way we write it: hashes in small hex digits, everything
    /// else escaped but letters, digits and `-._~`. Reading it gives this back, for any
    /// `Magnet` that came of reading one.
    pub fn to_link(&self) -> String {
        let mut parameters = Vec::new();
        if let Some(v1) = self.info_hash.v1() {
            parameters.push(format!("xt=urn:btih:{v1}"));
        }
        if let Some(v2) = self.info_hash.v2() {
            parameters.push(format!("xt=urn:btmh:1220{v2}"));
        }
        let lists =
            [("tr", &self.trackers), ("ws", &self.web_seeds), ("xs", &self.exact_sources), ("x.pe", &self.peers)];
        let named = self.name.iter().map(|name| ("dn", name));
        let listed = lists.iter().flat_map(|(key, values)| values.iter().map(|value| (*key, value)));
        for (key, value) in named.chain(listed) {
            if !value.is_empty() {
                parameters.push(format!("{key}={}", escape(value)));
            }
        }
        if let Some(selected) = self.select_only.as_deref().filter(|selected| !selected.is_empty()) {
            parameters.push(format!("so={}", write_ranges(selected)));
        }
        format!("magnet:?{}", parameters.join("&"))
    }
}

/// Reads what somebody pasted: a magnet link, or a hash on its own, with whatever blanks
/// came around it. Forty hex digits or thirty-two letters of base32 are a v1 hash,
/// sixty-four hex digits a v2 one.
pub fn parse_any(text: &str) -> Result<Magnet, Error> {
    let text = text.trim();
    if text.as_bytes().get(..7).is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"magnet:")) {
        Magnet::parse(text)
    } else if let Some(v1) = btih(text) {
        Ok(Magnet::bare(InfoHash::V1(v1)))
    } else if let Some(v2) = from_hex(text) {
        Ok(Magnet::bare(InfoHash::V2(Sha256Digest(v2))))
    } else {
        Err(Error::NotALinkOrHash)
    }
}

/// A parameter's name without the number some links give it: `tr` of `tr.3`.
fn unnumbered(key: &str) -> &str {
    match key.rsplit_once('.') {
        Some((name, number)) if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => key,
    }
}

/// What follows `prefix` in `text`, if it starts with it in either case.
fn after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) { text.get(prefix.len()..) } else { None }
}

/// The hash an `xt` names, as [`InfoHash::V1`] or [`InfoHash::V2`]; nothing for an `xt`
/// that is some other network's.
fn topic(value: &str) -> Result<Option<InfoHash>, Error> {
    if let Some(hash) = after(value, "urn:btih:") {
        btih(hash).map(|v1| Some(InfoHash::V1(v1))).ok_or(Error::BadHash)
    } else if let Some(hash) = after(value, "urn:btmh:") {
        // A multihash says what kind of hash it is before the hash: 0x12 is SHA-256 and
        // 0x20 the thirty-two bytes of one.
        let is_hex = |text: &str| text.bytes().all(|b| b.is_ascii_hexdigit());
        match (hash.get(..4), hash.get(4..)) {
            (Some("1220"), Some(digits)) => {
                from_hex(digits).map(|v2| Some(InfoHash::V2(Sha256Digest(v2)))).ok_or(Error::BadV2Hash)
            }
            (Some(kind), _) if is_hex(kind) => Err(Error::UnknownMultihash),
            _ => Err(Error::BadV2Hash),
        }
    } else {
        Ok(None)
    }
}

/// Keeps `hash` as the one a link names, unless it has named another already.
fn only<T: PartialEq>(named: &mut Option<T>, hash: T) -> Result<(), Error> {
    match named {
        Some(already) if *already != hash => Err(Error::TwoTorrents),
        _ => {
            *named = Some(hash);
            Ok(())
        }
    }
}

fn btih(text: &str) -> Option<Sha1Digest> {
    from_hex(text).or_else(|| from_base32(text)).map(Sha1Digest)
}

/// Twenty bytes from thirty-two letters of base32 (`A` to `Z`, then `2` to `7`), of either
/// case. Twenty bytes fill thirty-two letters exactly, so there is no padding to speak of.
fn from_base32(text: &str) -> Option<[u8; 20]> {
    let (letters, []) = text.as_bytes().as_chunks::<8>() else { return None };
    if letters.len() != 4 {
        return None;
    }
    let mut out = [0; 20];
    // Eight letters of five bits are five bytes.
    for (bytes, letters) in out.as_chunks_mut::<5>().0.iter_mut().zip(letters) {
        let mut bits: u64 = 0;
        for letter in letters {
            let five = match letter.to_ascii_uppercase() {
                upper @ b'A'..=b'Z' => upper - b'A',
                digit @ b'2'..=b'7' => digit - b'2' + 26,
                _ => return None,
            };
            bits = bits << 5 | u64::from(five);
        }
        bytes.copy_from_slice(&bits.to_be_bytes()[3..]);
    }
    Some(out)
}

/// A value as it was before it was escaped. What is not UTF-8 after that is shown as the
/// mark for such.
fn unescape(value: &str) -> String {
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16)).map(|d| d as u8);
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'+' => out.push(b' '),
            b'%' => match (hex(bytes.get(at)), hex(bytes.get(at + 1))) {
                (Some(high), Some(low)) => {
                    out.push(high << 4 | low);
                    at += 2;
                }
                _ => out.push(b'%'),
            },
            other => out.push(*other),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escape(value: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(DIGITS[usize::from(byte >> 4)] as char);
            out.push(DIGITS[usize::from(byte & 15)] as char);
        }
    }
    out
}

/// An address somebody will be connected to, without the blanks around it. One with a line
/// break or the like inside is nothing anybody meant, and would be trouble for whoever
/// writes it into a request.
fn address(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then(|| value.to_owned())
}

/// Whether an address is of one of these schemes, and of something after it.
fn is_of(address: &str, schemes: &[&str]) -> bool {
    address.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty() && schemes.iter().any(|known| scheme.eq_ignore_ascii_case(known))
    })
}

/// Whether an address is a host and a port: `example.org:6881`, `10.0.0.1:6881`,
/// `[2001:db8::1]:6881`.
fn has_port(peer: &str) -> bool {
    let Some((host, port)) = peer.rsplit_once(':') else { return false };
    let bracketed = host.len() > 2 && host.starts_with('[') && host.ends_with(']');
    let plain = !host.is_empty() && !host.contains([':', '[', ']']);
    let is_port =
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p != 0);
    (bracketed || plain) && is_port && !host.contains(char::is_whitespace)
}

/// The ranges of an `so`: `0,2,4,6-8` is four of them. A part that is no number or range
/// of numbers, or a range that runs backwards, is passed over.
fn read_ranges(value: &str, ranges: &mut Vec<(u32, u32)>) {
    let index = |text: &str| -> Option<u32> {
        let text = text.trim();
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    };
    for part in value.split(',') {
        let range = match part.split_once('-') {
            Some((first, last)) => index(first).zip(index(last)),
            None => index(part).map(|only| (only, only)),
        };
        ranges.extend(range.filter(|(first, last)| first <= last));
    }
}

/// The numbers in some ranges, sorted and each once, up to [`MAX_SELECTED`] of them.
/// Nothing if there were no ranges: a link whose `so` could not be read chooses no more
/// than one with none.
fn selected(mut ranges: Vec<(u32, u32)>) -> Option<Vec<u32>> {
    if ranges.is_empty() {
        return None;
    }
    // In order of where they start, so that what one range has covered the next can skip
    // without looking anything up: a link may repeat `0-999999` a thousand times.
    ranges.sort_unstable();
    let mut out = Vec::new();
    let mut covered: u64 = 0;
    for (first, last) in ranges {
        for index in u64::from(first).max(covered)..=u64::from(last) {
            if out.len() == MAX_SELECTED {
                return Some(out);
            }
            out.push(index as u32);
        }
        covered = covered.max(u64::from(last) + 1);
    }
    Some(out)
}

/// Sorted numbers as the ranges of an `so`.
fn write_ranges(selected: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut rest = selected;
    while let Some((first, tail)) = rest.split_first() {
        let run =
            tail.iter().zip(1u64..).take_while(|(index, step)| u64::from(**index) == u64::from(*first) + step).count();
        match tail.get(..run).and_then(<[u32]>::last) {
            Some(last) => parts.push(format!("{first}-{last}")),
            None => parts.push(first.to_string()),
        }
        rest = tail.get(run..).unwrap_or_default();
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::to_hex;

    const SINTEL: &str = "08ada5a7a6183aae1e09d831df6748d566095a10";
    const SINTEL_BASE32: &str = "BCW2LJ5GDA5K4HQJ3AY56Z2I2VTASWQQ";
    const V2: &str = "caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e";

    fn sintel() -> Sha1Digest {
        Sha1Digest(from_hex(SINTEL).unwrap())
    }

    fn v2() -> Sha256Digest {
        Sha256Digest(from_hex(V2).unwrap())
    }

    fn to_base32(bytes: &[u8; 20]) -> String {
        const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut out = String::new();
        for five in bytes.as_chunks::<5>().0 {
            let mut be = [0; 8];
            be[3..].copy_from_slice(five);
            let bits = u64::from_be_bytes(be);
            for letter in (0..8).rev() {
                out.push(LETTERS[(bits >> (letter * 5) & 31) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn a_link_with_everything_in_it() {
        let link = format!(
            "magnet:?xt=urn:btih:{SINTEL}&dn=Sintel+%282010%29&tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce\
             &tr=https://tracker.example/announce&ws=https%3A%2F%2Fseed.example%2Fsintel%2F\
             &xs=https://example.org/sintel.torrent&x.pe=10.0.0.1:6881&so=0,2&unknown=1"
        );
        let magnet = Magnet::parse(&link).unwrap();
        assert_eq!(magnet.info_hash, InfoHash::V1(sintel()));
        assert_eq!(magnet.name.as_deref(), Some("Sintel (2010)"));
        assert_eq!(magnet.trackers, ["udp://tracker.example:6969/announce", "https://tracker.example/announce"]);
        assert_eq!(magnet.web_seeds, ["https://seed.example/sintel/"]);
        assert_eq!(magnet.exact_sources, ["https://example.org/sintel.torrent"]);
        assert_eq!(magnet.peers, ["10.0.0.1:6881"]);
        assert_eq!(magnet.select_only, Some(vec![0, 2]));
    }

    #[test]
    fn hex_and_base32_name_the_same_torrent() {
        assert_eq!(to_base32(&sintel().0), SINTEL_BASE32);
        let hex = Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL}")).unwrap();
        let upper = Magnet::parse(&format!("magnet:?xt=urn:btih:{}", SINTEL.to_uppercase())).unwrap();
        let base32 = Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL_BASE32}")).unwrap();
        let small = Magnet::parse(&format!("magnet:?xt=urn:btih:{}", SINTEL_BASE32.to_lowercase())).unwrap();
        assert_eq!(hex.info_hash, InfoHash::V1(sintel()));
        assert!(upper == hex && base32 == hex && small == hex);
        assert_eq!(hex, Magnet::bare(InfoHash::V1(sintel())));
    }

    #[test]
    fn base32_of_every_bit() {
        let bytes: [u8; 20] = std::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ 0xa5);
        assert_eq!(from_base32(&to_base32(&bytes)), Some(bytes));
        assert_eq!(from_base32(&to_base32(&[0xff; 20])), Some([0xff; 20]));
        assert_eq!(from_base32("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA1"), None, "1 is not a letter of it");
        assert_eq!(from_base32("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="), None);
        assert_eq!(from_base32("AAAA"), None);
    }

    #[test]
    fn a_v2_link_and_a_hybrid_one() {
        let only_v2 = Magnet::parse(&format!("magnet:?xt=urn:btmh:1220{V2}")).unwrap();
        assert_eq!(only_v2.info_hash, InfoHash::V2(v2()));
        let hybrid = Magnet::parse(&format!("magnet:?xt=urn:btmh:1220{V2}&xt=urn:btih:{SINTEL}")).unwrap();
        assert_eq!(hybrid.info_hash, InfoHash::Hybrid { v1: sintel(), v2: v2() });
        // The same hash twice is one hash; the colons may come escaped.
        let twice = format!("magnet:?xt=urn%3Abtih%3A{SINTEL}&xt.1=urn:btih:{SINTEL_BASE32}&xt.2=URN:BTMH:1220{V2}");
        assert_eq!(Magnet::parse(&twice).unwrap().info_hash, InfoHash::Hybrid { v1: sintel(), v2: v2() });
    }

    #[test]
    fn hashes_of_other_networks_are_passed_over() {
        let link =
            format!("magnet:?xt=urn:sha1:YNCKHTQCWBTRNJIV4WNAE52SJUQCZO5C&xt=urn:btih:{SINTEL}&xt=urn:ed2k:31d6cfe0");
        assert_eq!(Magnet::parse(&link).unwrap().info_hash, InfoHash::V1(sintel()));
        assert_eq!(Magnet::parse("magnet:?xt=urn:sha1:YNCKHTQCWBTRNJIV4WNAE52SJUQCZO5C"), Err(Error::NoHash));
    }

    #[test]
    fn links_that_name_no_torrent() {
        let parse = |link: &str| Magnet::parse(link).unwrap_err();
        assert_eq!(parse(""), Error::NotAMagnet);
        assert_eq!(parse("magnet:"), Error::NotAMagnet);
        assert_eq!(parse(&format!("http://example.org/?xt=urn:btih:{SINTEL}")), Error::NotAMagnet);
        assert_eq!(parse(&format!("magnet:xt=urn:btih:{SINTEL}")), Error::NotAMagnet);
        assert_eq!(parse("magnet:?"), Error::NoHash);
        assert_eq!(parse("magnet:?dn=name&tr=udp://tracker.example:6969"), Error::NoHash);
        assert_eq!(parse("magnet:?xt="), Error::NoHash, "an empty value is no value");
        assert_eq!(parse("magnet:?xt=urn:btih:08ada5a7"), Error::BadHash);
        assert_eq!(parse(&format!("magnet:?xt=urn:btih:{SINTEL}00")), Error::BadHash);
        assert_eq!(parse(&format!("magnet:?xt=urn:btih:{}", SINTEL.replace('a', "g"))), Error::BadHash);
        assert_eq!(parse(&format!("magnet:?xt=urn:btih:{SINTEL}&xt=urn:btih:{}", "0".repeat(40))), Error::TwoTorrents);
        assert_eq!(
            parse(&format!("magnet:?xt=urn:btmh:1220{V2}&xt=urn:btmh:1220{}", "0".repeat(64))),
            Error::TwoTorrents
        );
        // 0x11 is SHA-1 and 0x1b Keccak: hashes, but of no torrent.
        assert_eq!(parse(&format!("magnet:?xt=urn:btmh:1114{SINTEL}")), Error::UnknownMultihash);
        assert_eq!(parse(&format!("magnet:?xt=urn:btmh:1b20{V2}")), Error::UnknownMultihash);
        assert_eq!(parse(&format!("magnet:?xt=urn:btmh:{V2}")), Error::UnknownMultihash, "no kind before it");
        assert_eq!(parse(&format!("magnet:?xt=urn:btmh:1220{SINTEL}")), Error::BadV2Hash);
        assert_eq!(parse("magnet:?xt=urn:btmh:12"), Error::BadV2Hash);
        assert_eq!(parse("magnet:?xt=urn:btmh:zz20"), Error::BadV2Hash);
        assert_eq!(parse("magnet:?xt=urn:btih:é"), Error::BadHash);
    }

    #[test]
    fn names_of_parameters_are_of_either_case_and_may_be_numbered() {
        let link = format!(
            "MAGNET:?XT=urn:btih:{SINTEL}&TR.1=udp://one.example:1&tr.2=udp://two.example:2&tr=udp://one.example:1&Tr.x=no"
        );
        let magnet = Magnet::parse(&format!("  {link}\n")).unwrap();
        assert_eq!(magnet.trackers, ["udp://one.example:1", "udp://two.example:2"], "in order, each once");
        assert_eq!(unnumbered("tr.12"), "tr");
        assert_eq!(unnumbered("x.pe"), "x.pe");
        assert_eq!(unnumbered("x.pe.3"), "x.pe");
        assert_eq!(unnumbered("tr."), "tr.");
    }

    #[test]
    fn escapes_that_are_not_escapes_stay_as_they_are() {
        assert_eq!(unescape("a+b%20c"), "a b c");
        assert_eq!(unescape("100%"), "100%");
        assert_eq!(unescape("%zz%4"), "%zz%4");
        assert_eq!(unescape("%4a%4A%2b"), "JJ+");
        assert_eq!(unescape("%E2%82%AC"), "€");
        assert_eq!(unescape("%ff!"), "\u{fffd}!", "not UTF-8");
        assert_eq!(unescape("%é"), "%é");
        let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL}&dn=50%+off&tr=&dn=second")).unwrap();
        assert_eq!(magnet.name.as_deref(), Some("50% off"), "the first name is the name");
        assert!(magnet.trackers.is_empty());
    }

    #[test]
    fn addresses_with_line_breaks_in_them_are_dropped() {
        let link = format!(
            "magnet:?xt=urn:btih:{SINTEL}&tr=http://tracker.example/%0d%0aHost:+evil&tr=+http://fine.example/+"
        );
        assert_eq!(Magnet::parse(&link).unwrap().trackers, ["http://fine.example/"]);
    }

    #[test]
    fn peers_are_kept_only_with_a_port() {
        let peers = "x.pe=example.org:6881&x.pe=10.0.0.1&x.pe=[2001:db8::1]:6881&x.pe=2001:db8::1&x.pe=host:0&x.pe=host:65536\
                     &x.pe=:6881&x.pe=host:+1&x.pe=host:port&x.pe=example.org:6881&x.pe=[]:1&x.pe=a b:1";
        let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL}&{peers}")).unwrap();
        assert_eq!(magnet.peers, ["example.org:6881", "[2001:db8::1]:6881"]);
    }

    #[test]
    fn files_chosen_by_number_and_by_range() {
        let so = |so: &str| Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL}&so={so}")).unwrap().select_only;
        assert_eq!(so("0,2,4,6-8"), Some(vec![0, 2, 4, 6, 7, 8]));
        assert_eq!(so("6-8,7,0,7-9,0"), Some(vec![0, 6, 7, 8, 9]), "sorted, each once");
        assert_eq!(so("3-3"), Some(vec![3]));
        assert_eq!(so("1,x,8-6,-2,3-,4-5-6,,%2B7,+9+,2.5"), Some(vec![1, 9]), "what is no number is passed over");
        assert_eq!(so("x"), None, "and a link with nothing else in its `so` chooses nothing");
        assert_eq!(so("4294967295"), Some(vec![u32::MAX]));
        assert_eq!(so("4294967296,1-99999999999"), None);
        let two = Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL}&so=5&so=1-2")).unwrap();
        assert_eq!(two.select_only, Some(vec![1, 2, 5]));
    }

    #[test]
    fn a_small_link_cannot_ask_for_a_list_of_gigabytes() {
        let so =
            |so: &str| Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL}&so={so}")).unwrap().select_only.unwrap();
        let most = so("0-4000000000");
        assert_eq!(most.len(), MAX_SELECTED);
        assert_eq!((most[0], most[MAX_SELECTED - 1]), (0, MAX_SELECTED as u32 - 1));
        // The same range over and over is walked once.
        let again = so(&vec!["5-4000000000"; 2000].join(","));
        assert_eq!(again.len(), MAX_SELECTED);
        assert_eq!(again[0], 5);
        let high = so("4294967290-4294967295,7");
        assert_eq!(high, [7, 4294967290, 4294967291, 4294967292, 4294967293, 4294967294, 4294967295]);
    }

    #[test]
    fn a_link_written_and_read_is_the_same_link() {
        let magnet = Magnet {
            info_hash: InfoHash::Hybrid { v1: sintel(), v2: v2() },
            name: Some("Sintel (2010) & more + 100% = €/día".to_owned()),
            trackers: vec![
                "udp://tracker.example:6969/announce".to_owned(),
                "https://t.example/a?key=a+b&c=d".to_owned(),
            ],
            web_seeds: vec!["https://seed.example/dir with spaces/".to_owned()],
            exact_sources: vec!["https://example.org/sintel.torrent".to_owned()],
            peers: vec!["example.org:6881".to_owned(), "[2001:db8::1]:6881".to_owned()],
            select_only: Some(vec![0, 2, 4, 6, 7, 8, 11, 12]),
        };
        let link = magnet.to_link();
        assert!(link.starts_with(&format!(
            "magnet:?xt=urn:btih:{SINTEL}&xt=urn:btmh:1220{V2}&dn=Sintel%20%282010%29%20%26%20more"
        )));
        assert!(
            link.ends_with("&x.pe=example.org%3A6881&x.pe=%5B2001%3Adb8%3A%3A1%5D%3A6881&so=0,2,4,6-8,11-12"),
            "{link}"
        );
        assert_eq!(Magnet::parse(&link), Ok(magnet));

        for info_hash in [InfoHash::V1(sintel()), InfoHash::V2(v2())] {
            let bare = Magnet::bare(info_hash);
            assert_eq!(Magnet::parse(&bare.to_link()), Ok(bare));
        }
        assert_eq!(Magnet::bare(InfoHash::V1(sintel())).to_link(), format!("magnet:?xt=urn:btih:{SINTEL}"));
        // Read from base32 and from capitals, written in small hex.
        let read = Magnet::parse(&format!("magnet:?xt=urn:btih:{SINTEL_BASE32}&so=9,1-3,2")).unwrap();
        assert_eq!(read.to_link(), format!("magnet:?xt=urn:btih:{SINTEL}&so=1-3,9"));
        assert_eq!(write_ranges(&[u32::MAX - 1, u32::MAX]), "4294967294-4294967295");
        assert_eq!(write_ranges(&[]), "");
    }

    #[test]
    fn a_hash_on_its_own() {
        let v1 = Magnet::bare(InfoHash::V1(sintel()));
        assert_eq!(parse_any(SINTEL), Ok(v1.clone()));
        assert_eq!(parse_any(&format!("  {}\r\n", SINTEL.to_uppercase())), Ok(v1.clone()));
        assert_eq!(parse_any(&SINTEL_BASE32.to_lowercase()), Ok(v1.clone()));
        assert_eq!(parse_any(&format!("\t{V2} ")), Ok(Magnet::bare(InfoHash::V2(v2()))));
        assert_eq!(parse_any(&format!(" Magnet:?xt=urn:btih:{SINTEL} ")), Ok(v1));
        assert_eq!(parse_any("magnet:?dn=x"), Err(Error::NoHash));
        assert_eq!(parse_any("magnet:nothing"), Err(Error::NotAMagnet));
        assert_eq!(parse_any(""), Err(Error::NotALinkOrHash));
        assert_eq!(parse_any("08ada5a7"), Err(Error::NotALinkOrHash));
        assert_eq!(parse_any("https://example.org/sintel.torrent"), Err(Error::NotALinkOrHash));
        assert_eq!(parse_any(&format!("1220{V2}")), Err(Error::NotALinkOrHash));
        assert_eq!(to_hex(&sintel().0), SINTEL);
    }

    #[test]
    fn a_link_does_not_say_what_to_open_on_this_machine() {
        let link = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862\
                    &xs=file:///etc/passwd&xs=HTTPS://example.org/a.torrent&xs=urn:btpk:abcd&xs=http://\
                    &ws=gopher://old.example/&ws=ftp://seed.example/a/&ws=javascript:alert(1)\
                    &dn=a%00name%0d%0a%1b%5b2Jhere";
        let magnet = Magnet::parse(link).unwrap();
        assert_eq!(magnet.exact_sources, ["HTTPS://example.org/a.torrent"]);
        assert_eq!(magnet.web_seeds, ["ftp://seed.example/a/"]);
        assert_eq!(magnet.name.as_deref(), Some("aname[2Jhere"));
        assert_eq!(Magnet::parse(&magnet.to_link()), Ok(magnet));
        // A name of nothing that can be shown is no name.
        let unnamed = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=%00%07";
        assert_eq!(Magnet::parse(unnamed).unwrap().name, None);
    }
}
