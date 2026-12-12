//! The router is asked to let peers in: by routers that are this machine and nobody else,
//! so that nothing here is said to any network there is.

use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    time::timeout,
};
use torrent_core::{
    portmap::{self, NatPmp, Protocol},
    reach::Trust,
};
use torrent_drive::{By, Client, Config, DhtConfig, ForwardConfig, Forwarded};

const LONG: Duration = Duration::from_secs(30);
const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;

/// A client on this machine that asks its router, with a node of the DHT so that the
/// port is asked for both ways, and with nobody for the node to begin from.
async fn asking(forward: ForwardConfig, this_machine: bool) -> Client {
    for _ in 0..20 {
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine }, ..Default::default() };
        let dht = Some(DhtConfig { one_per_address: false, ..DhtConfig::default() });
        let listen = SocketAddr::from((HERE, 0));
        match Client::start(Config { listen, torrent, dht, forward: Some(forward), ..Config::default() }).await {
            Ok(client) => return client,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(error) => panic!("{error}"),
        }
    }
    panic!("nowhere is free to listen at")
}

async fn let_in(client: &Client) -> Forwarded {
    let waiting = async {
        loop {
            if let Some(forwarded) = client.forwarded() {
                return forwarded;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, waiting).await.expect("in half a minute")
}

/// A group to search for gateways in that is this machine alone, at a port nobody else
/// listens at, and one that listens there.
async fn a_network_of_this_machine() -> (SocketAddrV4, UdpSocket) {
    use socket2::{Domain, Socket, Type};
    for _ in 0..20 {
        let port = UdpSocket::bind((HERE, 0)).await.unwrap().local_addr().unwrap().port();
        let group = SocketAddrV4::new(*portmap::SSDP.ip(), port);
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(socket2::Protocol::UDP)).unwrap();
        socket.set_reuse_address(true).unwrap();
        #[cfg(unix)]
        socket.set_reuse_port(true).unwrap();
        if socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into()).is_err() {
            continue;
        }
        socket.join_multicast_v4(group.ip(), &HERE).unwrap();
        socket.set_nonblocking(true).unwrap();
        return (group, UdpSocket::from_std(socket.into()).unwrap());
    }
    panic!("nowhere is free to listen at")
}

/// What a router of these tests does when asked for a port.
#[derive(Clone, Copy, PartialEq)]
enum Router {
    /// Gives the one asked for.
    Gives,
    /// Gives the one after it.
    Another,
    /// Gives the one asked for over TCP, and says nothing of the one over UDP.
    HalfSilent,
    /// Gives the one asked for over TCP, and the one after it over UDP.
    AnotherOverUdp,
    /// Gives the one asked for, and says nothing when told it is done with.
    SilentWhenDone,
    /// Gives the one asked for, for half a minute and no longer.
    Briefly,
}

/// A router that knows NAT-PMP, on this machine. What it was asked is kept.
async fn nat_pmp_router(does: Router) -> (SocketAddrV4, Arc<Mutex<Vec<Vec<u8>>>>) {
    let socket = UdpSocket::bind((HERE, 0)).await.unwrap();
    let at = SocketAddrV4::new(HERE, socket.local_addr().unwrap().port());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    tokio::spawn(async move {
        let mut packet = [0; 64];
        while let Ok((length, from)) = socket.recv_from(&mut packet).await {
            let request = packet[..length].to_vec();
            asked.lock().unwrap().push(request.clone());
            let answer = match request[..] {
                [0, 0] => vec![0, 128, 0, 0, 0, 0, 0, 9, 203, 0, 113, 7],
                [0, 1, ..] if does == Router::HalfSilent => continue,
                [0, 1 | 2, 0, 0, _, _, _, _, 0, 0, 0, 0] if does == Router::SilentWhenDone => continue,
                [0, op @ (1 | 2), 0, 0, i0, i1, e0, e1, l0, l1, l2, l3] => {
                    let external = u16::from_be_bytes([e0, e1]);
                    let another =
                        (does == Router::Another || does == Router::AnotherOverUdp && op == 1) && external != 0;
                    let given = if another { external.wrapping_add(1) } else { external }.to_be_bytes();
                    let lasts = match does {
                        Router::Briefly if [l0, l1, l2, l3] != [0; 4] => [0, 0, 0, 30],
                        _ => [l0, l1, l2, l3],
                    };
                    [&[0, op + 128, 0, 0, 0, 0, 0, 9, i0, i1, given[0], given[1]][..], &lasts[..]].concat()
                }
                _ => continue,
            };
            socket.send_to(&answer, from).await.unwrap();
        }
    });
    (at, kept)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_router_is_asked_again_on_the_beat_where_what_can_wait_is_done_together() {
    // What this router gives lasts half a minute: it is asked again when half of that
    // is over, fifteen seconds on. With what can wait done together every ten
    // seconds, that is on the beat before: every ten, and what it gave never runs out.
    let (router, asked) = nat_pmp_router(Router::Briefly).await;
    let (group, _nobody) = a_network_of_this_machine().await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let starting = async {
        loop {
            let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
            let (listen, sparing) = (SocketAddr::from((HERE, 0)), Some(Duration::from_secs(10)));
            let config = Config { listen, torrent, forward: Some(forward), sparing, ..Config::default() };
            match Client::start(config).await {
                Ok(client) => return client,
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
                Err(error) => panic!("{error}"),
            }
        }
    };
    let client = timeout(LONG, starting).await.expect("somewhere free to listen at");
    let port = client.port();
    let for_peers = portmap::natpmp_map(Protocol::Tcp, port, port, 7200).to_vec();
    let asked_for = || asked.lock().unwrap().iter().filter(|request| **request == for_peers).count();
    let mut times = Vec::new();
    let all = async {
        while times.len() < 3 {
            if asked_for() > times.len() {
                times.push(std::time::Instant::now());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(LONG, all).await.expect("asked three times in half a minute");
    // The first is when the client began, which is on no beat but the first of them:
    // the next is on the last beat before it was due, and from then on it is on them.
    let (first, then) = (times[1] - times[0], times[2] - times[1]);
    let slack = Duration::from_millis(700);
    assert!(first > Duration::from_secs(5) - slack && first < Duration::from_secs(15) + slack, "{first:?}");
    assert!(then.abs_diff(Duration::from_secs(10)) < slack, "{then:?}");
    client.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_has_no_time_does_not_wait_for_its_router_which_is_told_all_the_same() {
    let (router, asked) = nat_pmp_router(Router::SilentWhenDone).await;
    let (group, _nobody) = a_network_of_this_machine().await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let client = Arc::new(asking(forward, true).await);
    let port = client.port();
    let_in(&client).await;
    let is_done = |request: &Vec<u8>| request.len() == 12 && request[8..] == [0; 4];
    let told_done =
        |asked: &Mutex<Vec<Vec<u8>>>| asked.lock().unwrap().iter().filter(|request| is_done(request)).count();
    let until = async |what: &str, is: &dyn Fn() -> bool| {
        let waiting = async {
            while !is() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(LONG, waiting).await.unwrap_or_else(|_| panic!("it never came to: {what}"));
    };

    // It is being closed, and waits for its router, which says nothing, when there
    // is no more time: said while it waits, by one that is not kept waiting for
    // having said it, and it waits no longer.
    let closing = {
        let client = client.clone();
        tokio::spawn(async move { client.close().await })
    };
    until("the router told we are done, of both", &|| told_done(&asked) >= 2).await;
    let began = std::time::Instant::now();
    client.hurry(Duration::from_millis(100));
    let said = began.elapsed();
    timeout(LONG, closing).await.expect("in half a minute").unwrap();
    let took = began.elapsed();
    assert!(said < Duration::from_millis(500) && took < Duration::from_millis(1500), "{said:?} {took:?}");
    drop(client);
    // The router is told all the same, again as one that has not answered is.
    let (so_far, mark) = (told_done(&asked), asked.lock().unwrap().len());
    until("the router told again", &|| told_done(&asked) > so_far).await;

    // And one that comes to the same port meanwhile asks for it when that is over:
    // nothing it is given is taken back by what was still giving the port back.
    let again = async {
        loop {
            let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
            let dht = Some(DhtConfig { one_per_address: false, ..DhtConfig::default() });
            let listen = SocketAddr::from((HERE, port));
            match Client::start(Config { listen, torrent, dht, forward: Some(forward), ..Config::default() }).await {
                Ok(client) => return client,
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("{error}"),
            }
        }
    };
    let second = timeout(LONG, again).await.expect("the port free again in half a minute");
    let_in(&second).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after = asked.lock().unwrap()[mark..].to_vec();
    let asked_again = after.iter().position(|request| request.len() == 12 && !is_done(request)).expect("asked again");
    assert!(after[asked_again..].iter().all(|request| !is_done(request)), "{after:?}");
    second.hurry(Duration::ZERO);
    second.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_router_asked_by_nat_pmp_lets_peers_in_and_is_told_when_we_are_done() {
    let (router, asked) = nat_pmp_router(Router::Gives).await;
    let (group, _nobody) = a_network_of_this_machine().await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let client = asking(forward, true).await;
    let port = client.port();
    let forwarded = let_in(&client).await;
    assert_eq!(forwarded, Forwarded { by: By::NatPmp, address: Some(Ipv4Addr::new(203, 0, 113, 7)), port });
    // The port peers come to, for peers and for the node of the DHT, and then the address.
    let map = |protocol, external, lifetime| portmap::natpmp_map(protocol, port, external, lifetime).to_vec();
    let so_far = asked.lock().unwrap().clone();
    assert_eq!(so_far, [map(Protocol::Tcp, port, 7200), map(Protocol::Udp, port, 7200), vec![0, 0]]);
    // And when the client is closed, the router is told that both are done with.
    // Each at once, so in whichever order.
    client.close().await;
    let mut after = asked.lock().unwrap()[so_far.len()..].to_vec();
    after.sort();
    assert_eq!(after, [map(Protocol::Udp, 0, 0), map(Protocol::Tcp, 0, 0)]);

    // A client that is closed while its router is still being asked tells it all the
    // same: of the port it was given, and of the one it had only asked for, which the
    // router may have given though nothing was heard of it.
    let (router, asked) = nat_pmp_router(Router::HalfSilent).await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let client = asking(forward, true).await;
    let port = client.port();
    let map = |protocol, external, lifetime| portmap::natpmp_map(protocol, port, external, lifetime).to_vec();
    let both_asked = async {
        while !asked.lock().unwrap().contains(&map(Protocol::Udp, port, 7200)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(LONG, both_asked).await.expect("in half a minute");
    assert_eq!(client.forwarded(), None);
    client.close().await;
    let asked = asked.lock().unwrap().clone();
    assert!(asked.contains(&map(Protocol::Tcp, 0, 0)) && asked.contains(&map(Protocol::Udp, 0, 0)), "{asked:?}");
    assert!(matches!(
        portmap::natpmp_answer(&[0, 130, 0, 0, 0, 0, 0, 9, 0, 1, 0, 1, 0, 0, 0, 1]),
        Ok(NatPmp::Mapped { .. })
    ));

    // A router that will not let the same port through over UDP still lets peers in
    // over TCP: the port it gave over UDP is given back, and the other is kept.
    let (router, asked) = nat_pmp_router(Router::AnotherOverUdp).await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let client = asking(forward, true).await;
    let port = client.port();
    let forwarded = let_in(&client).await;
    assert_eq!(forwarded, Forwarded { by: By::NatPmp, address: Some(Ipv4Addr::new(203, 0, 113, 7)), port });
    let map = |protocol, external, lifetime| portmap::natpmp_map(protocol, port, external, lifetime).to_vec();
    let asked = asked.lock().unwrap().clone();
    let expected =
        [map(Protocol::Tcp, port, 7200), map(Protocol::Udp, port, 7200), map(Protocol::Udp, 0, 0), vec![0, 0]];
    assert_eq!(asked, expected);
    client.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_port_that_is_not_the_one_peers_come_to_is_given_back_and_a_router_is_asked_only_from_its_own_network() {
    // The router gives the port after the one asked for: peers are told of the one
    // asked for, so the other is no use, and the router is told so. Then gateways are
    // searched for, and there are none.
    let (router, asked) = nat_pmp_router(Router::Another).await;
    let (group, searched) = a_network_of_this_machine().await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let client = asking(forward, true).await;
    let port = client.port();
    let mut packet = [0; 2048];
    let (length, _) = timeout(LONG, searched.recv_from(&mut packet)).await.expect("a search").unwrap();
    assert!(packet[..length].starts_with(b"M-SEARCH * HTTP/1.1\r\n"));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(client.forwarded(), None);
    let map = |external, lifetime| portmap::natpmp_map(Protocol::Tcp, port, external, lifetime).to_vec();
    assert_eq!(asked.lock().unwrap().clone(), [map(port, 7200), map(0, 0)]);
    // It is told once more when the client closes: it may not have heard the first time.
    client.close().await;
    assert_eq!(asked.lock().unwrap().clone(), [map(port, 7200), map(0, 0), map(0, 0)]);

    // A client that does not believe this machine about itself has no router on it to
    // ask: nothing is said to the one there, and nobody is searched for.
    let (router, asked) = nat_pmp_router(Router::Gives).await;
    let (group, searched) = a_network_of_this_machine().await;
    let forward = ForwardConfig { natpmp: Some(router), ssdp: group, interface: Some(HERE) };
    let wary = asking(forward, false).await;
    assert!(timeout(Duration::from_secs(2), searched.recv_from(&mut packet)).await.is_err());
    assert_eq!((wary.forwarded(), asked.lock().unwrap().len()), (None, 0));
    wary.close().await;
}

/// What a gateway of these tests was written: the action, and the body of the letter.
type Letters = Arc<Mutex<Vec<(String, String)>>>;

/// What is inside the first `<name>` of a letter.
fn within(body: &str, name: &str) -> String {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    body.split_once(&open).and_then(|(_, rest)| rest.split_once(&close)).map_or(String::new(), |(is, _)| is.to_owned())
}

/// A gateway that knows UPnP, on this machine: it answers searches of `group`, says of
/// itself what a gateway says, and lets ports through for ever and not for a while.
/// With `taken`, every port is somebody else's already, and it lets none through.
async fn upnp_gateway(searched: UdpSocket, taken: bool) -> Letters {
    let listener = TcpListener::bind((HERE, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut packet = [0; 2048];
        while let Ok((length, from)) = searched.recv_from(&mut packet).await {
            let text = String::from_utf8_lossy(&packet[..length]).into_owned();
            let Some(what) = text.lines().find_map(|line| line.strip_prefix("ST: ")) else { continue };
            let answer = |location: &str| {
                format!(
                    "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nEXT:\r\nST: {what}\r\nLOCATION: {location}\r\n\r\n"
                )
            };
            // First a word of somewhere else, which is nobody's to give: another
            // address of this machine, where nothing is.
            let elsewhere = answer(&format!("http://127.0.0.2:{port}/desc.xml"));
            searched.send_to(elsewhere.as_bytes(), from).await.unwrap();
            searched.send_to(answer(&format!("http://127.0.0.1:{port}/desc.xml")).as_bytes(), from).await.unwrap();
        }
    });
    let letters = Letters::default();
    let kept = letters.clone();
    // Whom each port is sent on to: by the protocol, since there is the one port.
    let sent_on: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (letters, sent_on) = (letters.clone(), sent_on.clone());
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut some = [0; 4096];
                let (head, mut body) = loop {
                    if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                        let body = bytes.split_off(end + 4);
                        break (String::from_utf8(bytes).unwrap(), body);
                    }
                    match stream.read(&mut some).await {
                        Ok(read) if read > 0 => bytes.extend_from_slice(&some[..read]),
                        _ => return,
                    }
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .map_or(0, |n| n.parse().unwrap());
                while body.len() < length {
                    let read = stream.read(&mut some).await.unwrap();
                    body.extend_from_slice(&some[..read]);
                }
                let body = String::from_utf8(body).unwrap();
                let kind = "urn:schemas-upnp-org:service:WANIPConnection:1";
                let (status, answer) = if head.starts_with("GET /desc.xml ") {
                    let said = format!(
                        "<?xml version=\"1.0\"?><root><device><deviceList><device><serviceList><service>\
                         <serviceType>{kind}</serviceType><controlURL>/ctl/IPConn</controlURL>\
                         </service></serviceList></device></deviceList></device></root>"
                    );
                    ("200 OK", said)
                } else if head.starts_with("POST /ctl/IPConn ") {
                    let action = head.lines().find_map(|line| line.strip_prefix("SOAPAction: ")).unwrap();
                    let action = action.trim_matches('"').strip_prefix(&format!("{kind}#")).unwrap().to_owned();
                    letters.lock().unwrap().push((action.clone(), body.clone()));
                    let for_a_while = !body.contains("<NewLeaseDuration>0</NewLeaseDuration>");
                    let protocol = within(&body, "NewProtocol");
                    let refused = |code: u16| {
                        let said = format!(
                            "<s:Envelope><s:Body><s:Fault><detail><UPnPError><errorCode>{code}</errorCode>\
                             </UPnPError></detail></s:Fault></s:Body></s:Envelope>"
                        );
                        ("500 Internal Server Error", said)
                    };
                    let did = |said: &str| {
                        let said = format!(
                            "<s:Envelope><s:Body><u:{action}Response xmlns:u=\"{kind}\">{said}</u:{action}Response></s:Body></s:Envelope>"
                        );
                        ("200 OK", said)
                    };
                    match action.as_str() {
                        // Somebody else's already; or not for a while, only for ever.
                        "AddPortMapping" if taken => refused(718),
                        "AddPortMapping" if for_a_while => refused(725),
                        "AddPortMapping" => {
                            sent_on.lock().unwrap().push((protocol, within(&body, "NewInternalClient")));
                            did("")
                        }
                        "GetSpecificPortMappingEntry" => {
                            let port = within(&body, "NewExternalPort");
                            let whose = |to: &str| {
                                did(&format!(
                                    "<NewInternalPort>{port}</NewInternalPort><NewInternalClient>{to}</NewInternalClient>"
                                ))
                            };
                            let to = sent_on
                                .lock()
                                .unwrap()
                                .iter()
                                .find(|(of, _)| *of == protocol)
                                .map(|(_, to)| to.clone());
                            match to {
                                _ if taken => whose("127.0.0.9"),
                                Some(to) => whose(&to),
                                None => refused(714),
                            }
                        }
                        "GetExternalIPAddress" => did("<NewExternalIPAddress>203.0.113.8</NewExternalIPAddress>"),
                        _ => did(""),
                    }
                } else {
                    ("404 Not Found", String::new())
                };
                // What it says of itself comes in chunks, and the rest with its length said.
                let answer = if head.starts_with("GET ") {
                    let (first, second) = answer.split_at(answer.len() / 2);
                    format!(
                        "HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n\r\n",
                        first.len(),
                        second.len()
                    )
                } else {
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    )
                };
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    kept
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn where_no_router_answers_a_gateway_is_searched_for_and_written_to() {
    // Nobody is where the router would be asked by NAT-PMP: a port taken and let go.
    let nobody = UdpSocket::bind((HERE, 0)).await.unwrap().local_addr().unwrap().port();
    let (group, searched) = a_network_of_this_machine().await;
    let letters = upnp_gateway(searched, false).await;
    let forward = ForwardConfig { natpmp: Some(SocketAddrV4::new(HERE, nobody)), ssdp: group, interface: Some(HERE) };
    let client = asking(forward, true).await;
    let port = client.port();
    let forwarded = let_in(&client).await;
    assert_eq!(forwarded, Forwarded { by: By::Upnp, address: Some(Ipv4Addr::new(203, 0, 113, 8)), port });

    // Asked for a while, it would not; asked for ever, it did, and was asked so for the
    // node of the DHT as well. Then what the world knows it by.
    let written = |letters: &Letters| -> Vec<(String, String, String)> {
        let letters = letters.lock().unwrap();
        letters
            .iter()
            .map(|(action, body)| (action.clone(), within(body, "NewProtocol"), within(body, "NewLeaseDuration")))
            .collect()
    };
    let said = |action: &str, protocol: &str, lease: &str| (action.to_owned(), protocol.to_owned(), lease.to_owned());
    let so_far = written(&letters);
    assert_eq!(
        so_far,
        [
            said("AddPortMapping", "TCP", "3600"),
            said("AddPortMapping", "TCP", "0"),
            said("AddPortMapping", "UDP", "0"),
            said("GetExternalIPAddress", "", ""),
        ]
    );
    let first = letters.lock().unwrap()[1].1.clone();
    for part in [
        format!("<NewExternalPort>{port}</NewExternalPort>"),
        format!("<NewInternalPort>{port}</NewInternalPort>"),
        "<NewInternalClient>127.0.0.1</NewInternalClient>".to_owned(),
        "<NewRemoteHost></NewRemoteHost>".to_owned(),
    ] {
        assert!(first.contains(&part), "{part} in {first}");
    }
    // And when the client is closed, the gateway is told that both are done with: each
    // once it has said that the port is sent on to us, and to nobody else.
    client.close().await;
    let mut after = written(&letters)[so_far.len()..].to_vec();
    after.sort();
    assert_eq!(
        after,
        [
            said("DeletePortMapping", "TCP", ""),
            said("DeletePortMapping", "UDP", ""),
            said("GetSpecificPortMappingEntry", "TCP", ""),
            said("GetSpecificPortMappingEntry", "UDP", ""),
        ]
    );

    // A gateway whose port is somebody else's already says so, and that is the end of
    // it: the port is theirs, and the gateway is not told to stop sending it on.
    let (group, searched) = a_network_of_this_machine().await;
    let letters = upnp_gateway(searched, true).await;
    let forward = ForwardConfig { natpmp: Some(SocketAddrV4::new(HERE, nobody)), ssdp: group, interface: Some(HERE) };
    let client = asking(forward, true).await;
    let refused = async {
        while letters.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, refused).await.expect("in half a minute");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(client.forwarded(), None);
    client.close().await;
    assert_eq!(written(&letters), [said("AddPortMapping", "TCP", "3600")]);
}
