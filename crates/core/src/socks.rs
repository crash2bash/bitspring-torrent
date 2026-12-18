//! Going somewhere through a proxy: SOCKS5 (RFC 1928), let in by nothing or by a name
//! and a password (RFC 1929); or one of the web that is asked to `CONNECT` (RFC 9110,
//! 9.3.6), let in by nothing or by a name and a password said with what is asked
//! (RFC 7617).
//!
//! What is said to the proxy and how its answers read. Each answer of a SOCKS5 proxy
//! is of a length known before it is read, or said in its first bytes, so whoever has
//! the socket reads just so many and no more: what comes after the last of them is
//! not the proxy's but whoever we were taken to. One of the web answers in lines, the
//! last of them empty: it is read a byte at a time up to that line, for the same.

use std::net::{IpAddr, SocketAddr};

/// A proxy to go through, as `socks5://[name:password@]host[:port]` says it. With
/// `socks5h` in place of `socks5` it is the proxy that looks names up, and nobody
/// here is asked whose they are. With `http` it is one of the web, asked to
/// `CONNECT`; and with `httph` that, looking names up.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    pub host: String,
    pub port: u16,
    /// The name and the password it lets us in by, if it asks for them.
    pub login: Option<(Vec<u8>, Vec<u8>)>,
    /// Names are the proxy's to look up.
    pub names: bool,
    /// It is one of the web, asked to `CONNECT` ([`connect`]), and no SOCKS5 proxy.
    pub http: bool,
}

/// The password is nobody's to read in a log.
impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = match (self.http, self.names) {
            (false, false) => "socks5",
            (false, true) => "socks5h",
            (true, false) => "http",
            (true, true) => "httph",
        };
        let login = if self.login.is_some() { "…@" } else { "" };
        write!(f, "{scheme}://{login}{}:{}", self.host, self.port)
    }
}

/// The port a SOCKS5 proxy is at if its address names none.
pub const USUAL_PORT: u16 = 1080;
/// The port a proxy of the web is at if its address names none.
pub const USUAL_HTTP_PORT: u16 = 8080;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not the address of a proxy: socks5://, socks5h://, http:// or httph://, then where it is")]
    Address,
    #[error("a name or a password of more than 255 bytes, or a name of none")]
    Login,
    #[error("a name of more than 255 bytes, or of none, cannot be asked for")]
    Name,
    #[error("what answered is not a SOCKS5 proxy")]
    NotSocks,
    #[error("what answered is not a proxy of the web")]
    NotHttp,
    #[error("the proxy wants to be let in by something we have not")]
    NoWayIn,
    #[error("the proxy would not let us in by that name and password")]
    NotLetIn,
    #[error("the proxy could not take us there: {0}")]
    Failed(&'static str),
}

/// `%41` for `A`, as an address has what could not be written in it otherwise.
fn unpercent(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let hex = [bytes.next()?, bytes.next()?];
        out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
    }
    Some(out)
}

impl Proxy {
    pub fn parse(url: &str) -> Result<Proxy, Error> {
        let (scheme, rest) = url.trim().split_once("://").ok_or(Error::Address)?;
        let (http, names) = match scheme.to_ascii_lowercase().as_str() {
            "socks5" => (false, false),
            "socks5h" => (false, true),
            "http" => (true, false),
            "httph" => (true, true),
            _ => return Err(Error::Address),
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        // Nothing after where it is: an `@` there would be taken for the end of the
        // name and the password, and they given to whoever is named after it.
        if rest.contains(['/', '?', '#']) {
            return Err(Error::Address);
        }
        // The last `@`: a password may have one in it, and a host may not.
        let (login, at) = match rest.rsplit_once('@') {
            Some((login, at)) => (Some(login), at),
            None => (None, rest),
        };
        let login = match login {
            Some(login) => {
                let (name, password) = login.split_once(':').unwrap_or((login, ""));
                let (name, password) = (unpercent(name).ok_or(Error::Login)?, unpercent(password).ok_or(Error::Login)?);
                if name.is_empty() || name.len() > 255 || password.len() > 255 {
                    return Err(Error::Login);
                }
                Some((name, password))
            }
            None => None,
        };
        let (host, port) = match at.strip_prefix('[') {
            Some(rest) => {
                let (host, after) = rest.split_once(']').ok_or(Error::Address)?;
                (host, if after.is_empty() { None } else { Some(after.strip_prefix(':').ok_or(Error::Address)?) })
            }
            None => match at.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (at, None),
            },
        };
        let port = match port {
            Some(port) => port.parse().ok().filter(|port| *port != 0).ok_or(Error::Address)?,
            None if http => USUAL_HTTP_PORT,
            None => USUAL_PORT,
        };
        let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':');
        if host.is_empty() || host.len() > 255 || !host.chars().all(fits) {
            return Err(Error::Address);
        }
        Ok(Proxy { host: host.to_owned(), port, login, names, http })
    }

    /// The address as others read it (`reqwest`, a browser): with nothing after the
    /// name of the kind of proxy that only this engine reads, and with the name and
    /// the password written so that they can be in an address.
    pub fn address(&self) -> String {
        let scheme = match (self.http, self.names) {
            (true, _) => "http",
            (false, false) => "socks5",
            (false, true) => "socks5h",
        };
        let mut login = String::new();
        if let Some((name, password)) = &self.login {
            for (part, ends) in [(name, ':'), (password, '@')] {
                for byte in part {
                    match byte {
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                            login.push(*byte as char)
                        }
                        other => login.push_str(&format!("%{other:02X}")),
                    }
                }
                login.push(ends);
            }
        }
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("{scheme}://{login}{host}:{}", self.port)
    }
}

/// Where the proxy is asked to take us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum To<'a> {
    Addr(SocketAddr),
    /// By a name, which is the proxy's to look up.
    Name(&'a str, u16),
}

const VERSION: u8 = 5;
const NOTHING: u8 = 0;
const LOGIN: u8 = 2;

/// By what the proxy let us in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// By nothing: what is asked next is to be taken somewhere.
    Open,
    /// By a name and a password, which it is to be given now.
    Login,
}

/// What is said first: by what we can be let in. Two bytes are said back.
pub fn greeting(proxy: &Proxy) -> Vec<u8> {
    match proxy.login {
        Some(_) => vec![VERSION, 2, NOTHING, LOGIN],
        None => vec![VERSION, 1, NOTHING],
    }
}

/// What the proxy chose of what the greeting offered.
pub fn chosen(proxy: &Proxy, answer: [u8; 2]) -> Result<Way, Error> {
    match answer {
        [VERSION, NOTHING] => Ok(Way::Open),
        // Only if it was offered: one that asks for what was not is not the proxy
        // this is the name and password of.
        [VERSION, LOGIN] if proxy.login.is_some() => Ok(Way::Login),
        [VERSION, _] => Err(Error::NoWayIn),
        _ => Err(Error::NotSocks),
    }
}

/// The name and the password, for a proxy that chose to be given them. Two bytes
/// are said back. Nothing, of a proxy that has none. Each is said with its length
/// in a byte before it, so neither is longer than that says, whoever made the
/// [`Proxy`]; a password of nothing is said as it is, as others say it, though the
/// RFC has it of a byte at least.
pub fn login(proxy: &Proxy) -> Result<Vec<u8>, Error> {
    let Some((name, password)) = &proxy.login else { return Ok(Vec::new()) };
    let (Ok(name_is @ 1..), Ok(password_is)) = (u8::try_from(name.len()), u8::try_from(password.len())) else {
        return Err(Error::Login);
    };
    let mut said = vec![1, name_is];
    said.extend_from_slice(name);
    said.push(password_is);
    said.extend_from_slice(password);
    Ok(said)
}

pub fn let_in(answer: [u8; 2]) -> Result<(), Error> {
    match answer {
        [1, 0] => Ok(()),
        [1, _] => Err(Error::NotLetIn),
        _ => Err(Error::NotSocks),
    }
}

/// Asks to be taken somewhere. What is said back begins with four bytes, which
/// [`taken`] reads.
pub fn take_us(to: To<'_>) -> Result<Vec<u8>, Error> {
    const CONNECT: u8 = 1;
    let mut said = vec![VERSION, CONNECT, 0];
    let port = match to {
        To::Addr(SocketAddr::V4(addr)) => {
            said.push(1);
            said.extend_from_slice(&addr.ip().octets());
            addr.port()
        }
        To::Addr(SocketAddr::V6(addr)) => {
            // One that is an IPv4 address written as an IPv6 one is asked for as what it is.
            match addr.ip().to_ipv4_mapped() {
                Some(v4) => {
                    said.push(1);
                    said.extend_from_slice(&v4.octets());
                }
                None => {
                    said.push(4);
                    said.extend_from_slice(&addr.ip().octets());
                }
            }
            addr.port()
        }
        To::Name(name, port) => {
            // What is an address written out is asked for as one: a proxy need not
            // know that a name may be that.
            if let Ok(ip) = name.parse::<IpAddr>() {
                return take_us(To::Addr(SocketAddr::new(ip, port)));
            }
            if name.is_empty() || name.len() > 255 {
                return Err(Error::Name);
            }
            said.extend_from_slice(&[3, name.len() as u8]);
            said.extend_from_slice(name.as_bytes());
            port
        }
    };
    said.extend_from_slice(&port.to_be_bytes());
    Ok(said)
}

/// How much more of the proxy's answer there is to read, after its first four bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rest {
    /// So many bytes: where the proxy went from, which is nothing to us.
    Bytes(usize),
    /// One byte, and then as many as it says and two more.
    Counted,
}

/// Reads the first four bytes of what the proxy says of taking us somewhere: whether
/// it did, and how much more of its answer is to be read before what comes is from
/// where we were taken.
pub fn taken(head: [u8; 4]) -> Result<Rest, Error> {
    let [VERSION, reply, _, kind] = head else { return Err(Error::NotSocks) };
    match reply {
        0 => {}
        1 => return Err(Error::Failed("it failed")),
        2 => return Err(Error::Failed("it is not allowed to")),
        3 => return Err(Error::Failed("the network cannot be reached")),
        4 => return Err(Error::Failed("the host cannot be reached")),
        5 => return Err(Error::Failed("nothing listens there")),
        6 => return Err(Error::Failed("it is too far")),
        7 => return Err(Error::Failed("it does not take anybody anywhere")),
        8 => return Err(Error::Failed("it does not know that kind of address")),
        _ => return Err(Error::Failed("it did not say why")),
    }
    match kind {
        1 => Ok(Rest::Bytes(4 + 2)),
        4 => Ok(Rest::Bytes(16 + 2)),
        3 => Ok(Rest::Counted),
        _ => Err(Error::NotSocks),
    }
}

/// What is said to a proxy of the web, and what is made of what it says.
pub mod connect {
    use std::net::{IpAddr, SocketAddr};

    use super::{Error, Proxy, To};

    /// No more of an answer than this is read for its end: one that goes on longer
    /// is no answer to what was asked.
    pub const LONGEST_ANSWER: usize = 8 * 1024;

    /// Asks to be taken somewhere. What is said back is lines, the last of them
    /// empty ([`answered`] reads it, whole and no further).
    pub fn take_us(proxy: &Proxy, to: To<'_>) -> Result<Vec<u8>, Error> {
        let there = match to {
            To::Addr(addr) => match addr {
                // One that is an IPv4 address written as an IPv6 one is asked for as what it is.
                SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
                    Some(v4) => format!("{v4}:{}", v6.port()),
                    None => format!("[{}]:{}", v6.ip(), v6.port()),
                },
                SocketAddr::V4(v4) => v4.to_string(),
            },
            To::Name(name, port) => match name.parse::<IpAddr>() {
                Ok(ip) => return take_us(proxy, To::Addr(SocketAddr::new(ip, port))),
                // Nothing in a name that would end the line it is said in, or be
                // taken for the end of it.
                Err(_) => {
                    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
                    if name.is_empty() || name.len() > 255 || !name.chars().all(fits) {
                        return Err(Error::Name);
                    }
                    format!("{name}:{port}")
                }
            },
        };
        let mut said = format!("CONNECT {there} HTTP/1.1\r\nHost: {there}\r\n");
        if let Some((name, password)) = &proxy.login {
            // The name ends at the first colon: one with a colon in it would be
            // another name and the rest of it a password.
            if name.is_empty() || name.contains(&b':') {
                return Err(Error::Login);
            }
            let both = [&name[..], b":", &password[..]].concat();
            said.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64(&both)));
        }
        said.push_str("\r\n");
        Ok(said.into_bytes())
    }

    /// Whether what was read so far of the proxy's answer is all of it: it ends
    /// with an empty line.
    pub fn whole(answer: &[u8]) -> bool {
        answer.ends_with(b"\r\n\r\n")
    }

    /// Reads the proxy's answer: whether it took us. After one that did, what comes
    /// is from where we were taken.
    pub fn answered(answer: &[u8]) -> Result<(), Error> {
        let line = answer.split(|byte| *byte == b'\r').next().unwrap_or_default();
        let line = std::str::from_utf8(line).map_err(|_| Error::NotHttp)?;
        let mut parts = line.split(' ');
        let (version, status) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        if !version.starts_with("HTTP/1.") || status.len() != 3 {
            return Err(Error::NotHttp);
        }
        match status.parse::<u16>().map_err(|_| Error::NotHttp)? {
            200..=299 => Ok(()),
            407 => Err(Error::NotLetIn),
            403 | 405 => Err(Error::Failed("it is not allowed to")),
            404 | 502 | 503 => Err(Error::Failed("the host cannot be reached")),
            504 => Err(Error::Failed("it is too far")),
            _ => Err(Error::Failed("it did not say why")),
        }
    }

    /// Bytes in the sixty-four letters a name and a password are said in.
    fn base64(bytes: &[u8]) -> String {
        const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for three in bytes.chunks(3) {
            let all = three.iter().fold(0u32, |all, byte| all << 8 | u32::from(*byte)) << (8 * (3 - three.len()));
            for letter in 0..4 {
                match letter <= three.len() {
                    true => out.push(LETTERS[(all >> (18 - 6 * letter) & 63) as usize] as char),
                    false => out.push('='),
                }
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_proxy_of_the_web_is_asked_to_take_us_and_says_whether_it_did() {
            let open = Proxy::parse("http://proxy.example").unwrap();
            let named = Proxy::parse("httph://Aladdin:open%20sesame@proxy.example:3128").unwrap();
            assert_eq!((open.port, open.http, open.names), (super::super::USUAL_HTTP_PORT, true, false));
            assert_eq!((named.port, named.http, named.names), (3128, true, true));
            assert_eq!(format!("{named:?}"), "httph://…@proxy.example:3128");
            // As others read it: `http`, whoever looks names up.
            assert_eq!(named.address(), "http://Aladdin:open%20sesame@proxy.example:3128");
            assert_eq!(Proxy::parse("socks5h://[2001:db8::1]").unwrap().address(), "socks5h://[2001:db8::1]:1080");

            let said = |proxy: &Proxy, to| String::from_utf8(take_us(proxy, to).unwrap()).unwrap();
            let v4 = said(&open, To::Addr("203.0.113.7:6881".parse().unwrap()));
            assert_eq!(v4, "CONNECT 203.0.113.7:6881 HTTP/1.1\r\nHost: 203.0.113.7:6881\r\n\r\n");
            assert_eq!(said(&open, To::Addr("[::ffff:203.0.113.7]:6881".parse().unwrap())), v4);
            assert_eq!(said(&open, To::Name("203.0.113.7", 6881)), v4);
            let v6 = said(&open, To::Addr("[2001:db8::1]:80".parse().unwrap()));
            assert!(v6.starts_with("CONNECT [2001:db8::1]:80 HTTP/1.1\r\n"), "{v6}");
            // The name and the password of RFC 7617's own example.
            let by_name = said(&named, To::Name("tracker.example", 443));
            let wanted = "CONNECT tracker.example:443 HTTP/1.1\r\nHost: tracker.example:443\r\n\
                Proxy-Authorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==\r\n\r\n";
            assert_eq!(by_name, wanted);
            // Nothing that would be another line of what is asked, or another name.
            assert_eq!(take_us(&open, To::Name("a\r\nHost: b", 80)), Err(Error::Name));
            assert_eq!(take_us(&open, To::Name("", 80)), Err(Error::Name));
            let colon = Proxy { login: Some((b"na:me".to_vec(), b"word".to_vec())), ..open.clone() };
            assert_eq!(take_us(&colon, To::Name("tracker.example", 80)), Err(Error::Login));
            assert_eq!(
                (base64(b""), base64(b"f"), base64(b"fo"), base64(b"foo")),
                ("".into(), "Zg==".into(), "Zm8=".into(), "Zm9v".into())
            );

            assert!(!whole(b"HTTP/1.1 200 Connection established\r\n"));
            assert!(whole(b"HTTP/1.1 200 Connection established\r\nVia: 1.1 proxy\r\n\r\n"));
            assert_eq!(answered(b"HTTP/1.1 200 Connection established\r\n\r\n"), Ok(()));
            assert_eq!(answered(b"HTTP/1.0 200 OK\r\n\r\n"), Ok(()));
            assert_eq!(answered(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n"), Err(Error::NotLetIn));
            assert_eq!(answered(b"HTTP/1.1 403 Forbidden\r\n\r\n"), Err(Error::Failed("it is not allowed to")));
            assert!(matches!(answered(b"HTTP/1.1 502 Bad Gateway\r\n\r\n"), Err(Error::Failed(_))));
            // What answers otherwise is something else: a SOCKS5 proxy, say.
            assert_eq!(answered(&[5, 0xff]), Err(Error::NotHttp));
            assert_eq!(answered(b"SSH-2.0-OpenSSH\r\n"), Err(Error::NotHttp));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_is_read_from_its_address() {
        let plain = Proxy::parse("socks5://127.0.0.1:9050").unwrap();
        assert_eq!((plain.host.as_str(), plain.port, &plain.login, plain.names), ("127.0.0.1", 9050, &None, false));
        let named = Proxy::parse(" SOCKS5H://us%65r:p%40ss:w@rd@proxy.example/ ").unwrap();
        assert_eq!((named.host.as_str(), named.port, named.names), ("proxy.example", USUAL_PORT, true));
        assert_eq!(named.login, Some((b"user".to_vec(), b"p@ss:w@rd".to_vec())));
        let v6 = Proxy::parse("socks5://only-a-name@[2001:db8::1]:1081").unwrap();
        assert_eq!((v6.host.as_str(), v6.port), ("2001:db8::1", 1081));
        assert_eq!(v6.login, Some((b"only-a-name".to_vec(), Vec::new())));
        // The password is not shown with the rest.
        assert_eq!(format!("{named:?}"), "socks5h://…@proxy.example:1080");
        assert_eq!(format!("{plain:?}"), "socks5://127.0.0.1:9050");
        for not_one in [
            "",
            "proxy.example:1080",
            "https://proxy.example:8080",
            "socks4://proxy.example",
            "socks5://",
            "socks5://proxy.example:0",
            "socks5://proxy.example:port",
            "socks5://proxy example",
            "socks5://[::1]1080",
            "socks5://[::1",
            "socks5://proxy.example/path",
            // The name and the password are before where it is, and nowhere after.
            "socks5://name:word@proxy.example:1080/at@another.example",
            "socks5://name:word@proxy.example?at@another.example",
            "socks5://name:word@proxy.example#@another.example",
        ] {
            assert_eq!(Proxy::parse(not_one), Err(Error::Address), "{not_one:?}");
        }
        let long = "n".repeat(256);
        for no_login in
            [":word@proxy.example".to_owned(), format!("{long}@proxy.example"), "a%zz@proxy.example".to_owned()]
        {
            assert_eq!(Proxy::parse(&format!("socks5://{no_login}")), Err(Error::Login), "{no_login:?}");
        }
    }

    #[test]
    fn a_proxy_is_greeted_and_let_us_in_by_what_it_chose_of_what_was_offered() {
        let open = Proxy::parse("socks5://proxy.example").unwrap();
        let named = Proxy::parse("socks5://name:word@proxy.example").unwrap();
        assert_eq!(greeting(&open), [5, 1, 0]);
        assert_eq!(greeting(&named), [5, 2, 0, 2]);
        assert_eq!(chosen(&open, [5, 0]), Ok(Way::Open));
        assert_eq!(chosen(&named, [5, 0]), Ok(Way::Open));
        assert_eq!(chosen(&named, [5, 2]), Ok(Way::Login));
        // What was not offered is not taken; and nothing we have is `0xff`.
        assert_eq!(chosen(&open, [5, 2]), Err(Error::NoWayIn));
        assert_eq!(chosen(&named, [5, 0xff]), Err(Error::NoWayIn));
        // What answers otherwise is something else: a web server, say.
        assert_eq!(chosen(&open, *b"HT"), Err(Error::NotSocks));
        assert_eq!(chosen(&open, [4, 0]), Err(Error::NotSocks));

        assert_eq!(login(&named).unwrap(), [&[1, 4][..], b"name", &[4], b"word"].concat());
        assert!(login(&open).unwrap().is_empty());
        // One made by hand, with what no length in a byte can say, is not said at all.
        for (name, password) in [(256, 4), (4, 256), (0, 4)] {
            let wrong = Proxy { login: Some((vec![b'n'; name], vec![b'w'; password])), ..named.clone() };
            assert_eq!(login(&wrong), Err(Error::Login));
        }
        let no_password = Proxy { login: Some((b"name".to_vec(), Vec::new())), ..named.clone() };
        assert_eq!(login(&no_password).unwrap(), [&[1, 4][..], b"name", &[0]].concat());
        assert_eq!(let_in([1, 0]), Ok(()));
        assert_eq!(let_in([1, 1]), Err(Error::NotLetIn));
        assert_eq!(let_in([5, 0]), Err(Error::NotSocks));
    }

    #[test]
    fn it_is_asked_to_take_us_to_an_address_or_to_a_name() {
        let v4 = take_us(To::Addr("203.0.113.7:6881".parse().unwrap())).unwrap();
        assert_eq!(v4, [5, 1, 0, 1, 203, 0, 113, 7, 0x1a, 0xe1]);
        let v6 = take_us(To::Addr("[2001:db8::1]:80".parse().unwrap())).unwrap();
        assert_eq!((&v6[..4], v6.len(), &v6[20..]), (&[5, 1, 0, 4][..], 22, &[0, 80][..]));
        // An IPv4 address in the clothes of an IPv6 one is asked for as it is.
        assert_eq!(take_us(To::Addr("[::ffff:203.0.113.7]:6881".parse().unwrap())).unwrap(), v4);
        let name = take_us(To::Name("tracker.example", 443)).unwrap();
        assert_eq!(name, [&[5, 1, 0, 3, 15][..], b"tracker.example", &[1, 0xbb]].concat());
        // A name that is an address written out is asked for as the address.
        assert_eq!(take_us(To::Name("203.0.113.7", 6881)).unwrap(), v4);
        assert_eq!(take_us(To::Name("", 80)), Err(Error::Name));
        assert_eq!(take_us(To::Name(&"n".repeat(256), 80)), Err(Error::Name));
        assert_eq!(take_us(To::Name(&"n".repeat(255), 80)).unwrap().len(), 5 + 255 + 2);
    }

    #[test]
    fn its_answer_says_whether_it_took_us_and_how_much_more_of_it_there_is() {
        assert_eq!(taken([5, 0, 0, 1]), Ok(Rest::Bytes(6)));
        assert_eq!(taken([5, 0, 0, 4]), Ok(Rest::Bytes(18)));
        assert_eq!(taken([5, 0, 0, 3]), Ok(Rest::Counted));
        assert_eq!(taken([5, 0, 0, 9]), Err(Error::NotSocks));
        assert_eq!(taken([4, 0, 0, 1]), Err(Error::NotSocks));
        assert_eq!(taken([5, 5, 0, 1]), Err(Error::Failed("nothing listens there")));
        assert_eq!(taken([5, 2, 0, 1]), Err(Error::Failed("it is not allowed to")));
        assert_eq!(taken([5, 0x7f, 0, 1]), Err(Error::Failed("it did not say why")));
        // Whatever four bytes there are, it is one or the other.
        for a in 0..=255u8 {
            for b in [0, 1, 3, 4, 5, 255] {
                let _ = taken([5, a, 0, b]);
                let _ = taken([a, b, a, b]);
            }
        }
    }
}
