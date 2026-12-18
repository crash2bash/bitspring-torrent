//! A client: the port peers come to, and the torrents behind it.
//!
//! Each torrent is one task that owns a `torrent_core::torrent::Torrent` and is the only
//! one to touch it. Everything that happens reaches that task as an event (a message
//! from a peer, a piece hashed, a tracker's peers, a second gone by); it tells the
//! torrent, and then does whatever the torrent says is to be done. The task never waits
//! on a socket or on the disk: a peer too slow to be written to is dropped, and the disk
//! answers when it has.
//!
//! A torrent added by a magnet link begins with only its hash. Its description is asked
//! of peers first (`torrent_core::metadata`), kept beside the journal so that it is asked
//! for once, and then the torrent is as any other.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::{
    net::{TcpListener, UdpSocket},
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};
use torrent_core::{
    Bitfield, InfoHash, PeerId, choice, hash,
    ids::Sha256Digest,
    kept_out::KeptOut,
    layers,
    layout::BLOCK,
    magnet::Magnet,
    merkle::FileTree,
    metadata::{self, Fetch},
    metainfo::{Info, Limits, Metainfo, Version},
    mse,
    own::{self, OwnAddress, OwnAddresses},
    picker::{HIGHEST, NORMAL, Order, PeerKey, SKIP},
    socks::Proxy,
    time::Time,
    torrent::{Hello, Holdup, Output, PeerView, Torrent, Verdict, Why},
    wire::{Decoder, HANDSHAKE_LEN, Handshake, PIECE_HEADER_LEN, Reserved, normalised},
};

use crate::{
    announce::{Counters, Phase, Tiers, Tracker, Trackers, Way, chance},
    beat::Beat,
    dht::{self, Command, DhtConfig, Found},
    disk::{self, Carried, Check, Disk, Done, Folder, Held, Job, Like, Start},
    limit::{Behind, Pair, SpeedLimits, Through},
    lsd::{self, LsdConfig},
    net::{Listener, Net, Udp},
    peer::{self, Encryption, FromPeer, Going, Line, Sock, Stream, ToPeer, Transport},
    portmap::{self, ForwardConfig, Forwarded, Forwarding},
    stream::{Ask, FileStream, Readers},
    utp, webseed,
};

/// How trackers are asked ([`Config::trackers_by`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TrackersBy {
    /// As peers are gone to: through the proxy they are gone to through
    /// ([`Config::proxy`]), or from here where there is none.
    #[default]
    AsPeers,
    /// From here, whatever peers are gone to through.
    Directly,
    /// Through this proxy, whatever peers are gone to through.
    Proxy(Proxy),
}

/// How a client is set up.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where peers come to. Port 0 is "whichever is free".
    pub listen: SocketAddr,
    /// Where peers come to over IPv6 besides, at the same port: at any address of
    /// this machine, unless it is said otherwise. Only where they come at any over
    /// IPv4 as well, or an address is said here: who has them come at one address
    /// has them come at that and no other. Where this machine has no IPv6, there is
    /// none, and the client is a client all the same ([`Client::ipv6`]).
    pub listen6: Option<Ipv6Addr>,
    /// The most peers one torrent is connected to.
    pub most_peers: usize,
    /// The most peers all the torrents have together, if there is to be a most: a
    /// router keeps count of every connection through it, and one at home gives up
    /// at some thousands. With every place taken nobody new is gone to, and one that
    /// comes is let go; and a torrent that found no place for one more is made room
    /// for by one that has more peers than it has, a peer a second, the one of its
    /// own that nothing comes from or goes to: so the places are nobody's for having
    /// been there first. A web server asked as a peer takes no place.
    pub most_peers_in_all: Option<usize>,
    /// To how many peers all the torrents together upload at once, if there is to be
    /// a most: each has its part of that and no more than it has a use for, nor than
    /// a torrent has by itself (`torrent.upload_slots`). The turns are shared out
    /// anew every second, evenly among the torrents that somebody wants something
    /// of, what one has no use for going to the others; and where there are fewer
    /// turns than such torrents, as many of them as there are turns have one each,
    /// turn about, a minute at a time.
    pub upload_slots_in_all: Option<usize>,
    /// All a file will be long is set aside on its disk when the first of it is
    /// written, and it is that long from then: in one place, where a disk that turns
    /// would have it in as many as its pieces came in, and with room for the last of
    /// it known to be there. Off (as a rule), a file is as long as what was written of
    /// it and takes what was.
    pub preallocate: bool,
    /// A file that is not all here yet goes by a name that says so: its own, and
    /// [`UNFINISHED`] after it. It is given its own when the last of it is written
    /// down. So whoever looks in the folder sees which files are whole, and nothing
    /// that goes by names takes half a file for the file. Off (as a rule), every
    /// file goes by its own name from the first; turned off, those that went by the
    /// other are given their own the next time the torrent is opened. Not in a
    /// folder that is not reached by name, where no file is given another name.
    pub mark_unfinished: bool,
    /// The most peers being reached at once, for one torrent.
    pub dials_at_once: usize,
    /// The most peers of one torrent that are at one address, whatever their ports and
    /// whichever way they came or were gone to; over IPv6, in one network of
    /// somebody's (its first sixty-four bits), where an address costs nothing. Several
    /// people may be behind one address, and all of them are welcome; but one who is
    /// there alone is not to have every place there is by coming often enough.
    pub peers_from_one_address: usize,
    /// How each torrent is to behave.
    pub torrent: torrent_core::torrent::Config,
    /// The node of the DHT, if there is to be one: at the port peers come to, over UDP.
    pub dht: Option<DhtConfig>,
    /// Whether what goes between peers and us is hidden from whoever is between.
    pub encryption: Encryption,
    /// Local discovery, if there is to be any: the network this machine is on is told
    /// which torrents are here, and listened to for who else has them.
    pub lsd: Option<LsdConfig>,
    /// Whether a web seed is asked on a network of somebody's own. A torrent is anybody's
    /// to write, and names what it likes as a seed of its: on such a network are things
    /// that do as they are asked without asking who asks. So not unless it is said.
    pub nearby_web_seeds: bool,
    /// Whether a tracker is asked on this machine, the wire it is on or a network of
    /// somebody's own. A torrent names its trackers, and one "at" 127.0.0.1 or
    /// 192.168.1.1 is a stranger's way to what only this machine can reach. So not
    /// unless it is said. The address looked at is the one gone to, each time.
    pub local_trackers: bool,
    /// What of a torrent's tiers of trackers is asked: every tier and one tracker of
    /// each at a time, unless it is said otherwise.
    pub tracker_tiers: Tiers,
    /// Whether the router is asked to let peers in, and how: at the port they come to,
    /// and for the node of the DHT, if there is one, at the same port over UDP.
    pub forward: Option<ForwardConfig>,
    /// What can wait is done together, this long from one time to the next and no
    /// longer than a quarter of an hour ([`Client::spare`]): for a phone, whose radio
    /// is awake for a while after anything is sent. None, and each thing is done when
    /// it is due.
    pub sparing: Option<Duration>,
    /// How peers are gone to: over TCP, over uTP, or whichever gets there. uTP goes by
    /// the port peers come to, over UDP, as the node of the DHT does.
    pub transport: Transport,
    /// How fast, at the most, for all the torrents together: [`Client::set_limits`]
    /// changes it. Each torrent may have limits of its own besides ([`Add::limits`]).
    pub limits: SpeedLimits,
    /// A proxy (SOCKS5, or one of the web that takes us where it is asked to with
    /// `CONNECT`) that everything we go to is gone to through: peers, web seeds, and
    /// trackers over HTTP and HTTPS unless they are asked another way
    /// ([`Config::trackers_by`]). What cannot go through it is not gone to at
    /// all: nobody over uTP or through a hole in a router, and no tracker over UDP,
    /// each of which would be told where we are, which is what a proxy is set to
    /// keep. What comes to us comes as ever, and the DHT, local discovery and the
    /// router are asked as ever: whoever sets a proxy to be hidden turns those off.
    /// With [`Transport::Utp`] there would be nobody to go to, and the client is not
    /// started. A web seed is not asked by its name through a proxy that looks names
    /// up (`socks5h`, `httph`), only by an address: where the name leads, on the proxy's side,
    /// is not ours to see, and may be where a torrent may send nobody.
    pub proxy: Option<Proxy>,
    /// How trackers are asked, where that is not as peers are gone to: straight from
    /// here though peers are gone to through a proxy, or through a proxy of their own
    /// though peers are gone to from here or through another. The second is for where
    /// trackers cannot be reached from here and peers can, who are then not slowed
    /// by what the trackers are asked through. Through a proxy, whichever it is, a
    /// tracker over UDP is not asked at all.
    pub trackers_by: TrackersBy,
    /// The class all that goes between us and peers is marked with, if it is to be
    /// (DSCP, from 0 to [`crate::net::MOST_DSCP`]): for a router that is told to let
    /// such a class wait behind what cannot. Over TCP both ways, uTP, and what the
    /// node of the DHT says, which goes by the socket uTP does; trackers and web
    /// servers are asked unmarked. See [`crate::net::mark`] for where a system does
    /// as it is asked.
    pub dscp: Option<u8>,
    /// The one network everything goes by, if there is to be one: a network of this
    /// machine's by the name the system has for it (`utun4`, `wg0`, `Wi-Fi`), as a
    /// tunnel is that is to keep where we are from those we speak with. Every socket
    /// there is is then of that network and can send by no other: peers, trackers,
    /// web seeds, the DHT, the router, the proxy. While it is away nothing is sent
    /// and nobody can come, no name is asked after, and the client is a client all the
    /// same ([`Client::only_by_there`]): when it is back, peers come again at the same
    /// port. Under this rule the wire this machine is on is told nothing: there is no
    /// local discovery. A name is still asked after by the system, of whoever it asks.
    pub only_by: Option<String>,
    /// What is here already is not fetched. A torrent that has nothing yet, when its
    /// disk is first opened, asks the other torrents of the client which of their
    /// files they have whole that are as long as files of its own; one that is the
    /// same bytes, by the torrent's own hashes of the first and the last piece that
    /// is all in the file, is put where the torrent's file goes (another name for the
    /// same bytes where the disk can do that, which takes no time and no room; written
    /// anew where it cannot), and the torrent's files are then read against its
    /// hashes as files found there are ([`Start::CheckInBackground`]): what is right
    /// is here, and the rest is fetched. So another release of the same thing costs
    /// no time on the network, and on some disks no room. Not of a torrent that has
    /// to do with nobody ([`Add::quiet`]), nor of one that had files ([`Add::had`]).
    pub here_already: bool,
    /// The client does not say what it is. Its name among peers is letters and
    /// digits that are nobody's mark, where it is a client's mark and its version
    /// and then such letters; peers are not told what it is called and which
    /// version it is when the two greet each other; a tracker or a web server asked
    /// over HTTP is not told what asks it; nor are the nodes of the DHT. What it does is what it does: who
    /// watches how a client behaves may know it by that. And a tracker that lets in
    /// only the clients it knows by name will not let this one in.
    pub nameless: bool,
    /// Those kept out from the first: nobody is gone to at such an address, and
    /// nobody that comes from one is heard. Others are said while the client runs
    /// ([`Client::keep_out`]).
    pub kept_out: Arc<KeptOut>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            listen: ([0, 0, 0, 0], 6881).into(),
            listen6: Some(Ipv6Addr::UNSPECIFIED),
            most_peers: 50,
            most_peers_in_all: None,
            upload_slots_in_all: None,
            preallocate: false,
            mark_unfinished: false,
            dials_at_once: 8,
            peers_from_one_address: 4,
            torrent: torrent_core::torrent::Config::default(),
            dht: None,
            encryption: Encryption::default(),
            lsd: None,
            nearby_web_seeds: false,
            local_trackers: false,
            tracker_tiers: Tiers::default(),
            forward: None,
            sparing: None,
            transport: Transport::default(),
            limits: SpeedLimits::default(),
            proxy: None,
            trackers_by: TrackersBy::AsPeers,
            dscp: None,
            only_by: None,
            here_already: true,
            kept_out: Arc::default(),
            nameless: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A torrent with the hash trees of v2, known by those alone, and what its pieces
    /// are to hash to not known nor to be asked for: one of both versions, given by
    /// its description alone or found at the end of a link. A `.torrent` file has
    /// that beside the description, and of one of the second version only it is
    /// asked of peers; a piece cannot be checked without it.
    #[error(
        "a torrent known by the second version alone, of which what its pieces are to hash to is not here: \
         that is in the torrent's file, and is asked of peers for one of that version only"
    )]
    OnlyV2,
    /// A description given with a hash that is not its own: of one of the second
    /// version only, which is held against nothing else before its peers are asked
    /// for the rest of it.
    #[error("the description given is not that of the torrent with the hash given")]
    NotItsHash,
    #[error("the torrent is here already")]
    AlreadyHere,
}

impl Error {
    /// Whether this is of a torrent that had files, by its journal or by whoever added
    /// it ([`Add::had`]), and has not one of them where they were kept: it was not
    /// opened, and nothing was made there.
    pub fn files_gone(&self) -> bool {
        let said = |error: &io::Error| error.get_ref().map(|said| said.to_string());
        matches!(self, Error::Io(error) if said(error).is_some_and(|said| said == disk::FILES_GONE || said == disk::FILES_AWAY))
    }
}

/// A torrent to add.
#[derive(Debug, Clone)]
pub struct Add {
    /// What the torrent is, if that is known. Of one known only by its hash, it is asked
    /// of peers.
    pub info: Option<Arc<Info>>,
    pub info_hash: InfoHash,
    /// What it is called until it is known what it is.
    pub name: Option<String>,
    /// The trackers, in their tiers.
    pub trackers: Vec<Vec<String>>,
    /// The folder its files go in.
    pub dir: PathBuf,
    /// The folder its journal is kept in.
    pub state: PathBuf,
    pub start: Start,
    /// Where in `dir` its files go, if it is a folder of them: in a folder of its
    /// name there, unless it is said otherwise. What the journal says is here is said
    /// of the files where they were: a torrent added again with another of these, as
    /// with another `dir`, is one whose files are read ([`Start::Check`]), or files
    /// that happen to be there by its names are taken for its own.
    pub folder: Folder,
    /// Peers known already.
    pub peers: Vec<SocketAddr>,
    /// Peers known already by a name and a port, as a magnet link may have them
    /// (`x.pe=example.org:6881`): each name is looked up once, when the torrent is
    /// added, and what it is found to be is gone to as the peers above are. The first
    /// few names and the first few addresses of each; and none where a proxy is to
    /// look names up, which is so that nobody here is asked whose they are.
    pub named_peers: Vec<String>,
    /// Web servers that have the torrent's files (BEP 19): those spoken to over HTTP.
    pub web_seeds: Vec<String>,
    /// How fast, at the most, for this torrent, under what the client has for them
    /// all: [`Handle::set_limits`] changes it.
    pub limits: SpeedLimits,
    /// Which of its files are wanted: all of them, unless said otherwise.
    /// [`Handle::set_files`] changes it.
    pub files: Wanted,
    /// It is here and has to do with nobody: no tracker is asked or told of it,
    /// nobody of the DHT or near, no web server; no peer is gone to, and one that
    /// comes is not answered. All else is as of any torrent: its files are read
    /// ([`Handle::recheck`]), taken to another folder, chosen among and read from,
    /// and how it stands is said. For one that is stopped and is to be looked at
    /// still; to have it go on, it is stopped and added without this.
    ///
    /// Its trackers are not its own while it stands so: [`Stats::trackers`] has
    /// none, and nothing is done with them ([`Handle::add_trackers`] and the rest)
    /// but to say so.
    pub quiet: bool,
    /// Something of it was where its files are kept, by whoever adds it: files of it
    /// that were found there, or pieces another journal than this client's had. If not
    /// one of its files is there when its disk is opened, they are somewhere else, as
    /// on a disk that is not there now, and it is not opened: nothing is made where
    /// they were, nothing is read as nothing, and the journal is not written over. The
    /// adding says so, or the torrent, which stands still, if its files are read behind
    /// it ([`Start::CheckInBackground`]): at the moment they would be, which may be
    /// long after it was added. A journal with pieces written down says as much of
    /// itself, where it is believed ([`Start::Journal`]); this says it where the
    /// files are to be read. Not of the reading that is asked for later
    /// ([`Handle::recheck`]), by one who says where the files are now.
    pub had: bool,
    /// Of a torrent all of which is here, and nowhere else yet: peers are not told so,
    /// and each is shown a piece or two that few have, and another when it says it
    /// has one of those (BEP 16, "super seeding"). So what goes up goes to the pieces
    /// the others have not, and all of it is out among them having been given little
    /// more than once: for whoever gives something first, on a line that is slow.
    /// Only of one that has everything when it begins; and until it is said to be
    /// over ([`Handle::set_super_seed`]), which nothing here does by itself.
    pub super_seed: bool,
}

/// Which files of a torrent are wanted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Wanted {
    /// All of them, alike.
    #[default]
    All,
    /// These and no others, by their numbers in the torrent, as the `so` of a magnet
    /// link says it. A number the torrent turns out to have no file for chooses
    /// nothing; if none of them does, nothing is wanted, and [`Stats::wanted`] says so.
    Only(Vec<u32>),
    /// Each as much as is said of it, in their order in the torrent: from [`SKIP`],
    /// which is not at all, to [`HIGHEST`]. If that is not said of as many files as the
    /// torrent turns out to have, they are all wanted alike.
    Each(Vec<u8>),
}

impl Add {
    pub fn new(torrent: Metainfo, dir: impl Into<PathBuf>, state: impl Into<PathBuf>) -> Add {
        Add {
            name: Some(torrent.info.name.clone()),
            info: Some(Arc::new(torrent.info)),
            info_hash: torrent.info_hash,
            trackers: torrent.announce,
            dir: dir.into(),
            state: state.into(),
            start: Start::default(),
            folder: Folder::default(),
            peers: Vec::new(),
            named_peers: Vec::new(),
            web_seeds: torrent.web_seeds,
            limits: SpeedLimits::default(),
            files: Wanted::All,
            quiet: false,
            had: false,
            super_seed: false,
        }
    }

    /// A torrent known by a magnet link: its hash, and where to begin looking for peers.
    /// Each tracker of the link is a way of its own to the swarm. The peers the link
    /// names are gone to: those named by number as they are, and those named by name
    /// where the name is found to lead.
    pub fn magnet(magnet: &Magnet, dir: impl Into<PathBuf>, state: impl Into<PathBuf>) -> Add {
        let (peers, named_peers): (Vec<&String>, Vec<&String>) =
            magnet.peers.iter().partition(|peer| peer.parse::<SocketAddr>().is_ok());
        Add {
            info: None,
            info_hash: magnet.info_hash,
            name: magnet.name.clone(),
            trackers: magnet.trackers.iter().map(|tracker| vec![tracker.clone()]).collect(),
            dir: dir.into(),
            state: state.into(),
            start: Start::default(),
            folder: Folder::default(),
            peers: peers.into_iter().filter_map(|peer| peer.parse().ok()).collect(),
            named_peers: named_peers.into_iter().cloned().collect(),
            web_seeds: magnet.web_seeds.clone(),
            limits: SpeedLimits::default(),
            files: magnet.select_only.clone().map_or(Wanted::All, Wanted::Only),
            quiet: false,
            had: false,
            super_seed: false,
        }
    }
}

/// How a torrent stands.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// What it is called: by its description once that is here, by the link until then.
    pub name: Option<String>,
    /// What it is, is known. Until it is, there are no pieces to count.
    pub described: bool,
    /// While its description is being asked of peers: the pieces of it that have come,
    /// and how many there are.
    pub describing: Option<(u32, u32)>,
    /// While its files are being read to find what of it is here: the pieces that have
    /// been, and how many there are ([`Handle::recheck`]).
    pub checking: Option<(u32, u32)>,
    /// What the last reading of its files came to, if they have been read since it
    /// was added: how much is here, and what was thought to be and is not.
    pub check: Option<Arc<Check>>,
    /// While its files are being taken to another folder ([`Handle::move_to`]): the
    /// bytes of the files that are there, and of how many. To a folder of the disk
    /// they are on that is at once; to another disk they are written anew.
    pub moved: Option<(u64, u64)>,
    /// Bytes of pieces that are whole and wait for the disk to have written them, and
    /// whether that is so much that no block is read from anybody until it is less:
    /// the disk is behind what comes.
    pub disk_waiting: u64,
    pub disk_behind: bool,
    pub pieces: u32,
    pub have: u32,
    /// Bytes of all its pieces; of the pieces that are wanted, which is all of them
    /// unless some of its files are not ([`Handle::set_files`]); and of those of the
    /// wanted that are still to come.
    pub size: u64,
    pub wanted: u64,
    pub left: u64,
    /// Bytes that came and were kept, sent, and that came for nothing.
    pub downloaded: u64,
    pub uploaded: u64,
    pub wasted: u64,
    /// Bytes a second, over the last few.
    pub down_rate: f64,
    pub up_rate: f64,
    pub peers: usize,
    /// Those of them with whom what is said is hidden from whoever is between.
    pub hidden: usize,
    /// Those of them the connection with whom is over uTP.
    pub utp: usize,
    /// Web servers the torrent's files are being asked of.
    pub web_seeds: usize,
    /// The web servers the torrent has, and how it stands with each.
    pub seeds: Vec<(String, WebSeedState)>,
    /// Peers heard of and not connected to.
    pub known: usize,
    pub finished: bool,
    /// Why nothing is coming, when nothing is.
    pub holdup: Option<Holdup>,
    /// The disk would not, and the torrent has stopped: why.
    pub error: Option<String>,
    /// Why the connection that ended last ended, as the socket had it.
    pub last_parting: Option<String>,
    pub trackers: Vec<Tracker>,
    /// How the last search of the DHT for it ended: the nodes asked, and the nodes told
    /// that we have it.
    pub dht: Option<(usize, usize)>,
}

pub(crate) enum Event {
    Peer(PeerKey, FromPeer),
    /// What a disk of the torrent did, and which of its disks.
    Disk(u32, Done),
    /// A peer came to us, and has said who it is.
    Came {
        stream: Sock,
        theirs: Handshake,
        addr: SocketAddr,
    },
    /// A peer we went to was reached, or was not.
    Dialed {
        addr: SocketAddr,
        /// Through a hole in its router ([`Running::punch`]).
        punched: bool,
        result: Result<(Sock, Handshake, peer::Hiding), peer::Unmet>,
    },
    /// Peers heard of.
    Found(Vec<SocketAddr>),
    /// What the node of the DHT found out for this torrent.
    Dht(Found),
    /// One on the network this machine is on says it has this torrent, there.
    Local(SocketAddr),
    /// The tree over the pieces of the file with this root was made, for peers that ask
    /// for hashes of it; or could not be.
    Tree(Sha256Digest, Option<FileTree>),
    /// Something reads a file of the torrent while it comes.
    Stream(Ask),
    /// Whoever has the torrent says which of its files it wants, or asks about them.
    Files(Choice),
    /// Whoever has the torrent wants its files read again.
    Recheck(oneshot::Sender<Result<(), String>>),
    /// Whoever has the torrent has trackers for it, or wants some of its own asked no
    /// more, or all of them asked now.
    Trackers(OfTrackers, oneshot::Sender<Result<usize, String>>),
    /// Whoever has the torrent wants to know how it stands with each of its peers.
    Peers(oneshot::Sender<Vec<PeerInfo>>),
    /// Whoever has the torrent has web seeds for it (`true`), or wants some of its own
    /// asked no more.
    Seeds(bool, Vec<String>, oneshot::Sender<Result<usize, String>>),
    /// Whoever has the torrent wants its files kept in another folder.
    Move {
        to: PathBuf,
        answer: oneshot::Sender<Result<Vec<PathBuf>, String>>,
    },
    /// Whoever asked for that would have it given up.
    GiveUpMove,
    /// And until when its trackers are waited for at the most, if not for as long as
    /// they are given to hear it.
    Stop(Option<Instant>),
    /// Whoever has the torrent wants it stopped and nothing kept of it: nor its
    /// files, if that is said.
    Remove {
        files: bool,
        answer: oneshot::Sender<Result<Vec<PathBuf>, String>>,
    },
}

/// What may be said and asked of a torrent's files.
pub(crate) enum Choice {
    Set {
        files: Vec<u8>,
        answer: oneshot::Sender<Result<(), String>>,
    },
    Get {
        answer: oneshot::Sender<Result<Vec<FileState>, String>>,
    },
    Have {
        answer: oneshot::Sender<Result<Bitfield, String>>,
    },
    Info {
        answer: oneshot::Sender<Result<Arc<Info>, String>>,
    },
    Order {
        order: Order,
        answer: oneshot::Sender<Result<(), String>>,
    },
    /// [`Handle::set_super_seed`].
    SuperSeed {
        on: bool,
        answer: oneshot::Sender<Result<(), String>>,
    },
    /// Which of its files that are of these lengths (in order) it has whole, and
    /// where: asked by another torrent of the client ([`Config::here_already`]).
    Whole {
        lengths: Arc<Vec<u64>>,
        answer: mpsc::UnboundedSender<Vec<(u64, PathBuf)>>,
    },
}

/// How one file of a torrent stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileState {
    /// How much it is wanted, from [`SKIP`] to [`HIGHEST`]. The filler after a file is
    /// wanted as much as the file is.
    pub priority: u8,
    /// Bytes of it that are here.
    pub here: u64,
}

struct Shared {
    peer_id: PeerId,
    port: u16,
    key: u32,
    config: Config,
    torrents: Arc<Mutex<HashMap<[u8; 20], mpsc::Sender<Event>>>>,
    /// The torrents by what one that comes hidden calls them (`mse::named`).
    named: Mutex<HashMap<[u8; 20], [u8; 20]>>,
    /// The node of the DHT, if there is one.
    dht: Option<mpsc::Sender<Command>>,
    /// Whether the node answers what it is asked: one that does not is no node to tell
    /// peers of.
    dht_answers: bool,
    /// Local discovery, if there is any.
    lsd: Option<mpsc::Sender<lsd::Command>>,
    /// By what peers are gone to.
    going: Going,
    /// The proxy trackers are asked through, if they are through one
    /// ([`Config::trackers_by`]).
    trackers_through: Option<Arc<Proxy>>,
    /// Where peers were gone to through holes, by any torrent: they all go by the one
    /// socket, and it is the place that is not to be sent to at every peer's word.
    holes: Mutex<Holes>,
    /// Those that were asked to hide what goes between us and would not, whichever
    /// torrent found it out: it is the peer that will not, for any of them.
    in_the_open: Mutex<InTheOpen>,
    /// How fast, at the most, for all the torrents together.
    limits: Arc<Pair>,
    /// How many torrents are fetching: what may come is for them all, and each asks
    /// for no more than its part of it.
    fetching: AtomicUsize,
    /// Where we are, as others see us: the router, trackers, peers, and what was found
    /// at the far end of a connection of ours. For every torrent: what one finds to be
    /// ourselves, none goes to.
    own: Mutex<OwnAddresses>,
    /// When the client began: what is known of where we are is forgotten by this clock.
    began: Instant,
    /// When what can wait is done, where that is together ([`Client::spare`]).
    beat: Beat,
    /// Whose files are read through to find what of a torrent is here, of all the
    /// torrents: one's at a time ([`in_turn`]).
    reading: Arc<Semaphore>,
    /// By when nothing of the network is waited for any longer, if whoever has the
    /// client has said ([`Client::hurry`]): a tracker to hear that a torrent
    /// stopped, the router to hear we are done.
    no_later: watch::Sender<Option<Instant>>,
    /// The trackers of torrents that stopped and did not wait for them to hear it.
    parting: Mutex<Parting>,
    /// Those kept out ([`Client::keep_out`]): nobody is gone to at such an address
    /// and nobody taken from one, by any torrent.
    kept_out: watch::Sender<Arc<KeptOut>>,
    /// How many peers the torrents have, all together, with those they are going to
    /// ([`Config::most_peers_in_all`]).
    peers: Arc<AtomicUsize>,
    /// Room made among them for a torrent with so many peers, and until when it is
    /// kept for one with no more ([`Shared::a_place`]).
    room_for: Mutex<Option<(usize, Instant)>>,
    /// How many peers the torrent has that found no place for one more, with every
    /// place taken, and has the fewest of those that did; [`NOBODY_WANTS`] when none
    /// did, or when room was made for it.
    wanting: AtomicUsize,
    /// The turns to be uploaded to that the torrents have together
    /// ([`Config::upload_slots_in_all`]), as they were last shared out.
    turns: Mutex<Turns>,
}

/// How the turns to be uploaded to that all the torrents have together are shared
/// out among them ([`Config::upload_slots_in_all`]).
#[derive(Default)]
struct Turns {
    /// How many each torrent has a use for, and when it last said: one that has
    /// stopped saying is one that has stopped.
    wanted: HashMap<[u8; 20], (usize, Instant)>,
    given: HashMap<[u8; 20], usize>,
    shared_out: Option<Instant>,
}

/// The turns are shared out no more often than this: each torrent asks every second.
const TURNS_SHARED_EVERY: Duration = Duration::from_millis(900);
/// A torrent that has not said for so long how many turns it has a use for has none.
const TURNS_WANTED_FOR: Duration = Duration::from_secs(4);
/// Where there are fewer turns than torrents to take them, who has one changes this often.
const TURN_ABOUT_EVERY: Duration = Duration::from_secs(60);

/// Shares out so many turns to be uploaded to (`most`) among torrents that have a
/// use for so many each. Evenly, the least wanting first, so that what one has no
/// use for is the others'; of two that want as many the same one has the odd turn
/// each time, and nobody is taken from one to be given to the other every second.
/// With fewer turns than torrents, as many of them as there are turns have one each,
/// and which they are moves on by one with every `round`.
fn shared_out(most: usize, mut wanted: Vec<([u8; 20], usize)>, round: u64) -> HashMap<[u8; 20], usize> {
    wanted.retain(|(_, wants)| *wants > 0);
    if most < wanted.len() {
        wanted.sort_unstable();
        let from = (round % wanted.len() as u64) as usize;
        return wanted.iter().cycle().skip(from).take(most).map(|(swarm, _)| (*swarm, 1)).collect();
    }
    wanted.sort_unstable_by_key(|(swarm, wants)| (*wants, *swarm));
    let (mut left, torrents) = (most, wanted.len());
    let mut given = HashMap::with_capacity(torrents);
    for (at, (swarm, wants)) in wanted.into_iter().enumerate() {
        let part = wants.min(left / (torrents - at));
        given.insert(swarm, part);
        left -= part;
    }
    given
}

/// [`Shared::wanting`], when no torrent is in want of a place.
const NOBODY_WANTS: usize = usize::MAX;
/// For how long room made among the peers of all the torrents is kept for the torrent
/// it was made for: it looks for somebody to go to every second.
const ROOM_KEPT: Duration = Duration::from_secs(3);

/// A place among the peers of all the torrents, taken for as long as this is kept.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The tiers of torrents that stopped and did not wait for their trackers to hear
/// it: left saying it. A torrent that is here again and asks a tracker has what was
/// to tell that one silent: a tracker that heard it stopped after it heard it
/// started would take it for gone. The others say it as they were to: they are not
/// asked, and would have us down as there until they forgot us.
#[derive(Default)]
struct Parting {
    left: HashMap<[u8; 20], Vec<crate::announce::Left>>,
    /// At how many torrents those that have said it all are next looked for: not at
    /// every one that is left, each of which would look through all the others.
    looked_at: usize,
}

impl Parting {
    fn leave(&mut self, swarm: [u8; 20], tiers: Vec<crate::announce::Left>) {
        if tiers.is_empty() {
            return;
        }
        self.left.entry(swarm).or_default().extend(tiers);
        if self.left.len() >= self.looked_at {
            self.left.retain(|_, tiers| {
                tiers.retain(|(_, tier)| !tier.is_finished());
                !tiers.is_empty()
            });
            self.looked_at = (2 * self.left.len()).max(16);
        }
    }

    /// The torrent is here again, and asks these.
    fn here_again<'a>(&mut self, swarm: &[u8; 20], asked: impl Iterator<Item = &'a String> + Clone) {
        let Some(tiers) = self.left.get_mut(swarm) else { return };
        tiers.retain(|(urls, tier)| {
            let again = asked.clone().any(|asked| urls.contains(asked));
            if again {
                tier.abort();
            }
            !again
        });
        if tiers.is_empty() {
            self.left.remove(swarm);
        }
    }
}

/// Waits for `what` until it is done, or until the sooner of `own` and the moment
/// `no_later` says, which may be said while this waits. Whether it was done.
pub(crate) async fn done_by<F: Future + Unpin>(
    what: &mut F,
    own: Option<Instant>,
    no_later: &mut watch::Receiver<Option<Instant>>,
) -> bool {
    let mut said = true;
    loop {
        // Not held while anything is waited for: whoever says it waits for that.
        let by = [own, *no_later.borrow_and_update()].into_iter().flatten().min();
        let until = async {
            match by {
                Some(by) => tokio::time::sleep_until(tokio::time::Instant::from_std(by)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            // What is done is done, whatever the time.
            biased;
            _ = &mut *what => return true,
            () = until => return false,
            heard = no_later.changed(), if said => said = heard.is_ok(),
        }
    }
}

impl Shared {
    fn own(&self) -> std::sync::MutexGuard<'_, OwnAddresses> {
        self.own.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn now(&self) -> Time {
        Time::from_micros(self.began.elapsed().as_micros() as u64)
    }

    /// Whether a peer said to be there is ourselves: where a connection of ours was
    /// answered as by us, or at the port peers come to at the address the router says
    /// is its own.
    fn is_us(&self, addr: SocketAddr) -> bool {
        self.own().is_ours(addr, self.port, self.now())
    }

    /// Whether whoever has the client would have nothing to do with this address.
    fn keeps_out(&self, ip: IpAddr) -> bool {
        self.kept_out.borrow().has(ip)
    }

    /// Whether every place among the peers of all the torrents is taken.
    fn full(&self) -> bool {
        self.config.most_peers_in_all.is_some_and(|most| self.peers.load(Ordering::Relaxed) >= most)
    }

    /// A place for one more peer of a torrent that has so many (`has`, with those it
    /// is going to), if there is one: taken before a peer is gone to, so that those
    /// being gone to are counted with those that are here, and by one that came when
    /// it has said who it is. Room that was made for a torrent with fewer is not
    /// this one's to take while it is kept: or the one that made it would have it
    /// back before the other looked, and its peers would come and go for nothing.
    fn a_place(&self, has: usize) -> Option<Place> {
        let mut room_for = self.room_for.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((theirs, until)) = *room_for {
            match Instant::now() < until {
                true if has > theirs => return None,
                true => {}
                false => *room_for = None,
            }
        }
        let most = self.config.most_peers_in_all.unwrap_or(usize::MAX);
        let one_more = |peers: usize| (peers < most).then_some(peers + 1);
        self.peers.try_update(Ordering::Relaxed, Ordering::Relaxed, one_more).ok()?;
        // It is taken, by one it was kept for or by anybody when none was.
        *room_for = None;
        Some(Place(self.peers.clone()))
    }

    /// To how many peers a torrent that has a use for so many turns may upload at
    /// once, of the turns all the torrents have together: nothing where they have
    /// none together, and each goes by its own. It is asked every second by every
    /// torrent that runs, which is how it is known what each has a use for; one
    /// that has only now said has none until they are next shared out.
    fn turns_for(&self, swarm: [u8; 20], wants: usize) -> Option<usize> {
        let most = self.config.upload_slots_in_all?;
        let now = Instant::now();
        let mut turns = self.turns.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        turns.wanted.insert(swarm, (wants.min(self.config.torrent.upload_slots), now));
        if turns.shared_out.is_none_or(|at| now.duration_since(at) >= TURNS_SHARED_EVERY) {
            turns.wanted.retain(|_, (_, said)| now.duration_since(*said) < TURNS_WANTED_FOR);
            let wanted = turns.wanted.iter().map(|(swarm, (wants, _))| (*swarm, *wants)).collect();
            let round = self.began.elapsed().as_secs() / TURN_ABOUT_EVERY.as_secs();
            turns.given = shared_out(most, wanted, round);
            turns.shared_out = Some(now);
        }
        Some(turns.given.get(&swarm).copied().unwrap_or(0))
    }

    /// Room was made for a torrent with so many peers: it is kept for one with no
    /// more than that for a little while, in which that torrent looks.
    fn made_room_for(&self, has: usize) {
        let mut room_for = self.room_for.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *room_for = Some((has, Instant::now() + ROOM_KEPT));
    }

    /// A torrent that has so many peers, with those it is going to, found no place
    /// for one more: see [`Running::make_room`].
    fn wants(&self, has: usize) {
        self.wanting.fetch_min(has, Ordering::Relaxed);
    }

    fn torrents(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 20], mpsc::Sender<Event>>> {
        self.torrents.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn named(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 20], [u8; 20]>> {
        self.named.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn parting(&self) -> std::sync::MutexGuard<'_, Parting> {
        self.parting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A torrent is here no more: nobody is sent to it.
    fn forget(&self, swarm: &[u8; 20]) {
        self.torrents().remove(swarm);
        self.named().remove(&mse::named(swarm));
    }
}

/// The port peers come to and the torrents behind it. Dropping it closes the port; each
/// torrent runs until its [`Handle`] stops it.
pub struct Client {
    shared: Arc<Shared>,
    accepting: JoinHandle<()>,
    /// What looks at the one network everything goes by, where there is one, and has
    /// the sockets peers come to made anew when it is another.
    watching: Option<JoinHandle<()>>,
    /// How many nodes of the DHT are known, and the number the node goes by, if there
    /// is a node here.
    dht: Option<(watch::Receiver<usize>, watch::Receiver<[u8; 20]>)>,
    lsd: Option<JoinHandle<()>>,
    /// What the router says of letting peers in, if it is asked.
    forwarded: Option<watch::Receiver<Option<Forwarded>>>,
    /// Whether uTP is spoken over the socket over UDP at the port peers come to.
    utp: bool,
    ipv6: bool,
    /// What is stopped in order when the client is closed: by whoever holds it, shared
    /// or not ([`Client::close`]). Held throughout, so that a second who closes it is
    /// done when the first is.
    closing: tokio::sync::Mutex<Closing>,
}

/// What a client stops when it is closed, until it is.
#[derive(Default)]
struct Closing {
    dht: Option<JoinHandle<()>>,
    forward: Option<Forwarding>,
    /// The socket over UDP at the port peers come to, if there is one, and the same
    /// over IPv6, for uTP, where peers come over that as well.
    udp: Option<utp::Socket>,
    udp6: Option<utp::Socket>,
}

/// How many that came over uTP wait to be asked who they are.
const CAME_OVER_UTP: usize = 64;
/// How much the socket over UDP is asked to hold of what comes and of what goes, where
/// the system will: packets come faster than one task reads them one at a time.
const UDP_HELD: usize = 4 << 20;

/// How many peers that came may be saying who they are at once. More are not let in:
/// each is a socket held for as long as it says nothing.
const GREETINGS_AT_ONCE: usize = 64;
/// And how many of them from one place: one that comes and says nothing, as often as
/// it likes, keeps out no more than that many of the others.
const GREETINGS_FROM_ONE: usize = 8;

/// Where a peer is, for counting those of one place: its address, and over IPv6 the
/// network it is in, whoever has one address there having as many as they like.
fn place(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & !u128::from(u64::MAX))),
        ip => ip,
    }
}

/// Those that came and are saying who they are, by where they came from.
#[derive(Clone, Default)]
struct Greeting(Arc<Mutex<HashMap<IpAddr, usize>>>);

/// One of them: it is counted until this is dropped.
struct Greeted {
    from: IpAddr,
    all: Greeting,
}

impl Greeting {
    /// One more from there, unless there are as many as may be already.
    fn one_more(&self, from: IpAddr, most: usize) -> Option<Greeted> {
        let from = place(from);
        let mut counts = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = counts.get(&from).copied().unwrap_or(0);
        if count >= most {
            return None;
        }
        counts.insert(from, count + 1);
        Some(Greeted { from, all: self.clone() })
    }
}

impl Drop for Greeted {
    fn drop(&mut self) {
        let mut counts = self.all.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match counts.get_mut(&self.from) {
            Some(count) if *count > 1 => *count -= 1,
            _ => drop(counts.remove(&self.from)),
        }
    }
}
/// How many events wait for a torrent's task before those who bring them wait themselves.
const EVENTS: usize = 4096;
/// How many messages wait to be written to a peer before it is taken for one that does
/// not read.
const TO_WRITE: usize = 2048;
/// The most peers heard of that are kept to be tried.
const MOST_KNOWN: usize = 5000;
/// How much of what a peer says is kept for a torrent that is not known yet, in bytes
/// and in messages: what it has, said the long way, of as many pieces as a torrent
/// has, and what it has got since. One that says more is let go and gone back to.
const HEARD_BYTES: usize = 128 * 1024;
const HEARD_MESSAGES: usize = 1024;
/// And how many of them may ask for a piece of the description: each is answered
/// with sixteen thousand bytes when the torrent is here, to every such peer at once.
/// One that asked for more asks again.
const HEARD_ASKING: usize = 4;
/// How long a peer that could not be reached, or was parted with, is left alone; twice
/// as long each time, up to the longest.
const FIRST_REDIAL: Duration = Duration::from_secs(60);

/// The address the node of the DHT is to go by a number of (BEP 42): of those we
/// are believed to be seen at, the first over IPv4 that is of the internet and that
/// more than a stranger's word says is ours. The router's word is that, and a
/// connection that came back to us; a tracker's is not, a torrent bringing what
/// trackers it likes, nor is two peers', but a tracker's and two peers' together
/// are. Whoever is both the tracker and the peers can still give us a number, and
/// so seldom that it is no use (`Dht::seen_at`).
///
/// With everything gone to through a proxy it is the proxy that trackers and peers
/// see, and the node speaks from here: their word is not taken at all then, nor
/// where only the trackers or only the peers are gone to through one, which
/// would make the node's number one of the proxy's address, and a mark set by
/// whoever chose what to say, to be looked for among nodes where we are.
fn for_the_node(believed: &[OwnAddress], through_a_proxy: bool) -> Option<Ipv4Addr> {
    let ours = |own: &&OwnAddress| {
        let said = !through_a_proxy && own.tracker && own.peers >= own::PEERS_TO_BELIEVE;
        own.outer() && (own.router || own.itself || said)
    };
    believed.iter().filter(ours).find_map(|own| match own.ip {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    })
}

/// How often the node of the DHT is told where we are seen from outside.
const SEEN_TOLD_EVERY: Duration = Duration::from_secs(2);
/// How often what the router says of its address is taken down again: sooner than it
/// would be forgotten (`own::FORGOTTEN_AFTER`).
const ROUTER_SAID_AGAIN: Duration = Duration::from_secs(10 * 60);
const LONGEST_REDIAL: Duration = Duration::from_secs(60 * 60);
/// The most peers remembered as tried.
const MOST_TRIED: usize = 20_000;
/// The most peers heard of from other peers that are kept to be tried. They are tried
/// after those a tracker or the user gave: a peer's word is the cheapest there is.
const MOST_HEARSAY: usize = 1000;
/// The most web seeds of a torrent that are kept, and that are asked at once.
const MOST_SEEDS: usize = 16;
/// How many peers that have gone are remembered, and where each was: a piece is found
/// wrong only once it is all here, which may be after whoever gave it has gone.
const MOST_GONE: usize = 256;
const SEEDS_AT_ONCE: usize = 4;
/// The most web seeds of a torrent that anything is remembered of, with those that
/// were taken away after they were found to have lied.
const MOST_SEEDS_KEPT: usize = 4 * MOST_SEEDS;
/// How long a web seed that was no use is left alone the first time; twice as long each
/// time after, up to the longest. One that gave anything the torrent kept was of use.
const SEED_RETRIED: Duration = Duration::from_secs(30);
const SEED_LONGEST: Duration = Duration::from_secs(30 * 60);
/// The most peers that came forward on the network this machine is on and wait to be
/// gone to.
const MOST_FORWARD: usize = 64;
/// The longest message taken from a peer of a torrent that is not known yet: a bitfield
/// of any torrent there is fits, and a piece of a description many times over.
const BEFORE_IT_IS_KNOWN: u32 = Decoder::DEFAULT_MAX_MESSAGE;
/// What is said to be left of a torrent that is not known yet. Not nothing: nothing left
/// is how a tracker knows a seed.
const LEFT_UNKNOWN: u64 = 16 * 1024;

/// Where it is written down which pieces of a torrent are here.
fn journal_path(state: &Path, swarm: &[u8; 20]) -> PathBuf {
    state.join(format!("{}.journal", torrent_core::ids::to_hex(swarm)))
}

/// Takes away all that is kept of a torrent from one run to the next, and its files
/// with it if what they are is given: the files that are still there are said.
fn take_away(state: &Path, swarm: &[u8; 20], files: Option<(&Path, &Info, Folder)>) -> io::Result<Vec<PathBuf>> {
    let journal = journal_path(state, swarm);
    // The files first: which of them are the torrent's is what the journal says, and
    // what is kept apart beside it.
    let left = match files {
        Some((dir, info, folder)) => crate::disk::take_away(dir, info, &journal, swarm, folder)?,
        None => Vec::new(),
    };
    // And each as it was being written when something stopped that, which is
    // under another name until it is whole.
    let being_written = |kept: PathBuf| {
        let mut fresh = kept.into_os_string();
        fresh.push("-new");
        PathBuf::from(fresh)
    };
    let (description, torrent) = (description_path(state, swarm), torrent_path(state, swarm));
    let unfinished = [
        journal.with_extension("new"),
        being_written(description.clone()),
        being_written(torrent.clone()),
        disk::unread_mark(&journal),
        disk::names_path(&journal),
        being_written(disk::names_path(&journal)),
        disk::found_path(&journal),
        being_written(disk::found_path(&journal)),
        disk::not_path(&journal),
        being_written(disk::not_path(&journal)),
    ];
    for kept in [journal.clone(), description, torrent].into_iter().chain(unfinished) {
        match std::fs::remove_file(&kept) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    crate::disk::take_parts_away(&journal)?;
    Ok(left)
}

/// Takes away what is kept in `state` of a torrent that is not running, as
/// [`Handle::remove`] does of one that is: and with `files`, the folder they are in
/// and where in it, its files as well, those it has something in. What the torrent
/// is, is given, or is what peers gave of it another time, if that was kept; of one
/// that is not known either way there are no files to take. Gives the files that
/// are there still.
///
/// Not of a torrent that is running in a client: what is written down of it would be
/// taken from under it.
pub fn forget(
    state: &Path,
    hash: InfoHash,
    info: Option<&Info>,
    files: Option<(&Path, Folder)>,
) -> io::Result<Vec<PathBuf>> {
    let swarm = hash.id();
    // What is given of what the torrent is, is held against the hash as what was
    // kept is: another torrent's files are not taken away by this one's journal.
    if let Some(info) = info {
        let v1 = hash.v1().is_none_or(|v1| hash::sha1(&info.raw) == v1);
        let v2 = hash.v2().is_none_or(|v2| hash::sha256(&info.raw) == v2);
        if !(v1 && v2) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "what was given is not what the torrent is"));
        }
    }
    let kept = match info {
        Some(_) => None,
        None => kept_description(state, &swarm, hash),
    };
    let info = info.or(kept.as_ref());
    // Something is kept of what it is, and it cannot be made out: its files are not
    // known, and are not said to be gone. Nothing is taken away, for another time.
    if files.is_some() && info.is_none() && std::fs::symlink_metadata(description_path(state, &swarm)).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "what was kept of what the torrent is cannot be read: nothing of it is taken away",
        ));
    }
    take_away(state, &swarm, files.and_then(|(dir, folder)| info.map(|info| (dir, info, folder))))
}

/// Looks for files of a torrent that are not where they are kept, of one that is not
/// running: a file that was given another name, or put in another folder under the
/// one the torrent's files are in, or the torrent's own folder by another name beside
/// where it was. A file is known by what is in it: those as long as the ones gone
/// are held against the torrent's own hashes. Only files with pieces written down
/// are looked for, and only of those that are wanted (`files`); none that is another
/// torrent's own is taken (`not`: a file, or a folder with all that is in it; asked
/// for only where something is gone).
///
/// This writes nothing. What it found is gone by once it is said to be
/// ([`name_files`]), and in the folder found, if one was: and the torrent's files are
/// to be read through before they are believed, as any files from somewhere else are.
/// `None` where nothing is gone, or nothing was found.
///
/// It reads the disk: not for a thread that has anything else to do.
pub fn found_again(
    state: &Path,
    hash: InfoHash,
    info: &Info,
    dir: &Path,
    folder: Folder,
    files: &Wanted,
    not: impl FnOnce() -> Vec<PathBuf>,
) -> io::Result<Option<disk::Found>> {
    let swarm = hash.id();
    let (journal, apart) = (journal_path(state, &swarm), apart(info, files));
    disk::found_again(dir, &journal, info, &swarm, folder, &apart, not, &AtomicBool::new(false))
}

/// Whether a file of a torrent that is not running is gone from where it is kept, as
/// [`found_again`] has it: there is something to look for, then, which may be much
/// to do. One look at each file.
pub fn files_gone(
    state: &Path,
    hash: InfoHash,
    info: &Info,
    dir: &Path,
    folder: Folder,
    files: &Wanted,
) -> io::Result<bool> {
    let swarm = hash.id();
    disk::any_gone(dir, &journal_path(state, &swarm), info, &swarm, folder, &apart(info, files))
}

/// Has files of a torrent that is not running be gone by the names they were found
/// by ([`found_again`]): each the way to it from the folder the torrent's files are
/// in, and all of them, those not said being by their own; and `folder`, the folder
/// they were found in where that is another than they were kept in, which is the
/// one the torrent is added with from now. They are gone by to be read first, which is done by whoever next adds
/// the torrent to have to do with anybody; and from when they have been read, if
/// what was written down of them is in them. A file that is not the torrent's by
/// that is left as it is, and is not found again; and of a folder that has one such,
/// the torrent says so and stands still ([`not_them`]), with nothing written there.
pub fn name_files(state: &Path, hash: InfoHash, names: &[(usize, PathBuf)], folder: Option<&Path>) -> io::Result<()> {
    let not_a_name = || io::Error::new(io::ErrorKind::InvalidInput, "a file's name is not one to write to");
    let mut by = disk::Names::new();
    for (file, way) in names {
        let way: Option<Vec<String>> = way.iter().map(|part| part.to_str().map(str::to_owned)).collect();
        by.insert(*file, way.ok_or_else(not_a_name)?);
    }
    disk::name(&journal_path(state, &hash.id()), &by, folder)
}

/// Whether what a torrent stands still for ([`Stats::error`]) is that the folder its
/// files were found in ([`name_files`]) has files that are not its own: it is to be
/// added with the folder its files were in before.
pub fn not_them(why: &str) -> bool {
    why.contains(disk::NOT_THEM)
}

/// The names a torrent's files are by, of those that are not by their own
/// ([`name_files`]): for whoever shows them, or opens one.
pub fn named(state: &Path, hash: InfoHash) -> Vec<(usize, PathBuf)> {
    let names = disk::names(&journal_path(state, &hash.id())).unwrap_or_default();
    names.into_iter().map(|(file, way)| (file, way.iter().collect())).collect()
}

/// Whether anything is written down of a torrent in `state`: which pieces of it are
/// here, or what it is. For whoever adds one and, where that comes to nothing, lets go
/// of what was written down by it, and not of what was there before.
pub fn written_down(state: &Path, hash: InfoHash) -> bool {
    let swarm = hash.id();
    [journal_path(state, &swarm), description_path(state, &swarm)]
        .iter()
        .any(|path| std::fs::symlink_metadata(path).is_ok())
}

/// What a torrent is, as it is kept in `state` from when peers gave it: if it is
/// there, and is this torrent's. For whoever would know without adding it.
pub fn described(state: &Path, hash: InfoHash) -> Option<Info> {
    kept_description(state, &hash.id(), hash)
}

/// Gives what is kept in one folder of what a torrent is to another, that has nothing
/// of it: so that one added there is known at once, as one is that was there before.
/// Says whether anything was given. What is in the first folder stays there.
pub fn hand_over(from: &Path, to: &Path, hash: InfoHash) -> io::Result<bool> {
    let swarm = hash.id();
    if std::fs::symlink_metadata(description_path(to, &swarm)).is_ok() || kept_description(from, &swarm, hash).is_none()
    {
        return Ok(false);
    }
    std::fs::create_dir_all(to)?;
    // What its pieces are to hash to first, where that is kept beside: the
    // description says the rest is there, and is there last.
    match std::fs::read(torrent_path(from, &swarm)) {
        Ok(bytes) => keep_whole(&torrent_path(to, &swarm), &bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    keep_description(to, &swarm, &std::fs::read(description_path(from, &swarm))?)?;
    Ok(true)
}

/// Where a torrent's description is kept once peers have given it.
fn description_path(state: &Path, swarm: &[u8; 20]) -> PathBuf {
    state.join(format!("{}.info", torrent_core::ids::to_hex(swarm)))
}

/// The description kept from another time, if it is there and is this torrent's.
fn kept_description(state: &Path, swarm: &[u8; 20], hash: InfoHash) -> Option<Info> {
    let path = description_path(state, swarm);
    let length = std::fs::metadata(&path).ok()?.len();
    if length == 0 || length > u64::from(metadata::LONGEST) {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let v1 = hash.v1().is_none_or(|v1| hash::sha1(&bytes) == v1);
    let v2 = hash.v2().is_none_or(|v2| hash::sha256(&bytes) == v2);
    if !(v1 && v2) {
        return None;
    }
    let (mut info, _) = Info::from_bytes(&bytes, &Limits::default()).ok()?;
    // What the pieces of one of the second version only are to hash to is not in
    // its description: it was asked of peers, and is kept beside it as the torrent's
    // file would have had it. Unless no file of it is more than a piece, and its
    // description says all there is.
    if info.v2_pieces.is_none() && info.layers_wanted().is_some() {
        if let Some(whole) = kept_torrent(state, swarm, hash) {
            return Some(whole);
        }
        info.take_layers(&BTreeMap::new());
    }
    Some(info)
}

/// Where a torrent of the second version is kept as its file would have been, once
/// peers have given what its pieces are to hash to.
fn torrent_path(state: &Path, swarm: &[u8; 20]) -> PathBuf {
    description_path(state, swarm).with_extension("torrent")
}

/// The torrent kept from another time with what its pieces are to hash to, if it is
/// there and is this torrent: which is held against its description like any
/// torrent's file, and the description against the hash.
fn kept_torrent(state: &Path, swarm: &[u8; 20], hash: InfoHash) -> Option<Info> {
    let path = torrent_path(state, swarm);
    // As long as the longest description that is read, with thirty-two bytes for
    // every piece there may be and what it takes to say whose they are: all that
    // could have been kept is read.
    let mut limits = Limits::default();
    limits.max_bytes += 80 * limits.max_pieces as usize;
    // And it is the description one deeper, with two things more for every file
    // whose hashes are with it.
    limits.bencode.depth += 1;
    limits.bencode.items += limits.max_pieces as usize + 8;
    let length = std::fs::metadata(&path).ok()?.len();
    if length == 0 || length > limits.max_bytes as u64 {
        return None;
    }
    let torrent = Metainfo::from_bytes(&std::fs::read(&path).ok()?, &limits).ok()?;
    let this = hash.v2().is_some() && torrent.info_hash.v2() == hash.v2();
    (this && torrent.info.v2_pieces.is_some()).then_some(torrent.info)
}

/// Keeps a description, whole or not at all: written beside where it goes and moved there.
fn keep_description(state: &Path, swarm: &[u8; 20], bytes: &[u8]) -> io::Result<()> {
    std::fs::create_dir_all(state)?;
    keep_whole(&description_path(state, swarm), bytes)
}

/// Keeps a description with what its pieces are to hash to, as a torrent's file.
fn keep_torrent(state: &Path, swarm: &[u8; 20], info: &[u8], layers: &Layers) -> io::Result<()> {
    keep_whole(&torrent_path(state, swarm), &torrent_core::metainfo::with_piece_layers(info, layers))
}

/// What the pieces of a torrent's files are to hash to, by the roots of the files.
type Layers = BTreeMap<Sha256Digest, Vec<Sha256Digest>>;

/// Writes a file whole or not at all: beside where it goes, and moved there.
fn keep_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut fresh = path.as_os_str().to_owned();
    fresh.push("-new");
    let fresh = PathBuf::from(fresh);
    let _ = std::fs::remove_file(&fresh);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&fresh)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&fresh, path)
}

/// Whether it is known what the pieces of a torrent are to hash to, by the hash it is
/// known by. One known by its longer hash alone is among those that speak of it as
/// the second version has it, and is held against the trees of its files, which is
/// known from more than its description: so too where the description turns out to
/// be of both versions, whose hashes of the first kind are another's word for what
/// the files are, and not what those it is fetched from and given to go by.
fn checked(info: &Info, only_v2: bool) -> bool {
    match only_v2 {
        true => info.v1_pieces.is_none() && info.v2_pieces.is_some(),
        false => info.v1_pieces.is_some(),
    }
}

/// A torrent's disk as it is when the torrent is added: open, or to be opened behind it.
enum Opened {
    Now(Disk, Bitfield, Option<Check>),
    Later(Open),
    /// Not opened yet, of a torrent that has nothing: it is looked first for what is
    /// here already of its files ([`Config::here_already`]).
    Fresh(Open),
}

/// What the disk of a torrent is opened with.
struct Open {
    swarm: [u8; 20],
    dir: PathBuf,
    state: PathBuf,
    start: Start,
    folder: Folder,
    chosen: Wanted,
    events: mpsc::Sender<Event>,
    /// Which of the torrent's disks this is: it has another after its files are read
    /// again, and what the one before says after that is not heard.
    disk: u32,
    /// The reading of the files is to be given up.
    off: Arc<Off>,
    /// Somebody hears how far the reading of the files has come. While a torrent is
    /// added nobody does, and what was said would lie in the way of what is said
    /// to it first of all.
    heard: bool,
    /// Told how much the disk has been given and has yet to write.
    behind: Arc<Behind>,
    /// It had files where they are kept ([`Add::had`]): it is not opened with none of
    /// them there.
    had: bool,
    /// [`Config::preallocate`].
    whole: bool,
    /// [`Config::mark_unfinished`].
    mark: bool,
    /// Files of it that are here already, as other torrents' files: put where its own
    /// go before its disk is opened, and read then ([`Config::here_already`]).
    like: Vec<Like>,
}

/// How long the other torrents of a client are waited for to say what they have whole.
const WHOLE_SAID_WITHIN: Duration = Duration::from_secs(2);

/// Which of a torrent's files are the same bytes as files the other torrents of the
/// client have whole ([`Config::here_already`]): they are asked, each for those of the
/// lengths this one's files are, and what they say is held against this torrent's
/// hashes. Nothing, where nothing is: which is so of most torrents, and costs them a
/// question that is answered at once.
async fn here_already(
    shared: &Shared,
    swarm: [u8; 20],
    info: &Arc<Info>,
    chosen: &Wanted,
    off: &Arc<Off>,
) -> Vec<Like> {
    let apart = apart(info, chosen);
    let lengths = disk::lengths_to_look_for(info, &apart);
    if lengths.is_empty() {
        return Vec::new();
    }
    let lengths = Arc::new(lengths);
    let others: Vec<mpsc::Sender<Event>> =
        shared.torrents().iter().filter(|(other, _)| **other != swarm).map(|(_, to)| to.clone()).collect();
    // One that has no room to be asked now has much else to do, and is not waited for.
    // What each says is heard as it is said, whoever was asked first: one that is
    // long in answering keeps nobody else's answer from being heard in time.
    let (answer, mut answered) = mpsc::unbounded_channel();
    for other in others {
        let _ = other.try_send(Event::Files(Choice::Whole { lengths: lengths.clone(), answer: answer.clone() }));
    }
    drop(answer);
    let mut here = Vec::new();
    let all = async {
        while let Some(whole) = answered.recv().await {
            here.extend(whole);
        }
    };
    let _ = tokio::time::timeout(WHOLE_SAID_WITHIN, all).await;
    if here.is_empty() {
        return Vec::new();
    }
    // Held against the hashes a torrent at a time, whatever client it is of: a piece
    // of each file is in memory for it, and a piece may be long.
    // Not waited for by one that was called off meanwhile.
    static ONE_AT_A_TIME: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    let one_at_a_time = ONE_AT_A_TIME.get_or_init(|| Arc::new(Semaphore::new(1))).clone();
    let Ok(_turn) = turn(one_at_a_time, off).await else { return Vec::new() };
    let (info, off) = (info.clone(), off.clone());
    tokio::task::spawn_blocking(move || disk::alike(&info, &apart, &here, &off)).await.unwrap_or_default()
}

/// Of how many torrents at once the files are read through to find what of each is
/// here. It is the disk that is waited for, which gives no more to two than to one,
/// and on one that turns, less; the hashing of what is read is on threads of its own
/// already. So a client started with a thousand torrents to be read does not open a
/// thousand files at a thousand places at once.
const READ_AT_ONCE: usize = 1;

/// That the reading of a torrent's files is to be given up, for the thread that reads
/// them, which looks; and for one that waits its turn to, which is told.
#[derive(Default)]
struct Off {
    said: AtomicBool,
    told: tokio::sync::Notify,
}

impl Off {
    fn call(&self) {
        self.said.store(true, Ordering::Relaxed);
        self.told.notify_waiters();
    }
}

impl std::ops::Deref for Off {
    type Target = AtomicBool;

    fn deref(&self) -> &AtomicBool {
        &self.said
    }
}

/// The turn of a torrent to have its files read through, when no other's are being:
/// or nothing, if that is called off while it waits, which is at once.
async fn turn(reading: Arc<Semaphore>, off: &Off) -> io::Result<tokio::sync::OwnedSemaphorePermit> {
    let called_off = || io::Error::new(io::ErrorKind::Interrupted, "the reading of the torrent's files was called off");
    // Listening before looking: a call between the two is heard.
    let told = off.told.notified();
    tokio::pin!(told);
    told.as_mut().enable();
    if off.load(Ordering::Relaxed) {
        return Err(called_off());
    }
    tokio::select! {
        turn = reading.acquire_owned() => turn.map_err(|_| called_off()),
        _ = told => Err(called_off()),
    }
}

/// Does `work`, which opens the disk of a torrent, on a thread that may wait: and
/// where that `reads` its files through, in its turn among the torrents of the client
/// ([`READ_AT_ONCE`]), which it has until the work is done.
///
/// What is to be done `first` is done at once, and whether or not the turn ever
/// comes: what has to be made safe before the torrent may be stopped, which one that
/// waits its turn may be at any moment.
fn in_turn<T: Send + 'static>(
    reading: &Arc<Semaphore>,
    off: &Arc<Off>,
    reads: bool,
    first: impl FnOnce() -> io::Result<()> + Send + 'static,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> JoinHandle<io::Result<T>> {
    let (reading, off) = (reading.clone(), off.clone());
    let no_thread = || io::Error::other("the disk's thread could not be started");
    tokio::spawn(async move {
        tokio::task::spawn_blocking(first).await.map_err(|_| no_thread())??;
        let _turn = match reads {
            true => Some(turn(reading, &off).await?),
            false => None,
        };
        tokio::task::spawn_blocking(work).await.map_err(|_| no_thread())?
    })
}

/// As [`in_turn`], of a torrent whose disk is opened for the first time: if it has
/// nothing yet, it is looked first for what is here already of its files
/// ([`Config::here_already`]), and if anything is, its files are read, in its turn,
/// whether or not they were to be.
fn in_turn_with_what_is_here(
    shared: Arc<Shared>,
    reads: bool,
    looks: bool,
    first: impl FnOnce() -> io::Result<()> + Send + 'static,
    info: Arc<Info>,
    mut with: Open,
) -> JoinHandle<io::Result<(Disk, Bitfield, Option<Check>)>> {
    let no_thread = || io::Error::other("the disk's thread could not be started");
    tokio::spawn(async move {
        tokio::task::spawn_blocking(first).await.map_err(|_| no_thread())??;
        let (dir, journal, folder) = (with.dir.clone(), journal_path(&with.state, &with.swarm), with.folder);
        let (asked, swarm) = (info.clone(), with.swarm);
        let looked = tokio::task::spawn_blocking(move || {
            let fresh = disk::nothing_yet(&dir, &journal, &asked, &swarm, folder).unwrap_or(false);
            // With none of its files there, there is nothing to read: and if pieces
            // are written down, that is for the opening to say, as of any torrent.
            let there = !disk::none_there(&dir, &asked, folder, &journal).unwrap_or(true);
            (fresh, there && disk::unread_mark(&journal).exists())
        });
        let (fresh, unread) = looked.await.map_err(|_| no_thread())?;
        // Files that were put where its own go, by a run that ended before they were
        // read: they are read now, and not fetched over.
        if unread && with.start == Start::Journal {
            with.start = Start::Check;
        }
        if looks && fresh && with.like.is_empty() {
            with.like = here_already(&shared, swarm, &info, &with.chosen, &with.off).await;
        }
        let _turn = match reads || with.start != Start::Journal || !with.like.is_empty() {
            true => Some(turn(shared.reading.clone(), &with.off).await?),
            false => None,
        };
        tokio::task::spawn_blocking(move || open(info, with)).await.map_err(|_| no_thread())?
    })
}

/// Opens the disk of a torrent, on a thread that may wait.
fn open(info: Arc<Info>, with: Open) -> io::Result<(Disk, Bitfield, Option<Check>)> {
    let Open { swarm, dir, state, mut start, folder, chosen, events, disk, off, heard, behind, had, whole, mark, like } =
        with;
    // Asked here, on the thread that opens it and at the moment it does: which is
    // after its turn has come to be read, if it waited for one, and not when it
    // was added.
    let journal = journal_path(&state, &swarm);
    if had && disk::none_there(&dir, &info, folder, &journal)? {
        return Err(io::Error::new(io::ErrorKind::NotFound, disk::FILES_AWAY));
    }
    let report = move |done| match done {
        // How far it has come is said to whoever is listening, and not waited with.
        Done::Checking { .. } if heard => drop(events.try_send(Event::Disk(disk, done))),
        Done::Checking { .. } => {}
        // Said by whoever asked the disk something, which is the torrent itself, as
        // likely as not, and is not to wait: it is told by one that may.
        Done::Unbegun(why) => match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let events = events.clone();
                drop(runtime.spawn(async move { events.send(Event::Disk(disk, Done::Failed(why))).await }));
            }
            Err(_) => drop(events.blocking_send(Event::Disk(disk, Done::Failed(why)))),
        },
        done => drop(events.blocking_send(Event::Disk(disk, done))),
    };
    let apart = apart(&info, &chosen);
    // What is here already of its files is put where they go, and they are read then
    // as files found there are: what is right of them is here, whatever they were
    // taken for.
    let unread = disk::unread_mark(&journal);
    if !like.is_empty() {
        // Nothing is put anywhere that the torrent's files may not be.
        disk::kept_elsewhere(&dir, &journal)?;
        // Written down first that they are to be read, and until they have been: a
        // run that ends in between reads them, and does not fetch over them.
        disk::mark_unread(&journal)?;
        report(Done::Checking { done: 0, of: info.piece_count() });
        match disk::bring(&dir, &info, folder, &journal, &apart, &like, &off)? {
            // Nothing came of it: it is as it would have been.
            0 => drop(std::fs::remove_file(&unread)),
            _ if start == Start::Journal => start = Start::Check,
            _ => {}
        }
    }
    let opened =
        Disk::open_marking(&dir, &journal, info, swarm, start, folder, &apart, &off, report, behind, whole, mark)?;
    // Read, and written down as what it was found to be.
    if start != Start::Journal {
        let _ = std::fs::remove_file(&unread);
    }
    Ok(opened)
}

/// How much each file of a torrent is wanted, from what was said of them. The filler
/// after a file is there to end its last piece, and is wanted as much as that file is,
/// whatever is said of it: so the piece is whole when the file is wanted, and a torrent
/// of which everything is wanted has every piece of it.
fn wanted(info: &Info, chosen: &Wanted) -> Vec<u8> {
    let files = info.files.len();
    let mut each = match chosen {
        Wanted::Each(each) if each.len() == files => each.iter().map(|wanted| (*wanted).min(HIGHEST)).collect(),
        Wanted::Only(only) => {
            let mut each = vec![SKIP; files];
            for file in only.iter().filter(|file| (**file as usize) < files) {
                each[*file as usize] = NORMAL;
            }
            each
        }
        _ => vec![NORMAL; files],
    };
    // Filler before any file is as the first file after it.
    let first = info.files.iter().zip(&each).find(|(file, _)| !file.padding).map_or(NORMAL, |(_, wanted)| *wanted);
    let mut before = first;
    for (wanted, file) in each.iter_mut().zip(&info.files) {
        if file.padding {
            *wanted = before;
        } else {
            before = *wanted;
        }
    }
    each
}

/// Of each file whether it is not wanted, for the disk: which writes nothing of such.
fn apart(info: &Info, chosen: &Wanted) -> Vec<bool> {
    wanted(info, chosen).iter().zip(&info.files).map(|(wanted, file)| *wanted == SKIP && !file.padding).collect()
}

impl Client {
    pub async fn start(mut config: Config) -> io::Result<Client> {
        // One that does not say what it is, is called nothing where peers greet.
        if config.nameless {
            config.torrent.client.clear();
            if let Some(dht) = &mut config.dht {
                dht.nameless = true;
            }
        }
        // Nobody could be gone to at all: said now, and not found out of every peer.
        if config.proxy.is_some() && config.transport == Transport::Utp {
            let why = "peers are to be gone to over uTP alone, and through a proxy, which has no way over uTP";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        }
        let net = Net::of(config.only_by.as_deref());
        let began = Instant::now();
        let beat = Beat::new(began, config.sparing);
        // The sockets peers come to. Under the rule of one network they are of that
        // network as it is now, and while it is away there are none, which is no
        // reason for there to be no client: they are made when it is there. That
        // they cannot be had while it is there is as much a reason as ever.
        let first = match sockets(&config, &net, config.listen.port()).await {
            Ok(first) => first,
            Err(_) if net.there() == Some(false) => Sockets::default(),
            Err(error) => return Err(error),
        };
        let one_made = first.listener.as_ref().or(first.listener6.as_ref());
        let made_of = one_made.and_then(|_| net.now());
        let port = match (one_made, config.listen.port()) {
            (Some(listener), _) => listener.local_addr()?.port(),
            // Whichever is free, where none was asked for and none could be had yet.
            (None, 0) => std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port(),
            (None, port) => port,
        };
        let random = chance().to_le_bytes();
        let more = chance().to_le_bytes();
        let random: [u8; 12] = std::array::from_fn(|at| {
            // Letters and digits: some trackers will have nothing else in an id.
            let byte = if at < 8 { random[at] } else { more[at - 8] };
            b"0123456789abcdefghijklmnopqrstuvwxyz"[(byte % 36) as usize]
        });
        let peer_id = match config.nameless {
            false => PeerId::ours(*b"BS", *b"0200", random),
            // Nobody's mark: letters and digits all through.
            true => PeerId(std::array::from_fn(|at| match at {
                0..12 => random[at],
                _ => b"0123456789abcdefghijklmnopqrstuvwxyz"[(chance() % 36) as usize],
            })),
        };
        let torrents: Arc<Mutex<HashMap<[u8; 20], mpsc::Sender<Event>>>> = Arc::default();
        // The node of the DHT is at the same port, over UDP: a peer is told of the one
        // port, and a router that lets the one through lets the other. uTP goes by the
        // same socket. Where there is to be a node, or uTP is all peers are gone to
        // by, there is that socket or no client; where it would be for uTP beside
        // TCP and cannot be had, there is no uTP. Under the rule of one network there
        // is what was asked for, with a socket to it whenever that network is there.
        let wants_utp = config.transport != Transport::Tcp;
        let Sockets { listener, udp, listener6, udp6 } = first;
        let has_udp = if net.only() { config.dht.is_some() || wants_utp } else { udp.is_some() };
        let utp = wants_utp && has_udp;
        // Over IPv6 peers come to the same port, which is the one they are told of,
        // at sockets of its own that hear nothing else: so what comes over IPv4 is
        // as it was. Over uTP likewise, where that is spoken, and to the node of the
        // DHT there is over IPv6, which is another. All of it or none of it: one told of the port
        // comes by whichever way it has. Where it cannot be had there is none.
        let ipv6 =
            if net.only() { over_ipv6(config.listen.ip(), config.listen6).is_some() } else { listener6.is_some() };
        let has_udp6 = if net.only() { ipv6 && (utp || config.dht.is_some()) } else { udp6.is_some() };
        let listener = Arc::new(Listener::of(listener));
        let listener6 = ipv6.then(|| Arc::new(Listener::of(listener6)));
        let udp_held = has_udp.then(|| Arc::new(udp.map_or_else(|| Udp::none(false), Udp::of)));
        let udp6_held = has_udp6.then(|| Arc::new(udp6.map_or_else(|| Udp::none(true), Udp::of)));
        let mut node = None;
        let mut to_the_node = None;
        if let (Some(dht), Some(socket)) = (config.dht.clone(), &udp_held) {
            let torrents = torrents.clone();
            let found = move |swarm: [u8; 20], found: Found| {
                let torrent = torrents.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&swarm).cloned();
                if let Some(torrent) = torrent {
                    let _ = torrent.try_send(Event::Dht(found));
                }
            };
            let (packets, coming) = mpsc::channel(1024);
            to_the_node = Some(packets);
            let (trust, beat) = (config.torrent.trust, beat.clone());
            let newer = udp6_held.clone();
            node = Some(dht::start(socket.clone(), newer, net.clone(), coming, dht, trust, beat, found).await?);
        }
        let (came_over_utp, mut coming_over_utp) = mpsc::channel(CAME_OVER_UTP);
        // Those kept out are not answered over uTP either, from the first packet.
        let kept_out = watch::Sender::new(config.kept_out.clone());
        let out = || Some(kept_out.subscribe());
        let udp6 = udp6_held.clone().map(|socket| {
            utp::Socket::start_keeping_out(socket, utp, to_the_node.clone(), came_over_utp.clone(), out())
        });
        let udp = udp_held
            .clone()
            .map(|socket| utp::Socket::start_keeping_out(socket, utp, to_the_node, came_over_utp, out()));
        // Through a proxy nobody is gone to over uTP, there being no way through it
        // for that; nor then through a hole in its router, which is made over uTP.
        let proxy = config.proxy.clone().map(Arc::new);
        // And trackers through the same, or as they are asked apart from peers.
        let trackers_through = match &config.trackers_by {
            TrackersBy::AsPeers => proxy.clone(),
            TrackersBy::Directly => None,
            TrackersBy::Proxy(theirs) => Some(Arc::new(theirs.clone())),
        };
        let going = Going {
            tcp: config.transport != Transport::Utp,
            utp: udp.as_ref().filter(|_| utp && proxy.is_none()).map(|socket| socket.dialer().with(udp6.as_ref())),
            proxy,
            net: net.clone(),
            dscp: config.dscp,
        };
        let (commands, node) = match node {
            Some(node) => (Some(node.commands), Some((node.known, node.id, node.task))),
            None => (None, None),
        };
        let dht_answers = config.dht.as_ref().is_some_and(|dht| !dht.read_only);
        // Local discovery is one more way to hear of peers: where its socket cannot be
        // had (no network, a system that will not share the port), there is none, and
        // the client is a client all the same. Nor is there any where everything goes
        // by one network: the wire this machine is on is told nothing then.
        let lsd = config.lsd.filter(|_| !net.only());
        let local = lsd.and_then(|lsd| by_the_way_peers_come(lsd, config.listen.ip())).and_then(|lsd| {
            let torrents = torrents.clone();
            let found = move |swarm: [u8; 20], peer: SocketAddr| {
                let torrent = torrents.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&swarm).cloned();
                if let Some(torrent) = torrent {
                    let _ = torrent.try_send(Event::Local(peer));
                }
            };
            lsd::start(lsd, config.torrent.trust, port, found).ok()
        });
        let (to_the_network, local) = local.unzip();
        // The router is asked to let in what comes to the port: peers, and over UDP
        // whoever asks the node of the DHT, if it is one that answers.
        let forward =
            config.forward.and_then(|forward| to_where_peers_come(forward, config.listen.ip())).map(|forward| {
                portmap::start(net.clone(), forward, config.torrent.trust, port, dht_answers || utp, beat.clone())
            });
        let limits = Pair::new(config.limits);
        let shared = Arc::new(Shared {
            peer_id,
            port,
            key: chance() as u32,
            config,
            torrents,
            named: Mutex::default(),
            dht: commands,
            dht_answers,
            lsd: to_the_network,
            going,
            trackers_through,
            holes: Mutex::default(),
            in_the_open: Mutex::default(),
            limits,
            fetching: AtomicUsize::new(0),
            own: Mutex::default(),
            began,
            beat,
            reading: Arc::new(Semaphore::new(READ_AT_ONCE)),
            no_later: watch::Sender::new(None),
            parting: Mutex::default(),
            kept_out,
            peers: Arc::default(),
            room_for: Mutex::new(None),
            wanting: AtomicUsize::new(NOBODY_WANTS),
            turns: Mutex::default(),
        });
        // The node of the DHT is told where we are seen from outside, as that comes to
        // be known and when it is another (`for_the_node`). Told again and again,
        // which is nothing to a node that goes by a number of that address already;
        // and by one that holds no client here that would be gone otherwise.
        if shared.dht.is_some() {
            let shared = Arc::downgrade(&shared);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(SEEN_TOLD_EVERY).await;
                    let Some(shared) = shared.upgrade() else { return };
                    let Some(dht) = shared.dht.as_ref().filter(|dht| !dht.is_closed()) else { return };
                    let believed = shared.own().believed(shared.now());
                    // What a tracker and peers say together, and either through a proxy.
                    let hidden = shared.going.proxy.is_some() || shared.trackers_through.is_some();
                    if let Some(ip) = for_the_node(&believed, hidden) {
                        let _ = dht.try_send(Command::SeenAt(ip));
                    }
                }
            });
        }
        // What the router says is its outside address is one we are seen at, for as
        // long as it says so and lets peers in: said again before it would be
        // forgotten, and taken back when it says another, or none.
        if let Some(forward) = &forward {
            let (shared, mut state) = (shared.clone(), forward.state.clone());
            tokio::spawn(async move {
                loop {
                    let address = state.borrow_and_update().and_then(|forwarded| forwarded.address);
                    shared.own().router(address.map(IpAddr::V4), shared.now());
                    tokio::select! {
                        changed = state.changed() => if changed.is_err() {
                            return;
                        },
                        () = tokio::time::sleep(ROUTER_SAID_AGAIN) => {}
                    }
                }
            });
        }
        // Under the rule of one network, the sockets peers come to are of that network
        // as it was when they were made. It is looked at again and again, and when it
        // is another than it was, or gone, they are let go, so that nothing is heard
        // or said by what is left of it; and made anew, at the same port, when it is
        // there. By one that holds no client here that would be gone otherwise.
        let watching = net.only().then(|| {
            let (net, config, held) = (net.clone(), shared.config.clone(), Arc::downgrade(&shared));
            let sockets_held = (listener.clone(), listener6.clone(), udp_held, udp6_held);
            tokio::spawn(async move {
                let (listener, listener6, udp, udp6) = sockets_held;
                let mut made_of = made_of;
                loop {
                    tokio::time::sleep(NETWORK_LOOKED_AT_EVERY).await;
                    if held.strong_count() == 0 {
                        return;
                    }
                    let now = net.now();
                    if now == made_of {
                        continue;
                    }
                    let put = |new: Sockets| {
                        listener.put(new.listener);
                        listener6.iter().for_each(|held| held.put(None));
                        udp.iter().for_each(|held| held.put(None));
                        udp6.iter().for_each(|held| held.put(None));
                        if let (Some(held), Some(new)) = (&listener6, new.listener6) {
                            held.put(Some(new));
                        }
                        if let (Some(held), Some(new)) = (&udp, new.udp) {
                            held.put(Some(new));
                        }
                        if let (Some(held), Some(new)) = (&udp6, new.udp6) {
                            held.put(Some(new));
                        }
                    };
                    put(Sockets::default());
                    made_of = None;
                    if now.is_none() {
                        continue;
                    }
                    // Whoever reads the old ones lets go of them at its next turn, and
                    // the port is free to be had again from then.
                    tokio::time::sleep(LET_GO_WITHIN).await;
                    if let Ok(new) = sockets(&config, &net, port).await {
                        put(new);
                        made_of = now;
                    }
                }
            })
        });
        let greetings = Arc::new(Semaphore::new(GREETINGS_AT_ONCE));
        let greeting = Greeting::default();
        let accepting = tokio::spawn({
            let shared = shared.clone();
            let dscp = shared.config.dscp;
            // What goes back to one that came is marked as what goes to one gone to.
            let marked = move |(stream, addr): (tokio::net::TcpStream, SocketAddr)| {
                crate::net::mark(&stream, dscp);
                (Stream::Tcp(stream), addr)
            };
            async move {
                loop {
                    let came = tokio::select! {
                        came = listener.accept() => came.map(marked),
                        came = came_to(listener6.as_deref()) => came.map(marked),
                        // Those over uTP are known by now to be where they say.
                        Some((stream, addr)) = coming_over_utp.recv() => Ok((Stream::Utp(stream), addr)),
                    };
                    let Ok((stream, addr)) = came else {
                        // Out of sockets, most likely: there will be some again.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    // One that is kept out is not heard so far as to say who it is.
                    if shared.keeps_out(addr.ip()) {
                        continue;
                    }
                    let Ok(turn) = greetings.clone().try_acquire_owned() else { continue };
                    let Some(one) = greeting.one_more(addr.ip(), GREETINGS_FROM_ONE) else { continue };
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        // One that comes hidden names its torrent by a hash of its hash.
                        let which = |name: &[u8; 20]| shared.named().get(name).copied();
                        let greeted = peer::greeted(stream, shared.config.encryption, which).await;
                        drop((turn, one));
                        let Ok((stream, theirs)) = greeted else { return };
                        let torrent = shared.torrents().get(&theirs.info_hash).cloned();
                        if let Some(torrent) = torrent {
                            let _ = torrent.try_send(Event::Came { stream, theirs, addr });
                        }
                    });
                }
            }
        });
        let (dht, dht_task) = match node {
            Some((known, id, task)) => (Some((known, id)), Some(task)),
            None => (None, None),
        };
        let forwarded = forward.as_ref().map(|forward| forward.state.clone());
        let closing = tokio::sync::Mutex::new(Closing { dht: dht_task, forward, udp, udp6 });
        Ok(Client { shared, accepting, watching, dht, lsd: local, forwarded, utp, ipv6, closing })
    }

    /// Whether the one network everything goes by is there ([`Config::only_by`]), as it
    /// was a moment ago: while it is not, nothing is sent and nobody can come. Nothing,
    /// where there is no such rule.
    pub fn only_by_there(&self) -> Option<bool> {
        self.shared.going.net.there()
    }

    /// Whether peers can come over IPv6 as well as over IPv4, at the same port: it
    /// was asked for, and this machine has it. Over uTP too, where that is spoken.
    pub fn ipv6(&self) -> bool {
        self.ipv6
    }

    /// Whether the network this machine is on is told of the torrents here and listened
    /// to: it was asked for, and its socket could be had.
    pub fn local_discovery(&self) -> bool {
        self.lsd.is_some()
    }

    /// Whether peers can come and be gone to over uTP: it was asked for, and the socket
    /// over UDP at the port peers come to could be had.
    pub fn utp(&self) -> bool {
        self.utp
    }

    /// Whether the router lets peers in, and what it says of itself: nothing while it
    /// is being asked, where it would not, and where it was not asked.
    pub fn forwarded(&self) -> Option<Forwarded> {
        self.forwarded.as_ref().and_then(|state| *state.borrow())
    }

    /// The nodes of the DHT that are known, if there is a node here.
    pub fn dht_nodes(&self) -> Option<usize> {
        self.dht.as_ref().map(|(known, _)| *known.borrow())
    }

    /// The number the node of the DHT goes by, if there is a node here: one kept from
    /// another time or made by chance, until we are known to be seen at an address of
    /// the internet, and from then one made from that address (BEP 42).
    pub fn dht_id(&self) -> Option<[u8; 20]> {
        self.dht.as_ref().map(|(_, id)| *id.borrow())
    }

    /// Closes the port, tells the router that let peers in that we are done, and writes
    /// down the nodes of the DHT that are known for another time. Dropping a client
    /// closes the port, and tells and writes nothing. Once closed, it is of no use but
    /// to say what it was: torrents in it are to be stopped first.
    pub async fn close(&self) {
        self.close_within().await;
    }

    /// What can wait is done together from now, this long from one time to the next
    /// (and no longer than a quarter of an hour, however long is said: what can wait
    /// cannot wait for ever); or, with none, each thing when it is due, as it is
    /// unless this is said. For a
    /// phone, whose radio is awake for some seconds after anything at all is sent: it
    /// is those seconds that cost, and a hundred small things said in one breath wake
    /// it once.
    ///
    /// What can wait: a tracker asked again by a torrent that fetches no more, such a
    /// torrent looked for in the DHT again, the node of the DHT asking who is still
    /// there and who else there is, the router asked again for what it gave. Nothing
    /// is asked sooner than it may be for that, nor does what a router gave run out.
    /// What cannot wait does not: a torrent that is still fetching waits for nothing,
    /// and what a tracker is told when a torrent starts, is whole or stops is told
    /// then. What is waited for already is waited for as it was.
    ///
    /// What others say wakes a radio as well, and is theirs to say when they will:
    /// a node of the DHT that answers is asked all day (`DhtConfig::read_only`).
    pub fn spare(&self, every: Option<Duration>) {
        self.shared.beat.set(every);
    }

    /// From now, nothing of the network is waited for longer than this, by one that
    /// has no time to speak of: a tracker to hear that a torrent stopped, of every
    /// torrent that stops or is stopping already, and the router to hear we are done
    /// ([`Client::close`]). They are told all the same, and hear if the client is
    /// there long enough after. What is written is made safe as ever, however long
    /// that is. The sooner of the two holds, said twice.
    pub fn hurry(&self, within: Duration) {
        // Longer than there is a moment for is as long as it takes: what was said
        // before holds.
        let Some(by) = Instant::now().checked_add(within) else { return };
        self.shared.no_later.send_modify(|no_later| *no_later = Some(no_later.map_or(by, |was| was.min(by))));
    }

    async fn close_within(&self) {
        self.accepting.abort();
        if let Some(watching) = &self.watching {
            watching.abort();
        }
        if let Some(lsd) = &self.lsd {
            lsd.abort();
        }
        let mut closing = self.closing.lock().await;
        if let Some(forward) = closing.forward.take() {
            forward.stop_by(self.shared.no_later.subscribe()).await;
        }
        if let (Some(commands), Some(task)) = (&self.shared.dht, closing.dht.as_mut()) {
            let _ = commands.send(Command::Stop).await;
            let _ = task.await;
            closing.dht = None;
        }
        // Whoever is spoken with over uTP is told there is no such connection any more.
        if let Some(udp) = closing.udp.take() {
            udp.stop().await;
        }
        if let Some(udp) = closing.udp6.take() {
            udp.stop().await;
        }
    }

    /// How fast, at the most, for all the torrents together: from now, for what is
    /// waiting its turn as for what comes after.
    pub fn set_limits(&self, limits: SpeedLimits) {
        self.shared.limits.set(limits);
    }

    /// Those kept out, from now, in place of whoever was: nobody is gone to at such
    /// an address and nobody that comes from one is heard, by any torrent, and each
    /// torrent parts within a second from those of its peers that are at one. It is
    /// peers that are kept out: a tracker or a web server a torrent names is asked
    /// wherever it is, and the node of the DHT speaks with whoever speaks to it.
    pub fn keep_out(&self, out: KeptOut) {
        self.shared.kept_out.send_replace(Arc::new(out));
    }

    /// Those kept out.
    pub fn kept_out(&self) -> Arc<KeptOut> {
        self.shared.kept_out.borrow().clone()
    }

    pub fn limits(&self) -> SpeedLimits {
        self.shared.limits.limits()
    }

    /// The port peers come to.
    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// The addresses we are seen at from outside, as far as is known: IPv4 first, and
    /// of each kind the one most say first. The router's word for its own address, a
    /// tracker's for where it saw us (BEP 24), that of two peers on two networks
    /// (`yourip`), and where a connection of ours came back to us. A peer said to be
    /// at the one the router names, at the port peers come to, is not gone to, nor is
    /// the very place a connection came back from: it is us. What a tracker and peers
    /// say is for showing, and nobody is passed over on their word.
    pub fn own_addresses(&self) -> Vec<OwnAddress> {
        self.shared.own().believed(self.shared.now())
    }

    /// How many peers were not gone to, being ourselves.
    pub fn peers_passed_over(&self) -> u64 {
        self.shared.own().passed_over()
    }

    /// The router lets peers in and has not said at what address. It may not have been
    /// heard, and peers come all the same; or it will not say, as one does whose
    /// outside address is not of the internet, behind another router, a provider's as
    /// a rule: nobody on the internet can come to us then, whatever it lets in,
    /// unless that other lets the port in as well. Behind another it is for certain
    /// where it says an address that is not of the internet ([`OwnAddress::outer`]).
    pub fn router_hides_its_address(&self) -> bool {
        self.forwarded().is_some_and(|forwarded| forwarded.address.is_none())
    }

    pub fn peer_id(&self) -> PeerId {
        self.shared.peer_id
    }

    /// Adds a torrent and starts it. With [`Start::Check`] this is as long as reading
    /// all its files takes. One known only by its hash is started at once, and is asked
    /// of peers.
    pub async fn add(&self, add: Add) -> Result<Handle, Error> {
        let Add {
            info,
            info_hash,
            name,
            trackers,
            dir,
            state,
            start,
            folder,
            peers,
            named_peers,
            web_seeds,
            limits,
            files,
            quiet,
            had,
            super_seed,
        } = add;
        let limits = Through::of(self.shared.limits.clone(), Pair::new(limits));
        let its_own = limits.torrent.clone();
        // Those a web server can be asked at, each once, and no more than so many: a
        // torrent may name as many as it likes.
        let mut seeds: Vec<WebSeed> = Vec::new();
        for url in web_seeds {
            if WebSeed::is_one(&url, &self.shared.config) {
                WebSeed::take(&mut seeds, url);
            }
        }
        // Among peers, at trackers and in the DHT one of the second version only goes
        // by the first twenty bytes of its longer hash (BEP 52).
        let (swarm, only_v2) = (info_hash.id(), info_hash.v1().is_none());
        // One of the second version only that is given by its description, without
        // what its pieces are to hash to: that is asked of its peers, as it is of one
        // known by a link, or was kept from when it was. Of no other kind.
        // It is the torrent the hash says, or it is not taken: what peers give after
        // it is held against the roots it has, and against nothing else. One whose
        // files are each no more than a piece has it all, and is as one given whole.
        let (mut info, mut given) = (info, None);
        if let Some(bare) = info.as_ref().filter(|info| !checked(info, only_v2)) {
            let wanted = bare.layers_wanted().filter(|_| only_v2).ok_or(Error::OnlyV2)?;
            if info_hash.v2() != Some(hash::sha256(&bare.raw)) {
                return Err(Error::NotItsHash);
            }
            let mut whole = Info::clone(bare);
            match wanted.is_empty() && whole.take_layers(&BTreeMap::new()) {
                true => info = Some(Arc::new(whole)),
                false => given = Some(whole),
            }
        }
        let (events, coming) = mpsc::channel(EVENTS);
        {
            let mut torrents = self.shared.torrents();
            if torrents.contains_key(&swarm) {
                return Err(Error::AlreadyHere);
            }
            torrents.insert(swarm, events.clone());
        }
        // One that has to do with nobody is not known by the name one that comes
        // hidden asks for it by: it is not here, to whoever asks.
        if !quiet {
            self.shared.named().insert(mse::named(&swarm), swarm);
        }
        // What it is, from the file it was added by or from what peers gave another time;
        // and with that, its disk.
        let off = Arc::new(Off::default());
        let looks = self.shared.config.here_already && !quiet && !had;
        let (preallocate, mark) = (self.shared.config.preallocate, self.shared.config.mark_unfinished);
        let opening = {
            let (dir, state, events, chosen) = (dir.clone(), state.clone(), events.clone(), files.clone());
            let (off, behind, bare) = (off.clone(), limits.disk.clone(), given.is_some());
            let (reading, runtime) = (self.shared.reading.clone(), tokio::runtime::Handle::current());
            tokio::task::spawn_blocking(move || {
                // Of one given by its description, what was kept with what its
                // pieces are to hash to is this torrent or nothing: the description
                // that is here need not be one that would be asked of peers.
                let kept = || match bare {
                    true => kept_torrent(&state, &swarm, info_hash),
                    false => kept_description(&state, &swarm, info_hash),
                };
                let info = info.filter(|info| checked(info, only_v2)).or_else(|| kept().map(Arc::new));
                let Some(info) = info.filter(|info| checked(info, only_v2)) else { return Ok(None) };
                // Files that are read behind the torrent are heard of as they are:
                // it is there to hear. Otherwise nobody is, until it is added.
                // Files that were put where its own go, by a run that ended before
                // they were read against its hashes: they are read now, behind it,
                // and not fetched over. Not of one that has to do with nobody.
                let journal = journal_path(&state, &swarm);
                // Nor with none of its files there: there is nothing to read, and if
                // pieces are written down, that is for the opening to say.
                let unread = !quiet
                    && start == Start::Journal
                    && disk::unread_mark(&journal).exists()
                    && !disk::none_there(&dir, &info, folder, &journal).unwrap_or(true);
                let start = if unread { Start::CheckInBackground } else { start };
                let heard = start == Start::CheckInBackground;
                // One that has nothing yet is looked for what is here already of its
                // files, which is not this thread's to wait for: nor whoever adds it,
                // where its files are read behind it. That it could not be looked at
                // is for the opening of it to say.
                let fresh = looks
                    && start == Start::Journal
                    && disk::nothing_yet(&dir, &journal, &info, &swarm, folder).unwrap_or(false);
                let (like, whole) = (Vec::new(), preallocate);
                let with = Open {
                    swarm,
                    dir,
                    state,
                    start,
                    folder,
                    chosen,
                    events,
                    disk: 0,
                    off,
                    heard,
                    behind,
                    had,
                    whole,
                    mark,
                    like,
                };
                if fresh {
                    return Ok(Some((info, Opened::Fresh(with))));
                }
                if heard {
                    return Ok(Some((info, Opened::Later(with))));
                }
                // Files that are read through before it is added are read in their turn
                // among the torrents of the client, as those read behind one are:
                // whoever adds it waits for that as for the reading. Not one of which
                // it is not known what it is, which has nothing to read and is to ask.
                let _turn = (start == Start::Check).then(|| runtime.block_on(reading.acquire_owned()));
                let opened = open(info.clone(), with);
                opened.map(|(disk, have, check)| Some((info, Opened::Now(disk, have, check))))
            })
        };
        let no_thread = || io::Error::other("the disk's thread could not be started");
        let opened = match opening.await {
            Ok(Ok(Some((info, Opened::Fresh(mut with))))) => {
                with.like = here_already(&self.shared, swarm, &info, &with.chosen, &with.off).await;
                if with.like.is_empty() {
                    // Nothing of it is here: it is opened as it would have been.
                    let opened = info.clone();
                    let now = tokio::task::spawn_blocking(move || open(opened, with)).await;
                    now.map_err(|_| no_thread())
                        .flatten()
                        .map(|(disk, have, check)| Some((info, Opened::Now(disk, have, check))))
                } else {
                    // Something is, or its files were to be read behind it: they are.
                    with.heard = true;
                    Ok(Some((info, Opened::Later(with))))
                }
            }
            Ok(opened) => opened,
            Err(_) => Err(no_thread()),
        };
        let (mut check, mut checking) = (None, None);
        let what = match opened {
            Ok(Some((info, Opened::Now(disk, have, found)))) => {
                check = found.map(Arc::new);
                What::Here(Box::new(Whole::new(&self.shared, info, disk, &have, &files, super_seed)))
            }
            // Its files are read from now, behind it: it is as one whose description
            // has just come, and goes on from there when they have been.
            // (One that was fresh is by now one or the other of these.)
            Ok(Some((info, Opened::Later(with) | Opened::Fresh(with)))) => {
                checking = Some((0, info.piece_count()));
                let (opened, off) = (info.clone(), with.off.clone());
                let opening = match looks {
                    // Looked for what is here already of its files, if it has nothing
                    // yet and was not looked for: behind it, as they are read.
                    true => in_turn_with_what_is_here(self.shared.clone(), true, true, || Ok(()), opened, with),
                    false => in_turn(&self.shared.reading, &off, true, || Ok(()), move || open(opened, with)),
                };
                What::Opening(info, opening)
            }
            Ok(None) => {
                let fetch = Fetch::new(info_hash, &self.shared.config.torrent.client, Some(self.shared.port));
                What::Asking(if given.is_some() { fetch.described() } else { fetch })
            }
            Err(error) => {
                self.shared.forget(&swarm);
                return Err(error.into());
            }
        };
        // What it is called is what its description calls it, whatever the link said.
        let name = match &what {
            What::Here(whole) => Some(whole.info.name.clone()),
            What::Opening(info, _) => Some(info.name.clone()),
            _ => name,
        };
        let (left, whole, wants_no_more) = match &what {
            What::Here(whole) => (whole.missing, whole.torrent.have().all(), whole.torrent.is_finished()),
            _ => (LEFT_UNKNOWN, false, false),
        };
        let (counters_out, counters_in) = watch::channel(Counters { uploaded: 0, downloaded: 0, left });
        let phase = match () {
            () if whole => Phase::Whole,
            () if wants_no_more => Phase::Paused,
            () => Phase::Fetching,
        };
        let (phase_out, phase_in) = watch::channel(phase);
        let (stats_out, stats_in) = watch::channel(Stats::default());

        let ours = (swarm, self.shared.peer_id, self.shared.port, self.shared.key);
        let found = events.clone();
        let found = move |peers| drop(found.try_send(Event::Found(peers)));
        let config = &self.shared.config;
        let way = Way {
            proxy: self.shared.trackers_through.clone(),
            net: self.shared.going.net.clone(),
            local: config.local_trackers,
            trust: config.torrent.trust,
            tiers: config.tracker_tiers,
            beat: self.shared.beat.clone(),
            nameless: config.nameless,
            seen: Some(Arc::new({
                let shared = self.shared.clone();
                move |ip| shared.own().tracker(ip, shared.now())
            })),
        };
        let mut its_trackers = Trackers::new(ours, counters_in, phase_in, found, way);
        // One that has to do with nobody has no trackers to ask.
        if !quiet {
            // What was left telling these that it stopped tells them no more, before
            // they are told it started.
            self.shared.parting().here_again(&swarm, trackers.iter().flatten());
            its_trackers.add(trackers);
        }

        let decoder = match &what {
            What::Here(whole) => Decoder::for_pieces(whole.info.piece_count()),
            _ => Decoder::new(BEFORE_IT_IS_KNOWN),
        };
        let mut running = Running {
            fetching: Fetching { shared: self.shared.clone(), counted: false },
            shared: self.shared.clone(),
            limits,
            chosen: files,
            order: Order::Rarest,
            decoder,
            what,
            name,
            _storage: crate::storage::Bound::of(&dir),
            dir,
            state,
            start,
            folder,
            had,
            super_seed,
            swarm,
            only_v2,
            undescribed: None,
            events: events.clone(),
            lines: HashMap::new(),
            next_key: 0,
            began: Instant::now(),
            known: VecDeque::new(),
            hearsay: VecDeque::new(),
            queued: HashSet::new(),
            tried: HashMap::new(),
            banned: HashSet::new(),
            kept_out: self.shared.kept_out.subscribe(),
            gone: VecDeque::new(),
            dialing: HashMap::new(),
            error: None,
            last_parting: None,
            parting_within: None,
            rates: Rates::default(),
            disk: 0,
            off,
            told: checking.is_some(),
            quiet,
            checking,
            again: false,
            check,
            moving: None,
            removing: None,
            unopened: None,
            before: Before::default(),
            stats: stats_out,
            phase: phase_out,
            counters: counters_out,
            trackers: its_trackers,
            came_forward: VecDeque::new(),
            readers: Readers::default(),
            seeds,
            forget_owed: false,
            network_owed: false,
            vouched: HashSet::new(),
            searched_at: None,
            search_again: None,
            said: false,
            searched: None,
            search_soon: SEARCHED_OF_NOBODY,
            waits: false,
        };
        // The description it was given by is all that a link would have had fetched:
        // the rest is asked for from here.
        if let Some(info) = given.filter(|_| matches!(running.what, What::Asking(_))) {
            let raw = info.raw.clone();
            running.described_as(info, raw);
        }
        // How it stands is known from the start, not from the first second on.
        running.tell();
        let _ = events.try_send(Event::Found(peers));
        // Those known by a name are looked up, each by itself and none for long: what
        // a name is found to be is somewhere to go, on the word of whoever gave the
        // name. Not where a proxy is to look names up: whoever answers for the name
        // would learn from here that it was asked for.
        let asked_here = !quiet && !self.shared.going.proxy.as_deref().is_some_and(|proxy| proxy.names);
        for name in named_peers.into_iter().filter(|_| asked_here).take(MOST_NAMED) {
            let (events, net) = (events.clone(), self.shared.going.net.clone());
            tokio::spawn(async move {
                // Where everything goes by one network, when that network is there
                // and not before: a name is not asked after while it is away, and is
                // not forgotten for that either, nor for its going away as it was asked.
                let found = loop {
                    tokio::select! {
                        () = net.when_there() => {}
                        () = events.closed() => return,
                    }
                    match tokio::time::timeout(NAMED_WITHIN, net.names(name.clone())).await {
                        Ok(Ok(found)) => break found,
                        Ok(Err(error)) if net.only() && error.kind() == io::ErrorKind::NotConnected => {}
                        _ => return,
                    }
                };
                let _ = events.send(Event::Found(found.into_iter().take(ADDRESSES_OF_A_NAME).collect())).await;
            });
        }
        let task = tokio::spawn(running.run(coming));
        Ok(Handle { stats: stats_in, events, task, limits: its_own })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.accepting.abort();
        if let Some(watching) = &self.watching {
            watching.abort();
        }
        if let Some(task) = &self.closing.get_mut().dht {
            task.abort();
        }
        if let Some(task) = &self.lsd {
            task.abort();
        }
    }
}

/// Who is told which of a torrent's files are still where they were, of those that
/// were to be there no more.
type Left = oneshot::Sender<Result<Vec<PathBuf>, String>>;

/// What is said of the trackers of a torrent that has to do with nobody.
const QUIET: &str = "the torrent has to do with nobody as it stands, and has no trackers";

/// What is wanted of a torrent's trackers.
pub(crate) enum OfTrackers {
    Add(Vec<Vec<String>>),
    Remove(Vec<String>),
    /// This one is put in that tier, counted from 0 as the tiers stand.
    Tier(String, usize),
    Now,
    /// This one is asked now, and no other.
    One(String),
}

/// A torrent that is running.
pub struct Handle {
    stats: watch::Receiver<Stats>,
    events: mpsc::Sender<Event>,
    task: JoinHandle<()>,
    limits: Arc<Pair>,
}

impl Handle {
    /// How it stands now. Told anew every second, and at once when the torrent is whole.
    pub fn stats(&self) -> Stats {
        self.stats.borrow().clone()
    }

    /// Waits until how it stands has been told anew.
    pub async fn changed(&mut self) -> Stats {
        let _ = self.stats.changed().await;
        self.stats.borrow_and_update().clone()
    }

    /// Waits until it is known what the torrent is: at once, for one added by its file.
    pub async fn described(&mut self) -> Result<(), String> {
        self.until(|stats| stats.described).await
    }

    /// Waits until everything wanted is here; or until the torrent has stopped for good,
    /// with why.
    pub async fn finished(&mut self) -> Result<(), String> {
        self.until(|stats| stats.finished).await
    }

    async fn until(&mut self, it_is: impl Fn(&Stats) -> bool) -> Result<(), String> {
        loop {
            {
                let stats = self.stats.borrow_and_update();
                if let Some(error) = &stats.error {
                    return Err(error.clone());
                }
                if it_is(&stats) {
                    return Ok(());
                }
            }
            if self.stats.changed().await.is_err() {
                return Err("the torrent was stopped".to_owned());
            }
        }
    }

    /// How fast, at the most, for this torrent: from now, for what is waiting its turn
    /// as for what comes after. What the client has for all its torrents holds besides.
    pub fn set_limits(&self, limits: SpeedLimits) {
        self.limits.set(limits);
    }

    pub fn limits(&self) -> SpeedLimits {
        self.limits.limits()
    }

    /// What the torrent is: its files, and all else its description says. Not before
    /// that is known ([`Handle::described`]).
    pub async fn info(&self) -> Result<Arc<Info>, String> {
        self.asked(|answer| Choice::Info { answer }).await
    }

    /// How each file stands, in their order in the torrent: how much it is wanted, and
    /// how much of it is here.
    pub async fn files(&self) -> Result<Vec<FileState>, String> {
        self.asked(|answer| Choice::Get { answer }).await
    }

    /// Which pieces of the torrent are here, of every one of them: as they are at
    /// this moment, for whoever draws them. Not before it is known what the torrent
    /// is, nor while its files are read for the first time.
    pub async fn have(&self) -> Result<Bitfield, String> {
        self.asked(|answer| Choice::Have { answer }).await
    }

    /// How much each file is wanted, in their order in the torrent and of every one of
    /// them: from [`SKIP`], which is not at all, to [`HIGHEST`]. A file that is not
    /// wanted is not fetched and not written to; nor is it made, if it is not there.
    /// What a piece it shares with a wanted file has of it is kept beside the
    /// torrent's journal, and put in the file if the file is wanted after all. What
    /// is here of a file that is wanted no more stays where it is.
    pub async fn set_files(&self, files: Vec<u8>) -> Result<(), String> {
        self.asked(|answer| Choice::Set { files, answer }).await
    }

    /// Reads all of the torrent's files again, and takes nothing on trust of what is
    /// here: for when something else has had its hands on them. This returns when it
    /// has begun: [`Stats::checking`] says how far it has come, and [`Handle::checked`]
    /// waits for it. Until it is done nobody is connected, and whoever reads a file of
    /// the torrent ([`Handle::stream`]) reads no more of it.
    pub async fn recheck(&self) -> Result<(), String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        self.events.send(Event::Recheck(answer)).await.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())?
    }

    /// Gives the torrent more trackers while it runs, in tiers: the trackers of a tier
    /// are each other's stand-ins, and each tier is asked by itself, from now. One the
    /// torrent has already is not taken twice. Says how many were new; and takes none
    /// of them if one is not the address of a tracker.
    pub async fn add_trackers(&self, tiers: Vec<Vec<String>>) -> Result<usize, String> {
        self.of_trackers(OfTrackers::Add(tiers)).await
    }

    /// Takes trackers away from the torrent, by their addresses as [`Stats::trackers`]
    /// has them: they are asked no more, and one that knew of us is told we are
    /// leaving it. Says how many of them the torrent had.
    pub async fn remove_trackers(&self, urls: Vec<String>) -> Result<usize, String> {
        self.of_trackers(OfTrackers::Remove(urls)).await
    }

    /// Puts one of the torrent's trackers in another of its tiers, counted from 0 as
    /// [`Stats::trackers`] has them in order, or, one past the last, in a tier of its
    /// own after them. It is the last of the tier it goes to, a stand-in for those
    /// there; the tier it leaves tells it we are leaving, if it was the one asked
    /// there, before the tier it comes to asks it anything, and goes on with the next
    /// of its own.
    pub async fn set_tracker_tier(&self, url: String, tier: usize) -> Result<(), String> {
        self.of_trackers(OfTrackers::Tier(url, tier)).await.map(drop)
    }

    /// Asks the torrent's trackers now, each tier the one it uses or the next that
    /// answers: for more peers when there are too few. A tracker is not asked sooner
    /// than it said it may be, or than a minute after it was last asked if it did not
    /// say: it is asked then. Says how many trackers the torrent has.
    pub async fn announce(&self) -> Result<usize, String> {
        self.of_trackers(OfTrackers::Now).await
    }

    /// Asks one of the torrent's trackers now, by its address as the torrent has it
    /// ([`Stats::trackers`]), and none of the others: no sooner than it may be asked,
    /// as when all are ([`Handle::announce`]). It is its tier that is asked: the
    /// tracker itself where it is the one the tier uses, or each is asked by itself;
    /// where it stands in for another, that one, and it only if that does not answer.
    /// Says how many are asked, which is one; or that it is none of the torrent's.
    pub async fn announce_to(&self, url: String) -> Result<usize, String> {
        self.of_trackers(OfTrackers::One(url)).await
    }

    /// How it stands with each of the torrent's peers now, in the order they were
    /// connected with: for showing. It is asked when it is wanted, and not said with
    /// the rest once a second, there being as many as fifty of them.
    pub async fn peers(&self) -> Result<Vec<PeerInfo>, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        self.events.send(Event::Peers(answer)).await.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())
    }

    /// Gives the torrent more web seeds (BEP 19) while it runs, asked from now as
    /// those it came with are. One it has already is not taken twice, and no more
    /// are kept than of those it came with. Says how many were new; and takes none
    /// of them if one is not an address a web seed is asked at.
    pub async fn add_web_seeds(&self, urls: Vec<String>) -> Result<usize, String> {
        self.of_seeds(true, urls).await
    }

    /// Takes web seeds away from the torrent, by their addresses as [`Stats::seeds`]
    /// has them: they are asked no more. Says how many of them the torrent had.
    pub async fn remove_web_seeds(&self, urls: Vec<String>) -> Result<usize, String> {
        self.of_seeds(false, urls).await
    }

    async fn of_seeds(&self, add: bool, urls: Vec<String>) -> Result<usize, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        self.events.send(Event::Seeds(add, urls, answer)).await.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())?
    }

    async fn of_trackers(&self, ask: OfTrackers) -> Result<usize, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        self.events.send(Event::Trackers(ask, answer)).await.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())?
    }

    /// Keeps the torrent's files in another folder from now on, and takes those there
    /// are there: at once where that is on the same disk, and by writing them anew
    /// where it is not, which is as long as that takes. Nothing that is there already
    /// is written over: with something in the way, or anything else amiss, they stay
    /// where they are, all of them, and this says why. The torrent goes on meanwhile.
    ///
    /// Gives the files that are in the new folder and could not be taken away from
    /// the old one as well: none, as a rule.
    pub async fn move_to(&self, dir: impl Into<PathBuf>) -> Result<Vec<PathBuf>, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        self.events.send(Event::Move { to: dir.into(), answer }).await.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())?
    }

    /// Gives up taking the torrent's files to another folder ([`Handle::move_to`]),
    /// if they are being taken: they stay where they are, all of them, what was made
    /// of them in the new folder is unmade, and whoever asked for the move is told
    /// that it was given up. Not once all of them are there and they are being taken
    /// away from where they were, which is short and is not undone; nor is anything
    /// given up when no move is under way, and one asked for after is not.
    pub async fn give_up_move(&self) {
        let _ = self.events.send(Event::GiveUpMove).await;
    }

    /// Waits until the torrent's files are not being read to find what of it is here.
    pub async fn checked(&mut self) -> Result<(), String> {
        self.until(|stats| stats.checking.is_none()).await
    }

    /// How pieces that are wanted alike are chosen among: the rarest first, unless said
    /// otherwise.
    pub async fn set_order(&self, order: Order) -> Result<(), String> {
        self.asked(|answer| Choice::Order { order, answer }).await
    }

    /// Whether peers are shown what is here a piece at a time ([`Add::super_seed`]).
    /// Said to be over, the peers it has are told of everything at once. Said to
    /// begin, it is so from the next time the torrent starts with everything here:
    /// the peers it has now know what is here, and are not untold it.
    pub async fn set_super_seed(&self, on: bool) -> Result<(), String> {
        self.asked(|answer| Choice::SuperSeed { on, answer }).await
    }

    async fn asked<T>(&self, ask: impl FnOnce(oneshot::Sender<Result<T, String>>) -> Choice) -> Result<T, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        self.events.send(Event::Files(ask(answer))).await.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())?
    }

    /// A file of the torrent, by its place among the torrent's files, to be read from
    /// anywhere in it while the torrent comes: for whatever plays it. What it waits
    /// for is fetched before anything else. Not before it is known what the torrent
    /// is ([`Handle::described`]), nor once it has stopped.
    pub async fn stream(&self, file: usize) -> Result<FileStream, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, opened) = oneshot::channel();
        self.events.send(Event::Stream(Ask::Open { file, answer })).await.map_err(|_| stopped())?;
        let (reader, length) = opened.await.map_err(|_| stopped())??;
        Ok(FileStream::new(self.events.clone(), reader, length))
    }

    /// Tells it of peers.
    pub fn add_peers(&self, peers: Vec<SocketAddr>) {
        let _ = self.events.try_send(Event::Found(peers));
    }

    /// Stops it: its trackers are told, and what was written is made safe before this
    /// returns.
    pub async fn stop(self) {
        let _ = self.events.send(Event::Stop(None)).await;
        let _ = self.task.await;
    }

    /// Stops it as [`Handle::stop`] does, by one that has no time to speak of: what
    /// was written is made safe before this returns, as ever, and that comes first;
    /// its trackers are told, and waited for no longer than this from when it is
    /// told to stop. One that has not heard by then hears if the client is there
    /// long enough after, unless the torrent is added again first; and else takes
    /// us for gone when we do not come back to it.
    pub async fn stop_within(self, trackers: Duration) {
        // From now, and not from when it comes to it. Longer than there is a moment
        // for is as long as it takes.
        let _ = self.events.send(Event::Stop(Instant::now().checked_add(trackers))).await;
        let _ = self.task.await;
    }

    /// Stops it as [`Handle::stop`] does, and keeps nothing of it for another time:
    /// what was written down of which pieces are here, what peers gave of what it
    /// is, and what was kept apart of files that were not wanted. Added again, it is
    /// one never seen: its files are read to find what is here if that is asked
    /// ([`Start::Check`]), and are otherwise taken to have nothing in them, and
    /// fetched again.
    ///
    /// With `files`, its files are taken away as well: those the torrent names and
    /// has something in, where they are kept now, and the folders that are left empty
    /// by it, but not the folder it was added to. Nothing else that is in those
    /// folders is touched, and a folder with something in it stays. A file by one of
    /// its names of which it has no piece is not its own to take: it may have been
    /// there before, and stays. This gives the files that are there still for all
    /// that: none, as a rule. Of a torrent that is not known yet there are no files
    /// to take.
    pub async fn remove(self, files: bool) -> Result<Vec<PathBuf>, String> {
        let stopped = || "the torrent was stopped".to_owned();
        let (answer, answered) = oneshot::channel();
        let asked = self.events.send(Event::Remove { files, answer }).await;
        let _ = self.task.await;
        asked.map_err(|_| stopped())?;
        answered.await.map_err(|_| stopped())?
    }
}

struct Conn {
    line: Line,
    /// Where the connection is from: where the peer is, if we went to it.
    addr: SocketAddr,
    we_went: bool,
    /// Gone to on a stranger's word alone: no tracker and no user has told of it.
    stranger: bool,
    /// Where it can be gone to: where we went to it, or, of one that came, where it
    /// has said it listens, once it has.
    listens: Option<SocketAddr>,
    /// What is said over it is hidden from whoever is between.
    hidden: bool,
    /// It is over uTP.
    utp: bool,
    id: PeerId,
    /// Not a peer but a web server asked as one: which of the torrent's.
    seed: Option<usize>,
    /// What it has said that the torrent is to hear, of one met while it was asked
    /// what the torrent is: until the torrent is here to hear it.
    heard: Option<Heard>,
    /// Its place among the peers of all the torrents: a web server has none.
    _place: Option<Place>,
}

/// What a peer said to one that could not tell what it meant, for the torrent to hear
/// when what it is has come: and what the handshakes agreed on, to greet it by.
struct Heard {
    hello: Hello,
    frames: Vec<Vec<u8>>,
    bytes: usize,
    /// It has been told that we have nothing: which is not so of one met as what the
    /// torrent is came, what was to be said to it being said no more.
    told_nothing: bool,
    /// How many of the messages ask for a piece of the description.
    asking: usize,
}

/// Whether something a peer said while it was asked what the torrent is, is for the
/// torrent to hear: not what was of the description, which has been heard, nor the
/// hashes that were asked for after it, nor a block, which nobody asked it for.
fn for_the_torrent(message: &torrent_core::wire::Message<'_>) -> bool {
    use torrent_core::wire::Message;
    let heard = matches!(message, Message::Hashes { .. } | Message::HashReject(_) | Message::Extended { id: 1.., .. });
    !(heard || matches!(message, Message::KeepAlive | Message::Piece { .. }))
}

/// Whether a peer asks for a piece of the description. One that asks while the
/// torrent's disk is being opened has nobody to say yes or no to it: the torrent
/// answers when it is here.
fn asks_what_it_is(message: &torrent_core::wire::Message<'_>) -> bool {
    use torrent_core::wire::{Message, MetadataMessage};
    let Message::Extended { id: metadata::OUR_ID, payload } = message else { return false };
    matches!(MetadataMessage::decode(payload), Ok(MetadataMessage::Request { .. }))
}

/// Where a peer that has gone was.
#[derive(Clone, Copy)]
enum Whence {
    Addr(IpAddr),
    /// A web seed, by its place among the torrent's.
    Seed(usize),
}

/// A web server that has the torrent's files, and how it has gone with it.
struct WebSeed {
    url: String,
    /// It is being asked now.
    asked: bool,
    /// It has given something since it was last begun on.
    gave: bool,
    /// How many times in a row it was no use.
    failed: u32,
    /// Not before then.
    again: Option<Instant>,
    /// It gave what was not the torrent's: it is not asked again.
    lied: bool,
    /// It was taken away. Its place is kept, peers and what is remembered of them
    /// being told from each other by their places, until another takes it.
    away: bool,
}

impl WebSeed {
    /// Whether a web server can be asked at this, by a client set up so: one that
    /// would never be asked takes no place among a torrent's.
    fn is_one(url: &str, config: &Config) -> bool {
        let open = !url.get(..8).is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
        let never = open && config.encryption == Encryption::Required;
        !never && torrent_core::webseed::usable(url)
    }

    /// Takes one more among a torrent's, each once and no more than so many: a
    /// torrent may name as many as it likes. One that was taken away and is given
    /// again is the one it was, with what it did. Says whether it is new, and the
    /// place it took if that was another's before.
    fn take(seeds: &mut Vec<WebSeed>, url: String) -> Option<Option<usize>> {
        let known = seeds.iter().position(|seed| seed.url == url);
        if known.is_some_and(|at| !seeds[at].away) || seeds.iter().filter(|seed| !seed.away).count() >= MOST_SEEDS {
            return None;
        }
        if let Some(at) = known {
            seeds[at].away = false;
            return Some(None);
        }
        let new = WebSeed { url, asked: false, gave: false, failed: 0, again: None, lied: false, away: false };
        // The place of one that was taken away, and sooner of one that did no wrong:
        // one found to have lied is known for it while there is room to know it by.
        let free = |lied: bool| seeds.iter().position(|seed| seed.away && seed.lied == lied);
        match free(false).or_else(|| free(true).filter(|_| seeds.len() >= MOST_SEEDS_KEPT)) {
            Some(at) => {
                seeds[at] = new;
                Some(Some(at))
            }
            None => {
                seeds.push(new);
                Some(None)
            }
        }
    }

    fn state(&self) -> WebSeedState {
        match () {
            () if self.lied => WebSeedState::Lied,
            () if self.asked => WebSeedState::Asked,
            () if self.failed > 0 => WebSeedState::NoUse { times: self.failed },
            () => WebSeedState::Waiting,
        }
    }
}

/// How it stands with one peer of a torrent: [`Handle::peers`].
#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    /// Where the connection is from: where the peer is, if we went to it.
    pub addr: SocketAddr,
    pub id: PeerId,
    /// What it calls itself, or failing that what its id is read as. Its own word
    /// either way: for showing, and nothing to go by.
    pub client: Option<String>,
    /// We went to it: it did not come to us.
    pub we_went: bool,
    /// The connection is over uTP.
    pub utp: bool,
    /// What is said over it is hidden from whoever is between.
    pub hidden: bool,
    /// What goes between it and us, and what each wants of the other: once it is
    /// known what the torrent is, and not while that is still asked of peers.
    pub view: Option<PeerView>,
}

/// How it stands with a web seed of a torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSeedState {
    /// Its turn has not come, or the torrent wants nothing of anybody.
    Waiting,
    /// It is being asked for pieces.
    Asked,
    /// It was no use, so many times in a row, and is left alone for longer each time.
    NoUse { times: u32 },
    /// It gave what is not the torrent's, and is not asked again.
    Lied,
}

/// Whether a peer at `addr` and the node of the DHT here have anything to say to each
/// other: the node speaks over IPv4 and no other way, at the socket of IPv4, and a
/// peer that came over IPv6 would ask at an address where nothing answers.
fn a_node_is_for(addr: SocketAddr) -> bool {
    addr.ip().to_canonical().is_ipv4()
}

/// Where peers come to over IPv6 besides, for a client whose peers come to it at
/// `listen`: where it was asked, if they come at any address of this machine, or the
/// address asked is one address. Not everywhere for one that has them come at one
/// address over IPv4, which is to have them come there and nowhere else; and not
/// where the port they come to is of IPv6 itself.
fn over_ipv6(listen: IpAddr, asked: Option<Ipv6Addr>) -> Option<Ipv6Addr> {
    match (listen, asked?) {
        (IpAddr::V4(at), asked) if at.is_unspecified() || !asked.is_unspecified() => Some(asked),
        _ => None,
    }
}

/// A socket at an address of IPv6 that hears what comes over IPv6 and nothing else,
/// whatever the system would have it hear besides: what comes over IPv4 has a socket
/// of its own at the same port.
fn of_ipv6_alone(net: &Net, at: SocketAddr, kind: socket2::Type) -> io::Result<socket2::Socket> {
    let socket = socket2::Socket::new(socket2::Domain::IPV6, kind, None)?;
    socket.set_only_v6(true)?;
    // As a port that is listened at is asked for everywhere but on Windows, where
    // this would be to share it with whoever asks next.
    #[cfg(unix)]
    if kind == socket2::Type::STREAM {
        socket.set_reuse_address(true)?;
    }
    socket.set_nonblocking(true)?;
    let at = net.hold(&socket, at)?;
    socket.bind(&at.into())?;
    Ok(socket)
}

/// The sockets peers come to, as they are made at once: over TCP, and over UDP where
/// there is a node of the DHT or uTP is spoken; and the same over IPv6.
#[derive(Default)]
struct Sockets {
    listener: Option<TcpListener>,
    udp: Option<UdpSocket>,
    listener6: Option<TcpListener>,
    udp6: Option<UdpSocket>,
}

/// How often the one network everything goes by is looked at, where there is one, and
/// how long those who read its sockets have to let go of them before others are made
/// at the same port.
const NETWORK_LOOKED_AT_EVERY: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2000 });
const LET_GO_WITHIN: Duration = Duration::from_millis(50);

/// Makes the sockets peers come to, at `port` (whichever is free, for none), by the
/// network everything goes by where there is one. Over TCP and IPv4 there is one or
/// there are none; over UDP there is one or none, where it is for a node of the DHT
/// or uTP is all there is to go by, and otherwise what can be had; and over IPv6
/// there are all that were asked for, or none.
async fn sockets(config: &Config, net: &Net, port: u16) -> io::Result<Sockets> {
    // Where peers come to, as it was asked for and all of it, at this port.
    let at = |port: u16| {
        let mut at = config.listen;
        at.set_port(port);
        at
    };
    // Under the rule of one network, that the network has no address of the older
    // kind (which Windows says, where a socket is held to a network by one) is no
    // reason for there to be nothing over the newer.
    let listener = match net.listener(at(port)).await {
        Ok(listener) => Some(listener),
        Err(error) if net.only() && error.kind() == io::ErrorKind::AddrNotAvailable => None,
        Err(error) => return Err(error),
    };
    let mut port = match &listener {
        Some(listener) => listener.local_addr()?.port(),
        None => port,
    };
    let wants_utp = config.transport != Transport::Tcp;
    let roomy = |socket: &UdpSocket| {
        let held = socket2::SockRef::from(socket);
        let _ = held.set_recv_buffer_size(UDP_HELD);
        let _ = held.set_send_buffer_size(UDP_HELD);
        crate::net::mark(socket, config.dscp);
    };
    let mut udp = None;
    if listener.is_some() && (config.dht.is_some() || wants_utp) {
        match net.udp(at(port)).await {
            Ok(socket) => {
                roomy(&socket);
                udp = Some(socket);
            }
            // Under the rule of one network what was asked for is there or nothing
            // is, and it is tried again: nobody is told of uTP that there is none of.
            Err(error) if config.dht.is_some() || config.transport == Transport::Utp || net.only() => {
                return Err(error);
            }
            Err(_) => {}
        }
    }
    let utp = wants_utp && (udp.is_some() || listener.is_none());
    let newer = over_ipv6(config.listen.ip(), config.listen6).map(|ip| {
        let socket = of_ipv6_alone(net, SocketAddr::new(ip.into(), port), socket2::Type::STREAM)?;
        socket.listen(1024)?;
        // Whichever port was free, where none was asked for and there is none yet.
        if let Some(at) = socket.local_addr()?.as_socket() {
            port = at.port();
        }
        let listener = TcpListener::from_std(socket.into())?;
        // For uTP, or for the node of the DHT there is over IPv6, or for both.
        if !(utp || config.dht.is_some()) {
            return Ok((listener, None));
        }
        let at = SocketAddr::new(ip.into(), port);
        let socket = UdpSocket::from_std(of_ipv6_alone(net, at, socket2::Type::DGRAM)?.into())?;
        roomy(&socket);
        Ok((listener, Some(socket)))
    });
    let (listener6, udp6) = match newer {
        Some(Ok((listener, udp))) => (Some(listener), udp),
        // Over the newer kind of address alone, why there is nothing is why there is
        // nothing at all: a port that is taken is said to be, for another to be tried.
        Some(Err(error)) if listener.is_none() => return Err(error),
        Some(Err(_)) => (None, None),
        None if listener.is_none() => {
            let why = "the network everything is to go by has no address peers could come to";
            return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, why));
        }
        None => (None, None),
    };
    Ok(Sockets { listener, udp, listener6, udp6 })
}

/// Whoever comes next to a port that may not be there: nobody, ever, where it is not.
async fn came_to(listener: Option<&Listener>) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
    match listener {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

/// Local discovery as it can be for a client whose peers come to it at `listen`: to the
/// network that address is on, where it is one address and none was asked for; as asked,
/// where peers come by any; and not at all where what would be said is a port on one
/// network to those on another, who could not come to it.
fn by_the_way_peers_come(lsd: LsdConfig, listen: IpAddr) -> Option<LsdConfig> {
    match listen {
        IpAddr::V4(at) if at.is_unspecified() || at == lsd.interface => Some(lsd),
        IpAddr::V4(at) if lsd.interface.is_unspecified() => Some(LsdConfig { interface: at, ..lsd }),
        IpAddr::V6(at) if at.is_unspecified() => Some(lsd),
        _ => None,
    }
}

/// Asking the router as it can be asked for a client whose peers come to it at `listen`:
/// for the address they come to, where that is one address; as asked, where they come
/// by any; and not at all where the router would send what comes to it to an address
/// of this machine that nothing of ours listens at. A router is asked over IPv4 and
/// sends on over IPv4: a client that listens over IPv6, at any address or at one, may
/// hear nothing that comes so, and something else of this machine's might.
fn to_where_peers_come(forward: ForwardConfig, listen: IpAddr) -> Option<ForwardConfig> {
    match (listen, forward.interface) {
        (IpAddr::V4(at), _) if at.is_unspecified() => Some(forward),
        (IpAddr::V4(at), None) => Some(ForwardConfig { interface: Some(at), ..forward }),
        (IpAddr::V4(at), Some(asked)) if at == asked => Some(forward),
        _ => None,
    }
}

/// A peer being gone to.
struct Dial {
    task: tokio::task::AbortHandle,
    /// On a stranger's word alone.
    stranger: bool,
    /// Its place among the peers of all the torrents, which it has from now.
    place: Place,
}

/// How many of the peers a torrent is added with by a name are looked up, how many of
/// the addresses of each are gone to, and how long a name is waited for.
const MOST_NAMED: usize = 8;
const ADDRESSES_OF_A_NAME: usize = 4;
const NAMED_WITHIN: Duration = Duration::from_secs(10);

/// How many peers that wait to be gone to are put off at one go for being where as
/// many are as may be: they are looked at again the next time anybody is gone to.
const PUT_OFF_AT_ONCE: usize = 32;

/// How many peers are gone to through holes at once, besides those gone to otherwise:
/// a hole is there for a moment, and whoever is to go through it does not wait a turn.
const HOLES_AT_ONCE: usize = 8;
/// How long before the same one is gone to through a hole again, whoever says to.
const HOLE_AGAIN: Duration = Duration::from_secs(60);
/// The most that are remembered as gone to through a hole.
const MOST_HOLES: usize = 256;

/// Where peers were gone to through holes, and when. A peer says to go, and any number
/// of peers can say to go to the one place: so what is sent there at their word is
/// counted by the place, and not only by who said it.
#[derive(Default)]
struct Holes {
    made: HashMap<SocketAddr, Instant>,
}

impl Holes {
    /// Whether to go there now, which is then remembered.
    fn may(&mut self, addr: SocketAddr, now: Instant) -> bool {
        let lately = |at: &Instant| now.saturating_duration_since(*at) < HOLE_AGAIN;
        if self.made.get(&addr).is_some_and(lately) {
            return false;
        }
        if self.made.len() >= MOST_HOLES {
            self.made.retain(|_, at| lately(at));
        }
        // As many as that in a minute is nobody's honest need.
        if self.made.len() >= MOST_HOLES {
            return false;
        }
        self.made.insert(addr, now);
        true
    }
}

/// How long one that would not hide is gone to in the open without being asked to
/// again: it may know how by then, or it may be somebody else that is there.
const IN_THE_OPEN_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// The most of them remembered.
const MOST_IN_THE_OPEN: usize = 4096;

/// Peers that were asked to hide what goes between us and would not, or did not know
/// how, and were then gone to in the open: which is a connection made for nothing and
/// let go, each time, and as long a wait as a peer that says nothing is given. They
/// are gone to in the open from the first, for a while.
#[derive(Default)]
struct InTheOpen {
    since: HashMap<SocketAddr, Instant>,
}

impl InTheOpen {
    /// Whether it would not hide, lately.
    fn would_not(&self, addr: SocketAddr, now: Instant) -> bool {
        self.since.get(&addr).is_some_and(|since| now.saturating_duration_since(*since) < IN_THE_OPEN_FOR)
    }

    /// It was gone to and is here: this is what came of asking it to hide, if it
    /// was asked. Of one that was not, nothing is known that was not known.
    fn met(&mut self, addr: SocketAddr, hiding: peer::Hiding, now: Instant) {
        match hiding {
            peer::Hiding::Agreed => {
                self.since.remove(&addr);
                return;
            }
            peer::Hiding::NotAsked => return,
            peer::Hiding::WouldNot => {}
        }
        if self.since.len() >= MOST_IN_THE_OPEN {
            self.since.retain(|_, since| now.saturating_duration_since(*since) < IN_THE_OPEN_FOR);
        }
        // One that is remembered is not asked again until it has been forgotten:
        // from when it was found out, and not from when it was last gone to.
        if self.since.len() < MOST_IN_THE_OPEN && !self.would_not(addr, now) {
            self.since.insert(addr, now);
        }
    }
}

impl Tried {
    /// How long it is left alone, by one that wants something of the torrent or by one
    /// that does not: twice as long each time it is tried. And one that wanted nothing
    /// is left alone as long as anyone is, by one that wants nothing either: they
    /// would meet to part again.
    fn rest(&self, wanting: bool) -> Duration {
        let rest = FIRST_REDIAL * 2u32.saturating_pow(self.times.saturating_sub(1)).min(64);
        if self.idle && !wanting { LONGEST_REDIAL } else { rest.min(LONGEST_REDIAL) }
    }
}

#[derive(Clone, Copy)]
struct Tried {
    at: Instant,
    times: u32,
    /// It was gone to and not reached, the last time: and not parted from.
    unreached: bool,
    /// It was gone to on a stranger's word alone.
    stranger: bool,
    /// It wanted nothing, when it was parted from: it has all it would have.
    idle: bool,
}

/// Bytes a second, from what the counters were a second ago, smoothed.
#[derive(Default)]
struct Rates {
    downloaded: u64,
    uploaded: u64,
    down: f64,
    up: f64,
    at: Option<Instant>,
}

impl Rates {
    fn measure(&mut self, downloaded: u64, uploaded: u64) {
        let now = Instant::now();
        if let Some(passed) = self.at.map(|at| now.duration_since(at).as_secs_f64()).filter(|passed| *passed > 0.0) {
            let smooth = |was: f64, bytes: u64| 0.7 * was + 0.3 * (bytes as f64 / passed);
            self.down = smooth(self.down, downloaded - self.downloaded);
            self.up = smooth(self.up, uploaded - self.uploaded);
        }
        (self.downloaded, self.uploaded, self.at) = (downloaded, uploaded, Some(now));
    }
}

/// Bytes that came and were kept, that were sent, and that came for nothing, before a
/// torrent's files were read again: it is counted from nothing after, and these are
/// what it had counted until then.
#[derive(Default)]
struct Before {
    downloaded: u64,
    uploaded: u64,
    wasted: u64,
}

/// A torrent that is known, and its disk.
struct Whole {
    info: Arc<Info>,
    torrent: Torrent,
    disk: Option<Disk>,
    /// Blocks of pieces that are not whole yet.
    air: HashMap<u32, Vec<Option<Held>>>,
    /// Pieces found wrong in some of their blocks, of which the disk keeps the others
    /// until those have come again.
    mending: HashSet<u32>,
    /// Bytes of the pieces that are wanted, and of those of them that are not here.
    wanted: u64,
    left: u64,
    /// Bytes of the pieces that are not here, wanted or not: what a tracker is told is
    /// left, which is told how things are and not what we mean to do about them.
    missing: u64,
}

impl Whole {
    fn new(shared: &Shared, info: Arc<Info>, disk: Disk, have: &Bitfield, chosen: &Wanted, super_seed: bool) -> Whole {
        let layout = Arc::new(info.layout.clone());
        // A torrent marked private is its tracker's affair: its peers are not told of
        // one another, nor is anybody with only its hash told what it is.
        let open = !info.private;
        // A description longer than any that is asked for is one nobody could take.
        let to_give = open && info.raw.len() <= metadata::LONGEST as usize;
        let config = torrent_core::torrent::Config {
            seed: chance(),
            listen_port: Some(shared.port),
            description: to_give.then(|| Arc::from(info.raw.as_slice())),
            exchange: open,
            // A hole in a router is made over uTP, by two that were told of one another.
            holepunch: open && shared.going.utp.is_some(),
            dht: open && shared.dht.is_some(),
            dht_port: (open && shared.dht.is_some() && shared.dht_answers).then_some(shared.port),
            super_seed,
            // Of the turns all the torrents have together it has none until it is
            // given its part, the next second (`Shared::turns_for`).
            upload_slots: shared.config.upload_slots_in_all.map_or(shared.config.torrent.upload_slots, |_| 0),
            ..shared.config.torrent.clone()
        };
        let missing = layout.size() - have.ones().map(|piece| u64::from(layout.piece_len(piece))).sum::<u64>();
        let mut torrent = Torrent::new(layout, have, config);
        // One of the second version only is asked what the pieces of its files are to
        // hash to, by whoever has no more than its description: and says.
        if info.v1_pieces.is_none() {
            torrent.give_hashes(info.clone());
        }
        let mut whole = Whole {
            info,
            torrent,
            disk: Some(disk),
            air: HashMap::new(),
            mending: HashSet::new(),
            wanted: 0,
            left: 0,
            missing,
        };
        // Nobody is connected yet, and nothing is said to anybody for this.
        whole.want(chosen, Time::START);
        whole
    }

    /// How much each file is wanted is said to the torrent, and what is wanted and
    /// what is left of it counted anew.
    fn want(&mut self, chosen: &Wanted, now: Time) {
        let layout = &self.info.layout;
        let pieces = choice::of_pieces(layout, &wanted(&self.info, chosen));
        self.torrent.set_priorities(&pieces, now);
        let bytes = |piece: u32| u64::from(layout.piece_len(piece));
        self.wanted = (0u32..).zip(&pieces).filter(|(_, wanted)| **wanted > SKIP).map(|(piece, _)| bytes(piece)).sum();
        self.left = self.torrent.picker().wanted().ones().map(bytes).sum();
    }

    fn ask(&self, job: Job) {
        if let Some(disk) = &self.disk {
            disk.ask(job);
        }
    }

    /// A piece is let go, or blocks of it, as the torrent said.
    fn let_go(&mut self, output: Output) {
        match output {
            Output::Discard { piece, remember } => {
                self.air.remove(&piece);
                self.mending.remove(&piece);
                self.ask(Job::Discard { piece, remember });
            }
            // Of a piece that is coming still, what is here of it is here. One that
            // was hashed is with the disk: which keeps the blocks that were right,
            // and the piece is hashed again of those and of the ones that come in
            // place of these. And one that is being mended so is in both.
            Output::DiscardBlocks { piece, blocks } => {
                let coming = self.air.get_mut(&piece).map(|held| {
                    for block in &blocks {
                        if let Some(place) = held.get_mut(*block as usize) {
                            *place = None;
                        }
                    }
                });
                if coming.is_none() || self.mending.contains(&piece) {
                    self.mending.insert(piece);
                    self.ask(Job::Keep { piece, but: blocks });
                }
            }
            _ => {}
        }
    }
}

/// A reader is told there is nothing for it to read, and why: one that asked for
/// bytes, by there being nobody to answer it.
fn refuse(ask: Ask, why: Option<String>) {
    if let Ask::Open { answer, .. } = ask {
        let _ = answer.send(Err(why.unwrap_or_else(|| "the torrent was stopped".to_owned())));
    }
}

/// How far a torrent has come to being one.
enum What {
    /// Only its hash is known: what it is, is being asked of peers.
    Asking(Fetch),
    /// What it is has come, and its disk is being opened. Nobody is connected.
    Opening(Arc<Info>, JoinHandle<io::Result<(Disk, Bitfield, Option<Check>)>>),
    Here(Box<Whole>),
    /// Its disk could not be opened, or it is being wound up: nothing more is done.
    Still,
}

/// That a torrent is fetching, counted among those that are for as long as it is.
struct Fetching {
    shared: Arc<Shared>,
    counted: bool,
}

impl Fetching {
    fn is(&mut self, fetching: bool) {
        match (self.counted, fetching) {
            (false, true) => drop(self.shared.fetching.fetch_add(1, Ordering::Relaxed)),
            (true, false) => drop(self.shared.fetching.fetch_sub(1, Ordering::Relaxed)),
            _ => {}
        }
        self.counted = fetching;
    }
}

impl Drop for Fetching {
    fn drop(&mut self) {
        self.is(false);
    }
}

struct Running {
    shared: Arc<Shared>,
    /// How fast, at the most: the client's limits and this torrent's own.
    limits: Through,
    /// How much each file is wanted, as it was last said; and how pieces wanted alike
    /// are chosen among. Both are said to the torrent when there is one.
    chosen: Wanted,
    order: Order,
    fetching: Fetching,
    decoder: Decoder,
    what: What,
    name: Option<String>,
    /// The storage its files are kept in, where the folder is not reached by name:
    /// kept the one known by its name from when the torrent is added until nothing
    /// more is done with its files, their being taken away included.
    _storage: Option<crate::storage::Bound>,
    dir: PathBuf,
    state: PathBuf,
    start: Start,
    folder: Folder,
    /// [`Add::had`].
    had: bool,
    /// [`Add::super_seed`], as it was last said.
    super_seed: bool,
    swarm: [u8; 20],
    /// It is known by the longer hash of the second version and no other.
    only_v2: bool,
    /// Its description, as it was read and as it came, while what its pieces are to
    /// hash to is asked of peers: of one of the second version only, known by a link.
    undescribed: Option<(Info, Vec<u8>)>,
    events: mpsc::Sender<Event>,
    lines: HashMap<PeerKey, Conn>,
    next_key: u32,
    began: Instant,
    /// Peers heard of from a tracker or the user, to be tried in the order heard of.
    known: VecDeque<SocketAddr>,
    /// Peers heard of from peers, tried when there are none of the others.
    hearsay: VecDeque<SocketAddr>,
    queued: HashSet<SocketAddr>,
    /// Peers that were tried, and when: they are left alone for a while.
    tried: HashMap<SocketAddr, Tried>,
    /// Where a peer that lied came from. Nothing from there is taken again.
    banned: HashSet<IpAddr>,
    /// Those the client keeps out, looked at again when they are others.
    kept_out: watch::Receiver<Arc<KeptOut>>,
    /// The last peers to have gone, where each was, and where it could be gone to.
    gone: VecDeque<(PeerKey, Whence, Option<SocketAddr>)>,
    /// Peers being gone to, each in the one way or through a hole in its router or
    /// both: a hole is made when a peer says, whatever else is being tried.
    dialing: HashMap<(SocketAddr, bool), Dial>,
    error: Option<String>,
    last_parting: Option<String>,
    /// How long its trackers are waited for when it stops, if whoever stops it said.
    parting_within: Option<Instant>,
    rates: Rates,
    /// Which of its disks the torrent has: one more each time its files are read again.
    disk: u32,
    /// The reading of its files is to be given up: it is being stopped.
    off: Arc<Off>,
    /// While its files are read to find what of it is here: how far that has come.
    checking: Option<(u32, u32)>,
    /// Its files are being read again, having been open already.
    again: bool,
    /// It was added with its files to be read behind it, and it was known what it
    /// is: which is said from the first, and not when they have been read.
    told: bool,
    /// It has to do with nobody ([`Add::quiet`]).
    quiet: bool,
    /// What the last reading of its files came to.
    check: Option<Arc<Check>>,
    /// Its files are being taken to another folder.
    /// Its files are being taken to another folder: how far that has come.
    moving: Option<Arc<Carried>>,
    /// It is stopped to have nothing kept of it: whether its files are not to be
    /// kept either, and who is told what came of it.
    removing: Option<(bool, Left)>,
    /// What it is, of one whose files could not be opened: they are its files all
    /// the same, to whoever wants them taken away.
    unopened: Option<Arc<Info>>,
    /// What it had done before its files were last read again.
    before: Before,
    stats: watch::Sender<Stats>,
    phase: watch::Sender<Phase>,
    counters: watch::Sender<Counters>,
    trackers: Trackers,
    /// Peers that said themselves, to the network this machine is on, that they have
    /// this torrent: gone to first, and gone to though everything is here already, since
    /// what they want of us they cannot say until somebody has gone to somebody.
    came_forward: VecDeque<SocketAddr>,
    /// Those that read files of the torrent while it comes, and what they wait for.
    readers: Readers,
    /// The web servers that have the torrent's files.
    seeds: Vec<WebSeed>,
    /// The DHT is still to be told to have no more to do with this torrent: it could
    /// not be told when it was time.
    forget_owed: bool,
    /// Local discovery is still to be told how this torrent stands.
    network_owed: bool,
    /// While what the torrent is, is being asked: those a tracker or the user told of,
    /// whoever else told of them and in whatever order. Should the torrent turn out to
    /// be its tracker's affair alone, these are the ones it keeps.
    vouched: HashSet<SocketAddr>,
    /// When the DHT was last searched; when it is to be again though it is not time;
    /// whether the last search was to say that we have the torrent; and how it ended.
    searched_at: Option<Instant>,
    search_again: Option<Instant>,
    said: bool,
    searched: Option<(usize, usize)>,
    /// How soon it is searched again when nobody could be told that we have the torrent.
    search_soon: Duration,
    /// Whether what it does again and again can wait ([`Running::can_wait`]), as it
    /// last was.
    waits: bool,
}

/// How long after a search of the DHT the next one is: with peers, with none, and (at
/// first; then twice as long each time) when nobody could be told that we have the torrent.
const SEARCHED_EVERY: Duration = Duration::from_secs(15 * 60);
const SEARCHED_WITH_NONE: Duration = Duration::from_secs(2 * 60);
const SEARCHED_OF_NOBODY: Duration = Duration::from_secs(10);
/// A torrent that is looked for together with whatever else can wait is looked for
/// again no later than this after it last was: those told that we have it keep that
/// for half an hour, as a rule, and the looking takes a while itself.
const SEARCHED_NO_LATER: Duration = Duration::from_secs(20 * 60);
/// And it is looked for a moment after the beat it is looked for on, which is not to
/// make the next one it is looked for on the one after.
const SEARCHED_A_MOMENT_AFTER: Duration = Duration::from_secs(60);

impl Running {
    fn now(&self) -> Time {
        Time::from_micros(self.began.elapsed().as_micros() as u64)
    }

    fn whole(&mut self) -> Option<&mut Whole> {
        match &mut self.what {
            What::Here(whole) => Some(whole),
            _ => None,
        }
    }

    /// Whether this torrent is known to be its tracker's affair alone: nobody else is
    /// asked who has it, told that we have, or heard about it.
    fn kept_close(&self) -> bool {
        match &self.what {
            What::Opening(info, _) => info.private,
            What::Here(whole) => whole.info.private,
            // Its description is here and says so, while more is asked of its peers.
            What::Asking(_) => self.undescribed.as_ref().is_some_and(|(info, _)| info.private),
            What::Still => false,
        }
    }

    /// Whether this torrent is one to look for in the DHT: there is a node, and the
    /// torrent is not its tracker's affair alone. One not known yet is looked for.
    /// It has to do with nobody: it was added so, or it can go no further.
    fn alone(&self) -> bool {
        self.quiet || self.error.is_some()
    }

    /// Whether nobody at this address is this torrent's peer: one from there lied to
    /// it, or whoever has the client keeps the address out.
    fn shut(&self, ip: IpAddr) -> bool {
        self.banned.contains(&ip) || self.shared.keeps_out(ip)
    }

    /// Parts from the peers that are kept out, when those kept out are others than
    /// they were: a web server is no peer, and is where the torrent says it is.
    fn part_from_those_kept_out(&mut self) {
        if !self.kept_out.has_changed().unwrap_or(false) {
            return;
        }
        let out = self.kept_out.borrow_and_update().clone();
        // Nor is one of them gone to any further, that was being gone to.
        self.dialing.retain(|(addr, _), dial| {
            let theirs = out.has(addr.ip());
            if theirs {
                dial.task.abort();
            }
            !theirs
        });
        let theirs = |conn: &Conn| conn.seed.is_none() && out.has(conn.addr.ip());
        let keys: Vec<PeerKey> = self.lines.iter().filter(|(_, conn)| theirs(conn)).map(|(key, _)| *key).collect();
        for key in keys {
            let listens = self.lines.get(&key).and_then(|conn| conn.listens);
            self.part(key);
            // It did nothing to be left alone for: let in again, it is gone to as
            // one that was never here.
            if let Some(listens) = listens {
                self.tried.remove(&listens);
            }
        }
    }

    /// How many peers the torrent has: a web server asked as one is none.
    fn peers_of_ours(&self) -> usize {
        self.lines.values().filter(|conn| conn.seed.is_none()).count()
    }

    /// Makes room for a torrent that found no place for one more peer, with every
    /// place among the peers of all the torrents taken, if this one has more peers
    /// than that one and one to spare: it parts from the peer nothing comes from and
    /// nothing goes to, or the one with the least of that, and of those the one it
    /// has had longest, who had the most time to be of use. One peer for one want,
    /// by one torrent: so the places are evened out a peer a second, and only while
    /// somebody is in want of one.
    fn make_room(&mut self) {
        let wanting = self.shared.wanting.load(Ordering::Relaxed);
        if wanting == NOBODY_WANTS {
            return;
        }
        if !self.shared.full() {
            // There is room: whoever wanted a place has one for the taking.
            self.shared.wanting.store(NOBODY_WANTS, Ordering::Relaxed);
            return;
        }
        if self.peers_of_ours() <= wanting.saturating_add(1) {
            return;
        }
        let torrent = match &self.what {
            What::Here(whole) => Some(&whole.torrent),
            _ => None,
        };
        let passes = |key: PeerKey| match torrent.and_then(|torrent| torrent.peer(key)) {
            Some(view) => (view.down_rate + view.up_rate, view.owed == 0),
            None => (0.0, true),
        };
        let mut ours: Vec<PeerKey> =
            self.lines.iter().filter(|(_, conn)| conn.seed.is_none()).map(|(key, _)| *key).collect();
        ours.sort_by_key(|key| key.0);
        // One that is owed nothing by it before one that is: what was asked of that
        // one would be asked of another again.
        let least = ours.into_iter().min_by(|a, b| {
            let ((rate_a, idle_a), (rate_b, idle_b)) = (passes(*a), passes(*b));
            idle_b.cmp(&idle_a).then(rate_a.total_cmp(&rate_b))
        });
        let Some(least) = least else { return };
        let told = self.shared.wanting.compare_exchange(wanting, NOBODY_WANTS, Ordering::Relaxed, Ordering::Relaxed);
        if told.is_ok() {
            self.shared.made_room_for(wanting);
            self.part(least);
        }
    }

    fn in_the_dht(&self) -> bool {
        self.shared.dht.is_some() && !self.kept_close() && !self.quiet
    }

    /// Has local discovery do for this torrent what it may: say that it is here once it
    /// is known to be anybody's to know of, only listen for it until then, and neither
    /// for one that is its tracker's affair alone or can go no further.
    fn tell_the_network(&mut self) {
        let Some(lsd) = &self.shared.lsd else { return };
        let said = matches!(self.what, What::Here(_));
        let gone = self.kept_close() || self.alone() || matches!(self.what, What::Still);
        let command =
            if gone { lsd::Command::Remove(self.swarm) } else { lsd::Command::Add { swarm: self.swarm, said } };
        // How the torrent stands is what is told, and not something that happened once:
        // if it cannot be told now, it is told, as it stands then, when it can be.
        self.network_owed = matches!(lsd.try_send(command), Err(mpsc::error::TrySendError::Full(_)));
    }

    /// How many peers are where this one is: those that are here, and, if it is asked,
    /// those being gone to as well. A web server is no peer, for this.
    fn peers_there(&self, ip: IpAddr, with_those_gone_to: bool) -> usize {
        let there = place(ip);
        let here = self.lines.values().filter(|conn| conn.seed.is_none() && place(conn.addr.ip()) == there).count();
        let gone_to = self.dialing.keys().filter(|(addr, _)| with_those_gone_to && place(addr.ip()) == there);
        // One gone to in the common way and through a hole at once is one peer.
        here + gone_to.map(|(addr, _)| *addr).collect::<HashSet<_>>().len()
    }

    /// Whether a peer is gone to in the open first, and asked to hide only if in the
    /// open it is nobody: it was asked lately and would not. Which is the order of
    /// the two and no more, and only where either may be (`Encryption::Preferred`).
    fn open_first(&self, addr: SocketAddr) -> bool {
        let in_the_open = self.shared.in_the_open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        in_the_open.would_not(normalised(addr), Instant::now())
    }

    /// Whether there is no use in going to a peer just heard of: it is being gone to,
    /// or is here, or was tried a moment ago, or is nobody to go to.
    fn no_use_going(&self, addr: SocketAddr) -> bool {
        let wanting = !matches!(&self.what, What::Here(whole) if whole.torrent.is_finished());
        let resting = self.tried.get(&addr).is_some_and(|tried| tried.at.elapsed() < tried.rest(wanting));
        let connected = self.lines.values().any(|conn| conn.addr == addr);
        let not_one = self.shut(addr.ip()) || self.shared.is_us(addr);
        resting || connected || self.going_to(addr) || not_one
    }

    /// Whether a peer said to be there is ourselves, and so passed over: counted.
    fn passed_over(&self, addr: SocketAddr) -> bool {
        self.passed_over_by(addr, self.shared.is_us(addr))
    }

    /// The same of one gone to over UDP and nothing else, which the router may not
    /// have let in as it did TCP: only where a connection came back to us.
    fn passed_over_there(&self, addr: SocketAddr) -> bool {
        self.passed_over_by(addr, self.shared.own().answered_as_us(addr, self.shared.now()))
    }

    fn passed_over_by(&self, _: SocketAddr, ourselves: bool) -> bool {
        if ourselves {
            self.shared.own().pass_over();
        }
        ourselves
    }

    fn going_to(&self, addr: SocketAddr) -> bool {
        self.dialing.contains_key(&(addr, false)) || self.dialing.contains_key(&(addr, true))
    }

    /// One on the network this machine is on said it has this torrent, and where it is.
    fn came_forward(&mut self, addr: SocketAddr) {
        let addr = normalised(addr);
        if self.passed_over(addr)
            || self.kept_close()
            || self.quiet
            || self.no_use_going(addr)
            || self.came_forward.len() >= MOST_FORWARD
        {
            return;
        }
        // Heard of before, and waiting its turn among the others: its turn is now.
        if !self.queued.insert(addr) {
            if self.came_forward.contains(&addr) {
                return;
            }
            self.known.retain(|known| *known != addr);
            self.hearsay.retain(|known| *known != addr);
        }
        self.came_forward.push_back(addr);
    }

    /// What is said first to a peer at `to`. That there is a node of the DHT here is
    /// said to one it could ask, which is one over IPv4.
    fn ours(&self, to: SocketAddr) -> Handshake {
        let v2 = matches!(&self.what, What::Here(whole) if whole.info.version == Version::Hybrid);
        let reserved = Reserved::ours(self.in_the_dht() && a_node_is_for(to), v2);
        Handshake { reserved, info_hash: self.swarm, peer_id: self.shared.peer_id }
    }

    /// Has the DHT searched for who has this torrent, when it is time: sooner with no
    /// peers than with some, however it stood when it was last searched. That we have
    /// it is said only of a torrent known to be anybody's to know of: while only its
    /// hash is known it may yet be its tracker's affair alone, and it is only looked for.
    /// Whether what the torrent does again and again can wait: it has all of it that
    /// is wanted, as things stand now, whatever its trackers were last told of it.
    /// While its files are being read through, it is as it was before: nobody is
    /// gone to meanwhile, and what is found lacking is known when they are read.
    fn can_wait(&mut self) -> bool {
        self.waits = match &self.what {
            What::Here(whole) => whole.torrent.is_finished(),
            What::Opening(..) => self.waits,
            What::Asking(_) | What::Still => false,
        };
        self.waits
    }

    fn search(&mut self) {
        let standing = matches!(self.what, What::Still) || self.alone();
        if standing || !self.in_the_dht() {
            return;
        }
        let with_none = self.lines.is_empty() && self.known.is_empty() && self.hearsay.is_empty();
        let every = if with_none { SEARCHED_WITH_NONE } else { SEARCHED_EVERY };
        // One that fetches no more is looked for with whatever else can wait, where
        // that is done together: one still fetching waits for nothing. Not for ever:
        // those told that we have it keep that for so long, and are told again
        // before then, on the beat before if the next is too far off.
        let (waits, beat) = (self.waits, &self.shared.beat);
        let (now, fresh) = (Instant::now(), |at: Instant| at + SEARCHED_NO_LATER);
        let due = |at: Instant| match waits {
            true => beat.by(at + every, SEARCHED_A_MOMENT_AFTER, fresh(at), at),
            false => at + every,
        };
        let time = self.searched_at.is_none_or(|at| now >= due(at));
        let again = |at: Instant| match (waits, self.searched_at) {
            (true, Some(searched)) => beat.later(at).min(fresh(searched)),
            _ => at,
        };
        if !time && self.search_again.is_none_or(|at| now < again(at)) {
            return;
        }
        (self.searched_at, self.search_again) = (Some(Instant::now()), None);
        self.said = matches!(self.what, What::Here(_));
        if let Some(dht) = &self.shared.dht {
            let port = self.said.then_some(self.shared.port);
            let _ = dht.try_send(Command::Search { swarm: self.swarm, port });
        }
    }

    /// The DHT is to have no more to do with this torrent: what it was asked and has not
    /// done yet, it does not do. If it cannot be told now, it is told as soon as it can.
    fn out_of_the_dht(&mut self) {
        if let Some(dht) = &self.shared.dht {
            let told = dht.try_send(Command::Forget(self.swarm));
            self.forget_owed = matches!(told, Err(mpsc::error::TrySendError::Full(_)));
        }
    }

    async fn run(mut self, mut coming: mpsc::Receiver<Event>) {
        let mut second = tokio::time::interval(Duration::from_secs(1));
        second.set_missed_tick_behavior(MissedTickBehavior::Skip);
        self.tell();
        self.tell_the_network();
        'running: loop {
            tokio::select! {
                event = coming.recv() => {
                    let Some(event) = event else { break };
                    if !self.happened(event) {
                        break;
                    }
                    // Whatever else has come meanwhile, before anything is done about it:
                    // a peer is asked once for what ten blocks arriving made room for.
                    for _ in 0..256 {
                        let Ok(event) = coming.try_recv() else { break };
                        if !self.happened(event) {
                            break 'running;
                        }
                    }
                }
                _ = second.tick() => {
                    let now = self.now();
                    self.part_from_those_kept_out();
                    self.make_room();
                    self.held_to();
                    self.pressing();
                    match &mut self.what {
                        What::Asking(fetch) => fetch.tick(now),
                        What::Opening(..) | What::Still => {}
                        What::Here(whole) => {
                            // While the disk is behind no block is read, and for a
                            // moment after none has been, however short a time it
                            // was behind: no peer is gone or late for that.
                            if self.limits.disk.held_since_asked() {
                                whole.torrent.not_read(now);
                            }
                            // Its part of the turns all the torrents have together.
                            if let Some(turns) = self.shared.turns_for(self.swarm, whole.torrent.wanting_of_us()) {
                                whole.torrent.set_upload_slots(turns, now);
                            }
                            whole.torrent.tick(now);
                        }
                    }
                    if self.forget_owed {
                        self.out_of_the_dht();
                    }
                    if self.network_owed {
                        self.tell_the_network();
                    }
                    self.ask_seeds();
                    let waits = self.can_wait();
                    self.trackers.waits(waits);
                    self.search();
                    self.act();
                    self.tell();
                }
                opened = async {
                    match &mut self.what {
                        What::Opening(_, opening) => opening.await,
                        _ => std::future::pending().await,
                    }
                } => {
                    let opened = opened.unwrap_or_else(|_| Err(io::Error::other("the disk's thread could not be started")));
                    match (opened, &self.what) {
                        (Ok((disk, have, check)), What::Opening(info, _)) => {
                            self.begin(info.clone(), disk, &have, check)
                        }
                        (Err(error), what) => {
                            if let What::Opening(info, _) = what {
                                self.unopened = Some(info.clone());
                            }
                            // Not to be waited on again: it has said all it will.
                            self.what = What::Still;
                            (self.checking, self.again) = (None, false);
                            self.stand_still(error.to_string());
                        }
                        (Ok(_), _) => {}
                    }
                }
            }
            self.act();
            self.dial();
        }
        self.wind_up(coming).await;
    }

    /// Something happened. `false` is "stop".
    fn happened(&mut self, event: Event) -> bool {
        let now = self.now();
        match event {
            Event::Peer(key, _) if !self.lines.contains_key(&key) => {}
            Event::Peer(key, FromPeer::Frame(frame)) => match (self.decoder.decode(&frame), &mut self.what) {
                (Ok(Some((message, _))), What::Here(whole)) => {
                    let verdict = whole.torrent.message(key, &message, now);
                    // One that came has said, it may be, where it listens.
                    if matches!(message, torrent_core::wire::Message::Extended { id: 0, .. })
                        && let Some(conn) = self.lines.get_mut(&key).filter(|conn| !conn.we_went)
                    {
                        conn.listens = whole.torrent.listens_at(key);
                    }
                    if let Verdict::Keep(block) = verdict {
                        let seed = self.lines.get(&key).and_then(|conn| conn.seed);
                        if let Some(seed) = seed.and_then(|seed| self.seeds.get_mut(seed)) {
                            seed.gave = true;
                        }
                        // Whatever the torrent has let go of since it was last heard
                        // out is let go before this is kept: of several things that
                        // came at once, the block may be one that comes in place of
                        // what was let go, and would go with it.
                        while let Some(output) = whole.torrent.poll_let_go() {
                            whole.let_go(output);
                        }
                        let blocks = whole.info.layout.blocks_in(block.piece) as usize;
                        let piece = whole.air.entry(block.piece).or_insert_with(|| (0..blocks).map(|_| None).collect());
                        if let Some(place) = piece.get_mut(block.index as usize) {
                            *place = Some(Held { frame, at: PIECE_HEADER_LEN });
                        }
                    }
                }
                (Ok(Some((message, _))), What::Asking(fetch)) => {
                    // One that asks for the description when all of it has just come
                    // is told nothing by one that asks no more: the torrent answers.
                    let asks = fetch.is_done() && asks_what_it_is(&message);
                    fetch.message(key, &message, now);
                    if for_the_torrent(&message) || asks {
                        self.hear(key, frame, asks);
                    }
                }
                // Its disk is being opened, for the first time: it hears this then.
                (Ok(Some((message, _))), What::Opening(..)) => {
                    let asks = asks_what_it_is(&message);
                    // Where one that came says it listens is where it is gone back
                    // to, if it goes before the torrent is here to hear it.
                    let listens = match message {
                        torrent_core::wire::Message::Extended { id: 0, payload } => {
                            let theirs = torrent_core::wire::ExtendedHandshake::decode(payload).ok();
                            theirs.and_then(|theirs| theirs.listen_port).filter(|port| *port != 0)
                        }
                        _ => None,
                    };
                    if for_the_torrent(&message) || asks {
                        self.hear(key, frame, asks);
                    }
                    if let (Some(port), Some(conn)) = (listens, self.lines.get_mut(&key).filter(|conn| !conn.we_went)) {
                        conn.listens = Some(SocketAddr::new(conn.addr.ip(), port));
                    }
                }
                _ => self.part(key),
            },
            Event::Peer(key, FromPeer::Sent(request)) => {
                if let Some(whole) = self.whole() {
                    whole.torrent.sent(key, request, now);
                }
            }
            Event::Peer(key, FromPeer::Closed(why)) => {
                self.last_parting = Some(why);
                self.part(key);
            }
            // A disk the torrent has no more: what it found is of files that have been
            // read again since, or are being.
            Event::Disk(disk, _) if disk != self.disk => {}
            Event::Disk(_, Done::Checking { done, of }) => {
                if matches!(self.what, What::Opening(..)) {
                    self.checking = Some((done, of));
                }
            }
            Event::Disk(_, Done::Checked { piece, result }) => {
                if let Some(whole) = self.whole() {
                    whole.torrent.checked(piece, result, now);
                }
            }
            // Whether or not the peer is here still: the torrent counts those it has
            // asked for.
            Event::Disk(_, Done::Leaves { peer, request, leaves }) => {
                if let Some(whole) = self.whole() {
                    whole.torrent.give_leaves(peer, request, leaves, now);
                }
            }
            Event::Disk(_, Done::Read { peer, request, data }) => {
                let full = self
                    .lines
                    .get(&peer)
                    .is_some_and(|conn| conn.line.to_write.try_send(ToPeer::Block { request, data }).is_err());
                if full {
                    self.part(peer);
                }
            }
            // Nothing can be kept and nothing given: the torrent stands still, and says why.
            Event::Disk(_, Done::Moved { to, result, answer }) => {
                self.moving = None;
                // Where its files are kept from now on: where they are read again
                // from, should that be asked.
                if result.is_ok() {
                    self.dir = to;
                }
                let _ = answer.send(result);
            }
            Event::Disk(_, Done::Failed(why) | Done::Unbegun(why)) => {
                self.moving = None;
                self.stand_still(why)
            }
            Event::Came { stream, theirs, addr } => self.meet(stream, theirs, addr, false, false, None),
            // One that was called off meanwhile is not taken up, though it got through.
            Event::Dialed { addr, punched, result } => match (self.dialing.remove(&(addr, punched)), result) {
                (None, _) => {}
                (Some(dial), Ok((stream, theirs, hiding))) => {
                    // One that was asked to hide and would not is not asked first again
                    // for a while, by any torrent, whatever becomes of it here.
                    let in_the_open = &self.shared.in_the_open;
                    let mut in_the_open = in_the_open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    in_the_open.met(normalised(addr), hiding, Instant::now());
                    drop(in_the_open);
                    // Reached the one way, it is not wanted the other.
                    if let Some(other) = self.dialing.remove(&(addr, !punched)) {
                        other.task.abort();
                    }
                    self.meet(stream, theirs, addr, true, dial.stranger, Some(dial.place));
                }
                (Some(dial), Err(unmet)) => {
                    self.leave_alone(addr, !unmet.reached, dial.stranger, false);
                    // It may be behind a router that lets nothing in: one that told
                    // of it may bring us together. Not twice over for the one peer;
                    // and not one that was there and would not have us, which is so
                    // by whatever way it is gone to.
                    let now = self.now();
                    if let Some(whole) = self.whole().filter(|_| !punched && !unmet.reached) {
                        whole.torrent.unreachable(addr, now);
                    }
                }
            },
            Event::Found(peers) => self.found(peers, false),
            // What nodes say of who has a torrent is the word of strangers; and of a
            // torrent that is its tracker's affair alone it is not heard at all, whoever
            // says it and whether or not it was asked.
            Event::Dht(Found::Peers(peers)) if self.in_the_dht() => self.found(peers, true),
            Event::Dht(Found::Peers(_)) => {}
            Event::Local(addr) => self.came_forward(addr),
            Event::Tree(root, tree) => {
                let now = self.now();
                if let Some(whole) = self.whole() {
                    whole.torrent.give_tree(root, tree, now);
                }
            }
            Event::Dht(Found::Searched { .. }) if !self.in_the_dht() => {}
            Event::Dht(Found::Searched { asked, told }) => {
                self.searched = Some((asked, told));
                // Nobody was asked, or nobody heard that we have it: the node knew nobody
                // yet, or nobody answered. Until somebody has heard, nobody will find us
                // there; so it is tried again soon, and each time less soon.
                if asked == 0 || (self.said && told == 0) {
                    self.search_again = Some(Instant::now() + self.search_soon);
                    self.search_soon = (self.search_soon * 2).min(SEARCHED_WITH_NONE);
                } else {
                    self.search_soon = SEARCHED_OF_NOBODY;
                }
            }
            Event::Stream(ask) => self.reading(ask),
            Event::Files(choice) => self.choosing(choice),
            Event::Recheck(answer) => self.recheck(answer),
            Event::Move { to, answer } => self.move_to(to, answer),
            // Of one that is under way: the disk looks between one reading of a file
            // and the next. With none there is nothing to give up.
            Event::GiveUpMove => {
                if let Some(carried) = &self.moving {
                    carried.off.store(true, Ordering::Relaxed);
                }
            }
            Event::Trackers(ask, answer) => drop(answer.send(self.ask_trackers(ask))),
            Event::Peers(answer) => drop(answer.send(self.peers())),
            Event::Seeds(true, urls, answer) => drop(answer.send(self.add_seeds(urls))),
            Event::Seeds(false, urls, answer) => drop(answer.send(Ok(self.remove_seeds(&urls)))),
            Event::Stop(within) => {
                self.parting_within = within;
                return false;
            }
            Event::Remove { files, answer } => {
                self.removing = Some((files, answer));
                return false;
            }
        }
        true
    }

    /// The torrent can go no further, and says why.
    fn stand_still(&mut self, why: String) {
        self.error = Some(why);
        for key in self.lines.keys().copied().collect::<Vec<_>>() {
            self.part(key);
        }
        if let Some(whole) = self.whole() {
            whole.disk = None;
        }
        self.readers.let_go();
        self.tell_the_network();
        self.tell();
    }

    /// Whoever has the torrent says which of its files it wants, or asks about them.
    fn choosing(&mut self, choice: Choice) {
        let now = self.now();
        let not_yet = || "what the torrent is, is not known yet".to_owned();
        match choice {
            Choice::Order { order, answer } => {
                self.order = order;
                if let Some(whole) = self.whole() {
                    whole.torrent.set_order(order);
                }
                let _ = answer.send(Ok(()));
            }
            Choice::SuperSeed { on, answer } => {
                self.super_seed = on;
                // Over: its peers are told of all the rest at once. Begun, it is so
                // for the peers of the next time it has everything as it starts:
                // those it has know what is here.
                if !on && let Some(whole) = self.whole() {
                    whole.torrent.show_everything(now);
                    self.act();
                }
                let _ = answer.send(Ok(()));
            }
            Choice::Info { answer } => {
                let info = match &self.what {
                    What::Here(whole) => Ok(whole.info.clone()),
                    What::Opening(info, _) => Ok(info.clone()),
                    What::Asking(_) | What::Still => Err(not_yet()),
                };
                let _ = answer.send(info);
            }
            Choice::Have { answer } => {
                let have = match &self.what {
                    What::Here(whole) => Ok(whole.torrent.have().clone()),
                    _ => Err(not_yet()),
                };
                let _ = answer.send(have);
            }
            Choice::Whole { lengths, answer } => {
                // Of one that stands as it should, with its files where it says: not
                // while they are being taken somewhere, or away.
                let settled = self.error.is_none() && self.moving.is_none() && self.removing.is_none();
                let mut whole = Vec::new();
                if let (What::Here(here), true) = (&self.what, settled) {
                    let (layout, have) = (&here.info.layout, here.torrent.have());
                    let journal = journal_path(&self.state, &self.swarm);
                    let places = disk::places(&self.dir, &here.info, self.folder, &journal).unwrap_or_default();
                    for (file, (extent, place)) in layout.files().iter().zip(places).enumerate() {
                        let asked_for = extent.length > 0 && lengths.binary_search(&extent.length).is_ok();
                        if let (true, Some(place)) = (asked_for, place)
                            && choice::here_of(layout, have, file) == extent.length
                        {
                            whole.push((extent.length, place));
                        }
                    }
                }
                let _ = answer.send(whole);
            }
            Choice::Get { answer } => {
                let chosen = &self.chosen;
                let files = match &self.what {
                    What::Here(whole) => {
                        let (layout, have) = (&whole.info.layout, whole.torrent.have());
                        let wanted = wanted(&whole.info, chosen);
                        let state =
                            |(file, priority)| FileState { priority, here: choice::here_of(layout, have, file) };
                        Ok(wanted.into_iter().enumerate().map(state).collect())
                    }
                    _ => Err(not_yet()),
                };
                let _ = answer.send(files);
            }
            Choice::Set { files, answer } => {
                // Whatever the torrent has said and has not been done yet is done
                // first: a piece it has just found right is counted as come before
                // what is left is counted anew, and not once more after.
                self.act();
                let refused = match (&self.what, &self.error) {
                    (_, Some(error)) => Some(error.clone()),
                    (What::Here(whole), None) if files.len() != whole.info.files.len() => Some(format!(
                        "the torrent has {} files, and {} were spoken of",
                        whole.info.files.len(),
                        files.len()
                    )),
                    (What::Here(_), None) => None,
                    _ => Some(not_yet()),
                };
                let What::Here(whole) = &mut self.what else { return drop(answer.send(Err(not_yet()))) };
                if let Some(refused) = refused {
                    return drop(answer.send(Err(refused)));
                }
                let was_finished = whole.torrent.is_finished();
                let chosen = Wanted::Each(files);
                let apart = apart(&whole.info, &chosen);
                whole.want(&chosen, now);
                let finished = whole.torrent.is_finished();
                // Whoever reads a file and waits for what will not come now waits no more.
                let picker = whole.torrent.picker();
                self.readers.chosen(|piece| picker.priority(piece) > SKIP);
                self.chosen = chosen;
                // More is wanted than was, of a torrent that wanted nothing: those it
                // parted from, having nothing to ask of them, are gone back to.
                if was_finished && !finished {
                    self.go_back();
                }
                // How it stands now is told before whoever asked hears that it was
                // done: which is when what was kept of the files wanted now is in them,
                // and that is for the disk to say. What comes of them from now is
                // written to them: the disk hears of this before it hears of that.
                self.act();
                self.tell();
                match self.whole().and_then(|whole| whole.disk.as_ref()) {
                    Some(disk) => disk.ask(Job::Choose { apart, answer }),
                    None => drop(answer.send(Err("the torrent was stopped".to_owned()))),
                }
            }
        }
    }

    /// Those that were here and went, for no fault of theirs, are gone to again: there
    /// is something to ask of them now. One a tracker or whoever added the torrent
    /// named, as such; one only a stranger told of, as that, if strangers are heard.
    fn go_back(&mut self) {
        let private = matches!(&self.what, What::Here(whole) if whole.info.private);
        let were: Vec<(SocketAddr, bool)> = self
            .tried
            .iter()
            .filter(|(_, tried)| !tried.unreached)
            .map(|(addr, tried)| (*addr, tried.stranger))
            .collect();
        for (addr, stranger) in were {
            self.tried.remove(&addr);
            if self.no_use_going(addr) || (stranger && private) {
                continue;
            }
            let (list, most) = if stranger { (&mut self.hearsay, MOST_HEARSAY) } else { (&mut self.known, MOST_KNOWN) };
            if list.len() < most && self.queued.insert(addr) {
                list.push_back(addr);
            }
        }
    }

    /// Something that reads a file of the torrent asks for it, or for bytes of it.
    fn reading(&mut self, ask: Ask) {
        // Whatever the torrent has said and has not been done yet is done first: a
        // piece it has just found right is asked to be written before it is asked to
        // be read, or what is read is what was in its place before.
        self.act();
        let cannot = match (&self.what, &self.error) {
            (_, Some(error)) => Some(error.clone()),
            (What::Here(_), None) => None,
            (What::Still, None) => Some("the torrent was stopped".to_owned()),
            (What::Asking(_) | What::Opening(..), None) => Some("what the torrent is, is not known yet".to_owned()),
        };
        let What::Here(whole) = &mut self.what else { return refuse(ask, cannot) };
        if cannot.is_some() {
            return refuse(ask, cannot);
        }
        match ask {
            Ask::Open { file, answer } => {
                // Nothing comes of a file that is not wanted: it is to be chosen first.
                let chosen = wanted(&whole.info, &self.chosen).get(file).is_none_or(|wanted| *wanted > SKIP);
                let opened = match chosen {
                    true => self.readers.open(&whole.info.layout, file),
                    false => Err(crate::stream::NOT_WANTED.to_owned()),
                };
                let _ = answer.send(opened);
            }
            Ask::Read { reader, at, answer } => {
                let (picker, quiet) = (whole.torrent.picker(), self.quiet);
                // What is not here comes if it is wanted, to one that has to do
                // with somebody: whoever reads is not left waiting for what will not.
                let comes = |piece| match picker.priority(piece) > SKIP {
                    _ if quiet => Err(crate::stream::NOT_COMING),
                    true => Ok(()),
                    false => Err(crate::stream::NOT_WANTED),
                };
                let job = self.readers.read(&whole.info.layout, whole.torrent.have(), &reader, at, comes, answer);
                if let Some(job) = job {
                    whole.ask(job);
                }
            }
        }
        self.pressing();
    }

    /// The torrent is told which pieces are waited for by those that read its files,
    /// when those are not the ones it was last told.
    fn pressing(&mut self) {
        if let What::Here(whole) = &mut self.what
            && let Some(urgent) = self.readers.pressing(&whole.info.layout, whole.torrent.have())
        {
            whole.torrent.set_urgent(urgent);
        }
    }

    /// Peers were heard of: from a tracker or the user, or, as `hearsay`, from a peer.
    fn found(&mut self, peers: Vec<SocketAddr>, hearsay: bool) {
        // One that has to do with nobody keeps nobody to go to, whoever tells of them.
        if self.quiet {
            return;
        }
        for addr in peers {
            let addr = normalised(addr);
            // Ourselves, as every tracker that lists us tells of us: passed over.
            if self.passed_over(addr) {
                continue;
            }
            if !hearsay {
                // Told of by one whose word counts, whoever told of it first and however
                // far it has been gone to since: it is a stranger's word alone no more.
                if matches!(self.what, What::Asking(_)) && self.vouched.len() < MOST_KNOWN {
                    self.vouched.insert(addr);
                }
                for punched in [false, true] {
                    if let Some(dial) = self.dialing.get_mut(&(addr, punched)) {
                        dial.stranger = false;
                    }
                }
                for conn in self.lines.values_mut().filter(|conn| conn.we_went && conn.addr == addr) {
                    conn.stranger = false;
                }
                let waiting = self.queued.contains(&addr).then(|| self.hearsay.iter().position(|known| *known == addr));
                if let Some(at) = waiting.flatten() {
                    self.hearsay.remove(at);
                    self.known.push_back(addr);
                    continue;
                }
            }
            let taken = self.no_use_going(addr);
            // A peer tells of one that was gone to a while ago and not reached: it may
            // be who brings us together, where nobody that could was known of then.
            if hearsay && self.tried.get(&addr).is_some_and(|tried| tried.unreached) {
                let now = self.now();
                if let Some(whole) = self.whole() {
                    whole.torrent.unreachable(addr, now);
                }
            }
            let (list, most) = if hearsay { (&mut self.hearsay, MOST_HEARSAY) } else { (&mut self.known, MOST_KNOWN) };
            if !taken && list.len() < most && self.queued.insert(addr) {
                list.push_back(addr);
            }
        }
    }

    /// The description has come, from peers and with the hash it should have.
    fn described(&mut self, bytes: Vec<u8>) {
        match Info::from_bytes(&bytes, &Limits::default()) {
            Ok((info, _)) => self.described_as(info, bytes),
            Err(error) => self.stand_still(format!("the torrent's description cannot be read: {error}")),
        }
    }

    /// What the torrent is, is known: as peers gave it, or as whoever has the torrent
    /// did, who read it as it saw fit. `bytes` are the description as it is written.
    fn described_as(&mut self, mut info: Info, bytes: Vec<u8>) {
        // Whoever is connected was greeted as by one who knows nothing, and has said what
        // it has to one who could not tell what that meant: which was kept, and they are
        // the torrent's peers when its disk is open (`Running::take_up`). Not one that
        // only a stranger told of, if strangers are not to be heard.
        self.lines.retain(|_, conn| !(info.private && conn.stranger && conn.we_went));
        // Nor one from where a lie came, of what the torrent is: nobody from there is
        // met again, and one that is here already is not kept for having come sooner.
        self.lines.retain(|_, conn| !self.banned.contains(&conn.addr.ip()));
        let vouched = std::mem::take(&mut self.vouched);
        if info.private {
            // Its tracker's affair alone, it turns out: what strangers said of who has
            // it is forgotten, those being gone to on their word are called off, and
            // strangers are asked no more. One that came forward and that the tracker
            // told of as well is the tracker's still.
            for addr in self.hearsay.drain(..) {
                self.queued.remove(&addr);
            }
            for addr in std::mem::take(&mut self.came_forward) {
                if vouched.contains(&addr) {
                    self.known.push_back(addr);
                } else {
                    self.queued.remove(&addr);
                }
            }
            self.dialing.retain(|_, dial| {
                if dial.stranger {
                    dial.task.abort();
                }
                !dial.stranger
            });
            self.searched = None;
            self.out_of_the_dht();
        }
        self.name = Some(info.name.clone());
        // What its pieces are to hash to is not in its description, where it is of the
        // second version and known by that: it is asked of the peers the description
        // came from, and of whoever comes, and the torrent is taken up when it is
        // here. After what is its trackers' affair alone has been made so, and not
        // before. One whose files are each no more than a piece has it all in its
        // description; and one that turns out to be of both versions stands here.
        if !checked(&info, self.only_v2) {
            let now = self.now();
            let wanted = info.layers_wanted().filter(|_| self.only_v2);
            let asked = wanted.as_ref().and_then(|wanted| layers::Fetch::new(info.piece_length, wanted));
            match (asked, &mut self.what) {
                (Some(asked), What::Asking(fetch)) => {
                    // Not of those that were let go just now, of whom nothing was
                    // said to what asks.
                    fetch.ask_layers(asked, |key| self.lines.contains_key(&key), now);
                    self.undescribed = Some((info, bytes));
                    // What is its trackers' affair alone is looked for nowhere else
                    // from now, and not from when the rest of it has come.
                    self.tell_the_network();
                    return self.tell();
                }
                (None, _) if wanted.is_some_and(|wanted| wanted.is_empty()) && info.take_layers(&BTreeMap::new()) => {}
                _ => return self.stand_still(Error::OnlyV2.to_string()),
            }
        }
        self.take_up_described(Arc::new(info), bytes, None);
    }

    /// What the pieces of the torrent's files are to hash to has come from its peers,
    /// each run of it held against the root of its file: with its description, that is
    /// the torrent.
    fn layered(&mut self, layers: Layers) {
        // Every run of it was held against the root of its file as it came. All of it
        // is held against them once more before it is kept, where nothing waits.
        let Some((mut info, bytes)) = self.undescribed.take() else { return };
        if !info.take_proven_layers(&layers) {
            return self.stand_still(Error::OnlyV2.to_string());
        }
        self.take_up_described(Arc::new(info), bytes, Some(layers));
    }

    /// All that the torrent is has come from its peers: it is kept for another time,
    /// and its disk is opened.
    fn take_up_described(&mut self, info: Arc<Info>, bytes: Vec<u8>, layers: Option<Layers>) {
        // Where one that came to us says it listens is not where it came from: it is
        // kept, for if it is gone back to.
        if let What::Asking(fetch) = &self.what {
            for (key, conn) in self.lines.iter_mut().filter(|(_, conn)| !conn.we_went) {
                if let Some(port) = fetch.listens(*key) {
                    conn.listens = Some(SocketAddr::new(conn.addr.ip(), port));
                }
            }
        }
        // Where its files are to be read first, which may be long, nobody is kept
        // waiting for it: they are let go, and gone back to first of all. So are
        // those of a torrent that is its tracker's affair alone: they were told that
        // its description may be asked of us, which it may not, and to take that
        // back is more than to greet them anew.
        if self.start != Start::Journal || info.private {
            self.go_back_to(self.lines.keys().copied().collect());
        }
        let (swarm, state, opened, with) =
            (self.swarm, self.state.clone(), info.clone(), self.open_with(self.start, self.had));
        // What it is, is kept whether or not its files are ever read: one that is
        // stopped while it waits its turn to be has not to ask its peers again.
        let described = opened.clone();
        let keep = move || {
            keep_description(&state, &swarm, &bytes)?;
            if let Some(layers) = layers {
                if !described.holds_layers(&layers) {
                    return Err(io::Error::other(
                        "what the torrent's pieces are to hash to does not come to its files",
                    ));
                }
                keep_torrent(&state, &swarm, &bytes, &layers)?;
            }
            Ok(())
        };
        let reads = self.start != Start::Journal;
        let looks = self.shared.config.here_already && !self.quiet && !self.had && self.start != Start::Check;
        // Looked for what is here already of its files, if that is done; and whether
        // or not, for files a run before this put there and did not read. Not of one
        // that has to do with nobody, which reads nothing it was not asked to.
        let opening = match self.quiet {
            false => in_turn_with_what_is_here(self.shared.clone(), reads, looks, keep, opened, with),
            true => in_turn(&self.shared.reading, &self.off, reads, keep, move || open(opened, with)),
        };
        // Its files are read from now, if they are to be, and not from when it is
        // first said how far that has come.
        self.checking = (self.start != Start::Journal).then(|| (0, info.piece_count()));
        self.what = What::Opening(info, opening);
        self.tell_the_network();
        self.tell();
    }

    /// What the torrent's disk is opened with, now.
    fn open_with(&self, start: Start, had: bool) -> Open {
        Open {
            swarm: self.swarm,
            dir: self.dir.clone(),
            state: self.state.clone(),
            start,
            folder: self.folder,
            chosen: self.chosen.clone(),
            events: self.events.clone(),
            disk: self.disk,
            off: self.off.clone(),
            heard: true,
            behind: self.limits.disk.clone(),
            had,
            whole: self.shared.config.preallocate,
            mark: self.shared.config.mark_unfinished,
            like: Vec::new(),
        }
    }

    /// The torrent's files are read again, all of them, and nothing is taken on trust
    /// of what is here: for when something else has had its hands on them. Until that
    /// is done nobody is connected, there being nothing that is known to be here to
    /// give, and nowhere that what came would be known to belong. Those that were
    /// here are gone back to after.
    fn recheck(&mut self, answer: oneshot::Sender<Result<(), String>>) {
        // Whatever the torrent has said and has not been done yet is done first: a
        // piece it has just found right is asked to be written before the disk is
        // closed, and is there to be found when the files are read.
        self.act();
        let cannot = match (&self.what, &self.error) {
            (_, Some(error)) => Some(error.clone()),
            // Where they are is where they would be read: that is known first.
            (What::Here(_), None) if self.moving.is_some() => Some("the torrent's files are being moved".to_owned()),
            (What::Here(whole), None) if whole.disk.is_some() => None,
            (What::Opening(..), None) => Some("the torrent's files are being read already".to_owned()),
            (What::Asking(_), None) => Some("what the torrent is, is not known yet".to_owned()),
            (What::Here(_) | What::Still, None) => Some("the torrent was stopped".to_owned()),
        };
        if let Some(cannot) = cannot {
            return drop(answer.send(Err(cannot)));
        }
        // A web server that is let go for this is not held to have failed.
        let seeds: Vec<(u32, Option<Instant>)> = self.seeds.iter().map(|seed| (seed.failed, seed.again)).collect();
        for key in self.lines.keys().copied().collect::<Vec<_>>() {
            self.part(key);
        }
        for (seed, (failed, again)) in self.seeds.iter_mut().zip(seeds) {
            (seed.failed, seed.again) = (failed, again);
        }
        // Those being gone to are called off, and gone to when this is done; as are
        // those that were here, who went for no fault of theirs.
        for ((addr, _), dial) in std::mem::take(&mut self.dialing) {
            dial.task.abort();
            let list = if dial.stranger { &mut self.hearsay } else { &mut self.known };
            if self.queued.insert(addr) {
                list.push_back(addr);
            }
        }
        self.go_back();
        // Whoever reads a file of it reads no more: what it would read may not be
        // there. They are forgotten with that, and are in the way of nobody who
        // reads after.
        self.readers.let_go();
        self.readers = Readers::default();
        // How it stands is said, and a tracker told, with all it has fetched and
        // given until now: from here it is what it was that is said, until it is
        // known anew.
        self.tell();
        let What::Here(mut whole) = std::mem::replace(&mut self.what, What::Still) else { return };
        self.before.downloaded += whole.torrent.downloaded();
        self.before.uploaded += whole.torrent.uploaded();
        self.before.wasted += whole.torrent.wasted();
        // What the disk it had says from here on is of a torrent that is no more.
        self.disk += 1;
        let (info, disk, with) = (whole.info.clone(), whole.disk.take(), self.open_with(Start::Check, false));
        let opened = info.clone();
        // All that was asked of the disk is done, and safe, before the files are
        // read: what could not be made safe may read as if it were, being in the
        // system's keeping still, and is not to be written down as here for that.
        // And it is done whether or not they are read: one that is stopped while it
        // waits its turn has its disk at rest before anything else is done with it.
        let close = move || disk.map_or(Ok(()), |disk| disk.close().map_err(io::Error::other));
        let opening = in_turn(&self.shared.reading, &self.off, true, close, move || open(opened, with));
        (self.checking, self.again) = (Some((0, info.piece_count())), true);
        self.what = What::Opening(info, opening);
        self.tell_the_network();
        self.tell();
        let _ = answer.send(Ok(()));
    }

    /// How it stands with each peer, in the order they were connected with. Web
    /// servers asked as peers are not peers: [`Stats::seeds`] has those.
    fn peers(&self) -> Vec<PeerInfo> {
        let torrent = match &self.what {
            What::Here(whole) => Some(&whole.torrent),
            _ => None,
        };
        let mut peers: Vec<(&PeerKey, &Conn)> = self.lines.iter().filter(|(_, conn)| conn.seed.is_none()).collect();
        peers.sort_by_key(|(key, _)| key.0);
        let said = |(key, conn): (&PeerKey, &Conn)| {
            let view = torrent.and_then(|torrent| torrent.peer(*key));
            // What it calls itself, sooner than what its id is read as.
            let calls_itself = match (&view, &self.what) {
                (Some(view), _) => view.client.clone(),
                (None, What::Asking(fetch)) => fetch.client(*key).map(str::to_owned),
                (None, _) => None,
            };
            let client = calls_itself.or_else(|| conn.id.client());
            let Conn { addr, id, we_went, utp, hidden, .. } = *conn;
            PeerInfo { addr, id, client, we_went, utp, hidden, view }
        };
        peers.into_iter().map(said).collect()
    }

    /// Takes on web seeds, asked from now as those the torrent came with are. Says how
    /// many were new.
    fn add_seeds(&mut self, urls: Vec<String>) -> Result<usize, String> {
        if let Some(none) = urls.iter().find(|url| !WebSeed::is_one(url, &self.shared.config)) {
            return Err(format!("{none} is not an address a web seed is asked at"));
        }
        let mut new = 0;
        for url in urls {
            if let Some(took) = WebSeed::take(&mut self.seeds, url) {
                // What is remembered of whoever had the place before is not of this one.
                if let Some(at) = took {
                    self.gone.retain(|(_, whence, _)| !matches!(whence, Whence::Seed(seed) if *seed == at));
                }
                new += 1;
            }
        }
        self.ask_seeds();
        self.act();
        self.tell();
        Ok(new)
    }

    /// Takes web seeds away: they are asked no more, from now. Says how many there
    /// were of them.
    fn remove_seeds(&mut self, urls: &[String]) -> usize {
        let mut were = 0;
        for at in 0..self.seeds.len() {
            if self.seeds[at].away || !urls.contains(&self.seeds[at].url) {
                continue;
            }
            were += 1;
            let asked: Vec<PeerKey> =
                self.lines.iter().filter(|(_, conn)| conn.seed == Some(at)).map(|(key, _)| *key).collect();
            // Its going is our doing and no failing of its: it is left alone no
            // longer for it, should it be given again.
            let (failed, again) = (self.seeds[at].failed, self.seeds[at].again);
            for key in asked {
                self.part(key);
            }
            let seed = &mut self.seeds[at];
            (seed.failed, seed.again, seed.away) = (failed, again, true);
        }
        self.act();
        self.tell();
        were
    }

    /// What whoever has the torrent wants of its trackers: how many it was done with.
    fn ask_trackers(&mut self, ask: OfTrackers) -> Result<usize, String> {
        if self.quiet {
            return Err(QUIET.to_owned());
        }
        let done = match ask {
            OfTrackers::Add(tiers) => {
                if let Some(none) = tiers.iter().flatten().find(|url| !Trackers::is_one(url)) {
                    return Err(format!("{none} is not the address of a tracker"));
                }
                self.shared.parting().here_again(&self.swarm, tiers.iter().flatten());
                self.trackers.add(tiers)
            }
            OfTrackers::Remove(urls) => self.trackers.remove(&urls),
            OfTrackers::Tier(url, tier) if self.trackers.set_tier(&url, tier) => 1,
            OfTrackers::Tier(url, tier) => {
                return Err(format!("{url} is none of the torrent's trackers, or it has no tier {tier} to be put in"));
            }
            OfTrackers::Now if self.trackers.announce() => self.trackers.list().len(),
            OfTrackers::Now => return Err("the torrent has no trackers".to_owned()),
            OfTrackers::One(url) if self.trackers.announce_to(&url) => 1,
            OfTrackers::One(url) => return Err(format!("{url} is none of the torrent's trackers")),
        };
        self.tell();
        Ok(done)
    }

    /// The torrent's files are kept in another folder from now on, and those there are,
    /// taken there. It goes on as it was meanwhile: what comes while they are taken
    /// is written when they are there.
    fn move_to(&mut self, to: PathBuf, answer: oneshot::Sender<Result<Vec<PathBuf>, String>>) {
        let cannot = match (&self.what, &self.error) {
            (_, Some(error)) => Some(error.clone()),
            (What::Here(_), None) if self.moving.is_some() => {
                Some("the torrent's files are being moved already".to_owned())
            }
            (What::Here(whole), None) if whole.disk.is_some() => None,
            // Which files it has is not known, nor then what would be in their way.
            (What::Asking(_), None) => Some("what the torrent is, is not known yet".to_owned()),
            (What::Opening(..), None) => Some("the torrent's files are being read".to_owned()),
            (What::Here(_) | What::Still, None) => Some("the torrent was stopped".to_owned()),
        };
        if let Some(cannot) = cannot {
            return drop(answer.send(Err(cannot)));
        }
        if let Some(disk) = self.whole().and_then(|whole| whole.disk.as_ref()) {
            let carried = Arc::new(Carried::default());
            disk.ask(Job::Move { to, answer, carried: carried.clone() });
            self.moving = Some(carried);
        }
    }

    /// The disk is open: the torrent is one like any other from here.
    fn begin(&mut self, info: Arc<Info>, disk: Disk, have: &Bitfield, check: Option<Check>) {
        // A torrent begun from what was written down has had no reading: what the
        // last one came to, if there was one, is what is said still.
        if let Some(check) = check {
            self.check = Some(Arc::new(Check { asked: self.again, ..check }));
        }
        self.decoder = Decoder::for_pieces(info.piece_count());
        let mut whole = Whole::new(&self.shared, info, disk, have, &self.chosen, self.super_seed);
        whole.torrent.set_order(self.order);
        if whole.torrent.have().all() {
            // Found whole, and not made so by us. One that was made whole while it
            // ran, and is found whole when its files are read again, was that still.
            self.phase.send_if_modified(|phase| {
                let found = matches!(*phase, Phase::Fetching | Phase::Paused);
                if found {
                    *phase = Phase::Whole;
                }
                found
            });
        }
        (self.checking, self.again) = (None, false);
        self.what = What::Here(Box::new(whole));
        self.take_up();
        // Now it may be said that we have it: at once, not when it is next time to look.
        (self.searched_at, self.search_again) = (None, None);
        self.tell_the_network();
        self.ask_seeds();
        self.tell();
    }

    /// Those that were here while it was asked what the torrent is are its peers from
    /// here, and hear what they said meanwhile: what they have, whether we may ask
    /// them, what they go by. Nobody is let go to be gone to again, which takes a
    /// while, and a place with one that may have none left by then. Where there is
    /// something of the torrent here already, they are let go after all: they were told
    /// that we have nothing, and what one has is said first or not at all.
    fn take_up(&mut self) {
        let mut keys: Vec<PeerKey> = self.lines.keys().copied().collect();
        keys.sort_unstable();
        let now = self.now();
        let What::Here(whole) = &mut self.what else { return };
        if !whole.torrent.have().none() {
            return self.go_back_to(keys);
        }
        let (mut gone, mut wrong) = (Vec::new(), Vec::new());
        for key in keys {
            let Some(conn) = self.lines.get_mut(&key) else { continue };
            // One that said more than was kept: it is asked again what it has.
            let Some(heard) = conn.heard.take() else {
                gone.push(key);
                continue;
            };
            whole.torrent.peer_connected(key, Hello { told_nothing: heard.told_nothing, ..heard.hello }, now);
            // What is no message of this torrent, as long a list of what it has as
            // no torrent of so few pieces has, is the end of it here as it is of
            // one that says it now.
            let understood = heard.frames.iter().all(|frame| match self.decoder.decode(frame) {
                Ok(Some((message, _))) => {
                    whole.torrent.message(key, &message, now);
                    true
                }
                _ => false,
            });
            if !understood {
                wrong.push(key);
            } else if !conn.we_went
                && let Some(listens) = whole.torrent.listens_at(key)
            {
                conn.listens = Some(listens);
            }
        }
        self.go_back_to(gone);
        for key in wrong {
            self.part(key);
        }
    }

    /// Lets peers go to be gone back to, first of all: they are known to be there.
    fn go_back_to(&mut self, keys: Vec<PeerKey>) {
        let mut were = Vec::new();
        for key in keys {
            if let Some(conn) = self.lines.remove(&key) {
                if let What::Here(whole) = &mut self.what {
                    whole.torrent.peer_closed(key, Time::from_micros(self.began.elapsed().as_micros() as u64));
                }
                were.extend(conn.listens);
            }
        }
        for addr in were.into_iter().rev() {
            if self.queued.insert(addr) {
                self.known.push_front(addr);
            }
        }
    }

    /// Keeps what a peer said for the torrent to hear when it is here. One that says
    /// more than is kept is heard no more, and is let go when the torrent is.
    fn hear(&mut self, key: PeerKey, frame: Vec<u8>, asks: bool) {
        let Some(conn) = self.lines.get_mut(&key) else { return };
        let Some(heard) = &mut conn.heard else { return };
        if asks && heard.asking >= HEARD_ASKING {
            return;
        }
        if heard.frames.len() >= HEARD_MESSAGES || heard.bytes + frame.len() > HEARD_BYTES {
            conn.heard = None;
            return;
        }
        heard.asking += usize::from(asks);
        heard.bytes += frame.len();
        heard.frames.push(frame);
    }

    /// A peer and we have shaken hands, or it has and we are about to.
    fn meet(
        &mut self,
        stream: Sock,
        theirs: Handshake,
        addr: SocketAddr,
        we_went: bool,
        stranger: bool,
        place: Option<Place>,
    ) {
        let addr = normalised(addr);
        // One that has to do with nobody says nothing to one that comes, not who it
        // is either: it is let go as it would be were the torrent not here.
        if self.quiet {
            return;
        }
        if theirs.peer_id == self.shared.peer_id {
            if we_went {
                // Ourselves, by an address somebody gave us: not one to go to again,
                // for any torrent. The place and not all of the address: others may
                // be behind it with us.
                self.shared.own().itself(addr, self.shared.now());
            } else {
                // And the side that came is told whom it came to before it is let go:
                // hearing nothing, it would take this for a peer gone, and come again.
                // That it came is what its end is believed by, when it hears.
                self.shared.own().came_as_ourselves(self.shared.now());
                let mut ours = Vec::with_capacity(HANDSHAKE_LEN);
                self.ours(addr).encode(&mut ours);
                tokio::spawn(stream.say_and_close(ours));
            }
            return;
        }
        let opening = matches!(self.what, What::Opening(..));
        if opening || self.alone() || self.shut(addr.ip()) {
            return;
        }
        let already = self.lines.iter().find(|(_, conn)| conn.id == theirs.peer_id);
        if let Some((key, went, at)) = already.map(|(key, conn)| (*key, conn.we_went, conn.addr.ip())) {
            // Here already. Unless each went to the other at the one moment: were each
            // then to keep the first it saw, each might keep what the other lets go, and
            // both be left with nothing. So both keep the same one, the one gone on by
            // whichever of the two has the greater name. Only for one that is where the
            // other is: a name is anybody's to take, and nobody else's connection is let
            // go for it.
            let the_one = we_went == (self.shared.peer_id > theirs.peer_id);
            if went == we_went || at != addr.ip() || !the_one {
                return;
            }
            self.part(key);
        }
        // No place for one more, or none for one more from where this one is.
        let config = &self.shared.config;
        if self.lines.len() >= config.most_peers || self.peers_there(addr.ip(), false) >= config.peers_from_one_address
        {
            return;
        }
        // Nor among the peers of all the torrents, for one that came: one gone to has
        // had its place since it was. Then this torrent is in want of a place.
        let has = self.peers_of_ours() + self.dialing.len();
        let Some(place) = place.or_else(|| self.shared.a_place(has)) else {
            self.shared.wants(has);
            return;
        };
        let key = PeerKey(self.next_key);
        self.next_key += 1;
        let mut greeting = Vec::new();
        if !we_went {
            greeting.reserve(HANDSHAKE_LEN);
            self.ours(addr).encode(&mut greeting);
        }
        let wrap = move |what| Event::Peer(key, what);
        let (hidden, utp) = (stream.hidden(), stream.over_utp());
        let limits = self.limits.clone();
        let line = peer::run(stream, greeting, self.decoder, TO_WRITE, limits, self.events.clone(), wrap);
        // One that came over uTP came from the socket it listens at.
        let listens = (we_went || utp).then_some(addr);
        // What we know is in our handshake always; what both know is what the peer's adds.
        let hello = Hello {
            fast: theirs.reserved.fast(),
            extended: theirs.reserved.extension_protocol(),
            addr: Some(addr),
            dialed: we_went,
            // Nor is one over IPv6 told the port of ours, or asked for the port of its.
            dht: theirs.reserved.dht() && a_node_is_for(addr),
            utp,
            told_nothing: false,
            server: false,
        };
        // Met while it is asked what the torrent is, what it says is kept for the torrent.
        let asking = matches!(self.what, What::Asking(_));
        let heard = asking.then(|| Heard { hello, frames: Vec::new(), bytes: 0, told_nothing: false, asking: 0 });
        let (id, _place) = (theirs.peer_id, Some(place));
        let conn = Conn { line, addr, we_went, stranger, listens, hidden, utp, id, seed: None, heard, _place };
        self.lines.insert(key, conn);
        let now = self.now();
        match &mut self.what {
            What::Asking(fetch) => fetch.peer_connected(key, hello, now),
            What::Opening(..) | What::Still => {}
            What::Here(whole) => whole.torrent.peer_connected(key, hello, now),
        }
    }

    /// A peer is not to be tried again for a while, longer each time.
    fn leave_alone(&mut self, addr: SocketAddr, unreached: bool, stranger: bool, idle: bool) {
        let times = self.tried.get(&addr).map_or(0, |tried| tried.times) + 1;
        // Those left alone longest ago have had their rest, whatever it was.
        if self.tried.len() >= MOST_TRIED {
            self.tried.retain(|_, tried| tried.at.elapsed() < LONGEST_REDIAL);
        }
        if self.tried.len() < MOST_TRIED {
            self.tried.insert(addr, Tried { at: Instant::now(), times, unreached, stranger, idle });
        }
    }

    /// A connection is over, by the peer's doing or the socket's.
    fn part(&mut self, key: PeerKey) {
        if let Some(conn) = self.lines.remove(&key) {
            self.went(key, &conn);
            // Of two that want nothing, whichever lets the other go first: it is the
            // same parting, and is remembered as the same.
            let idle = match &self.what {
                What::Here(whole) => whole.torrent.peer(key).is_some_and(|peer| peer.seed || peer.upload_only),
                _ => false,
            };
            // Where one that came says it listens is kept when the torrent is taken
            // up: of one that goes while more than the description is still asked
            // for, which may be long, it is known from what asks.
            let said = match &self.what {
                What::Asking(fetch) if self.undescribed.is_some() && !conn.we_went => fetch.listens(key),
                _ => None,
            };
            let listens = conn.listens.or(said.map(|port| SocketAddr::new(conn.addr.ip(), port)));
            match (conn.seed, listens) {
                (Some(seed), _) => self.seed_over(seed, false),
                // One that said what the torrent is, and went while its disk was
                // being opened: it is gone back to first of all, as all of them were
                // when none was kept. It may be the only one there is.
                (None, Some(listens)) if matches!(self.what, What::Opening(..)) => {
                    if self.queued.insert(listens) {
                        self.known.push_front(listens);
                    }
                }
                // Where it can be gone to, which is not where one that came came from.
                (None, Some(listens)) => self.leave_alone(listens, false, conn.stranger, idle),
                (None, None) => {}
            }
            let now = self.now();
            match &mut self.what {
                What::Asking(fetch) => fetch.peer_closed(key),
                What::Opening(..) | What::Still => {}
                What::Here(whole) => whole.torrent.peer_closed(key, now),
            }
        }
    }

    /// Says something to a peer; one that is not reading what it is told is let go.
    fn say(&mut self, peer: PeerKey, message: torrent_core::torrent::Outgoing) {
        let Some(conn) = self.lines.get_mut(&peer) else { return };
        let nothing = matches!(message, torrent_core::torrent::Outgoing::HaveNone);
        if conn.line.to_write.try_send(ToPeer::Message(message)).is_err() {
            return self.part(peer);
        }
        // That we have nothing is said once: the torrent, when it is here, does not
        // say it again to one it was said to.
        if let (true, Some(heard)) = (nothing, &mut conn.heard) {
            heard.told_nothing = true;
        }
    }

    /// One the torrent will have no more is let go. One that lied, and nothing from
    /// where it is is taken again; one that wants nothing where nothing is wanted of
    /// it (`idle`), and it is told what was still to be said to it first.
    fn shut_out(&mut self, peer: PeerKey, lied: bool, idle: bool) {
        let Some(conn) = self.lines.remove(&peer) else {
            // It went of itself a moment before it was to be let go.
            if lied {
                self.lied_and_left(peer);
            }
            // The last it said was that it has everything, and it was gone before
            // that was looked at: it was parted from as anyone is. It is the one that
            // wanted nothing all the same, where it is remembered.
            let listens = self.gone.iter().rev().find(|(key, ..)| *key == peer).and_then(|(.., listens)| *listens);
            if let (true, Some(tried)) = (idle, listens.and_then(|listens| self.tried.get_mut(&listens))) {
                tried.idle = true;
            }
            return;
        };
        self.went(peer, &conn);
        if let Some(seed) = conn.seed {
            return self.seed_over(seed, lied);
        }
        if lied {
            self.banned.insert(conn.addr.ip());
        }
        if let Some(listens) = conn.listens {
            self.leave_alone(listens, false, conn.stranger, idle);
        }
        // That the last piece is here, and that nothing more is wanted, was said to it
        // a moment ago and may not have gone yet: unsaid, it would take us for one
        // that went with something still to fetch, and come back for nothing.
        if idle {
            conn.line.end_when_said();
        }
    }

    /// Where a peer that is gone was is remembered for a while.
    fn went(&mut self, key: PeerKey, conn: &Conn) {
        if self.gone.len() >= MOST_GONE {
            self.gone.pop_front();
        }
        let whence = conn.seed.map_or(Whence::Addr(conn.addr.ip()), Whence::Seed);
        self.gone.push_back((key, whence, conn.listens.filter(|_| conn.seed.is_none())));
    }

    /// One that has gone already turns out to have lied: nothing from where it was is
    /// taken again, as if it had been found out while it was here.
    fn lied_and_left(&mut self, peer: PeerKey) {
        match self.gone.iter().find(|(key, ..)| *key == peer).map(|(_, whence, _)| *whence) {
            Some(Whence::Addr(ip)) => {
                self.banned.insert(ip);
            }
            Some(Whence::Seed(seed)) => {
                if let Some(seed) = self.seeds.get_mut(seed) {
                    seed.lied = true;
                }
                // And if it is being asked again by now, it is asked no more.
                let asked: Vec<PeerKey> =
                    self.lines.iter().filter(|(_, conn)| conn.seed == Some(seed)).map(|(key, _)| *key).collect();
                for key in asked {
                    self.part(key);
                }
            }
            None => {}
        }
    }

    /// A web seed is asked no more for now: not again, if it gave what was not the
    /// torrent's; later, and each time later still, if it was no use; soon, if it was.
    fn seed_over(&mut self, seed: usize, lied: bool) {
        let Some(seed) = self.seeds.get_mut(seed) else { return };
        seed.failed = if seed.gave { 0 } else { seed.failed + 1 };
        (seed.asked, seed.gave) = (false, false);
        let rest = SEED_RETRIED * 2u32.saturating_pow(seed.failed.saturating_sub(1)).min(64);
        seed.again = Some(Instant::now() + rest.min(SEED_LONGEST));
        seed.lied |= lied;
    }

    /// Asks the torrent's web seeds, those that are not being asked and may be: each is
    /// to the torrent a peer that has everything, and is asked as the torrent asks one.
    fn ask_seeds(&mut self) {
        let What::Here(whole) = &self.what else { return };
        if self.alone() || whole.torrent.is_finished() {
            return;
        }
        let mut asking = self.seeds.iter().filter(|seed| seed.asked).count();
        for at in 0..self.seeds.len() {
            let seed = &self.seeds[at];
            let rested = seed.again.is_none_or(|again| again <= Instant::now());
            // A peer being gone to has its place already: a seed does not take it.
            if asking >= SEEDS_AT_ONCE || self.lines.len() + self.dialing.len() >= self.shared.config.most_peers {
                break;
            }
            let hidden = seed.url.get(..8).is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
            // Where everything between peers and us is to be hidden, a server is not
            // asked in the open either: what is asked of it says which torrent this is.
            let secret = self.shared.config.encryption == Encryption::Required;
            if seed.asked || seed.lied || seed.away || !rested || (secret && !hidden) {
                continue;
            }
            let What::Here(whole) = &mut self.what else { return };
            let key = PeerKey(self.next_key);
            self.next_key += 1;
            let (url, trust) = (seed.url.clone(), self.shared.config.torrent.trust);
            let (nearby, nameless) = (self.shared.config.nearby_web_seeds, self.shared.config.nameless);
            let (proxy, net) = (self.shared.going.proxy.clone(), self.shared.going.net.clone());
            let wrap = move |what| Event::Peer(key, what);
            let limits = self.limits.clone();
            let line = webseed::run(
                webseed::Seed { url, info: whole.info.clone(), trust, nearby, secret, limits, proxy, net, nameless },
                TO_WRITE,
                self.events.clone(),
                wrap,
            );
            // A name no peer has: it is nobody's twice, and nobody is told of it.
            let mut id = *b"-WS0000-------------";
            id[12..].copy_from_slice(&(key.0 as u64).to_be_bytes());
            let addr = SocketAddr::from(([0, 0, 0, 0], 0));
            let conn = Conn {
                line,
                addr,
                we_went: true,
                stranger: false,
                listens: None,
                hidden,
                utp: false,
                id: PeerId(id),
                seed: Some(at),
                heard: None,
                _place: None,
            };
            self.lines.insert(key, conn);
            // It has everything, asks for nothing, and is not somewhere peers are told of.
            let hello = Hello { fast: true, dialed: true, server: true, ..Hello::default() };
            let now = Time::from_micros(self.began.elapsed().as_micros() as u64);
            whole.torrent.peer_connected(key, hello, now);
            (self.seeds[at].asked, self.seeds[at].gave) = (true, false);
            asking += 1;
        }
    }

    /// Does everything the torrent says is to be done.
    fn act(&mut self) {
        while let What::Asking(fetch) = &mut self.what {
            match fetch.poll() {
                Some(metadata::Output::Send { peer, message }) => self.say(peer, message),
                Some(metadata::Output::Lied { peer }) => self.shut_out(peer, true, false),
                Some(metadata::Output::NoUse { peer }) => self.shut_out(peer, false, false),
                Some(metadata::Output::Done(bytes)) => self.described(bytes),
                Some(metadata::Output::Layers(layers)) => self.layered(layers),
                None => break,
            }
        }
        while let Some(output) = self.whole().and_then(|whole| whole.torrent.poll()) {
            let now = self.now();
            let Some(whole) = self.whole() else { break };
            match output {
                Output::Send { peer, message } => self.say(peer, message),
                Output::Upload { peer, request } => whole.ask(Job::Read { peer, request }),
                // The disk reads them in its turn, behind what was asked of it before,
                // and hashes their blocks on its own thread.
                Output::Leaves { peer, request, pieces } => whole.ask(Job::Leaves { peer, request, pieces }),
                // Of one the disk keeps the rest of, what came again goes to join it.
                Output::Check { piece } if whole.mending.remove(&piece) => {
                    let blocks = whole.air.remove(&piece).unwrap_or_default();
                    whole.ask(Job::Mended { piece, blocks });
                }
                Output::Check { piece } => {
                    let blocks: Option<Vec<Held>> =
                        whole.air.remove(&piece).and_then(|blocks| blocks.into_iter().collect());
                    match blocks {
                        Some(blocks) => whole.ask(Job::Check { piece, blocks }),
                        // The torrent counted blocks that are not here: it is told the
                        // piece is wrong, and fetches it again.
                        None => whole.torrent.checked(piece, torrent_core::torrent::Checked::Bad, now),
                    }
                }
                // A tree over more pieces than are hashed here, where everything of the
                // torrent waits meanwhile: it is made on a thread for such things, and
                // comes as an event like any other. To a torrent whose files were read
                // again since, it is still the tree of that file.
                Output::Grow { pieces_root } => {
                    let (info, events) = (whole.info.clone(), self.events.clone());
                    tokio::spawn(async move {
                        let grown = tokio::task::spawn_blocking(move || {
                            let layer = info.pieces_under(&pieces_root)?.iter().map(|piece| piece.sum).collect();
                            FileTree::over_pieces(layer, info.piece_length / BLOCK)
                        });
                        let _ = events.send(Event::Tree(pieces_root, grown.await.ok().flatten())).await;
                    });
                }
                Output::Save { piece } => {
                    let bytes = u64::from(whole.info.layout.piece_len(piece));
                    whole.missing = whole.missing.saturating_sub(bytes);
                    let all = whole.missing == 0;
                    // One that came though it is wanted no more was not counted.
                    if whole.torrent.picker().priority(piece) > SKIP {
                        whole.left = whole.left.saturating_sub(bytes);
                    }
                    whole.ask(Job::Save { piece });
                    // Whoever waited to read it reads it once it is written.
                    let waited = self.readers.saved(piece);
                    if let Some(whole) = self.whole() {
                        waited.into_iter().for_each(|job| whole.ask(job));
                    }
                    // The last of all of it: a tracker is told that it is complete,
                    // whether or not that piece was one of those wanted.
                    if all {
                        // With nothing left, said first: it is not told complete
                        // with what was left a moment ago still said to be left.
                        self.tell();
                        self.phase.send_if_modified(|phase| {
                            let completed = matches!(*phase, Phase::Fetching | Phase::Paused);
                            if completed {
                                *phase = Phase::Completed;
                            }
                            completed
                        });
                    }
                }
                output @ (Output::Discard { .. } | Output::DiscardBlocks { .. }) => whole.let_go(output),
                // Let go to be met anew: it did nothing to be left alone for, and is
                // gone to again before anybody else.
                Output::Close { peer, why: Why::ToBeMetAnew } => {
                    let listens = self.lines.get(&peer).and_then(|conn| conn.listens);
                    self.shut_out(peer, false, false);
                    if let Some(listens) = listens {
                        self.tried.remove(&listens);
                        if self.queued.insert(listens) {
                            self.came_forward.push_front(listens);
                        }
                    }
                }
                Output::Close { peer, why } => self.shut_out(peer, why == Why::Lied, why == Why::NothingToTrade),
                Output::Lied { peer } => self.lied_and_left(peer),
                Output::Peers { addrs, .. } => self.found(addrs, true),
                Output::Punch { addr } => self.punch(addr),
                Output::Node { addr } => {
                    if let Some(dht) = &self.shared.dht {
                        let _ = dht.try_send(Command::Node(addr));
                    }
                }
                // All that is wanted is here. A tracker is told that it is complete
                // when all there is is here, which is said where the last piece comes:
                // one that has some of the files is no seed.
                Output::SeenAt { from, ip } => {
                    if let Some(conn) = self.lines.get(&from) {
                        self.shared.own().peer_says(conn.addr.ip(), ip, self.shared.now());
                    }
                }
                Output::Finished => self.tell(),
            }
        }
    }

    /// The torrent is told how fast what it asks for may come, which changes when
    /// whoever sets it says and as other torrents begin and end: it asks for no more
    /// than comes in a few seconds, of its part of what is for them all.
    fn held_to(&mut self) {
        let fetching = !self.alone()
            && !self.lines.is_empty()
            && matches!(&self.what, What::Here(whole) if !whole.torrent.is_finished());
        self.fetching.is(fetching);
        let sharing = self.shared.fetching.load(Ordering::Relaxed);
        let (rate, now) = (self.limits.download(sharing), self.now());
        if let What::Here(whole) = &mut self.what {
            whole.torrent.set_download_limit(rate, now);
        }
    }

    /// Goes to peers heard of, while there is room for more: to any of them while there
    /// is something to get, and with everything here only to those that came forward
    /// themselves, who are near and may want what is here.
    fn dial(&mut self) {
        let (there, fetching) = match &self.what {
            What::Asking(_) => (true, true),
            What::Opening(..) | What::Still => (false, false),
            What::Here(whole) => (true, !whole.torrent.is_finished()),
        };
        let config = &self.shared.config;
        let mut put_off: Vec<(SocketAddr, usize)> = Vec::new();
        while there
            && !self.alone()
            && self.dialing.keys().filter(|(_, punched)| !punched).count() < config.dials_at_once
            && self.lines.len() + self.dialing.len() < config.most_peers
        {
            // One that wants nothing goes to those it hears of only while half its
            // places are empty: see below.
            let places = if fetching { config.most_peers } else { config.most_peers.div_ceil(2) };
            let forward = self.came_forward.pop_front();
            // One that wants nothing goes to those it hears of all the same: one of them
            // may want what is here and be unable to come for it, being behind a router
            // that lets nobody in. But only while half its places are empty: the rest are
            // for those that come, who are known to want something of us.
            let further = forward.is_none() && self.lines.len() + self.dialing.len() < places;
            let vouched = if further { self.known.pop_front() } else { None };
            let heard = if further && vouched.is_none() { self.hearsay.pop_front() } else { None };
            let Some(addr) = forward.or(vouched).or(heard) else { break };
            // Shut out, here, or found to be ourselves, by any torrent, while it waited.
            // Or it came, by one way or another, and was parted from as one that
            // wants nothing, by one that wants nothing either: not gone to for that.
            let idle = !fetching
                && self.tried.get(&addr).is_some_and(|tried| tried.idle && tried.at.elapsed() < tried.rest(false));
            if idle
                || self.shut(addr.ip())
                || self.lines.values().any(|conn| conn.addr == addr)
                || self.passed_over(addr)
            {
                self.queued.remove(&addr);
                continue;
            }
            // As many are where it is as may be, with those being gone to there, of
            // whom none may turn out to be anybody. It waits its turn again behind the
            // others, who are not kept waiting by it: and not without end at one go,
            // where everybody that waits is of such a place. No more wait so for one
            // place than may be there at all: whoever names a thousand at one address
            // is not to have every place there is among those waiting either.
            if self.peers_there(addr.ip(), true) >= config.peers_from_one_address {
                let there = place(addr.ip());
                let waiting = put_off.iter().filter(|(other, _)| place(other.ip()) == there).count();
                if waiting >= config.peers_from_one_address {
                    self.queued.remove(&addr);
                    continue;
                }
                put_off.push((addr, usize::from(forward.is_none()) + usize::from(forward.or(vouched).is_none())));
                if put_off.len() >= PUT_OFF_AT_ONCE {
                    break;
                }
                continue;
            }
            // A place among the peers of all the torrents, from before it is gone to:
            // one being gone to is a connection through the router as much as one that
            // is here. With every place taken it is not gone to, and waits first where
            // it waited; and this torrent, which has somebody it would go to now, is
            // in want of a place. Those it is going to are as good as its peers here:
            // or room would be made for the same want twice.
            let has = self.peers_of_ours() + self.dialing.len();
            let Some(a_place) = self.shared.a_place(has) else {
                let among = usize::from(forward.is_none()) + usize::from(forward.or(vouched).is_none());
                [&mut self.came_forward, &mut self.known, &mut self.hearsay][among].push_front(addr);
                self.shared.wants(has);
                break;
            };
            self.queued.remove(&addr);
            let (events, ours, encryption) = (self.events.clone(), self.ours(addr), config.encryption);
            let (going, open_first) = (self.shared.going.clone(), self.open_first(addr));
            let task = tokio::spawn(async move {
                let result = peer::dial(addr, ours, encryption, open_first, going).await;
                let _ = events.send(Event::Dialed { addr, punched: false, result }).await;
            });
            let stranger = vouched.is_none() && !self.vouched.contains(&addr);
            self.dialing.insert((addr, false), Dial { task: task.abort_handle(), stranger, place: a_place });
        }
        // Those put off wait where they waited, each among those it was heard of as.
        for (addr, among) in put_off {
            [&mut self.came_forward, &mut self.known, &mut self.hearsay][among].push_back(addr);
        }
    }

    /// Goes to a peer now, over uTP and nothing else: it is going to us at this
    /// moment, and each gets through the other's router as the answer to what the
    /// other sent. It waits no turn, a hole being there for a moment; but there are no
    /// more of these at once than a few, each being at a peer's word. It is gone to so
    /// whether or not it is being gone to in the common way as well, which may be
    /// waiting on TCP with nothing going over UDP; whichever gets there is kept.
    fn punch(&mut self, addr: SocketAddr) {
        let addr = normalised(addr);
        let config = &self.shared.config;
        let Some(utp) = self.shared.going.utp.clone() else { return };
        // It was tried a moment ago, which is why it is gone to this way: that is not
        // held against it. Being us, or shut out, or here, is.
        if self.alone()
            || self.shut(addr.ip())
            || self.passed_over_there(addr)
            || self.dialing.contains_key(&(addr, true))
            || self.lines.values().any(|conn| conn.addr == addr)
            // One being gone to in the common way has its place among the peers
            // already, and among those where it is: this is the same peer, and one
            // of the two is kept.
            || ((self.lines.len() + self.dialing.len() >= config.most_peers
                || self.peers_there(addr.ip(), true) >= config.peers_from_one_address)
                && !self.dialing.contains_key(&(addr, false)))
            || self.dialing.keys().filter(|(_, punched)| *punched).count() >= HOLES_AT_ONCE
        {
            return;
        }
        // Nor with every place among the peers of all the torrents taken.
        let Some(place) = self.shared.a_place(self.peers_of_ours() + self.dialing.len()) else { return };
        let holes = &self.shared.holes;
        if !holes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).may(addr, Instant::now()) {
            return;
        }
        let (events, ours, encryption) = (self.events.clone(), self.ours(addr), config.encryption);
        let open_first = self.open_first(addr);
        let going = Going { tcp: false, utp: Some(utp), proxy: None, net: self.shared.going.net.clone(), dscp: None };
        let task = tokio::spawn(async move {
            let result = peer::dial(addr, ours, encryption, open_first, going).await;
            let _ = events.send(Event::Dialed { addr, punched: true, result }).await;
        });
        let stranger = !self.vouched.contains(&addr);
        self.dialing.insert((addr, true), Dial { task: task.abort_handle(), stranger, place });
    }

    /// Says how the torrent stands, to whoever watches and to the trackers.
    fn tell(&mut self) {
        let now = self.now();
        let mut stats = Stats {
            name: self.name.clone(),
            left: LEFT_UNKNOWN,
            peers: self.lines.values().filter(|conn| conn.seed.is_none()).count(),
            hidden: self.lines.values().filter(|conn| conn.hidden && conn.seed.is_none()).count(),
            utp: self.lines.values().filter(|conn| conn.utp).count(),
            web_seeds: self.lines.values().filter(|conn| conn.seed.is_some()).count(),
            seeds: self.seeds.iter().filter(|seed| !seed.away).map(|seed| (seed.url.clone(), seed.state())).collect(),
            known: self.known.len() + self.hearsay.len() + self.came_forward.len(),
            error: self.error.clone(),
            last_parting: self.last_parting.clone(),
            trackers: self.trackers.list(),
            dht: self.searched,
            // What it had done before its files were read again, it has done still,
            // whatever came of the reading.
            downloaded: self.before.downloaded,
            uploaded: self.before.uploaded,
            wasted: self.before.wasted,
            ..Stats::default()
        };
        let before = &self.before;
        match &self.what {
            What::Asking(fetch) => stats.describing = fetch.progress(),
            // Its files are read again: what it is, is known as it was, and what of
            // it is here is not.
            What::Opening(info, _) if self.again || self.told => {
                stats = Stats { described: true, pieces: info.piece_count(), size: info.layout.size(), ..stats };
            }
            What::Opening(..) | What::Still => {}
            What::Here(whole) => {
                let size = whole.info.layout.size();
                let downloaded = before.downloaded + whole.torrent.downloaded();
                let uploaded = before.uploaded + whole.torrent.uploaded();
                self.rates.measure(downloaded, uploaded);
                let have: &Bitfield = whole.torrent.have();
                stats = Stats {
                    described: true,
                    pieces: have.len(),
                    have: have.count(),
                    size,
                    wanted: whole.wanted,
                    left: whole.left,
                    downloaded,
                    uploaded,
                    wasted: before.wasted + whole.torrent.wasted(),
                    down_rate: self.rates.down,
                    up_rate: self.rates.up,
                    finished: whole.torrent.is_finished(),
                    holdup: whole.torrent.holdup(now),
                    ..stats
                };
            }
        }
        // A tracker is told what is left of all of it, whichever files are wanted.
        let missing = match &self.what {
            What::Here(whole) => whole.missing,
            _ => stats.left,
        };
        stats.checking = self.checking;
        stats.check = self.check.clone();
        (stats.disk_waiting, stats.disk_behind) = self.limits.disk.stands();
        stats.moved = self.moving.as_ref().map(|carried| {
            // How far before of how many: so that something is never of nothing.
            let done = carried.done.load(Ordering::Acquire);
            (done, carried.of.load(Ordering::Relaxed))
        });
        // While its files are read again, a tracker is told what it was told before:
        // what is left is not known, and is not said to be nothing or everything.
        // Nor of one that has come to a stand: what was last so is so still.
        if !self.again && !matches!(self.what, What::Still) {
            let counters = Counters { uploaded: stats.uploaded, downloaded: stats.downloaded, left: missing };
            self.counters.send_replace(counters);
            // And whether any of what is left is wanted: one that has all it wants
            // and not all there is says so to a tracker (BEP 21), until more is
            // wanted. With nothing left it is whole, which is said where it becomes so.
            // One that was whole is so too, if its files are read again and some of
            // one that is not wanted is found gone.
            let wants_no_more = matches!(&self.what, What::Here(whole) if whole.torrent.is_finished());
            self.phase.send_if_modified(|phase| {
                let now = match *phase {
                    Phase::Fetching | Phase::Whole | Phase::Completed if wants_no_more && missing > 0 => Phase::Paused,
                    Phase::Paused if !wants_no_more && missing > 0 => Phase::Fetching,
                    _ => return false,
                };
                *phase = now;
                true
            });
        }
        if matches!(self.what, What::Here(_)) {
            self.stats.send_replace(stats);
        } else {
            // What it is, is not known: neither is what is left of it, whatever a tracker is told.
            self.stats.send_replace(Stats { left: 0, ..stats });
        }
    }

    /// Stops: the trackers are told, the peers let go, and what was written made safe.
    async fn wind_up(mut self, mut coming: mpsc::Receiver<Event>) {
        // Files that are being read to find what is here are read no further, from
        // now: it may be as long as reading all of them, and nothing is lost by it.
        self.off.call();
        let completed = *self.phase.borrow() == Phase::Completed;
        self.phase.send_replace(Phase::Stopped { completed });
        // Told for certain, however much else the node has been told and not yet heard.
        if let Some(dht) = &self.shared.dht {
            let _ = dht.send(Command::Forget(self.swarm)).await;
        }
        if let Some(lsd) = &self.shared.lsd {
            let _ = lsd.send(lsd::Command::Remove(self.swarm)).await;
        }
        self.lines.clear();
        // The trackers are told from now, and are waited for when what was written
        // is safe: that is not kept waiting for a tracker that is slow to hear.
        let (parting, tiers) = self.trackers.parting();
        // A disk that is still being opened is waited for, and closed as any other: the
        // torrent is not given up while something of it is still writing.
        // What the disk still has to say is heard while it is waited for: it waits
        // to say it, and would wait for ever with nobody listening. Of a move that
        // was under way, where the files are now, which whoever asked for it is told
        // as well.
        let mut info = self.unopened.take();
        let disk = match std::mem::replace(&mut self.what, What::Still) {
            What::Opening(opened, mut opening) => {
                info = Some(opened);
                let opened = loop {
                    tokio::select! {
                        opened = &mut opening => break opened,
                        event = coming.recv() => self.moved(event),
                    }
                };
                opened.ok().and_then(Result::ok).map(|(disk, ..)| disk)
            }
            What::Here(mut whole) => {
                info = Some(whole.info.clone());
                let disk = whole.disk.take();
                self.what = What::Here(whole);
                disk
            }
            What::Asking(_) | What::Still => None,
        };
        let mut closed = Ok(());
        if let Some(disk) = disk {
            let mut closing = tokio::task::spawn_blocking(move || disk.close());
            closed = loop {
                tokio::select! {
                    closed = &mut closing => break closed.unwrap_or_else(|_| Err("the disk's thread fell over".to_owned())),
                    event = coming.recv() => self.moved(event),
                }
            };
        }
        while let Ok(event) = coming.try_recv() {
            self.moved(Some(event));
        }
        // For as long as whoever stopped it has, or whoever has the client, which
        // may be said while this waits.
        let mut no_later = self.shared.no_later.subscribe();
        let mut parting = std::pin::pin!(parting);
        // Left saying it, until the torrent is here again.
        if !done_by(&mut parting, self.parting_within, &mut no_later).await {
            self.shared.parting().leave(self.swarm, tiers);
        }
        if let Some((files, answer)) = self.removing.take() {
            let (state, swarm, dir, folder) = (self.state.clone(), self.swarm, self.dir.clone(), self.folder);
            let taken = tokio::task::spawn_blocking(move || {
                let files = info.as_deref().filter(|_| files).map(|info| (dir.as_path(), info, folder));
                take_away(&state, &swarm, files).map_err(|error| error.to_string())
            });
            let taken = taken.await.unwrap_or_else(|_| Err("the files could not be gone to".to_owned()));
            // Files that are kept are kept as they were written: if the last of
            // that could not be, it is said, there being nothing left to say it.
            let _ = answer.send(match (taken, closed) {
                (Ok(_), Err(why)) if !files => Err(format!("not all that came was written to its files: {why}")),
                (taken, _) => taken,
            });
        }
        // Until nothing more is done to what was kept of it, it is here: one added
        // in its place meanwhile would have its journal taken from under it.
        self.shared.forget(&self.swarm);
        self.tell();
    }

    /// Of what comes when the torrent takes nothing more: where its files were taken.
    fn moved(&mut self, event: Option<Event>) {
        if let Some(Event::Disk(_, Done::Moved { to, result, answer })) = event {
            self.moving = None;
            if result.is_ok() {
                self.dir = to;
            }
            let _ = answer.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_turns_all_the_torrents_have_together_are_shared_out_evenly_and_turn_about_when_too_few() {
        let swarm = |n: u8| [n; 20];
        let wanted = |wants: &[usize]| wants.iter().enumerate().map(|(n, wants)| (swarm(n as u8), *wants)).collect();
        let given = |most: usize, wants: &[usize], round: u64| {
            let given = super::shared_out(most, wanted(wants), round);
            (0..wants.len()).map(|n| given.get(&swarm(n as u8)).copied().unwrap_or(0)).collect::<Vec<_>>()
        };
        // Evenly, what one has no use for going to the others, and no more in all.
        assert_eq!(given(8, &[4, 4, 4], 0), [2, 3, 3]);
        assert_eq!(given(8, &[1, 4, 4, 0], 0), [1, 3, 4, 0]);
        assert_eq!(given(20, &[4, 2, 4], 0), [4, 2, 4]);
        assert_eq!(given(3, &[4, 4, 4], 7), [1, 1, 1]);
        // The same each time it is asked, whatever the round, while there is one for each.
        assert_eq!(given(8, &[4, 4, 4], 5), given(8, &[4, 4, 4], 0));
        // Fewer turns than torrents: one each to so many, and others the next round.
        assert_eq!(given(2, &[4, 1, 4, 4], 0), [1, 1, 0, 0]);
        assert_eq!(given(2, &[4, 1, 4, 4], 1), [0, 1, 1, 0]);
        assert_eq!(given(2, &[4, 1, 4, 4], 3), [1, 0, 0, 1]);
        assert_eq!(given(0, &[4, 1], 0), [0, 0]);
    }

    use std::net::Ipv6Addr;

    use super::*;

    #[tokio::test]
    async fn what_is_waited_for_is_waited_for_until_the_moment_said_even_while_it_waits() {
        const LONG: Duration = Duration::from_secs(30);
        // Nothing said: for as long as it takes, and what is done is done.
        let no_later = watch::Sender::new(None);
        let mut done = std::pin::pin!(tokio::time::sleep(Duration::from_millis(20)));
        assert!(done_by(&mut done, None, &mut no_later.subscribe()).await);
        // Said by one on this very thread while it waits, who is not kept from
        // saying it by what waits: and it waits no longer.
        let mut never = std::future::pending::<()>();
        let saying = {
            let no_later = no_later.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                no_later.send_modify(|by| *by = Some(Instant::now()));
            })
        };
        let mut said = no_later.subscribe();
        let waited = tokio::time::timeout(LONG, done_by(&mut never, None, &mut said));
        assert!(!waited.await.expect("in half a minute"));
        saying.await.unwrap();
        // What is done by then is done all the same; and one's own moment holds
        // where it is the sooner, and where whoever would say another is gone.
        assert!(done_by(&mut std::future::ready(()), None, &mut no_later.subscribe()).await);
        let (far, mut said) = watch::channel(Instant::now().checked_add(LONG));
        assert!(!done_by(&mut never, Some(Instant::now()), &mut said).await);
        drop(far);
        let mut soon = std::pin::pin!(tokio::time::sleep(Duration::from_millis(20)));
        assert!(done_by(&mut soon, None, &mut said).await);
    }

    #[tokio::test]
    async fn a_torrent_that_is_here_again_has_the_trackers_it_asks_told_no_more_that_it_stopped() {
        let urls = |urls: &[&str]| urls.iter().map(|url| (*url).to_owned()).collect::<Vec<_>>();
        let tier = || tokio::spawn(std::future::pending::<()>());
        let (first, second, others) = (tier(), tier(), tier());
        let mut parting = Parting::default();
        let left = vec![
            (urls(&["http://a.test/", "http://b.test/"]), first.abort_handle()),
            (urls(&["http://c.test/"]), second.abort_handle()),
        ];
        parting.leave([1; 20], left);
        parting.leave([2; 20], vec![(urls(&["http://a.test/"]), others.abort_handle())]);
        // Here again with nobody to ask, or with others to ask: those it left are
        // told as they were to be.
        parting.here_again(&[1; 20], std::iter::empty());
        parting.here_again(&[1; 20], urls(&["http://d.test/"]).iter());
        tokio::task::yield_now().await;
        assert!(!first.is_finished() && !second.is_finished());
        // One of them asked again: the tier that was to tell it does not, and no
        // other, nor another torrent's.
        parting.here_again(&[1; 20], urls(&["http://d.test/", "http://b.test/"]).iter());
        assert!(first.await.unwrap_err().is_cancelled());
        assert!(!second.is_finished() && !others.is_finished());
        assert_eq!(parting.left[&[1; 20]].len(), 1);
        parting.here_again(&[1; 20], urls(&["http://c.test/"]).iter());
        assert!(second.await.unwrap_err().is_cancelled());
        assert!(!parting.left.contains_key(&[1; 20]) && !others.is_finished());

        // Those that have said it are forgotten, by and by, and not looked for at
        // every torrent that is left.
        others.abort();
        let _ = others.await;
        for swarm in 3..40_u8 {
            let said = tokio::spawn(async {});
            let handle = said.abort_handle();
            said.await.unwrap();
            parting.leave([swarm; 20], vec![(urls(&["http://a.test/"]), handle)]);
        }
        assert!(parting.left.len() < 32 && !parting.left.contains_key(&[2; 20]), "{}", parting.left.len());
    }

    #[tokio::test]
    async fn the_files_of_one_torrent_at_a_time_are_read_through_and_a_wait_is_called_off_at_once() {
        let reading = Arc::new(Semaphore::new(READ_AT_ONCE));
        let (first, second, third) = (Arc::new(Off::default()), Arc::new(Off::default()), Arc::new(Off::default()));
        let (begin, began) = std::sync::mpsc::channel::<()>();
        let (go_on, gone_on) = std::sync::mpsc::channel::<()>();
        // The first has its turn, and keeps it for as long as its work takes.
        let reads = in_turn(
            &reading,
            &first,
            true,
            || Ok(()),
            move || {
                begin.send(()).unwrap();
                gone_on.recv().map_err(io::Error::other)
            },
        );
        tokio::task::spawn_blocking(move || began.recv().unwrap()).await.unwrap();
        // The second waits, and is called off: it says so at once, having done what
        // was to be done first, and nothing after.
        let done_first = Arc::new(AtomicBool::new(false));
        let did = done_first.clone();
        let first_of_all = move || {
            did.store(true, Ordering::Relaxed);
            Ok(())
        };
        let waits =
            in_turn(&reading, &second, true, first_of_all, || -> io::Result<()> { panic!("it was called off") });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waits.is_finished());
        second.call();
        let called_off = tokio::time::timeout(Duration::from_secs(5), waits).await.unwrap().unwrap().unwrap_err();
        assert_eq!(called_off.kind(), io::ErrorKind::Interrupted);
        assert!(done_first.load(Ordering::Relaxed));
        // One whose first work fails does not go on to the rest, nor wait for a turn.
        let failed =
            in_turn(&reading, &second, true, || Err(io::Error::other("no")), || -> io::Result<()> { panic!() });
        assert_eq!(failed.await.unwrap().unwrap_err().to_string(), "no");
        // One called off before it asks does not wait at all; and what reads nothing
        // through takes no turn.
        third.call();
        assert!(turn(reading.clone(), &third).await.is_err());
        assert_eq!(in_turn(&reading, &third, false, || Ok(()), || Ok(7)).await.unwrap().unwrap(), 7);
        // The third waits its turn, which comes when the first is done.
        let third = Arc::new(Off::default());
        let next = in_turn(&reading, &third, true, || Ok(()), || Ok(3));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!next.is_finished());
        go_on.send(()).unwrap();
        reads.await.unwrap().unwrap();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), next).await.unwrap().unwrap().unwrap(), 3);
    }

    #[test]
    fn a_torrent_is_held_against_what_those_it_is_known_among_go_by() {
        use torrent_core::{bencode::Item, merkle};
        // One file of a block and some, as the first version has it, as the second,
        // and as both; and the second from its file and from its description alone.
        let content: Vec<u8> = (0..20_000usize).map(|at| (at * 7 % 251) as u8).collect();
        let root = merkle::file_root(&merkle::leaves_of(&content)).0.to_vec();
        let leaf = Item::dict([("length", Item::from(20_000i64)), ("pieces root", Item::from(root))]);
        let tree = Item::dict([("one.bin", Item::dict([("", leaf)]))]);
        let both = [
            ("file tree", tree),
            ("length", Item::from(20_000i64)),
            ("meta version", Item::from(2i64)),
            ("name", Item::from("one.bin")),
            ("piece length", Item::from(32_768i64)),
            ("pieces", Item::from(&hash::sha1(&content).0[..])),
        ];
        let of = |keys: &[&str]| Item::dict(both.iter().filter(|(key, _)| keys.contains(key)).cloned());
        let read = |info: &Item| {
            Metainfo::from_bytes(&Item::dict([("info", info.clone())]).encode(), &Limits::default()).unwrap().info
        };
        let first = read(&of(&["length", "name", "piece length", "pieces"]));
        let second = read(&of(&["file tree", "meta version", "name", "piece length"]));
        let hybrid = read(&of(&["file tree", "length", "meta version", "name", "piece length", "pieces"]));
        let described = Info::from_bytes(&second.raw, &Limits::default()).unwrap().0;
        assert_eq!((first.version, second.version, hybrid.version), (Version::V1, Version::V2, Version::Hybrid));
        // Known by a hash of the first version, or by both: by the hashes of its pieces.
        assert!(checked(&first, false) && checked(&hybrid, false));
        assert!(!checked(&second, false) && !checked(&described, false));
        // Known by the longer hash alone: by the trees of its files, which its file
        // says enough of and its description does not; and not by what one of both
        // versions says its pieces are, which those it is known among do not go by.
        assert!(checked(&second, true));
        assert!(!checked(&described, true) && !checked(&hybrid, true) && !checked(&first, true));
    }

    #[test]
    fn the_filler_after_a_file_is_wanted_as_the_file_is_and_what_names_no_file_chooses_nothing() {
        use torrent_core::bencode::Item;
        // Two files of a piece and a half, each with filler to the end of its piece;
        // and before the first, as nobody would write it, filler of a whole piece.
        let file = |name: &str, length: i64, filler: bool| {
            let mut file = Item::dict([("length", Item::from(length)), ("path", Item::list([Item::from(name)]))]);
            if filler {
                file.insert("attr", "p");
            }
            file
        };
        let files = [("pad0", 16, true), ("a", 24, false), ("pad1", 8, true), ("b", 24, false), ("pad2", 8, true)];
        let info = Item::dict([
            ("files", Item::list(files.map(|(name, length, filler)| file(name, length, filler)))),
            ("name", Item::from("padded")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&[0u8; 100][..])),
        ]);
        let (info, _) = Info::from_bytes(&info.encode(), &Limits::default()).unwrap();
        assert_eq!(info.files.iter().map(|file| file.padding).collect::<Vec<_>>(), [true, false, true, false, true]);
        let pieces = |chosen: &Wanted| choice::of_pieces(&info.layout, &wanted(&info, chosen));
        // All of it wanted, every piece of it is, the one of nothing but filler too:
        // or it would never all be here.
        assert_eq!(wanted(&info, &Wanted::All), [NORMAL; 5]);
        assert_eq!(pieces(&Wanted::All), [NORMAL; 5]);
        // The filler goes with the file before it, whatever is said of it; and before
        // any file, with the first.
        let each = Wanted::Each(vec![HIGHEST, SKIP, HIGHEST, 9, SKIP]);
        assert_eq!(wanted(&info, &each), [SKIP, SKIP, SKIP, HIGHEST, HIGHEST]);
        assert_eq!(pieces(&each), [SKIP, SKIP, SKIP, HIGHEST, HIGHEST]);
        assert_eq!(apart(&info, &each), [false, true, false, false, false], "and is nowhere on the disk either way");
        // Said of another number of files than there are, it is said of none.
        assert_eq!(wanted(&info, &Wanted::Each(vec![SKIP; 4])), [NORMAL; 5]);
        // By number: those and no others; and a number of no file chooses nothing.
        assert_eq!(wanted(&info, &Wanted::Only(vec![1, 7])), [NORMAL, NORMAL, NORMAL, SKIP, SKIP]);
        assert_eq!(pieces(&Wanted::Only(vec![3])), [SKIP, SKIP, SKIP, NORMAL, NORMAL]);
        assert_eq!(wanted(&info, &Wanted::Only(vec![7, 8])), [SKIP; 5]);
        assert_eq!(wanted(&info, &Wanted::Only(vec![])), [SKIP; 5]);
    }

    #[test]
    fn a_web_seed_taken_away_keeps_its_place_until_another_takes_it_and_what_it_did_longer() {
        let mut seeds = Vec::new();
        let url = |n: usize| format!("http://{n}.example/");
        let urls = |seeds: &[WebSeed]| -> Vec<String> { seeds.iter().map(|seed| seed.url.clone()).collect() };
        // Each once, in a place of its own.
        assert_eq!(WebSeed::take(&mut seeds, url(0)), Some(None));
        assert_eq!(WebSeed::take(&mut seeds, url(1)), Some(None));
        assert_eq!(WebSeed::take(&mut seeds, url(0)), None);
        // Taken away and given again, it is the one it was, where it was.
        (seeds[0].away, seeds[0].failed) = (true, 3);
        assert_eq!(WebSeed::take(&mut seeds, url(0)), Some(None));
        assert_eq!((seeds[0].away, seeds[0].failed, seeds.len()), (false, 3, 2));
        // Another takes the place of one taken away, with nothing of what that did.
        seeds[0].away = true;
        assert_eq!(WebSeed::take(&mut seeds, url(2)), Some(Some(0)));
        assert_eq!((urls(&seeds), seeds[0].failed, seeds[0].away), (vec![url(2), url(1)], 0, false));
        // Not the place of one found to have lied, which is known for it still when
        // it is given again.
        (seeds[1].away, seeds[1].lied) = (true, true);
        assert_eq!(WebSeed::take(&mut seeds, url(3)), Some(None));
        assert_eq!(WebSeed::take(&mut seeds, url(1)), Some(None));
        assert_eq!((seeds[1].state(), seeds.len()), (WebSeedState::Lied, 3));
        // No more than so many at a time, however many were named: not one that is
        // new, and not one that was taken away and is given again.
        (seeds[1].away, seeds[1].lied) = (true, true);
        for n in 4..40 {
            WebSeed::take(&mut seeds, url(n));
        }
        assert_eq!(seeds.iter().filter(|seed| !seed.away).count(), MOST_SEEDS);
        assert_eq!(WebSeed::take(&mut seeds, url(40)), None);
        assert_eq!((WebSeed::take(&mut seeds, url(1)), seeds[1].away), (None, true));
        // And of those that lied and were taken away, no more are remembered than
        // there is room for: the place of one is taken when there is no other.
        for round in 0..MOST_SEEDS_KEPT {
            let at = seeds.iter().position(|seed| !seed.away).unwrap();
            (seeds[at].away, seeds[at].lied) = (true, true);
            assert!(WebSeed::take(&mut seeds, url(100 + round)).is_some());
        }
        assert_eq!(seeds.len(), MOST_SEEDS_KEPT);
        assert_eq!(seeds.iter().filter(|seed| !seed.away).count(), MOST_SEEDS);
    }

    #[test]
    fn one_that_would_not_hide_is_not_asked_to_again_for_a_day_and_one_that_hides_after_all_is() {
        let at = |last: u8, port: u16| SocketAddr::from(([203, 0, 113, last], port));
        let began = Instant::now();
        let after = |hours: u64| began + Duration::from_secs(hours * 60 * 60);
        let mut open = InTheOpen::default();
        assert!(!open.would_not(at(1, 1), after(0)));
        open.met(at(1, 1), peer::Hiding::WouldNot, after(0));
        assert!(open.would_not(at(1, 1), after(1)));
        assert!(!open.would_not(at(1, 2), after(1)) && !open.would_not(at(2, 1), after(1)));
        // Gone to in the open meanwhile, as it then is, and not asked: nothing is known
        // of it that was not, and a day from when it was found out it is asked again.
        open.met(at(1, 1), peer::Hiding::NotAsked, after(23));
        open.met(at(1, 2), peer::Hiding::NotAsked, after(23));
        assert!(!open.would_not(at(1, 2), after(23)));
        assert!(open.would_not(at(1, 1), after(23)) && !open.would_not(at(1, 1), after(24)));
        // Asked again, it would not again; and when it does, that is that.
        open.met(at(1, 1), peer::Hiding::WouldNot, after(24));
        assert!(open.would_not(at(1, 1), after(47)));
        open.met(at(1, 1), peer::Hiding::Agreed, after(47));
        assert!(!open.would_not(at(1, 1), after(47)) && open.since.is_empty());
        // No more are remembered than so many, and those of a day ago make room.
        for port in 0..=MOST_IN_THE_OPEN as u16 {
            open.met(at(9, 1 + port), peer::Hiding::WouldNot, after(50));
        }
        assert_eq!(open.since.len(), MOST_IN_THE_OPEN);
        assert!(!open.would_not(at(9, 1 + MOST_IN_THE_OPEN as u16), after(50)));
        open.met(at(8, 1), peer::Hiding::WouldNot, after(74));
        assert!(open.would_not(at(8, 1), after(75)));
        assert_eq!(open.since.len(), 1);
    }

    #[test]
    fn nobody_is_gone_to_through_a_hole_twice_in_a_minute_whoever_says_to() {
        let at = |last: u8, port: u16| SocketAddr::from(([203, 0, 113, last], port));
        let began = Instant::now();
        let after = |seconds: u64| began + Duration::from_secs(seconds);
        let mut holes = Holes::default();
        assert!(holes.may(at(1, 6881), after(0)));
        assert!(!holes.may(at(1, 6881), after(1)) && !holes.may(at(1, 6881), after(59)));
        assert!(holes.may(at(1, 6882), after(1)) && holes.may(at(2, 6881), after(1)));
        assert!(holes.may(at(1, 6881), after(61)) && !holes.may(at(1, 6881), after(62)));
        // No more places are remembered than so many, and where they all are of this
        // minute nobody new is gone to: then those of the minute before are forgotten.
        let mut holes = Holes::default();
        let many = |from: u16| (from..from + MOST_HOLES as u16).map(move |port| at(9, port));
        assert!(many(1).all(|addr| holes.may(addr, after(0))));
        assert!(!holes.may(at(8, 1), after(30)));
        assert!(many(1000).all(|addr| holes.may(addr, after(60))));
        assert_eq!(holes.made.len(), MOST_HOLES);
    }

    #[test]
    fn a_peer_over_ipv6_is_not_told_of_the_node_of_the_dht() {
        assert!(a_node_is_for("203.0.114.7:6881".parse().unwrap()));
        assert!(a_node_is_for("[::ffff:203.0.114.7]:6881".parse().unwrap()));
        assert!(
            !a_node_is_for("[2001:4860::7]:6881".parse().unwrap()) && !a_node_is_for("[::1]:6881".parse().unwrap())
        );
    }

    #[test]
    fn those_of_one_place_are_counted_together_and_no_more_of_them_say_who_they_are_at_once_than_may() {
        // Over IPv4 a place is an address, however it is written; over IPv6 it is a
        // network of somebody's, in which an address is to be had for the asking.
        let v4 = |last: u8| IpAddr::from([10, 0, 0, last]);
        let v6 = |network: u16, host: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, network, 0, 0, 0, host));
        assert_eq!(place(v4(1)), v4(1));
        assert_ne!(place(v4(1)), place(v4(2)));
        assert_eq!(place(IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped())), v4(1));
        assert_eq!(place(v6(1, 1)), place(v6(1, 2)));
        assert_ne!(place(v6(1, 1)), place(v6(2, 1)));

        // Two from one place and no third, while those two are there; one from
        // elsewhere all the same. When one of the two is done there is room for another.
        let greeting = Greeting::default();
        let first = greeting.one_more(v6(1, 1), 2).unwrap();
        let second = greeting.one_more(v6(1, 2), 2).unwrap();
        assert!(greeting.one_more(v6(1, 3), 2).is_none());
        assert!(greeting.one_more(v6(2, 3), 2).is_some());
        drop(first);
        let third = greeting.one_more(v6(1, 3), 2).unwrap();
        assert!(greeting.one_more(v6(1, 4), 2).is_none());
        // Nothing is kept of a place nobody is at, nor of one nobody may come from.
        drop((second, third));
        assert!(greeting.one_more(v4(1), 0).is_none());
        assert!(greeting.0.lock().unwrap().is_empty());
    }

    #[test]
    fn one_that_wanted_nothing_is_left_alone_longest_by_one_that_wants_nothing_either() {
        let tried = |times, idle| Tried { at: Instant::now(), times, unreached: false, stranger: false, idle };
        // Twice as long each time, whoever it was and whoever asks; and no longer than so long.
        for wanting in [true, false] {
            assert_eq!(tried(1, false).rest(wanting), FIRST_REDIAL);
            assert_eq!(tried(3, false).rest(wanting), 4 * FIRST_REDIAL);
            assert_eq!(tried(u32::MAX, false).rest(wanting), LONGEST_REDIAL);
        }
        // One that had all it would have, to one that has something to fetch, is one
        // that may have it: it rests as any other does. To one that has not, it is
        // nobody to go to, for as long as anyone is left alone.
        assert_eq!(tried(1, true).rest(true), FIRST_REDIAL);
        assert_eq!(tried(1, true).rest(false), LONGEST_REDIAL);
    }

    #[test]
    fn peers_come_over_ipv6_where_they_come_at_any_address_or_one_is_said() {
        let (any, one) = (Ipv6Addr::UNSPECIFIED, Ipv6Addr::LOCALHOST);
        let at = |listen: [u8; 4]| IpAddr::from(listen);
        // At any address over IPv4: at any over IPv6, or at the one that is said.
        assert_eq!(over_ipv6(at([0, 0, 0, 0]), Some(any)), Some(any));
        assert_eq!(over_ipv6(at([0, 0, 0, 0]), Some(one)), Some(one));
        // At one address over IPv4: not at every one over IPv6 for having said nothing.
        assert_eq!(over_ipv6(at([127, 0, 0, 1]), Some(any)), None);
        assert_eq!(over_ipv6(at([127, 0, 0, 1]), Some(one)), Some(one));
        // Not asked for; and a port that is of IPv6 itself has no other beside it.
        assert_eq!(over_ipv6(at([0, 0, 0, 0]), None), None);
        assert_eq!(over_ipv6(IpAddr::V6(any), Some(any)), None);
        assert_eq!(over_ipv6(IpAddr::V6(one), Some(one)), None);
    }

    #[test]
    fn the_router_sends_what_comes_to_where_peers_come() {
        let asked = |interface: Option<[u8; 4]>| ForwardConfig {
            interface: interface.map(Ipv4Addr::from),
            ..ForwardConfig::default()
        };
        let at = |listen: [u8; 4]| IpAddr::from(listen);
        // Peers come by any address: as asked, whatever was asked.
        assert_eq!(to_where_peers_come(asked(None), at([0, 0, 0, 0])), Some(asked(None)));
        assert_eq!(to_where_peers_come(asked(Some([10, 0, 0, 5])), at([0, 0, 0, 0])), Some(asked(Some([10, 0, 0, 5]))));
        // They come at one address: the router is asked for that one, and no other.
        assert_eq!(to_where_peers_come(asked(None), at([10, 0, 0, 5])), Some(asked(Some([10, 0, 0, 5]))));
        assert_eq!(
            to_where_peers_come(asked(Some([10, 0, 0, 5])), at([10, 0, 0, 5])),
            Some(asked(Some([10, 0, 0, 5])))
        );
        assert_eq!(to_where_peers_come(asked(None), at([127, 0, 0, 1])), Some(asked(Some([127, 0, 0, 1]))));
        assert_eq!(to_where_peers_come(asked(Some([10, 0, 0, 5])), at([127, 0, 0, 1])), None);
        assert_eq!(to_where_peers_come(asked(Some([10, 0, 0, 5])), at([10, 0, 0, 6])), None);
        // And over IPv6 nothing a router sends on is sure to be heard.
        assert_eq!(to_where_peers_come(asked(None), IpAddr::V6(Ipv6Addr::LOCALHOST)), None);
        assert_eq!(to_where_peers_come(asked(None), IpAddr::V6(Ipv6Addr::UNSPECIFIED)), None);
    }

    #[test]
    fn the_node_of_the_dht_goes_by_an_address_more_than_a_strangers_word_says_is_ours() {
        let nobody =
            OwnAddress { ip: [84, 124, 73, 14].into(), router: false, tracker: false, peers: 0, itself: false };
        let seen = Some(Ipv4Addr::new(84, 124, 73, 14));
        // A tracker's word, or two peers', or a tracker's and one peer's, is a
        // stranger's; the router's is not, nor is a connection that came back, nor
        // a tracker and two peers saying the same.
        let tracker = OwnAddress { tracker: true, ..nobody };
        for strangers in [tracker, OwnAddress { peers: 3, ..nobody }, OwnAddress { peers: 1, ..tracker }] {
            assert_eq!(for_the_node(&[strangers], false), None, "{strangers:?}");
        }
        let together = OwnAddress { peers: 2, ..tracker };
        for ours in [OwnAddress { router: true, ..nobody }, OwnAddress { itself: true, ..nobody }, together] {
            assert_eq!(for_the_node(&[ours], false), seen, "{ours:?}");
        }
        // Through a proxy, what trackers and peers see is the proxy: their word is
        // not taken together either, and the router's is as ever.
        assert_eq!(for_the_node(&[together], true), None);
        assert_eq!(for_the_node(&[OwnAddress { router: true, ..together }], true), seen);
        assert_eq!(for_the_node(&[OwnAddress { itself: true, ..nobody }], true), seen);
        // Not an address of a provider's network or of another router, whoever says
        // it; nor one over IPv6, the node speaking over IPv4. The first that will do
        // of those believed, which are in the order of how much says so.
        let inner = OwnAddress { ip: [100, 64, 0, 9].into(), router: true, ..nobody };
        let newer = OwnAddress { ip: "2001:4860::1".parse().unwrap(), router: true, ..nobody };
        assert_eq!(for_the_node(&[inner, newer], false), None);
        assert_eq!(for_the_node(&[inner, tracker, OwnAddress { router: true, ..nobody }, newer], false), seen);
        assert_eq!(for_the_node(&[], false), None);
    }

    #[test]
    fn the_network_spoken_to_is_the_one_peers_come_by() {
        let asked = |interface: [u8; 4]| LsdConfig { interface: interface.into(), ..LsdConfig::default() };
        let any = asked([0, 0, 0, 0]);
        let at = |listen: [u8; 4]| IpAddr::from(listen);
        // Peers come by any network: what was asked for, whatever it was.
        assert_eq!(by_the_way_peers_come(any, at([0, 0, 0, 0])), Some(any));
        assert_eq!(by_the_way_peers_come(asked([10, 0, 0, 5]), at([0, 0, 0, 0])), Some(asked([10, 0, 0, 5])));
        assert_eq!(by_the_way_peers_come(any, IpAddr::V6(Ipv6Addr::UNSPECIFIED)), Some(any));
        // They come at one address: that one's network, asked for or not. A client that
        // listens on this machine alone says nothing to the network outside.
        assert_eq!(by_the_way_peers_come(any, at([127, 0, 0, 1])), Some(asked([127, 0, 0, 1])));
        assert_eq!(
            by_the_way_peers_come(any, at([10, 0, 0, 5])).map(|lsd| lsd.interface),
            Some(Ipv4Addr::new(10, 0, 0, 5))
        );
        assert_eq!(by_the_way_peers_come(asked([10, 0, 0, 5]), at([10, 0, 0, 5])), Some(asked([10, 0, 0, 5])));
        // And nothing is said of a port on one network to those on another.
        assert_eq!(by_the_way_peers_come(asked([10, 0, 0, 5]), at([127, 0, 0, 1])), None);
        assert_eq!(by_the_way_peers_come(any, IpAddr::V6(Ipv6Addr::LOCALHOST)), None);
    }

    /// A client that everything goes by one network for is a client while that network
    /// is away, with no port to come to and nothing to send by; when the network is
    /// there its port is, the same one each time, over TCP and for the node of the
    /// DHT over UDP; and when it goes the port goes with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_port_peers_come_to_is_there_when_the_one_network_is_and_is_not_while_that_is_away() {
        use crate::net::tests::{ITSELF, can_be_tried, stands_for};
        if !can_be_tried() {
            return;
        }
        let name = format!("bs-client-{}", std::process::id());
        stands_for(&name, None);
        let config = Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            listen6: None,
            only_by: Some(name.clone()),
            dht: Some(DhtConfig { routers: Vec::new(), ..DhtConfig::default() }),
            lsd: Some(LsdConfig::default()),
            ..Config::default()
        };
        let client = Client::start(config).await.unwrap();
        let there: SocketAddr = ([127, 0, 0, 1], client.port()).into();
        assert_ne!(there.port(), 0);
        // Everything that was asked for is to be, and the wire is told nothing.
        assert!(client.utp() && client.dht_nodes().is_some() && !client.local_discovery());
        let comes = async || tokio::net::TcpStream::connect(there).await.is_ok();
        // A node of the DHT answers whoever asks it who it is: by this it is known
        // that there is a socket over UDP at the port.
        let answers = async || {
            let asking = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            asking.send_to(b"d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe", there).await.unwrap();
            let mut packet = [0; 256];
            tokio::time::timeout(Duration::from_millis(300), asking.recv_from(&mut packet))
                .await
                .is_ok_and(|read| read.is_ok())
        };
        let stands = async |so: bool| {
            for _ in 0..100 {
                if client.only_by_there() == Some(so) && comes().await == so && answers().await == so {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        };
        assert!(stands(false).await, "nobody comes while the network is away");
        for _ in 0..2 {
            stands_for(&name, Some(ITSELF));
            assert!(stands(true).await, "peers come when the network is there");
            stands_for(&name, None);
            assert!(stands(false).await, "and nobody when it is gone again");
        }
        client.close().await;
    }
}
