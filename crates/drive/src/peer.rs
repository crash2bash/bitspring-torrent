//! A peer over TCP or uTP: the handshake, and then two tasks, one that reads whole
//! messages off the connection and one that writes ours to it.
//!
//! A peer is gone to over TCP, and over uTP (`crate::utp`) where TCP does not get
//! there or is slow to: one behind a router that lets nothing in may be reached over
//! UDP all the same, where the router lets back in what answers something sent out.
//! Whichever gets there first is the connection; what is said over it is the same.
//!
//! A connection may be hidden from whoever is between the two (`torrent_core::mse`): then
//! the two first agree on a key, and every byte after goes through a cipher, the
//! handshake too. One that comes to us is taken either way, told apart by its first
//! twenty bytes; one we go to is asked to hide first and, if it will not, gone to again in
//! the open, unless we are told to have nothing in the open or nothing hidden.
//!
//! What a peer sends is not understood here. A message is read as far as knowing how long
//! it is and that a message of its kind may be that long, and handed on whole; what it
//! means is for the torrent. So a peer that sends faster than it is listened to waits in
//! its own socket, and one that says a message is a mebibyte long is not believed.

use std::{
    collections::VecDeque,
    future::pending,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
    time::timeout,
};
use torrent_core::{
    mse::{self, Agreed, Initiator, Rc4, Responder, Step, Ways},
    socks::{Proxy, To},
    torrent::Outgoing,
    wire::{BlockRequest, Decoder, HANDSHAKE_LEN, Handshake, PIECE_HEADER_LEN, encode_piece_header},
};

use crate::{
    announce::unguessable,
    limit::{Through, Wait},
    net::{Net, mark},
    proxy::through,
    utp,
};

/// Whether what goes between a peer and us is hidden from whoever is between them.
///
/// It is hidden from equipment that slows BitTorrent down by the look of it, and from
/// nobody who means to read it: see `torrent_core::mse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Encryption {
    /// Never: a peer that comes hidden is not taken.
    Off,
    /// A peer we go to is asked to hide, and gone to in the open if it will not; one
    /// that comes is taken either way.
    #[default]
    Preferred,
    /// Always: a peer that will not hide is not a peer.
    Required,
}

/// How peers are gone to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    /// Over TCP, and over uTP where TCP does not get there or is slow to. One that
    /// comes is taken either way.
    #[default]
    Both,
    /// Over TCP alone: nothing of uTP, coming or going.
    Tcp,
    /// Over uTP alone, which gives way to everything else on the line. One that comes
    /// is taken either way.
    Utp,
}

/// By what a peer may be gone to.
#[derive(Clone)]
pub(crate) struct Going {
    pub tcp: bool,
    pub utp: Option<utp::Dialer>,
    /// Through this proxy and no other way: over TCP, whatever else there is to go by.
    pub proxy: Option<Arc<Proxy>>,
    /// By this network: any, or the one everything goes by.
    pub net: Net,
    /// What is sent over TCP is marked with this class ([`crate::net::mark`]).
    pub dscp: Option<u8>,
}

/// How long TCP is given to get there before uTP is tried beside it.
const HEAD_START: Duration = Duration::from_millis(300);

/// A connection to a peer, whichever way it was made.
pub(crate) enum Stream {
    Tcp(TcpStream),
    Utp(utp::Stream),
}

enum ReadHalf {
    Tcp(OwnedReadHalf),
    Utp(utp::Stream),
}

enum WriteHalf {
    Tcp(OwnedWriteHalf),
    Utp(utp::Stream),
}

impl Stream {
    fn into_split(self) -> (ReadHalf, WriteHalf) {
        match self {
            Stream::Tcp(stream) => {
                // Blocks are sixteen kibibytes and are written whole: waiting to fill
                // a packet gains nothing and holds small messages back.
                let _ = stream.set_nodelay(true);
                let (reading, writing) = stream.into_split();
                (ReadHalf::Tcp(reading), WriteHalf::Tcp(writing))
            }
            Stream::Utp(stream) => (ReadHalf::Utp(stream.clone()), WriteHalf::Utp(stream)),
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Tcp(stream) => Pin::new(stream).poll_read(context, into),
            Stream::Utp(stream) => Pin::new(stream).poll_read(context, into),
        }
    }
}

impl AsyncRead for ReadHalf {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            ReadHalf::Tcp(stream) => Pin::new(stream).poll_read(context, into),
            ReadHalf::Utp(stream) => Pin::new(stream).poll_read(context, into),
        }
    }
}

/// Writing goes to whichever it is: the same four things for a connection and for the
/// half of one that is written to.
macro_rules! writes_to_either {
    ($of:ident) => {
        impl AsyncWrite for $of {
            fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
                match self.get_mut() {
                    $of::Tcp(stream) => Pin::new(stream).poll_write(context, bytes),
                    $of::Utp(stream) => Pin::new(stream).poll_write(context, bytes),
                }
            }

            fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
                match self.get_mut() {
                    $of::Tcp(stream) => Pin::new(stream).poll_flush(context),
                    $of::Utp(stream) => Pin::new(stream).poll_flush(context),
                }
            }

            fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
                match self.get_mut() {
                    $of::Tcp(stream) => Pin::new(stream).poll_shutdown(context),
                    $of::Utp(stream) => Pin::new(stream).poll_shutdown(context),
                }
            }
        }
    };
}

writes_to_either!(Stream);
writes_to_either!(WriteHalf);

/// Gets to a peer, by what it may be gone to by: over TCP, and over uTP if TCP does not
/// get there or has not in a moment. Whichever gets there is the connection.
async fn reach(addr: SocketAddr, going: &Going) -> io::Result<Stream> {
    let stream = gone(addr, going).await?;
    // Over uTP it is the one socket everything goes by that is marked.
    if let Stream::Tcp(over_tcp) = &stream {
        mark(over_tcp, going.dscp);
    }
    Ok(stream)
}

async fn gone(addr: SocketAddr, going: &Going) -> io::Result<Stream> {
    if let Some(proxy) = &going.proxy {
        // Over TCP, there being no other way through it: nowhere, where TCP is not
        // to be gone over.
        if !going.tcp {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "a proxy has no way over uTP"));
        }
        return through(&going.net, proxy, To::Addr(addr)).await.map(Stream::Tcp);
    }
    let utp = match (&going.utp, going.tcp) {
        (None, true) => return Ok(Stream::Tcp(going.net.tcp(addr).await?)),
        (None, false) => return Err(io::Error::new(io::ErrorKind::Unsupported, "there is no way to go by")),
        (Some(utp), false) => return Ok(Stream::Utp(utp.dial(addr).await?)),
        (Some(utp), true) => utp,
    };
    let tcp = going.net.tcp(addr);
    tokio::pin!(tcp);
    tokio::select! {
        reached = &mut tcp => return match reached {
            Ok(stream) => Ok(Stream::Tcp(stream)),
            // Why TCP did not get there is what is said, if nothing does: it says more.
            Err(error) => utp.dial(addr).await.map(Stream::Utp).map_err(|_| error),
        },
        () = tokio::time::sleep(HEAD_START) => {}
    }
    let over_udp = utp.dial(addr);
    tokio::pin!(over_udp);
    tokio::select! {
        reached = &mut tcp => match reached {
            Ok(stream) => Ok(Stream::Tcp(stream)),
            Err(error) => over_udp.await.map(Stream::Utp).map_err(|_| error),
        },
        reached = &mut over_udp => match reached {
            Ok(stream) => Ok(Stream::Utp(stream)),
            Err(_) => tcp.await.map(Stream::Tcp),
        },
    }
}

/// How long a peer has to be reached, and then to say who it is.
pub(crate) const HANDSHAKE_WITHIN: Duration = Duration::from_secs(10);
/// How long a write may take before the peer is taken for gone.
const WRITE_WITHIN: Duration = Duration::from_secs(120);
/// How much is put together before it is written.
const WRITE_AT_ONCE: usize = 256 * 1024;
/// How many answers with hashes of a file's tree wait for their turn to go to one peer,
/// at the most: whoever asks for more meanwhile is told no. Blocks that wait are no more
/// than the peer may have asked for at once; hashes are asked for as fast as it likes.
const HASHES_WAIT: usize = 16;

/// Something to write to a peer.
pub(crate) enum ToPeer {
    Message(Outgoing),
    /// A block it asked for, read from the disk.
    Block {
        request: BlockRequest,
        data: Vec<u8>,
    },
}

/// Something that came of a peer.
pub(crate) enum FromPeer {
    /// A message, whole, its four bytes of length included.
    Frame(Vec<u8>),
    /// A block it asked for has been written to it.
    Sent(BlockRequest),
    /// The connection is over, and why.
    Closed(String),
}

fn other(text: impl Into<String>) -> io::Error {
    io::Error::other(text.into())
}

fn too_late<T>(_: T) -> io::Error {
    io::Error::from(io::ErrorKind::TimedOut)
}

/// What is read of a connection: what came with its opening first, and then what the
/// socket gives, through the cipher if there is one.
struct Reading<S> {
    socket: S,
    cipher: Option<Rc4>,
    /// What came already and is not read yet, as it is to be read.
    already: Vec<u8>,
    at: usize,
}

impl<S: AsyncReadExt + Unpin> Reading<S> {
    async fn exact(&mut self, into: &mut [u8]) -> io::Result<()> {
        let here = (self.already.len() - self.at).min(into.len());
        into[..here].copy_from_slice(&self.already[self.at..self.at + here]);
        self.at += here;
        if self.at == self.already.len() {
            (self.already, self.at) = (Vec::new(), 0);
        }
        if here < into.len() {
            self.socket.read_exact(&mut into[here..]).await?;
            if let Some(cipher) = &mut self.cipher {
                cipher.apply(&mut into[here..]);
            }
        }
        Ok(())
    }

    async fn handshake(&mut self) -> io::Result<Handshake> {
        let mut bytes = [0; HANDSHAKE_LEN];
        self.exact(&mut bytes).await?;
        match Handshake::decode(&bytes) {
            Ok(Some(handshake)) => Ok(handshake),
            Ok(None) => Err(other("a handshake cut short")),
            Err(error) => Err(other(error.to_string())),
        }
    }
}

/// A connection to a peer whose handshake has been heard.
pub(crate) struct Sock {
    reading: Reading<Stream>,
    /// What is written to it goes through this, if it is hidden.
    cipher: Option<Rc4>,
}

impl Sock {
    fn in_the_open(stream: Stream, already: Vec<u8>) -> Sock {
        Sock { reading: Reading { socket: stream, cipher: None, already, at: 0 }, cipher: None }
    }

    /// Says this to a peer that came, and closes, not waiting long: for one that is
    /// not taken in, and is to know whom it came to.
    pub(crate) async fn say_and_close(mut self, mut bytes: Vec<u8>) {
        if let Some(cipher) = &mut self.cipher {
            cipher.apply(&mut bytes);
        }
        let saying = async {
            self.reading.socket.write_all(&bytes).await?;
            self.reading.socket.shutdown().await
        };
        let _ = timeout(HANDSHAKE_WITHIN, saying).await;
    }

    fn agreed(stream: Stream, agreed: Agreed) -> Sock {
        let reading = Reading { socket: stream, cipher: agreed.read, already: agreed.already, at: 0 };
        Sock { reading, cipher: agreed.write }
    }

    /// Whether what goes over it is hidden.
    pub(crate) fn hidden(&self) -> bool {
        self.cipher.is_some()
    }

    /// Whether it goes over uTP.
    pub(crate) fn over_utp(&self) -> bool {
        matches!(self.reading.socket, Stream::Utp(_))
    }
}

/// Agrees on a key with a peer we came to, our handshake going with the exchange.
async fn agree(stream: &mut Stream, ours: &Handshake, ways: Ways) -> io::Result<Agreed> {
    let mut first = Vec::with_capacity(HANDSHAKE_LEN);
    ours.encode(&mut first);
    let mut out = Vec::new();
    let mut exchange = Initiator::new(ours.info_hash, ways, unguessable()?, &first, &mut out);
    let mut came = [0; 1024];
    loop {
        stream.write_all(&out).await?;
        out.clear();
        let length = stream.read(&mut came).await?;
        if length == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Step::Done(agreed) =
            exchange.feed(&came[..length], &mut out).map_err(|error| other(error.to_string()))?
        {
            return Ok(*agreed);
        }
    }
}

/// A peer that was gone to and is not met.
#[derive(Debug)]
pub(crate) struct Unmet {
    /// It was there, and what came of it was not a peer of this torrent's that will
    /// have us: which no other way of going to it would change.
    pub reached: bool,
}

/// What came of asking a peer that was gone to, to hide what goes between us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hiding {
    /// It was asked and agreed, to hide or to go through the asking and then not.
    Agreed,
    /// It was asked and would not, or did not know how: it is here in the open.
    WouldNot,
    /// It was not asked: it was gone to in the open, and that was enough.
    NotAsked,
}

/// Reaches a peer and shakes hands: ours first, as the one who came. Hidden if it may be
/// and the peer will; in the open if it may be and the peer will not. Or the other way
/// about, where either may be and it is said that this one would not, lately
/// (`open_first`): in the open, and hidden if in the open it says nothing we know.
pub(crate) async fn dial(
    addr: SocketAddr,
    ours: Handshake,
    encryption: Encryption,
    open_first: bool,
    going: Going,
) -> Result<(Sock, Handshake, Hiding), Unmet> {
    let reached = AtomicBool::new(false);
    let met = shaken(addr, ours, encryption, open_first, going, &reached).await;
    met.map_err(|_| Unmet { reached: reached.load(Ordering::Relaxed) })
}

async fn shaken(
    addr: SocketAddr,
    ours: Handshake,
    encryption: Encryption,
    open_first: bool,
    going: Going,
    reached: &AtomicBool,
) -> io::Result<(Sock, Handshake, Hiding)> {
    let same_torrent = |theirs: Handshake| {
        if theirs.info_hash == ours.info_hash { Ok(theirs) } else { Err(other("it answered for another torrent")) }
    };
    // Each way of going to it says one of three things: it is met; it is there and
    // this way is not how it is met, which the other may be; or there is no meeting
    // it, whichever way it is gone to.
    let hidden = async || -> io::Result<io::Result<(Sock, Handshake)>> {
        let mut stream = timeout(HANDSHAKE_WITHIN, reach(addr, &going)).await.map_err(too_late)??;
        reached.store(true, Ordering::Relaxed);
        // Through the cipher only, if nothing is to be in the open; else as the peer likes.
        let ways = Ways { rc4: true, open: encryption == Encryption::Preferred };
        match timeout(HANDSHAKE_WITHIN, agree(&mut stream, &ours, ways)).await {
            Ok(Ok(agreed)) => {
                let mut sock = Sock::agreed(stream, agreed);
                let theirs = timeout(HANDSHAKE_WITHIN, sock.reading.handshake()).await.map_err(too_late)??;
                Ok(Ok((sock, same_torrent(theirs)?)))
            }
            // It is there and will not hide, or does not know how.
            Ok(Err(error)) => Ok(Err(error)),
            Err(late) => Ok(Err(too_late(late))),
        }
    };
    let open = async || -> io::Result<io::Result<(Sock, Handshake)>> {
        let was_reached = reached.load(Ordering::Relaxed);
        let shake = async {
            let mut stream = reach(addr, &going).await?;
            reached.store(true, Ordering::Relaxed);
            let mut bytes = Vec::with_capacity(HANDSHAKE_LEN);
            ours.encode(&mut bytes);
            // It is there, and takes nothing or says nothing we know: in the open.
            if let Err(error) = stream.write_all(&bytes).await {
                return Ok(Err(error));
            }
            let mut sock = Sock::in_the_open(stream, Vec::new());
            match sock.reading.handshake().await {
                Ok(theirs) => Ok(Ok((sock, same_torrent(theirs)?))),
                Err(error) => Ok(Err(error)),
            }
        };
        match timeout(HANDSHAKE_WITHIN, shake).await {
            Ok(shaken) => shaken,
            // Too long in getting there is not being there; too long in answering,
            // by one that was got to this time, is saying nothing.
            Err(late) if reached.load(Ordering::Relaxed) && !was_reached => Ok(Err(too_late(late))),
            Err(late) => Err(too_late(late)),
        }
    };
    let (sock, theirs, hiding) = match (encryption, open_first) {
        (Encryption::Off, _) => {
            let (sock, theirs) = open().await??;
            (sock, theirs, Hiding::NotAsked)
        }
        (Encryption::Required, _) => {
            let (sock, theirs) = hidden().await??;
            (sock, theirs, Hiding::Agreed)
        }
        // Then in the open, by a connection made anew.
        (Encryption::Preferred, false) => match hidden().await? {
            Ok((sock, theirs)) => (sock, theirs, Hiding::Agreed),
            Err(_) => {
                let (sock, theirs) = open().await??;
                (sock, theirs, Hiding::WouldNot)
            }
        },
        // It would not, the last time; if in the open it is nobody, it is asked after
        // all: it may be one that will have nothing else by now, or somebody else.
        (Encryption::Preferred, true) => match open().await? {
            Ok((sock, theirs)) => (sock, theirs, Hiding::NotAsked),
            Err(_) => {
                let (sock, theirs) = hidden().await??;
                (sock, theirs, Hiding::Agreed)
            }
        },
    };
    Ok((sock, theirs, hiding))
}

/// Hears who a peer that came to us is, and for which torrent: in the open, or hidden,
/// by how it begins. Ours is not sent yet: that is for whoever has the torrent, if
/// anybody has. `which` says which torrent of ours goes by a name (`mse::named`).
pub(crate) async fn greeted(
    mut stream: Stream,
    encryption: Encryption,
    mut which: impl FnMut(&[u8; 20]) -> Option<[u8; 20]>,
) -> io::Result<(Sock, Handshake)> {
    let greeting = async {
        let mut start = [0; 20];
        stream.read_exact(&mut start).await?;
        if start == *mse::PLAIN_START {
            if encryption == Encryption::Required {
                return Err(other("it came in the open"));
            }
            let mut sock = Sock::in_the_open(stream, start.to_vec());
            let theirs = sock.reading.handshake().await?;
            return Ok((sock, theirs));
        }
        if encryption == Encryption::Off {
            return Err(other("it came with no handshake"));
        }
        let ways = Ways { rc4: true, open: encryption == Encryption::Preferred };
        let mut exchange = Responder::new(ways, unguessable()?);
        let (mut out, mut came) = (Vec::new(), [0; 1024]);
        let mut length = start.len();
        came[..length].copy_from_slice(&start);
        let agreed = loop {
            let step =
                exchange.feed(&came[..length], &mut out, &mut which).map_err(|error| other(error.to_string()))?;
            stream.write_all(&out).await?;
            out.clear();
            if let Step::Done(agreed) = step {
                break *agreed;
            }
            length = stream.read(&mut came).await?;
            if length == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        };
        let skey = agreed.skey;
        let mut sock = Sock::agreed(stream, agreed);
        let theirs = sock.reading.handshake().await?;
        // The torrent the key was agreed for, and no other behind it.
        if theirs.info_hash != skey {
            return Err(other("it came for one torrent and greeted for another"));
        }
        Ok((sock, theirs))
    };
    timeout(HANDSHAKE_WITHIN, greeting).await.map_err(too_late)?
}

/// The number a block goes under, of the numbers messages have.
const PIECE: u8 = 7;

/// Reads messages until the peer is gone or sends what is no message. A block is
/// counted against what may come before it is read, and is not read while the disk is
/// behind with what came before: what is left unread is what tells the peer to send
/// no faster.
async fn read<E>(
    mut socket: Reading<ReadHalf>,
    decoder: Decoder,
    limits: Through,
    events: &mpsc::Sender<E>,
    wrap: &impl Fn(FromPeer) -> E,
) -> String {
    loop {
        // The length, and with it the kind: enough to know whether to read the rest.
        let mut head = [0; 5];
        if let Err(error) = socket.exact(&mut head[..4]).await {
            return error.to_string();
        }
        let mut frame = if head[..4] == [0; 4] {
            head[..4].to_vec()
        } else {
            if let Err(error) = socket.exact(&mut head[4..]).await {
                return error.to_string();
            }
            let needed = match decoder.needed(&head) {
                Ok(Some(needed)) => needed,
                Ok(None) => return "a message with no length".to_owned(),
                Err(error) => return error.to_string(),
            };
            if head[4] == PIECE {
                // Not before the disk has room for it, nor faster than may be.
                limits.turn_to_come(needed.saturating_sub(PIECE_HEADER_LEN)).await;
            }
            let mut frame = vec![0; needed];
            frame[..5].copy_from_slice(&head);
            frame
        };
        if frame.len() > 5
            && let Err(error) = socket.exact(&mut frame[5..]).await
        {
            return error.to_string();
        }
        if events.send(wrap(FromPeer::Frame(frame))).await.is_err() {
            return "nobody is listening".to_owned();
        }
    }
}

/// Writes what there is to write, as much at once as has gathered. A block waits its
/// turn under what may go, and so do hashes of a file's tree, which are as much as a
/// block and asked for as cheaply: [`HASHES_WAIT`] of those and no more, the rest being
/// answered with a no. Nothing else waits behind them: what else is said to a peer is
/// little, and some of it is what keeps blocks coming from it.
async fn write<E>(
    mut socket: WriteHalf,
    mut cipher: Option<Rc4>,
    greeting: Vec<u8>,
    mut to_write: mpsc::Receiver<ToPeer>,
    limits: Through,
    events: &mpsc::Sender<E>,
    wrap: &impl Fn(FromPeer) -> E,
) -> String {
    let mut bytes = greeting;
    let mut blocks = Vec::new();
    // What waits, in the order it is to go, and the wait of the first: a block, with
    // what asked for it, or a message as it is written.
    let mut held: VecDeque<(Option<BlockRequest>, Vec<u8>)> = VecDeque::new();
    let mut turn: Option<Wait> = None;
    let put =
        |bytes: &mut Vec<u8>, blocks: &mut Vec<BlockRequest>, (request, data): (Option<BlockRequest>, Vec<u8>)| {
            if let Some(request) = request {
                encode_piece_header(request.piece, request.begin, data.len() as u32, bytes);
                blocks.push(request);
            }
            bytes.extend_from_slice(&data);
        };
    let take = |bytes: &mut Vec<u8>, held: &mut VecDeque<(Option<BlockRequest>, Vec<u8>)>, what: ToPeer| match what {
        ToPeer::Message(Outgoing::Hashes { request, .. })
            if held.iter().filter(|(block, _)| block.is_none()).count() >= HASHES_WAIT =>
        {
            Outgoing::HashReject(request).as_message().encode(bytes)
        }
        ToPeer::Message(message @ Outgoing::Hashes { .. }) => {
            let mut written = Vec::new();
            message.as_message().encode(&mut written);
            held.push_back((None, written));
        }
        ToPeer::Message(message) => message.as_message().encode(bytes),
        ToPeer::Block { request, data } => held.push_back((Some(request), data)),
    };
    loop {
        // What can go now: everything that waits whose turn it is, and everything else.
        loop {
            while turn.is_none()
                && let Some((_, data)) = held.front()
            {
                turn = limits.going(data.len());
                if turn.is_none()
                    && let Some(waited) = held.pop_front()
                {
                    put(&mut bytes, &mut blocks, waited);
                }
            }
            if bytes.len() >= WRITE_AT_ONCE {
                break;
            }
            match to_write.try_recv() {
                Ok(what) => take(&mut bytes, &mut held, what),
                Err(_) => break,
            }
        }
        if bytes.is_empty() {
            let its_turn = async {
                match &mut turn {
                    Some(turn) => turn.over().await,
                    None => pending().await,
                }
            };
            tokio::select! {
                what = to_write.recv() => match what {
                    Some(what) => take(&mut bytes, &mut held, what),
                    None => return "closed by us".to_owned(),
                },
                () = its_turn => {
                    turn = None;
                    if let Some(waited) = held.pop_front() {
                        put(&mut bytes, &mut blocks, waited);
                    }
                }
            }
            continue;
        }
        if let Some(cipher) = &mut cipher {
            cipher.apply(&mut bytes);
        }
        match timeout(WRITE_WITHIN, socket.write_all(&bytes)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return error.to_string(),
            Err(_) => return "it takes nothing we send".to_owned(),
        }
        bytes.clear();
        for request in blocks.drain(..) {
            if events.send(wrap(FromPeer::Sent(request))).await.is_err() {
                return "nobody is listening".to_owned();
            }
        }
    }
}

/// A connection that is running: what to write to it goes in here, and dropping this
/// ends it.
pub(crate) struct Line {
    pub to_write: mpsc::Sender<ToPeer>,
    /// What reads it, and what writes to it.
    pub tasks: [tokio::task::AbortHandle; 2],
    /// What waits to be written is written before it ends (`Line::end_when_said`).
    said_first: bool,
}

impl Drop for Line {
    fn drop(&mut self) {
        let [reader, writer] = &self.tasks;
        reader.abort();
        if !self.said_first {
            writer.abort();
        }
    }
}

/// How long what waits to be written to a peer that is let go has to be written in.
const SAID_WITHIN: Duration = Duration::from_secs(5);

impl Line {
    /// A connection that is running: what is put in `to_write` is written by the
    /// second of the two tasks, and the first is what reads.
    pub(crate) fn of(to_write: mpsc::Sender<ToPeer>, tasks: [tokio::task::AbortHandle; 2]) -> Line {
        Line { to_write, tasks, said_first: false }
    }

    /// Ends it when what waits to be written to it has been: at once if nothing
    /// does, and in a few seconds whether or not it has, for one that does not read.
    /// Nothing more is read of it, and nothing more comes of it.
    pub(crate) fn end_when_said(mut self) {
        // The writer ends of itself when all that was put here for it is written and
        // nothing more can be: which is when this, where it is put, is no more.
        self.said_first = true;
        let writer = self.tasks[1].clone();
        tokio::spawn(async move {
            tokio::time::sleep(SAID_WITHIN).await;
            writer.abort();
        });
    }
}

/// Starts reading and writing a connection whose handshake is done, but for ours if
/// `greeting` is not empty: that goes out first. Everything that comes of it is put in
/// `events`, as `wrap` makes of it what goes there. [`FromPeer::Closed`] comes when either
/// half ends, and so perhaps twice, unless the line is dropped first.
pub(crate) fn run<E, W>(
    sock: Sock,
    greeting: Vec<u8>,
    decoder: Decoder,
    queue: usize,
    limits: Through,
    events: mpsc::Sender<E>,
    wrap: W,
) -> Line
where
    E: Send + 'static,
    W: Fn(FromPeer) -> E + Clone + Send + Sync + 'static,
{
    let Sock { reading: Reading { socket: stream, cipher: read_cipher, already, at }, cipher: write_cipher } = sock;
    let (reading, writing) = stream.into_split();
    let reading = Reading { socket: reading, cipher: read_cipher, already, at };
    let (to_write, queued) = mpsc::channel(queue);
    let (reader_events, reader_wrap, reader_limits) = (events.clone(), wrap.clone(), limits.clone());
    let reader = tokio::spawn(async move {
        let why = read(reading, decoder, reader_limits, &reader_events, &reader_wrap).await;
        let _ = reader_events.send(reader_wrap(FromPeer::Closed(why))).await;
    });
    let writer = tokio::spawn(async move {
        let why = write(writing, write_cipher, greeting, queued, limits, &events, &wrap).await;
        let _ = events.send(wrap(FromPeer::Closed(why))).await;
    });
    Line::of(to_write, [reader.abort_handle(), writer.abort_handle()])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::{
        net::{TcpListener, UdpSocket},
        sync::mpsc,
    };

    use torrent_core::{ids::PeerId, wire::Reserved};

    use super::*;

    #[tokio::test]
    async fn no_block_is_read_from_a_peer_while_the_disk_is_behind_and_what_is_no_block_is() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = listener.local_addr().unwrap();
        let (theirs, ours) = tokio::join!(TcpStream::connect(there), listener.accept());
        let (mut theirs, ours) = (theirs.unwrap(), ours.unwrap().0);
        let reading = Reading { socket: Stream::Tcp(ours), cipher: None, already: Vec::new(), at: 0 };
        let limits = Through::nothing();
        // The disk has more to write than it may have waiting.
        let disk = limits.disk.begin(1000);
        limits.disk.given(disk, 1001);
        let (events, mut heard) = mpsc::channel(8);
        let sock = Sock { reading, cipher: None };
        let line = run(sock, Vec::new(), Decoder::new(1 << 20), 8, limits.clone(), events, |what| what);
        // That it has a piece is heard; the block that comes after is left where it
        // is, and so is what comes after that, which is no block.
        let (has, block) = (vec![0, 0, 0, 5, 4, 0, 0, 0, 1], vec![0, 0, 0, 13, 7, 0, 0, 0, 2, 0, 0, 0, 0, 1, 2, 3, 4]);
        theirs.write_all(&[has.clone(), block.clone(), has.clone()].concat()).await.unwrap();
        let next = async |heard: &mut mpsc::Receiver<FromPeer>| match heard.recv().await {
            Some(FromPeer::Frame(frame)) => frame,
            _ => panic!("the line is closed"),
        };
        assert_eq!(next(&mut heard).await, has);
        assert!(timeout(Duration::from_millis(200), heard.recv()).await.is_err());
        // The disk has caught up: the block is read, and what came after it.
        limits.disk.done(disk, 600);
        assert_eq!(timeout(HANDSHAKE_WITHIN, next(&mut heard)).await.unwrap(), block);
        assert_eq!(timeout(HANDSHAKE_WITHIN, next(&mut heard)).await.unwrap(), has);
        drop(line);
    }

    #[tokio::test]
    async fn hashes_of_a_files_tree_go_no_faster_than_blocks_may_and_nothing_else_waits_behind_them() {
        use crate::limit::{Pair, SpeedLimits};
        use tokio::io::AsyncReadExt;
        use torrent_core::wire::HashRequest;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = listener.local_addr().unwrap();
        let (theirs, ours) = tokio::join!(TcpStream::connect(there), listener.accept());
        let (mut theirs, ours) = (theirs.unwrap(), ours.unwrap().0);
        let reading = Reading { socket: Stream::Tcp(ours), cipher: None, already: Vec::new(), at: 0 };
        let (events, _heard) = mpsc::channel(8);
        // Thirty-two thousand bytes a second may go, of this torrent: and each answer
        // is half a second's worth.
        let limits = Through::of(Pair::new(SpeedLimits::default()), Pair::new(SpeedLimits::of(0, 32_000)));
        let line =
            run(Sock { reading, cipher: None }, Vec::new(), Decoder::new(1 << 20), 8, limits, events, |what| what);
        let request = HashRequest { pieces_root: [7; 32], base_layer: 1, index: 0, length: 512, proof_layers: 0 };
        let hashes = |with: u8| Outgoing::Hashes { request, hashes: vec![with; 16_000 - 48 - 5] };
        let began = std::time::Instant::now();
        for said in [hashes(1), hashes(2), hashes(3), Outgoing::Have(9)] {
            line.to_write.try_send(ToPeer::Message(said)).unwrap();
        }
        // The first at once, there being nothing before it, and what is no hashes
        // with it; the others each in its turn, and no sooner.
        let mut heard = vec![0; 16_000 + 9];
        timeout(HANDSHAKE_WITHIN, theirs.read_exact(&mut heard)).await.unwrap().unwrap();
        assert_eq!((heard[4], heard[16_000 - 1], &heard[16_000..]), (22, 1, &[0, 0, 0, 5, 4, 0, 0, 0, 9][..]));
        assert!(began.elapsed() < Duration::from_millis(400), "{:?}", began.elapsed());
        for (with, no_sooner) in [(2, 250), (3, 700)] {
            let mut heard = vec![0; 16_000];
            timeout(HANDSHAKE_WITHIN, theirs.read_exact(&mut heard)).await.unwrap().unwrap();
            assert_eq!((heard[4], heard[16_000 - 1]), (22, with));
            assert!(began.elapsed() >= Duration::from_millis(no_sooner), "{with}: {:?}", began.elapsed());
        }
        drop(line);

        // No more of them wait than so many, however slowly they may go: one that asks
        // for more meanwhile is told no, at once, and by what it asked.
        let (theirs, ours) = tokio::join!(TcpStream::connect(there), listener.accept());
        let (mut theirs, ours) = (theirs.unwrap(), ours.unwrap().0);
        let reading = Reading { socket: Stream::Tcp(ours), cipher: None, already: Vec::new(), at: 0 };
        let (events, _heard) = mpsc::channel(8);
        let limits = Through::of(Pair::new(SpeedLimits::default()), Pair::new(SpeedLimits::of(0, 1000)));
        let line =
            run(Sock { reading, cipher: None }, Vec::new(), Decoder::new(1 << 20), 8, limits, events, |what| what);
        let asked = |index: u32| HashRequest { index, ..request };
        for index in 0..1 + HASHES_WAIT as u32 + 3 {
            let said = Outgoing::Hashes { request: asked(index * 512), hashes: vec![1; 16_000 - 48 - 5] };
            line.to_write.send(ToPeer::Message(said)).await.unwrap();
        }
        let mut heard = vec![0; 16_000 + 3 * 53];
        timeout(HANDSHAKE_WITHIN, theirs.read_exact(&mut heard)).await.unwrap().unwrap();
        let mut told_no = Vec::new();
        for index in 1 + HASHES_WAIT as u32..1 + HASHES_WAIT as u32 + 3 {
            Outgoing::HashReject(asked(index * 512)).as_message().encode(&mut told_no);
        }
        assert_eq!((heard[4], &heard[16_000..]), (22, &told_no[..]));
        drop(line);
    }

    #[tokio::test]
    async fn what_was_to_be_said_to_one_that_is_let_go_is_said_first_where_that_is_asked() {
        use tokio::io::AsyncReadExt;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = listener.local_addr().unwrap();
        let has = |piece: u8| vec![0, 0, 0, 5, 4, 0, 0, 0, piece];
        for said_first in [true, false] {
            let (theirs, ours) = tokio::join!(TcpStream::connect(there), listener.accept());
            let (mut theirs, ours) = (theirs.unwrap(), ours.unwrap().0);
            let reading = Reading { socket: Stream::Tcp(ours), cipher: None, already: Vec::new(), at: 0 };
            let (events, _heard) = mpsc::channel(8);
            let sock = Sock { reading, cipher: None };
            let line = run(sock, Vec::new(), Decoder::new(1 << 20), 8, Through::nothing(), events, |what| what);
            // Two things to say, put where they wait before anything gets to write
            // them: this is one thread, and nothing else runs until it waits.
            for piece in [1, 2] {
                line.to_write.try_send(ToPeer::Message(Outgoing::Have(piece))).unwrap();
            }
            if said_first {
                line.end_when_said()
            } else {
                drop(line)
            }
            // It is over either way, and at once: with both said, or with neither.
            let mut all = Vec::new();
            let over = timeout(Duration::from_secs(2), theirs.read_to_end(&mut all)).await;
            // One that is dropped may be let go so that the other end hears it as broken.
            assert!(over.is_ok(), "it is not over");
            let said = if said_first { [has(1), has(2)].concat() } else { Vec::new() };
            assert_eq!(all, said);
        }
    }

    #[tokio::test]
    async fn a_peer_is_reached_over_tcp_where_that_gets_there_and_over_utp_where_it_does_not() {
        // Somebody who takes connections over uTP at a port where nobody listens over TCP.
        let (udp, there) = loop {
            let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let there = udp.local_addr().unwrap();
            if TcpListener::bind(there).await.is_ok() {
                break (Arc::new(crate::net::Udp::of(udp)), there);
            }
        };
        let (came, _coming) = mpsc::channel(4);
        let answering = utp::Socket::start(udp, true, None, came);
        let ours = Arc::new(crate::net::Udp::of(UdpSocket::bind("127.0.0.1:0").await.unwrap()));
        let (came, _nobody) = mpsc::channel(1);
        let asking = utp::Socket::start(ours, true, None, came);
        let both = Going { tcp: true, utp: Some(asking.dialer()), proxy: None, net: Net::default(), dscp: None };
        let reached = timeout(HANDSHAKE_WITHIN, reach(there, &both)).await.unwrap().unwrap();
        assert!(matches!(reached, Stream::Utp(_)));
        // With TCP alone to go by, there is no getting there, and it is said why.
        let tcp = Going { tcp: true, utp: None, proxy: None, net: Net::default(), dscp: None };
        assert_eq!(reach(there, &tcp).await.err().map(|error| error.kind()), Some(io::ErrorKind::ConnectionRefused));
        // Once somebody listens over TCP there, that is the way; and over uTP still,
        // for one that has nothing else.
        let listener = TcpListener::bind(there).await.unwrap();
        assert!(matches!(reach(there, &both).await.unwrap(), Stream::Tcp(_)));
        let utp = Going { tcp: false, utp: Some(asking.dialer()), proxy: None, net: Net::default(), dscp: None };
        assert!(matches!(reach(there, &utp).await.unwrap(), Stream::Utp(_)));
        let neither = Going { tcp: false, utp: None, proxy: None, net: Net::default(), dscp: None };
        assert_eq!(reach(there, &neither).await.err().map(|error| error.kind()), Some(io::ErrorKind::Unsupported));
        // One that is there and says nothing a peer would say was reached, and one
        // nobody is at was not: which is what whoever went is told of each.
        let ours = Handshake { reserved: Reserved([0; 8]), info_hash: [7; 20], peer_id: PeerId([1; 20]) };
        let closes = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });
        for (encryption, open_first) in [Encryption::Off, Encryption::Preferred, Encryption::Required]
            .into_iter()
            .zip([false, true])
            .chain([(Encryption::Preferred, false), (Encryption::Required, false)])
        {
            let unmet = dial(there, ours, encryption, open_first, tcp.clone()).await.err().expect("nobody to meet");
            assert!(unmet.reached, "{encryption:?}");
        }
        closes.abort();
        let _ = closes.await;
        for (encryption, open_first) in
            [(Encryption::Off, false), (Encryption::Required, false), (Encryption::Preferred, true)]
        {
            let unmet = dial(there, ours, encryption, open_first, tcp.clone()).await.err().expect("nobody there");
            assert!(!unmet.reached, "{encryption:?}");
        }
        asking.stop().await;
        answering.stop().await;
    }

    #[tokio::test]
    async fn one_gone_to_is_asked_to_hide_first_or_after_and_what_came_of_asking_is_said() {
        let ours = Handshake { reserved: Reserved([0; 8]), info_hash: [7; 20], peer_id: PeerId([1; 20]) };
        let tcp = Going { tcp: true, utp: None, proxy: None, net: Net::default(), dscp: None };
        // Whoever is gone to takes what comes as it is set up to, hidden or in the
        // open or either; and the one that goes will have either, in the order said.
        for (takes, open_first, came_of_asking, hidden) in [
            (Encryption::Off, false, Hiding::WouldNot, false),
            (Encryption::Off, true, Hiding::NotAsked, false),
            (Encryption::Preferred, false, Hiding::Agreed, true),
            (Encryption::Preferred, true, Hiding::NotAsked, false),
            // One that will have nothing in the open is asked after all, by one
            // that went in the open first because it would not hide the last time.
            (Encryption::Required, false, Hiding::Agreed, true),
            (Encryption::Required, true, Hiding::Agreed, true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let there = listener.local_addr().unwrap();
            let answering = tokio::spawn(async move {
                let (events, _heard) = mpsc::channel(8);
                let mut here = Vec::new();
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let which = |name: &[u8; 20]| (*name == mse::named(&[7; 20])).then_some([7; 20]);
                    let Ok((sock, theirs)) = greeted(Stream::Tcp(stream), takes, which).await else { continue };
                    let mut greeting = Vec::new();
                    Handshake { peer_id: PeerId([2; 20]), ..theirs }.encode(&mut greeting);
                    let decoder = Decoder::new(1 << 20);
                    here.push(run(sock, greeting, decoder, 8, Through::nothing(), events.clone(), |what| what));
                }
            });
            let met = dial(there, ours, Encryption::Preferred, open_first, tcp.clone()).await;
            let (sock, theirs, hiding) = met.unwrap_or_else(|_| panic!("{takes:?}, {open_first}: nobody is met"));
            assert_eq!((theirs.peer_id, hiding, sock.hidden()), (PeerId([2; 20]), came_of_asking, hidden), "{takes:?}");
            answering.abort();
        }
    }
}
