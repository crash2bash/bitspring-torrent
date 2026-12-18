//! One torrent among its peers: what each of them has said, what was asked of whom, and
//! what to say next.
//!
//! Nothing here reads a socket or a disk. Whoever drives it says what happened (a peer
//! connected, said this, went away; a piece was hashed and is right; a second passed) and
//! takes from [`Torrent::poll`] what is to be done about it: a message to send, a block to
//! read and upload, a piece to hash, a peer to drop. The bytes of blocks never come through
//! here, only their numbers: the driver holds them, and is told which to keep.
//!
//! A peer is asked for as much as a few seconds of its own speed ([`crate::pace`]), of the
//! blocks the swarm can least afford to lose ([`crate::picker`]). A block a peer is slow
//! with is asked of a second one, within a small allowance, in place of waiting for it. A
//! piece that hashes wrong is fetched again from peers that had no part in it, and when it
//! then comes right, the blocks that differ say who lied: nobody is dropped on suspicion.
//!
//! Who is uploaded to is the old rule and a fair one: the peers that give the most, and
//! one more by chance, so that a newcomer with nothing to give yet gets a start.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::{IpAddr, SocketAddr},
    ops::Range,
    sync::Arc,
    time::Duration,
};

use crate::{
    bitfield::Bitfield,
    exchange::{self, Told},
    ids::Sha256Digest,
    layout::{BLOCK, Block, Layout},
    limit,
    merkle::{self, FileTree, PieceLayers},
    metadata,
    metainfo::{Info, V2Piece},
    pace::{self, Allowance, Pace, Tuning},
    picker::{Order, PeerKey, Picker, SKIP},
    punch::{self, Punch, Sometimes},
    reach::Trust,
    time::Time,
    wire::{
        BlockRequest, ExtendedHandshake, HashRequest, HolepunchMessage, LT_UPLOAD_ONLY, Message, MetadataMessage,
        PexFlags, UT_HOLEPUNCH, UT_METADATA, UT_PEX,
    },
};

/// How many times a second, at the most, hashes of a file's tree are looked for, for one
/// peer: after that it is told no, unlooked.
pub const HASHES_A_SECOND: u32 = 64;
/// The most pieces a file has whose tree is made when a peer first asks about it: as
/// many hashes, between one message and the next. See [`Torrent::give_hashes`].
pub const GROWN_AT_ONCE: usize = 1 << 16;

/// For how many requests at once, of all peers together, pieces are read to make the
/// hashes of their blocks of: nobody keeps those, and each such answer is as much as
/// eight megabytes read and hashed, or a piece where that is more, for forty bytes
/// from one who need not be let ask for blocks. One peer has one at a time, and after
/// it no hashes of any kind for the rest of that second.
pub const LEAVES_AT_ONCE: usize = 2;
/// The most that is read for one such request: what is asked for is in the pieces it
/// is in, and less than a piece is proved by all of the piece, however long pieces
/// are. Where that is more than this, it is told no.
pub const MOST_READ_FOR_LEAVES: u64 = 16 << 20;

/// How many pieces at once are kept, found wrong, while a peer is asked what their
/// blocks hash to, and then while the blocks that are wrong come again: whoever
/// drives this holds each meanwhile, as nothing that its disk is behind with.
pub const DOUBTED_AT_ONCE: usize = 4;
/// How long a peer has to say what the blocks of such a piece hash to, and of how
/// many peers that is asked, one after another, before the piece is let go whole.
const BLOCKS_SAID_WITHIN: Duration = Duration::from_secs(10);
const BLOCKS_ASKED_OF: usize = 3;

/// A piece found wrong, kept while a peer is asked what its blocks hash to: which
/// says which of them are wrong, and so who sent them.
#[derive(Debug)]
struct Doubt {
    /// What its blocks hash to as they are here.
    ours: Vec<Sha256Digest>,
    request: HashRequest,
    /// What the hashes asked for come to if they are the right ones: the piece's own.
    sum: Sha256Digest,
    /// Whom it is asked of now and since when, and whom it has been asked of.
    asked: PeerKey,
    since: Time,
    tried: Vec<PeerKey>,
}

/// The most requests for hashes that wait, of all peers together, for the trees of files
/// that are being made elsewhere: whoever asks beyond that is told no.
pub const WAIT_FOR_A_TREE: usize = 256;

/// What the pieces of a v2 torrent's files are to hash to, for peers that ask.
#[derive(Debug)]
struct Hashes {
    info: Arc<Info>,
    /// The trees made of it so far.
    trees: PieceLayers,
    /// The files whose trees are being made by whoever drives this, by their roots, and
    /// who asked what of each meanwhile.
    growing: BTreeMap<Sha256Digest, Vec<(PeerKey, HashRequest)>>,
}

/// What comes of a request for hashes of a file's tree.
enum Asked {
    /// The hashes asked for and after them those that prove them.
    Given(Vec<u8>),
    No,
    /// The hashes of blocks, which are made of these pieces when they have been read.
    Read {
        pieces: Range<u32>,
    },
    /// It is answered when the file's tree has been made; which is asked for now, if
    /// `grow`.
    Wait {
        grow: bool,
    },
}

impl Hashes {
    fn asked(&mut self, peer: PeerKey, request: HashRequest, have: &Bitfield) -> Asked {
        let HashRequest { pieces_root, base_layer, index, length, proof_layers } = request;
        let root = Sha256Digest(pieces_root);
        // The hashes of blocks, where those are not the hashes of pieces: made of
        // what is read, and proved by the tree over the file's pieces, but for a
        // file that is one piece and has no such tree.
        let read = match base_layer == 0 && self.info.piece_length > BLOCK {
            true => match self.to_read(&request, have) {
                Some((pieces, true)) => return Asked::Read { pieces },
                Some((pieces, false)) => Some(pieces),
                None => return Asked::No,
            },
            false => None,
        };
        if !self.trees.has(&root) {
            let Some(pieces) = self.info.pieces_under(&root) else { return Asked::No };
            let may = self.trees.may_be_asked(pieces.len() as u64, base_layer, index, length, proof_layers);
            if read.is_none() && !may {
                return Asked::No;
            }
            if pieces.len() > GROWN_AT_ONCE {
                if self.growing.values().map(Vec::len).sum::<usize>() >= WAIT_FOR_A_TREE {
                    return Asked::No;
                }
                let grow = !self.growing.contains_key(&root);
                self.growing.entry(root).or_default().push((peer, request));
                return Asked::Wait { grow };
            }
            self.trees.grow(root, pieces.iter().map(|piece| piece.sum).collect());
        }
        match read {
            Some(pieces) => Asked::Read { pieces },
            None => self.proved(&request).map_or(Asked::No, Asked::Given),
        }
    }

    /// What to ask a peer to know what the blocks of a piece hash to, and what those
    /// hashes are to come to: all the piece's at once, which its own hash proves with
    /// nothing above it. `None` where that is more than is asked for at once, which is
    /// of a piece of more than eight megabytes; and of a piece of one block.
    fn of_blocks(&self, piece: u32) -> Option<(HashRequest, Sha256Digest)> {
        let V2Piece { sum, alone } = *self.info.v2_pieces.as_ref()?.get(piece as usize)?;
        // One file's, where every file begins a piece: files of nothing may lie beside it.
        let of_file = |at: usize| self.info.layout.pieces_of(at);
        let has = |at: &usize| self.info.files.get(*at).is_some_and(|file| file.length > 0);
        let at = self.info.layout.files_of(piece).find(has)?;
        let (blocks, per_piece) = (self.info.layout.blocks_in(piece), self.info.piece_length / BLOCK);
        let (index, length) = match alone {
            true => (0, blocks.checked_next_power_of_two()?),
            false => ((piece - of_file(at).start).checked_mul(per_piece)?, per_piece),
        };
        let pieces_root = self.info.files[at].pieces_root?.0;
        let request = HashRequest { pieces_root, base_layer: 0, index, length, proof_layers: 0 };
        (blocks > 1 && (2..=merkle::MAX_HASHES).contains(&length)).then_some((request, sum))
    }

    /// The pieces of the torrent that hold what a request for the hashes of a file's
    /// blocks asks for, and whether the file is that one piece and no more: of pieces
    /// that are here, in whichever of the files that are the same file has them.
    /// `None` for a request there is no answer to, for one that would have more read
    /// than is read for one, and where what it asks for is not here.
    fn to_read(&self, request: &HashRequest, have: &Bitfield) -> Option<(Range<u32>, bool)> {
        let HashRequest { pieces_root, index, length, proof_layers, .. } = *request;
        let has = |file: &crate::metainfo::File| file.length > 0 && file.pieces_root == Some(Sha256Digest(pieces_root));
        for (at, file) in self.info.files.iter().enumerate().filter(|(_, file)| has(file)) {
            let (of_file, blocks) = (self.info.layout.pieces_of(at), file.length.div_ceil(u64::from(BLOCK)));
            let (pieces, alone) = match of_file.len() {
                0 => return None,
                1 => (merkle::blocks_may_be_asked(blocks, index, length, proof_layers).then_some(of_file)?, true),
                many => {
                    let within = self.trees.pieces_to_read(many as u64, blocks, index, length, proof_layers)?;
                    let piece = |within: u64| u32::try_from(within).ok()?.checked_add(of_file.start);
                    (piece(within.start)?..piece(within.end)?, false)
                }
            };
            let bytes: u64 = pieces.clone().map(|piece| u64::from(self.info.layout.piece_len(piece))).sum();
            if bytes > MOST_READ_FOR_LEAVES {
                return None;
            }
            if pieces.clone().all(|piece| have.get(piece)) {
                return Some((pieces, alone));
            }
        }
        None
    }

    /// The answer to a request for the hashes of blocks, of the hashes of the blocks
    /// of the pieces that were read for it: all of them, or there is none.
    fn proved_of(&self, request: &HashRequest, leaves: &[Sha256Digest], have: &Bitfield) -> Option<Vec<u8>> {
        let HashRequest { pieces_root, index, length, proof_layers, .. } = *request;
        // Of whichever of the files that are the same file: what is in them is the same.
        let (pieces, alone) = self.to_read(request, have)?;
        let blocks: usize = pieces.clone().map(|piece| self.info.layout.blocks_in(piece) as usize).sum();
        if leaves.len() != blocks {
            return None;
        }
        let (asked, proof) = match alone {
            true => merkle::prove(leaves, 0, index, length, proof_layers)?,
            false => {
                let root = Sha256Digest(pieces_root);
                let of_file = |at: usize| self.info.layout.pieces_of(at);
                let its = |at: &usize| of_file(*at).start <= pieces.start && pieces.end <= of_file(*at).end;
                let first = u64::from(pieces.start.checked_sub(of_file((0..self.info.files.len()).find(its)?).start)?);
                self.trees.prove_blocks(&root, first, leaves, index, length, proof_layers)?
            }
        };
        Some(asked.iter().chain(&proof).flat_map(|hash| hash.0).collect())
    }

    fn proved(&self, request: &HashRequest) -> Option<Vec<u8>> {
        let HashRequest { pieces_root, base_layer, index, length, proof_layers } = *request;
        let (asked, proof) = self.trees.prove(&Sha256Digest(pieces_root), base_layer, index, length, proof_layers)?;
        Some(asked.iter().chain(&proof).flat_map(|hash| hash.0).collect())
    }
}

/// The numbers a torrent goes by.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// How much is asked of a peer, and when it is late.
    pub tuning: Tuning,
    /// How many peers are uploaded to at once.
    pub upload_slots: usize,
    /// How often who is uploaded to is looked at again.
    pub choke_every: Duration,
    /// How long the peer uploaded to by chance keeps its turn.
    pub optimistic_every: Duration,
    /// How many requests of a peer's are kept waiting; more are refused. Peers are told.
    pub request_queue: u32,
    /// How many blocks for one peer the driver is given to read and send at a time. The
    /// rest wait here, where a peer that changes its mind can still take them back.
    pub uploads_at_once: u32,
    /// A peer that has been sent nothing for this long is sent a message that says nothing.
    pub keep_alive: Duration,
    /// A peer that has sent nothing at all for this long is gone, whatever its socket says.
    pub dead_after: Duration,
    /// What we are called, in the extended handshake: nothing, and it is not said.
    pub client: String,
    /// The port peers reach us at, which those we went to have no other way to know.
    pub listen_port: Option<u16>,
    /// The torrent's description, the `info` dictionary as it was read, for peers that
    /// have only its hash to ask for (BEP 9). None, and nobody is given it.
    pub description: Option<Arc<[u8]>>,
    /// Peers are told of one another, and heard when they tell of others (BEP 11). Not
    /// for a torrent marked private, whose peers are its tracker's to give.
    pub exchange: bool,
    /// Peers behind routers are brought together, and we with them (BEP 55, `punch`):
    /// for whoever drives this to say, since it wants uTP to go by, and not for a
    /// torrent marked private, since it tells peers of one another.
    pub holepunch: bool,
    /// Whose word is taken for where peers are, of those peers tell of.
    pub trust: Trust,
    /// This torrent may be looked for in the DHT, and there is a node to look with: where
    /// peers say their nodes are is passed on.
    pub dht: bool,
    /// The port our node of the DHT is at, if peers that have a node are to be told of it.
    /// Not of one that only asks and answers nobody.
    pub dht_port: Option<u16>,
    /// What chance starts from: the same number, the same choices.
    pub seed: u64,
    /// Of a torrent that has everything when it begins, and is the only one that has:
    /// a peer is not told so. It is shown a piece or two that few have, as if they
    /// had just come, and another when it says it has one of those (BEP 16). So what
    /// goes up goes to pieces the others have not, and not many times over to the
    /// ones they like best, and the whole of it is out among them having been given
    /// little more than once. Until [`Torrent::show_everything`].
    pub super_seed: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            tuning: Tuning::default(),
            upload_slots: 4,
            choke_every: Duration::from_secs(10),
            optimistic_every: Duration::from_secs(30),
            request_queue: 500,
            uploads_at_once: 4,
            keep_alive: Duration::from_secs(100),
            dead_after: Duration::from_secs(240),
            client: "BitSpring".to_owned(),
            listen_port: None,
            description: None,
            exchange: false,
            holepunch: false,
            trust: Trust::default(),
            dht: false,
            dht_port: None,
            seed: 0,
            super_seed: false,
        }
    }
}

/// How it stands with one peer, for showing to a person: [`Torrent::peer`].
#[derive(Debug, Clone, PartialEq)]
pub struct PeerView {
    /// What it calls itself, if it has said: its own word, no longer than a name may be
    /// and with nothing in it that is not for showing.
    pub client: Option<String>,
    /// Bytes a second coming from it, and going to it.
    pub down_rate: f64,
    pub up_rate: f64,
    /// Bytes of blocks it gave that were needed, and bytes of blocks given it.
    pub downloaded: u64,
    pub uploaded: u64,
    /// How many pieces it has.
    pub has: u32,
    /// It has all of them.
    pub seed: bool,
    /// It wants nothing of anybody, by its own word.
    pub upload_only: bool,
    pub choking_us: bool,
    pub interested_in_us: bool,
    pub choked_by_us: bool,
    /// We have told it we want something it has.
    pub interesting: bool,
    /// Blocks asked of it that have not come.
    pub owed: usize,
}

/// What the two handshakes agreed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hello {
    /// Both sides know the fast extension (BEP 6).
    pub fast: bool,
    /// Both sides know the extension protocol (BEP 10).
    pub extended: bool,
    /// Where the connection is from, if whoever drives this knows.
    pub addr: Option<SocketAddr>,
    /// We went to it: where the connection is from is where it can be reached.
    pub dialed: bool,
    /// It says it has a node of the DHT (BEP 5).
    pub dht: bool,
    /// The connection is over uTP: it is one that can be reached so.
    pub utp: bool,
    /// It was told already that we have nothing, by one that asked it what the
    /// torrent is ([`crate::metadata::Fetch`]) and is its peer still, now that that is
    /// known: the first thing said is said once (BEP 6). Only of a torrent that has
    /// nothing: what it has cannot be said first any more.
    pub told_nothing: bool,
    /// It is a web server that has the torrent's files, and no peer: blocks are asked
    /// of it, and nothing else that a peer is asked.
    pub server: bool,
}

/// A message of ours, owning what it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    KeepAlive,
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    Have(u32),
    Bitfield(Vec<u8>),
    HaveAll,
    HaveNone,
    Request(BlockRequest),
    Cancel(BlockRequest),
    Reject(BlockRequest),
    /// Hashes of a file's tree are asked for (BEP 52).
    HashRequest(HashRequest),
    /// Hashes of a file's tree that were asked for, and after them those that prove
    /// them, thirty-two bytes each (BEP 52).
    Hashes {
        request: HashRequest,
        hashes: Vec<u8>,
    },
    HashReject(HashRequest),
    Port(u16),
    Extended {
        id: u8,
        payload: Vec<u8>,
    },
}

impl Outgoing {
    /// The message as it is encoded.
    pub fn as_message(&self) -> Message<'_> {
        match self {
            Outgoing::KeepAlive => Message::KeepAlive,
            Outgoing::Choke => Message::Choke,
            Outgoing::Unchoke => Message::Unchoke,
            Outgoing::Interested => Message::Interested,
            Outgoing::NotInterested => Message::NotInterested,
            Outgoing::Have(piece) => Message::Have(*piece),
            Outgoing::Bitfield(bits) => Message::Bitfield(bits),
            Outgoing::HaveAll => Message::HaveAll,
            Outgoing::HaveNone => Message::HaveNone,
            Outgoing::Request(request) => Message::Request(*request),
            Outgoing::Cancel(request) => Message::Cancel(*request),
            Outgoing::Reject(request) => Message::RejectRequest(*request),
            Outgoing::HashRequest(request) => Message::HashRequest(*request),
            Outgoing::Hashes { request, hashes } => Message::Hashes { request: *request, hashes },
            Outgoing::HashReject(request) => Message::HashReject(*request),
            Outgoing::Port(port) => Message::Port(*port),
            Outgoing::Extended { id, payload } => Message::Extended { id: *id, payload },
        }
    }
}

/// Something for the driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send {
        peer: PeerKey,
        message: Outgoing,
    },
    /// Read these bytes and send them to the peer as a `piece` message, then say so with
    /// [`Torrent::sent`].
    Upload {
        peer: PeerKey,
        request: BlockRequest,
    },
    /// Every block of the piece is with the driver: hash it and say what came of it with
    /// [`Torrent::checked`].
    Check {
        piece: u32,
    },
    /// The piece is right: write it where it belongs.
    Save {
        piece: u32,
    },
    /// Make the tree over the pieces of the file with this root, of what the torrent says
    /// they are to hash to ([`Info::pieces_under`], [`FileTree::over_pieces`]), and
    /// give it with [`Torrent::give_tree`]: a peer asked for hashes of it, and it is
    /// of more pieces than are hashed between one message and the next.
    Grow {
        pieces_root: Sha256Digest,
    },
    /// Read these pieces, which are here, and give the hashes of their blocks, in their
    /// order, with [`Torrent::give_leaves`]: a peer asked for hashes of blocks, which
    /// nobody keeps. If they cannot be read, that is said there too.
    Leaves {
        peer: PeerKey,
        request: HashRequest,
        pieces: Range<u32>,
    },
    /// The piece is wrong: let go of its blocks. If `remember`, keep a hash of each first:
    /// when the piece comes right, the blocks that are then different are the ones that
    /// were wrong, and [`Checked::Good`] says which.
    Discard {
        piece: u32,
        remember: bool,
    },
    /// These blocks of the piece are wrong, the others stand: let go of these.
    DiscardBlocks {
        piece: u32,
        blocks: Vec<u32>,
    },
    /// Close the connection. The peer is forgotten here already.
    Close {
        peer: PeerKey,
        why: Why,
    },
    /// A peer that has gone already gave what was not the torrent's: it was found out
    /// only now. There is no connection to close, but whoever drives this may know where
    /// the peer was, and not have it back.
    Lied {
        peer: PeerKey,
    },
    /// A peer told of these peers: somewhere to try, on its word.
    Peers {
        from: PeerKey,
        addrs: Vec<SocketAddr>,
    },
    /// Go to the peer there now, over uTP and nothing else: it is going to us at this
    /// moment, and each of the two gets through the other's router as the answer to
    /// what the other sent (`punch`).
    Punch {
        addr: SocketAddr,
    },
    /// A peer says it has a node of the DHT, there: one to ask, and to know if it answers.
    Node {
        addr: SocketAddr,
    },
    /// A peer says where it sees us (`yourip`): what we look like from where it is,
    /// on its word (`own`).
    SeenAt {
        from: PeerKey,
        ip: IpAddr,
    },
    /// Everything that was wanted is here.
    Finished,
}

/// Why a peer was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It said what the protocol does not let it say.
    Broke(Rule),
    /// It sent bytes that were not the torrent's. Not one to connect to again.
    Lied,
    /// It said nothing for too long.
    Silent,
    /// It has everything and so have we.
    NothingToTrade,
    /// It did nothing: what it was told of what is here holds no longer, and there
    /// is more to tell it than is told a piece at a time. Met anew, it is told all of
    /// it at once: so it is one to go to again now, and not to leave alone.
    ToBeMetAnew,
}

/// A rule of the protocol that a peer broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// What it has, said whole a second time or after saying it piece by piece.
    BitfieldLate,
    /// A bitfield that is not as long as the torrent has pieces.
    BitfieldLength,
    /// A piece the torrent does not have.
    NoSuchPiece,
    /// Bytes that are no block of the torrent's: nothing we would have asked for.
    NotABlock,
}

/// What became of a piece that was hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// It is right. `differed` are the blocks that are not what they were when the piece
    /// was last found wrong, if the driver was told to remember that; else none.
    Good { differed: Vec<u32> },
    /// It is wrong, and there is no saying where.
    Bad,
    /// It is wrong, of a v2 torrent, and these are what its blocks hash to, in their
    /// order: a peer that says what they are to hash to says which are wrong. The
    /// piece is kept as it is until [`Output::Discard`] or [`Output::DiscardBlocks`].
    BadOf(Vec<Sha256Digest>),
    /// These blocks of it are wrong and the rest are right, which a v2 torrent can tell.
    BadBlocks(Vec<u32>),
}

/// What to do with the bytes of a message just handed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing: they have been dealt with, or are of no use.
    Done,
    /// They are this block, and it was needed: keep it until its piece is checked.
    Keep(Block),
}

/// The one reason nothing is coming in, when nothing is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holdup {
    /// There is nobody to ask.
    NoPeers,
    /// Nobody connected has any of what is missing: this many wanted pieces are with no
    /// peer at all.
    NobodyHasIt { pieces: u32 },
    /// Peers have it and none of them lets us ask.
    AllChoking { peers: u32 },
    /// It has been asked for, and the peers asked have stopped answering.
    PeersSilent { peers: u32 },
    /// It is all here and being hashed.
    Checking { pieces: u32 },
}

/// A peer is new, and likelier to be given a turn by chance, for this long.
const NEW: Duration = Duration::from_secs(60);
/// The most blocks asked of a second peer in one go.
const HEDGES_AT_ONCE: usize = 16;
/// The most pieces a peer's word is taken for that it may be asked while it chokes us.
const MOST_ALLOWED_FAST: usize = 64;
/// How many blocks taken back from a peer are remembered as having been asked of it.
const MOST_TAKEN_BACK: usize = 256;
/// The number we would have a peer say under that it wants nothing of anybody, or
/// that it does again ([`LT_UPLOAD_ONLY`]).
const UPLOAD_ONLY_ID: u8 = 4;

#[derive(Debug)]
struct Peer {
    fast: bool,
    /// The pieces it has. All of them for a seed.
    has: Bitfield,
    /// It has everything, and the picker counts it apart.
    seed: bool,
    /// It has said what it has, whole or piece by piece: it cannot say it whole again.
    announced: bool,
    choking_us: bool,
    interested_in_us: bool,
    choked_by_us: bool,
    /// We have told it we are interested.
    interesting: bool,
    /// It wants nothing of anybody, by its own word.
    upload_only: bool,
    /// Whether we have told it that we want nothing of anybody, if it can be told.
    told_upload_only: Option<bool>,
    /// The number it wants that said under when it changes, if it knows of that.
    upload_only_id: Option<u8>,
    pace: Pace,
    /// What we asked of it and have not had, in the order asked.
    owed: VecDeque<Block>,
    /// What we asked of it and took back, when it went quiet or choked us without the
    /// fast extension: the latest of it. It may have been on its way already, and what
    /// was asked for is taken if it still comes.
    taken_back: VecDeque<Block>,
    /// Pieces it lets us ask for while it chokes us.
    may_ask_choked: BTreeSet<u32>,
    /// It refused a request since the last tick, and is not asked again until the next.
    refused: bool,
    their_requests: VecDeque<BlockRequest>,
    /// Blocks the driver has been told to send it and has not said it sent.
    uploading: u32,
    uploaded_since_tick: u64,
    /// Bytes a second we send it, smoothed.
    up_rate: f64,
    /// Bytes of blocks it gave that were needed, and bytes of blocks given it.
    downloaded: u64,
    uploaded: u64,
    /// What it calls itself, if it has said.
    client: Option<String>,
    heard: Time,
    said: Time,
    connected: Time,
    /// Where it can be reached: where we went to it, or where it came from and the port
    /// it says it listens on; or just where it came from, if that was over uTP and it
    /// has not said.
    addr: Option<SocketAddr>,
    /// It has said what it knows beyond the first protocol, or will not be saying:
    /// until then others are not told of it, who would be told the half of it.
    greeted: bool,
    from: Option<SocketAddr>,
    dialed: bool,
    /// The connection with it is over uTP.
    utp: bool,
    /// The number it wants pieces of the description sent under, if it asks for them.
    metadata_id: Option<u8>,
    /// Pieces of the description it has been given.
    described: u32,
    /// How many times it has had hashes of a file's tree looked for, since when.
    hashes_given: (Time, u32),
    /// Pieces are being read to make the hashes of their blocks of, for it.
    leaves_owed: bool,
    /// What it has been told of the other peers.
    told: Told,
    /// The number it wants word of holes to be made sent under, if it knows of them.
    holepunch_id: Option<u8>,
    /// How often it has asked to be brought together with another, and how often it
    /// has said to go somewhere that was not asked for.
    asked_of_us: Sometimes,
    sent_us: Sometimes,
    /// It has said where its node of the DHT is; it is heard once.
    told_of_node: bool,
    /// It is a web server, and is asked for blocks and nothing else.
    server: bool,
    /// What it has been shown of what is here, if it was not told all of it
    /// ([`Config::super_seed`]).
    shown: Option<Shown>,
}

/// What a peer has been shown of what is here, a piece at a time.
#[derive(Debug)]
struct Shown {
    /// Every piece it was shown: these it may ask for, and no other.
    all: Bitfield,
    /// Those it has not said it has, the one shown longest ago first: another is
    /// shown when it says it has one.
    now: Vec<u32>,
    /// When it was last shown one.
    at: Time,
}

/// How many pieces a peer is shown that it has not said it has: one to fetch, and one
/// to go on to while it says so.
const SHOWN_AT_ONCE: usize = 2;
/// A peer that wants nothing of us, with as many pieces shown to it as are shown at
/// once, is shown another after so long: it may want some of the files and not those
/// the pieces it was shown are of, and would wait for ever to be shown one it wants.
const SHOWN_ANOTHER_AFTER: Duration = Duration::from_secs(30);
/// Of so many pieces that a peer has not and was not shown, the one to show it is
/// chosen: not of all there are, which with a hundred thousand pieces would be gone
/// through as many times.
const LOOKED_AT_TO_SHOW: usize = 256;
/// A peer is told of so many pieces one by one, when showing a piece at a time is
/// over: one with more to hear of is met anew, and told all of it in one word.
const MOST_TOLD_ONE_BY_ONE: usize = 512;

impl Peer {
    /// Remembers a block as asked of this peer and not waited for any more.
    fn took_back(&mut self, block: Block) {
        if self.taken_back.len() == MOST_TAKEN_BACK {
            self.taken_back.pop_front();
        }
        self.taken_back.push_back(block);
    }
}

/// One torrent and the peers it is connected to.
pub struct Torrent {
    config: Config,
    layout: Arc<Layout>,
    picker: Picker,
    peers: BTreeMap<PeerKey, Peer>,
    out: VecDeque<Output>,
    order: Order,
    /// Something is waiting to play what is being fetched.
    streaming: bool,
    /// The most blocks owing by all peers together, where what comes is held to a speed;
    /// and how long a block may then wait to be read by no fault of the peer's.
    owing_at_most: Option<u32>,
    kept_waiting: Duration,
    /// The speed it was last told it is held to.
    held_to: Option<limit::Rate>,
    /// Pieces with the driver to be hashed.
    checking: BTreeSet<u32>,
    /// For a piece that was found wrong and has not come right yet: who sent each block
    /// of it then.
    suspects: BTreeMap<u32, Vec<Option<PeerKey>>>,
    allowance: Allowance,
    downloaded: u64,
    wasted: u64,
    uploaded: u64,
    said_finished: bool,
    next_choke: Option<Time>,
    optimistic: Option<PeerKey>,
    optimistic_until: Time,
    last_tick: Option<Time>,
    chance: u64,
    scratch: Vec<Block>,
    /// Who told of whom that may be behind a router, and what was asked of whom.
    punch: Punch,
    /// What the pieces of its files are to hash to, for peers that ask (BEP 52): of a v2
    /// torrent, where that is known; and the trees made of it so far.
    hashes: Option<Hashes>,
    /// For how many requests pieces are being read to make the hashes of their blocks.
    leaves_read: usize,
    /// Pieces found wrong, of a v2 torrent, of which a peer is being asked which blocks.
    doubts: BTreeMap<u32, Doubt>,
    /// Pieces found wrong in some of their blocks, the rest of which is kept until
    /// those have come again and the piece is found right, or wrong.
    mending: BTreeSet<u32>,
    /// How many things to be let go wait to be said ([`Torrent::poll_let_go`]).
    letting_go: usize,
    /// Peers are shown what is here a piece at a time ([`Config::super_seed`]).
    showing: bool,
}

fn say(out: &mut VecDeque<Output>, key: PeerKey, peer: &mut Peer, now: Time, message: Outgoing) {
    peer.said = now;
    out.push_back(Output::Send { peer: key, message });
}

impl Torrent {
    /// A torrent of which the pieces in `have` are here already.
    pub fn new(layout: Arc<Layout>, have: &Bitfield, config: Config) -> Torrent {
        let picker = Picker::new(layout.clone(), have, config.seed);
        let said_finished = picker.is_finished();
        Torrent {
            // Only of one that has all of it: one that has some is no seed to pass for less.
            showing: config.super_seed && have.all(),
            // Never nothing, which chance of this kind does not get away from.
            chance: config.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            config,
            layout,
            picker,
            peers: BTreeMap::new(),
            out: VecDeque::new(),
            order: Order::Rarest,
            streaming: false,
            owing_at_most: None,
            kept_waiting: Duration::ZERO,
            held_to: None,
            checking: BTreeSet::new(),
            suspects: BTreeMap::new(),
            allowance: Allowance::default(),
            downloaded: 0,
            wasted: 0,
            uploaded: 0,
            said_finished,
            next_choke: None,
            optimistic: None,
            optimistic_until: Time::START,
            last_tick: None,
            scratch: Vec::new(),
            punch: Punch::default(),
            hashes: None,
            leaves_read: 0,
            doubts: BTreeMap::new(),
            mending: BTreeSet::new(),
            letting_go: 0,
        }
    }

    /// What the pieces of a v2 torrent's files are to hash to is known
    /// ([`Info::v2_pieces`]), and is given to peers that ask for it from now on
    /// (BEP 52): what one that has no more than the torrent's description cannot check a
    /// piece without. Until this is said, and of a torrent that has no such thing,
    /// whoever asks is told no.
    ///
    /// The tree over a file's pieces is made when the file is first asked about, between
    /// one message and the next: of a file of no more than [`GROWN_AT_ONCE`] pieces. One
    /// of more is for whoever drives this to make, somewhere nothing waits on
    /// ([`Output::Grow`]); those that ask meanwhile are answered when it is given.
    pub fn give_hashes(&mut self, info: Arc<Info>) {
        if info.v2_pieces.is_some() {
            let trees = PieceLayers::new(info.piece_length);
            self.hashes = Some(Hashes { info, trees, growing: BTreeMap::new() });
        }
    }

    /// The tree that was asked for with [`Output::Grow`]; or none, if it could not be
    /// made, and whoever waited for it is told no. Nothing, to a torrent that gives
    /// no hashes.
    pub fn give_tree(&mut self, pieces_root: Sha256Digest, tree: Option<FileTree>, now: Time) {
        let Some(hashes) = &mut self.hashes else { return };
        if let Some(tree) = tree {
            hashes.trees.put(pieces_root, tree);
        }
        let made = hashes.trees.has(&pieces_root);
        for (key, request) in hashes.growing.remove(&pieces_root).unwrap_or_default() {
            match (made, self.peers.get_mut(&key)) {
                // As it would have been, had the tree been here when it asked.
                (true, _) => self.hashes_asked(key, request, now),
                (false, Some(peer)) => say(&mut self.out, key, peer, now, Outgoing::HashReject(request)),
                (false, None) => {}
            }
        }
    }

    /// A peer asked for hashes of a file's tree, and may be answered: with them, with
    /// a no, when the tree has been made, or when pieces have been read.
    fn hashes_asked(&mut self, key: PeerKey, request: HashRequest, now: Time) {
        let asked = match &mut self.hashes {
            Some(hashes) => hashes.asked(key, request, self.picker.have()),
            None => Asked::No,
        };
        let Some(peer) = self.peers.get_mut(&key) else { return };
        match asked {
            Asked::Given(hashes) => say(&mut self.out, key, peer, now, Outgoing::Hashes { request, hashes }),
            Asked::No => say(&mut self.out, key, peer, now, Outgoing::HashReject(request)),
            Asked::Wait { grow: false } => {}
            Asked::Wait { grow: true } => {
                self.out.push_back(Output::Grow { pieces_root: Sha256Digest(request.pieces_root) })
            }
            // Of pieces that are here, for one peer one at a time and for few at once:
            // it is a good deal to read for the asking.
            Asked::Read { pieces } => {
                let here = pieces.clone().all(|piece| self.picker.have().get(piece));
                if here && !peer.leaves_owed && self.leaves_read < LEAVES_AT_ONCE {
                    peer.leaves_owed = true;
                    peer.hashes_given.1 = HASHES_A_SECOND;
                    self.leaves_read += 1;
                    self.out.push_back(Output::Leaves { peer: key, request, pieces });
                } else {
                    say(&mut self.out, key, peer, now, Outgoing::HashReject(request));
                }
            }
        }
    }

    /// The hashes of the blocks of the pieces that were to be read ([`Output::Leaves`]),
    /// in their order; or none, if they could not be. To be said for every one that
    /// was asked for, whether or not the peer is here still.
    pub fn give_leaves(&mut self, key: PeerKey, request: HashRequest, leaves: Option<Vec<Sha256Digest>>, now: Time) {
        self.leaves_read = self.leaves_read.saturating_sub(1);
        let have = self.picker.have();
        let proved = leaves.and_then(|leaves| self.hashes.as_ref()?.proved_of(&request, &leaves, have));
        let Some(peer) = self.peers.get_mut(&key) else { return };
        peer.leaves_owed = false;
        let answer = match proved {
            Some(hashes) => Outgoing::Hashes { request, hashes },
            None => Outgoing::HashReject(request),
        };
        say(&mut self.out, key, peer, now, answer);
    }

    /// The next thing for the driver to do, if there is one. To be emptied after every
    /// call that tells the torrent something.
    pub fn poll(&mut self) -> Option<Output> {
        let output = self.out.pop_front()?;
        if matches!(output, Output::Discard { .. } | Output::DiscardBlocks { .. }) {
            self.letting_go = self.letting_go.saturating_sub(1);
        }
        Some(output)
    }

    /// The next piece or blocks to be let go ([`Output::Discard`],
    /// [`Output::DiscardBlocks`]), before whatever else waits to be done. To be
    /// emptied before a block is kept ([`Verdict::Keep`]) by a driver that does not
    /// empty [`Torrent::poll`] after every call: what was let go before the block
    /// came is not the block, and let go after it, the block would go with it.
    pub fn poll_let_go(&mut self) -> Option<Output> {
        if self.letting_go == 0 {
            return None;
        }
        let lets_go = |output: &Output| matches!(output, Output::Discard { .. } | Output::DiscardBlocks { .. });
        let at = self.out.iter().position(lets_go)?;
        self.letting_go -= 1;
        self.out.remove(at)
    }

    fn let_go(&mut self, output: Output) {
        self.letting_go += 1;
        self.out.push_back(output);
    }

    // ---- What is known ----

    pub fn layout(&self) -> &Arc<Layout> {
        &self.layout
    }

    pub fn picker(&self) -> &Picker {
        &self.picker
    }

    /// The pieces that are here and checked.
    pub fn have(&self) -> &Bitfield {
        self.picker.have()
    }

    pub fn is_finished(&self) -> bool {
        self.picker.is_finished()
    }

    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    /// Bytes of blocks that came and were needed.
    pub fn downloaded(&self) -> u64 {
        self.downloaded
    }

    /// Bytes that came for nothing: blocks sent twice or not asked for, and pieces that
    /// were not what they should have been.
    pub fn wasted(&self) -> u64 {
        self.wasted
    }

    pub fn uploaded(&self) -> u64 {
        self.uploaded
    }

    /// Bytes that were asked of a second peer while the first still owed them.
    pub fn asked_twice(&self) -> u64 {
        self.allowance.spent()
    }

    /// Bytes a second coming from a peer, and going to it.
    pub fn rates(&self, peer: PeerKey) -> Option<(f64, f64)> {
        self.peers.get(&peer).map(|peer| (peer.pace.rate(), peer.up_rate))
    }

    /// How it stands with a peer, for showing to a person.
    pub fn peer(&self, peer: PeerKey) -> Option<PeerView> {
        let peer = self.peers.get(&peer)?;
        Some(PeerView {
            client: peer.client.clone(),
            down_rate: peer.pace.rate(),
            up_rate: peer.up_rate,
            downloaded: peer.downloaded,
            uploaded: peer.uploaded,
            has: if peer.seed { self.layout.piece_count() } else { peer.has.count() },
            seed: peer.seed,
            upload_only: peer.upload_only,
            choking_us: peer.choking_us,
            interested_in_us: peer.interested_in_us,
            choked_by_us: peer.choked_by_us,
            interesting: peer.interesting,
            owed: peer.owed.len(),
        })
    }

    /// Why nothing is coming in, if nothing is and something is wanted. The first reason
    /// that holds, of those that would have to be put right first.
    pub fn holdup(&self, now: Time) -> Option<Holdup> {
        if self.picker.is_finished() {
            return None;
        }
        if self.peers.is_empty() {
            return Some(Holdup::NoPeers);
        }
        // The peers that would be asked for something, if they let us: not those whose
        // only pieces we lack are pieces they are kept from.
        let would_ask = |(key, peer): &(&PeerKey, &Peer)| {
            let mut kept_from = self.kept_from(**key, peer, now).peekable();
            if kept_from.peek().is_none() {
                return peer.interesting;
            }
            let mut has = peer.has.clone();
            for piece in kept_from {
                has.set(piece, false);
            }
            self.picker.is_interesting(&has)
        };
        let useful: Vec<&Peer> = self.peers.iter().filter(would_ask).map(|(_, peer)| peer).collect();
        if useful.is_empty() {
            let pieces = (self.checking.len() + self.doubts.len()) as u32;
            return Some(if self.picker.unavailable() == 0 && pieces > 0 {
                Holdup::Checking { pieces }
            } else {
                Holdup::NobodyHasIt { pieces: self.picker.unavailable() }
            });
        }
        let open: Vec<&&Peer> =
            useful.iter().filter(|peer| !peer.choking_us || !peer.may_ask_choked.is_empty()).collect();
        if open.is_empty() {
            return Some(Holdup::AllChoking { peers: useful.len() as u32 });
        }
        if open.iter().all(|peer| peer.pace.silent(now)) {
            return Some(Holdup::PeersSilent { peers: open.len() as u32 });
        }
        None
    }

    // ---- What the user wants ----

    /// How pieces of the same priority are chosen among.
    pub fn set_order(&mut self, order: Order) {
        self.order = order;
    }

    /// What we say of ourselves beyond the first protocol, as things stand.
    fn greeting(&self) -> ExtendedHandshake {
        let mut m = Vec::new();
        if self.config.description.is_some() {
            m.push((UT_METADATA.to_owned(), metadata::OUR_ID));
        }
        if self.config.exchange {
            m.push((UT_PEX.to_owned(), exchange::OUR_ID));
        }
        if self.config.holepunch {
            m.push((UT_HOLEPUNCH.to_owned(), punch::OUR_ID));
        }
        m.push((LT_UPLOAD_ONLY.to_owned(), UPLOAD_ONLY_ID));
        ExtendedHandshake {
            m,
            // One that is called nothing does not say what it is called.
            client: Some(self.config.client.clone()).filter(|called| !called.is_empty()),
            listen_port: self.config.listen_port,
            request_queue: Some(self.config.request_queue),
            metadata_size: self.config.description.as_ref().and_then(|info| u32::try_from(info.len()).ok()),
            upload_only: self.wants_nothing(),
            ..ExtendedHandshake::default()
        }
    }

    /// A piece's priority, [`crate::picker::SKIP`] to [`crate::picker::HIGHEST`].
    pub fn set_priority(&mut self, piece: u32, priority: u8) {
        self.picker.set_priority(piece, priority);
        self.said_finished &= self.picker.is_finished();
    }

    /// How much every piece is wanted, the first of `priorities` for the first piece:
    /// the files that are wanted have changed ([`crate::choice::of_pieces`]). A piece
    /// nothing is said of stays as it was. Peers are told whether they still have
    /// anything we want, or have now; with nothing left to want, it is finished, and
    /// with something to want again it is not, and will be again.
    pub fn set_priorities(&mut self, priorities: &[u8], now: Time) {
        for (piece, priority) in (0u32..).zip(priorities) {
            if self.picker.priority(piece) != *priority {
                self.picker.set_priority(piece, *priority);
            }
        }
        self.let_go_of_stranded();
        let finished = self.picker.is_finished();
        if finished && !self.said_finished {
            self.out.push_back(Output::Finished);
        }
        self.said_finished = finished;
        self.tell_whether_we_want(now);
        for key in self.peers.keys().copied().collect::<Vec<_>>() {
            self.interest(key, now);
        }
        self.part_ways();
        self.fill_all(now);
    }

    /// What is here of a piece that is wanted no more, with none of the rest of it owed
    /// by anybody, is let go: kept, it would be kept for as long as the torrent is,
    /// and so would every other that was begun when what is wanted was changed.
    fn let_go_of_stranded(&mut self) {
        for piece in self.picker.stranded() {
            let here = self.picker.senders(piece);
            let came = (0u32..).zip(&here).filter(|(_, from)| from.is_some());
            self.wasted += came.map(|(index, _)| u64::from(self.layout.block_len(Block { piece, index }))).sum::<u64>();
            self.picker.piece_failed(piece);
            self.mending.remove(&piece);
            self.let_go(Output::Discard { piece, remember: false });
        }
    }

    /// One that was told we want nothing of anybody is told that we do after all, and
    /// the other way about: it may tell others we are a seed, or let us go for one when
    /// it has all of it itself. It is said as it was said, all of it again and this
    /// either way; and under the number of its own that some have for it, who take
    /// nothing back for a second handshake.
    fn tell_whether_we_want(&mut self, now: Time) {
        let finished = self.wants_nothing();
        if !self.peers.values().any(|peer| peer.told_upload_only.is_some_and(|told| told != finished)) {
            return;
        }
        let ours = self.greeting().encode_again();
        for (key, peer) in &mut self.peers {
            if peer.told_upload_only.is_some_and(|told| told != finished) {
                peer.told_upload_only = Some(finished);
                say(&mut self.out, *key, peer, now, Outgoing::Extended { id: 0, payload: ours.clone() });
                if let Some(id) = peer.upload_only_id {
                    say(&mut self.out, *key, peer, now, Outgoing::Extended { id, payload: vec![u8::from(finished)] });
                }
            }
        }
    }

    /// Where a peer can be gone to, if that is known: where we went to it, or where it
    /// came from with the port it says it listens on.
    pub fn listens_at(&self, key: PeerKey) -> Option<SocketAddr> {
        self.peers.get(&key).and_then(|peer| peer.addr)
    }

    /// The pieces something is waiting to play, the most pressing first. While there are
    /// any, a block of theirs that is slow to come is asked of a second peer before
    /// anything else is asked of anybody.
    pub fn set_urgent(&mut self, pieces: &[u32]) {
        self.picker.set_urgent(pieces);
        self.streaming = !pieces.is_empty();
    }

    /// What comes is held to so many bytes a second by whoever drives this, or is not.
    /// Then no more is asked of all the peers together than comes in a few seconds at
    /// that speed ([`limit::owing_at_most`]): what peers send beyond it waits to be
    /// read, and a peer kept waiting so looks late, which it is not. Nor is one taken
    /// for late whose block waits its turn among those that were asked for
    /// ([`limit::kept_waiting`]).
    pub fn set_download_limit(&mut self, rate: Option<limit::Rate>, now: Time) {
        let seconds = self.config.tuning.queue_seconds;
        self.owing_at_most = rate.map(|rate| limit::owing_at_most(rate, seconds, BLOCK));
        // More may be owing than the limit now allows, asked for when it allowed more:
        // all of that is read before a block asked for now. Under the one limit, until
        // it has come down to what is allowed, nobody is waited for any less long than
        // they were; under another, for as long as what is owing now takes at that.
        let owing: usize = self.peers.values().map(|peer| peer.owed.len()).sum();
        let owing = u32::try_from(owing).unwrap_or(u32::MAX);
        let kept = match (rate, self.owing_at_most) {
            (Some(rate), Some(most)) => {
                let kept = limit::kept_waiting(rate, owing.max(most), BLOCK);
                if owing > most && self.held_to == Some(rate) { kept.max(self.kept_waiting) } else { kept }
            }
            _ => Duration::ZERO,
        };
        self.held_to = rate;
        if kept != self.kept_waiting {
            let less = kept < self.kept_waiting;
            self.kept_waiting = kept;
            for peer in self.peers.values_mut() {
                peer.pace.kept_waiting(kept, now);
                // Kept from being read until now, for all that is known, and whatever
                // it said meanwhile with it: it is not gone for a silence that was ours.
                if less && !peer.owed.is_empty() {
                    peer.heard = peer.heard.max(now);
                }
            }
        }
    }

    // ---- What happened ----

    /// A peer connected and the handshakes are done. `peer` is whatever the driver calls
    /// it, and no two connected peers are called the same.
    pub fn peer_connected(&mut self, key: PeerKey, hello: Hello, now: Time) {
        if self.peers.contains_key(&key) {
            return;
        }
        let mut peer = Peer {
            fast: hello.fast,
            has: Bitfield::new(self.layout.piece_count()),
            seed: false,
            announced: false,
            choking_us: true,
            interested_in_us: false,
            choked_by_us: true,
            interesting: false,
            upload_only: false,
            told_upload_only: hello.extended.then(|| self.wants_nothing()),
            upload_only_id: None,
            pace: {
                let mut pace = Pace::new(None, self.config.tuning);
                pace.kept_waiting(self.kept_waiting, now);
                pace
            },
            owed: VecDeque::new(),
            taken_back: VecDeque::new(),
            may_ask_choked: BTreeSet::new(),
            refused: false,
            their_requests: VecDeque::new(),
            uploading: 0,
            uploaded_since_tick: 0,
            up_rate: 0.0,
            downloaded: 0,
            uploaded: 0,
            client: None,
            heard: now,
            said: now,
            connected: now,
            // One that came over uTP came from the socket it listens at over UDP:
            // that is where it is, unless and until it says where else it listens.
            addr: hello.addr.filter(|_| hello.dialed || hello.utp),
            greeted: !hello.extended,
            from: hello.addr,
            dialed: hello.dialed,
            utp: hello.utp,
            metadata_id: None,
            described: 0,
            hashes_given: (now, 0),
            leaves_owed: false,
            told: Told::default(),
            holepunch_id: None,
            asked_of_us: Sometimes::default(),
            sent_us: Sometimes::default(),
            told_of_node: false,
            server: hello.server,
            // A web server is told nothing of what is here at all.
            shown: (self.showing && !hello.server).then(|| Shown {
                all: Bitfield::new(self.layout.piece_count()),
                now: Vec::new(),
                at: now,
            }),
        };
        if hello.extended {
            // And where we see it, which it may not know: it is behind a router as
            // often as we are.
            let your_ip = hello.addr.map(|addr| addr.ip().to_canonical());
            let ours = ExtendedHandshake { your_ip, ..self.greeting() }.encode();
            say(&mut self.out, key, &mut peer, now, Outgoing::Extended { id: 0, payload: ours });
        }
        let have = self.picker.have();
        if peer.shown.is_some() {
            // It is shown a piece at a time, as one that has nothing and is getting it.
            if hello.fast && !hello.told_nothing {
                say(&mut self.out, key, &mut peer, now, Outgoing::HaveNone);
            }
        } else if hello.fast && have.all() {
            say(&mut self.out, key, &mut peer, now, Outgoing::HaveAll);
        } else if hello.fast && have.none() {
            if !hello.told_nothing {
                say(&mut self.out, key, &mut peer, now, Outgoing::HaveNone);
            }
        } else if !have.none() {
            say(&mut self.out, key, &mut peer, now, Outgoing::Bitfield(have.to_wire()));
        }
        if let Some(port) = self.config.dht_port.filter(|_| hello.dht) {
            say(&mut self.out, key, &mut peer, now, Outgoing::Port(port));
        }
        self.peers.insert(key, peer);
        self.show(key, now);
    }

    /// Whether peers are told that we want nothing of anybody: with everything here,
    /// but not by one that shows what is here a piece at a time, which would give it
    /// away.
    fn wants_nothing(&self) -> bool {
        self.picker.is_finished() && !self.showing
    }

    /// Whether peers are shown what is here a piece at a time ([`Config::super_seed`]).
    pub fn shows_piecewise(&self) -> bool {
        self.showing
    }

    /// Peers are shown what is here a piece at a time no more: each is told of all
    /// the rest at once, and is from now a peer of one that has everything. One
    /// with more to hear of than is said piece by piece is let go to be met anew
    /// ([`Why::ToBeMetAnew`]): a word for every piece of a large torrent, to every
    /// peer, is more than is to be said at once.
    pub fn show_everything(&mut self, now: Time) {
        if !std::mem::take(&mut self.showing) {
            return;
        }
        let have = self.picker.have();
        let mut anew = Vec::new();
        for (key, peer) in &mut self.peers {
            let Some(shown) = peer.shown.take() else { continue };
            let rest = have.ones().filter(|piece| !shown.all.get(*piece) && !peer.has.get(*piece));
            let rest: Vec<u32> = rest.take(MOST_TOLD_ONE_BY_ONE + 1).collect();
            if rest.len() > MOST_TOLD_ONE_BY_ONE {
                anew.push(*key);
                continue;
            }
            for piece in rest {
                say(&mut self.out, *key, peer, now, Outgoing::Have(piece));
            }
        }
        for key in anew {
            self.close(key, Why::ToBeMetAnew);
        }
        self.tell_whether_we_want(now);
    }

    /// Shows a peer as many pieces as it is shown at once, of those it has not: when
    /// it has come, and whenever it says what it has, which is how it says that one
    /// shown to it has arrived.
    fn show(&mut self, key: PeerKey, now: Time) {
        while self.showing {
            let Some(peer) = self.peers.get_mut(&key) else { return };
            let Peer { shown: Some(shown), has, seed: false, .. } = peer else { return };
            shown.now.retain(|piece| !has.get(*piece));
            if shown.now.len() >= SHOWN_AT_ONCE {
                return;
            }
            let Some(piece) = self.piece_to_show(key) else { return };
            let Some(peer) = self.peers.get_mut(&key) else { return };
            if let Some(shown) = &mut peer.shown {
                shown.now.push(piece);
                shown.all.set(piece, true);
                shown.at = now;
            }
            say(&mut self.out, key, peer, now, Outgoing::Have(piece));
        }
    }

    /// The piece to show a peer next: one it has not and was not shown, that the
    /// fewest peers have, and of those one that the fewest are being shown; and of
    /// those any, so that two peers that came together are not shown the same. Of
    /// so many such pieces, from anywhere in the torrent on, and not of all of them.
    fn piece_to_show(&mut self, key: PeerKey) -> Option<u32> {
        let pieces = self.layout.piece_count();
        let from = (self.roll() % u64::from(pieces.max(1))) as u32;
        let peer = self.peers.get(&key)?;
        let shown = peer.shown.as_ref()?;
        let mut being_shown: BTreeMap<u32, u32> = BTreeMap::new();
        for piece in self.peers.values().filter_map(|peer| peer.shown.as_ref()).flat_map(|shown| &shown.now) {
            *being_shown.entry(*piece).or_default() += 1;
        }
        let have = self.picker.have();
        (0..pieces)
            .map(|at| (from + at) % pieces)
            .filter(|piece| have.get(*piece) && !peer.has.get(*piece) && !shown.all.get(*piece))
            .take(LOOKED_AT_TO_SHOW)
            .min_by_key(|piece| (self.picker.availability(*piece), being_shown.get(piece).copied().unwrap_or(0)))
    }

    /// A peer is gone: its connection closed, of itself or by the driver.
    pub fn peer_closed(&mut self, key: PeerKey, now: Time) {
        if self.forget(key) {
            self.fill_all(now);
        }
    }

    /// A peer said something. For a block, the answer says whether to keep its bytes.
    pub fn message(&mut self, key: PeerKey, message: &Message<'_>, now: Time) -> Verdict {
        let pieces = self.layout.piece_count();
        let Some(peer) = self.peers.get_mut(&key) else { return Verdict::Done };
        peer.heard = now;
        match *message {
            Message::KeepAlive | Message::SuggestPiece(_) | Message::Unknown { .. } => {}
            Message::Port(port) => {
                // Its node is where the peer is, at the port it says; and that is taken
                // as any stranger's word for where to go is.
                let node = peer.from.map(|from| SocketAddr::new(from.ip(), port));
                if let Some(addr) = node.filter(|_| self.config.dht && !peer.told_of_node)
                    && self.config.trust.worth_going(addr, Some(addr.ip()))
                {
                    peer.told_of_node = true;
                    self.out.push_back(Output::Node { addr });
                }
            }
            Message::Hashes { request, hashes } => self.blocks_said(key, &request, Some(hashes), now),
            Message::HashReject(request) => self.blocks_said(key, &request, None, now),
            Message::Choke => {
                peer.choking_us = true;
                // With the fast extension a peer answers every request, by a block or by
                // a refusal, and choking is no answer. Without it, choking is the refusal.
                if !peer.fast {
                    peer.pace.dropped(peer.owed.len() as u32);
                    // The first asked last: it is the likeliest to be on its way, and the
                    // last to be forgotten.
                    while let Some(block) = peer.owed.pop_back() {
                        self.picker.gave_up(block, key);
                        peer.took_back(block);
                    }
                    self.fill_all(now);
                }
            }
            Message::Unchoke => {
                peer.choking_us = false;
                self.fill(key, now);
            }
            Message::Interested => {
                peer.interested_in_us = true;
                self.unchoke_if_room(key, now);
            }
            Message::NotInterested => {
                peer.interested_in_us = false;
                // A turn is for one who wants something: kept by one who does not, and
                // counted as free, it would be a turn more than there are each time a
                // peer changed its mind.
                if !peer.choked_by_us {
                    Torrent::choke(&mut self.out, key, peer, now);
                    self.next_choke = None;
                }
            }
            Message::Have(piece) => {
                if piece >= pieces {
                    return self.broke(key, Rule::NoSuchPiece);
                }
                peer.announced = true;
                if !peer.seed && peer.has.set(piece, true) {
                    self.picker.peer_has(piece);
                    if peer.has.all() {
                        self.picker.peer_left(&peer.has);
                        self.picker.seed_joined();
                        peer.seed = true;
                    }
                    self.heard_what_it_has(key, now);
                    self.show(key, now);
                }
            }
            Message::Bitfield(bits) => {
                if peer.announced {
                    return self.broke(key, Rule::BitfieldLate);
                }
                let Ok(has) = Bitfield::from_wire(bits, pieces) else {
                    return self.broke(key, Rule::BitfieldLength);
                };
                peer.announced = true;
                if has.all() {
                    self.picker.seed_joined();
                    peer.seed = true;
                } else {
                    self.picker.peer_joined(&has);
                }
                peer.has = has;
                self.heard_what_it_has(key, now);
                self.show(key, now);
            }
            Message::HaveAll => {
                if peer.announced {
                    return self.broke(key, Rule::BitfieldLate);
                }
                peer.announced = true;
                peer.has = Bitfield::full(pieces);
                peer.seed = true;
                self.picker.seed_joined();
                self.heard_what_it_has(key, now);
            }
            Message::HaveNone => {
                if peer.announced {
                    return self.broke(key, Rule::BitfieldLate);
                }
                peer.announced = true;
            }
            Message::Request(request) => self.asked_of_us(key, request, now),
            Message::Cancel(request) => {
                if let Some(at) = peer.their_requests.iter().position(|waiting| *waiting == request) {
                    peer.their_requests.remove(at);
                    if peer.fast {
                        say(&mut self.out, key, peer, now, Outgoing::Reject(request));
                    }
                }
            }
            Message::Piece { piece, begin, data } => return self.block_came(key, piece, begin, data.len(), now),
            Message::RejectRequest(request) => {
                let block = Block { piece: request.piece, index: request.begin / BLOCK };
                if let Some(at) = peer.owed.iter().position(|owed| *owed == block) {
                    peer.owed.remove(at);
                    peer.pace.dropped(1);
                    peer.refused = true;
                    self.picker.gave_up(block, key);
                }
            }
            Message::AllowedFast(piece) => {
                if piece < pieces && peer.may_ask_choked.len() < MOST_ALLOWED_FAST {
                    peer.may_ask_choked.insert(piece);
                    self.fill(key, now);
                }
            }
            Message::Extended { id: 0, payload } => {
                if let Ok(theirs) = ExtendedHandshake::decode(payload) {
                    if let Some(limit) = theirs.request_queue {
                        peer.pace.set_their_limit(limit);
                    }
                    peer.upload_only = theirs.upload_only;
                    // A later handshake may name only what has changed.
                    if let Some(client) = theirs.client.as_ref().filter(|client| !client.trim().is_empty()) {
                        peer.client = Some(client.clone());
                    }
                    if let Some(change) = theirs.said_of(UT_METADATA) {
                        peer.metadata_id = change;
                    }
                    if let Some(change) = theirs.said_of(LT_UPLOAD_ONLY) {
                        peer.upload_only_id = change;
                    }
                    peer.greeted = true;
                    // Each time it says so: what is not heard again is forgotten.
                    if let Some(ip) = theirs.your_ip.map(|ip| ip.to_canonical()) {
                        self.out.push_back(Output::SeenAt { from: key, ip });
                    }
                    if !peer.dialed
                        && let (Some(from), Some(port)) = (peer.from, theirs.listen_port.filter(|port| *port != 0))
                    {
                        peer.addr = Some(SocketAddr::new(from.ip(), port));
                    }
                    if self.config.exchange
                        && let Some(change) = theirs.said_of(UT_PEX)
                    {
                        peer.told.knows(change, now);
                    }
                    if self.config.holepunch
                        && let Some(change) = theirs.said_of(UT_HOLEPUNCH)
                    {
                        peer.holepunch_id = change;
                    }
                }
            }
            Message::Extended { id: UPLOAD_ONLY_ID, payload } => {
                // It wants nothing of anybody now, or does again: a byte, nought or not.
                if let [wants_nothing] = payload {
                    peer.upload_only = *wants_nothing != 0;
                }
            }
            Message::Extended { id: metadata::OUR_ID, payload } => {
                // A piece of the description, to one that asks. Each piece twice over and
                // no more: a request is a few bytes and its answer is sixteen thousand.
                if let (Some(info), Some(id), Ok(MetadataMessage::Request { piece })) =
                    (&self.config.description, peer.metadata_id, MetadataMessage::decode(payload))
                {
                    let most = 2 * (info.len() as u64).div_ceil(u64::from(metadata::PIECE)) + 2;
                    let answer = if u64::from(peer.described) < most {
                        peer.described += 1;
                        metadata::serve(info, piece, id)
                    } else {
                        Outgoing::Extended { id, payload: MetadataMessage::Reject { piece }.encode() }
                    };
                    say(&mut self.out, key, peer, now, answer);
                }
            }
            Message::Extended { id: exchange::OUR_ID, payload } if self.config.exchange => {
                let (told, parted) =
                    peer.told.heard_with(payload, peer.from.map(|from| from.ip()), self.config.trust, now);
                // One that knows how peers are brought together, and says another
                // does, is who to ask if that other cannot be reached: until it says
                // it is with that one no more.
                if self.config.holepunch && peer.holepunch_id.is_some() {
                    for addr in parted {
                        self.punch.parted(addr, key);
                    }
                    for (addr, _) in told.iter().filter(|(_, flags)| flags.supports_holepunch()) {
                        self.punch.heard_of(*addr, key);
                    }
                }
                // One that wants nothing more has no use for one said to want nothing
                // either: they would meet to part. It is the word of a stranger, and
                // all it costs to be lied to is that we wait for that one to come to us.
                let idle = self.picker.is_finished();
                let addrs: Vec<SocketAddr> =
                    told.into_iter().filter(|(_, flags)| !(idle && flags.seed())).map(|(addr, _)| addr).collect();
                if !addrs.is_empty() {
                    self.out.push_back(Output::Peers { from: key, addrs });
                }
            }
            Message::Extended { id: punch::OUR_ID, payload } if self.config.holepunch => {
                let from = peer.from.map(|from| from.ip());
                match HolepunchMessage::decode(payload) {
                    Ok(HolepunchMessage::Rendezvous(target)) => {
                        if peer.asked_of_us.may(now) {
                            self.bring_together(key, target, now);
                        }
                    }
                    // Where a peer says to go is taken as anything it says of where
                    // peers are; where it was not asked for, a few times a minute.
                    Ok(HolepunchMessage::Connect(addr)) => {
                        let asked = self.punch.told(addr, key, now);
                        let there = self.peers.values().any(|peer| peer.addr == Some(addr) || peer.from == Some(addr));
                        if self.config.trust.worth_going(addr, from)
                            && !there
                            && (asked || self.peers.get_mut(&key).is_some_and(|peer| peer.sent_us.may(now)))
                        {
                            self.out.push_back(Output::Punch { addr });
                        }
                    }
                    Ok(HolepunchMessage::Error { addr, .. }) => {
                        if self.punch.refused(addr, key, now) {
                            self.ask_for(addr, now);
                        }
                    }
                    Err(_) => {}
                }
            }
            Message::Extended { .. } => {}
            // A request has to be answered, with what was asked for or with a no. No
            // oftener than so many a second with hashes: they are as much as a block and
            // are asked for by forty bytes, by one who need not be let ask for blocks.
            Message::HashRequest(request) => {
                if now.since(peer.hashes_given.0) >= Duration::from_secs(1) {
                    peer.hashes_given = (now, 0);
                }
                let looked_for = peer.hashes_given.1 < HASHES_A_SECOND;
                peer.hashes_given.1 += u32::from(looked_for);
                match looked_for {
                    true => self.hashes_asked(key, request, now),
                    false => say(&mut self.out, key, peer, now, Outgoing::HashReject(request)),
                }
            }
        }
        Verdict::Done
    }

    /// The driver sent a block it was told to ([`Output::Upload`]).
    pub fn sent(&mut self, key: PeerKey, request: BlockRequest, now: Time) {
        let Some(peer) = self.peers.get_mut(&key) else { return };
        peer.uploading = peer.uploading.saturating_sub(1);
        peer.uploaded_since_tick += u64::from(request.length);
        peer.uploaded += u64::from(request.length);
        peer.said = now;
        self.uploaded += u64::from(request.length);
        self.pump(key);
    }

    /// A piece the driver was told to hash ([`Output::Check`]) has been.
    pub fn checked(&mut self, piece: u32, result: Checked, now: Time) {
        if !self.checking.remove(&piece) {
            return;
        }
        // Wrong, and it is known what each block of it hashes to: a peer is asked what
        // they are to hash to, where there is one to ask, and the piece is kept until
        // it says.
        let result = match result {
            Checked::BadOf(ours) => match self.doubt(piece, ours, now) {
                true => return,
                false => Checked::Bad,
            },
            result => result,
        };
        self.judged(piece, result, now);
    }

    /// A piece found wrong is kept, and a peer asked what its blocks are to hash to:
    /// of a v2 torrent, whose pieces' hashes prove those. False, and nothing kept,
    /// where it all came from one peer, which sent what is wrong whichever block it
    /// is; where as many are kept so as may be; and where there is nobody to ask.
    fn doubt(&mut self, piece: u32, ours: Vec<Sha256Digest>, now: Time) -> bool {
        let Some((request, sum)) = self.hashes.as_ref().and_then(|hashes| hashes.of_blocks(piece)) else {
            return false;
        };
        let senders = self.picker.senders(piece);
        let from: BTreeSet<PeerKey> = senders.iter().flatten().copied().collect();
        // As many as are kept: but for this one, where it is one that was being mended.
        let kept = self.doubts.len() + self.mending.iter().filter(|mending| **mending != piece).count();
        if from.len() < 2 || ours.len() != senders.len() || kept >= DOUBTED_AT_ONCE {
            return false;
        }
        let Some(asked) = self.to_ask_of_blocks(piece, &[]) else { return false };
        self.mending.remove(&piece);
        self.doubts.insert(piece, Doubt { ours, request, sum, asked, since: now, tried: vec![asked] });
        if let Some(peer) = self.peers.get_mut(&asked) {
            say(&mut self.out, asked, peer, now, Outgoing::HashRequest(request));
        }
        true
    }

    /// Whom to ask what the blocks of a piece are to hash to: one that has it, that
    /// was not asked about it before, and is not being asked about another. One that
    /// sent none of it before one that did, which may be the one that sent what is
    /// wrong: it cannot say anything but the truth and be believed, but it can say
    /// nothing, for as long as it is waited for. Nor a web server, which has the
    /// files and no hashes.
    fn to_ask_of_blocks(&self, piece: u32, tried: &[PeerKey]) -> Option<PeerKey> {
        let senders = self.picker.senders(piece);
        let busy = |key: &PeerKey| self.doubts.values().any(|doubt| doubt.asked == *key);
        let may =
            |(key, peer): &(&PeerKey, &Peer)| peer.has.get(piece) && !peer.server && !tried.contains(key) && !busy(key);
        let sent = |key: PeerKey| senders.contains(&Some(key));
        self.peers.iter().filter(may).map(|(key, _)| *key).min_by_key(|key| (sent(*key), *key))
    }

    /// The next peer is asked about a piece in doubt; or it is in doubt no more, and
    /// wrong is all that is known of it, where enough were asked or nobody is left.
    fn ask_another_of_blocks(&mut self, piece: u32, now: Time) {
        let Some(doubt) = self.doubts.get(&piece) else { return };
        let next = match doubt.tried.len() < BLOCKS_ASKED_OF {
            true => self.to_ask_of_blocks(piece, &doubt.tried),
            false => None,
        };
        match (next, self.doubts.get_mut(&piece)) {
            (Some(next), Some(doubt)) => {
                (doubt.asked, doubt.since) = (next, now);
                doubt.tried.push(next);
                let request = doubt.request;
                if let Some(peer) = self.peers.get_mut(&next) {
                    say(&mut self.out, next, peer, now, Outgoing::HashRequest(request));
                }
            }
            _ => {
                self.doubts.remove(&piece);
                self.judged(piece, Checked::Bad, now);
            }
        }
    }

    /// A peer sent hashes, or said no to a request for them: where that is what it was
    /// asked of a piece in doubt, and the hashes come to what the piece is to hash
    /// to, the blocks that hash to something else are the wrong ones, and whoever
    /// sent those lied. Hashes that come to anything else say nothing, as a no does,
    /// and another is asked. What nobody asked for is passed by.
    fn blocks_said(&mut self, key: PeerKey, request: &HashRequest, hashes: Option<&[u8]>, now: Time) {
        let asked = |doubt: &Doubt| doubt.asked == key && doubt.request == *request;
        let Some((piece, doubt)) = self.doubts.iter().find(|(_, doubt)| asked(doubt)) else { return };
        let piece = *piece;
        // As many as were asked for; or no more than the piece has blocks, from one
        // that sends none for what is past the end of a file.
        let right = hashes.and_then(|hashes| {
            let (hashes, rest) = hashes.as_chunks::<32>();
            let hashes: Vec<Sha256Digest> = hashes.iter().map(|hash| Sha256Digest(*hash)).collect();
            let all = rest.is_empty() && hashes.len() >= doubt.ours.len();
            (all && merkle::verify_piece(&hashes, request.length, &doubt.sum)).then_some(hashes)
        });
        let Some(right) = right else { return self.ask_another_of_blocks(piece, now) };
        let Some(doubt) = self.doubts.remove(&piece) else { return };
        let wrong: Vec<u32> = (0..)
            .zip(doubt.ours.iter().zip(&right))
            .filter(|(_, (is, ought))| is != ought)
            .map(|(block, _)| block)
            .collect();
        self.judged(piece, Checked::BadBlocks(wrong), now);
    }

    /// What is done with a piece by what it was found to be.
    fn judged(&mut self, piece: u32, result: Checked, now: Time) {
        // Whether the blocks said to be wrong are blocks that are here at all.
        let somewhere = matches!(&result, Checked::BadBlocks(blocks) if {
            let senders = self.picker.senders(piece);
            blocks.iter().any(|block| senders.get(*block as usize).is_some_and(Option::is_some))
        });
        match result {
            Checked::Good { differed } => {
                self.picker.piece_passed(piece);
                self.mending.remove(&piece);
                self.out.push_back(Output::Save { piece });
                // What is different now from when the piece was wrong is what was wrong.
                if let Some(senders) = self.suspects.remove(&piece) {
                    let liars: BTreeSet<PeerKey> =
                        differed.iter().filter_map(|block| senders.get(*block as usize).copied().flatten()).collect();
                    for liar in liars {
                        self.close(liar, Why::Lied);
                    }
                }
                for (key, peer) in &mut self.peers {
                    say(&mut self.out, *key, peer, now, Outgoing::Have(piece));
                }
                if self.picker.is_finished() && !self.said_finished {
                    self.said_finished = true;
                    self.out.push_back(Output::Finished);
                    // By what they are told we have, peers cannot tell that it is all
                    // we want when it is not all there is: they are told.
                    self.tell_whether_we_want(now);
                    self.part_ways();
                }
            }
            Checked::BadBlocks(blocks) if somewhere => {
                let mut liars = BTreeSet::new();
                for index in &blocks {
                    let block = Block { piece, index: *index };
                    if let Some(liar) = self.picker.block_failed(block) {
                        self.wasted += u64::from(self.layout.block_len(block));
                        liars.insert(liar);
                    }
                }
                self.mending.insert(piece);
                self.let_go(Output::DiscardBlocks { piece, blocks });
                for liar in liars {
                    self.close(liar, Why::Lied);
                }
            }
            // Wrong, and nothing said of where that makes sense: wrong is all that is known.
            Checked::Bad | Checked::BadBlocks(_) | Checked::BadOf(_) => {
                let senders = self.picker.senders(piece);
                let from = self.picker.piece_failed(piece);
                self.wasted += u64::from(self.layout.piece_len(piece));
                self.mending.remove(&piece);
                self.let_go(Output::Discard { piece, remember: from.len() > 1 });
                match from[..] {
                    // It all came from one peer, and it is wrong.
                    [only] => self.close(only, Why::Lied),
                    _ => {
                        self.suspects.insert(piece, senders);
                    }
                }
            }
        }
        self.fill_all(now);
    }

    /// Whoever drives this is reading no blocks from anybody, by no doing of the
    /// peers: its disk is behind with what came, and what comes waits unread, with
    /// whatever each peer said after. To be said before each [`Torrent::tick`] for as
    /// long as that is so, and once more when it is over. Nobody that owes a block
    /// is gone for a silence that was ours, nor late with a block that waited to be
    /// read: each is waited for as from now. One that owes none has sent none to
    /// wait behind, and is read from as ever: its silence is its own.
    pub fn not_read(&mut self, now: Time) {
        for peer in self.peers.values_mut().filter(|peer| !peer.owed.is_empty()) {
            peer.heard = peer.heard.max(now);
            peer.pace.not_read(now);
        }
        // Nor has one of them said nothing that was asked what the blocks of a piece
        // hash to: what it said waits behind the block.
        let owes = |key: &PeerKey| self.peers.get(key).is_some_and(|peer| !peer.owed.is_empty());
        for doubt in self.doubts.values_mut().filter(|doubt| owes(&doubt.asked)) {
            doubt.since = doubt.since.max(now);
        }
    }

    /// Time has passed. To be called about once a second.
    pub fn tick(&mut self, now: Time) {
        // Of those that were waited for when what is wanted changed: by now they have
        // come, or will not.
        self.let_go_of_stranded();
        let passed =
            self.last_tick.replace(now).map(|last| now.since(last).as_secs_f64()).filter(|passed| *passed > 0.0);
        let mut dead = Vec::new();
        for (key, peer) in &mut self.peers {
            peer.pace.tick(now);
            if let Some(passed) = passed {
                let measured = peer.uploaded_since_tick as f64 / passed;
                peer.up_rate = if peer.up_rate == 0.0 { measured } else { 0.7 * peer.up_rate + 0.3 * measured };
            }
            peer.uploaded_since_tick = 0;
            peer.refused = false;
            // One that owes a block may have sent it, and whatever it said after, to
            // wait unread for as long as a limit keeps it: it is not gone for that.
            let kept = if peer.owed.is_empty() { Duration::ZERO } else { self.kept_waiting };
            if now.since(peer.heard) >= self.config.dead_after.max(kept) {
                dead.push(*key);
                continue;
            }
            // A peer that has stopped answering keeps one block, by which it is seen to
            // come back, and the rest go to whoever will send them. After as long again
            // it keeps none.
            let silence = peer.pace.gives_up_after();
            if let Some(waited) = peer.pace.waited(now).filter(|waited| *waited > silence) {
                let keep = usize::from(waited <= silence * 2);
                let mut dropped = 0;
                while peer.owed.len() > keep
                    && let Some(block) = peer.owed.pop_back()
                {
                    dropped += 1;
                    self.picker.gave_up(block, *key);
                    peer.took_back(block);
                    let length = self.layout.block_len(block);
                    let request = BlockRequest { piece: block.piece, begin: block.begin(), length };
                    say(&mut self.out, *key, peer, now, Outgoing::Cancel(request));
                }
                peer.pace.dropped(dropped);
            }
            if now.since(peer.said) >= self.config.keep_alive {
                say(&mut self.out, *key, peer, now, Outgoing::KeepAlive);
            }
        }
        for key in dead {
            self.close(key, Why::Silent);
        }
        // One shown a piece at a time that wants none of what it was shown is shown
        // another in place of the one shown longest ago, which it may ask for still.
        if self.showing {
            let waits = |peer: &Peer| {
                let shown = peer.shown.as_ref()?;
                let long = shown.now.len() >= SHOWN_AT_ONCE && now.since(shown.at) >= SHOWN_ANOTHER_AFTER;
                (long && !peer.interested_in_us && !peer.seed).then_some(())
            };
            let waiting: Vec<PeerKey> =
                self.peers.iter().filter(|(_, peer)| waits(peer).is_some()).map(|(key, _)| *key).collect();
            for key in waiting {
                if let Some(shown) = self.peers.get_mut(&key).and_then(|peer| peer.shown.as_mut()) {
                    shown.now.remove(0);
                }
                self.show(key, now);
            }
        }
        // A piece in doubt that is wanted no more is asked about no more: wrong is
        // all there is to know of it.
        let unwanted: Vec<u32> =
            self.doubts.keys().copied().filter(|piece| self.picker.priority(*piece) == SKIP).collect();
        for piece in unwanted {
            self.doubts.remove(&piece);
            self.judged(piece, Checked::Bad, now);
        }
        // Of a piece in doubt, one that was asked and is gone, or has said nothing for
        // as long as it is waited for: another is asked. One that owes a block is
        // waited for as long again as what it said may wait behind the block to be
        // read, where what comes is held to a speed.
        let late = |doubt: &Doubt| match self.peers.get(&doubt.asked) {
            Some(peer) if peer.owed.is_empty() => now.since(doubt.since) >= BLOCKS_SAID_WITHIN,
            Some(_) => now.since(doubt.since) >= BLOCKS_SAID_WITHIN + self.kept_waiting,
            None => true,
        };
        let unanswered: Vec<u32> =
            self.doubts.iter().filter(|(_, doubt)| late(doubt)).map(|(piece, _)| *piece).collect();
        for piece in unanswered {
            self.ask_another_of_blocks(piece, now);
        }
        self.part_ways();
        self.exchange(now);
        let keys: Vec<PeerKey> = self.peers.keys().copied().collect();
        for key in keys {
            self.interest(key, now);
            self.fill(key, now);
        }
        if self.next_choke.is_none_or(|at| now >= at) {
            self.next_choke = Some(now + self.config.choke_every);
            self.review(now);
        }
    }

    /// Tells the peers whose turn it is which peers have come and gone.
    fn exchange(&mut self, now: Time) {
        if !self.config.exchange || !self.peers.values().any(|peer| peer.told.is_due(now)) {
            return;
        }
        let mut there = BTreeMap::new();
        for peer in self.peers.values().filter(|peer| peer.greeted) {
            if let Some(addr) = peer.addr {
                let seed = if peer.seed || peer.upload_only { PexFlags::SEED } else { 0 };
                let reachable = if peer.dialed { PexFlags::REACHABLE } else { 0 };
                let utp = if peer.utp { PexFlags::SUPPORTS_UTP } else { 0 };
                let holepunch = if peer.holepunch_id.is_some() { PexFlags::SUPPORTS_HOLEPUNCH } else { 0 };
                there.insert(addr, PexFlags(seed | reachable | utp | holepunch));
            }
        }
        let trust = self.config.trust;
        for (key, peer) in &mut self.peers {
            let (itself, at) = (peer.addr, peer.from.map(|from| from.ip()));
            let for_it = |addr: &SocketAddr| Some(*addr) != itself && trust.worth_telling(*addr, at);
            if peer.told.is_due(now)
                && let Some((id, payload)) = peer.told.tell(&there, for_it, now)
            {
                say(&mut self.out, *key, peer, now, Outgoing::Extended { id, payload });
            }
        }
    }

    // ---- Peers behind routers ----

    /// A peer that was heard of could not be reached. If a peer that told of it is
    /// here, and both know how, that one is asked to bring us together (`punch`):
    /// what comes of it is [`Output::Punch`].
    pub fn unreachable(&mut self, addr: SocketAddr, now: Time) {
        if self.config.holepunch {
            self.ask_for(addr, now);
        }
    }

    fn ask_for(&mut self, addr: SocketAddr, now: Time) {
        let peers = &self.peers;
        let there = |key| peers.get(&key).is_some_and(|peer| peer.holepunch_id.is_some());
        if let Some(middle) = self.punch.unreachable(addr, now, there)
            && let Some(peer) = self.peers.get_mut(&middle)
            && let Some(id) = peer.holepunch_id
        {
            let payload = HolepunchMessage::Rendezvous(addr).encode();
            say(&mut self.out, middle, peer, now, Outgoing::Extended { id, payload });
        }
    }

    /// A peer asks to be brought together with the peer at `target`. If that one is
    /// here and both know how, each is told to go to the other now; if not, the one
    /// that asked is told why not.
    fn bring_together(&mut self, asking: PeerKey, target: SocketAddr, now: Time) {
        // Where a peer can be gone to over uTP: where it came from, if it came so,
        // whatever port it says it listens on, which is for those that go over TCP;
        // and else where it is known to listen.
        let reached = |peer: &Peer| if !peer.dialed && peer.utp { peer.from } else { peer.addr };
        let Some(asker) = self.peers.get(&asking) else { return };
        let Some(asker_id) = asker.holepunch_id else { return };
        let (asker_at, asker_from) = (reached(asker), asker.from.map(|from| from.ip()));
        let trust = self.config.trust;
        let found = self
            .peers
            .iter()
            .find(|(key, peer)| **key != asking && (peer.addr == Some(target) || peer.from == Some(target)));
        let outcome = if target.port() == 0 || target.ip().is_unspecified() {
            Err(HolepunchMessage::NO_SUCH_PEER)
        } else if asker.addr == Some(target) || asker.from == Some(target) {
            Err(HolepunchMessage::NO_SELF)
        } else {
            match found {
                None => Err(HolepunchMessage::NOT_CONNECTED),
                Some((key, other)) => {
                    // Neither is told of what is on a network the other is not on: and
                    // one that may not be told of is not here, whatever else is so of
                    // it, for whoever asks.
                    let shown = reached(other).filter(|other_at| trust.worth_telling(*other_at, asker_from));
                    match (shown, other.holepunch_id, asker_at) {
                        (None, ..) => Err(HolepunchMessage::NOT_CONNECTED),
                        (Some(_), None, _) => Err(HolepunchMessage::NO_SUPPORT),
                        (Some(other_at), Some(id), Some(asker_at))
                            if trust.worth_telling(asker_at, other.from.map(|from| from.ip())) =>
                        {
                            Ok((*key, id, other_at, asker_at))
                        }
                        (Some(_), Some(_), _) => Err(HolepunchMessage::NOT_CONNECTED),
                    }
                }
            }
        };
        let to_asker = match outcome {
            Ok((other, id, other_at, asker_at)) => {
                if let Some(peer) = self.peers.get_mut(&other) {
                    let payload = HolepunchMessage::Connect(asker_at).encode();
                    say(&mut self.out, other, peer, now, Outgoing::Extended { id, payload });
                }
                HolepunchMessage::Connect(other_at)
            }
            Err(code) => HolepunchMessage::Error { addr: target, code },
        };
        if let Some(peer) = self.peers.get_mut(&asking) {
            say(&mut self.out, asking, peer, now, Outgoing::Extended { id: asker_id, payload: to_asker.encode() });
        }
    }

    // ---- Peers going ----

    /// Forgets a peer: what it owed can be asked of others, and what only it had is rarer.
    fn forget(&mut self, key: PeerKey) -> bool {
        let Some(peer) = self.peers.remove(&key) else { return false };
        self.punch.gone(key);
        if let Some(hashes) = &mut self.hashes {
            hashes.growing.values_mut().for_each(|waiting| waiting.retain(|(asked, _)| *asked != key));
        }
        for block in &peer.owed {
            self.picker.gave_up(*block, key);
        }
        if peer.seed {
            self.picker.seed_left();
        } else {
            self.picker.peer_left(&peer.has);
        }
        if self.optimistic == Some(key) {
            self.optimistic = None;
        }
        if !peer.choked_by_us {
            // Its turn is free: somebody gets it at the next tick.
            self.next_choke = None;
        }
        true
    }

    fn close(&mut self, key: PeerKey, why: Why) {
        if self.forget(key) {
            self.out.push_back(Output::Close { peer: key, why });
        } else if why == Why::Lied {
            self.out.push_back(Output::Lied { peer: key });
        }
    }

    fn broke(&mut self, key: PeerKey, rule: Rule) -> Verdict {
        self.close(key, Why::Broke(rule));
        Verdict::Done
    }

    /// With everything here, a peer that wants nothing either is a connection for nothing.
    fn part_ways(&mut self) {
        if !self.picker.is_finished() {
            return;
        }
        let idle: Vec<PeerKey> =
            self.peers.iter().filter(|(_, peer)| peer.seed || peer.upload_only).map(|(key, _)| *key).collect();
        for key in idle {
            self.close(key, Why::NothingToTrade);
        }
    }

    // ---- Asking ----

    /// A peer said what it has, or more of it.
    fn heard_what_it_has(&mut self, key: PeerKey, now: Time) {
        if self.picker.is_finished() && self.peers.get(&key).is_some_and(|peer| peer.seed) {
            return self.close(key, Why::NothingToTrade);
        }
        self.interest(key, now);
        self.fill(key, now);
    }

    /// Tells a peer whether it has anything we want, if that has changed.
    fn interest(&mut self, key: PeerKey, now: Time) {
        let Some(peer) = self.peers.get_mut(&key) else { return };
        let interesting = if peer.seed { !self.picker.is_finished() } else { self.picker.is_interesting(&peer.has) };
        if interesting != peer.interesting {
            peer.interesting = interesting;
            let message = if interesting { Outgoing::Interested } else { Outgoing::NotInterested };
            say(&mut self.out, key, peer, now, message);
        }
    }

    fn fill_all(&mut self, now: Time) {
        let keys: Vec<PeerKey> = self.peers.keys().copied().collect();
        for key in keys {
            self.fill(key, now);
        }
    }

    /// Whether a peer may be asked for blocks of a piece. It may not if it had a part in
    /// that piece when it was found wrong and somebody else can give the piece: who had no
    /// part in it then is who fetches it now. If nobody of those can, one of them that had
    /// a part fetches it alone, and then right or wrong there is no doubt whose doing it was.
    ///
    /// Who can give it is who has it and can be asked now, or was asked and may yet send
    /// it. A peer that has it and chokes us, or has stopped answering, keeps nobody waiting.
    fn may_fetch(&self, key: PeerKey, piece: u32, now: Time) -> bool {
        let Some(senders) = self.suspects.get(&piece) else { return true };
        let suspect = |peer: &PeerKey| senders.contains(&Some(*peer));
        if !suspect(&key) {
            return true;
        }
        let gives = |peer: &Peer| {
            let lets_us = !peer.choking_us || peer.may_ask_choked.contains(&piece);
            peer.owed.iter().any(|owed| owed.piece == piece) || (lets_us && !peer.pace.silent(now))
        };
        let having = || self.peers.iter().filter(|(_, peer)| peer.has.get(piece));
        if having().any(|(other, peer)| !suspect(other) && gives(peer)) {
            return false;
        }
        // The first of them that can give it; failing that, the first.
        let alone = having().find(|(other, peer)| suspect(other) && gives(peer)).or_else(|| having().next());
        alone.is_some_and(|(alone, _)| *alone == key)
    }

    /// Before a block of a piece that was found wrong is taken: the piece is to be all
    /// from peers that had no part in it, or all from one that had. What is here of it
    /// from anybody else is let go, or a peer that lied could send a block, go quiet, and
    /// have the piece found wrong again with somebody else's name beside its own.
    fn alone_in(&mut self, key: PeerKey, piece: u32) {
        let Some(suspects) = self.suspects.get(&piece) else { return };
        // All of it is here, and it is being hashed or asked about as it is.
        if self.checking.contains(&piece) || self.doubts.contains_key(&piece) {
            return;
        }
        let suspect = |peer: PeerKey| suspects.contains(&Some(peer));
        let alone = suspect(key);
        let goes = |from: PeerKey| from != key && (alone || suspect(from));
        let senders = self.picker.senders(piece);
        let blocks: Vec<u32> =
            (0u32..).zip(&senders).filter(|(_, from)| from.is_some_and(goes)).map(|(index, _)| index).collect();
        if blocks.is_empty() {
            return;
        }
        for index in &blocks {
            let block = Block { piece, index: *index };
            if self.picker.block_failed(block).is_some() {
                self.wasted += u64::from(self.layout.block_len(block));
            }
        }
        self.let_go(Output::DiscardBlocks { piece, blocks });
    }

    /// The pieces a peer may be asked for now, if that is not simply the pieces it has.
    fn narrowed(&self, key: PeerKey, peer: &Peer, now: Time) -> Option<Bitfield> {
        let mut narrowed = None;
        if peer.choking_us {
            let mut only = Bitfield::new(peer.has.len());
            for piece in peer.may_ask_choked.iter().filter(|piece| peer.has.get(**piece)) {
                only.set(*piece, true);
            }
            narrowed = Some(only);
        }
        for piece in self.kept_from(key, peer, now) {
            narrowed.get_or_insert_with(|| peer.has.clone()).set(piece, false);
        }
        narrowed
    }

    /// The pieces a peer has and may not be asked for ([`Torrent::may_fetch`]).
    fn kept_from<'a>(&'a self, key: PeerKey, peer: &'a Peer, now: Time) -> impl Iterator<Item = u32> + 'a {
        self.suspects.keys().copied().filter(move |piece| peer.has.get(*piece) && !self.may_fetch(key, *piece, now))
    }

    /// Asks a peer for as much as it has room for.
    fn fill(&mut self, key: PeerKey, now: Time) {
        let Some(peer) = self.peers.get(&key) else { return };
        if !peer.interesting || peer.refused || (peer.choking_us && peer.may_ask_choked.is_empty()) {
            return;
        }
        let mut room = peer.pace.room(now) as usize;
        if let Some(most) = self.owing_at_most {
            // What one that has stopped answering owes is not on its way: it takes no
            // room from those that answer, or one such peer could hold all there is.
            let answers = |peer: &&Peer| !peer.pace.silent(now);
            let owing: usize = self.peers.values().filter(answers).map(|peer| peer.owed.len()).sum();
            room = room.min((most as usize).saturating_sub(owing));
        }
        if room == 0 {
            return;
        }
        let narrowed = self.narrowed(key, peer, now);
        let has = narrowed.as_ref().unwrap_or(&peer.has);
        let order = if peer.pace.silent(now) { Order::Commonest } else { self.order };
        let mut picked = std::mem::take(&mut self.scratch);
        picked.clear();
        let mut twice = 0;
        let hedge = Hedge {
            peers: &self.peers,
            layout: &self.layout,
            allowance: &self.allowance,
            downloaded: self.downloaded,
            now,
            asker: key,
            pressing: true,
            urgent: true,
        };
        // What a player is waiting for and somebody is slow with comes before anything
        // new: that and nothing else, or what was waited for before it went elsewhere
        // in its file would be asked twice in place of what it waits for now.
        if self.streaming {
            hedge.ask(&mut self.picker, has, room.min(HEDGES_AT_ONCE), &mut picked, &mut twice);
        }
        self.picker.pick(key, has, room - picked.len(), order, &mut picked);
        let hedge = Hedge { pressing: self.picker.all_asked(), urgent: false, ..hedge };
        // And a peer left with nothing new to give helps with what others are late with;
        // or, once everything has been asked of somebody, with what it would be quicker
        // with. Sooner than that, quicker is not reason enough: what it sends twice it
        // could have sent somebody who has not got it.
        if picked.len() < room {
            hedge.ask(&mut self.picker, has, (room - picked.len()).min(HEDGES_AT_ONCE), &mut picked, &mut twice);
        }
        if let Some(peer) = self.peers.get_mut(&key).filter(|_| !picked.is_empty()) {
            for block in &picked {
                peer.owed.push_back(*block);
                let length = self.layout.block_len(*block);
                let request = BlockRequest { piece: block.piece, begin: block.begin(), length };
                self.out.push_back(Output::Send { peer: key, message: Outgoing::Request(request) });
            }
            peer.pace.asked(now, picked.len() as u32);
            peer.said = now;
            self.allowance.spend(twice);
        }
        self.scratch = picked;
    }

    /// A block came.
    fn block_came(&mut self, key: PeerKey, piece: u32, begin: u32, length: usize, now: Time) -> Verdict {
        let block = Block { piece, index: begin / BLOCK };
        let whole = u32::try_from(length).is_ok_and(|length| length == self.layout.block_len(block));
        if !begin.is_multiple_of(BLOCK) || !whole || length == 0 {
            return self.broke(key, Rule::NotABlock);
        }
        let length = length as u32;
        let allowed = self.may_fetch(key, piece, now);
        let Some(peer) = self.peers.get_mut(&key) else { return Verdict::Done };
        let owed = peer.owed.iter().position(|owed| *owed == block);
        if let Some(at) = owed {
            peer.owed.remove(at);
            peer.pace.arrived(now, length);
        }
        // Only what was asked of this peer is taken from it. A block nobody asked it for
        // would let one peer put a wrong block in any piece it liked, and in pieces of
        // files that are not wanted at all, where a peer that is asked can spoil only
        // what it is asked for.
        let taken_back = peer.taken_back.iter().position(|taken| *taken == block);
        if let Some(at) = taken_back {
            peer.taken_back.remove(at);
        }
        let asked = owed.is_some() || taken_back.is_some();
        // From a peer that is kept away from this piece, asked before it was: not taken,
        // or the piece could never be told from the one that was wrong.
        if !allowed && owed.is_some() {
            self.picker.gave_up(block, key);
        }
        if allowed && asked {
            self.alone_in(key, piece);
        }
        let arrival = (allowed && asked).then(|| self.picker.received(block, key)).filter(|arrival| arrival.fresh);
        let Some(arrival) = arrival else {
            self.wasted += u64::from(length);
            self.fill(key, now);
            return Verdict::Done;
        };
        self.downloaded += u64::from(length);
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.downloaded += u64::from(length);
        }
        for other in arrival.cancel.into_iter().flatten() {
            let Some(peer) = self.peers.get_mut(&other) else { continue };
            if let Some(at) = peer.owed.iter().position(|owed| *owed == block) {
                peer.owed.remove(at);
                peer.pace.dropped(1);
                let request = BlockRequest { piece, begin, length };
                say(&mut self.out, other, peer, now, Outgoing::Cancel(request));
            }
        }
        if arrival.piece_complete && self.checking.insert(piece) {
            self.out.push_back(Output::Check { piece });
        }
        self.fill(key, now);
        for other in arrival.cancel.into_iter().flatten() {
            self.fill(other, now);
        }
        Verdict::Keep(block)
    }

    // ---- Giving ----

    /// A peer asked us for a block.
    fn asked_of_us(&mut self, key: PeerKey, request: BlockRequest, now: Time) {
        let Some(peer) = self.peers.get_mut(&key) else { return };
        // One that is shown what is here a piece at a time is given what it was shown.
        let can = !peer.choked_by_us
            && peer.shown.as_ref().is_none_or(|shown| shown.all.get(request.piece))
            && request.length <= BLOCK
            && self.layout.holds(request.piece, request.begin, request.length)
            && self.picker.have().get(request.piece)
            && peer.their_requests.len() < self.config.request_queue as usize
            && !peer.their_requests.contains(&request);
        if can {
            peer.their_requests.push_back(request);
            self.pump(key);
        } else if peer.fast {
            say(&mut self.out, key, peer, now, Outgoing::Reject(request));
        }
    }

    /// Hands the driver a peer's next requests, as many as it is given at a time.
    fn pump(&mut self, key: PeerKey) {
        let Some(peer) = self.peers.get_mut(&key) else { return };
        while peer.uploading < self.config.uploads_at_once
            && let Some(request) = peer.their_requests.pop_front()
        {
            peer.uploading += 1;
            self.out.push_back(Output::Upload { peer: key, request });
        }
    }

    fn choke(out: &mut VecDeque<Output>, key: PeerKey, peer: &mut Peer, now: Time) {
        peer.choked_by_us = true;
        say(out, key, peer, now, Outgoing::Choke);
        // What it asked for and has not been sent, it will not be: with the fast
        // extension each has to be told so.
        while let Some(request) = peer.their_requests.pop_front() {
            if peer.fast {
                say(out, key, peer, now, Outgoing::Reject(request));
            }
        }
    }

    /// How many peers want something of us that we could give: as many turns to be
    /// uploaded to as it has a use for.
    pub fn wanting_of_us(&self) -> usize {
        self.peers.values().filter(|peer| peer.interested_in_us && !peer.seed).count()
    }

    /// So many peers are uploaded to at once from now on ([`Config::upload_slots`]),
    /// which whoever has several torrents and turns for them all together says to
    /// each as it goes. Who is uploaded to is looked at anew at once: one too many
    /// is not kept until the next round, nor a turn that came free left empty.
    pub fn set_upload_slots(&mut self, slots: usize, now: Time) {
        if std::mem::replace(&mut self.config.upload_slots, slots) != slots {
            self.review(now);
        }
    }

    /// A peer that has just said it is interested is not kept waiting for the next round
    /// if there is a turn free.
    fn unchoke_if_room(&mut self, key: PeerKey, now: Time) {
        let taken = self.peers.values().filter(|peer| !peer.choked_by_us).count();
        let Some(peer) = self.peers.get_mut(&key) else { return };
        if taken < self.config.upload_slots && peer.choked_by_us && !peer.seed {
            peer.choked_by_us = false;
            say(&mut self.out, key, peer, now, Outgoing::Unchoke);
        }
    }

    /// Decides anew who is uploaded to: of the peers that want something, those we get
    /// the most from (or, with nothing left to get, those that take the most), and one
    /// more by chance, a new peer three times as likely as an old one.
    fn review(&mut self, now: Time) {
        let seeding = self.picker.is_finished();
        let slots = self.config.upload_slots;
        struct Wanting {
            key: PeerKey,
            rate: f64,
            unchoked: bool,
            new: bool,
        }
        let mut wanting: Vec<Wanting> = self
            .peers
            .iter()
            .filter(|(_, peer)| peer.interested_in_us && !peer.seed)
            .map(|(key, peer)| Wanting {
                key: *key,
                rate: if seeding { peer.up_rate } else { peer.pace.rate() },
                unchoked: !peer.choked_by_us,
                new: now.since(peer.connected) < NEW,
            })
            .collect();
        // Of two as good, the one that has its turn already keeps it.
        wanting.sort_by(|a, b| b.rate.total_cmp(&a.rate).then(b.unchoked.cmp(&a.unchoked)).then(a.key.cmp(&b.key)));
        let mut chosen: BTreeSet<PeerKey> = BTreeSet::new();
        if wanting.len() <= slots {
            chosen.extend(wanting.iter().map(|peer| peer.key));
            self.optimistic = None;
        } else if slots > 0 {
            let (best, rest) = wanting.split_at(slots - 1);
            chosen.extend(best.iter().map(|peer| peer.key));
            let kept = self
                .optimistic
                .filter(|lucky| now < self.optimistic_until && rest.iter().any(|peer| peer.key == *lucky));
            let lucky = kept.or_else(|| {
                self.optimistic_until = now + self.config.optimistic_every;
                let weight = |peer: &Wanting| if peer.new { 3 } else { 1 };
                let mut roll = self.roll() % rest.iter().map(weight).sum::<u64>().max(1);
                rest.iter()
                    .find(|peer| roll.checked_sub(weight(peer)).map(|left| roll = left).is_none())
                    .map(|peer| peer.key)
            });
            chosen.extend(lucky);
            self.optimistic = lucky;
        }
        for (key, peer) in &mut self.peers {
            let chosen = chosen.contains(key);
            if chosen && peer.choked_by_us {
                peer.choked_by_us = false;
                say(&mut self.out, *key, peer, now, Outgoing::Unchoke);
            } else if !chosen && !peer.choked_by_us {
                Torrent::choke(&mut self.out, *key, peer, now);
            }
        }
    }

    fn roll(&mut self) -> u64 {
        self.chance ^= self.chance << 13;
        self.chance ^= self.chance >> 7;
        self.chance ^= self.chance << 17;
        self.chance.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// What it takes to say whether a block one peer owes is worth asking of another.
struct Hedge<'a> {
    peers: &'a BTreeMap<PeerKey, Peer>,
    layout: &'a Layout,
    allowance: &'a Allowance,
    downloaded: u64,
    now: Time,
    asker: PeerKey,
    /// Whether being quicker is reason enough, or only the owner being late.
    pressing: bool,
    /// Only of the pieces a stream waits for.
    urgent: bool,
}

impl Hedge<'_> {
    /// Asks the asker too for up to `want` blocks that others owe, where that is worth it
    /// and the allowance has room, adding their bytes to `twice`.
    fn ask(&self, picker: &mut Picker, has: &Bitfield, want: usize, picked: &mut Vec<Block>, twice: &mut u32) {
        let Some(asker) = self.peers.get(&self.asker) else { return };
        let ours = asker.pace.expected_wait((asker.owed.len() + picked.len()) as u32);
        let worth = |block: Block, owner: PeerKey| {
            let length = self.layout.block_len(block);
            if !self.allowance.allows(self.downloaded, twice.saturating_add(length)) {
                return false;
            }
            // Whoever owes it is gone, and it was not given up: nobody will send it.
            let Some(owner) = self.peers.get(&owner) else { return true };
            let late = owner.pace.late(self.now);
            let if_ahead = |ahead: usize| {
                pace::worth_asking_twice(owner.pace.expected_wait(ahead as u32), ours, late, self.pressing)
            };
            // The longer the owner would be, the more it is worth it: so the last block
            // it owes is the likeliest and the first the least, and only between the two
            // does it matter where this one stands.
            let worth = if_ahead(owner.owed.len())
                && (if_ahead(0) || owner.owed.iter().position(|owed| *owed == block).is_none_or(if_ahead));
            if worth {
                *twice += length;
            }
            worth
        };
        if self.urgent {
            picker.pick_urgent_again(self.asker, has, want, worth, picked);
        } else {
            picker.pick_again(self.asker, has, want, worth, picked);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::bencode::Item;

    const PIECES: u32 = 8;
    const BLOCKS: u32 = 4;

    fn layout() -> Arc<Layout> {
        // The last piece is a block and a bit.
        let size = u64::from(PIECES - 1) * u64::from(BLOCKS * BLOCK) + u64::from(BLOCK) + 100;
        Arc::new(Layout::end_to_end(BLOCKS * BLOCK, [size]).unwrap())
    }

    fn at(millis: u64) -> Time {
        Time::from_micros(millis * 1000)
    }

    const FAST: Hello = Hello {
        fast: true,
        extended: true,
        addr: None,
        dialed: false,
        dht: false,
        utp: false,
        told_nothing: false,
        server: false,
    };
    const OLD: Hello = Hello { fast: false, extended: false, ..FAST };

    fn empty() -> Torrent {
        Torrent::new(layout(), &Bitfield::new(PIECES), Config::default())
    }

    fn whole() -> Torrent {
        Torrent::new(layout(), &Bitfield::full(PIECES), Config::default())
    }

    fn drain(torrent: &mut Torrent) -> Vec<Output> {
        std::iter::from_fn(|| torrent.poll()).collect()
    }

    /// What was said to one peer, of everything the torrent wants done.
    fn said(outputs: &[Output], to: u32) -> Vec<Outgoing> {
        let to_it = |output: &Output| match output {
            Output::Send { peer, message } if *peer == PeerKey(to) => Some(message.clone()),
            _ => None,
        };
        outputs.iter().filter_map(to_it).collect()
    }

    fn requests(outputs: &[Output], to: u32) -> Vec<BlockRequest> {
        let request = |message: Outgoing| match message {
            Outgoing::Request(request) => Some(request),
            _ => None,
        };
        said(outputs, to).into_iter().filter_map(request).collect()
    }

    /// Hands the torrent a block as if the peer had sent it.
    fn give(torrent: &mut Torrent, from: u32, request: BlockRequest, now: Time) -> Verdict {
        let data = vec![0; request.length as usize];
        torrent.message(PeerKey(from), &Message::Piece { piece: request.piece, begin: request.begin, data: &data }, now)
    }

    /// A peer that has everything connects and lets us ask.
    fn seed_joins(torrent: &mut Torrent, key: u32, hello: Hello, now: Time) {
        torrent.peer_connected(PeerKey(key), hello, now);
        torrent.message(PeerKey(key), &Message::Bitfield(&Bitfield::full(PIECES).to_wire()), now);
        torrent.message(PeerKey(key), &Message::Unchoke, now);
    }

    /// Answers everything the torrent asks of its peers, with `answer` saying what each
    /// peer does with a request, until nothing more is asked. Pieces are found right
    /// unless `wrong` says otherwise. Gives everything else the torrent wanted done.
    fn serve(
        torrent: &mut Torrent,
        now: &mut u64,
        mut answer: impl FnMut(u32, BlockRequest) -> bool,
        mut wrong: impl FnMut(u32) -> Option<Checked>,
    ) -> Vec<Output> {
        let mut rest = Vec::new();
        for _ in 0..10_000 {
            let outputs = drain(torrent);
            if outputs.is_empty() {
                // Nothing to do but let time pass, and see whether that changes anything.
                *now += 1000;
                torrent.tick(at(*now));
                if torrent.out.is_empty() {
                    break;
                }
                continue;
            }
            for output in outputs {
                match output {
                    Output::Send { peer, message: Outgoing::Request(request) } => {
                        if answer(peer.0, request) {
                            *now += 10;
                            give(torrent, peer.0, request, at(*now));
                        }
                    }
                    Output::Check { piece } => {
                        let result = wrong(piece).unwrap_or(Checked::Good { differed: Vec::new() });
                        torrent.checked(piece, result, at(*now));
                    }
                    other => rest.push(other),
                }
            }
        }
        rest
    }

    /// One that has everything and shows it a piece at a time (BEP 16): a peer is told
    /// it has nothing, is shown two pieces, is given those and no other, and is shown
    /// another for each it says it has; two peers are not shown the same; and when
    /// that is over each is told of all the rest.
    #[test]
    fn one_that_has_everything_shows_a_peer_a_piece_at_a_time_and_gives_what_it_showed() {
        let config = Config { super_seed: true, ..Config::default() };
        let mut torrent = Torrent::new(layout(), &Bitfield::full(PIECES), config.clone());
        assert!(torrent.shows_piecewise());
        // One that has not everything is no seed to pass for less.
        let mut some = Bitfield::full(PIECES);
        some.set(3, false);
        assert!(!Torrent::new(layout(), &some, config).shows_piecewise());

        let shown_to = |torrent: &mut Torrent, to: u32| -> Vec<u32> {
            let pieces = |message: Outgoing| match message {
                Outgoing::Have(piece) => Some(piece),
                Outgoing::HaveAll | Outgoing::Bitfield(_) => panic!("told what is here"),
                _ => None,
            };
            said(&drain(torrent), to).into_iter().filter_map(pieces).collect()
        };
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        let hello = said(&drain(&mut torrent), 1);
        let Outgoing::Extended { id: 0, payload } = &hello[0] else { panic!("{hello:?}") };
        assert!(!ExtendedHandshake::decode(payload).unwrap().upload_only, "it does not say it wants nothing");
        assert!(hello.contains(&Outgoing::HaveNone));
        let first: Vec<u32> =
            hello.iter().filter_map(|m| if let Outgoing::Have(p) = m { Some(*p) } else { None }).collect();
        assert_eq!(first.len(), SHOWN_AT_ONCE);
        // Another that comes is shown others.
        torrent.peer_connected(PeerKey(2), FAST, at(0));
        let second = shown_to(&mut torrent, 2);
        assert!(
            second.len() == SHOWN_AT_ONCE && second.iter().all(|piece| !first.contains(piece)),
            "{first:?} {second:?}"
        );

        // What it was shown it is given, and nothing else, whatever it asks for.
        torrent.message(PeerKey(1), &Message::Interested, at(1));
        assert!(said(&drain(&mut torrent), 1).contains(&Outgoing::Unchoke));
        let ask = |piece| BlockRequest { piece, begin: 0, length: BLOCK };
        let hidden = (0..PIECES).find(|piece| !first.contains(piece)).unwrap();
        torrent.message(PeerKey(1), &Message::Request(ask(first[0])), at(2));
        torrent.message(PeerKey(1), &Message::Request(ask(hidden)), at(2));
        let asked = drain(&mut torrent);
        assert!(asked.contains(&Output::Upload { peer: PeerKey(1), request: ask(first[0]) }), "{asked:?}");
        assert_eq!(said(&asked, 1), [Outgoing::Reject(ask(hidden))]);

        // It says it has one of them: it is shown one more, which nobody else was.
        torrent.message(PeerKey(1), &Message::Have(first[0]), at(3));
        let next = shown_to(&mut torrent, 1);
        assert!(next.len() == 1 && !first.contains(&next[0]) && !second.contains(&next[0]), "{next:?}");
        // Saying it has one it was not shown gets it nothing more.
        torrent.message(PeerKey(1), &Message::Have(second[0]), at(4));
        assert!(shown_to(&mut torrent, 1).is_empty());

        // One that wants none of what it was shown, and says so by saying nothing, is
        // shown another after a while, and may still ask for those it was shown.
        torrent.peer_connected(PeerKey(3), FAST, at(7));
        let third = shown_to(&mut torrent, 3);
        torrent.tick(at(8));
        assert!(shown_to(&mut torrent, 3).is_empty());
        torrent.tick(at(7 + SHOWN_ANOTHER_AFTER.as_millis() as u64));
        let more = shown_to(&mut torrent, 3);
        assert!(more.len() == 1 && !third.contains(&more[0]), "{third:?} {more:?}");
        torrent.peer_closed(PeerKey(3), at(40_000));
        drain(&mut torrent);

        // Over: each is told of all it was not shown and has not, and that we want nothing.
        torrent.show_everything(at(40_001));
        assert!(!torrent.shows_piecewise());
        let rest = said(&drain(&mut torrent), 2);
        let told: Vec<u32> =
            rest.iter().filter_map(|m| if let Outgoing::Have(p) = m { Some(*p) } else { None }).collect();
        // (It was shown one more meanwhile, as one that wanted nothing of the first two.)
        assert_eq!(told.len() as u32, PIECES - SHOWN_AT_ONCE as u32 - 1);
        assert!(told.iter().all(|piece| !second.contains(piece)));
        let again =
            rest.iter().find_map(|m| if let Outgoing::Extended { id: 0, payload } = m { Some(payload) } else { None });
        assert!(ExtendedHandshake::decode(again.unwrap()).unwrap().upload_only);
        torrent.message(PeerKey(2), &Message::Interested, at(40_002));
        torrent.message(PeerKey(2), &Message::Request(ask(told[0])), at(40_002));
        assert!(drain(&mut torrent).contains(&Output::Upload { peer: PeerKey(2), request: ask(told[0]) }));
    }

    #[test]
    fn the_description_is_given_to_one_that_asks_and_not_without_end() {
        use crate::wire::PexMessage;
        let info: Arc<[u8]> = (0..metadata::PIECE as usize + 9).map(|at| at as u8).collect();
        let config = Config { description: Some(info.clone()), listen_port: Some(6881), ..Config::default() };
        let mut torrent = Torrent::new(layout(), &Bitfield::full(PIECES), config);
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        let hello = said(&drain(&mut torrent), 1);
        let Outgoing::Extended { id: 0, payload } = &hello[0] else { panic!("{hello:?}") };
        let ours = ExtendedHandshake::decode(payload).unwrap();
        assert_eq!((ours.id_of(UT_METADATA), ours.id_of(UT_PEX)), (Some(metadata::OUR_ID), None));
        assert_eq!((ours.metadata_size, ours.listen_port), (Some(info.len() as u32), Some(6881)));

        let ask = |torrent: &mut Torrent, piece: u32| {
            let payload = MetadataMessage::Request { piece }.encode();
            torrent.message(PeerKey(1), &Message::Extended { id: metadata::OUR_ID, payload: &payload }, at(1));
            said(&drain(torrent), 1)
        };
        // Before it has said under what number it wants them, there is nothing to answer with.
        assert_eq!(ask(&mut torrent, 0), []);
        let theirs = ExtendedHandshake { m: vec![(UT_METADATA.to_owned(), 5)], ..ExtendedHandshake::default() };
        torrent.message(PeerKey(1), &Message::Extended { id: 0, payload: &theirs.encode() }, at(1));
        assert_eq!(ask(&mut torrent, 1), [metadata::serve(&info, 1, 5)]);
        assert_eq!(ask(&mut torrent, 0), [metadata::serve(&info, 0, 5)]);
        // A piece there is not is refused; and after each piece twice over and a little, all are.
        let refusal = |piece| Outgoing::Extended { id: 5, payload: MetadataMessage::Reject { piece }.encode() };
        assert_eq!(ask(&mut torrent, 2), [refusal(2)]);
        for _ in 0..3 {
            assert_eq!(ask(&mut torrent, 0), [metadata::serve(&info, 0, 5)]);
        }
        assert_eq!(ask(&mut torrent, 0), [refusal(0)]);
        // A list of peers is nothing to a torrent that was not told to take them.
        let list = PexMessage { added: vec![(([10, 0, 0, 1], 1).into(), PexFlags(0))], dropped: vec![] }.encode();
        torrent.message(PeerKey(1), &Message::Extended { id: exchange::OUR_ID, payload: &list }, at(2));
        assert_eq!(drain(&mut torrent), []);
        // And one with no description to give does not say it has one, nor answer.
        let mut torrent = whole();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        torrent.message(PeerKey(1), &Message::Extended { id: 0, payload: &theirs.encode() }, at(1));
        drain(&mut torrent);
        assert_eq!(ask(&mut torrent, 0), []);
    }

    #[test]
    fn one_that_was_told_we_have_nothing_is_not_told_so_twice_and_is_greeted_all_the_same() {
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        torrent.peer_connected(PeerKey(2), Hello { told_nothing: true, ..FAST }, at(0));
        let outputs = drain(&mut torrent);
        let (new, kept) = (said(&outputs, 1), said(&outputs, 2));
        assert!(matches!(new[..], [Outgoing::Extended { id: 0, .. }, Outgoing::HaveNone]), "{new:?}");
        // All we go by is said again, there being more of it than one who asked only
        // what the torrent is had to say.
        assert!(matches!(kept[..], [Outgoing::Extended { id: 0, .. }]), "{kept:?}");
        // What it had said meanwhile is heard as from any other, and it is asked.
        for key in [1, 2] {
            torrent.message(PeerKey(key), &Message::HaveAll, at(1));
            torrent.message(PeerKey(key), &Message::Unchoke, at(1));
        }
        let outputs = drain(&mut torrent);
        assert!(!requests(&outputs, 1).is_empty() && !requests(&outputs, 2).is_empty(), "{outputs:?}");
    }

    #[test]
    fn a_peer_is_told_where_it_is_seen_and_where_it_sees_us_is_passed_on() {
        let mut torrent = whole();
        let where_it_is: SocketAddr = "[::ffff:198.51.100.4]:50000".parse().unwrap();
        torrent.peer_connected(PeerKey(1), Hello { addr: Some(where_it_is), ..FAST }, at(0));
        torrent.peer_connected(PeerKey(2), FAST, at(0));
        let greeting = |outputs: &[Output], to: u32| {
            let said = said(outputs, to);
            let Outgoing::Extended { id: 0, payload } = &said[0] else { panic!("{said:?}") };
            ExtendedHandshake::decode(payload).unwrap()
        };
        let outputs = drain(&mut torrent);
        // As the address it would be gone to at; and nothing where nobody knows.
        assert_eq!(greeting(&outputs, 1).your_ip, "198.51.100.4".parse().ok());
        assert_eq!(greeting(&outputs, 2).your_ip, None);
        // What it says of us is passed on, each time it says it.
        let says = |torrent: &mut Torrent, ip: &str| {
            let theirs = ExtendedHandshake { your_ip: ip.parse().ok(), ..ExtendedHandshake::default() };
            torrent.message(PeerKey(1), &Message::Extended { id: 0, payload: &theirs.encode() }, at(1));
            drain(torrent)
        };
        let seen = |ip: &str| vec![Output::SeenAt { from: PeerKey(1), ip: ip.parse().unwrap() }];
        assert_eq!(says(&mut torrent, "203.0.113.7"), seen("203.0.113.7"));
        assert_eq!(says(&mut torrent, "::ffff:203.0.113.7"), seen("203.0.113.7"));
        assert_eq!(says(&mut torrent, "nothing"), []);
        assert_eq!(says(&mut torrent, "2001:db8::7"), seen("2001:db8::7"));
    }

    #[test]
    fn peers_that_have_a_node_of_the_dht_are_told_of_ours_and_theirs_is_passed_on() {
        let config = Config { dht: true, dht_port: Some(6881), ..Config::default() };
        let mut torrent = Torrent::new(layout(), &Bitfield::new(PIECES), config);
        let from = |last: u8| Some(SocketAddr::from(([10, 0, 0, last], 50_000)));
        torrent.peer_connected(PeerKey(1), Hello { addr: from(1), dht: true, ..FAST }, at(0));
        torrent.peer_connected(PeerKey(2), Hello { addr: from(2), ..FAST }, at(0));
        torrent.peer_connected(PeerKey(3), Hello { dht: true, ..FAST }, at(0));
        let outputs = drain(&mut torrent);
        assert_eq!(said(&outputs, 1).last(), Some(&Outgoing::Port(6881)));
        assert!(!said(&outputs, 2).contains(&Outgoing::Port(6881)), "it has none, and is not told of ours");
        // Where its node is, is where it is, at the port it says: once, and not at a
        // port of the system's, and not when nobody knows where it is.
        torrent.message(PeerKey(1), &Message::Port(80), at(1));
        torrent.message(PeerKey(3), &Message::Port(7000), at(1));
        assert_eq!(drain(&mut torrent), []);
        torrent.message(PeerKey(1), &Message::Port(7000), at(1));
        torrent.message(PeerKey(1), &Message::Port(7001), at(1));
        assert_eq!(drain(&mut torrent), [Output::Node { addr: SocketAddr::from(([10, 0, 0, 1], 7000)) }]);

        // With a node that only asks, peers are not told of it, and theirs are heard of.
        let config = Config { dht: true, ..Config::default() };
        let mut torrent = Torrent::new(layout(), &Bitfield::new(PIECES), config);
        torrent.peer_connected(PeerKey(1), Hello { addr: from(1), dht: true, ..FAST }, at(0));
        assert!(!said(&drain(&mut torrent), 1).iter().any(|message| matches!(message, Outgoing::Port(_))));
        torrent.message(PeerKey(1), &Message::Port(7000), at(1));
        assert_eq!(drain(&mut torrent), [Output::Node { addr: SocketAddr::from(([10, 0, 0, 1], 7000)) }]);

        // A torrent that is not to be looked for there says nothing of a node and hears nothing.
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), Hello { addr: from(1), dht: true, ..FAST }, at(0));
        assert!(!said(&drain(&mut torrent), 1).contains(&Outgoing::Port(6881)));
        torrent.message(PeerKey(1), &Message::Port(7000), at(1));
        assert_eq!(drain(&mut torrent), []);
    }

    #[test]
    fn two_that_cannot_reach_one_another_are_brought_together_by_one_both_are_connected_to() {
        use crate::wire::PexMessage;
        let config = Config { exchange: true, holepunch: true, ..Config::default() };
        let new = || Torrent::new(layout(), &Bitfield::new(PIECES), config.clone());
        let world = |last: u8, port: u16| SocketAddr::from(([8, 8, last, 1], port));
        let (us_at, middle_at, other_at, deaf_at) = (world(1, 6881), world(2, 6881), world(3, 6881), world(4, 6881));
        let knows = |under: Option<u8>, listen_port: Option<u16>| {
            let m = under.into_iter().map(|under| (UT_HOLEPUNCH.to_owned(), under)).collect();
            ExtendedHandshake { m, listen_port, ..ExtendedHandshake::default() }.encode()
        };
        let word = |message: HolepunchMessage| message.encode();
        let under = |id: u8, message: HolepunchMessage| Outgoing::Extended { id, payload: message.encode() };
        let holes = |outputs: &[Output]| {
            let hole = |output: &Output| match output {
                Output::Punch { addr } => Some(*addr),
                _ => None,
            };
            outputs.iter().filter_map(hole).collect::<Vec<_>>()
        };

        // We could not reach one a peer told of. The peer that told of it is asked to
        // bring us together, if it said that one knows how: once, and nobody of one
        // that was not said to.
        let mut ours = new();
        ours.peer_connected(PeerKey(1), Hello { addr: Some(middle_at), dialed: true, ..FAST }, at(0));
        let hello = said(&drain(&mut ours), 1);
        let Outgoing::Extended { id: 0, payload } = &hello[0] else { panic!("{hello:?}") };
        assert_eq!(ExtendedHandshake::decode(payload).unwrap().id_of(UT_HOLEPUNCH), Some(punch::OUR_ID));
        ours.message(PeerKey(1), &Message::Extended { id: 0, payload: &knows(Some(4), None) }, at(1));
        let both = PexFlags(PexFlags::SUPPORTS_HOLEPUNCH | PexFlags::SUPPORTS_UTP);
        let list = PexMessage { added: vec![(other_at, both), (deaf_at, PexFlags(0))], dropped: vec![] }.encode();
        ours.message(PeerKey(1), &Message::Extended { id: exchange::OUR_ID, payload: &list }, at(2));
        assert_eq!(drain(&mut ours), [Output::Peers { from: PeerKey(1), addrs: vec![other_at, deaf_at] }]);
        ours.unreachable(deaf_at, at(10_000));
        assert_eq!(drain(&mut ours), []);
        ours.unreachable(other_at, at(10_000));
        assert_eq!(said(&drain(&mut ours), 1), [under(4, HolepunchMessage::Rendezvous(other_at))]);
        ours.unreachable(other_at, at(11_000));
        assert_eq!(drain(&mut ours), []);
        // It says to go there now, and there we go: once.
        let go = word(HolepunchMessage::Connect(other_at));
        ours.message(PeerKey(1), &Message::Extended { id: punch::OUR_ID, payload: &go }, at(11_000));
        assert_eq!(drain(&mut ours), [Output::Punch { addr: other_at }]);
        // Long after, the peer says it is with that one no more: it is not the one to
        // ask for it, and nobody else told of it.
        let list = PexMessage { added: vec![], dropped: vec![other_at] }.encode();
        ours.message(PeerKey(1), &Message::Extended { id: exchange::OUR_ID, payload: &list }, at(700_000));
        ours.unreachable(other_at, at(701_000));
        assert_eq!(drain(&mut ours), []);

        // In the middle: one that came over TCP and says where it listens, one that
        // came over uTP, and one we went to that knows nothing of this.
        let mut middle = new();
        middle.peer_connected(PeerKey(1), Hello { addr: Some(world(1, 50_000)), ..FAST }, at(0));
        middle.peer_connected(PeerKey(2), Hello { addr: Some(other_at), utp: true, ..FAST }, at(0));
        middle.peer_connected(PeerKey(3), Hello { addr: Some(deaf_at), dialed: true, ..FAST }, at(0));
        // And one on a network of the user's own, which is nobody's outside it to know of.
        let at_home = SocketAddr::from(([192, 168, 1, 7], 6881));
        middle.peer_connected(PeerKey(4), Hello { addr: Some(at_home), dialed: true, ..FAST }, at(0));
        for (key, under, port) in [(1, Some(5), Some(6881)), (2, Some(6), None), (3, None, None), (4, None, None)] {
            middle.message(PeerKey(key), &Message::Extended { id: 0, payload: &knows(under, port) }, at(1));
        }
        drain(&mut middle);
        let asks = |middle: &mut Torrent, target: SocketAddr, now: u64| {
            let ask = word(HolepunchMessage::Rendezvous(target));
            middle.message(PeerKey(1), &Message::Extended { id: punch::OUR_ID, payload: &ask }, at(now));
            let outputs = drain(middle);
            (said(&outputs, 1), said(&outputs, 2), said(&outputs, 3))
        };
        // Each is told where the other is: the one that came over uTP is where it
        // came from, and the other where it says it listens.
        let told = asks(&mut middle, other_at, 5);
        let to_asker = vec![under(5, HolepunchMessage::Connect(other_at))];
        assert_eq!(told, (to_asker, vec![under(6, HolepunchMessage::Connect(us_at))], vec![]));
        // And where it cannot be done, the one that asked is told why not.
        for (target, code) in [
            (world(9, 6881), HolepunchMessage::NOT_CONNECTED),
            (us_at, HolepunchMessage::NO_SELF),
            (deaf_at, HolepunchMessage::NO_SUPPORT),
            (world(3, 0), HolepunchMessage::NO_SUCH_PEER),
            // Whether it knows how or not: it is not here, for one that asks from outside.
            (at_home, HolepunchMessage::NOT_CONNECTED),
        ] {
            let told = asks(&mut middle, target, 6);
            assert_eq!(told, (vec![under(5, HolepunchMessage::Error { addr: target, code })], vec![], vec![]));
        }
        // One peer is heard a few times a minute, and no more.
        let heard = (0..50).filter(|_| !asks(&mut middle, other_at, 7).0.is_empty()).count();
        assert_eq!(heard, 4);
        assert_eq!(asks(&mut middle, other_at, 60_005).0.len(), 1);

        // The one that could not be reached asked for nothing, and goes where the peer
        // in the middle says: a few times a minute, not where it is already, and not
        // where a peer out in the world has no business sending it.
        let mut other = new();
        other.peer_connected(PeerKey(1), Hello { addr: Some(middle_at), dialed: true, ..FAST }, at(0));
        other.message(PeerKey(1), &Message::Extended { id: 0, payload: &knows(Some(4), None) }, at(1));
        drain(&mut other);
        let sent = |other: &mut Torrent, addr: SocketAddr, now: u64| {
            let go = word(HolepunchMessage::Connect(addr));
            other.message(PeerKey(1), &Message::Extended { id: punch::OUR_ID, payload: &go }, at(now));
            holes(&drain(other))
        };
        assert_eq!(sent(&mut other, us_at, 5), [us_at]);
        assert_eq!(sent(&mut other, middle_at, 5), []);
        assert_eq!(sent(&mut other, SocketAddr::from(([192, 168, 1, 1], 6881)), 5), []);
        assert_eq!((0..50).map(|_| sent(&mut other, us_at, 6).len()).sum::<usize>(), 9);
        // One that says it cannot, where nothing was asked of it, changes nothing.
        let cannot = word(HolepunchMessage::Error { addr: us_at, code: HolepunchMessage::NOT_CONNECTED });
        other.message(PeerKey(1), &Message::Extended { id: punch::OUR_ID, payload: &cannot }, at(7));
        assert_eq!(drain(&mut other), []);

        // A torrent that is its tracker's affair alone takes no part in any of it.
        let mut closed = empty();
        closed.peer_connected(PeerKey(1), Hello { addr: Some(middle_at), dialed: true, ..FAST }, at(0));
        let hello = said(&drain(&mut closed), 1);
        let Outgoing::Extended { id: 0, payload } = &hello[0] else { panic!("{hello:?}") };
        assert_eq!(ExtendedHandshake::decode(payload).unwrap().id_of(UT_HOLEPUNCH), None);
        closed.message(PeerKey(1), &Message::Extended { id: 0, payload: &knows(Some(4), None) }, at(1));
        closed.message(PeerKey(1), &Message::Extended { id: punch::OUR_ID, payload: &go }, at(2));
        closed.unreachable(other_at, at(3));
        assert_eq!(drain(&mut closed), []);
    }

    #[test]
    fn peers_are_told_of_one_another_and_heard() {
        use crate::wire::PexMessage;
        let config = Config { exchange: true, ..Config::default() };
        let mut torrent = Torrent::new(layout(), &Bitfield::new(PIECES), config);
        let addr = |last: u8, port: u16| SocketAddr::from(([10, 0, 0, last], port));
        // One we went to, one that came and says where it listens, one that came and
        // does not; two that came over uTP, of which one says where it listens and the
        // other does not; and one we went to that has yet to say anything of itself.
        torrent.peer_connected(PeerKey(1), Hello { addr: Some(addr(1, 6881)), dialed: true, ..FAST }, at(0));
        torrent.peer_connected(PeerKey(2), Hello { addr: Some(addr(2, 50_000)), ..FAST }, at(0));
        torrent.peer_connected(PeerKey(3), Hello { addr: Some(addr(3, 50_001)), ..FAST }, at(0));
        torrent.peer_connected(PeerKey(5), Hello { addr: Some(addr(5, 50_005)), utp: true, ..FAST }, at(0));
        torrent.peer_connected(PeerKey(6), Hello { addr: Some(addr(6, 50_006)), utp: true, ..FAST }, at(0));
        torrent.peer_connected(PeerKey(7), Hello { addr: Some(addr(7, 6881)), dialed: true, ..FAST }, at(0));
        // And one from abroad, who is not on the network the others are on.
        let abroad = SocketAddr::from(([8, 8, 8, 8], 50_002));
        torrent.peer_connected(PeerKey(4), Hello { addr: Some(abroad), ..FAST }, at(0));
        let hello = said(&drain(&mut torrent), 1);
        let Outgoing::Extended { id: 0, payload } = &hello[0] else { panic!("{hello:?}") };
        assert_eq!(ExtendedHandshake::decode(payload).unwrap().id_of(UT_PEX), Some(exchange::OUR_ID));
        let takes = |port| ExtendedHandshake {
            m: vec![(UT_PEX.to_owned(), 9)],
            listen_port: port,
            upload_only: port == Some(7000),
            ..ExtendedHandshake::default()
        };
        for (key, port) in [(1, None), (2, Some(7000)), (3, None), (4, None), (5, Some(7005)), (6, None)] {
            torrent.message(PeerKey(key), &Message::Extended { id: 0, payload: &takes(port).encode() }, at(1));
        }
        // A later handshake that names only what has changed leaves the rest as it was.
        let only_this = Item::dict([("reqq", Item::Int(100))]).encode();
        torrent.message(PeerKey(3), &Message::Extended { id: 0, payload: &only_this }, at(2));
        torrent.tick(at(1000));
        let outputs = drain(&mut torrent);
        let told = |to: u32| {
            let lists = said(&outputs, to).into_iter().filter_map(|message| match message {
                Outgoing::Extended { id: 9, payload } => Some(PexMessage::decode(&payload).unwrap().added),
                _ => None,
            });
            lists.collect::<Vec<_>>()
        };
        // Each of the others where it can be reached, and how, and never itself; the
        // one nobody knows how to reach is told to nobody. One that came over uTP is
        // where it says it listens, and where it came from if it does not say, that
        // being the socket it listens at over UDP. And one that has yet to say what it
        // knows is told of when it has: how it is reached is part of what is told.
        let first = (addr(1, 6881), PexFlags(PexFlags::REACHABLE));
        let second = (addr(2, 7000), PexFlags(PexFlags::SEED));
        let fifth = (addr(5, 7005), PexFlags(PexFlags::SUPPORTS_UTP));
        let sixth = (addr(6, 50_006), PexFlags(PexFlags::SUPPORTS_UTP));
        assert_eq!(told(1), [vec![second, fifth, sixth]]);
        assert_eq!(told(2), [vec![first, fifth, sixth]]);
        assert_eq!(told(3), [vec![first, second, fifth, sixth]]);
        assert_eq!(told(5), [vec![first, second, sixth]]);
        assert_eq!(told(6), [vec![first, second, fifth]]);
        // What is on a network of the user's own is not told to one outside it.
        assert_eq!(told(4), Vec::<Vec<(SocketAddr, PexFlags)>>::new());
        // Nothing has changed a minute on; then one goes.
        torrent.tick(at(62_000));
        assert!(
            drain(&mut torrent)
                .iter()
                .all(|output| !matches!(output, Output::Send { message: Outgoing::Extended { .. }, .. }))
        );
        torrent.peer_closed(PeerKey(1), at(63_000));
        torrent.tick(at(123_000));
        let gone = said(&drain(&mut torrent), 3).into_iter().find_map(|message| match message {
            Outgoing::Extended { id: 9, payload } => Some(PexMessage::decode(&payload).unwrap().dropped),
            _ => None,
        });
        assert_eq!(gone, Some(vec![addr(1, 6881)]));

        // What a peer tells of is passed on, and not as often as it likes.
        let list = PexMessage { added: vec![(addr(8, 6881), PexFlags(0)), (addr(9, 0), PexFlags(0))], dropped: vec![] };
        let list = list.encode();
        torrent.message(PeerKey(2), &Message::Extended { id: exchange::OUR_ID, payload: &list }, at(124_000));
        assert_eq!(drain(&mut torrent), [Output::Peers { from: PeerKey(2), addrs: vec![addr(8, 6881)] }]);
        torrent.message(PeerKey(2), &Message::Extended { id: exchange::OUR_ID, payload: &list }, at(125_000));
        assert_eq!(drain(&mut torrent), []);
    }

    #[test]
    fn one_that_wants_nothing_is_not_sent_to_those_a_peer_says_want_nothing_either() {
        use crate::wire::PexMessage;
        let addr = |last: u8| SocketAddr::from(([10, 0, 0, last], 6881));
        let added = vec![(addr(8), PexFlags(PexFlags::SEED)), (addr(9), PexFlags(0))];
        let list = PexMessage { added, dropped: vec![] }.encode();
        let hears = |have: Bitfield| {
            let mut torrent = Torrent::new(layout(), &have, Config { exchange: true, ..Config::default() });
            torrent.peer_connected(PeerKey(1), Hello { addr: Some(addr(1)), dialed: true, ..FAST }, at(0));
            drain(&mut torrent);
            torrent.message(PeerKey(1), &Message::Extended { id: exchange::OUR_ID, payload: &list }, at(1));
            drain(&mut torrent)
        };
        // With something to fetch, either may have it: both are somewhere to go.
        let both = Output::Peers { from: PeerKey(1), addrs: vec![addr(8), addr(9)] };
        assert_eq!(hears(Bitfield::new(PIECES)), [both]);
        // With nothing to fetch, only the one that may want what is here.
        assert_eq!(hears(Bitfield::full(PIECES)), [Output::Peers { from: PeerKey(1), addrs: vec![addr(9)] }]);
    }

    #[test]
    fn what_is_said_first() {
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        let hello = said(&drain(&mut torrent), 1);
        let [Outgoing::Extended { id: 0, payload }, Outgoing::HaveNone] = &hello[..] else { panic!("{hello:?}") };
        let ours = ExtendedHandshake::decode(payload).unwrap();
        assert_eq!((ours.request_queue, ours.upload_only), (Some(500), false));
        // To a peer that knows none of the extensions, with nothing to show: nothing.
        torrent.peer_connected(PeerKey(2), OLD, at(0));
        assert_eq!(drain(&mut torrent), []);

        let mut torrent = whole();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        assert!(matches!(&said(&drain(&mut torrent), 1)[..], [Outgoing::Extended { .. }, Outgoing::HaveAll]));
        torrent.peer_connected(PeerKey(2), OLD, at(0));
        assert_eq!(said(&drain(&mut torrent), 2), [Outgoing::Bitfield(vec![0xff])]);
    }

    #[test]
    fn a_torrent_from_one_peer_from_first_word_to_last() {
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.message(PeerKey(1), &Message::Bitfield(&[0xff]), at(0));
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Interested]);
        assert_eq!(torrent.holdup(at(0)), Some(Holdup::AllChoking { peers: 1 }));
        torrent.message(PeerKey(1), &Message::Unchoke, at(0));
        // A peer nothing is known of is asked for two blocks, and one more with every
        // block it sends.
        let asked = requests(&drain(&mut torrent), 1);
        assert_eq!(asked.len(), 2);
        assert_eq!(give(&mut torrent, 1, asked[0], at(10)), Verdict::Keep(Block { piece: asked[0].piece, index: 0 }));
        let more = requests(&drain(&mut torrent), 1);
        assert_eq!(more.len(), 2);
        assert_eq!(torrent.holdup(at(10)), None);

        let mut now = 10;
        for request in [asked[1], more[0], more[1]] {
            now += 10;
            give(&mut torrent, 1, request, at(now));
        }
        let rest = serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert!(torrent.is_finished());
        assert_eq!(torrent.downloaded(), layout().size());
        assert_eq!((torrent.wasted(), torrent.asked_twice()), (0, 0));
        // Every piece saved once and told to the peer, and then the end of it: a peer
        // with everything is no use to one with everything.
        let saved = rest.iter().filter(|output| matches!(output, Output::Save { .. })).count();
        assert_eq!(saved, PIECES as usize);
        assert_eq!(
            said(&rest, 1).iter().filter(|message| matches!(message, Outgoing::Have(_))).count(),
            PIECES as usize
        );
        assert!(rest.contains(&Output::Finished));
        assert_eq!(rest.last(), Some(&Output::Close { peer: PeerKey(1), why: Why::NothingToTrade }));
        assert_eq!(torrent.peer_count(), 0);
    }

    #[test]
    fn no_more_is_asked_of_all_the_peers_together_than_comes_in_a_few_seconds_at_the_speed_it_is_held_to() {
        let mut torrent = empty();
        // Three blocks in three seconds, which is what the pace goes by.
        let speed = limit::Rate::new(BLOCK);
        torrent.set_download_limit(speed, at(0));
        for key in 1..=4 {
            torrent.peer_connected(PeerKey(key), OLD, at(0));
            torrent.message(PeerKey(key), &Message::Bitfield(&[0xff]), at(0));
            torrent.message(PeerKey(key), &Message::Unchoke, at(0));
        }
        // Each would be asked for two, were there nothing to hold to: the first is,
        // the second for the one that is left, and the others for nothing.
        let outputs = drain(&mut torrent);
        let asked = |outputs: &[Output]| (1..=4).map(|key| requests(outputs, key).len()).collect::<Vec<_>>();
        assert_eq!(asked(&outputs), [2, 1, 0, 0]);
        // A block comes, and its place is taken: by the peer it came from, which has
        // shown it sends, and has room for one more with every block as any peer has.
        give(&mut torrent, 2, requests(&outputs, 2)[0], at(100));
        assert_eq!(asked(&drain(&mut torrent)), [0, 1, 0, 0]);
        // A peer that goes leaves what it owed for whoever is next looked at and has
        // room for it: the one that has sent, before those that have yet to.
        torrent.peer_closed(PeerKey(1), at(200));
        torrent.tick(at(1000));
        assert_eq!(asked(&drain(&mut torrent)), [0, 2, 0, 0]);
        // Seconds pass and nothing comes of the peer that had been quick: it is being
        // kept waiting by us, for all it can tell, and is not taken for one that has
        // stopped, whose blocks would be asked of the others over again.
        for second in 2..=7 {
            torrent.tick(at(second * 1000));
            assert_eq!(asked(&drain(&mut torrent)), [0, 0, 0, 0], "{second}");
        }
        // Held to less than a block in all that time, one block is asked for and not none.
        assert_eq!(limit::owing_at_most(limit::Rate::MIN, 3.0, BLOCK), 1);
        // And held to nothing, every peer is asked for what it has room for.
        // And held to nothing, every peer is asked for what it has room for; the one
        // that was kept waiting is waited for as from now, and not found late at once.
        torrent.set_download_limit(None, at(7500));
        torrent.tick(at(7500));
        assert_eq!(asked(&drain(&mut torrent)), [0, 0, 2, 2]);
        torrent.tick(at(9500));
        assert!(!drain(&mut torrent).is_empty());
    }

    #[test]
    fn one_that_stops_answering_under_a_limit_does_not_hold_the_little_there_is_room_for() {
        let mut torrent = empty();
        // Held to less than a block in the seconds that are looked ahead: one block
        // may be owing, and the first peer is asked for it.
        torrent.set_download_limit(limit::Rate::new(5000), at(0));
        for key in 1..=2 {
            torrent.peer_connected(PeerKey(key), OLD, at(0));
            torrent.message(PeerKey(key), &Message::Bitfield(&[0xff]), at(0));
            torrent.message(PeerKey(key), &Message::Unchoke, at(0));
        }
        let asked = |outputs: &[Output]| (1..=2).map(|key| requests(outputs, key).len()).collect::<Vec<_>>();
        assert_eq!(asked(&drain(&mut torrent)), [1, 0]);
        // It says now and then that it is there, and sends nothing. For as long as any
        // peer is waited for, nobody else is asked: the block may be waiting to be read.
        let mut second = 0;
        let mut pass = |torrent: &mut Torrent, seconds: u64| {
            let mut outputs = Vec::new();
            for _ in 0..seconds {
                second += 1;
                if second % 20 == 0 {
                    torrent.message(PeerKey(1), &Message::KeepAlive, at(second * 1000));
                    torrent.message(PeerKey(2), &Message::KeepAlive, at(second * 1000));
                }
                torrent.tick(at(second * 1000));
                outputs.extend(drain(torrent));
            }
            (outputs, second * 1000)
        };
        assert_eq!(pass(&mut torrent, 30).0, []);
        // Then it has stopped, and what it owes is no longer taken to be on its way:
        // the other is asked, and asked again for as long as it sends, whatever the
        // first is still owing or is tried with.
        let (outputs, mut now) = pass(&mut torrent, 1);
        assert_eq!(asked(&outputs), [0, 1]);
        let mut next = requests(&outputs, 2)[0];
        for _ in 0..20 {
            now += 3000;
            give(&mut torrent, 2, next, at(now));
            let more = requests(&drain(&mut torrent), 2);
            assert_eq!(more.len(), 1, "at {now}");
            next = more[0];
        }
        assert_eq!(torrent.peer_count(), 2);
    }

    #[test]
    fn under_a_limit_one_that_owes_a_block_is_not_gone_for_as_long_as_we_may_be_keeping_it() {
        let mut torrent = empty();
        // Sixty-four bytes a second: a block is more than four minutes in the reading,
        // and whatever its peer says meanwhile waits behind it.
        torrent.set_download_limit(limit::Rate::new(64), at(0));
        for key in 1..=2 {
            torrent.peer_connected(PeerKey(key), OLD, at(0));
            torrent.message(PeerKey(key), &Message::Bitfield(&[0xff]), at(0));
            torrent.message(PeerKey(key), &Message::Unchoke, at(0));
        }
        drain(&mut torrent);
        let mut closed = Vec::new();
        for second in 1..=1100u64 {
            torrent.tick(at(second * 1000));
            let gone = drain(&mut torrent).into_iter().filter_map(|output| match output {
                Output::Close { peer, .. } => Some((peer.0, second)),
                _ => None,
            });
            closed.extend(gone);
        }
        // The one that was asked for nothing and said nothing is gone when any is; the
        // one that owes the block, when the block could have been read twice over.
        assert_eq!(closed, [(2, 240), (1, 1024)]);

        // Kept so for longer than anybody is let be silent, and the limit then taken
        // nearly off: it is not gone at once for the silence that was our keeping it,
        // and has from then as long as any has.
        let mut torrent = empty();
        torrent.set_download_limit(limit::Rate::new(64), at(0));
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.message(PeerKey(1), &Message::Bitfield(&[0xff]), at(0));
        torrent.message(PeerKey(1), &Message::Unchoke, at(0));
        let mut closed = None;
        for second in 1..=800u64 {
            if second == 500 {
                torrent.set_download_limit(limit::Rate::new(1 << 20), at(second * 1000));
            }
            torrent.tick(at(second * 1000));
            if drain(&mut torrent).iter().any(|output| matches!(output, Output::Close { .. })) {
                closed.get_or_insert(second);
            }
        }
        assert_eq!(closed, Some(740));
    }

    #[test]
    fn what_was_asked_for_before_a_limit_came_down_is_waited_for_as_long_as_it_takes_under_it() {
        let mut torrent = empty();
        for key in 1..=4 {
            torrent.peer_connected(PeerKey(key), OLD, at(0));
            torrent.message(PeerKey(key), &Message::Bitfield(&[0xff]), at(0));
            torrent.message(PeerKey(key), &Message::Unchoke, at(0));
        }
        // Eight blocks are owing, and what comes is then held to a thousand bytes a
        // second: the last of them is more than two minutes from being read, and it is
        // not asked of anybody else for that, nor its peer taken to have stopped.
        assert_eq!(drain(&mut torrent).len(), 4 + 8);
        torrent.set_download_limit(limit::Rate::new(1024), at(0));
        for second in 1..=200u64 {
            // Told every second how fast it may go, as whoever drives it does.
            torrent.set_download_limit(limit::Rate::new(1024), at(second * 1000));
            torrent.tick(at(second * 1000));
            // Nothing is said to anybody but that we are here still.
            let still_here = |output: &Output| matches!(output, Output::Send { message: Outgoing::KeepAlive, .. });
            assert!(drain(&mut torrent).iter().all(still_here), "{second}");
        }
        assert_eq!((torrent.asked_twice(), torrent.peer_count()), (0, 4));
        // The limit goes up, and what is owing would be read in seconds: peers that
        // still send nothing have as long as any peer has, from then, and no longer
        // for the limit there was. What they owe is taken back, but for a block each.
        let mut taken_back = 0;
        for second in 201..=235u64 {
            torrent.set_download_limit(limit::Rate::new(16_384), at(second * 1000));
            torrent.tick(at(second * 1000));
            let cancels = |output: &Output| matches!(output, Output::Send { message: Outgoing::Cancel(_), .. });
            taken_back += drain(&mut torrent).iter().filter(|output| cancels(output)).count();
        }
        assert_eq!(taken_back, 4);
    }

    #[test]
    fn what_is_wanted_changes_and_peers_are_told_and_it_is_finished_when_all_of_that_is_here() {
        use crate::picker::{NORMAL, SKIP};
        let mut torrent = empty();
        // Nothing of it is wanted: there is nothing to wait for, and that is said once.
        torrent.set_priorities(&[SKIP; PIECES as usize], at(0));
        assert_eq!(drain(&mut torrent), [Output::Finished]);
        torrent.set_priorities(&[SKIP; PIECES as usize], at(0));
        assert_eq!(drain(&mut torrent), []);
        assert!(torrent.is_finished());
        // One with the first half of it has nothing we want, and is not told it has.
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.message(PeerKey(1), &Message::Bitfield(&[0xf0]), at(0));
        torrent.message(PeerKey(1), &Message::Unchoke, at(0));
        assert_eq!(drain(&mut torrent), []);
        // Two pieces are wanted after all, one of which it has: it is told, and asked
        // for that one and for nothing else.
        let mut wanted = [SKIP; PIECES as usize];
        (wanted[2], wanted[6]) = (NORMAL, NORMAL);
        torrent.set_priorities(&wanted, at(1000));
        assert!(!torrent.is_finished());
        let outputs = drain(&mut torrent);
        assert_eq!(said(&outputs, 1)[0], Outgoing::Interested);
        assert!(requests(&outputs, 1).iter().all(|request| request.piece == 2) && outputs.len() == 3);
        for output in outputs {
            torrent.out.push_back(output);
        }
        let mut now = 1000;
        let rest = serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert_eq!(said(&rest, 1), [Outgoing::Interested, Outgoing::Have(2), Outgoing::NotInterested]);
        assert!(!torrent.is_finished() && !rest.contains(&Output::Finished));
        // The other is wanted no more: all that is wanted is here, and that is said.
        wanted[6] = SKIP;
        torrent.set_priorities(&wanted, at(now));
        assert_eq!(drain(&mut torrent), [Output::Finished]);
        // And a piece that is here is not waited for, however much it is wanted.
        wanted[2] = 7;
        torrent.set_priorities(&wanted, at(now));
        assert_eq!(drain(&mut torrent), []);
        assert!(torrent.is_finished());
        // One that was told, when it came, that we want nothing of anybody is told
        // that we do when we do, and that we do not when we do not again; once each.
        torrent.peer_connected(PeerKey(2), Hello { extended: true, ..OLD }, at(now));
        // What it is told of that, as it is written: in a handshake, where nothing is
        // said of it unless it is so or is said again, and under a number of its own.
        let told = |outputs: &[Output]| -> Vec<(u8, Option<i64>)> {
            let said = said(outputs, 2).into_iter().filter_map(|said| match said {
                Outgoing::Extended { id: 0, payload } => {
                    let written = crate::bencode::decode(&payload, crate::bencode::Limits::MESSAGE).unwrap();
                    Some((0, written.root.get("upload_only").and_then(|is| is.as_int())))
                }
                Outgoing::Extended { id, payload } => Some((id, payload.first().map(|is| i64::from(*is)))),
                _ => None,
            });
            said.collect()
        };
        assert_eq!(told(&drain(&mut torrent)), [(0, Some(1))]);
        wanted[6] = NORMAL;
        torrent.set_priorities(&wanted, at(now));
        assert_eq!(told(&drain(&mut torrent)), [(0, Some(0))]);
        torrent.set_priorities(&wanted, at(now));
        wanted[5] = NORMAL;
        torrent.set_priorities(&wanted, at(now));
        assert_eq!(told(&drain(&mut torrent)), []);
        // One that has a number for it is told under that as well.
        let theirs = ExtendedHandshake { m: vec![(LT_UPLOAD_ONLY.to_owned(), 9)], ..ExtendedHandshake::default() };
        torrent.message(PeerKey(2), &Message::Extended { id: 0, payload: &theirs.encode() }, at(now));
        wanted[5..7].fill(SKIP);
        torrent.set_priorities(&wanted, at(now));
        assert_eq!(told(&drain(&mut torrent)), [(0, Some(1)), (9, Some(1))]);
        wanted[6] = NORMAL;
        torrent.set_priorities(&wanted, at(now));
        assert_eq!(told(&drain(&mut torrent)), [(0, Some(0)), (9, Some(0))]);
        // And it says the same of itself, under the number we gave it for that.
        assert!(!torrent.peers[&PeerKey(2)].upload_only);
        torrent.message(PeerKey(2), &Message::Extended { id: UPLOAD_ONLY_ID, payload: &[1] }, at(now));
        assert!(torrent.peers[&PeerKey(2)].upload_only);
        torrent.message(PeerKey(2), &Message::Extended { id: UPLOAD_ONLY_ID, payload: &[0] }, at(now));
        assert!(!torrent.peers[&PeerKey(2)].upload_only);
    }

    #[test]
    fn one_that_stays_is_told_when_the_last_of_what_is_wanted_has_come() {
        use crate::picker::{NORMAL, SKIP};
        let mut torrent = empty();
        let mut wanted = [SKIP; PIECES as usize];
        wanted[2] = NORMAL;
        torrent.set_priorities(&wanted, at(0));
        // One with nothing, who stays when we are done: by what it is told we have,
        // it cannot tell that one piece of eight is all we want.
        torrent.peer_connected(PeerKey(2), Hello { extended: true, ..OLD }, at(0));
        seed_joins(&mut torrent, 1, OLD, at(0));
        let mut now = 0;
        let rest = serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert!(rest.contains(&Output::Finished) && torrent.peer_count() == 1);
        let told: Vec<Option<i64>> = said(&rest, 2)
            .into_iter()
            .filter_map(|said| match said {
                Outgoing::Extended { id: 0, payload } => {
                    let written = crate::bencode::decode(&payload, crate::bencode::Limits::MESSAGE).unwrap();
                    Some(written.root.get("upload_only").and_then(|is| is.as_int()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(told, [None, Some(1)]);
    }

    #[test]
    fn how_it_stands_with_a_peer_is_said_for_showing() {
        let mut torrent = empty();
        assert_eq!(torrent.peer(PeerKey(1)), None);
        seed_joins(&mut torrent, 1, Hello { extended: true, ..OLD }, at(0));
        let asked = requests(&drain(&mut torrent), 1);
        let view = torrent.peer(PeerKey(1)).unwrap();
        assert_eq!((view.client.as_deref(), view.has, view.seed, view.downloaded), (None, PIECES, true, 0));
        assert!(view.interesting && view.choked_by_us && !view.choking_us && view.owed == asked.len());
        // What it calls itself, once it has said; and what it says later without a
        // name, or with one of nothing, leaves that as it was.
        let greeting =
            |client: Option<&str>| ExtendedHandshake { client: client.map(str::to_owned), ..Default::default() };
        for (says, called) in
            [(Some("Some Client 1.2"), "Some Client 1.2"), (None, "Some Client 1.2"), (Some("  "), "Some Client 1.2")]
        {
            let payload = greeting(says).encode();
            torrent.message(PeerKey(1), &Message::Extended { id: 0, payload: &payload }, at(1));
            assert_eq!(torrent.peer(PeerKey(1)).unwrap().client.as_deref(), Some(called));
        }
        // A block it gave that was needed is counted as its; one that was not, is not.
        assert!(matches!(give(&mut torrent, 1, asked[0], at(2)), Verdict::Keep(_)));
        give(&mut torrent, 1, asked[0], at(3));
        let view = torrent.peer(PeerKey(1)).unwrap();
        assert_eq!((view.downloaded, view.uploaded), (u64::from(asked[0].length), 0));
        assert_eq!(torrent.downloaded(), view.downloaded);
    }

    #[test]
    fn what_is_here_of_a_piece_wanted_no_more_is_let_go_once_none_of_the_rest_is_owed() {
        use crate::picker::{NORMAL, SKIP};
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, OLD, at(0));
        let asked = requests(&drain(&mut torrent), 1);
        let first = asked[0];
        assert!(asked.iter().filter(|request| request.piece == first.piece).count() > 1);
        assert!(matches!(give(&mut torrent, 1, first, at(1)), Verdict::Keep(_)));
        // Wanted no more, with more of it asked for: that may come yet, and with it
        // the piece may be whole.
        let mut wanted = [NORMAL; PIECES as usize];
        wanted[first.piece as usize] = SKIP;
        torrent.set_priorities(&wanted, at(2));
        torrent.tick(at(3));
        let let_go =
            |torrent: &mut Torrent| drain(torrent).contains(&Output::Discard { piece: first.piece, remember: false });
        assert!(!let_go(&mut torrent));
        // It will not: the one that owed it is gone. What came of it came for nothing.
        torrent.peer_closed(PeerKey(1), at(4));
        torrent.tick(at(5));
        assert!(let_go(&mut torrent));
        assert_eq!(torrent.wasted(), u64::from(first.length));
        torrent.tick(at(6));
        assert!(!let_go(&mut torrent));
        // Wanted again, it is begun again from nothing.
        wanted[first.piece as usize] = NORMAL;
        torrent.set_priorities(&wanted, at(7));
        seed_joins(&mut torrent, 3, OLD, at(7));
        let mut now = 7;
        let rest = serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert!(rest.contains(&Output::Finished) && torrent.have().all());
    }

    #[test]
    fn the_last_block_of_the_last_piece_is_as_long_as_it_is() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, OLD, at(0));
        let mut now = 0;
        let mut all = Vec::new();
        let answer = |_, request| {
            all.push(request);
            true
        };
        serve(&mut torrent, &mut now, answer, |_| None);
        let last: Vec<&BlockRequest> = all.iter().filter(|request| request.piece == PIECES - 1).collect();
        assert_eq!(last.len(), 2);
        assert!(last.contains(&&BlockRequest { piece: PIECES - 1, begin: BLOCK, length: 100 }));
    }

    #[test]
    fn what_a_peer_may_not_say() {
        let broke = |torrent: &mut Torrent, rule: Rule| {
            let outputs = drain(torrent);
            assert_eq!(outputs.last(), Some(&Output::Close { peer: PeerKey(1), why: Why::Broke(rule) }), "{outputs:?}");
            assert_eq!(torrent.peer_count(), 0);
        };
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.message(PeerKey(1), &Message::Have(PIECES), at(0));
        broke(&mut torrent, Rule::NoSuchPiece);

        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.message(PeerKey(1), &Message::Bitfield(&[0xff, 0]), at(0));
        broke(&mut torrent, Rule::BitfieldLength);

        // What it has, whole, after it began saying it piece by piece.
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.message(PeerKey(1), &Message::Have(3), at(0));
        torrent.message(PeerKey(1), &Message::Bitfield(&[0xff]), at(0));
        broke(&mut torrent, Rule::BitfieldLate);
        // With it went what it had: nobody has piece 3 now.
        assert_eq!(torrent.picker().availability(3), 0);

        torrent.peer_connected(PeerKey(1), FAST, at(0));
        torrent.message(PeerKey(1), &Message::HaveAll, at(0));
        torrent.message(PeerKey(1), &Message::HaveNone, at(0));
        broke(&mut torrent, Rule::BitfieldLate);

        // Bytes that are no block: off the grid, too short, of no piece, of no length.
        for (piece, begin, length) in
            [(0, 1, BLOCK), (0, 0, BLOCK - 1), (PIECES, 0, BLOCK), (0, 0, 0), (7, BLOCK, BLOCK)]
        {
            seed_joins(&mut torrent, 1, OLD, at(0));
            give(&mut torrent, 1, BlockRequest { piece, begin, length }, at(0));
            broke(&mut torrent, Rule::NotABlock);
        }
        // And what does it no harm: messages nobody knows, and what is not acted on yet.
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        for message in [
            Message::Unknown { id: 99, payload: b"?" },
            Message::Port(6881),
            Message::SuggestPiece(1),
            Message::KeepAlive,
        ] {
            torrent.message(PeerKey(1), &message, at(0));
        }
        assert_eq!(torrent.peer_count(), 1);
    }

    #[test]
    fn a_peer_becomes_a_seed_piece_by_piece() {
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        for piece in 0..PIECES {
            torrent.message(PeerKey(1), &Message::Have(piece), at(0));
            torrent.message(PeerKey(1), &Message::Have(piece), at(0));
        }
        assert!((0..PIECES).all(|piece| torrent.picker().availability(piece) == 1));
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Interested]);
        torrent.peer_closed(PeerKey(1), at(0));
        assert!((0..PIECES).all(|piece| torrent.picker().availability(piece) == 0));
        assert_eq!(torrent.holdup(at(0)), Some(Holdup::NoPeers));
    }

    #[test]
    fn choked_without_the_fast_extension_is_refused_and_with_it_is_not() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, OLD, at(0));
        seed_joins(&mut torrent, 2, FAST, at(0));
        let outputs = drain(&mut torrent);
        let (old, fast) = (requests(&outputs, 1), requests(&outputs, 2));
        assert_eq!((old.len(), fast.len()), (2, 2));

        // The old way, a choke takes back everything: it can be asked of the other at once.
        torrent.message(PeerKey(1), &Message::Choke, at(100));
        give(&mut torrent, 2, fast[0], at(100));
        let again = requests(&drain(&mut torrent), 2);
        assert!(old.iter().all(|request| again.contains(request)), "{again:?}");
        // And what it sends all the same was not being waited for from it any more.
        assert_eq!(
            give(&mut torrent, 1, old[0], at(200)),
            Verdict::Keep(Block { piece: old[0].piece, index: old[0].begin / BLOCK })
        );

        // The new way, each request is answered: by the block, or by a refusal.
        torrent.message(PeerKey(2), &Message::Choke, at(300));
        assert_eq!(requests(&drain(&mut torrent), 1), [], "the old peer is choking us still");
        torrent.message(PeerKey(1), &Message::Unchoke, at(300));
        let before = requests(&drain(&mut torrent), 1);
        assert!(!before.contains(&fast[1]), "the fast peer owes it still");
        torrent.message(PeerKey(2), &Message::RejectRequest(fast[1]), at(400));
        // A refusal is not answered by asking the same peer again; the block is free for
        // whoever has room next.
        assert_eq!(requests(&drain(&mut torrent), 2), []);
        give(&mut torrent, 1, before[0], at(500));
        give(&mut torrent, 1, before[1], at(510));
        let mut now = 510;
        let mut asked_of_old = Vec::new();
        let answer = |peer, request| {
            if peer == 1 {
                asked_of_old.push(request);
            }
            peer == 1
        };
        serve(&mut torrent, &mut now, answer, |_| None);
        assert!(asked_of_old.contains(&fast[1]));
        assert!(torrent.is_finished());
    }

    #[test]
    fn a_peer_may_say_what_it_will_send_while_it_chokes() {
        let mut torrent = empty();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        torrent.message(PeerKey(1), &Message::HaveAll, at(0));
        drain(&mut torrent);
        torrent.message(PeerKey(1), &Message::AllowedFast(5), at(0));
        torrent.message(PeerKey(1), &Message::AllowedFast(PIECES), at(0));
        let asked = requests(&drain(&mut torrent), 1);
        assert_eq!(asked.len(), 2);
        assert!(asked.iter().all(|request| request.piece == 5));
        assert_eq!(torrent.holdup(at(0)), None);
    }

    #[test]
    fn what_is_asked_of_us() {
        let mut torrent = whole();
        let block = |piece: u32, index: u32| BlockRequest { piece, begin: index * BLOCK, length: BLOCK };
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        torrent.peer_connected(PeerKey(2), OLD, at(0));
        drain(&mut torrent);
        // Not while it is choked: refused to its face if it can be told so, else not answered.
        torrent.message(PeerKey(1), &Message::Request(block(0, 0)), at(0));
        torrent.message(PeerKey(2), &Message::Request(block(0, 0)), at(0));
        assert_eq!(drain(&mut torrent), [Output::Send { peer: PeerKey(1), message: Outgoing::Reject(block(0, 0)) }]);

        // Interested, with a turn free: unchoked at once, not at the next round.
        torrent.message(PeerKey(1), &Message::Interested, at(0));
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Unchoke]);
        for index in 0..BLOCKS {
            torrent.message(PeerKey(1), &Message::Request(block(1, index)), at(0));
            torrent.message(PeerKey(1), &Message::Request(block(2, index)), at(0));
        }
        // The driver is given four at a time; the rest can still be taken back.
        let upload = |piece, index| Output::Upload { peer: PeerKey(1), request: block(piece, index) };
        assert_eq!(drain(&mut torrent), [upload(1, 0), upload(2, 0), upload(1, 1), upload(2, 1)]);
        torrent.message(PeerKey(1), &Message::Cancel(block(1, 2)), at(0));
        torrent.message(PeerKey(1), &Message::Cancel(block(1, 0)), at(0));
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Reject(block(1, 2))], "one was with the driver already");
        torrent.sent(PeerKey(1), block(1, 0), at(10));
        torrent.sent(PeerKey(1), block(2, 0), at(20));
        assert_eq!(drain(&mut torrent), [upload(2, 2), upload(1, 3)]);
        assert_eq!(torrent.uploaded(), 2 * u64::from(BLOCK));

        // What makes no sense is refused: too much at once, past the end, of no piece, and
        // what is waiting already.
        let too_long = BlockRequest { piece: 3, begin: 0, length: BLOCK + 1 };
        let past = BlockRequest { piece: PIECES - 1, begin: BLOCK, length: 101 };
        for request in [too_long, past, block(PIECES, 0), block(2, 3)] {
            torrent.message(PeerKey(1), &Message::Request(request), at(30));
        }
        let refused = said(&drain(&mut torrent), 1);
        assert_eq!(refused, [too_long, past, block(PIECES, 0), block(2, 3)].map(Outgoing::Reject));
        torrent.message(
            PeerKey(1),
            &Message::HashRequest(HashRequest {
                pieces_root: [0; 32],
                base_layer: 0,
                index: 0,
                length: 1,
                proof_layers: 0,
            }),
            at(30),
        );
        assert!(matches!(&said(&drain(&mut torrent), 1)[..], [Outgoing::HashReject(_)]));
    }

    #[test]
    fn a_piece_we_have_not_is_not_given() {
        let mut have = Bitfield::new(PIECES);
        have.set(2, true);
        let mut torrent = Torrent::new(layout(), &have, Config::default());
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        torrent.message(PeerKey(1), &Message::Interested, at(0));
        drain(&mut torrent);
        let block = |piece: u32| BlockRequest { piece, begin: 0, length: BLOCK };
        torrent.message(PeerKey(1), &Message::Request(block(3)), at(0));
        torrent.message(PeerKey(1), &Message::Request(block(2)), at(0));
        let reject = Output::Send { peer: PeerKey(1), message: Outgoing::Reject(block(3)) };
        assert_eq!(drain(&mut torrent), [reject, Output::Upload { peer: PeerKey(1), request: block(2) }]);
    }

    /// Peers `1..=count`, all interested in a torrent that is whole.
    fn wanted_by(count: u32, config: Config) -> Torrent {
        let mut torrent = Torrent::new(layout(), &Bitfield::full(PIECES), config);
        for key in 1..=count {
            torrent.peer_connected(PeerKey(key), FAST, at(0));
            torrent.message(PeerKey(key), &Message::Interested, at(0));
        }
        torrent
    }

    fn unchoked(torrent: &Torrent) -> Vec<u32> {
        torrent.peers.iter().filter(|(_, peer)| !peer.choked_by_us).map(|(key, _)| key.0).collect()
    }

    #[test]
    fn who_is_uploaded_to() {
        let mut torrent = wanted_by(10, Config::default());
        // The first four to ask have the four turns, until the first round.
        assert_eq!(unchoked(&torrent), [1, 2, 3, 4]);
        // Peers 7, 8 and 9 take the most. They are given turns, and one more goes by chance.
        let block = BlockRequest { piece: 0, begin: 0, length: BLOCK };
        let mut lucky = BTreeSet::new();
        for second in 1..=300u64 {
            for (peer, blocks) in [(7, 3), (8, 2), (9, 1)] {
                for _ in 0..blocks {
                    torrent.sent(PeerKey(peer), block, at(second * 1000));
                }
            }
            for peer in 1..=10 {
                torrent.message(PeerKey(peer), &Message::KeepAlive, at(second * 1000));
            }
            torrent.tick(at(second * 1000));
            if second > 20 {
                let turns = unchoked(&torrent);
                assert_eq!(turns.len(), 4, "{turns:?}");
                assert!([7, 8, 9].iter().all(|best| turns.contains(best)), "{turns:?}");
                lucky.extend(turns.into_iter().filter(|peer| ![7, 8, 9].contains(peer)));
            }
        }
        // In five minutes the turn that goes by chance has gone to most of the others.
        assert!(lucky.len() >= 5, "{lucky:?}");
        // One that was choked is told so, and what it was waiting for is refused.
        let outputs = drain(&mut torrent);
        assert!(said(&outputs, 1).contains(&Outgoing::Choke));
    }

    #[test]
    fn a_turn_given_up_is_taken_at_once() {
        let mut torrent = wanted_by(6, Config::default());
        torrent.tick(at(1000));
        let before = unchoked(&torrent);
        assert_eq!(before.len(), 4);
        torrent.peer_closed(PeerKey(before[0]), at(1500));
        torrent.tick(at(2000));
        let after = unchoked(&torrent);
        assert_eq!(after.len(), 4, "{after:?}");
        // And nobody at all is uploaded to with no turns to give.
        let mut miser = wanted_by(3, Config { upload_slots: 0, ..Config::default() });
        miser.tick(at(1000));
        assert_eq!(unchoked(&miser), []);
        // Given turns as it goes, it has that many uploaded to at once, and with
        // fewer again the rest are told so then and not a round later.
        assert_eq!(miser.wanting_of_us(), 3);
        miser.set_upload_slots(2, at(1100));
        let given = unchoked(&miser);
        assert_eq!(given.len(), 2, "{given:?}");
        miser.set_upload_slots(1, at(1200));
        let left = unchoked(&miser);
        assert!(left.len() == 1 && given.contains(&left[0]), "{left:?} of {given:?}");
    }

    #[test]
    fn one_that_gave_a_wrong_piece_and_left_before_it_was_looked_at_is_named_all_the_same() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, OLD, at(0));
        let mut now = 0;
        let mut after = Vec::new();
        'serving: for _ in 0..1000 {
            for output in drain(&mut torrent) {
                match output {
                    Output::Send { peer, message: Outgoing::Request(request) } => {
                        now += 10;
                        give(&mut torrent, peer.0, request, at(now));
                    }
                    // The piece is all here, and the peer goes before it is looked at.
                    Output::Check { piece } => {
                        torrent.peer_closed(PeerKey(1), at(now));
                        torrent.checked(piece, Checked::Bad, at(now));
                        after = drain(&mut torrent);
                        break 'serving;
                    }
                    _ => {}
                }
            }
        }
        assert!(after.contains(&Output::Lied { peer: PeerKey(1) }), "{after:?}");
        assert!(!after.iter().any(|output| matches!(output, Output::Close { .. })), "{after:?}");
    }

    #[test]
    fn a_wrong_piece_from_one_peer_is_that_peers_doing() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, OLD, at(0));
        let mut now = 0;
        let failed = Cell::new(None);
        let wrong = |piece| failed.replace(failed.get().or(Some(piece))).is_none().then_some(Checked::Bad);
        let rest = serve(&mut torrent, &mut now, |_, _| true, wrong);
        let discard = rest.iter().position(|output| matches!(output, Output::Discard { remember: false, .. }));
        let close = rest.iter().position(|output| *output == Output::Close { peer: PeerKey(1), why: Why::Lied });
        assert!(discard.is_some() && close.is_some() && discard < close, "{rest:?}");
        assert_eq!(torrent.peer_count(), 0);
        assert_eq!(torrent.wasted(), u64::from(layout().piece_len(failed.get().unwrap())));
        assert!(!torrent.is_finished());
    }

    #[test]
    fn a_wrong_piece_from_several_is_fetched_from_others_and_then_it_is_known_whose_it_was() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        seed_joins(&mut torrent, 2, FAST, at(0));
        let mut now = 0;
        // Both send their two blocks; whichever piece is whole first is found wrong.
        let bad_piece = Cell::new(None);
        let mut order = Vec::new();
        let rest = serve(
            &mut torrent,
            &mut now,
            |peer, request| {
                order.push((peer, request));
                true
            },
            |piece| bad_piece.replace(bad_piece.get().or(Some(piece))).is_none().then_some(Checked::Bad),
        );
        let bad = bad_piece.get().unwrap();
        // Told to remember it, since there is no saying yet who it was.
        assert!(rest.contains(&Output::Discard { piece: bad, remember: true }), "{rest:?}");
        // Nobody was dropped for it, and the torrent could not be finished: the piece is
        // only to be had from the two that had a part in it, and of those one alone is
        // asked, so that there is no doubt the second time.
        assert!(!rest.iter().any(|output| matches!(output, Output::Close { why: Why::Lied, .. })));
        let of_bad: Vec<u32> =
            order.iter().filter(|(_, request)| request.piece == bad).map(|(peer, _)| *peer).collect();
        let (first, again) = of_bad.split_at(BLOCKS as usize);
        assert!(first.contains(&1) && first.contains(&2), "{first:?}");
        assert!(again.len() == BLOCKS as usize && again.iter().all(|peer| *peer == again[0]), "{again:?}");
        assert!(torrent.is_finished());
    }

    /// Two peers that let us ask and have everything, and of every piece who sent each
    /// block the first time, with the piece that was found wrong. One of the two lied:
    /// when that piece comes right, its blocks are not what they were.
    struct TwoAndALie {
        liar: u32,
        first: RefCell<BTreeMap<u32, Vec<(u32, u32)>>>,
        bad_piece: Cell<Option<u32>>,
    }

    impl TwoAndALie {
        fn new(liar: u32) -> TwoAndALie {
            TwoAndALie { liar, first: RefCell::default(), bad_piece: Cell::new(None) }
        }

        fn sent(&self, peer: u32, request: BlockRequest) {
            self.first.borrow_mut().entry(request.piece).or_default().push((request.begin / BLOCK, peer));
        }

        /// The first whole piece that is of peers 1 and 2 and nobody else is wrong.
        fn wrong(&self, piece: u32) -> Option<Checked> {
            let first = self.first.borrow();
            let senders = &first[&piece][..layout().blocks_in(piece) as usize];
            match self.bad_piece.get() {
                None => {
                    let of = |peer: u32| senders.iter().any(|(_, from)| *from == peer);
                    (of(1) && of(2) && !of(3)).then(|| {
                        self.bad_piece.set(Some(piece));
                        Checked::Bad
                    })
                }
                Some(bad) if bad == piece => {
                    let differed =
                        senders.iter().filter(|(_, peer)| *peer == self.liar).map(|(block, _)| *block).collect();
                    Some(Checked::Good { differed })
                }
                Some(_) => None,
            }
        }

        /// Who sent the blocks of the wrong piece after the first time.
        fn again(&self) -> Vec<u32> {
            let bad = self.bad_piece.get().unwrap();
            self.first.borrow()[&bad][layout().blocks_in(bad) as usize..].iter().map(|(_, peer)| *peer).collect()
        }
    }

    fn lied(outputs: &[Output]) -> Vec<u32> {
        let lied = |output: &Output| match output {
            Output::Close { peer, why: Why::Lied } => Some(peer.0),
            _ => None,
        };
        outputs.iter().filter_map(lied).collect()
    }

    #[test]
    fn the_blocks_that_differ_name_the_liar() {
        let mut torrent = empty();
        for peer in 1..=3 {
            seed_joins(&mut torrent, peer, FAST, at(0));
        }
        let mut now = 0;
        let lie = TwoAndALie::new(2);
        let answer = |peer: u32, request: BlockRequest| {
            lie.sent(peer, request);
            true
        };
        let rest = serve(&mut torrent, &mut now, answer, |piece| lie.wrong(piece));
        let bad = lie.bad_piece.get().unwrap();
        assert!(rest.contains(&Output::Discard { piece: bad, remember: true }));
        // The second time it was fetched by the peer that had no part in the first, and
        // when it came right it was known which of the two had lied.
        assert_eq!(lie.again(), [3; BLOCKS as usize]);
        assert_eq!(lied(&rest), [2]);
        assert!(torrent.is_finished());
    }

    #[test]
    fn one_that_had_no_part_and_does_not_let_us_ask_keeps_nobody_waiting() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        seed_joins(&mut torrent, 2, FAST, at(0));
        // A third has everything too, and chokes us from first to last.
        torrent.peer_connected(PeerKey(3), FAST, at(0));
        torrent.message(PeerKey(3), &Message::HaveAll, at(0));
        let mut now = 0;
        let lie = TwoAndALie::new(2);
        let answer = |peer: u32, request: BlockRequest| {
            lie.sent(peer, request);
            true
        };
        let rest = serve(&mut torrent, &mut now, answer, |piece| lie.wrong(piece));
        // The piece is not kept for the third: one of the two fetches it alone.
        let again = lie.again();
        assert!(again.len() == BLOCKS as usize && again.iter().all(|peer| *peer == again[0]), "{again:?}");
        assert_eq!(lied(&rest), [2]);
        assert!(torrent.is_finished());
    }

    #[test]
    fn one_that_sends_a_block_of_it_and_goes_quiet_is_not_found_beside_another_again() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        seed_joins(&mut torrent, 2, FAST, at(0));
        let mut now = 0;
        let lie = TwoAndALie::new(1);
        // Peer 1 lied, and is the one asked for the piece again, alone. It sends one block
        // of it and no more.
        let mut alone = 0;
        let mut answer = |peer: u32, request: BlockRequest| {
            if lie.bad_piece.get() == Some(request.piece) && peer == 1 {
                alone += 1;
                if alone > 1 {
                    return false;
                }
            }
            lie.sent(peer, request);
            true
        };
        let mut rest = Vec::new();
        // Time passes with nothing to do while it is waited for; then it is the other's.
        for _ in 0..200 {
            rest.extend(serve(&mut torrent, &mut now, &mut answer, |piece| lie.wrong(piece)));
            now += 1000;
            torrent.tick(at(now));
        }
        let bad = lie.bad_piece.get().unwrap();
        // What it sent is let go, and the piece is all the other's: it comes right, and
        // it is known who lied. With that block kept the piece would be of the two again.
        let let_go = |output: &Output| matches!(output, Output::DiscardBlocks { piece, blocks } if *piece == bad && blocks.len() == 1);
        assert!(rest.iter().any(let_go), "{rest:?}");
        let again = lie.again();
        assert_eq!((again[0], &again[1..]), (1, &[2; BLOCKS as usize][..]));
        assert_eq!(lied(&rest), [1]);
        assert!(torrent.is_finished());
    }

    #[test]
    fn only_what_was_asked_of_a_peer_is_taken_from_it() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        let asked = requests(&drain(&mut torrent), 1);
        assert_eq!(asked.len(), 2);
        // A block of a piece it was asked nothing of, and another of the piece it was.
        let elsewhere = (0..PIECES).find(|piece| asked.iter().all(|asked| asked.piece != *piece)).unwrap();
        let beside =
            (0..BLOCKS).map(|index| index * BLOCK).find(|begin| asked.iter().all(|asked| asked.begin != *begin));
        let unasked = [
            BlockRequest { piece: elsewhere, begin: 0, length: BLOCK },
            BlockRequest { piece: asked[0].piece, begin: beside.unwrap(), length: BLOCK },
        ];
        for block in unasked {
            assert_eq!(give(&mut torrent, 1, block, at(10)), Verdict::Done);
        }
        assert_eq!((torrent.downloaded(), torrent.wasted()), (0, 2 * u64::from(BLOCK)));
        assert_eq!(torrent.picker().senders(elsewhere), []);
        assert_eq!(drain(&mut torrent), []);
        // What was asked of it and taken back when it went quiet is taken, if it comes.
        for second in 1..=31 {
            torrent.tick(at(second * 1000));
        }
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Cancel(asked[1])]);
        assert!(matches!(give(&mut torrent, 1, asked[1], at(31_500)), Verdict::Keep(_)));
        assert_eq!(give(&mut torrent, 1, asked[1], at(31_600)), Verdict::Done);
        assert_eq!(torrent.downloaded(), u64::from(BLOCK));
        // The one block it was left with comes too, and it is asked again as before. The
        // torrent is whole in the end, with what was not taken fetched as any other.
        assert!(matches!(give(&mut torrent, 1, asked[0], at(31_700)), Verdict::Keep(_)));
        let mut now = 32_000;
        serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert!(torrent.is_finished());
    }

    #[test]
    fn a_turn_is_not_kept_by_one_that_wants_nothing() {
        let mut torrent = wanted_by(4, Config::default());
        assert_eq!(unchoked(&torrent), [1, 2, 3, 4]);
        drain(&mut torrent);
        // One after another they want nothing any more, and others come that do.
        for key in 1..=4 {
            torrent.message(PeerKey(key), &Message::NotInterested, at(100));
            assert_eq!(said(&drain(&mut torrent), key), [Outgoing::Choke]);
            torrent.peer_connected(PeerKey(key + 10), FAST, at(100));
            torrent.message(PeerKey(key + 10), &Message::Interested, at(100));
        }
        assert_eq!(unchoked(&torrent), [11, 12, 13, 14]);
        // Wanting something again does not make a fifth turn, however often it is said.
        for _ in 0..3 {
            for key in 1..=4 {
                torrent.message(PeerKey(key), &Message::Interested, at(200));
                torrent.message(PeerKey(key), &Message::NotInterested, at(200));
                torrent.message(PeerKey(key), &Message::Interested, at(200));
            }
        }
        assert_eq!(unchoked(&torrent), [11, 12, 13, 14]);
        // And one without a turn is given nothing.
        drain(&mut torrent);
        let block = BlockRequest { piece: 0, begin: 0, length: BLOCK };
        torrent.message(PeerKey(1), &Message::Request(block), at(300));
        assert_eq!(drain(&mut torrent), [Output::Send { peer: PeerKey(1), message: Outgoing::Reject(block) }]);
        // The round that comes changes nothing of how many there are.
        torrent.tick(at(1000));
        assert_eq!(unchoked(&torrent).len(), 4);
    }

    /// A torrent of one file of so many pieces, by what it says they are to hash to: the
    /// hashes, and the root they come to.
    fn of_pieces(pieces: u64, piece_length: u32) -> (Arc<Info>, Vec<Sha256Digest>, FileTree) {
        use crate::{bencode::Item, hash::sha256, metainfo};
        let layer: Vec<Sha256Digest> = (0..pieces).map(|piece| sha256(&piece.to_be_bytes())).collect();
        let tree = FileTree::over_pieces(layer.clone(), piece_length / BLOCK).unwrap();
        let length = Item::from((pieces * u64::from(piece_length)) as i64);
        let leaf = Item::dict([("length", length), ("pieces root", Item::from(&tree.root().0[..]))]);
        let written = Item::dict([
            ("file tree", Item::dict([("one", Item::dict([("", leaf)]))])),
            ("meta version", Item::from(2i64)),
            ("name", Item::from("one")),
            ("piece length", Item::from(piece_length)),
        ]);
        let mut info = Info::from_bytes(&written.encode(), &metainfo::Limits::default()).unwrap().0;
        info.v2_pieces = Some(layer.iter().map(|sum| metainfo::V2Piece { sum: *sum, alone: false }).collect());
        (Arc::new(info), layer, tree)
    }

    #[test]
    fn the_hashes_of_blocks_are_made_of_pieces_read_for_whoever_asks_a_few_at_a_time() {
        use crate::{
            make::{Maker, Plan},
            merkle, metainfo,
        };
        // Pieces of four blocks. A file of four pieces, two blocks and a hundred bytes
        // of a fifth; and one of three blocks, which is one piece.
        let content: Vec<u8> = (0..(18 + 3) * BLOCK as usize + 100).map(|at| (at * 31 % 251) as u8).collect();
        let (a, b) = content.split_at(18 * BLOCK as usize + 100);
        // And a third, which is the first again by another name.
        let content = [a, b, a].concat();
        let file = |name: &str, of: &[u8]| (vec![name.to_owned()], of.len() as u64);
        let plan = Plan {
            name: "two".to_owned(),
            files: vec![file("a", a), file("b", b), file("c", a)],
            piece_length: 4 * BLOCK,
            second_version: true,
            ..Plan::default()
        };
        let mut maker = Maker::new(plan, &metainfo::Limits::default()).unwrap();
        maker.feed(&content).unwrap();
        let info = Arc::new(maker.finish().unwrap().1.info);
        let (of_a, of_b) = (merkle::leaves_of(a), merkle::leaves_of(b));
        let (root_a, root_b) = (info.files[0].pieces_root.unwrap(), info.files[1].pieces_root.unwrap());
        let having = |have: Bitfield| {
            let mut torrent = Torrent::new(Arc::new(info.layout.clone()), &have, Config::default());
            torrent.give_hashes(info.clone());
            for peer in 1..=4 {
                torrent.peer_connected(PeerKey(peer), FAST, at(0));
            }
            drain(&mut torrent);
            torrent
        };
        let mut torrent = having(Bitfield::full(11));
        let asking = |root: Sha256Digest, index, length, proof_layers| HashRequest {
            pieces_root: root.0,
            base_layer: 0,
            index,
            length,
            proof_layers,
        };
        let ask = |torrent: &mut Torrent, peer: u32, request: HashRequest, now: Time| {
            torrent.message(PeerKey(peer), &Message::HashRequest(request), now);
            let mut answers = drain(torrent);
            assert_eq!(answers.len(), 1, "{answers:?}");
            answers.remove(0)
        };
        let no = |peer: u32, request: HashRequest| Output::Send {
            peer: PeerKey(peer),
            message: Outgoing::HashReject(request),
        };
        // What is given with the hashes of the blocks of the pieces that were read
        // comes to the root, and is those of the blocks asked for.
        let given = |torrent: &mut Torrent, peer: u32, request: HashRequest, leaves: &[Sha256Digest], now: Time| {
            torrent.give_leaves(PeerKey(peer), request, Some(leaves.to_vec()), now);
            let mut answers = said(&drain(torrent), peer);
            assert_eq!(answers.len(), 1);
            let Outgoing::Hashes { request: answered, hashes } = answers.remove(0) else { panic!("told no") };
            assert_eq!(answered, request);
            let hashes: Vec<Sha256Digest> = hashes.as_chunks::<32>().0.iter().map(|hash| Sha256Digest(*hash)).collect();
            let (asked, proof) = hashes.split_at(request.length as usize);
            let (root, height) = if request.pieces_root == root_a.0 { (root_a, 5) } else { (root_b, 2) };
            assert!(merkle::verify_hashes(&root, height, 0, request.index, asked, proof));
            asked.to_vec()
        };
        // The file's tree is five layers high: a piece of it, all the way to the root.
        let piece = asking(root_a, 4, 4, 4);
        let read = Output::Leaves { peer: PeerKey(1), request: piece, pieces: 1..2 };
        assert_eq!(ask(&mut torrent, 1, piece, at(0)), read);
        assert_eq!(given(&mut torrent, 1, piece, &of_a[4..8], at(0)), of_a[4..8]);
        // Two blocks of a piece: all of the piece is read, which proves them.
        let two = asking(root_a, 6, 2, 4);
        assert_eq!(
            ask(&mut torrent, 1, two, at(1000)),
            Output::Leaves { peer: PeerKey(1), request: two, pieces: 1..2 }
        );
        assert_eq!(given(&mut torrent, 1, two, &of_a[4..8], at(1000)), of_a[6..8]);
        // Two pieces at once; and the last, which is three blocks and no more.
        let pieces = asking(root_a, 8, 8, 4);
        let read = Output::Leaves { peer: PeerKey(1), request: pieces, pieces: 2..4 };
        assert_eq!(ask(&mut torrent, 1, pieces, at(2000)), read);
        assert_eq!(given(&mut torrent, 1, pieces, &of_a[8..16], at(2000)), of_a[8..16]);
        let last = asking(root_a, 16, 4, 4);
        assert_eq!(
            ask(&mut torrent, 1, last, at(3000)),
            Output::Leaves { peer: PeerKey(1), request: last, pieces: 4..5 }
        );
        let asked = given(&mut torrent, 1, last, &of_a[16..], at(3000));
        assert_eq!((&asked[..3], asked[3]), (&of_a[16..], merkle::pad_hash(0)));
        // The file that is one piece: its tree is over its own three blocks.
        let alone = asking(root_b, 0, 4, 1);
        assert_eq!(
            ask(&mut torrent, 1, alone, at(4000)),
            Output::Leaves { peer: PeerKey(1), request: alone, pieces: 5..6 }
        );
        let asked = given(&mut torrent, 1, alone, &of_b, at(4000));
        assert_eq!((&asked[..3], asked[3]), (&of_b[..], merkle::pad_hash(0)));

        // Not past the end of the file, nor as nobody may ask.
        for none in
            [asking(root_a, 20, 4, 0), asking(root_a, 2, 4, 0), asking(root_a, 0, 4, 5), asking(root_b, 4, 4, 0)]
        {
            assert_eq!(ask(&mut torrent, 1, none, at(5000)), no(1, none));
        }
        // One at a time for one peer, and nothing more of any hashes in the second it
        // asked in, answered or not; for two at once in all.
        assert!(matches!(ask(&mut torrent, 1, piece, at(6000)), Output::Leaves { .. }));
        assert_eq!(ask(&mut torrent, 1, two, at(6500)), no(1, two));
        assert!(matches!(ask(&mut torrent, 2, piece, at(6500)), Output::Leaves { .. }));
        assert_eq!(ask(&mut torrent, 3, piece, at(6500)), no(3, piece));
        given(&mut torrent, 1, piece, &of_a[4..8], at(6600));
        let of_a_piece = HashRequest { base_layer: 2, ..asking(root_a, 0, 2, 0) };
        assert_eq!(ask(&mut torrent, 1, of_a_piece, at(6900)), no(1, of_a_piece));
        let answer = ask(&mut torrent, 1, of_a_piece, at(7000));
        assert!(matches!(answer, Output::Send { message: Outgoing::Hashes { .. }, .. }));
        assert!(matches!(ask(&mut torrent, 3, piece, at(7000)), Output::Leaves { .. }));
        // One that went before its pieces were read is told nothing, and another has
        // its turn; one whose pieces could not be read, or were not all read, is told no.
        torrent.peer_closed(PeerKey(2), at(8000));
        drain(&mut torrent);
        torrent.give_leaves(PeerKey(2), piece, Some(of_a[4..8].to_vec()), at(8000));
        assert_eq!(drain(&mut torrent), []);
        assert!(matches!(ask(&mut torrent, 4, piece, at(8000)), Output::Leaves { .. }));
        torrent.give_leaves(PeerKey(3), piece, None, at(8000));
        torrent.give_leaves(PeerKey(4), piece, Some(of_a[4..7].to_vec()), at(8000));
        assert_eq!(drain(&mut torrent), [no(3, piece), no(4, piece)]);

        // Of pieces that are not here nobody is given anything: but of a file that is
        // here twice, from whichever has them, and it is the same answer.
        let mut have = Bitfield::full(11);
        have.set(1, false);
        let mut torrent = having(have.clone());
        let read = Output::Leaves { peer: PeerKey(1), request: piece, pieces: 7..8 };
        assert_eq!(ask(&mut torrent, 1, piece, at(0)), read);
        assert_eq!(given(&mut torrent, 1, piece, &of_a[4..8], at(0)), of_a[4..8]);
        have.set(7, false);
        let mut torrent = having(have);
        assert_eq!(ask(&mut torrent, 1, piece, at(0)), no(1, piece));
        assert_eq!(ask(&mut torrent, 1, asking(root_a, 0, 8, 4), at(0)), no(1, asking(root_a, 0, 8, 4)));
        assert!(matches!(ask(&mut torrent, 1, asking(root_a, 8, 4, 4), at(0)), Output::Leaves { .. }));

        // No more is read for one answer than sixteen megabytes: a piece of that, of
        // which half is asked for, and not one of twice that.
        for (blocks, read) in [(1024, true), (2048, false)] {
            let (info, _, tree) = of_pieces(3, blocks * BLOCK);
            let mut torrent = Torrent::new(Arc::new(info.layout.clone()), &Bitfield::full(3), Config::default());
            torrent.give_hashes(info);
            torrent.peer_connected(PeerKey(1), FAST, at(0));
            drain(&mut torrent);
            let half = asking(tree.root(), 512, 512, 0);
            assert_eq!(matches!(ask(&mut torrent, 1, half, at(0)), Output::Leaves { .. }), read, "{blocks}");
        }
    }

    #[test]
    fn the_hashes_of_a_files_pieces_are_given_to_whoever_asks_and_no_oftener_than_may_be() {
        use crate::merkle;
        // A file of five pieces of two blocks: its tree is four layers high, and the
        // hashes of its pieces are the layer one above the leaves.
        let (info, layer, tree) = of_pieces(5, 2 * BLOCK);
        let root = tree.root();
        let asking = |base_layer, index, length, proof_layers| HashRequest {
            pieces_root: root.0,
            base_layer,
            index,
            length,
            proof_layers,
        };
        let mut torrent = whole();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        drain(&mut torrent);
        let ask = |torrent: &mut Torrent, request: HashRequest, now: Time| {
            torrent.message(PeerKey(1), &Message::HashRequest(request), now);
            let mut answers = said(&drain(torrent), 1);
            assert_eq!(answers.len(), 1);
            answers.remove(0)
        };
        // Told no, until the torrent has them to give.
        let all = asking(1, 0, 8, 0);
        assert_eq!(ask(&mut torrent, all, at(0)), Outgoing::HashReject(all));
        torrent.give_hashes(info);

        // All of the layer, filled up with what stands for no piece: it proves itself.
        let proved = |answer: Outgoing, request: HashRequest, root: Sha256Digest, height: u32| {
            let Outgoing::Hashes { request: answered, hashes } = answer else { panic!("{answer:?}") };
            assert_eq!(answered, request);
            let hashes: Vec<Sha256Digest> = hashes.as_chunks::<32>().0.iter().map(|hash| Sha256Digest(*hash)).collect();
            let (asked, proof) = hashes.split_at(request.length as usize);
            assert!(merkle::verify_hashes(&root, height, request.base_layer, request.index, asked, proof));
            asked.to_vec()
        };
        let given = proved(ask(&mut torrent, all, at(0)), all, root, 4);
        assert_eq!((&given[..5], given[5]), (&layer[..], merkle::pad_hash(1)));
        // Two of it, with the two above that prove them.
        let some = asking(1, 2, 2, 2);
        assert_eq!(proved(ask(&mut torrent, some, at(0)), some, root, 4), layer[2..4]);
        // Not of another file, nor what is asked for as nobody may, of pieces or
        // of blocks.
        let other = HashRequest { pieces_root: [9; 32], ..all };
        for none in [other, asking(0, 0, 2, 4), asking(0, 10, 2, 0), asking(1, 1, 2, 2), asking(1, 0, 8, 3)] {
            assert_eq!(ask(&mut torrent, none, at(0)), Outgoing::HashReject(none));
        }
        // Looked for so many times a second and no more, found or not; another peer
        // is not held to what this one asked, and this one is answered again when the
        // second has gone.
        for asked in 0..HASHES_A_SECOND {
            let request = if asked % 2 == 0 { some } else { other };
            let answer = ask(&mut torrent, request, at(5000 + u64::from(asked)));
            assert_eq!(matches!(answer, Outgoing::Hashes { .. }), asked % 2 == 0);
        }
        assert_eq!(ask(&mut torrent, some, at(5999)), Outgoing::HashReject(some));
        torrent.peer_connected(PeerKey(2), FAST, at(5999));
        torrent.message(PeerKey(2), &Message::HashRequest(some), at(5999));
        assert!(matches!(said(&drain(&mut torrent), 2).last(), Some(Outgoing::Hashes { .. })));
        proved(ask(&mut torrent, some, at(6000)), some, root, 4);

        // A file of more pieces than a tree is made of between two messages: nobody is
        // told anything of it until its tree is given, made wherever there was time.
        let (info, layer, tree) = of_pieces(GROWN_AT_ONCE as u64 + 1, BLOCK);
        let (root, height) = (tree.root(), tree.height());
        let mut torrent = whole();
        torrent.peer_connected(PeerKey(1), FAST, at(0));
        drain(&mut torrent);
        torrent.give_hashes(info);
        let last = HashRequest { pieces_root: root.0, base_layer: 0, index: 65_536, length: 2, proof_layers: 16 };
        let wrongly = HashRequest { index: 65_537, ..last };
        assert_eq!((height, ask(&mut torrent, wrongly, at(0))), (17, Outgoing::HashReject(wrongly)));
        // The tree is asked for once, whoever asks and however often, and those that
        // asked are answered when it is there: but for one that has gone since.
        torrent.peer_connected(PeerKey(2), FAST, at(0));
        torrent.peer_connected(PeerKey(3), FAST, at(0));
        drain(&mut torrent);
        for peer in [1, 2, 3, 1] {
            torrent.message(PeerKey(peer), &Message::HashRequest(last), at(0));
        }
        assert_eq!(drain(&mut torrent), [Output::Grow { pieces_root: root }]);
        torrent.peer_closed(PeerKey(3), at(0));
        drain(&mut torrent);
        torrent.give_tree(root, Some(tree), at(1));
        let answers = drain(&mut torrent);
        assert_eq!((said(&answers, 1).len(), said(&answers, 2).len(), answers.len()), (2, 1, 3));
        let given = proved(said(&answers, 2).remove(0), last, root, 17);
        assert_eq!(given, [layer[65_536], merkle::pad_hash(0)]);
        // And from then on at once.
        proved(ask(&mut torrent, last, at(1)), last, root, 17);

        // No more wait than so many, of all that ask; and all are told no, if no tree
        // could be made, and it is asked for again by the next.
        let (info, _, tree) = of_pieces(GROWN_AT_ONCE as u64 + 1, BLOCK);
        let mut torrent = whole();
        torrent.give_hashes(info);
        let peers = WAIT_FOR_A_TREE as u32 / 8 + 1;
        for peer in 0..peers {
            torrent.peer_connected(PeerKey(peer), FAST, at(0));
            drain(&mut torrent);
            for asked in 0..8 {
                torrent.message(PeerKey(peer), &Message::HashRequest(last), at(0));
                let answers = drain(&mut torrent);
                match (peer, asked) {
                    (0, 0) => assert_eq!(answers, [Output::Grow { pieces_root: root }]),
                    _ if peer + 1 < peers => assert_eq!(answers, []),
                    _ => assert_eq!(said(&answers, peer), [Outgoing::HashReject(last)]),
                }
            }
        }
        torrent.give_tree(root, None, at(1));
        let answers = drain(&mut torrent);
        assert_eq!(answers.len(), WAIT_FOR_A_TREE);
        assert!(answers.iter().all(|answer| matches!(answer, Output::Send { message: Outgoing::HashReject(_), .. })));
        torrent.message(PeerKey(0), &Message::HashRequest(last), at(2000));
        assert_eq!(drain(&mut torrent), [Output::Grow { pieces_root: root }]);
        torrent.give_tree(root, Some(tree), at(2001));
        assert!(matches!(said(&drain(&mut torrent), 0)[..], [Outgoing::Hashes { .. }]));
    }

    #[test]
    fn a_piece_found_wrong_is_kept_until_a_peer_says_which_of_its_blocks_are() {
        use crate::{
            make::{Maker, Plan},
            merkle, metainfo,
        };
        // Pieces of four blocks: a file of two of them, and one of three blocks, which
        // is one piece.
        let content: Vec<u8> = (0..11 * BLOCK as usize).map(|at| (at * 31 % 251) as u8).collect();
        let (a, b) = content.split_at(8 * BLOCK as usize);
        let file = |name: &str, of: &[u8]| (vec![name.to_owned()], of.len() as u64);
        let plan = Plan {
            name: "two".to_owned(),
            files: vec![file("a", a), file("b", b)],
            piece_length: 4 * BLOCK,
            second_version: true,
            ..Plan::default()
        };
        let mut maker = Maker::new(plan, &metainfo::Limits::default()).unwrap();
        maker.feed(&content).unwrap();
        let info = Arc::new(maker.finish().unwrap().1.info);
        let (of_a, of_b) = (merkle::leaves_of(a), merkle::leaves_of(b));
        let (root_a, root_b) = (info.files[0].pieces_root.unwrap(), info.files[1].pieces_root.unwrap());
        // Five that have it all; and the piece asked about is found wrong the first
        // time, by what its blocks hash to, of which the second is not what it is to be.
        let fetching = |peers: u32, wrong: u32, of: &[Sha256Digest]| {
            let mut torrent = Torrent::new(Arc::new(info.layout.clone()), &Bitfield::new(3), Config::default());
            torrent.give_hashes(info.clone());
            for peer in 1..=peers {
                torrent.peer_connected(PeerKey(peer), FAST, at(0));
                torrent.message(PeerKey(peer), &Message::HaveAll, at(0));
                torrent.message(PeerKey(peer), &Message::Unchoke, at(0));
            }
            // And a web server, which has it all and is asked for none of it here: it
            // would be the first asked what the blocks hash to, if it were a peer.
            torrent.peer_connected(PeerKey(0), Hello { server: true, ..FAST }, at(0));
            torrent.message(PeerKey(0), &Message::HaveAll, at(0));
            let (mut now, mut ours) = (0, of.to_vec());
            ours[1] = Sha256Digest([7; 32]);
            let mut found = Some(Checked::BadOf(ours));
            let rest = serve(&mut torrent, &mut now, |_, _| true, |piece| found.take_if(|_| piece == wrong));
            // Whom each block of it came from, while it is kept.
            let from: Vec<u32> = torrent.picker.senders(wrong).iter().flatten().map(|key| key.0).collect();
            (torrent, now, rest, from)
        };
        let asked = |outputs: &[Output]| -> Vec<(u32, HashRequest)> {
            let of = |output: &Output| match output {
                Output::Send { peer, message: Outgoing::HashRequest(request) } => Some((peer.0, *request)),
                _ => None,
            };
            outputs.iter().filter_map(of).collect()
        };
        let let_go = |outputs: &[Output]| outputs.iter().any(|output| matches!(output, Output::Discard { .. }));
        let wire = |hashes: &[Sha256Digest]| -> Vec<u8> { hashes.iter().flat_map(|hash| hash.0).collect() };

        // All the blocks of the piece are asked for at once, with nothing above them:
        // the piece's own hash is what they come to. Of one that sent none of it.
        let (mut torrent, now, rest, from) = fetching(5, 0, &of_a[..4]);
        let request = HashRequest { pieces_root: root_a.0, base_layer: 0, index: 0, length: 4, proof_layers: 0 };
        let [(first, of)] = asked(&rest)[..] else { panic!("{rest:?}") };
        assert!(of == request && !from.contains(&first) && !let_go(&rest) && !torrent.is_finished());
        // What nobody asked for is nothing, from whoever: nor what was asked for, from another.
        let right = wire(&of_a[..4]);
        torrent.message(PeerKey(from[0]), &Message::Hashes { request, hashes: &right }, at(now));
        let other = HashRequest { index: 4, ..request };
        torrent.message(PeerKey(first), &Message::Hashes { request: other, hashes: &right }, at(now));
        assert_eq!(drain(&mut torrent), []);
        // One that says no, and another is asked; whose hashes do not come to what the
        // piece hashes to, and say nothing; and the third's do.
        torrent.message(PeerKey(first), &Message::HashReject(request), at(now));
        let [(second, of)] = asked(&drain(&mut torrent))[..] else { panic!() };
        assert!(of == request && second != first && !from.contains(&second));
        torrent.message(PeerKey(second), &Message::Hashes { request, hashes: &wire(&of_a[4..8]) }, at(now));
        let [(third, of)] = asked(&drain(&mut torrent))[..] else { panic!() };
        assert!(of == request && ![first, second].contains(&third) && ![first, second, third].contains(&0));
        let wasted = torrent.wasted();
        torrent.message(PeerKey(third), &Message::Hashes { request, hashes: &right }, at(now));
        // The one block is let go, and whoever sent it; and it comes from another.
        // That it is let go is said before anything else to one that asks so: before
        // the block that comes in its place is kept. The piece is kept until it is right.
        assert_eq!(torrent.wasted() - wasted, u64::from(BLOCK));
        assert_eq!(torrent.poll_let_go(), Some(Output::DiscardBlocks { piece: 0, blocks: vec![1] }));
        assert!(torrent.poll_let_go().is_none() && torrent.mending.contains(&0));
        let mut later = now;
        let rest = serve(&mut torrent, &mut later, |_, _| true, |_| None);
        assert!(!let_go(&rest) && torrent.mending.is_empty());
        let lied = |output: &&Output| matches!(output, Output::Close { why: Why::Lied, .. });
        let liar = Output::Close { peer: PeerKey(from[1]), why: Why::Lied };
        assert_eq!(rest.iter().filter(lied).collect::<Vec<_>>(), [&liar]);
        assert!(torrent.is_finished());

        // One that says nothing for ten seconds, one that goes, and a third that says
        // nothing either: and wrong is all that is known of the piece.
        let (mut torrent, mut now, rest, _) = fetching(5, 0, &of_a[..4]);
        let [(first, _)] = asked(&rest)[..] else { panic!("{rest:?}") };
        // While nothing is read from anybody, by no doing of theirs, one that owes a
        // block is not late: what it said may wait behind the block.
        torrent.peers.get_mut(&PeerKey(first)).unwrap().owed.push_back(Block { piece: 1, index: 0 });
        for _ in 0..15 {
            now += 1000;
            torrent.not_read(at(now));
            torrent.tick(at(now));
            assert_eq!(asked(&drain(&mut torrent)), []);
        }
        let mut waited = |torrent: &mut Torrent, unread: bool, until: &dyn Fn(&[Output]) -> bool| {
            (1..=12).find(|_| {
                now += 1000;
                if unread {
                    torrent.not_read(at(now));
                }
                torrent.tick(at(now));
                until(&drain(torrent))
            })
        };
        let seconds = waited(&mut torrent, false, &|outputs| !asked(outputs).is_empty());
        assert!(seconds.is_some_and(|seconds| seconds >= 9), "{seconds:?}");
        // One that owes none is read from as ever, and is late in ten seconds.
        let second = torrent.doubts[&0].asked;
        assert!(second != PeerKey(first));
        let seconds = waited(&mut torrent, true, &|outputs| !asked(outputs).is_empty());
        assert!(seconds.is_some_and(|seconds| (9..=10).contains(&seconds)), "{seconds:?}");
        // And one that goes is waited for no more: it was the third, and wrong is all
        // that is known of the piece.
        let third = torrent.doubts[&0].asked;
        let wasted = torrent.wasted();
        torrent.peer_closed(third, at(0));
        assert_eq!(waited(&mut torrent, false, &|outputs| let_go(outputs)), Some(1));
        assert!(torrent.doubts.is_empty() && torrent.poll_let_go().is_none());
        assert_eq!(torrent.wasted() - wasted, u64::from(4 * BLOCK));

        // A piece in doubt that is wanted no more is let go, and nobody asked again.
        let (mut torrent, now, _, _) = fetching(5, 0, &of_a[..4]);
        torrent.set_priorities(&[SKIP, crate::picker::NORMAL, crate::picker::NORMAL], at(now));
        drain(&mut torrent);
        torrent.tick(at(now + 1000));
        let rest = drain(&mut torrent);
        assert!(let_go(&rest) && asked(&rest).is_empty() && torrent.doubts.is_empty());

        // The one piece of a file is asked about by the file's root, as many hashes as
        // its tree is wide: and those of its blocks alone are an answer.
        let (mut torrent, now, rest, from) = fetching(5, 2, &of_b);
        let request = HashRequest { pieces_root: root_b.0, base_layer: 0, index: 0, length: 4, proof_layers: 0 };
        let [(first, of)] = asked(&rest)[..] else { panic!("{rest:?}") };
        assert_eq!(of, request);
        torrent.message(PeerKey(first), &Message::Hashes { request, hashes: &wire(&of_b) }, at(now));
        let rest = drain(&mut torrent);
        assert!(rest.contains(&Output::DiscardBlocks { piece: 2, blocks: vec![1] }));
        assert!(rest.contains(&Output::Close { peer: PeerKey(from[1]), why: Why::Lied }));

        // A piece that all came from one is that one's doing, and nobody is asked.
        let (torrent, _, rest, _) = fetching(1, 0, &of_a[..4]);
        assert!(asked(&rest).is_empty() && torrent.doubts.is_empty());
        assert!(rest.contains(&Output::Close { peer: PeerKey(1), why: Why::Lied }));
        assert!(rest.contains(&Output::Discard { piece: 0, remember: false }));
    }

    #[test]
    fn a_v2_torrent_names_the_block_and_so_the_peer() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        seed_joins(&mut torrent, 2, FAST, at(0));
        let mut now = 0;
        let sent: RefCell<BTreeMap<(u32, u32), u32>> = RefCell::default();
        let blamed = Cell::new(None);
        let rest = serve(
            &mut torrent,
            &mut now,
            |peer, request| {
                sent.borrow_mut().insert((request.piece, request.begin / BLOCK), peer);
                true
            },
            |piece| {
                blamed.get().is_none().then(|| {
                    blamed.set(Some(sent.borrow()[&(piece, 1)]));
                    Checked::BadBlocks(vec![1])
                })
            },
        );
        let liar = PeerKey(blamed.get().unwrap());
        assert!(rest.contains(&Output::Close { peer: liar, why: Why::Lied }));
        assert!(rest.iter().any(|output| matches!(output, Output::DiscardBlocks { blocks, .. } if *blocks == [1])));
        assert_eq!(torrent.wasted(), u64::from(BLOCK));
        assert!(torrent.is_finished());
    }

    #[test]
    fn a_peer_that_goes_quiet_keeps_one_block_and_then_none() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        let asked = requests(&drain(&mut torrent), 1);
        assert_eq!(asked.len(), 2);
        // Nothing is known of how fast it is: it has half a minute.
        for second in 1..=30 {
            torrent.tick(at(second * 1000));
        }
        assert_eq!(drain(&mut torrent), []);
        torrent.tick(at(31_000));
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Cancel(asked[1])]);
        assert_eq!(torrent.holdup(at(31_000)), Some(Holdup::PeersSilent { peers: 1 }));
        // Another peer is asked for what was taken from it, and for more.
        seed_joins(&mut torrent, 2, FAST, at(31_000));
        let others = requests(&drain(&mut torrent), 2);
        assert!(others.contains(&asked[1]) && !others.contains(&asked[0]), "{others:?}");
        assert_eq!(torrent.holdup(at(31_000)), None);
        for second in 32..=61 {
            torrent.tick(at(second * 1000));
        }
        let outputs = drain(&mut torrent);
        assert!(said(&outputs, 1).contains(&Outgoing::Cancel(asked[0])), "{outputs:?}");
        // It is tried with one block at a time, and when one comes it is back.
        let probe = requests(&outputs, 1);
        assert_eq!(probe.len(), 1);
        give(&mut torrent, 1, probe[0], at(62_000));
        assert!(!requests(&drain(&mut torrent), 1).is_empty());
    }

    #[test]
    fn a_peer_that_says_nothing_at_all_is_gone() {
        let mut torrent = whole();
        torrent.peer_connected(PeerKey(1), OLD, at(0));
        torrent.peer_connected(PeerKey(2), OLD, at(0));
        drain(&mut torrent);
        for second in 1..=239 {
            torrent.tick(at(second * 1000));
            torrent.message(PeerKey(2), &Message::KeepAlive, at(second * 1000));
        }
        // Each was sent a word to keep the connection open, and one of them answered.
        let outputs = drain(&mut torrent);
        assert_eq!(said(&outputs, 1), [Outgoing::KeepAlive, Outgoing::KeepAlive]);
        torrent.tick(at(240_000));
        assert_eq!(drain(&mut torrent), [Output::Close { peer: PeerKey(1), why: Why::Silent }]);
        assert_eq!(torrent.peer_count(), 1);
    }

    #[test]
    fn nobody_is_gone_for_a_silence_while_nothing_was_read_from_anybody() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        // One that was asked for nothing, having nothing: it is read from as ever.
        torrent.peer_connected(PeerKey(2), OLD, at(0));
        let asked = requests(&drain(&mut torrent), 1);
        assert_eq!(asked.len(), 2);
        // Ten minutes of a disk that is behind: what the first sent waits unread, and
        // whatever it said after. It is not gone, nor is a block taken back from it
        // as from one that is late; the other said nothing, and that is its own.
        let mut closed = Vec::new();
        for second in 1..=600 {
            torrent.not_read(at(second * 1000));
            torrent.tick(at(second * 1000));
            let outputs = drain(&mut torrent);
            assert!(said(&outputs, 1).iter().all(|said| !matches!(said, Outgoing::Cancel(_))), "{second}");
            closed.extend(outputs.into_iter().filter(|output| matches!(output, Output::Close { .. })));
        }
        assert_eq!(closed, [Output::Close { peer: PeerKey(2), why: Why::Silent }]);
        assert_eq!(torrent.peer_count(), 1);
        // That over, it has as long as anybody: from then. Half a minute for a block
        // of one nothing is known of, and four minutes to be heard from at all.
        for second in 601..=630 {
            torrent.tick(at(second * 1000));
        }
        assert_eq!(drain(&mut torrent), []);
        torrent.tick(at(631_000));
        assert_eq!(said(&drain(&mut torrent), 1), [Outgoing::Cancel(asked[1])]);
        for second in 632..=839 {
            torrent.tick(at(second * 1000));
        }
        assert_eq!(torrent.peer_count(), 1);
        drain(&mut torrent);
        torrent.tick(at(840_000));
        assert!(drain(&mut torrent).contains(&Output::Close { peer: PeerKey(1), why: Why::Silent }));
    }

    #[test]
    fn a_block_that_comes_twice_is_kept_once() {
        let mut torrent = empty();
        seed_joins(&mut torrent, 1, FAST, at(0));
        let asked = requests(&drain(&mut torrent), 1);
        assert!(matches!(give(&mut torrent, 1, asked[0], at(10)), Verdict::Keep(_)));
        assert_eq!(give(&mut torrent, 1, asked[0], at(20)), Verdict::Done);
        assert_eq!((torrent.downloaded(), torrent.wasted()), (u64::from(BLOCK), u64::from(BLOCK)));
    }

    #[test]
    fn files_not_wanted_are_not_fetched_and_wanting_them_again_starts_it_again() {
        let mut torrent = empty();
        for piece in 2..PIECES {
            torrent.set_priority(piece, crate::picker::SKIP);
        }
        seed_joins(&mut torrent, 1, OLD, at(0));
        let mut now = 0;
        let rest = serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert!(rest.contains(&Output::Finished));
        assert_eq!(torrent.have().count(), 2);
        // Done with what was wanted, and the peer is let go: it has everything, we want nothing.
        assert_eq!(torrent.peer_count(), 0);
        torrent.set_priority(5, crate::picker::NORMAL);
        assert!(!torrent.is_finished());
        seed_joins(&mut torrent, 2, OLD, at(now));
        let rest = serve(&mut torrent, &mut now, |_, _| true, |_| None);
        assert!(rest.contains(&Output::Finished) && torrent.have().get(5));
    }

    struct Chance(u64);

    impl Chance {
        fn below(&mut self, limit: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u32 % limit.max(1)
        }
    }

    /// Whatever peers say, in whatever order, and whatever the driver answers, the torrent
    /// neither falls over nor talks to a peer it has dropped; and when they are all gone
    /// and an honest peer comes, it is finished from that one as if nothing had happened.
    #[test]
    fn whatever_is_said_to_it() {
        let rounds = std::env::var("TORRENT_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(300u64);
        for seed in 1..=rounds {
            let mut chance = Chance(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            // Every other time, with a description to give and peers to tell of.
            let open = seed % 2 == 0;
            let description: Option<Arc<[u8]>> = open.then(|| vec![7u8; 40_000].into());
            let dht_port = open.then_some(6881);
            let config = Config {
                seed,
                exchange: open,
                holepunch: open,
                trust: Trust { this_machine: true },
                description,
                listen_port: Some(6881),
                dht: open,
                dht_port,
                ..Config::default()
            };
            let mut torrent = Torrent::new(layout(), &Bitfield::new(PIECES), config);
            let mut now = 0u64;
            let mut there: BTreeSet<u32> = BTreeSet::new();
            let mut to_check: Vec<u32> = Vec::new();
            let settle = |torrent: &mut Torrent, there: &mut BTreeSet<u32>, to_check: &mut Vec<u32>| {
                for output in drain(torrent) {
                    match output {
                        Output::Send { peer, .. } | Output::Upload { peer, .. } => {
                            assert!(there.contains(&peer.0), "seed {seed}: something for a peer that is not there")
                        }
                        Output::Close { peer, .. } => assert!(there.remove(&peer.0), "seed {seed}: dropped twice"),
                        Output::Check { piece } => to_check.push(piece),
                        _ => {}
                    }
                }
            };
            for _ in 0..600 {
                now += u64::from(chance.below(400));
                let peer = chance.below(6);
                let key = PeerKey(peer);
                let piece = chance.below(PIECES + 1);
                let request = BlockRequest {
                    piece,
                    begin: chance.below(BLOCKS + 1) * if chance.below(20) == 0 { 7 } else { BLOCK },
                    length: if chance.below(10) == 0 { chance.below(2 * BLOCK) } else { BLOCK },
                };
                let bits = vec![chance.below(256) as u8; if chance.below(8) == 0 { 2 } else { 1 }];
                // What a peer says of itself, with the numbers it wants things sent under;
                // and something under one of ours, that is or is not what goes there.
                let reqq = Item::dict([
                    (
                        "m",
                        Item::dict([
                            (UT_HOLEPUNCH, Item::Int(i64::from(chance.below(3)))),
                            (UT_METADATA, Item::Int(3)),
                            (UT_PEX, Item::Int(i64::from(chance.below(3)))),
                        ]),
                    ),
                    ("p", Item::Int(i64::from(chance.below(70_000)))),
                    ("reqq", Item::Int(i64::from(chance.below(5)))),
                ])
                .encode();
                let under = [metadata::OUR_ID, exchange::OUR_ID, punch::OUR_ID, 9][chance.below(4) as usize];
                // Somebody: one of those that may be there, where it came from or
                // where it listens, or nobody at all.
                let port = [0, 6881, 6881, 2000][chance.below(4) as usize];
                let somebody = SocketAddr::from(([10, 0, 0, chance.below(7) as u8], port));
                let about = match chance.below(7) {
                    0 => MetadataMessage::Request { piece: chance.below(5) }.encode(),
                    1 => {
                        let flags = PexFlags(chance.below(32) as u8);
                        crate::wire::PexMessage { added: vec![(somebody, flags)], dropped: vec![somebody] }.encode()
                    }
                    3 => HolepunchMessage::Rendezvous(somebody).encode(),
                    4 => HolepunchMessage::Connect(somebody).encode(),
                    5 => HolepunchMessage::Error { addr: somebody, code: chance.below(6) }.encode(),
                    2 => MetadataMessage::Data { piece: 0, total_size: 9, data: &[1; 9] }.encode(),
                    _ => vec![chance.below(256) as u8; chance.below(40) as usize],
                };
                match chance.below(24) {
                    0 => {
                        let from = SocketAddr::from(([10, 0, 0, peer as u8], 6881));
                        let hello = Hello {
                            fast: chance.below(2) == 0,
                            extended: chance.below(2) == 0,
                            addr: (chance.below(3) > 0).then_some(from),
                            dialed: chance.below(2) == 0,
                            dht: chance.below(2) == 0,
                            utp: chance.below(2) == 0,
                            told_nothing: false,
                            server: false,
                        };
                        torrent.peer_connected(key, hello, at(now));
                        there.insert(peer);
                    }
                    1 => {
                        torrent.peer_closed(key, at(now));
                        there.remove(&peer);
                    }
                    2 => {
                        // Now and then it is held to a speed, or to another, or to none.
                        if chance.below(6) == 0 {
                            torrent.set_download_limit(limit::Rate::new(chance.below(4) * 20_000), at(now));
                        }
                        // And now and then other pieces are wanted, or none, or more than there are.
                        if chance.below(6) == 0 {
                            let wanted: Vec<u8> =
                                (0..chance.below(PIECES + 3)).map(|_| chance.below(9) as u8).collect();
                            torrent.set_priorities(&wanted, at(now));
                        }
                        torrent.tick(at(now))
                    }
                    3 => {
                        if let Some(piece) = to_check.pop() {
                            let result = match chance.below(5) {
                                0 => Checked::Bad,
                                1 => Checked::BadBlocks(vec![chance.below(BLOCKS + 1)]),
                                2 => Checked::BadOf(vec![Sha256Digest([0; 32]); chance.below(BLOCKS + 1) as usize]),
                                _ => Checked::Good { differed: vec![chance.below(BLOCKS + 1)] },
                            };
                            torrent.checked(piece, result, at(now));
                        }
                    }
                    4 => torrent.sent(key, request, at(now)),
                    5 => drop(torrent.message(key, &Message::Bitfield(&bits), at(now))),
                    6 => drop(torrent.message(key, &Message::HaveAll, at(now))),
                    7 => drop(torrent.message(key, &Message::HaveNone, at(now))),
                    8 => drop(torrent.message(key, &Message::Have(piece), at(now))),
                    9 => drop(torrent.message(key, &Message::Choke, at(now))),
                    10 | 11 => drop(torrent.message(key, &Message::Unchoke, at(now))),
                    12 => drop(torrent.message(key, &Message::Interested, at(now))),
                    13 => drop(torrent.message(key, &Message::NotInterested, at(now))),
                    14 => drop(torrent.message(key, &Message::Request(request), at(now))),
                    15 => drop(torrent.message(key, &Message::Cancel(request), at(now))),
                    16 => drop(torrent.message(key, &Message::RejectRequest(request), at(now))),
                    17 => drop(torrent.message(key, &Message::AllowedFast(piece), at(now))),
                    18 => drop(torrent.message(key, &Message::Extended { id: 0, payload: &reqq }, at(now))),
                    19 => drop(torrent.message(key, &Message::Extended { id: under, payload: &about }, at(now))),
                    20 if chance.below(2) == 0 => torrent.unreachable(somebody, at(now)),
                    20 => drop(torrent.message(key, &Message::Port(chance.below(65536) as u16), at(now))),
                    // Mostly a block that was asked for, of whoever it was asked of.
                    _ => {
                        let owed =
                            torrent.peers.iter().find_map(|(key, peer)| peer.owed.front().map(|block| (*key, *block)));
                        match owed.filter(|_| chance.below(4) > 0) {
                            Some((key, block)) => {
                                let length = torrent.layout.block_len(block);
                                give(
                                    &mut torrent,
                                    key.0,
                                    BlockRequest { piece: block.piece, begin: block.begin(), length },
                                    at(now),
                                );
                            }
                            None => drop(give(&mut torrent, peer, request, at(now))),
                        }
                    }
                }
                settle(&mut torrent, &mut there, &mut to_check);
                // What each peer owes is what the picker has down as asked of it.
                // What each peer owes is counted right, and is nothing that is here already.
                for (key, peer) in &torrent.peers {
                    assert_eq!(peer.pace.owed() as usize, peer.owed.len(), "seed {seed}: what {key:?} owes");
                    for block in &peer.owed {
                        assert!(!torrent.have().get(block.piece), "seed {seed}: {key:?} owes {block:?}, which is here");
                    }
                }
            }
            // They all go; what was being hashed is found wrong; and an honest peer comes.
            for peer in there.clone() {
                torrent.peer_closed(PeerKey(peer), at(now));
                there.remove(&peer);
                settle(&mut torrent, &mut there, &mut to_check);
            }
            for piece in std::mem::take(&mut to_check) {
                torrent.checked(piece, Checked::Bad, at(now));
            }
            drain(&mut torrent);
            assert_eq!(torrent.peer_count(), 0, "seed {seed}");
            seed_joins(&mut torrent, 100, FAST, at(now));
            serve(&mut torrent, &mut now, |_, _| true, |_| None);
            assert!(torrent.is_finished(), "seed {seed}: {} of {PIECES} pieces", torrent.have().count());
        }
    }
}
