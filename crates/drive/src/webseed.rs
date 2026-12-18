//! A web seed (BEP 19), as a torrent has it: one more peer.
//!
//! A web server that has a torrent's files is to the torrent a peer that has everything,
//! gives to whoever asks and wants nothing: so that is what it is made to look like. A
//! [`Line`] as a peer's is, which says what such a peer would say first, takes the
//! blocks the torrent asks of it, asks the server for them (`torrent_core::webseed`)
//! and hands them over as the messages a peer would have sent them in. Which blocks to
//! ask it for, how many at once, what to do when it is slow, and what to make of a
//! piece of its that has not the hash it should: all that is the torrent's already, as
//! for any peer.
//!
//! Blocks asked for one after another are asked of the server as one run of bytes, and
//! the connection to it is kept from one asking to the next.

use std::{
    collections::VecDeque,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, mpsc},
    time::timeout,
};
use torrent_core::{
    metainfo::Info,
    reach::Trust,
    socks::{Proxy, To},
    torrent::Outgoing,
    tracker::HttpUrl,
    webseed::{self, Answer, Chunked, Framing, Part},
    wire::{BlockRequest, Message, PIECE_HEADER_LEN, encode_piece_header},
};

use crate::{
    announce::{AGENT, secured},
    limit::Through,
    net::Net,
    peer::{FromPeer, Line, ToPeer},
    proxy::went,
};

/// How long a server has to be reached in, a secret agreed with it if there is to be one.
const REACHED_WITHIN: Duration = Duration::from_secs(15);
/// How long it has to begin answering in, once asked.
const ANSWERED_WITHIN: Duration = Duration::from_secs(30);
/// How long it may send nothing for, in the middle of a body.
const MORE_WITHIN: Duration = Duration::from_secs(30);
/// The most that is asked for in one go, however many blocks in a row are wanted.
const MOST_AT_ONCE: u64 = 4 * 1024 * 1024;
/// How many times a file that has moved is followed.
const MOST_MOVES: usize = 3;
/// How often it is said to be there still, while nothing is asked of it.
const STILL_THERE: Duration = Duration::from_secs(60);
/// How many times a server may say something before its answer (`103 Early Hints`).
const MOST_BEFORE: usize = 8;
/// How much is read at once.
const READ_AT_ONCE: usize = 64 * 1024;
/// How much may follow the last byte asked for, of a body in chunks, before the
/// connection is given up as one to ask again on.
const MOST_AFTER: usize = 4096;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// A web seed of a torrent.
pub(crate) struct Seed {
    /// As the torrent has it.
    pub url: String,
    pub info: Arc<Info>,
    pub trust: Trust,
    /// Whether it is asked on a network of somebody's own, where things are that do as
    /// they are asked.
    pub nearby: bool,
    /// Whether it is asked only where nobody between can read what is asked and given.
    pub secret: bool,
    /// How fast what it gives may come.
    pub limits: Through,
    /// It is asked through this proxy, and no other way.
    pub proxy: Option<Arc<Proxy>>,
    /// By this network: any, or the one everything goes by.
    pub net: Net,
    /// It is not told what client asks it ([`crate::Config::nameless`]).
    pub nameless: bool,
}

/// The blocks asked for and not begun on.
#[derive(Default)]
struct Asked {
    waiting: Mutex<VecDeque<BlockRequest>>,
    more: Notify,
}

impl Asked {
    fn waiting(&self) -> std::sync::MutexGuard<'_, VecDeque<BlockRequest>> {
        self.waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The next blocks to fetch: the one that has waited longest, and those after it
    /// that follow on from it byte for byte. Where in the torrent they begin, and how
    /// many bytes they are.
    fn run(&self, info: &Info) -> Option<(u64, u64, VecDeque<BlockRequest>)> {
        let at = |block: &BlockRequest| u64::from(block.piece) * u64::from(info.piece_length) + u64::from(block.begin);
        let mut waiting = self.waiting();
        let first = waiting.pop_front()?;
        let (start, mut length) = (at(&first), u64::from(first.length));
        let mut blocks = VecDeque::from([first]);
        while let Some(next) = waiting.front()
            && at(next) == start + length
            && length + u64::from(next.length) <= MOST_AT_ONCE
        {
            length += u64::from(next.length);
            blocks.extend(waiting.pop_front());
        }
        Some((start, length, blocks))
    }
}

/// A server that was asked something, and may be asked again: whether it may be was
/// seen by its address when it was gone to, and is so for whatever it is asked.
struct Server {
    secure: bool,
    host: String,
    port: u16,
    stream: Box<dyn Io>,
}

/// Where what a server sends goes: into the blocks it was asked for, each handed over
/// when it is whole, as the message a peer would have sent it in.
struct Sink<'a, E, W> {
    blocks: VecDeque<BlockRequest>,
    frame: Vec<u8>,
    limits: &'a Through,
    events: &'a mpsc::Sender<E>,
    wrap: &'a W,
}

impl<E, W: Fn(FromPeer) -> E> Sink<'_, E, W> {
    async fn take(&mut self, bytes: &[u8]) -> Result<(), String> {
        // Counted against what may come before more is read: what is left unread
        // is what tells the server to send no faster, as it tells a peer.
        self.limits.turn_to_come(bytes.len()).await;
        self.put(bytes).await
    }

    /// What is put into the blocks without having come from anywhere: the filler
    /// between files, which no server sends and no limit is for.
    async fn put(&mut self, mut bytes: &[u8]) -> Result<(), String> {
        while !bytes.is_empty() {
            let Some(block) = self.blocks.front() else { return Err("it sends more than it was asked for".to_owned()) };
            let whole = PIECE_HEADER_LEN + block.length as usize;
            if self.frame.is_empty() {
                self.frame.reserve_exact(whole);
                encode_piece_header(block.piece, block.begin, block.length, &mut self.frame);
            }
            let here = (whole - self.frame.len()).min(bytes.len());
            self.frame.extend_from_slice(&bytes[..here]);
            bytes = &bytes[here..];
            if self.frame.len() == whole {
                self.blocks.pop_front();
                let frame = std::mem::take(&mut self.frame);
                if self.events.send((self.wrap)(FromPeer::Frame(frame))).await.is_err() {
                    return Err("nobody is listening".to_owned());
                }
            }
        }
        Ok(())
    }
}

/// Goes to a server, if it is where a torrent may send us.
async fn reach(url: &HttpUrl<'_>, seed: &Seed) -> Result<Box<dyn Io>, String> {
    let not_for_us = || "it is not where a torrent may send us".to_owned();
    let dressed = async |stream: TcpStream| -> Result<Box<dyn Io>, String> {
        let _ = stream.set_nodelay(true);
        Ok(if url.secure { Box::new(secured(stream, url.host, None).await?) as Box<dyn Io> } else { Box::new(stream) })
    };
    // A proxy that looks names up would be given the name, and where that leads there
    // is nobody's to see from here: a name is anybody's to have lead anywhere, and to
    // the proxy's own machine or network as soon as not, which is where a torrent
    // may send nobody and is often enough this very machine. Nor is the name looked
    // up here to see, that being what such a proxy is set not to have done. So a
    // server is asked through one by an address, which is looked at as ever, and by a
    // name not at all.
    if seed.proxy.as_deref().is_some_and(|proxy| proxy.names) && url.host.parse::<IpAddr>().is_err() {
        return Err("by a name, it is not asked through a proxy that looks names up".to_owned());
    }
    let found = seed.net.names((url.host.to_owned(), url.port)).await.map_err(|error| error.to_string())?;
    let mut found = found.into_iter().peekable();
    let mut why = if found.peek().is_some() { not_for_us() } else { "its name is nobody's".to_owned() };
    // The address gone to is the one that was looked at: a name that is somewhere else
    // the next time it is asked after is looked at again then. Four of those that may
    // be asked, however many that may not come before them.
    let may = |addr: &std::net::SocketAddr| webseed::somewhere_to_ask(addr.ip(), seed.nearby, seed.trust);
    for addr in found.filter(may).take(4) {
        let reached = match &seed.proxy {
            Some(proxy) => went(&seed.net, proxy, To::Addr(addr)).await,
            None => seed.net.tcp(addr).await.map_err(|error| (true, error)),
        };
        match reached {
            Ok(stream) => return dressed(stream).await,
            Err((true, error)) => why = error.to_string(),
            // The proxy is not there, or will not let us in: it is not asked the
            // same of the next address, to be told the same.
            Err((false, error)) => return Err(error.to_string()),
        }
    }
    Err(why)
}

/// Asks, and reads what the server says before the body: that, and whatever of the body
/// came with it.
async fn ask(stream: &mut Box<dyn Io>, request: &[u8]) -> Result<(webseed::Head, Vec<u8>), String> {
    let said = |error: std::io::Error| error.to_string();
    stream.write_all(request).await.map_err(said)?;
    stream.flush().await.map_err(said)?;
    let mut bytes = Vec::new();
    let mut some = [0; 4096];
    let mut before = 0;
    loop {
        if let Some((head, length)) = webseed::head(&bytes).map_err(|error| error.to_string())? {
            // Something said before the answer, which is still to come.
            if matches!(head.status, 100 | 102..=199) {
                before += 1;
                if before > MOST_BEFORE {
                    return Err("it never comes to its answer".to_owned());
                }
                bytes.drain(..length);
                continue;
            }
            return Ok((head, bytes.split_off(length)));
        }
        match stream.read(&mut some).await.map_err(said)? {
            0 => return Err("it hung up".to_owned()),
            read => bytes.extend_from_slice(&some[..read]),
        }
    }
}

/// Reads a body's first `wanted` bytes into the sink. Whether the connection is then
/// where another asking can begin: nothing of this one is left on it. A body that is
/// the `whole` file goes on past what was wanted, and the rest of it is not read.
async fn body<E, W: Fn(FromPeer) -> E>(
    stream: &mut Box<dyn Io>,
    mut bytes: Vec<u8>,
    framing: Framing,
    wanted: u64,
    whole: bool,
    sink: &mut Sink<'_, E, W>,
) -> Result<bool, String> {
    let (mut left, mut after) = (wanted, 0);
    let mut chunked = Chunked::default();
    let mut plain = Vec::new();
    loop {
        if framing == Framing::Chunked {
            let had_all = left == 0;
            plain.clear();
            let taken = chunked.feed(&bytes, &mut plain).map_err(|error| error.to_string())?;
            if plain.len() as u64 > left {
                if !whole {
                    return Err("it sends more than it was asked for".to_owned());
                }
                sink.take(&plain[..left as usize]).await?;
                return Ok(false);
            }
            left -= plain.len() as u64;
            sink.take(&plain).await?;
            if chunked.ended() {
                return if left == 0 {
                    Ok(taken == bytes.len())
                } else {
                    Err("it sends less than it was asked for".to_owned())
                };
            }
            if left == 0 && whole {
                return Ok(false);
            }
            // All of it had come but not the word that ends it: a little is waited for.
            if had_all {
                after += bytes.len();
                if after > MOST_AFTER {
                    return Ok(false);
                }
            }
        } else {
            let here = (bytes.len() as u64).min(left) as usize;
            sink.take(&bytes[..here]).await?;
            left -= here as u64;
            if left == 0 {
                return Ok(here == bytes.len());
            }
        }
        bytes.resize(READ_AT_ONCE, 0);
        let read = match timeout(MORE_WITHIN, stream.read(&mut bytes)).await {
            Err(_) => return Err("it has stopped sending".to_owned()),
            Ok(Err(error)) => return Err(error.to_string()),
            Ok(Ok(0)) => return Err("it hung up before the end".to_owned()),
            Ok(Ok(read)) => read,
        };
        bytes.truncate(read);
    }
}

/// Fetches some bytes of one file into the sink.
async fn fetch<E, W: Fn(FromPeer) -> E>(
    seed: &Seed,
    server: &mut Option<Server>,
    part: Part,
    sink: &mut Sink<'_, E, W>,
) -> Result<(), String> {
    let file = seed.info.files.get(part.file).ok_or("no such file")?;
    if file.padding {
        // Filler between files: nothing any server has, and nothing but zeros.
        let zeros = [0; 4096];
        let mut left = part.length;
        while left > 0 {
            let here = left.min(zeros.len() as u64) as usize;
            // It comes from nowhere and is counted against no speed; but it is for
            // the disk as what comes from a server is, and waits for it as that does.
            sink.limits.room().await;
            sink.put(&zeros[..here]).await?;
            left -= here as u64;
        }
        return Ok(());
    }
    // By the names the torrent has, not by those made safe to write here: the server
    // has the files as whoever made the torrent had them.
    let mut url = webseed::address(&seed.url, seed.info.name_as_written(), seed.info.single_file, &file.as_written())
        .ok_or("the file has no address there")?;
    let (first, last) = (part.offset, part.offset + part.length - 1);
    for _ in 0..=MOST_MOVES {
        let parsed = HttpUrl::parse(&url).ok_or("not an address of a web server")?;
        if seed.secret && !parsed.secure {
            return Err("it would be asked where anybody between can read".to_owned());
        }
        let agent = if seed.nameless { "" } else { AGENT };
        let request = webseed::request(&parsed, first, last, agent);
        let mut kept = server.take().filter(|server| {
            server.secure == parsed.secure
                && server.port == parsed.port
                && server.host.eq_ignore_ascii_case(parsed.host)
        });
        let (mut at, head, came) = loop {
            let again = kept.is_some();
            let mut at = match kept.take() {
                Some(server) => server,
                None => {
                    let reached = timeout(REACHED_WITHIN, reach(&parsed, seed)).await;
                    let stream = reached.map_err(|_| "it cannot be reached".to_owned())??;
                    Server { secure: parsed.secure, host: parsed.host.to_owned(), port: parsed.port, stream }
                }
            };
            match timeout(ANSWERED_WITHIN, ask(&mut at.stream, &request)).await {
                Ok(Ok((head, came))) => break (at, head, came),
                // A connection kept from the last asking, which the server has let go
                // of since: asked once more, on a new one.
                Ok(Err(_)) if again => {}
                Ok(Err(why)) => return Err(why),
                Err(_) => return Err("it does not answer".to_owned()),
            }
        };
        match webseed::answer(&head, first, last).map_err(|error| error.to_string())? {
            Answer::Body { framing, over, whole } => {
                let clean = body(&mut at.stream, came, framing, part.length, whole, sink).await?;
                if clean && !over {
                    *server = Some(at);
                }
                return Ok(());
            }
            Answer::Moved(to) => {
                let to = webseed::moved(&url, &to).ok_or("it has moved to nowhere a web server is")?;
                // What was asked where nobody between could read it is not asked again
                // where anybody can.
                if parsed.secure && !HttpUrl::parse(&to).is_some_and(|to| to.secure) {
                    return Err("it has moved to where nothing is secret".to_owned());
                }
                url = to;
            }
        }
    }
    Err("it has moved too many times".to_owned())
}

/// Says what a peer that has everything says first, and then fetches what is asked for,
/// for as long as the server gives it. Why it ended.
async fn give<E, W: Fn(FromPeer) -> E>(seed: Seed, asked: &Asked, events: &mpsc::Sender<E>, wrap: &W) -> String {
    for message in [Message::HaveAll, Message::Unchoke] {
        let mut frame = Vec::new();
        message.encode(&mut frame);
        if events.send(wrap(FromPeer::Frame(frame))).await.is_err() {
            return "nobody is listening".to_owned();
        }
    }
    let mut server = None;
    loop {
        let (start, length, blocks) = loop {
            match asked.run(&seed.info) {
                Some(run) => break run,
                // Nothing is asked of it for now. A peer with nothing to say says now
                // and then that it is there still, and so does this: or it would be
                // let go as one that has gone quiet.
                None => {
                    if timeout(STILL_THERE, asked.more.notified()).await.is_err()
                        && events.send(wrap(FromPeer::Frame(vec![0; 4]))).await.is_err()
                    {
                        return "nobody is listening".to_owned();
                    }
                }
            }
        };
        let mut sink = Sink { blocks, frame: Vec::new(), limits: &seed.limits, events, wrap };
        for part in webseed::parts(&seed.info.layout, start, length) {
            if let Err(why) = fetch(&seed, &mut server, part, &mut sink).await {
                return why;
            }
        }
        if !sink.blocks.is_empty() {
            return "it sends less than it was asked for".to_owned();
        }
    }
}

/// Takes what the torrent says to the seed as it would to a peer: the blocks it asks
/// for, and those it would rather not have after all.
async fn take<E, W: Fn(FromPeer) -> E>(
    mut said: mpsc::Receiver<ToPeer>,
    info: &Info,
    asked: &Asked,
    events: &mpsc::Sender<E>,
    wrap: &W,
) -> String {
    while let Some(what) = said.recv().await {
        match what {
            ToPeer::Message(Outgoing::Request(block))
                if block.length > 0 && info.layout.holds(block.piece, block.begin, block.length) =>
            {
                asked.waiting().push_back(block);
                asked.more.notify_one();
            }
            ToPeer::Message(Outgoing::Cancel(block)) => {
                // One not begun on is not fetched, and is said not to be coming, as a
                // peer says it. One begun on comes all the same.
                let waited = {
                    let mut waiting = asked.waiting();
                    let at = waiting.iter().position(|waiting| *waiting == block);
                    at.and_then(|at| waiting.remove(at))
                };
                if waited.is_some() {
                    let mut frame = Vec::new();
                    Message::RejectRequest(block).encode(&mut frame);
                    if events.send(wrap(FromPeer::Frame(frame))).await.is_err() {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    "closed by us".to_owned()
}

/// Starts a web seed as a peer of the torrent: what is written to the line is what the
/// torrent says to it, and what it would say comes as events, as a peer's does.
pub(crate) fn run<E, W>(seed: Seed, queue: usize, events: mpsc::Sender<E>, wrap: W) -> Line
where
    E: Send + 'static,
    W: Fn(FromPeer) -> E + Clone + Send + Sync + 'static,
{
    let (to_write, said) = mpsc::channel(queue);
    let asked = Arc::new(Asked::default());
    let taker = tokio::spawn({
        let (info, asked, events, wrap) = (seed.info.clone(), asked.clone(), events.clone(), wrap.clone());
        async move {
            let why = take(said, &info, &asked, &events, &wrap).await;
            let _ = events.send(wrap(FromPeer::Closed(why))).await;
        }
    });
    let giver = tokio::spawn(async move {
        let why = give(seed, &asked, &events, &wrap).await;
        let _ = events.send(wrap(FromPeer::Closed(why))).await;
    });
    Line::of(to_write, [taker.abort_handle(), giver.abort_handle()])
}
