//! A peer over TCP: the handshake, and then two tasks, one that reads whole messages off
//! the socket and one that writes ours to it.
//!
//! What a peer sends is not understood here. A message is read as far as knowing how long
//! it is and that a message of its kind may be that long, and handed on whole; what it
//! means is for the torrent. So a peer that sends faster than it is listened to waits in
//! its own socket, and one that says a message is a mebibyte long is not believed.

use std::{io, net::SocketAddr, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
    time::timeout,
};
use torrent_core::{
    torrent::Outgoing,
    wire::{BlockRequest, Decoder, HANDSHAKE_LEN, Handshake, encode_piece_header},
};

/// How long a peer has to be reached, and then to say who it is.
pub(crate) const HANDSHAKE_WITHIN: Duration = Duration::from_secs(10);
/// How long a write may take before the peer is taken for gone.
const WRITE_WITHIN: Duration = Duration::from_secs(120);
/// How much is put together before it is written.
const WRITE_AT_ONCE: usize = 256 * 1024;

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

async fn read_handshake(stream: &mut TcpStream) -> io::Result<Handshake> {
    let mut bytes = [0; HANDSHAKE_LEN];
    stream.read_exact(&mut bytes).await?;
    match Handshake::decode(&bytes) {
        Ok(Some(handshake)) => Ok(handshake),
        Ok(None) => Err(other("a handshake cut short")),
        Err(error) => Err(other(error.to_string())),
    }
}

/// Reaches a peer and shakes hands: ours first, as the one who came.
pub(crate) async fn dial(addr: SocketAddr, ours: Handshake) -> io::Result<(TcpStream, Handshake)> {
    let shake = async {
        let mut stream = TcpStream::connect(addr).await?;
        let mut bytes = Vec::with_capacity(HANDSHAKE_LEN);
        ours.encode(&mut bytes);
        stream.write_all(&bytes).await?;
        let theirs = read_handshake(&mut stream).await?;
        if theirs.info_hash != ours.info_hash {
            return Err(other("it answered for another torrent"));
        }
        Ok((stream, theirs))
    };
    timeout(HANDSHAKE_WITHIN, shake).await.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// Hears who a peer that came to us is, and for which torrent. Ours is not sent yet: that
/// is for whoever has the torrent, if anybody has.
pub(crate) async fn greeted(stream: &mut TcpStream) -> io::Result<Handshake> {
    timeout(HANDSHAKE_WITHIN, read_handshake(stream)).await.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// Reads messages until the peer is gone or sends what is no message.
async fn read<E>(
    mut socket: OwnedReadHalf,
    decoder: Decoder,
    events: &mpsc::Sender<E>,
    wrap: &impl Fn(FromPeer) -> E,
) -> String {
    loop {
        // The length, and with it the kind: enough to know whether to read the rest.
        let mut head = [0; 5];
        if let Err(error) = socket.read_exact(&mut head[..4]).await {
            return error.to_string();
        }
        let mut frame = if head[..4] == [0; 4] {
            head[..4].to_vec()
        } else {
            if let Err(error) = socket.read_exact(&mut head[4..]).await {
                return error.to_string();
            }
            let needed = match decoder.needed(&head) {
                Ok(Some(needed)) => needed,
                Ok(None) => return "a message with no length".to_owned(),
                Err(error) => return error.to_string(),
            };
            let mut frame = vec![0; needed];
            frame[..5].copy_from_slice(&head);
            frame
        };
        if frame.len() > 5
            && let Err(error) = socket.read_exact(&mut frame[5..]).await
        {
            return error.to_string();
        }
        if events.send(wrap(FromPeer::Frame(frame))).await.is_err() {
            return "nobody is listening".to_owned();
        }
    }
}

/// Writes what there is to write, as much at once as has gathered.
async fn write<E>(
    mut socket: OwnedWriteHalf,
    greeting: Vec<u8>,
    mut to_write: mpsc::Receiver<ToPeer>,
    events: &mpsc::Sender<E>,
    wrap: &impl Fn(FromPeer) -> E,
) -> String {
    let mut bytes = greeting;
    let mut blocks = Vec::new();
    let put = |bytes: &mut Vec<u8>, blocks: &mut Vec<BlockRequest>, what: ToPeer| match what {
        ToPeer::Message(message) => message.as_message().encode(bytes),
        ToPeer::Block { request, data } => {
            encode_piece_header(request.piece, request.begin, data.len() as u32, bytes);
            bytes.extend_from_slice(&data);
            blocks.push(request);
        }
    };
    loop {
        if bytes.is_empty() {
            match to_write.recv().await {
                Some(what) => put(&mut bytes, &mut blocks, what),
                None => return "closed by us".to_owned(),
            }
        }
        while bytes.len() < WRITE_AT_ONCE
            && let Ok(what) = to_write.try_recv()
        {
            put(&mut bytes, &mut blocks, what);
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
    tasks: [tokio::task::AbortHandle; 2],
}

impl Drop for Line {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Starts reading and writing a connection whose handshake is done, but for ours if
/// `greeting` is not empty: that goes out first. Everything that comes of it is put in
/// `events`, as `wrap` makes of it what goes there. [`FromPeer::Closed`] comes when either
/// half ends, and so perhaps twice, unless the line is dropped first.
pub(crate) fn run<E, W>(
    stream: TcpStream,
    greeting: Vec<u8>,
    decoder: Decoder,
    queue: usize,
    events: mpsc::Sender<E>,
    wrap: W,
) -> Line
where
    E: Send + 'static,
    W: Fn(FromPeer) -> E + Clone + Send + Sync + 'static,
{
    // Blocks are sixteen kibibytes and are written whole: waiting to fill a packet gains
    // nothing and holds small messages back.
    let _ = stream.set_nodelay(true);
    let (reading, writing) = stream.into_split();
    let (to_write, queued) = mpsc::channel(queue);
    let (reader_events, reader_wrap) = (events.clone(), wrap.clone());
    let reader = tokio::spawn(async move {
        let why = read(reading, decoder, &reader_events, &reader_wrap).await;
        let _ = reader_events.send(reader_wrap(FromPeer::Closed(why))).await;
    });
    let writer = tokio::spawn(async move {
        let why = write(writing, greeting, queued, &events, &wrap).await;
        let _ = events.send(wrap(FromPeer::Closed(why))).await;
    });
    Line { to_write, tasks: [reader.abort_handle(), writer.abort_handle()] }
}
