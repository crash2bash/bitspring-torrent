//! Going somewhere through a proxy: SOCKS5 (RFC 1928), let in by nothing or by a name
//! and a password (RFC 1929).
//!
//! What is said to the proxy and how its answers read. Each answer is of a length
//! known before it is read, or said in its first bytes, so whoever has the socket
//! reads just so many and no more: what comes after the last of them is not the
//! proxy's but whoever we were taken to.

use std::net::{IpAddr, SocketAddr};

/// A proxy to go through, as `socks5://[name:password@]host[:port]` says it. With
/// `socks5h` in place of `socks5` it is the proxy that looks names up, and nobody
/// here is asked whose they are.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    pub host: String,
    pub port: u16,
    /// The name and the password it lets us in by, if it asks for them.
    pub login: Option<(Vec<u8>, Vec<u8>)>,
    /// Names are the proxy's to look up.
    pub names: bool,
}

/// The password is nobody's to read in a log.
impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = if self.names { "socks5h" } else { "socks5" };
        let login = if self.login.is_some() { "…@" } else { "" };
        write!(f, "{scheme}://{login}{}:{}", self.host, self.port)
    }
}

/// The port a proxy is at if its address names none.
pub const USUAL_PORT: u16 = 1080;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not the address of a SOCKS5 proxy")]
    Address,
    #[error("a name or a password of more than 255 bytes, or a name of none")]
    Login,
    #[error("a name of more than 255 bytes, or of none, cannot be asked for")]
    Name,
    #[error("what answered is not a SOCKS5 proxy")]
    NotSocks,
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
        let names = match () {
            () if scheme.eq_ignore_ascii_case("socks5") => false,
            () if scheme.eq_ignore_ascii_case("socks5h") => true,
            () => return Err(Error::Address),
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
            None => USUAL_PORT,
        };
        let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':');
        if host.is_empty() || host.len() > 255 || !host.chars().all(fits) {
            return Err(Error::Address);
        }
        Ok(Proxy { host: host.to_owned(), port, login, names })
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
            "http://proxy.example:8080",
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
