//! The one network everything goes by, where there is to be one.
//!
//! Who puts a tunnel between this machine and the world means what goes on here to be
//! seen coming out of the tunnel's far end, and from nowhere else. A system sends by
//! whichever network gets there, and when the tunnel is gone that is another one: what
//! was hidden a moment ago is then in the open, and nobody is told. So every socket
//! there is here is made by one rule ([`Net`]), and under the rule a socket is of the
//! network that was named and can send by no other. With that network gone no socket
//! can be made, those there are can send nothing, and no name is asked after.
//!
//! How a socket is held to a network is the system's to say, and each says it its own
//! way: on Linux and Android a socket is bound to the device by its name, on Apple's
//! systems by its number, and on Windows to an address of it, which there is as much
//! (a packet leaves Windows by the network its address is of, and by no other). Where
//! a system has none of these, or will not let us (an old Android), no socket is made:
//! what cannot be held to the network is not sent by another.
//!
//! A name is asked after by the system, of whoever it asks: that is not ours to hold
//! to a network. With the tunnel up that is whoever the tunnel had the system ask; and
//! no name is asked after unless the network was just looked at and is there and up.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::{
    net::{TcpListener, TcpSocket, TcpStream, ToSocketAddrs, UdpSocket, lookup_host},
    sync::watch,
};

/// Why nothing is made or asked while the network everything goes by is away.
pub(crate) const NOT_THERE: &str = "the network everything is to go by is not there";

/// For how long what was seen of the network is gone by before it is looked at again.
const SEEN_FOR: Duration = Duration::from_millis(500);

/// A network of this machine's as it is at a moment: which it is to the system, and
/// the addresses this machine has on it, where those are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    /// The number the system knows it by. Another, where it went and came back.
    pub index: u32,
    pub v4: Option<Ipv4Addr>,
    /// Known on Windows alone, where a socket is held to the network by it.
    pub v6: Option<Ipv6Addr>,
}

/// The network of this name as it is now, if it is there: `utun4`, `wg0`, `Wi-Fi`.
pub fn network(name: &str) -> Option<Network> {
    sys::look(&named(name)?)
}

/// The longest name a network has: in bytes where it is a device's name, and in the
/// 16-bit units Windows writes a name in where it is what Windows shows one by.
const LONGEST_NAME: usize = if cfg!(unix) { 15 } else { 256 };

/// The network a name is the name of, if it can be one's at all. A name with a zero
/// in it, or longer than a network's is, is nobody's: a system that reads names up to
/// a zero would take such a one for another, or for none, which is no rule at all.
fn named(name: &str) -> Option<String> {
    let name = stand_in(name)?;
    let long = if cfg!(unix) { name.len() } else { name.encode_utf16().count() };
    (!name.is_empty() && long <= LONGEST_NAME && !name.contains('\0')).then_some(name)
}

/// Marks what a socket sends from now on with the class the networks it crosses may
/// sort it by (DSCP, RFC 2474: the six bits at the top of the byte that was once the
/// "type of service"): for a router at home that is told to let such a class wait
/// behind calls and games. Asked of the system and no more: where it will not, what
/// is sent goes unmarked as it did, and nothing is the worse for it. Windows takes
/// the asking and marks nothing without a policy of its own; and over IPv6 it is
/// asked where the system has a way to ask it.
pub(crate) fn mark<'s>(socket: impl Into<SockRef<'s>>, dscp: Option<u8>) {
    let Some(dscp) = dscp else { return };
    let (socket, class) = (socket.into(), u32::from(dscp.min(MOST_DSCP)) << 2);
    match socket.local_addr().ok().and_then(|at| at.as_socket()) {
        Some(SocketAddr::V4(_)) => drop(socket.set_tos_v4(class)),
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
        Some(SocketAddr::V6(_)) => drop(socket.set_tclass_v6(class)),
        _ => {}
    }
}

/// The highest class there is to mark with: six bits of it.
pub const MOST_DSCP: u8 = 63;

/// The rule every socket is made by: by any network, as the system would have it, or
/// by the one that was named and no other.
#[derive(Clone, Default)]
pub(crate) struct Net(Option<Arc<Only>>);

struct Only {
    name: String,
    seen: Mutex<Option<(Instant, Option<Network>)>>,
}

impl Net {
    /// By the network of this name and no other; by any, where none is named.
    pub(crate) fn of(name: Option<&str>) -> Net {
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        Net(name.map(|name| Arc::new(Only { name: name.to_owned(), seen: Mutex::default() })))
    }

    /// Whether there is one network everything goes by.
    pub(crate) fn only(&self) -> bool {
        self.0.is_some()
    }

    /// The network everything goes by, as it is now or was a moment ago: none where it
    /// is not there, and where there is no such rule.
    pub(crate) fn now(&self) -> Option<Network> {
        let only = self.0.as_deref()?;
        let seen = *only.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match seen {
            Some((at, network)) if at.elapsed() < SEEN_FOR => network,
            _ => self.looked_at(),
        }
    }

    /// The network everything goes by as it is this moment, whatever was seen of it
    /// a moment ago: for what is not to be done on the word of a moment ago.
    fn looked_at(&self) -> Option<Network> {
        let only = self.0.as_deref()?;
        let network = network(&only.name);
        *only.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), network));
        network
    }

    /// Waits for the one network everything goes by to be there; not at all, where it
    /// is, and where there is no such rule.
    pub(crate) async fn when_there(&self) {
        while self.there() == Some(false) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Whether the one network everything goes by is there; nothing, where there is no
    /// such rule.
    pub(crate) fn there(&self) -> Option<bool> {
        self.only().then(|| self.now().is_some())
    }

    /// Holds a socket that is not yet anywhere to the network everything goes by, and
    /// says where it is to be: `at`, or an address of that network where it is by an
    /// address that a socket is held (and `at` is no address of its own).
    pub(crate) fn hold(&self, socket: &Socket, at: SocketAddr) -> io::Result<SocketAddr> {
        let Some(only) = self.0.as_deref() else { return Ok(at) };
        let name = named(&only.name).ok_or_else(not_there)?;
        sys::hold(socket, &name, at)
    }

    /// Goes to an address over TCP.
    pub(crate) async fn tcp(&self, to: SocketAddr) -> io::Result<TcpStream> {
        if !self.only() {
            return TcpStream::connect(to).await;
        }
        let socket = if to.is_ipv6() { TcpSocket::new_v6() } else { TcpSocket::new_v4() }?;
        let any: IpAddr = if to.is_ipv6() { Ipv6Addr::UNSPECIFIED.into() } else { Ipv4Addr::UNSPECIFIED.into() };
        let at = self.hold(&SockRef::from(&socket), SocketAddr::new(any, 0))?;
        if !at.ip().is_unspecified() {
            socket.bind(at)?;
        }
        socket.connect(to).await
    }

    /// A socket over UDP at an address of this machine's.
    pub(crate) async fn udp(&self, at: SocketAddr) -> io::Result<UdpSocket> {
        if !self.only() {
            return UdpSocket::bind(at).await;
        }
        let socket = Socket::new(Domain::for_address(at), Type::DGRAM, Some(Protocol::UDP))?;
        if at.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        socket.set_nonblocking(true)?;
        let at = self.hold(&socket, at)?;
        socket.bind(&at.into())?;
        UdpSocket::from_std(socket.into())
    }

    /// A socket that those who come over TCP come to, over IPv4.
    pub(crate) async fn listener(&self, at: SocketAddr) -> io::Result<TcpListener> {
        if !self.only() {
            return TcpListener::bind(at).await;
        }
        let socket = Socket::new(Domain::for_address(at), Type::STREAM, None)?;
        // As a port that is listened at is asked for everywhere but on Windows, where
        // this would be to share it with whoever asks next.
        #[cfg(unix)]
        socket.set_reuse_address(true)?;
        socket.set_nonblocking(true)?;
        let at = self.hold(&socket, at)?;
        socket.bind(&at.into())?;
        socket.listen(1024)?;
        TcpListener::from_std(socket.into())
    }

    /// The addresses a name is the name of, as whoever the system asks has it. Nobody
    /// is asked while the network everything goes by is away: the system would ask by
    /// whichever network is left. So that network is looked at now, each time, and
    /// not taken to be there on the word of a moment ago: by the one that asks, right
    /// before it does, and not by one that then waits its turn to ask. (What the
    /// system does once it was asked, and for how long, is the system's.)
    pub(crate) async fn names<T>(&self, of: T) -> io::Result<Vec<SocketAddr>>
    where
        T: ToSocketAddrs + std::net::ToSocketAddrs + Send + 'static,
    {
        if !self.only() {
            return Ok(lookup_host(of).await?.collect());
        }
        let net = self.clone();
        let asking = tokio::task::spawn_blocking(move || {
            if net.looked_at().is_none() {
                return Err(not_there());
            }
            Ok(std::net::ToSocketAddrs::to_socket_addrs(&of)?.collect())
        });
        asking.await.map_err(io::Error::other)?
    }

    /// The address this machine goes out into the world by: over the network
    /// everything goes by, where there is one. Nothing is sent to find out.
    pub(crate) fn out_by(&self) -> Option<Ipv4Addr> {
        if self.only() {
            return self.now()?.v4;
        }
        sends_from(&Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?)
    }
}

fn not_there() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, NOT_THERE)
}

/// The network a name is taken for. Its own, but for one a test has say it is another
/// or none: a network cannot be had to come and go for the asking.
#[cfg(not(test))]
fn stand_in(name: &str) -> Option<String> {
    Some(name.to_owned())
}

#[cfg(test)]
fn stand_in(name: &str) -> Option<String> {
    let said = tests::STAND_INS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match said.as_ref().and_then(|said| said.get(name)) {
        Some(other) => other.clone(),
        None => Some(name.to_owned()),
    }
}

/// A socket over UDP that is another when the network everything goes by is: what
/// reads from it and writes to it goes on as it was, with nothing to read and no way
/// to write while there is none.
pub(crate) struct Udp {
    held: watch::Sender<Option<Arc<UdpSocket>>>,
    newer: bool,
}

impl Udp {
    /// One that there is yet no socket of: over IPv6, or over IPv4.
    pub(crate) fn none(newer: bool) -> Udp {
        Udp { held: watch::Sender::new(None), newer }
    }

    pub(crate) fn of(socket: UdpSocket) -> Udp {
        let newer = socket.local_addr().is_ok_and(|at| at.is_ipv6());
        Udp { held: watch::Sender::new(Some(Arc::new(socket))), newer }
    }

    /// This socket from now on, or none.
    pub(crate) fn put(&self, socket: Option<UdpSocket>) {
        self.held.send_replace(socket.map(Arc::new));
    }

    pub(crate) fn is_ipv6(&self) -> bool {
        self.newer
    }

    fn now(&self) -> io::Result<Arc<UdpSocket>> {
        self.held.borrow().clone().ok_or_else(not_there)
    }

    #[cfg(test)]
    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.now()?.local_addr()
    }

    /// What comes next, to whichever socket there is by then.
    pub(crate) async fn recv_from(&self, into: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut held = self.held.subscribe();
        loop {
            let socket = held.borrow_and_update().clone();
            match socket {
                Some(socket) => tokio::select! {
                    received = socket.recv_from(into) => return received,
                    _ = held.changed() => {}
                },
                // Whoever would put one here is gone: there is nothing to come, ever.
                None if held.changed().await.is_err() => std::future::pending().await,
                None => {}
            }
        }
    }

    pub(crate) fn try_send_to(&self, bytes: &[u8], to: SocketAddr) -> io::Result<usize> {
        self.now()?.try_send_to(bytes, to)
    }

    pub(crate) async fn send_to(&self, bytes: &[u8], to: SocketAddr) -> io::Result<usize> {
        self.now()?.send_to(bytes, to).await
    }
}

/// A socket that those who come over TCP come to, which is another when the network
/// everything goes by is: nobody comes while there is none.
pub(crate) struct Listener(watch::Sender<Option<Arc<TcpListener>>>);

impl Listener {
    pub(crate) fn of(listener: Option<TcpListener>) -> Listener {
        Listener(watch::Sender::new(listener.map(Arc::new)))
    }

    /// This socket from now on, or none.
    pub(crate) fn put(&self, listener: Option<TcpListener>) {
        self.0.send_replace(listener.map(Arc::new));
    }

    /// Whoever comes next, to whichever socket there is by then.
    pub(crate) async fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let mut held = self.0.subscribe();
        loop {
            let listener = held.borrow_and_update().clone();
            match listener {
                Some(listener) => tokio::select! {
                    came = listener.accept() => return came,
                    _ = held.changed() => {}
                },
                None if held.changed().await.is_err() => std::future::pending().await,
                None => {}
            }
        }
    }
}

/// The address a socket would send from to somewhere in the world, as the system has
/// it for that socket: nothing is sent to find out.
fn sends_from(socket: &Socket) -> Option<Ipv4Addr> {
    socket.connect(&SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 9)).into()).ok()?;
    match socket.local_addr().ok()?.as_socket()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Linux and Android: a socket is bound to a device by its name, and then hears what
/// comes by that device and sends by it, whatever the system's routes say.
#[cfg(any(target_os = "linux", target_os = "android"))]
mod sys {
    use super::*;

    pub(super) fn hold(socket: &Socket, name: &str, at: SocketAddr) -> io::Result<SocketAddr> {
        // To the device of exactly this name, which there is: a name the system
        // knows no device by is not handed to it to make what it will of.
        index_of(name).ok_or_else(not_there)?;
        socket.bind_device(Some(name.as_bytes()))?;
        Ok(at)
    }

    pub(super) fn look(name: &str) -> Option<Network> {
        let index = index_of(name)?;
        // A socket that can be bound to it is how it is known that sockets can be:
        // where the system will not have it, the network is as good as not there.
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
        socket.bind_device(Some(name.as_bytes())).ok()?;
        up(&socket, name).then(|| Network { index, v4: sends_from(&socket), v6: None })
    }
}

/// Apple's systems: a socket is bound to a network by the number the system knows it
/// by, once for each of IPv4 and IPv6.
#[cfg(target_vendor = "apple")]
mod sys {
    use std::num::NonZeroU32;

    use super::*;

    fn bind(socket: &Socket, index: u32, newer: bool) -> io::Result<()> {
        let index = NonZeroU32::new(index);
        if newer { socket.bind_device_by_index_v6(index) } else { socket.bind_device_by_index_v4(index) }
    }

    pub(super) fn hold(socket: &Socket, name: &str, at: SocketAddr) -> io::Result<SocketAddr> {
        // By the number it has now: a network that went and came back may have another.
        bind(socket, index_of(name).ok_or_else(not_there)?, at.is_ipv6())?;
        Ok(at)
    }

    pub(super) fn look(name: &str) -> Option<Network> {
        let index = index_of(name)?;
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
        bind(&socket, index, false).ok()?;
        up(&socket, name).then(|| Network { index, v4: sends_from(&socket), v6: None })
    }
}

/// Whether a network is up and has what it sends by: a tunnel that is set up and not
/// connected is there by its name and its number, and is no way to anywhere.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn up(socket: &Socket, name: &str) -> bool {
    use std::os::fd::AsRawFd;
    /// What the system is asked for a network's flags by. (On Apple's systems the
    /// library has no name for it: `_IOWR('i', 17, struct ifreq)`.)
    #[cfg(target_vendor = "apple")]
    const FLAGS_OF: libc::c_ulong = 0xc020_6911;
    #[cfg(not(target_vendor = "apple"))]
    const FLAGS_OF: libc::c_ulong = libc::SIOCGIFFLAGS as libc::c_ulong;
    // SAFETY: the structure is one of numbers and bytes, of which all zeros is one.
    let mut asked: libc::ifreq = unsafe { std::mem::zeroed() };
    // The name, and a zero after it that was there already: it is shorter than the room.
    if name.len() >= asked.ifr_name.len() {
        return false;
    }
    for (to, from) in asked.ifr_name.iter_mut().zip(name.bytes()) {
        *to = from as libc::c_char;
    }
    // SAFETY: the socket is open for as long as the call is; `asked` is the structure
    // this question is asked with, ours to be written to, with a name that ends in a
    // zero; and the system writes no more than the structure.
    if unsafe { libc::ioctl(socket.as_raw_fd(), FLAGS_OF as _, &mut asked) } != 0 {
        return false;
    }
    // SAFETY: the flags are what the system wrote there, in answer to that question.
    let flags = libc::c_int::from(unsafe { asked.ifr_ifru.ifru_flags });
    let both = libc::IFF_UP | libc::IFF_RUNNING;
    flags & both == both
}

/// The number the system knows a network by, if there is one of that name.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn index_of(name: &str) -> Option<u32> {
    let name = std::ffi::CString::new(name).ok()?;
    // SAFETY: `name` is a string that ends in a zero and is there for as long as the
    // call is, which is all `if_nametoindex` asks of what it is given; it keeps nothing.
    match unsafe { libc::if_nametoindex(name.as_ptr()) } {
        0 => None,
        index => Some(index),
    }
}

/// Windows: a socket is at an address of the network, and what is sent from an address
/// leaves by the network that address is of and by no other, as Windows is unless it
/// was set to be otherwise; so the socket is told as well which network it sends by.
#[cfg(windows)]
mod sys {
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
        NetworkManagement::{
            IpHelper::{
                GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
                IP_ADAPTER_ADDRESSES_LH,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::{
            AF_INET, AF_INET6, AF_UNSPEC, IP_UNICAST_IF, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKADDR_IN,
            SOCKADDR_IN6, SOCKET, setsockopt,
        },
    };

    use super::*;

    pub(super) fn hold(socket: &Socket, name: &str, at: SocketAddr) -> io::Result<SocketAddr> {
        use std::os::windows::io::AsRawSocket;
        let network = look(name).ok_or_else(not_there)?;
        // That it has an address of this kind at all, before anything is asked of the
        // socket: a network with none is said to have none, whatever the system would
        // have said of its number.
        let ours: Option<IpAddr> = if at.is_ipv6() { network.v6.map(Into::into) } else { network.v4.map(Into::into) };
        let no_address = || io::Error::new(io::ErrorKind::AddrNotAvailable, "that network has no address of this kind");
        let ours = ours.ok_or_else(no_address)?;
        // An address that was asked for and is not that network's is not gone by.
        if !at.ip().is_unspecified() && at.ip() != ours {
            return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "that address is not of that network"));
        }
        // The network it sends by, by the number the system knows that by: which is
        // written as the wire writes numbers for the older kind of address, and as
        // this machine does for the newer.
        let (level, option, number) = if at.is_ipv6() {
            (IPPROTO_IPV6, IPV6_UNICAST_IF, network.index.to_ne_bytes())
        } else {
            (IPPROTO_IP, IP_UNICAST_IF, network.index.to_be_bytes())
        };
        // SAFETY: the socket is open for as long as the call is, and `number` is the
        // four bytes the call is told it is, which it reads and does not keep.
        if unsafe { setsockopt(socket.as_raw_socket() as SOCKET, level, option, number.as_ptr(), 4) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(SocketAddr::new(ours, at.port()))
    }

    /// A string of the system's, as far as its zero.
    ///
    /// SAFETY: `wide` is null, or points to 16-bit units that end in a zero and are
    /// there for as long as what is returned is looked at.
    unsafe fn said(wide: *const u16) -> String {
        if wide.is_null() {
            return String::new();
        }
        let mut length = 0;
        // SAFETY: as the caller says, there is a zero to stop at.
        while unsafe { *wide.add(length) } != 0 {
            length += 1;
        }
        // SAFETY: `length` units from `wide` were just read.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, length) })
    }

    pub(super) fn look(name: &str) -> Option<Network> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        // As much room as the system says it needs, asked for again if what there is
        // to say grew in between. In units of eight bytes: what is written there is
        // read as structures that are to lie at such.
        let mut size: u32 = 16 * 1024;
        let mut room: Vec<u64> = Vec::new();
        for _ in 0..4 {
            room = vec![0u64; (size as usize).div_ceil(8)];
            let list = room.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            // SAFETY: `list` points to `size` bytes or more that are ours to write,
            // and `size` says how many; the system writes no more than that, and says
            // in `size` how many it would need where these are too few.
            match unsafe { GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), list, &mut size) } {
                ERROR_SUCCESS => break,
                ERROR_BUFFER_OVERFLOW => room.clear(),
                _ => return None,
            }
        }
        if room.is_empty() {
            return None;
        }
        let mut next = room.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !next.is_null() {
            // SAFETY: `next` is the start of `room`, which the system filled with a
            // list of these, or a `Next` of one of them, which is null or points to
            // another in `room`; `room` is not touched while the list is read.
            let adapter = unsafe { &*next };
            next = adapter.Next;
            // SAFETY: the system's own strings, in `room`, each ending in a zero.
            let named = unsafe { said(adapter.FriendlyName) };
            if named != name || adapter.OperStatus != IfOperStatusUp {
                continue;
            }
            let (mut v4, mut v6) = (None, None);
            let mut address = adapter.FirstUnicastAddress;
            while !address.is_null() {
                // SAFETY: null, or one of the adapter's addresses in `room`, as above.
                let unicast = unsafe { &*address };
                address = unicast.Next;
                let at = unicast.Address.lpSockaddr;
                if at.is_null() {
                    continue;
                }
                // SAFETY: `at` points to an address of the kind its first field says,
                // which is as long as that kind is: so the system has it.
                match unsafe { (*at).sa_family } {
                    AF_INET if v4.is_none() => {
                        // SAFETY: of this kind, by what was just read.
                        let ip = unsafe { (*at.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr };
                        v4 = Some(Ipv4Addr::from(ip.to_ne_bytes()));
                    }
                    AF_INET6 if v6.is_none() => {
                        // SAFETY: of this kind, by what was just read.
                        let ip = Ipv6Addr::from(unsafe { (*at.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte });
                        // One that is good on this wire alone gets nobody anywhere.
                        if ip.segments()[0] & 0xffc0 != 0xfe80 {
                            v6 = Some(ip);
                        }
                    }
                    _ => {}
                }
            }
            // SAFETY: the two readings of this field are both a number of that size.
            let index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
            // One that has no addresses of the older kind is known by its other number.
            let index = if index == 0 { adapter.Ipv6IfIndex } else { index };
            return (v4.is_some() || v6.is_some()).then_some(Network { index, v4, v6 });
        }
        None
    }
}

/// A system that has no way to hold a socket to a network: none is made under the rule.
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple", windows)))]
mod sys {
    use super::*;

    pub(super) fn hold(_socket: &Socket, _name: &str, _at: SocketAddr) -> io::Result<SocketAddr> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "this system has no way to hold a socket to one network"))
    }

    pub(super) fn look(_name: &str) -> Option<Network> {
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use super::*;

    /// What tests have names of networks stand for: another, or none.
    pub(super) static STAND_INS: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

    /// From now on the network of this name is the one of that, or is not there.
    pub(crate) fn stands_for(name: &str, other: Option<&str>) {
        let mut said = STAND_INS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        said.get_or_insert_default().insert(name.to_owned(), other.map(str::to_owned));
    }

    /// Whether the rule can be tried here: a system that will not have a socket held
    /// to a network (an old Linux, for one who is nobody there) has nothing to try
    /// it on, which is what the rule is to come to there.
    pub(crate) fn can_be_tried() -> bool {
        // Asked of the system itself and not of what is tried: that the system will
        // not have it for one who is nobody is the one reason not to, and anything
        // else that is wrong is for the trying to find.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Ok(socket) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
            && let Err(error) = socket.bind_device(Some(ITSELF.as_bytes()))
        {
            return error.kind() != io::ErrorKind::PermissionDenied;
        }
        true
    }

    /// The network this machine speaks to itself by, as the system calls it.
    pub(crate) const ITSELF: &str = if cfg!(windows) {
        "Loopback Pseudo-Interface 1"
    } else if cfg!(target_vendor = "apple") {
        "lo0"
    } else {
        "lo"
    };

    /// What a socket is marked with is what the system says it sends with: over UDP,
    /// and over TCP at both ends of a connection.
    #[tokio::test]
    async fn a_socket_that_is_marked_sends_with_the_class_it_was_given() {
        let class = |socket: SockRef<'_>| socket.tos_v4().unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        assert_eq!(class(SockRef::from(&udp)), 0);
        mark(&udp, None);
        assert_eq!(class(SockRef::from(&udp)), 0);
        // CS1, which is what is asked to wait behind everything else.
        mark(&udp, Some(8));
        assert_eq!(class(SockRef::from(&udp)), 0x20);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (ours, theirs) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
        let (ours, theirs) = (ours.unwrap(), theirs.unwrap().0);
        // No more than six bits of it, whatever was said.
        mark(&ours, Some(200));
        mark(&theirs, Some(10));
        assert_eq!((class(SockRef::from(&ours)), class(SockRef::from(&theirs))), (63 << 2, 10 << 2));
    }

    /// A network that is there is seen, and one that is not is not; under the rule a
    /// socket is made by the one that was named, gets where that network gets, and is
    /// not made at all once it is gone. Nor is a name asked after then.
    #[tokio::test]
    async fn every_socket_is_of_the_one_network_and_none_is_made_when_it_is_gone() {
        assert_eq!(network("bs-none0"), None);
        // A name the system would read another name out of, or none, is nobody's.
        assert_eq!(network(&format!("{ITSELF}\0x")), None);
        assert_eq!(network(&format!("\0{ITSELF}")), None);
        assert_eq!(network(&"x".repeat(LONGEST_NAME + 1)), None);
        if !can_be_tried() {
            return;
        }
        assert!(network(ITSELF).is_some(), "the network this machine speaks to itself by is there and up");
        let any = Net::of(None);
        assert_eq!((any.only(), any.there()), (false, None));
        assert!(!Net::of(Some("  ")).only());

        let name = format!("bs-net-{}", std::process::id());
        stands_for(&name, Some(ITSELF));
        let net = Net::of(Some(&name));
        assert_eq!(net.there(), Some(true));
        let listener = net.listener((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let there = listener.local_addr().unwrap();
        let (gone_to, came) = tokio::join!(net.tcp(there), listener.accept());
        assert_eq!(gone_to.unwrap().local_addr().unwrap(), came.unwrap().1);
        let (ours, theirs) = (net.udp((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap(), any.udp(there).await.unwrap());
        ours.send_to(b"by the one network", there).await.unwrap();
        let mut packet = [0; 32];
        let (length, from) = theirs.recv_from(&mut packet).await.unwrap();
        assert_eq!((&packet[..length], from), (&b"by the one network"[..], ours.local_addr().unwrap()));
        assert!(net.names("127.0.0.1:1").await.is_ok());

        // It goes: what was seen of it is gone by for a moment, and no longer.
        stands_for(&name, None);
        tokio::time::sleep(SEEN_FOR + Duration::from_millis(50)).await;
        assert_eq!(net.there(), Some(false));
        let why = |error: io::Error| error.to_string();
        assert_eq!(net.tcp(there).await.map_err(why).unwrap_err(), NOT_THERE);
        assert_eq!(net.udp((Ipv4Addr::LOCALHOST, 0).into()).await.map_err(why).unwrap_err(), NOT_THERE);
        assert_eq!(net.listener((Ipv4Addr::LOCALHOST, 0).into()).await.map_err(why).unwrap_err(), NOT_THERE);
        assert_eq!(net.names("127.0.0.1:1").await.map_err(why).unwrap_err(), NOT_THERE);
        assert_eq!(net.out_by(), None);
        // By any network, there is all there ever was.
        assert!(any.tcp(there).await.is_ok());
    }

    /// A socket that is another when the network is: who reads goes on reading, from
    /// whichever there is, and nothing is written while there is none.
    #[tokio::test]
    async fn what_reads_a_socket_reads_the_next_one_when_it_is_another() {
        let udp = Arc::new(Udp::none(false));
        assert!(!udp.is_ipv6());
        assert_eq!(udp.try_send_to(b"x", (Ipv4Addr::LOCALHOST, 9).into()).unwrap_err().to_string(), NOT_THERE);
        let reading = tokio::spawn({
            let udp = udp.clone();
            async move {
                let mut packet = [0; 8];
                let mut read = Vec::new();
                while read.len() < 2 {
                    let (length, _) = udp.recv_from(&mut packet).await.unwrap();
                    read.push(packet[..length].to_vec());
                }
                read
            }
        });
        let from = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for said in [b"one", b"two"] {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let at = socket.local_addr().unwrap();
            udp.put(Some(socket));
            from.send_to(said, at).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            udp.put(None);
        }
        assert_eq!(reading.await.unwrap(), [b"one".to_vec(), b"two".to_vec()]);

        let listener = Arc::new(Listener::of(None));
        let coming = tokio::spawn({
            let listener = listener.clone();
            async move { listener.accept().await.unwrap().1 }
        });
        let real = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = real.local_addr().unwrap();
        listener.put(Some(real));
        let gone_to = TcpStream::connect(at).await.unwrap();
        assert_eq!(coming.await.unwrap(), gone_to.local_addr().unwrap());
    }
}
