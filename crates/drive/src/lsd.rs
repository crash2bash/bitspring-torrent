//! Local discovery (BEP 14) as a client has it: one UDP socket at the address every
//! client on the network listens at, and one task that owns a `torrent_core::lsd::Local`.
//!
//! The socket that listens is shared: every client on a machine binds the one port,
//! which the system lets them do when each says it does not mind. What is sent, from a
//! socket of its own, goes to the network this machine is on and no further (it is not
//! passed on by a router), and comes back to the other clients on this machine too.
//!
//! It is one more way to hear of peers and nothing is lost without it: where the socket
//! cannot be had, there is no local discovery and everything else goes on.

use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::{Duration, Instant},
};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::{net::UdpSocket, sync::mpsc, task::JoinHandle, time::MissedTickBehavior};
use torrent_core::{
    lsd::{GROUP, LONGEST_PACKET, Local},
    reach::Trust,
    time::Time,
};

use crate::announce::chance;

/// How a client's local discovery is set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LsdConfig {
    /// Where everybody listens. Other than the one everybody knows only for trying things
    /// out where nobody else is to hear.
    pub group: SocketAddrV4,
    /// The address of this machine on the network it is said to: the one the system
    /// would choose, if none is given.
    pub interface: Ipv4Addr,
}

impl Default for LsdConfig {
    fn default() -> LsdConfig {
        LsdConfig { group: GROUP, interface: Ipv4Addr::UNSPECIFIED }
    }
}

pub(crate) enum Command {
    /// A torrent is here: to be listened for, and with `said` to be said to be here.
    Add {
        swarm: [u8; 20],
        said: bool,
    },
    Remove([u8; 20]),
}

/// How long a packet is waited with for the socket to take it.
const SENT_WITHIN: Duration = Duration::from_millis(50);

/// The socket that hears what is said to everybody.
fn hearing(config: &LsdConfig) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // The port is everybody's: whoever else on this machine has it keeps it, and so do we.
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    // At the address everybody is spoken to at, where the system lets a socket be: then
    // what is sent to this machine alone, from wherever, does not come to it. Where it
    // does not (Windows), the socket is at the port and hears whatever is sent there;
    // what `Local` makes of a packet from far off is then all that keeps those out.
    #[cfg(unix)]
    let at = *config.group.ip();
    #[cfg(not(unix))]
    let at = Ipv4Addr::UNSPECIFIED;
    socket.bind(&SocketAddrV4::new(at, config.group.port()).into())?;
    socket.join_multicast_v4(config.group.ip(), &config.interface)?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// The socket that says: out by the network asked for, to the others on this machine as
/// well, and to nobody past this network.
fn saying(config: &LsdConfig) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.bind(&SocketAddrV4::new(config.interface, 0).into())?;
    socket.set_multicast_if_v4(&config.interface)?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(1)?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// Starts saying and listening. `found` is given each peer heard of, for the torrent it
/// said it has. `port` is where peers come to us.
pub(crate) fn start(
    config: LsdConfig,
    trust: Trust,
    port: u16,
    found: impl Fn([u8; 20], SocketAddr) + Send + 'static,
) -> io::Result<(mpsc::Sender<Command>, JoinHandle<()>)> {
    let (socket, out) = (hearing(&config)?, saying(&config)?);
    let (commands, mut coming) = mpsc::channel(1024);
    let task = tokio::spawn(async move {
        let began = Instant::now();
        let now = || Time::from_micros(began.elapsed().as_micros() as u64);
        let cookie = format!("{:016x}", chance());
        let mut local = Local::new(trust, config.group, port, cookie, now());
        let mut second = tokio::time::interval(Duration::from_secs(1));
        second.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut packet = vec![0u8; LONGEST_PACKET + 1];
        loop {
            tokio::select! {
                received = socket.recv_from(&mut packet) => {
                    match received {
                        Ok((length, from)) => {
                            for (swarm, peer) in local.packet(from, &packet[..length], now()) {
                                found(swarm, peer);
                            }
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    }
                    // What there is to say does not change by what is heard: however
                    // much comes, it is looked at when time passes and no oftener.
                    continue;
                }
                _ = second.tick() => {}
                command = coming.recv() => match command {
                    None => break,
                    Some(Command::Add { swarm, said }) => local.add(swarm, said, now()),
                    Some(Command::Remove(swarm)) => local.remove(&swarm),
                },
            }
            if let Some(said) = local.tick(now()) {
                drop(tokio::time::timeout(SENT_WITHIN, out.send_to(&said, config.group)).await);
            }
        }
    });
    Ok((commands, task))
}
