//! The router is asked to let peers in (`torrent_core::portmap`), and asked again before
//! it forgets, and told when we are done.
//!
//! By NAT-PMP first, which is a packet to the router and its answer; and where no router
//! answers that, by UPnP: the network is searched for a gateway, what the gateway says of
//! itself is fetched, and it is written to. The port asked for is the one peers come to
//! here, and no other will do: it is the one trackers and peers are told of.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use socket2::{Domain, Socket, Type};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::{oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep, timeout, timeout_at},
};
use torrent_core::{
    portmap::{self, NatPmp, Protocol, Service},
    reach::Trust,
    tracker::HttpUrl,
    webseed::{self, Chunked},
};

use crate::announce::AGENT;

/// How a client asks its router to let peers in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardConfig {
    /// Where the router is asked by NAT-PMP. Where it usually is on the network this
    /// machine is on, if none is given: the first address of it.
    pub natpmp: Option<SocketAddrV4>,
    /// Where gateways are searched for. Other than where everybody listens only for
    /// trying things out where nobody else is to hear.
    pub ssdp: SocketAddrV4,
    /// The address of this machine on the network its router is on: the one the system
    /// would go out into the world by, if none is given.
    pub interface: Option<Ipv4Addr>,
}

impl Default for ForwardConfig {
    fn default() -> ForwardConfig {
        ForwardConfig { natpmp: None, ssdp: portmap::SSDP, interface: None }
    }
}

/// How a router was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    NatPmp,
    Upnp,
}

/// Peers are let in by the router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forwarded {
    pub by: By,
    /// The address the world knows the router by, if it said. It is the router's word,
    /// and a router behind another router knows no better than we do.
    pub address: Option<Ipv4Addr>,
    /// The port of the router's that is ours: the same as the one peers come to here.
    pub port: u16,
}

/// For how long a router is asked by NAT-PMP, which is as long as it is to be asked for.
const NATPMP_FOR: u32 = 7200;
/// For how long a gateway is asked by UPnP, if it will have it so.
const UPNP_FOR: u32 = 3600;
/// How long a router's answer is waited for, each time it is asked.
const NATPMP_TRIES: [Duration; 3] = [Duration::from_millis(250), Duration::from_millis(500), Duration::from_secs(1)];
/// How long gateways have to answer a search, and how long after the first for the rest.
const SEARCHED_FOR: Duration = Duration::from_secs(2);
const AFTER_THE_FIRST: Duration = Duration::from_millis(300);
/// The most gateways that are tried, of those that answer.
const MOST_GATEWAYS: usize = 4;
/// How long a gateway has to be reached and to answer what it is asked or written.
const TALKED_WITHIN: Duration = Duration::from_secs(5);
/// How long is waited before a router that did not let us in is asked again: it may be
/// another router by then.
const AGAIN: Duration = Duration::from_secs(10 * 60);
/// A router is asked again when half the time it gave has gone, and no later than this:
/// one that lets a port through for ever forgets all the same when it restarts. And no
/// sooner than this, whatever it gave: one that gives a moment is not asked without end.
const SOONEST: Duration = Duration::from_secs(5);
const LATEST: Duration = Duration::from_secs(30 * 60);
/// How long is taken to tell a router we are done.
const LEFT_WITHIN: Duration = Duration::from_secs(2);
/// What the router is told the port is for.
const WHAT: &str = "BitSpring Torrent";

/// A port a router was asked for, and how: so as to give it back. It is kept from
/// before the router is asked, since a router may have done as asked though nothing
/// more was heard of it; and it is kept whatever comes after, since a router that does
/// not answer today has not forgotten what it gave yesterday.
#[derive(Clone, PartialEq, Eq)]
enum Held {
    NatPmp { local: Ipv4Addr, gateway: SocketAddrV4, protocol: Protocol },
    Upnp { service: Service, protocol: Protocol },
}

/// The most ports that are kept to be given back.
const MOST_HELD: usize = 16;

fn hold(held: &mut Vec<Held>, one: Held) {
    if !held.contains(&one) {
        if held.len() >= MOST_HELD {
            held.remove(0);
        }
        held.push(one);
    }
}

pub(crate) struct Forwarding {
    pub state: watch::Receiver<Option<Forwarded>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl Forwarding {
    /// Tells the router we are done, and waits until it is told.
    pub async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = (&mut self.task).await;
    }
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The address this machine goes out into the world by. Nothing is sent to find out: the
/// system is asked which it would send from.
fn out_by() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Asks the router something by NAT-PMP, and waits for the answer `wanted`: from the
/// router, and nobody else.
async fn asked(
    socket: &UdpSocket,
    gateway: SocketAddrV4,
    request: &[u8],
    wanted: impl Fn(&NatPmp) -> bool,
) -> Result<NatPmp, String> {
    for wait in NATPMP_TRIES {
        socket.send_to(request, gateway).await.map_err(|error| error.to_string())?;
        let until = Instant::now() + wait;
        let mut packet = [0; 64];
        loop {
            match timeout_at(until, socket.recv_from(&mut packet)).await {
                Err(_) => break,
                // Nobody is at that port, the system says: no router that knows NAT-PMP.
                Ok(Err(error)) => return Err(error.to_string()),
                Ok(Ok((length, from))) if from == SocketAddr::V4(gateway) => {
                    match portmap::natpmp_answer(&packet[..length]) {
                        Ok(answer) if wanted(&answer) => return Ok(answer),
                        Err(refused @ portmap::Error::Refused(_)) => return Err(refused.to_string()),
                        // An answer to something else, or no answer at all.
                        Ok(_) | Err(_) => {}
                    }
                }
                Ok(Ok(_)) => {}
            }
        }
    }
    Err("the router does not answer".to_owned())
}

/// Has the router let a port through by NAT-PMP, the same one as ours, and says for
/// how long.
async fn natpmp_port(
    socket: &UdpSocket,
    local: Ipv4Addr,
    gateway: SocketAddrV4,
    protocol: Protocol,
    port: u16,
    held: &mut Vec<Held>,
) -> Result<u32, String> {
    hold(held, Held::NatPmp { local, gateway, protocol });
    let ours = |answer: &NatPmp| matches!(answer, NatPmp::Mapped { protocol: of, internal, .. } if *of == protocol && *internal == port);
    let request = portmap::natpmp_map(protocol, port, port, NATPMP_FOR);
    match asked(socket, gateway, &request, ours).await? {
        NatPmp::Mapped { external, lifetime, .. } if external == port && lifetime > 0 => Ok(lifetime),
        // Another port of the router's is not the one peers are told of.
        _ => {
            let _ = socket.send_to(&portmap::natpmp_map(protocol, port, 0, 0), gateway).await;
            Err("the router gives another port than the one peers come to".to_owned())
        }
    }
}

async fn natpmp(
    local: Ipv4Addr,
    gateway: SocketAddrV4,
    port: u16,
    udp: bool,
    held: &mut Vec<Held>,
) -> Result<(Option<Ipv4Addr>, Duration), String> {
    let socket = UdpSocket::bind((local, 0)).await.map_err(|error| error.to_string())?;
    let mut lifetime = natpmp_port(&socket, local, gateway, Protocol::Tcp, port, held).await?;
    if udp {
        match natpmp_port(&socket, local, gateway, Protocol::Udp, port, held).await {
            Ok(given) => lifetime = lifetime.min(given),
            Err(why) => {
                let _ = socket.send_to(&portmap::natpmp_map(Protocol::Tcp, port, 0, 0), gateway).await;
                return Err(why);
            }
        }
    }
    let what_address = portmap::natpmp_address();
    let address = asked(&socket, gateway, &what_address, |answer| matches!(answer, NatPmp::Address(_)));
    let address = match address.await {
        Ok(NatPmp::Address(address)) => Some(address),
        _ => None,
    };
    Ok((address, Duration::from_secs(u64::from(lifetime))))
}

/// The socket gateways are searched for from: out by the network asked for, and not
/// far past it.
fn searching(local: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(socket2::Protocol::UDP))?;
    socket.bind(&SocketAddrV4::new(local, 0).into())?;
    socket.set_multicast_if_v4(&local)?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(2)?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// Searches the network for gateways: where what each says of itself is.
async fn gateways(local: Ipv4Addr, group: SocketAddrV4, trust: Trust) -> Result<Vec<String>, String> {
    let socket = searching(local).map_err(|error| error.to_string())?;
    for target in portmap::TARGETS {
        socket.send_to(&portmap::search(target, group), group).await.map_err(|error| error.to_string())?;
    }
    let mut found: Vec<String> = Vec::new();
    let mut until = Instant::now() + SEARCHED_FOR;
    let mut packet = [0; 2048];
    while found.len() < MOST_GATEWAYS {
        let Ok(Ok((length, from))) = timeout_at(until, socket.recv_from(&mut packet)).await else { break };
        if let Some(location) = portmap::found(&packet[..length], from.ip(), trust)
            && !found.contains(&location)
        {
            if found.is_empty() {
                until = until.min(Instant::now() + AFTER_THE_FIRST);
            }
            found.push(location);
        }
    }
    Ok(found)
}

/// Says something to a gateway over HTTP and reads what it answers: how it went, and
/// the body, up to the longest a gateway's may be.
async fn talk(url: &HttpUrl<'_>, request: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let said = |error: io::Error| error.to_string();
    // An address, and no name: it was looked at before it came here.
    let at: IpAddr = url.host.parse().map_err(|_| "not an address".to_owned())?;
    let mut stream = TcpStream::connect((at, url.port)).await.map_err(said)?;
    stream.write_all(request).await.map_err(said)?;
    let mut bytes = Vec::new();
    let mut some = [0; 4096];
    let head = loop {
        if let Some((head, length)) = webseed::head(&bytes).map_err(|error| error.to_string())? {
            bytes.drain(..length);
            // "Go on", said before the answer.
            if head.status != 100 {
                break head;
            }
            continue;
        }
        match stream.read(&mut some).await.map_err(said)? {
            0 => return Err("it hung up".to_owned()),
            read => bytes.extend_from_slice(&some[..read]),
        }
    };
    let most = portmap::LONGEST_ANSWER;
    let mut body = Vec::new();
    let mut chunked = Chunked::default();
    let wanted = head.length.map_or(most, |length| (length as usize).min(most));
    loop {
        if head.chunked {
            chunked.feed(&bytes, &mut body).map_err(|error| error.to_string())?;
            if chunked.ended() {
                break;
            }
        } else {
            body.extend_from_slice(&bytes);
            if head.length.is_some() && body.len() >= wanted {
                break;
            }
        }
        if body.len() > most {
            return Err("it says more than a gateway has to say".to_owned());
        }
        match stream.read(&mut some).await.map_err(said)? {
            0 if head.chunked || head.length.is_some() => return Err("it hung up before the end".to_owned()),
            0 => break,
            read => {
                bytes.clear();
                bytes.extend_from_slice(&some[..read]);
            }
        }
    }
    body.truncate(wanted);
    Ok((head.status, body))
}

/// Writes to what lets ports through. Why not, where it would not: by the number a
/// gateway gives, if it gave one.
async fn write(
    service: &Service,
    action: &str,
    with: &[(&str, String)],
) -> Result<Option<Ipv4Addr>, (Option<u16>, String)> {
    let other = |why: String| (None, why);
    let letter =
        portmap::letter(service, action, with, AGENT).ok_or_else(|| other("nothing it could read".to_owned()))?;
    let url = HttpUrl::parse(&service.control).ok_or_else(|| other("nowhere to write to".to_owned()))?;
    let answer = timeout(TALKED_WITHIN, talk(&url, &letter)).await;
    let (status, body) = answer.map_err(|_| other("it does not answer".to_owned()))?.map_err(other)?;
    portmap::answer(action, status, &body).map_err(|error| match error {
        portmap::Error::Gateway(code) => (Some(code), error.to_string()),
        error => (None, error.to_string()),
    })
}

/// Has what lets ports through in a gateway let ours through: the address the gateway
/// says the world knows it by, and for how long.
async fn through(
    service: &Service,
    local: Ipv4Addr,
    port: u16,
    udp: bool,
    held: &mut Vec<Held>,
) -> Result<(Option<Ipv4Addr>, Duration), String> {
    let mut lease = UPNP_FOR;
    let mut added = Vec::new();
    for protocol in [Protocol::Tcp, Protocol::Udp].into_iter().take(if udp { 2 } else { 1 }) {
        hold(held, Held::Upnp { service: service.clone(), protocol });
        let mut add = write(service, "AddPortMapping", &portmap::to_add(protocol, port, local, lease, WHAT)).await;
        // One that lets ports through only for ever is asked for that.
        if matches!(add, Err((Some(portmap::ONLY_FOR_EVER), _))) && lease != 0 {
            lease = 0;
            add = write(service, "AddPortMapping", &portmap::to_add(protocol, port, local, lease, WHAT)).await;
        }
        if let Err((_, why)) = add {
            for protocol in added {
                let _ = write(service, "DeletePortMapping", &portmap::to_delete(protocol, port)).await;
            }
            return Err(why);
        }
        added.push(protocol);
    }
    let address = write(service, "GetExternalIPAddress", &[]).await.ok().flatten();
    let lasts = if lease == 0 { LATEST * 2 } else { Duration::from_secs(u64::from(lease)) };
    Ok((address, lasts))
}

/// What in a gateway lets ports through, by what the gateway says of itself at `location`.
async fn described(location: &str) -> Result<Vec<Service>, String> {
    let url = HttpUrl::parse(location).ok_or("nowhere a gateway is")?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {AGENT}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        url.path,
        url.host_line()
    );
    let said = timeout(TALKED_WITHIN, talk(&url, request.as_bytes())).await;
    let (status, description) = said.map_err(|_| "it does not answer".to_owned())??;
    if status != 200 {
        return Err(format!("it answers {status}"));
    }
    Ok(portmap::services(&description, location))
}

/// Asks to be let in, one way and then the other. Who let us, and for how long it
/// lasts. Whatever was asked for on the way is in `held`, let in or not.
async fn attempt(
    config: &ForwardConfig,
    trust: Trust,
    port: u16,
    udp: bool,
    held: &mut Vec<Held>,
) -> Result<(Forwarded, Duration), String> {
    let local = config.interface.or_else(out_by).ok_or("this machine is on no network")?;
    // On a network of somebody's own, there is a router to ask. With an address anybody
    // can come to, there is nothing to ask for.
    if !portmap::a_router(IpAddr::V4(local), trust) {
        return Err("this machine is not behind a router of its own".to_owned());
    }
    let [a, b, c, _] = local.octets();
    let usual = SocketAddrV4::new(Ipv4Addr::new(a, b, c, 1), portmap::NATPMP_PORT);
    let gateway = config.natpmp.unwrap_or(usual);
    let mut why = String::new();
    if *gateway.ip() != local || config.natpmp.is_some() {
        match natpmp(local, gateway, port, udp, held).await {
            Ok((address, lasts)) => return Ok((Forwarded { by: By::NatPmp, address, port }, lasts)),
            Err(error) => why = error,
        }
    }
    for location in gateways(local, config.ssdp, trust).await? {
        let services = match described(&location).await {
            Ok(services) if services.is_empty() => {
                why = "it lets no ports through".to_owned();
                continue;
            }
            Ok(services) => services,
            Err(error) => {
                why = error;
                continue;
            }
        };
        // What a gateway has first is not always what it uses: the rest are tried too.
        for service in services {
            match through(&service, local, port, udp, held).await {
                Ok((address, lasts)) => return Ok((Forwarded { by: By::Upnp, address, port }, lasts)),
                Err(error) => why = error,
            }
        }
    }
    Err(if why.is_empty() { "no gateway answers".to_owned() } else { why })
}

/// Tells a router we are done with a port of its.
async fn release(held: Held, port: u16) {
    match held {
        Held::NatPmp { local, gateway, protocol } => {
            let Ok(socket) = UdpSocket::bind((local, 0)).await else { return };
            let gone = |answer: &NatPmp| matches!(answer, NatPmp::Mapped { protocol: of, .. } if *of == protocol);
            let _ = asked(&socket, gateway, &portmap::natpmp_map(protocol, port, 0, 0), gone).await;
        }
        Held::Upnp { service, protocol } => {
            let _ = write(&service, "DeletePortMapping", &portmap::to_delete(protocol, port)).await;
        }
    }
}

/// Starts asking the router to let peers in at `port`, over TCP and with `udp` over UDP
/// as well, and goes on asking for as long as the client is there.
pub(crate) fn start(config: ForwardConfig, trust: Trust, port: u16, udp: bool) -> Forwarding {
    let (state, watched) = watch::channel(None);
    let (stop, mut stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let wait = tokio::select! {
                _ = &mut stopped => break,
                answer = attempt(&config, trust, port, udp, &mut held) => match answer {
                    Ok((forwarded, lasts)) => {
                        state.send_replace(Some(forwarded));
                        (lasts / 2).clamp(SOONEST, LATEST)
                    }
                    Err(_) => {
                        state.send_replace(None);
                        AGAIN
                    }
                },
            };
            tokio::select! {
                _ = &mut stopped => break,
                _ = sleep(wait) => {}
            }
        }
        // Each is told at once, so that one that is slow to answer does not keep the
        // others from hearing; and none is waited for long.
        let mut telling: Vec<JoinHandle<()>> = held.into_iter().map(|held| tokio::spawn(release(held, port))).collect();
        let told = async {
            for one in &mut telling {
                let _ = one.await;
            }
        };
        if timeout(LEFT_WITHIN, told).await.is_err() {
            telling.iter().for_each(JoinHandle::abort);
        }
    });
    Forwarding { state: watched, stop: Some(stop), task }
}
