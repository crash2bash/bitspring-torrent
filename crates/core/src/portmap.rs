//! A port of the router's, asked for so that peers can come: NAT-PMP (RFC 6886) and UPnP
//! (the Internet Gateway Device of the UPnP Forum), the bytes to send and the reading of
//! what comes back, with nothing sent from here.
//!
//! A machine behind a router can go to peers, and no peer can come to it, unless the
//! router is asked to let them: to send on what comes to a port of its own. A router is
//! asked in one of two ways. NAT-PMP is a packet of twelve bytes to the router itself.
//! UPnP is a search of the network for whatever says it is a gateway, a description
//! fetched from where that says, and a letter in XML to where the description says.
//!
//! The first is said to the router, and the answer is the router's if it comes from
//! there. The second is said to everybody, and anybody on the network may answer: so an
//! answer is believed only about the machine it came from, which must be on a network of
//! somebody's own, and everything it leads to must be at that machine still. What a
//! stranger on the network can then do is what it could do anyway: be asked something,
//! by a machine beside it.

use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};

use crate::{
    reach::{Reach, Trust, reach},
    tracker::HttpUrl,
    webseed,
};

/// Where a router listens for NAT-PMP.
pub const NATPMP_PORT: u16 = 5351;
/// Where everybody on a network listens for searches (SSDP).
pub const SSDP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
/// What is searched for: a gateway, or what in a gateway lets ports through. A device of
/// the second version answers to the first.
pub const TARGETS: [&str; 4] = [
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];
/// What a gateway says when it lets ports through only for ever, and was asked for a while.
pub const ONLY_FOR_EVER: u16 = 725;
/// The longest the description of a device, or its answer to a letter, is read.
pub const LONGEST_ANSWER: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Udp,
    Tcp,
}

impl Protocol {
    fn name(self) -> &'static str {
        match self {
            Protocol::Udp => "UDP",
            Protocol::Tcp => "TCP",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not an answer to what was asked")]
    NotAnAnswer,
    #[error("the router will not: it says {0}")]
    Refused(u16),
    #[error("the gateway will not: it says {0}")]
    Gateway(u16),
    #[error("the gateway answers {0}")]
    Status(u16),
}

/// Whether a router of ours could be at this address: on a network of somebody's own,
/// which is where this machine is if it has a router to ask. On this machine only where
/// everything is tried on one. Never where anybody is, and never on the wire, where
/// what answers to an address is not a router.
pub fn a_router(ip: IpAddr, trust: Trust) -> bool {
    match reach(ip) {
        Reach::Private => true,
        Reach::Here => trust.this_machine,
        Reach::Link | Reach::World | Reach::Nowhere => false,
    }
}

/// Asks a router, by NAT-PMP, what address the world knows it by.
pub fn natpmp_address() -> [u8; 2] {
    [0, 0]
}

/// Asks a router, by NAT-PMP, to send on what comes to its port `external` to our port
/// `internal`, for `lifetime` seconds: or, with a lifetime of none, to stop.
pub fn natpmp_map(protocol: Protocol, internal: u16, external: u16, lifetime: u32) -> [u8; 12] {
    let op = match protocol {
        Protocol::Udp => 1,
        Protocol::Tcp => 2,
    };
    let (i, e, l) = (internal.to_be_bytes(), external.to_be_bytes(), lifetime.to_be_bytes());
    [0, op, 0, 0, i[0], i[1], e[0], e[1], l[0], l[1], l[2], l[3]]
}

/// What a router answers by NAT-PMP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NatPmp {
    /// The address the world knows it by.
    Address(Ipv4Addr),
    /// A port is let through, for so many seconds: `external` is the router's, and need
    /// not be the one asked for.
    Mapped { protocol: Protocol, internal: u16, external: u16, lifetime: u32 },
}

pub fn natpmp_answer(bytes: &[u8]) -> Result<NatPmp, Error> {
    // The version, what was asked with 128 added, and how it went.
    let [0, op @ 128..=130, high, low, rest @ ..] = bytes else { return Err(Error::NotAnAnswer) };
    match u16::from_be_bytes([*high, *low]) {
        0 => {}
        refused => return Err(Error::Refused(refused)),
    }
    // Then for how long the router has been up, which nothing here goes by.
    match (*op, rest) {
        (128, [_, _, _, _, a, b, c, d, ..]) => Ok(NatPmp::Address(Ipv4Addr::new(*a, *b, *c, *d))),
        (129 | 130, [_, _, _, _, i0, i1, e0, e1, l0, l1, l2, l3, ..]) => Ok(NatPmp::Mapped {
            protocol: if *op == 129 { Protocol::Udp } else { Protocol::Tcp },
            internal: u16::from_be_bytes([*i0, *i1]),
            external: u16::from_be_bytes([*e0, *e1]),
            lifetime: u32::from_be_bytes([*l0, *l1, *l2, *l3]),
        }),
        _ => Err(Error::NotAnAnswer),
    }
}

/// What is said to everybody on a network to find the gateways on it (SSDP).
pub fn search(target: &str, to: SocketAddrV4) -> Vec<u8> {
    format!("M-SEARCH * HTTP/1.1\r\nHOST: {to}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {target}\r\n\r\n").into_bytes()
}

/// The lines of something said the way HTTP says things, after the first: each a name
/// and what goes with it.
fn said(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.split("\r\n").skip(1).filter_map(|line| line.split_once(':')).map(|(name, value)| (name.trim(), value.trim()))
}

/// Where the description of a gateway is, by its answer to a search: if it is an answer,
/// of a gateway, and says the description is at the machine the answer came from, which
/// is one a router of ours could be.
pub fn found(packet: &[u8], from: IpAddr, trust: Trust) -> Option<String> {
    let text = std::str::from_utf8(packet).ok()?;
    let first = text.split("\r\n").next()?;
    let mut words = first.split_ascii_whitespace();
    if !words.next()?.starts_with("HTTP/1.") || words.next()? != "200" {
        return None;
    }
    let of = |name: &str| said(text).find(|(said, _)| said.eq_ignore_ascii_case(name)).map(|(_, value)| value);
    let what = of("st")?;
    if !["InternetGatewayDevice", "WANIPConnection", "WANPPPConnection"].iter().any(|kind| what.contains(kind)) {
        return None;
    }
    let location = of("location")?;
    there(location, from, trust).then(|| location.to_owned())
}

/// Whether an address of a web server is at this machine of the network, asked in the
/// open as these are, and the machine one a router of ours could be.
fn there(url: &str, at: IpAddr, trust: Trust) -> bool {
    let Some(parsed) = HttpUrl::parse(url) else { return false };
    !parsed.secure && parsed.host.parse::<IpAddr>().is_ok_and(|host| host == at) && a_router(at, trust)
}

/// What a name in XML is called, whatever it is said to be of (`u:errorCode`).
fn called(name: &str) -> &str {
    let name = name.trim();
    name.rsplit(':').next().unwrap_or(name)
}

/// The first thing in XML that is called `name`, whatever it is said to be of and
/// whatever else its opening says: what is inside it, and what comes after it. This
/// reads no more of XML than a gateway writes: nothing called `name` inside another
/// called the same, which nothing asked for here is.
fn element<'a>(text: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let mut from = 0;
    while let Some(at) = text[from..].find('<') {
        let opening = &text[from + at + 1..];
        let end = opening.find('>')?;
        let (opening, inside) = (&opening[..end], from + at + 1 + end + 1);
        from = inside;
        // The end of something else, a note, or what says this is XML.
        if opening.starts_with(['/', '?', '!']) {
            continue;
        }
        let of = opening.trim_end_matches('/').split_ascii_whitespace().next().unwrap_or("");
        if called(of) != name {
            continue;
        }
        if opening.ends_with('/') {
            return Some(("", &text[inside..]));
        }
        let mut look = inside;
        while let Some(at) = text[look..].find("</") {
            let closing = &text[look + at + 2..];
            let end = closing.find('>')?;
            if called(&closing[..end]) == name {
                return Some((&text[inside..look + at], &closing[end + 1..]));
            }
            look += at + 2 + end + 1;
        }
        return None;
    }
    None
}

/// What is inside the first thing called `name`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    element(text, name).map(|(inside, _)| inside.trim())
}

/// What in a gateway lets ports through, and where it is written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// What it calls itself: `urn:schemas-upnp-org:service:WANIPConnection:1`.
    pub kind: String,
    /// Where letters to it go.
    pub control: String,
}

/// The most of what a gateway says lets ports through that is looked at, and tried.
const MOST_SERVICES: usize = 64;
pub const MOST_TRIED: usize = 4;

/// Finds in the description of a device, fetched from `location`, whatever lets ports
/// through: the likeliest to work first, and no more than a few. Where its letters go
/// must be at the machine the description came from.
pub fn services(description: &[u8], location: &str) -> Vec<Service> {
    let text = String::from_utf8_lossy(description);
    let Some(Ok(at)) = HttpUrl::parse(location).map(|location| location.host.parse::<IpAddr>()) else {
        return Vec::new();
    };
    let same = |url: &str| HttpUrl::parse(url).is_some_and(|url| !url.secure && url.host.parse() == Ok(at));
    // Where the addresses in it are counted from, if it says, and says somewhere on the
    // same machine: descriptions of old say so, and those since are not to.
    let base = tag(&text, "URLBase").filter(|base| same(base)).unwrap_or(location);
    let mut found: Vec<(usize, Service)> = Vec::new();
    let mut rest = &text[..];
    for _ in 0..MOST_SERVICES {
        let Some((one, after)) = element(rest, "service") else { break };
        rest = after;
        let (Some(kind), Some(control)) = (tag(one, "serviceType"), tag(one, "controlURL")) else { continue };
        // The connection as IP has it before the one as PPP has it, and the later
        // version before the earlier: a gateway may have one that is not the one in use.
        let Some(order) = TARGETS[1..].iter().position(|target| *target == kind) else { continue };
        let control = control.replace("&amp;", "&");
        let Some(control) = webseed::moved(base, &control).filter(|control| same(control)) else { continue };
        let service = Service { kind: kind.to_owned(), control };
        if !found.iter().any(|(_, before)| *before == service) {
            found.push((order, service));
        }
    }
    found.sort_by_key(|(order, _)| *order);
    found.into_iter().map(|(_, service)| service).take(MOST_TRIED).collect()
}

/// What is written between `<` and `>` as it is: nothing of ours has any of these, and
/// nothing of anybody else's is written.
fn plain(text: &str) -> bool {
    !text.contains(['<', '>', '&', '"', '\r', '\n'])
}

/// A letter to a gateway: `action`, with what goes with it, to what lets ports through.
/// The whole of what is sent. Nothing, where what goes in it would not be read as it is.
pub fn letter(service: &Service, action: &str, with: &[(&str, String)], agent: &str) -> Option<Vec<u8>> {
    let url = HttpUrl::parse(&service.control)?;
    if !plain(&service.kind) || !plain(action) || !with.iter().all(|(name, value)| plain(name) && plain(value)) {
        return None;
    }
    let mut body = String::from("<?xml version=\"1.0\"?>\r\n");
    body.push_str("<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" ");
    body.push_str("s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>");
    body.push_str(&format!("<u:{action} xmlns:u=\"{}\">", service.kind));
    for (name, value) in with {
        body.push_str(&format!("<{name}>{value}</{name}>"));
    }
    body.push_str(&format!("</u:{action}></s:Body></s:Envelope>\r\n"));
    let mut letter = format!("POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {agent}\r\n", url.path, url.host_line());
    letter.push_str("Content-Type: text/xml; charset=\"utf-8\"\r\n");
    letter.push_str(&format!("SOAPAction: \"{}#{action}\"\r\n", service.kind));
    letter.push_str(&format!("Connection: close\r\nContent-Length: {}\r\n\r\n", body.len()));
    letter.push_str(&body);
    Some(letter.into_bytes())
}

/// What goes with `AddPortMapping`: what comes to the gateway's `port` is to be sent on
/// to the same port at `to`, which is us, for `lease` seconds, or for ever if none.
pub fn to_add(protocol: Protocol, port: u16, to: Ipv4Addr, lease: u32, what: &str) -> Vec<(&'static str, String)> {
    vec![
        ("NewRemoteHost", String::new()),
        ("NewExternalPort", port.to_string()),
        ("NewProtocol", protocol.name().to_owned()),
        ("NewInternalPort", port.to_string()),
        ("NewInternalClient", to.to_string()),
        ("NewEnabled", "1".to_owned()),
        ("NewPortMappingDescription", what.to_owned()),
        ("NewLeaseDuration", lease.to_string()),
    ]
}

/// What goes with `DeletePortMapping`.
pub fn to_delete(protocol: Protocol, port: u16) -> Vec<(&'static str, String)> {
    vec![
        ("NewRemoteHost", String::new()),
        ("NewExternalPort", port.to_string()),
        ("NewProtocol", protocol.name().to_owned()),
    ]
}

/// Why a gateway would not, by what it said in not doing so.
fn would_not(status: u16, text: &str) -> Error {
    // By number, where it says why.
    match (status, tag(text, "errorCode").and_then(|code| code.parse().ok())) {
        (500, Some(code)) => Error::Gateway(code),
        _ => Error::Status(status),
    }
}

/// What a gateway made of a letter asking for `action`: that it did as asked, and the
/// address the world knows it by if that was what was asked (`GetExternalIPAddress`).
/// That it did is what it says in answer to that action, and nothing else that is said
/// with a `200`: a page of the gateway's own, where letters no longer go.
pub fn answer(action: &str, status: u16, body: &[u8]) -> Result<Option<Ipv4Addr>, Error> {
    let text = String::from_utf8_lossy(body);
    if status != 200 {
        return Err(would_not(status, &text));
    }
    match element(&text, &format!("{action}Response")) {
        Some((said, _)) => Ok(tag(said, "NewExternalIPAddress").and_then(|address| address.parse().ok())),
        None => Err(Error::NotAnAnswer),
    }
}

/// Whom a gateway sends a port of its on to, and to which port of theirs: its answer to
/// `GetSpecificPortMappingEntry`, which is asked with what goes with `DeletePortMapping`.
/// A port is one of ours to give back only if it is sent on to us: a gateway is told
/// which port to stop sending on, and not whose.
pub fn sent_on_to(status: u16, body: &[u8]) -> Result<(Ipv4Addr, u16), Error> {
    let text = String::from_utf8_lossy(body);
    if status != 200 {
        return Err(would_not(status, &text));
    }
    let (said, _) = element(&text, "GetSpecificPortMappingEntryResponse").ok_or(Error::NotAnAnswer)?;
    let to = tag(said, "NewInternalClient").and_then(|to| to.parse().ok());
    let port = tag(said, "NewInternalPort").and_then(|port| port.parse().ok());
    to.zip(port).ok_or(Error::NotAnAnswer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: Trust = Trust { this_machine: false };

    #[test]
    fn what_is_said_to_a_router_and_what_it_says() {
        assert_eq!(natpmp_address(), [0, 0]);
        assert_eq!(natpmp_map(Protocol::Tcp, 6881, 6881, 7200), [0, 2, 0, 0, 0x1A, 0xE1, 0x1A, 0xE1, 0, 0, 0x1C, 0x20]);
        assert_eq!(natpmp_map(Protocol::Udp, 6881, 0, 0), [0, 1, 0, 0, 0x1A, 0xE1, 0, 0, 0, 0, 0, 0]);

        let address = [0, 128, 0, 0, 0, 0, 1, 0, 203, 0, 113, 7];
        assert_eq!(natpmp_answer(&address), Ok(NatPmp::Address(Ipv4Addr::new(203, 0, 113, 7))));
        let mapped = [0, 130, 0, 0, 0, 0, 1, 0, 0x1A, 0xE1, 0x1A, 0xE2, 0, 0, 0x0E, 0x10];
        let tcp = NatPmp::Mapped { protocol: Protocol::Tcp, internal: 6881, external: 6882, lifetime: 3600 };
        assert_eq!(natpmp_answer(&mapped), Ok(tcp));
        let mut udp = mapped;
        udp[1] = 129;
        assert!(matches!(natpmp_answer(&udp), Ok(NatPmp::Mapped { protocol: Protocol::Udp, .. })));

        // It will not, and says why: which is all it need say.
        assert_eq!(natpmp_answer(&[0, 130, 0, 2, 0, 0, 1, 0]), Err(Error::Refused(2)));
        assert_eq!(natpmp_answer(&[0, 128, 0, 3]), Err(Error::Refused(3)));
        // What was asked is not an answer, nor is another version's, nor half of one.
        for not in [&natpmp_map(Protocol::Tcp, 1, 1, 1)[..], &[1, 128, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4], &address[..11]] {
            assert_eq!(natpmp_answer(not), Err(Error::NotAnAnswer), "{not:?}");
        }
        assert_eq!(natpmp_answer(&mapped[..15]), Err(Error::NotAnAnswer));
        assert_eq!(natpmp_answer(&[]), Err(Error::NotAnAnswer));
        assert_eq!(natpmp_answer(&[0, 131, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Err(Error::NotAnAnswer));
    }

    #[test]
    fn a_gateway_is_believed_about_the_machine_it_answers_from_and_no_other() {
        let search = String::from_utf8(search(TARGETS[0], SSDP)).unwrap();
        assert!(search.starts_with("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n"));
        assert!(search.contains("MAN: \"ssdp:discover\"\r\n") && search.ends_with("InternetGatewayDevice:1\r\n\r\n"));

        let answer = |what: &str, location: &str| {
            format!("HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nst: {what}\r\nLocation:  {location}\r\n\r\n")
        };
        let router: IpAddr = "192.168.1.1".parse().unwrap();
        let at = "http://192.168.1.1:5000/rootDesc.xml";
        let from = |packet: &str, from: IpAddr| found(packet.as_bytes(), from, HOME);
        for what in TARGETS {
            assert_eq!(from(&answer(what, at), router).as_deref(), Some(at), "{what}");
        }
        // Not a gateway; not an answer, but one saying it is there, or a search itself.
        assert_eq!(from(&answer("urn:schemas-upnp-org:device:MediaRenderer:1", at), router), None);
        assert_eq!(from(&answer(TARGETS[0], at).replace("HTTP/1.1 200 OK", "NOTIFY * HTTP/1.1"), router), None);
        assert_eq!(from(&search, router), None);
        assert_eq!(from(&answer(TARGETS[0], at).replace(" 200 ", " 404 "), router), None);
        // The description is somewhere else: another machine of the network, a server
        // out in the world, a name, this machine, or somewhere asked in secret.
        for elsewhere in [
            "http://192.168.1.7/rootDesc.xml",
            "http://203.0.113.9/rootDesc.xml",
            "http://router.example/rootDesc.xml",
            "http://127.0.0.1:631/",
            "https://192.168.1.1/rootDesc.xml",
            "ftp://192.168.1.1/rootDesc.xml",
        ] {
            assert_eq!(from(&answer(TARGETS[0], elsewhere), router), None, "{elsewhere}");
        }
        // And whoever answers is on a network of somebody's own: not out in the world,
        // not on the wire, and not this machine unless it is believed about itself.
        for (stranger, at) in [
            ("203.0.113.9", "http://203.0.113.9/rootDesc.xml"),
            ("8.8.8.8", "http://8.8.8.8/rootDesc.xml"),
            ("169.254.169.254", "http://169.254.169.254/latest"),
            ("127.0.0.1", "http://127.0.0.1:5000/rootDesc.xml"),
        ] {
            assert_eq!(from(&answer(TARGETS[0], at), stranger.parse().unwrap()), None, "{stranger}");
        }
        let here: IpAddr = "127.0.0.1".parse().unwrap();
        let believed = Trust { this_machine: true };
        let at = "http://127.0.0.1:5000/rootDesc.xml";
        assert_eq!(found(answer(TARGETS[0], at).as_bytes(), here, believed).as_deref(), Some(at));
        assert_eq!(found(b"\xff\xfe", router, HOME), None);
        assert_eq!(found(b"", router, HOME), None);
    }

    fn description(services: &[(&str, &str)], base: Option<&str>) -> Vec<u8> {
        let mut text = String::from("<?xml version=\"1.0\"?>\n<root xmlns=\"urn:schemas-upnp-org:device-1-0\">\n");
        if let Some(base) = base {
            text.push_str(&format!("<URLBase>{base}</URLBase>\n"));
        }
        text.push_str("<device><deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>");
        text.push_str("<serviceList><service><serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1");
        text.push_str("</serviceType><controlURL>/ctl/L3F</controlURL></service></serviceList><deviceList><device>");
        text.push_str("<serviceList>\n");
        for (kind, control) in services {
            text.push_str(&format!("<service>\n <serviceType>{kind}</serviceType>\n <SCPDURL>/x.xml</SCPDURL>\n"));
            text.push_str(&format!(" <controlURL> {control} </controlURL>\n</service>\n"));
        }
        text.push_str("</serviceList></device></deviceList></device></root>");
        text.into_bytes()
    }

    #[test]
    fn what_lets_ports_through_is_found_in_what_a_gateway_says_of_itself() {
        let location = "http://192.168.1.1:5000/desc/rootDesc.xml";
        let (ip1, ip2, ppp) = (TARGETS[2], TARGETS[1], TARGETS[3]);
        let all = |listed: &[(&str, &str)], base| services(&description(listed, base), location);
        let found = |listed: &[(&str, &str)], base| all(listed, base).into_iter().next();
        let at = |kind: &str, control: &str| Some(Service { kind: kind.to_owned(), control: control.to_owned() });

        // From the top of the machine, from where the description is, or whole.
        assert_eq!(found(&[(ip1, "/ctl/IPConn")], None), at(ip1, "http://192.168.1.1:5000/ctl/IPConn"));
        assert_eq!(found(&[(ip1, "ctl?a=1&amp;b=2")], None), at(ip1, "http://192.168.1.1:5000/desc/ctl?a=1&b=2"));
        assert_eq!(found(&[(ppp, "http://192.168.1.1:49152/ctl")], None), at(ppp, "http://192.168.1.1:49152/ctl"));
        // From where the description says addresses are counted, if that is the machine.
        let base = Some("http://192.168.1.1:49000");
        assert_eq!(found(&[(ip1, "/ctl")], base), at(ip1, "http://192.168.1.1:49000/ctl"));
        assert_eq!(found(&[(ip1, "/ctl")], Some("http://192.168.1.9:49000")), at(ip1, "http://192.168.1.1:5000/ctl"));
        // Of several, the likeliest to work first, whichever order they come in: and
        // the rest after it, for where the first is not the one in use.
        let kinds =
            |listed: &[(&str, &str)]| -> Vec<String> { all(listed, None).into_iter().map(|s| s.kind).collect() };
        assert_eq!(kinds(&[(ppp, "/ppp"), (ip1, "/ip1"), (ip2, "/ip2")]), [ip2, ip1, ppp]);
        assert_eq!(kinds(&[(ip1, "/ip1"), (ppp, "/ppp"), (ip1, "/ip1"), (ip1, "/other")]), [ip1, ip1, ppp]);
        let many: Vec<(&str, &str)> = (0..100)
            .map(|_| (ip1, "/a"))
            .chain((0..9).map(|at| (ip1, ["/b", "/c", "/d", "/e", "/f", "/g", "/h", "/i", "/j"][at])))
            .collect();
        assert_eq!(all(&many, None).len(), 1);
        // Said the long way round: each thing said to be of something, and its
        // opening saying so.
        let prefixed = b"<r:root xmlns:r=\"urn:schemas-upnp-org:device-1-0\"><r:service xmlns:x=\"y\">\
            <r:serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</r:serviceType>\
            <r:controlURL >/ctl</r:controlURL ><r:empty/></r:service></r:root>";
        assert_eq!(
            services(prefixed, location),
            [Service { kind: ip1.to_owned(), control: "http://192.168.1.1:5000/ctl".to_owned() }]
        );

        // Nothing that lets ports through; or it is written to at some other machine,
        // which a gateway would say to have us write there.
        assert_eq!(found(&[], None), None);
        assert_eq!(found(&[("urn:schemas-upnp-org:service:WANIPConnection:1\" x=\"", "/ctl")], None), None);
        for elsewhere in
            ["http://192.168.1.7/ctl", "http://203.0.113.9/ctl", "//10.0.0.1/ctl", "https://192.168.1.1/ctl"]
        {
            assert_eq!(found(&[(ip1, elsewhere)], None), None, "{elsewhere}");
        }
        // One it cannot be written to does not hide one it can.
        assert_eq!(found(&[(ip2, "http://10.0.0.1/ctl"), (ppp, "/ppp")], None).unwrap().kind, ppp);
        assert_eq!(services(b"<service><serviceType>", location), []);
        assert_eq!(services(b"<service", location), []);
        assert_eq!(services(&description(&[(ip1, "/ctl")], None), "http://router.example/desc.xml"), []);
    }

    #[test]
    fn a_letter_to_a_gateway_and_what_it_makes_of_it() {
        let service = Service { kind: TARGETS[2].to_owned(), control: "http://192.168.1.1:5000/ctl/IPConn".to_owned() };
        let to = Ipv4Addr::new(192, 168, 1, 20);
        let add =
            letter(&service, "AddPortMapping", &to_add(Protocol::Tcp, 6881, to, 3600, "BitSpring"), "bst/1").unwrap();
        let add = String::from_utf8(add).unwrap();
        let (head, body) = add.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /ctl/IPConn HTTP/1.1\r\nHost: 192.168.1.1:5000\r\nUser-Agent: bst/1\r\n"));
        assert!(head.contains("SOAPAction: \"urn:schemas-upnp-org:service:WANIPConnection:1#AddPortMapping\"\r\n"));
        assert!(head.ends_with(&format!("Content-Length: {}", body.len())), "{head}");
        assert!(body.contains("<u:AddPortMapping xmlns:u=\"urn:schemas-upnp-org:service:WANIPConnection:1\">"));
        for said in [
            "<NewRemoteHost></NewRemoteHost><NewExternalPort>6881</NewExternalPort><NewProtocol>TCP</NewProtocol>",
            "<NewInternalPort>6881</NewInternalPort><NewInternalClient>192.168.1.20</NewInternalClient>",
            "<NewPortMappingDescription>BitSpring</NewPortMappingDescription><NewLeaseDuration>3600</NewLeaseDuration>",
            "</u:AddPortMapping></s:Body></s:Envelope>",
        ] {
            assert!(body.contains(said), "{said}");
        }
        let delete = letter(&service, "DeletePortMapping", &to_delete(Protocol::Udp, 6881), "bst/1").unwrap();
        let delete = String::from_utf8(delete).unwrap();
        assert!(delete.contains("<NewExternalPort>6881</NewExternalPort><NewProtocol>UDP</NewProtocol></u:Delete"));
        // What would not be read as it is written is not written.
        let odd = Service { kind: "urn:x\"\r\nEvil: 1".to_owned(), ..service.clone() };
        assert_eq!(letter(&odd, "AddPortMapping", &[], "bst/1"), None);
        assert_eq!(letter(&service, "Add", &to_add(Protocol::Tcp, 1, to, 0, "<b>"), "bst/1"), None);
        let nowhere = Service { control: "ctl".to_owned(), ..service.clone() };
        assert_eq!(letter(&nowhere, "AddPortMapping", &[], "bst/1"), None);

        let done = b"<s:Envelope><s:Body><u:AddPortMappingResponse xmlns:u=\"x\"/></s:Body></s:Envelope>";
        assert_eq!(answer("AddPortMapping", 200, done), Ok(None));
        let address = b"<s:Body><u:GetExternalIPAddressResponse xmlns:u=\"x\">\
            <NewExternalIPAddress> 203.0.113.7 </NewExternalIPAddress></u:GetExternalIPAddressResponse></s:Body>";
        assert_eq!(answer("GetExternalIPAddress", 200, address), Ok(Some(Ipv4Addr::new(203, 0, 113, 7))));
        let no_address = b"<GetExternalIPAddressResponse><NewExternalIPAddress>a router</NewExternalIPAddress>\
            </GetExternalIPAddressResponse>";
        assert_eq!(answer("GetExternalIPAddress", 200, no_address), Ok(None));
        // A `200` that is not the answer to what was asked is no answer: a page of the
        // gateway's own, nothing at all, or the answer to something else.
        for not in [&b"<html><body>Welcome to your router</body></html>"[..], b"", address] {
            assert_eq!(answer("AddPortMapping", 200, not), Err(Error::NotAnAnswer));
        }
        let refused = b"<s:Fault><detail><UPnPError><errorCode>725</errorCode><errorDescription>OnlyPermanent";
        assert_eq!(answer("AddPortMapping", 500, refused), Err(Error::Gateway(ONLY_FOR_EVER)));
        let prefixed = b"<s:Fault><detail><e:UPnPError xmlns:e=\"urn:schemas-upnp-org:control-1-0\">\
            <e:errorCode xmlns:x=\"y\">718</e:errorCode></e:UPnPError></detail></s:Fault>";
        assert_eq!(answer("AddPortMapping", 500, prefixed), Err(Error::Gateway(718)));
        assert_eq!(answer("AddPortMapping", 500, b"\xff nothing of use"), Err(Error::Status(500)));
        assert_eq!(answer("AddPortMapping", 404, done), Err(Error::Status(404)));

        // Whose a port is: ours to give back only if it is sent on to us.
        let whose =
            b"<s:Body><u:GetSpecificPortMappingEntryResponse xmlns:u=\"x\"><NewInternalPort>6881</NewInternalPort>\
            <NewInternalClient>192.168.1.20</NewInternalClient><NewEnabled>1</NewEnabled>\
            </u:GetSpecificPortMappingEntryResponse></s:Body>";
        assert_eq!(sent_on_to(200, whose), Ok((to, 6881)));
        let nobodys = b"<s:Fault><detail><UPnPError><errorCode>714</errorCode></UPnPError></detail></s:Fault>";
        assert_eq!(sent_on_to(500, nobodys), Err(Error::Gateway(714)));
        assert_eq!(sent_on_to(200, done), Err(Error::NotAnAnswer));
        let half = b"<GetSpecificPortMappingEntryResponse><NewInternalPort>6881</NewInternalPort>\
            </GetSpecificPortMappingEntryResponse>";
        assert_eq!(sent_on_to(200, half), Err(Error::NotAnAnswer));
        assert_eq!(sent_on_to(404, whose), Err(Error::Status(404)));
    }

    #[test]
    fn a_router_is_on_a_network_of_somebodys_own() {
        let router = |ip: &str, this_machine| a_router(ip.parse().unwrap(), Trust { this_machine });
        for home in ["192.168.0.1", "10.0.0.1", "172.16.0.1", "100.64.0.1", "fd00::1"] {
            assert!(router(home, false), "{home}");
        }
        for not in ["8.8.8.8", "169.254.169.254", "fe80::1", "0.0.0.0", "224.0.0.1", "2606:4700::1"] {
            assert!(!router(not, true), "{not}");
        }
        assert!(!router("127.0.0.1", false) && router("127.0.0.1", true));
    }
}
