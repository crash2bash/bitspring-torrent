//! Web seeds (BEP 19): a torrent's files asked of a web server that has them, a run of
//! bytes at a time, as any program asks a web server for part of a file.
//!
//! Nothing is asked here. Here is where a file of the torrent is at a server
//! ([`address`]), which bytes of which files a run of the torrent's bytes is ([`parts`]),
//! what is sent to ask for them ([`request`]), and what is made of what comes back
//! ([`head`], [`answer`], [`Chunked`]). The server is whoever the torrent says it is, and
//! what it sends is read as a stranger's: so much of it and no more, and believed to be
//! the torrent's only when it has the hash the torrent says.

use std::net::IpAddr;

use crate::{
    layout::Layout,
    reach::{Reach, Trust, reach},
    tracker::HttpUrl,
};

/// The longest that what a server says before the body may be.
pub const LONGEST_HEAD: usize = 16 * 1024;
/// The longest line saying how long a chunk is, with whatever a server adds to it.
const LONGEST_CHUNK_LINE: usize = 256;
/// The most that may follow the last chunk.
const LONGEST_TRAILER: usize = 4096;

/// A name as it goes in an address: all but letters, digits and four marks by number.
fn written(name: &str, to: &mut String) {
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            to.push(char::from(byte));
        } else {
            to.push('%');
            to.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            to.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 15)]));
        }
    }
}

/// Where a file of a torrent is at a web seed. `name` is the torrent's; `path` is the
/// file's inside the torrent's folder, or the name alone for a torrent of one file.
///
/// A seed that ends in `/` is a folder the torrent is in; one that does not is the
/// file itself, of a torrent of one file. One that asks with something (`?`) is the file
/// itself or nothing: there is no saying where in it a name would go.
pub fn address(seed: &str, name: &str, single_file: bool, path: &[String]) -> Option<String> {
    let seed = seed.split('#').next().unwrap_or(seed);
    HttpUrl::parse(seed)?;
    let asks = seed.contains('?');
    let mut address = seed.to_owned();
    if single_file {
        if !asks && seed.ends_with('/') {
            written(name, &mut address);
        }
    } else {
        if asks || path.is_empty() {
            return None;
        }
        if !seed.ends_with('/') {
            address.push('/');
        }
        written(name, &mut address);
        for part in path {
            address.push('/');
            written(part, &mut address);
        }
    }
    HttpUrl::parse(&address).is_some().then_some(address)
}

/// Whether a server at this address is one to ask, the torrent having said to. A torrent
/// is anybody's to write, and what it names as a seed is asked with whatever path it
/// likes: so a server anybody can reach may be asked anything; one on a network of
/// somebody's own, where things are that do as they are asked without asking who asks,
/// only for a file and not with something (`asks`: the address has a `?` in it); this
/// machine, only where it is believed about itself; and the wire, or nowhere, never.
pub fn somewhere_to_ask(ip: IpAddr, asks: bool, trust: Trust) -> bool {
    match reach(ip) {
        Reach::World => true,
        Reach::Private => !asks,
        Reach::Here => trust.this_machine,
        Reach::Link | Reach::Nowhere => false,
    }
}

/// Some bytes of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub file: usize,
    /// From the start of the file.
    pub offset: u64,
    pub length: u64,
}

/// The torrent's bytes from `start` on, `length` of them, as bytes of its files, in order.
/// What is past the end of the torrent is nobody's.
pub fn parts(layout: &Layout, start: u64, length: u64) -> Vec<Part> {
    let end = start.saturating_add(length).min(layout.size());
    let files = layout.files();
    let from = files.partition_point(|file| file.offset.saturating_add(file.length) <= start);
    let mut parts = Vec::new();
    for (at, file) in files.iter().enumerate().skip(from) {
        if file.offset >= end {
            break;
        }
        let first = start.max(file.offset);
        let last = end.min(file.offset.saturating_add(file.length));
        if last > first {
            parts.push(Part { file: at, offset: first - file.offset, length: last - first });
        }
    }
    parts
}

/// What is sent to ask for the bytes of a file from `first` to `last`, both among them.
/// The connection is kept for the next asking.
pub fn request(url: &HttpUrl<'_>, first: u64, last: u64, agent: &str) -> Vec<u8> {
    let mut request = format!("GET {} HTTP/1.1\r\nHost: {}\r\n", url.path, url.host_line());
    request.push_str(&format!("User-Agent: {agent}\r\nAccept: */*\r\nAccept-Encoding: identity\r\n"));
    request.push_str(&format!("Range: bytes={first}-{last}\r\nConnection: keep-alive\r\n\r\n"));
    request.into_bytes()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("what the server says before the body is too long")]
    TooLong,
    #[error("the answer is not one a web server gives")]
    NotHttp,
    #[error("the server says two things of how long the body is")]
    TwoLengths,
    #[error("the server sends the body in a form it was asked not to")]
    Encoded,
    #[error("the server answers {0}")]
    Status(u16),
    #[error("the server gives the whole file and not the part asked for")]
    NoRanges,
    #[error("the server gives another part of the file than was asked for")]
    AnotherPart,
    #[error("the server has moved the file and does not say where")]
    MovedNowhere,
    #[error("the body is not in the chunks the server said it would be")]
    Chunks,
}

/// What a server says before the body.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Head {
    pub status: u16,
    /// How many bytes the body is, if it says.
    pub length: Option<u64>,
    /// Which bytes of the file the body is, the first and the last, if it says.
    pub part: Option<(u64, u64)>,
    /// The body comes in chunks, each saying how long it is.
    pub chunked: bool,
    /// The connection is over when the body is.
    pub close: bool,
    /// Where it says the file is instead.
    pub moved: Option<String>,
}

fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.len() <= 19 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// Reads what a server says before the body, from the bytes that have come so far: that,
/// and how many of the bytes it was; nothing yet, if more are to come first.
pub fn head(bytes: &[u8]) -> Result<Option<(Head, usize)>, Error> {
    let seen = &bytes[..bytes.len().min(LONGEST_HEAD)];
    let Some(end) = seen.windows(4).position(|window| window == b"\r\n\r\n") else {
        // Not a word of it is what a web server begins with: there is no use in more.
        let begins = &seen[..seen.len().min(5)];
        if !b"HTTP/".starts_with(begins) && !begins.starts_with(b"HTTP/") {
            return Err(Error::NotHttp);
        }
        return if bytes.len() >= LONGEST_HEAD { Err(Error::TooLong) } else { Ok(None) };
    };
    let text = std::str::from_utf8(&seen[..end]).map_err(|_| Error::NotHttp)?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().splitn(3, ' ');
    let version = first.next().unwrap_or_default();
    let old = match version {
        "HTTP/1.1" => false,
        "HTTP/1.0" => true,
        _ => return Err(Error::NotHttp),
    };
    let status = first.next().filter(|status| status.len() == 3).and_then(number).ok_or(Error::NotHttp)? as u16;
    let mut head = Head { status, close: old, ..Head::default() };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { return Err(Error::NotHttp) };
        let value = value.trim();
        let is = |what: &str| name.eq_ignore_ascii_case(what);
        let has = |word: &str| value.split(',').any(|said| said.trim().eq_ignore_ascii_case(word));
        if is("content-length") {
            let length = number(value).ok_or(Error::NotHttp)?;
            if head.length.is_some_and(|already| already != length) {
                return Err(Error::TwoLengths);
            }
            head.length = Some(length);
        } else if is("content-range") {
            // `bytes 0-99/1000`, the whole length not always there (`/*`).
            let part = value.strip_prefix("bytes").map(str::trim_start).and_then(|rest| rest.split_once('/'));
            let (part, _) = part.ok_or(Error::NotHttp)?;
            let (first, last) = part.split_once('-').ok_or(Error::NotHttp)?;
            let (first, last) = (number(first.trim()), number(last.trim()));
            head.part = Some(first.zip(last).filter(|(first, last)| first <= last).ok_or(Error::NotHttp)?);
        } else if is("transfer-encoding") {
            if !value.eq_ignore_ascii_case("chunked") {
                return Err(Error::Encoded);
            }
            head.chunked = true;
        } else if is("content-encoding") {
            if !value.is_empty() && !value.eq_ignore_ascii_case("identity") {
                return Err(Error::Encoded);
            }
        } else if is("connection") {
            if has("close") {
                head.close = true;
            } else if has("keep-alive") {
                head.close = false;
            }
        } else if is("location") {
            head.moved = Some(value.to_owned());
        }
    }
    Ok(Some((head, end + 4)))
}

/// How the bytes of a body are told from what follows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// So many bytes, as the server said.
    Length,
    /// In chunks: see [`Chunked`].
    Chunked,
    /// Whatever comes until the connection is over.
    ToTheEnd,
}

/// What an answer is, to having asked for the bytes of a file from `first` to `last`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The bytes asked for are the first of the body, told from the rest as `framing`
    /// says. With `over`, the connection is no use for anything after them.
    Body { framing: Framing, over: bool },
    /// The file is elsewhere, the server says: there.
    Moved(String),
}

/// What to make of what a server said before the body.
pub fn answer(head: &Head, first: u64, last: u64) -> Result<Answer, Error> {
    let wanted = last.saturating_sub(first).saturating_add(1);
    let framing = match (head.chunked, head.length) {
        (true, _) => Framing::Chunked,
        (false, Some(_)) => Framing::Length,
        (false, None) => Framing::ToTheEnd,
    };
    match head.status {
        206 => {
            // The part asked for, and a server that says so.
            if head.part != Some((first, last)) || (!head.chunked && head.length.is_some_and(|length| length != wanted))
            {
                return Err(Error::AnotherPart);
            }
            Ok(Answer::Body { framing, over: head.close || framing == Framing::ToTheEnd })
        }
        // The whole file, from a server that does not give parts: which is what was
        // asked for, if it was asked for from the start. What is past the part asked
        // for is not read, and the connection is not one to ask anything more on.
        200 if first == 0 => {
            if !head.chunked && head.length.is_some_and(|length| length < wanted) {
                return Err(Error::AnotherPart);
            }
            let all = framing == Framing::Length && head.length == Some(wanted);
            Ok(Answer::Body { framing, over: head.close || !all })
        }
        200 => Err(Error::NoRanges),
        301 | 302 | 303 | 307 | 308 => head.moved.clone().map(Answer::Moved).ok_or(Error::MovedNowhere),
        status => Err(Error::Status(status)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Chunk {
    /// The line that says how long the next chunk is: its number so far, whether a digit
    /// of it has come, whether what the server adds after it has begun, and how long the
    /// line is.
    Line {
        length: u64,
        digit: bool,
        added: bool,
        seen: usize,
    },
    /// The chunk itself, with so much of it still to come.
    Bytes(u64),
    /// The end of line after a chunk, with so many of its two bytes still to come.
    After(u8),
    /// What follows the last chunk: lines, until an empty one. How long the line is so
    /// far, and all of them.
    Trailer {
        line: usize,
        seen: usize,
    },
    #[default]
    Start,
    Ended,
}

/// A body that comes in chunks, each after a line saying how long it is, the last of
/// them of no length: told what came, it says which of it is the body's.
#[derive(Debug, Default)]
pub struct Chunked {
    state: Chunk,
}

impl Chunked {
    /// The body is all there.
    pub fn ended(&self) -> bool {
        self.state == Chunk::Ended
    }

    /// Takes bytes as they came. What of them is the body's is added to `body`; how many
    /// of them were taken is the answer: all, unless the body ended among them.
    pub fn feed(&mut self, bytes: &[u8], body: &mut Vec<u8>) -> Result<usize, Error> {
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            match &mut self.state {
                Chunk::Ended => break,
                Chunk::Start => {
                    self.state = Chunk::Line { length: 0, digit: false, added: false, seen: 0 };
                    continue;
                }
                Chunk::Line { length, digit, added, seen } => {
                    *seen += 1;
                    if *seen > LONGEST_CHUNK_LINE {
                        return Err(Error::Chunks);
                    }
                    match byte {
                        b'\n' if *digit => {
                            self.state = match *length {
                                0 => Chunk::Trailer { line: 0, seen: 0 },
                                length => Chunk::Bytes(length),
                            };
                        }
                        b'\r' => {}
                        _ if *added => {}
                        b';' | b' ' | b'\t' if *digit => *added = true,
                        _ => {
                            let value = char::from(byte).to_digit(16).ok_or(Error::Chunks)?;
                            *length = length
                                .checked_mul(16)
                                .and_then(|l| l.checked_add(u64::from(value)))
                                .ok_or(Error::Chunks)?;
                            *digit = true;
                        }
                    }
                    at += 1;
                }
                Chunk::Bytes(left) => {
                    let here = (*left).min((bytes.len() - at) as u64) as usize;
                    body.extend_from_slice(&bytes[at..at + here]);
                    at += here;
                    *left -= here as u64;
                    if *left == 0 {
                        self.state = Chunk::After(2);
                    }
                }
                Chunk::After(left) => {
                    let fits = if *left == 2 { byte == b'\r' || byte == b'\n' } else { byte == b'\n' };
                    if !fits {
                        return Err(Error::Chunks);
                    }
                    self.state = if byte == b'\n' {
                        Chunk::Line { length: 0, digit: false, added: false, seen: 0 }
                    } else {
                        Chunk::After(1)
                    };
                    at += 1;
                }
                Chunk::Trailer { line, seen } => {
                    *seen += 1;
                    if *seen > LONGEST_TRAILER {
                        return Err(Error::Chunks);
                    }
                    at += 1;
                    match byte {
                        b'\n' if *line == 0 => self.state = Chunk::Ended,
                        b'\n' => *line = 0,
                        b'\r' => {}
                        _ => *line += 1,
                    }
                }
            }
        }
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn a_file_is_where_the_seed_and_its_name_say() {
        let one = |seed: &str| address(seed, "a film.mkv", true, &path(&["a film.mkv"]));
        // A folder the file is in, or the file itself.
        assert_eq!(one("https://seed.example/films/").as_deref(), Some("https://seed.example/films/a%20film.mkv"));
        assert_eq!(one("http://seed.example/films/it.mkv").as_deref(), Some("http://seed.example/films/it.mkv"));
        assert_eq!(one("http://seed.example").as_deref(), Some("http://seed.example"));
        assert_eq!(one("http://seed.example/get?it=1#here").as_deref(), Some("http://seed.example/get?it=1"));
        // A torrent of many: its folder at the seed, and the file in that.
        let many = |seed: &str, parts: &[&str]| address(seed, "Тихий час", false, &path(parts));
        assert_eq!(
            many("http://seed.example:8080/pub", &["disc 1", "01 – a&b?.flac"]).as_deref(),
            Some(
                "http://seed.example:8080/pub/%D0%A2%D0%B8%D1%85%D0%B8%D0%B9%20%D1%87%D0%B0%D1%81/disc%201/01%20%E2%80%93%20a%26b%3F.flac"
            )
        );
        assert_eq!(many("http://seed.example/pub/", &["a"]).as_deref().map(|at| at.ends_with("/a")), Some(true));
        // Nothing where there is no saying, or nothing to ask a web server at.
        assert_eq!(many("http://seed.example/get?it=1", &["a"]), None);
        assert_eq!(many("http://seed.example/", &[]), None);
        for seed in
            ["ftp://seed.example/pub/", "seed.example/pub/", "http://user:secret@seed.example/", "http:///pub/", ""]
        {
            assert_eq!(one(seed), None, "{seed}");
        }
        // And nothing longer than an address may be.
        assert_eq!(many("http://seed.example/", &["я".repeat(800).as_str()]), None);
    }

    #[test]
    fn a_seed_is_asked_where_a_stranger_may_send_us() {
        let ask = |ip: &str, asks, this_machine| somewhere_to_ask(ip.parse().unwrap(), asks, Trust { this_machine });
        for anybody in ["93.184.216.34", "2606:2800:220:1::1"] {
            assert!(ask(anybody, false, false) && ask(anybody, true, false), "{anybody}");
        }
        // On somebody's own network: for a file, and not with something.
        for near in ["192.168.1.1", "10.0.0.7", "fd00::7", "::ffff:192.168.1.1"] {
            assert!(ask(near, false, false) && !ask(near, true, false), "{near}");
        }
        // This machine: only where everything is tried on one.
        for here in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
            assert!(!ask(here, false, false) && ask(here, false, true) && ask(here, true, true), "{here}");
        }
        for never in ["169.254.169.254", "fe80::1", "0.0.0.0", "224.0.0.1", "255.255.255.255"] {
            assert!(!ask(never, false, true), "{never}");
        }
    }

    #[test]
    fn a_run_of_the_torrent_is_parts_of_its_files() {
        // Files of 250, 0, 100 and 50 bytes, one after another.
        let layout = Layout::end_to_end(100, [250, 0, 100, 50]).unwrap();
        let of = |start, length| -> Vec<(usize, u64, u64)> {
            parts(&layout, start, length).iter().map(|part| (part.file, part.offset, part.length)).collect()
        };
        assert_eq!(of(0, 100), [(0, 0, 100)]);
        assert_eq!(of(200, 100), [(0, 200, 50), (2, 0, 50)]);
        assert_eq!(of(249, 152), [(0, 249, 1), (2, 0, 100), (3, 0, 50)]);
        assert_eq!(of(0, 400), [(0, 0, 250), (2, 0, 100), (3, 0, 50)]);
        // What is past the end is nobody's, and nothing is nothing.
        assert_eq!(of(390, 1000), [(3, 40, 10)]);
        assert_eq!(of(400, 10), []);
        assert_eq!(of(u64::MAX, u64::MAX), []);
        assert_eq!(of(10, 0), []);
    }

    #[test]
    fn a_part_of_a_file_is_asked_for() {
        let url = HttpUrl::parse("http://seed.example:8080/pub/a%20film.mkv").unwrap();
        let request = String::from_utf8(request(&url, 16384, 32767, "BitSpring/1")).unwrap();
        assert_eq!(
            request,
            "GET /pub/a%20film.mkv HTTP/1.1\r\nHost: seed.example:8080\r\nUser-Agent: BitSpring/1\r\n\
             Accept: */*\r\nAccept-Encoding: identity\r\nRange: bytes=16384-32767\r\nConnection: keep-alive\r\n\r\n"
        );
    }

    fn said(text: &str) -> Result<Option<(Head, usize)>, Error> {
        head(text.as_bytes())
    }

    #[test]
    fn what_a_server_says_before_the_body_is_read() {
        let partial =
            "HTTP/1.1 206 Partial Content\r\ncontent-LENGTH: 100\r\nContent-Range: bytes 200-299/1000\r\n\r\nbody";
        let (head, length) = said(partial).unwrap().unwrap();
        assert_eq!(length, partial.len() - 4);
        let expected = Head { status: 206, length: Some(100), part: Some((200, 299)), ..Head::default() };
        assert_eq!(head, expected);
        // Not all of it yet: nothing, until there is.
        for cut in 0..length {
            assert_eq!(said(&partial[..cut]), Ok(None), "{cut}");
        }
        // The whole length not said; chunks; an old server, which hangs up after.
        let (head, _) = said("HTTP/1.0 206 OK\r\nContent-Range: bytes 0-0/*\r\nTransfer-Encoding: chunked\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!(head, Head { status: 206, part: Some((0, 0)), chunked: true, close: true, ..Head::default() });
        let (head, _) = said("HTTP/1.0 200 OK\r\nConnection: Keep-Alive\r\n\r\n").unwrap().unwrap();
        assert!(!head.close);
        let (head, _) = said("HTTP/1.1 200 OK\r\nConnection: te, Close\r\n\r\n").unwrap().unwrap();
        assert!(head.close);
        let (head, _) = said("HTTP/1.1 302 Found\r\nLocation:  https://other.example/a \r\n\r\n").unwrap().unwrap();
        assert_eq!((head.status, head.moved.as_deref()), (302, Some("https://other.example/a")));

        // What is not an answer of a web server, or says what cannot be.
        assert_eq!(said("SSH-2.0-OpenSSH\r\n"), Err(Error::NotHttp));
        assert_eq!(said("HT"), Ok(None));
        assert_eq!(said("HX"), Err(Error::NotHttp));
        for bad in [
            "HTTP/2 200 OK\r\n\r\n",
            "HTTP/1.1 20 OK\r\n\r\n",
            "HTTP/1.1 2000 OK\r\n\r\n",
            "HTTP/1.1 200 OK\r\nno colon here\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999\r\n\r\n",
            "HTTP/1.1 206 OK\r\nContent-Range: bytes 5-4/10\r\n\r\n",
            "HTTP/1.1 206 OK\r\nContent-Range: pieces 1-2/10\r\n\r\n",
        ] {
            assert_eq!(said(bad), Err(Error::NotHttp), "{bad}");
        }
        assert_eq!(said("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n"), Err(Error::TwoLengths));
        assert!(said("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\n").is_ok());
        assert_eq!(said("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n"), Err(Error::Encoded));
        assert_eq!(said("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"), Err(Error::Encoded));
        // And no more of it than may be is waited for.
        let long = format!("HTTP/1.1 200 OK\r\nX: {}", "x".repeat(LONGEST_HEAD));
        assert_eq!(said(&long), Err(Error::TooLong));
        assert_eq!(said(&format!("{long}\r\n\r\n")), Err(Error::TooLong));
    }

    #[test]
    fn what_was_asked_for_is_what_is_taken() {
        let head = |status, length, part| Head { status, length, part, ..Head::default() };
        let body = |framing, over| Ok(Answer::Body { framing, over });
        // The part asked for, said to be so.
        assert_eq!(answer(&head(206, Some(100), Some((200, 299))), 200, 299), body(Framing::Length, false));
        assert_eq!(answer(&head(206, None, Some((200, 299))), 200, 299), body(Framing::ToTheEnd, true));
        let chunked = Head { chunked: true, ..head(206, None, Some((200, 299))) };
        assert_eq!(answer(&chunked, 200, 299), body(Framing::Chunked, false));
        let closing = Head { close: true, ..head(206, Some(100), Some((200, 299))) };
        assert_eq!(answer(&closing, 200, 299), body(Framing::Length, true));
        // Another part, a part of another length, or no saying which part.
        for other in
            [head(206, Some(100), Some((0, 99))), head(206, Some(99), Some((200, 299))), head(206, Some(100), None)]
        {
            assert_eq!(answer(&other, 200, 299), Err(Error::AnotherPart));
        }
        // The whole file: the start of it is what was asked for, if the start was.
        assert_eq!(answer(&head(200, Some(1000), None), 0, 99), body(Framing::Length, true));
        assert_eq!(answer(&head(200, Some(100), None), 0, 99), body(Framing::Length, false));
        assert_eq!(answer(&head(200, None, None), 0, 99), body(Framing::ToTheEnd, true));
        assert_eq!(answer(&head(200, Some(50), None), 0, 99), Err(Error::AnotherPart));
        assert_eq!(answer(&head(200, Some(1000), None), 100, 199), Err(Error::NoRanges));
        // Elsewhere, or not at all.
        let moved = Head { moved: Some("/b".to_owned()), ..head(307, None, None) };
        assert_eq!(answer(&moved, 0, 9), Ok(Answer::Moved("/b".to_owned())));
        assert_eq!(answer(&head(301, None, None), 0, 9), Err(Error::MovedNowhere));
        for status in [404, 416, 500, 304, 204, 100] {
            assert_eq!(answer(&head(status, Some(10), Some((0, 9))), 0, 9), Err(Error::Status(status)));
        }
    }

    #[test]
    fn a_body_in_chunks_is_put_together() {
        let sent =
            b"4\r\nWiki\r\n6;name=value\r\npedia \r\nE  \r\nin \r\n\r\nchunks.\r\n0\r\nExpires: never\r\n\r\nnext";
        let whole = b"Wikipedia in \r\n\r\nchunks.";
        // All at once, and a byte at a time, and in every two pieces.
        let mut chunked = Chunked::default();
        let mut body = Vec::new();
        assert_eq!(chunked.feed(sent, &mut body), Ok(sent.len() - 4));
        assert!(chunked.ended() && body == whole);
        for cut in 0..sent.len() {
            let (mut chunked, mut body) = (Chunked::default(), Vec::new());
            let first = chunked.feed(&sent[..cut], &mut body).unwrap();
            let second = if chunked.ended() { 0 } else { chunked.feed(&sent[cut..], &mut body).unwrap() };
            assert_eq!((first + second, chunked.ended(), body.as_slice()), (sent.len() - 4, true, &whole[..]), "{cut}");
        }
        // Lines ended as some servers end them, and nothing after the last chunk.
        let (mut chunked, mut body) = (Chunked::default(), Vec::new());
        assert_eq!(chunked.feed(b"3\nabc\n0\n\n", &mut body), Ok(9));
        assert!(chunked.ended() && body == b"abc");

        // What is not chunks: no number, a number too great, no end of line after a
        // chunk, a line or a trailer with no end.
        for bad in [&b"\r\n"[..], b"xyz\r\n", b"FFFFFFFFFFFFFFFFF\r\n", b"1\r\nab", b"1\r\na\rb", b";\r\n"] {
            let (mut chunked, mut body) = (Chunked::default(), Vec::new());
            assert_eq!(chunked.feed(bad, &mut body), Err(Error::Chunks), "{bad:?}");
        }
        let mut chunked = Chunked::default();
        let line = [b"1;".to_vec(), vec![b'x'; LONGEST_CHUNK_LINE]].concat();
        assert_eq!(chunked.feed(&line, &mut Vec::new()), Err(Error::Chunks));
        let mut chunked = Chunked::default();
        let trailer = [b"0\r\n".to_vec(), vec![b'x'; LONGEST_TRAILER + 1]].concat();
        assert_eq!(chunked.feed(&trailer, &mut Vec::new()), Err(Error::Chunks));
    }

    #[test]
    fn whatever_a_server_sends_is_read_to_some_end() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut chance = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let words: [&[u8]; 12] = [
            b"HTTP/1.1 ",
            b"206 ",
            b"200 ",
            b"\r\n",
            b"Content-Length: ",
            b"Content-Range: bytes ",
            b"0-9/10",
            b"10",
            b"Transfer-Encoding: chunked",
            b": ",
            b"a\r\n",
            b"0\r\n\r\n",
        ];
        for _ in 0..20_000 {
            let mut bytes = Vec::new();
            for _ in 0..chance() % 12 {
                match chance() % 4 {
                    0 => bytes.push(chance() as u8),
                    _ => bytes.extend_from_slice(words[(chance() % 12) as usize]),
                }
            }
            if let Ok(Some((head, length))) = head(&bytes) {
                assert!(length <= bytes.len());
                let _ = answer(&head, chance() % 20, chance() % 20);
            }
            let (mut chunked, mut body) = (Chunked::default(), Vec::new());
            if let Ok(taken) = chunked.feed(&bytes, &mut body) {
                assert!(taken <= bytes.len() && body.len() <= bytes.len());
            }
        }
    }
}
