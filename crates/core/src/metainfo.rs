//! Reading a `.torrent` file, and the `info` dictionary peers hand over to somebody who came
//! with a magnet link.
//!
//! Three things here are done with more care than the rest.
//!
//! The hash. A torrent is known by the hash of its `info` dictionary as somebody once wrote
//! it, so the hash is taken of those very bytes ([`bencode::Node::raw`]) and never of
//! anything put together again: keys out of order or a number written `i03e` are read as
//! they are and hashed as they are. That goes for v2 torrents too. Their specification asks
//! for the one canonical spelling and some clients refuse anything else, but a torrent that
//! is spelt oddly still has one hash and one meaning here, and refusing it would only make
//! it a torrent that others open and we do not. The one thing asked of a v2 torrent is that
//! its tree of files is in order, because that order is the order of its pieces.
//!
//! The names. They come from a stranger and end up as paths on somebody's disk, so every
//! one is made safe before anything else sees it ([`sanitise`]), in the same way on every
//! system: a torrent has one layout of files wherever it is opened, and what is safe on
//! Linux and a disaster on Windows is not let through on either.
//!
//! Hybrids. A hybrid torrent describes its files twice, once for v1 peers and once for v2
//! ones. If the two descriptions differ, each kind of peer vouches for different bytes
//! under the same name, and whoever opens the torrent can be handed either. So the two are
//! checked against each other, file by file and piece by piece, and a torrent whose halves
//! disagree is refused.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::Hash,
};

use sha1::{Digest, Sha1};
use sha2::Sha256;
use unicode_normalization::UnicodeNormalization;

use crate::{
    bencode::{self, Node},
    ids::{InfoHash, Sha1Digest, Sha256Digest},
    layout::{BLOCK, BadLayout, Layout},
    merkle,
};

/// How much of a torrent will be read before giving up on it. What is read comes from
/// strangers, and each of these is something a small file can claim a great deal of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub bencode: bencode::Limits,
    /// Pieces in the torrent. Every one costs a hash to keep and a bit in every peer's
    /// bitfield.
    pub max_pieces: u32,
    /// Files in the torrent, padding files among them.
    pub max_files: usize,
    /// Bytes of the `.torrent` file, or of the `info` dictionary when that is all there is.
    /// The paths of a v2 tree's files, written out in full, are held to this too, and
    /// their names to the count of `bencode.items`: see [`Error::FileTreeTooLarge`].
    pub max_bytes: usize,
    /// Bytes in a piece. A piece is the least there is to check, and until all of it has
    /// come none of it is known to be good: whoever takes part in a torrent has to hold or
    /// account for pieces of this size, several at once.
    pub max_piece_length: u32,
}

impl Default for Limits {
    /// Two million pieces, which is what libtorrent allows and is 32 TiB at pieces of
    /// 16 MiB; a million files, which is what [`bencode::Limits::FILE`] has room for; and
    /// 100 MiB of torrent, since two million pieces are 40 MiB of v1 hashes alone and a
    /// hybrid has them a second time, larger, as piece layers. And pieces of half a
    /// gibibyte, several of which a phone can still hold at once.
    fn default() -> Limits {
        Limits {
            bencode: bencode::Limits::FILE,
            max_pieces: 0x20_0000,
            max_files: 1_000_000,
            max_bytes: 100 << 20,
            max_piece_length: 1 << 29,
        }
    }
}

/// Why a torrent was not read. Files are counted from nothing, in the order the torrent
/// has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("a torrent of {size} bytes, where no more than {limit} are read")]
    TooLong { size: usize, limit: usize },
    #[error("not bencoded: {0}")]
    Bencode(#[from] bencode::Error),
    #[error("a torrent that is not a dictionary")]
    NotADictionary,
    #[error("a torrent with no `info` dictionary")]
    NoInfo,
    #[error("a torrent with no name")]
    NoName,
    #[error("no piece length, or one that is not above nothing")]
    NoPieceLength,
    #[error("a piece length of {0} bytes, more than can be counted")]
    PieceLengthTooLarge(u64),
    #[error("pieces of {length} bytes, where the largest taken are of {limit}")]
    PieceTooLong { length: u32, limit: u32 },
    #[error("a piece length of {0} bytes in a v2 torrent, where it is a power of two and no less than 16 KiB")]
    PieceLengthNotV2(u32),
    #[error("a torrent of meta version {0}, where 2 is the only one known")]
    UnknownVersion(i64),
    #[error("a file tree in a torrent that does not say it is of meta version 2")]
    FileTreeWithoutVersion,
    #[error("a torrent of meta version 2 with no file tree")]
    NoFileTree,
    #[error("neither piece hashes nor a file tree")]
    NoPieces,
    #[error("{0} bytes of piece hashes, which is no whole number of hashes of 20")]
    PiecesNotHashes(usize),
    #[error("{got} piece hashes for files that make {expected} pieces")]
    WrongPieceCount { expected: u32, got: usize },
    #[error("neither a length nor a list of files")]
    NoFiles,
    #[error("both a length and a list of files")]
    LengthAndFiles,
    #[error("an empty list of files")]
    EmptyFiles,
    #[error("file {file} has no path")]
    NoPath { file: usize },
    #[error("file {file} has no length, or one below nothing")]
    BadLength { file: usize },
    #[error("file {file} is a link to another and yet has a length of its own")]
    LinkWithLength { file: usize },
    #[error("files larger together than can be counted")]
    TooLarge,
    #[error("a torrent with no bytes in it")]
    Empty,
    #[error("more than {limit} pieces")]
    TooManyPieces { limit: u32 },
    #[error("more than {limit} files")]
    TooManyFiles { limit: usize },
    #[error("a file tree with something in it that is neither a file nor a folder")]
    BadFileTree,
    #[error("a file tree whose paths, written out for every file, are more than a torrent is let hold")]
    FileTreeTooLarge,
    #[error("a file tree with names out of order, or twice there, so that there is no saying which file comes first")]
    FileTreeOutOfOrder,
    #[error("file {file} has no pieces root of 32 bytes")]
    BadPiecesRoot { file: usize },
    #[error("a hybrid torrent whose two lists of files are not of the same files")]
    HybridFilesDiffer,
    #[error("a hybrid torrent whose files are not at the same pieces in both of its halves")]
    HybridLayoutsDiffer,
    #[error("no piece layer for file {file}, which is larger than a piece")]
    NoPieceLayer { file: usize },
    #[error("a piece layer of {got} bytes for file {file}, whose {expected} pieces take 32 each")]
    WrongPieceLayer { file: usize, expected: u64, got: usize },
    #[error("a piece layer for file {file} that does not hash up to the file's pieces root")]
    BadPieceLayer { file: usize },
}

/// Which of the two protocols a torrent is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Version {
    V1,
    V2,
    /// Both: the same files described twice.
    Hybrid,
}

/// A `.torrent` file: the torrent itself, and what its maker wrote around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metainfo {
    pub info_hash: InfoHash,
    pub info: Info,
    /// Trackers in tiers, in the order to try them, each address once. The tiers of
    /// `announce-list` if it has any address at all, and then `announce` is not looked at
    /// even when it names a tracker the list does not (as libtorrent has it); otherwise
    /// `announce` as one tier of one.
    pub announce: Vec<Vec<String>>,
    /// `url-list`: servers that have the files and give them over HTTP or FTP.
    pub web_seeds: Vec<String>,
    /// `httpseeds`: servers that speak the older, other way of seeding over HTTP.
    pub http_seeds: Vec<String>,
    /// DHT nodes to start from: a host, which is a name or an address, and a port.
    pub nodes: Vec<(String, u16)>,
    pub comment: Option<String>,
    pub created_by: Option<String>,
    /// Seconds since 1970.
    pub creation_date: Option<i64>,
    /// For every v2 file larger than a piece, by its pieces root: the hashes of its pieces,
    /// which are the layer of its hash tree that the root is the top of. They are outside
    /// `info` and so outside what the torrent's own hash vouches for; what vouches for them
    /// is the root, which is inside. Every layer here has been hashed up to its root and
    /// came to it, so these are as good as the torrent itself.
    pub piece_layers: BTreeMap<Sha256Digest, Vec<Sha256Digest>>,
    /// Torrents said to share files with this one, by the twenty bytes they go by: those
    /// named inside `info` and those named beside it.
    pub similar: Vec<[u8; 20]>,
    /// Names of collections this torrent is said to be part of, inside `info` and beside it.
    pub collections: Vec<String>,
}

/// The `info` dictionary: what the torrent is, and what its hash is the hash of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// The dictionary byte for byte as it was written. This is what is hashed, and what is
    /// given to peers who ask for it.
    pub raw: Vec<u8>,
    /// The name, made safe: of the file if there is one, of the folder if there are many.
    pub name: String,
    /// The name as the torrent has it, byte for byte, where that is not `name`. See
    /// [`Info::name_as_written`].
    pub written_name: Option<Vec<u8>>,
    pub piece_length: u32,
    /// Whether peers may be looked for only where the torrent says, at its trackers.
    pub private: bool,
    /// A word some trackers put in to make their copy of a torrent a torrent of its own.
    pub source: Option<String>,
    /// Every file, in the order the pieces go through them. In a v1 or hybrid torrent that
    /// is the order of the v1 list, padding files among them; in a v2 one, of the file tree.
    pub files: Vec<File>,
    /// Where the files are in the run of pieces. One entry for each of `files`.
    pub layout: Layout,
    /// The SHA-1 of every piece, twenty bytes each, one after another. Not in a v2 torrent.
    pub v1_pieces: Option<Vec<u8>>,
    /// What every piece of a v2 torrent is to hash to, where that is known: of one read
    /// from a `.torrent` file, which has the layers of its files' trees beside the
    /// description. The description alone has only their roots, and one read from it
    /// ([`Info::from_bytes`]) has none of this until the layers have come from peers.
    /// Not of a hybrid, which is checked as the v1 torrent it also is.
    pub v2_pieces: Option<Vec<V2Piece>>,
    pub version: Version,
    /// Whether the torrent is one file saved as `name`, and not a folder `name` of files.
    pub single_file: bool,
    /// Torrents named inside `info` as sharing files with this one.
    pub similar: Vec<[u8; 20]>,
    /// Collections named inside `info`.
    pub collections: Vec<String>,
}

/// What a piece of a v2 torrent is to hash to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V2Piece {
    /// The node of its file's tree that covers it: of a file's `piece layers`, or the
    /// file's root where the piece is all of the file.
    pub sum: Sha256Digest,
    /// The piece is all of its file: the tree under `sum` is as tall as the file's own
    /// blocks need, and not as a piece's worth of them would.
    pub alone: bool,
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// Where it goes inside the torrent's folder, every part made safe and no two files in
    /// one place. For a torrent of a single file, the name alone.
    pub path: Vec<String>,
    /// The path as the torrent has it, byte for byte, where that is not `path`. See
    /// [`File::as_written`].
    pub written: Option<Vec<Vec<u8>>>,
    pub length: u64,
    /// Not a file at all but filler, there to make the next file start a piece. It has its
    /// place among the pieces and is never written to disk. Its path is as the torrent has
    /// it (made safe), and many such may share one.
    pub padding: bool,
    pub executable: bool,
    pub hidden: bool,
    /// For a link to another file of the torrent, where it points, from the torrent's
    /// folder, every part made safe. It is a stranger's wish and nothing more: whoever
    /// makes the link decides whether to, and should look at where it ends up first. Files
    /// that were renamed to keep them apart are not followed here.
    pub symlink: Option<Vec<String>>,
    /// The top of the file's hash tree, in a v2 or hybrid torrent. Files of nothing have
    /// none, and neither has the padding of a hybrid, which only its v1 half knows of.
    pub pieces_root: Option<Sha256Digest>,
}

impl File {
    /// The path as the torrent has it: what somebody else who has the torrent's files
    /// knows this one by, a web server for one. It is a stranger's word and is nowhere
    /// to write: nothing in it has been made safe, and two files may have the one.
    pub fn as_written(&self) -> Vec<&[u8]> {
        match &self.written {
            Some(written) => written.iter().map(Vec::as_slice).collect(),
            None => self.path.iter().map(String::as_bytes).collect(),
        }
    }
}

impl Info {
    /// The torrent's name as the torrent has it: see [`File::as_written`].
    pub fn name_as_written(&self) -> &[u8] {
        self.written_name.as_deref().unwrap_or(self.name.as_bytes())
    }
}

impl Metainfo {
    /// Reads a `.torrent` file. Whatever follows the dictionary is passed over, as other
    /// clients do; so is a spelling of it that is not canonical, see the top of this file.
    pub fn from_bytes(bytes: &[u8], limits: &Limits) -> Result<Metainfo, Error> {
        within(bytes.len(), limits)?;
        let (document, _) = bencode::decode_prefix(bytes, limits.bencode)?;
        let root = &document.root;
        if root.as_dict().is_none() {
            return Err(Error::NotADictionary);
        }
        let info = root.get("info").filter(|info| info.as_dict().is_some()).ok_or(Error::NoInfo)?;
        let (mut info, info_hash) = Info::read(info, limits)?;
        let piece_layers = piece_layers(root, &info)?;
        info.v2_pieces = v2_pieces(&info, &piece_layers);
        Ok(Metainfo {
            info_hash,
            announce: trackers(root),
            web_seeds: seeds(root, "url-list", &["http", "https", "ftp"]),
            http_seeds: seeds(root, "httpseeds", &["http", "https"]),
            nodes: nodes(root),
            comment: root.bytes("comment.utf-8").or_else(|| root.bytes("comment")).map(shown),
            created_by: root.bytes("created by.utf-8").or_else(|| root.bytes("created by")).map(shown),
            creation_date: root.int("creation date"),
            piece_layers,
            similar: unique(info.similar.iter().copied().chain(similar(root))),
            collections: unique(info.collections.iter().cloned().chain(collections(root))),
            info,
        })
    }
}

impl Info {
    /// Reads an `info` dictionary on its own, as it comes from peers piece by piece. The
    /// bytes must be the dictionary and nothing after it, or the hash of what was read
    /// would not be the hash of what was given. A v2 torrent read this way has no piece
    /// layers yet; they are asked of peers, file by file.
    pub fn from_bytes(raw_info: &[u8], limits: &Limits) -> Result<(Info, InfoHash), Error> {
        within(raw_info.len(), limits)?;
        Info::read(&bencode::decode(raw_info, limits.bencode)?.root, limits)
    }

    fn read(node: &Node<'_>, limits: &Limits) -> Result<(Info, InfoHash), Error> {
        if node.as_dict().is_none() {
            return Err(Error::NotADictionary);
        }
        // The version first: a later one may mean anything by the rest.
        let tree = match (node.int("meta version"), node.get("file tree")) {
            (Some(version), _) if version > 2 => return Err(Error::UnknownVersion(version)),
            (Some(2), None) => return Err(Error::NoFileTree),
            (Some(2), Some(tree)) => Some(tree),
            (Some(version), Some(_)) => return Err(Error::UnknownVersion(version)),
            (None, Some(_)) => return Err(Error::FileTreeWithoutVersion),
            (_, None) => None,
        };
        let pieces = node.bytes("pieces");
        if tree.is_none() && pieces.is_none() {
            return Err(Error::NoPieces);
        }
        let name = string(node, "name.utf-8", "name").ok_or(Error::NoName)?;
        let piece_length = match node.u64("piece length") {
            None | Some(0) => return Err(Error::NoPieceLength),
            Some(length) => u32::try_from(length).map_err(|_| Error::PieceLengthTooLarge(length))?,
        };
        if piece_length > limits.max_piece_length {
            return Err(Error::PieceTooLong { length: piece_length, limit: limits.max_piece_length });
        }
        if tree.is_some() && !(piece_length.is_power_of_two() && piece_length >= BLOCK) {
            return Err(Error::PieceLengthNotV2(piece_length));
        }

        // A torrent with v1 piece hashes has a v1 list of files, whatever else it has.
        let listed = if pieces.is_some() { Some(listed_files(node, &name, limits)?) } else { None };
        let grown = tree.map(|tree| tree_files(tree, &name, limits)).transpose()?;
        let lay = |aligned: bool, entries: &[Entry]| {
            let lengths = entries.iter().map(|entry| entry.length);
            let layout = if aligned {
                Layout::piece_aligned(piece_length, lengths)
            } else {
                Layout::end_to_end(piece_length, lengths)
            };
            layout.map_err(|bad| match bad {
                BadLayout::NoPieceLength => Error::NoPieceLength,
                BadLayout::TooLarge => Error::TooLarge,
                BadLayout::TooManyPieces => Error::TooManyPieces { limit: limits.max_pieces },
            })
        };
        let (version, entries, layout, single_file) = match (listed, grown) {
            (Some((mut listed, single)), Some((grown, _))) => {
                let layout = lay(false, &listed)?;
                marry(&mut listed, &layout, &grown, &lay(true, &grown)?)?;
                (Version::Hybrid, listed, layout, single)
            }
            (Some((listed, single)), None) => {
                let layout = lay(false, &listed)?;
                (Version::V1, listed, layout, single)
            }
            (None, Some((grown, single))) => {
                let layout = lay(true, &grown)?;
                (Version::V2, grown, layout, single)
            }
            (None, None) => return Err(Error::NoPieces),
        };
        if layout.piece_count() > limits.max_pieces {
            return Err(Error::TooManyPieces { limit: limits.max_pieces });
        }
        if layout.piece_count() == 0 {
            return Err(Error::Empty);
        }
        if let Some(pieces) = pieces {
            if pieces.len() % 20 != 0 {
                return Err(Error::PiecesNotHashes(pieces.len()));
            }
            if pieces.len() / 20 != layout.piece_count() as usize {
                return Err(Error::WrongPieceCount { expected: layout.piece_count(), got: pieces.len() / 20 });
            }
        }

        let raw = node.raw();
        let v1 = || Sha1Digest(Sha1::digest(raw).into());
        let v2 = || Sha256Digest(Sha256::digest(raw).into());
        let info_hash = match version {
            Version::V1 => InfoHash::V1(v1()),
            Version::V2 => InfoHash::V2(v2()),
            Version::Hybrid => InfoHash::Hybrid { v1: v1(), v2: v2() },
        };
        let mut names = Names::default();
        let files = entries.into_iter().map(|entry| entry.into_file(&mut names)).collect();
        let safe = sanitise(&name);
        let written =
            node.bytes("name.utf-8").or_else(|| node.bytes("name")).filter(|written| *written != safe.as_bytes());
        let info = Info {
            raw: raw.to_vec(),
            written_name: written.map(<[u8]>::to_vec),
            name: safe,
            piece_length,
            private: node.int("private") == Some(1),
            source: node.bytes("source").map(shown),
            files,
            layout,
            v1_pieces: pieces.map(<[u8]>::to_vec),
            v2_pieces: None,
            version,
            single_file,
            similar: unique(similar(node)),
            collections: unique(collections(node)),
        };
        Ok((info, info_hash))
    }

    /// The SHA-1 a piece must have, in a v1 or hybrid torrent.
    pub fn piece_hash_v1(&self, piece: u32) -> Option<Sha1Digest> {
        let hashes = self.v1_pieces.as_ref()?.as_chunks::<20>().0;
        hashes.get(piece as usize).map(|hash| Sha1Digest(*hash))
    }

    /// Whether a piece whose blocks hash to these, in their order, is the piece a v2
    /// torrent says it is. `None` where it is not known what its pieces are to hash to.
    ///
    /// Of every block the piece has and no more: one hash that is the root of a file
    /// of two blocks is not that file, and the leaves of nothing that fill up the last
    /// piece of a file are no blocks of it.
    pub fn piece_is_right_v2(&self, piece: u32, blocks: &[Sha256Digest]) -> Option<bool> {
        let V2Piece { sum, alone } = self.v2_pieces.as_ref()?.get(piece as usize)?;
        if blocks.is_empty() || blocks.len() != self.layout.blocks_in(piece) as usize {
            return Some(false);
        }
        Some(match alone {
            true => merkle::file_root(blocks) == *sum,
            false => merkle::verify_piece(blocks, self.piece_length / BLOCK, sum),
        })
    }

    /// The files of a torrent of the second version only whose pieces' hashes are not in
    /// its description: each that is more than a piece, once, by its root and with how
    /// many pieces it has. What `piece layers` in a `.torrent` file is to have, and
    /// what one who has the description alone asks peers for ([`crate::layers`]).
    /// `None` for a torrent of another kind.
    pub fn layers_wanted(&self) -> Option<Vec<(Sha256Digest, u32)>> {
        if self.version != Version::V2 {
            return None;
        }
        let mut wanted: Vec<(Sha256Digest, u32)> = Vec::new();
        let mut seen = HashSet::new();
        for (file, entry) in self.files.iter().enumerate() {
            let pieces = self.layout.pieces_of(file).len() as u32;
            if let Some(root) = entry.pieces_root.filter(|root| entry.length > 0 && pieces > 1 && seen.insert(*root)) {
                wanted.push((root, pieces));
            }
        }
        Some(wanted)
    }

    /// What the pieces of the files are to hash to is known from now on
    /// ([`Info::v2_pieces`]), by these hashes of the pieces of each file that is more
    /// than a piece, by its root: if they are all here, as many as each file has
    /// pieces, and come to its root. Wherever they are from, they are held against the
    /// roots here, which are the description's. Whether it is known.
    pub fn take_layers(&mut self, layers: &BTreeMap<Sha256Digest, Vec<Sha256Digest>>) -> bool {
        self.holds_layers(layers) && self.take_proven_layers(layers)
    }

    /// Whether these are the hashes of the pieces of each file that is more than a
    /// piece: all of them, as many as each file has pieces, and coming to its root.
    /// As many hashes are made as there are pieces: not something to do where others
    /// wait, for a torrent of very many.
    pub fn holds_layers(&self, layers: &BTreeMap<Sha256Digest, Vec<Sha256Digest>>) -> bool {
        let right = |(root, pieces): &(Sha256Digest, u32)| {
            let layer = layers.get(root).filter(|layer| layer.len() == *pieces as usize);
            layer.is_some_and(|layer| merkle::verify_piece_layer(layer, self.piece_length, root))
        };
        self.layers_wanted().is_some_and(|wanted| wanted.iter().all(right))
    }

    /// As [`Info::take_layers`], of hashes that were held against the roots already,
    /// run by run as they came ([`crate::layers`]): nothing is hashed for it, and no
    /// more is seen to than that there are as many as each file has pieces.
    pub fn take_proven_layers(&mut self, layers: &BTreeMap<Sha256Digest, Vec<Sha256Digest>>) -> bool {
        self.v2_pieces = v2_pieces(self, layers);
        self.v2_pieces.is_some()
    }

    /// What the pieces of the file with this root are to hash to, in a v2 torrent, where
    /// the file is more than a piece: what its `.torrent` file has for it in `piece
    /// layers`, for whoever asks. `None` where that is not known, or no file has it.
    pub fn pieces_under(&self, pieces_root: &Sha256Digest) -> Option<&[V2Piece]> {
        let pieces = self.v2_pieces.as_ref()?;
        let file = self.files.iter().position(|file| file.pieces_root.as_ref() == Some(pieces_root))?;
        let of_file = self.layout.pieces_of(file);
        pieces.get(of_file.start as usize..of_file.end as usize).filter(|pieces| pieces.len() > 1)
    }

    pub fn piece_count(&self) -> u32 {
        self.layout.piece_count()
    }

    /// The bytes of the files somebody would want: all but the padding.
    pub fn total_size(&self) -> u64 {
        self.files.iter().filter(|file| !file.padding).map(|file| file.length).sum()
    }
}

fn within(size: usize, limits: &Limits) -> Result<(), Error> {
    if size > limits.max_bytes { Err(Error::TooLong { size, limit: limits.max_bytes }) } else { Ok(()) }
}

/// A file as the torrent has it, its names not yet made safe.
struct Entry {
    path: Vec<String>,
    /// The path byte for byte, where it is not text and `path` is what was made of it.
    raw: Option<Vec<Vec<u8>>>,
    length: u64,
    padding: bool,
    executable: bool,
    hidden: bool,
    symlink: Option<Vec<String>>,
    pieces_root: Option<Sha256Digest>,
}

/// What BitComet called its padding files, before there was an attribute to say so:
/// `_____padding_file_0_if you see this file, please update to BitComet 0.85 or above____`.
const BITCOMET_PADDING: &str = "_____padding_file_";

impl Entry {
    /// Reads what is said of one file: in the dictionary of a file in a v1 list, in `info`
    /// itself for a v1 torrent of one file, in the leaf of a v2 tree.
    ///
    /// Padding there is only in a v1 list: it is what makes the files of a list start at
    /// the pieces where a tree has them anyway. A file of a tree that says it is padding
    /// is a file with bytes and hashes like any other, and is kept as one.
    fn read(dict: &Node<'_>, path: Vec<String>, file: usize, listed: bool) -> Result<Entry, Error> {
        let attr = dict.bytes("attr").unwrap_or_default();
        // A link is one only if it says where to: otherwise it is a file like any other,
        // as it is to the clients that never heard of links.
        let symlink = if attr.contains(&b'l') { strings(dict, "symlink path.utf-8", "symlink path") } else { None };
        let length = match dict.get("length") {
            Some(length) => length.as_u64().ok_or(Error::BadLength { file })?,
            None if symlink.is_some() => 0,
            None => return Err(Error::BadLength { file }),
        };
        // Some clients give a link no bytes among the pieces whatever length it claims,
        // and others the bytes it claims: after such a file the two would not agree on
        // where anything is.
        if symlink.is_some() && length != 0 {
            return Err(Error::LinkWithLength { file });
        }
        let padding =
            listed && (attr.contains(&b'p') || path.last().is_some_and(|last| last.starts_with(BITCOMET_PADDING)));
        let (executable, hidden) = (attr.contains(&b'x'), attr.contains(&b'h'));
        Ok(Entry { path, raw: None, length, padding, executable, hidden, symlink, pieces_root: None })
    }

    fn into_file(self, names: &mut Names) -> File {
        let mut path: Vec<String> = self.path.iter().map(|part| sanitise(part)).collect();
        // Padding is never written to disk, so it neither takes a name nor needs one of its
        // own: a torrent's padding files are often all called the same.
        if !self.padding {
            names.place(&mut path);
        }
        let written = match self.raw {
            Some(raw) => Some(raw),
            None => (path != self.path).then(|| self.path.into_iter().map(String::into_bytes).collect()),
        };
        File {
            written,
            path,
            length: self.length,
            padding: self.padding,
            executable: self.executable,
            hidden: self.hidden,
            symlink: self.symlink.map(|target| target.iter().map(|part| sanitise(part)).collect()),
            pieces_root: self.pieces_root,
        }
    }
}

/// The files of the v1 half, and whether it is a torrent of one file and no folder.
fn listed_files(info: &Node<'_>, name: &str, limits: &Limits) -> Result<(Vec<Entry>, bool), Error> {
    match (info.get("length"), info.get("files")) {
        (Some(_), Some(_)) => Err(Error::LengthAndFiles),
        (None, None) => Err(Error::NoFiles),
        (Some(_), None) => {
            let mut only = Entry::read(info, vec![name.to_owned()], 0, true)?;
            let raw = info.bytes("name.utf-8").or_else(|| info.bytes("name"));
            only.raw = raw.filter(|raw| *raw != name.as_bytes()).map(|raw| vec![raw.to_vec()]);
            Ok((vec![only], true))
        }
        (None, Some(files)) => {
            let files = files.as_list().ok_or(Error::NoFiles)?;
            if files.is_empty() {
                return Err(Error::EmptyFiles);
            }
            if files.len() > limits.max_files {
                return Err(Error::TooManyFiles { limit: limits.max_files });
            }
            let entry = |(index, file): (usize, &Node<'_>)| -> Result<Entry, Error> {
                let path = strings(file, "path.utf-8", "path").ok_or(Error::NoPath { file: index })?;
                // What is not text is kept as it is beside what was made of it: it is
                // what somebody else who has the file knows it by.
                let raw = as_they_are(file, "path.utf-8", "path")
                    .filter(|raw| !raw.iter().map(|part| &**part).eq(path.iter().map(String::as_bytes)));
                let mut entry = Entry::read(file, path, index, true)?;
                entry.raw = raw.map(|raw| raw.iter().map(|part| part.to_vec()).collect());
                Ok(entry)
            };
            Ok((files.iter().enumerate().map(entry).collect::<Result<_, _>>()?, false))
        }
    }
}

/// The files of a v2 tree, in the order it has them, and whether it is a torrent of one
/// file and no folder: a tree of nothing but one file that is called what the torrent is.
fn tree_files(tree: &Node<'_>, name: &str, limits: &Limits) -> Result<(Vec<Entry>, bool), Error> {
    let mut walk =
        Walk { limits, path: Vec::new(), entries: Vec::new(), names: limits.bencode.items, bytes: limits.max_bytes };
    walk.folder(tree)?;
    let entries = walk.entries;
    if entries.is_empty() {
        return Err(Error::EmptyFiles);
    }
    let alone =
        tree.as_dict().is_some_and(|top| top.len() == 1) && matches!(&entries[..], [only] if only.path == [name]);
    Ok((entries, alone))
}

/// Going through a v2 tree, and what was found so far.
struct Walk<'a> {
    limits: &'a Limits,
    /// The folders we are inside of.
    path: Vec<String>,
    entries: Vec<Entry>,
    /// How many more names, and bytes of names, the paths of all files may come to. A tree
    /// names a folder once, and the list made of it names it again for every file inside:
    /// a tree of a few megabytes, of folders within folders with many files at the bottom,
    /// is a list of gigabytes. So a tree is let be no more, written out, than a v1 list
    /// read with the same limits could ever be: as many names as the decoder would count
    /// values, and as many bytes of them as the torrent may have.
    names: usize,
    bytes: usize,
}

impl Walk<'_> {
    /// Goes through one folder. Under every name is a dictionary: a file's has one entry
    /// of no name, which holds what is said of the file, and a folder's has the names of
    /// what is in it. One with both is neither: to one client it would be a file and to
    /// another a folder, and after it the two would not agree on which piece is whose.
    /// No deeper than the tree was let be when it was decoded.
    fn folder(&mut self, folder: &Node<'_>) -> Result<(), Error> {
        let mut before: Option<&[u8]> = None;
        for (name, child) in folder.as_dict().ok_or(Error::BadFileTree)? {
            if name.is_empty() || child.as_dict().is_none() {
                return Err(Error::BadFileTree);
            }
            // The order of the tree is the order of the pieces. Out of order, one client
            // would take the files as written and another as sorted, and the same piece
            // would be of different files to each.
            if before.is_some_and(|before| before >= *name) {
                return Err(Error::FileTreeOutOfOrder);
            }
            before = Some(*name);
            self.path.push(text(name));
            match child.get("") {
                Some(leaf) if child.as_dict().is_some_and(|entries| entries.len() == 1) => self.file(leaf)?,
                Some(_) => return Err(Error::BadFileTree),
                None => self.folder(child)?,
            }
            self.path.pop();
        }
        Ok(())
    }

    fn file(&mut self, leaf: &Node<'_>) -> Result<(), Error> {
        if leaf.as_dict().is_none() {
            return Err(Error::BadFileTree);
        }
        let file = self.entries.len();
        if file >= self.limits.max_files {
            return Err(Error::TooManyFiles { limit: self.limits.max_files });
        }
        let bytes = self.path.iter().map(String::len).sum();
        self.names = self.names.checked_sub(self.path.len()).ok_or(Error::FileTreeTooLarge)?;
        self.bytes = self.bytes.checked_sub(bytes).ok_or(Error::FileTreeTooLarge)?;
        let mut entry = Entry::read(leaf, self.path.clone(), file, false)?;
        if entry.length > 0 {
            let root = leaf.bytes("pieces root").and_then(|root| root.try_into().ok());
            entry.pieces_root = Some(Sha256Digest(root.ok_or(Error::BadPiecesRoot { file })?));
        }
        self.entries.push(entry);
        Ok(())
    }
}

/// Checks the two halves of a hybrid against each other, and gives the files of the v1
/// list the pieces roots the tree has for them.
///
/// The v1 list without its padding must be the tree: the same paths and lengths in the
/// same order. And every file must lie at the same pieces in both, which is what the
/// padding is for: piece seven is then the same bytes to a v1 peer and to a v2 one, and
/// there is one count of pieces for both.
fn marry(listed: &mut [Entry], ended: &Layout, grown: &[Entry], aligned: &Layout) -> Result<(), Error> {
    let mut real = listed.iter_mut().zip(ended.files()).filter(|(entry, _)| !entry.padding);
    for (theirs, there) in grown.iter().zip(aligned.files()) {
        let (ours, here) = real.next().ok_or(Error::HybridFilesDiffer)?;
        if ours.path != theirs.path || ours.length != theirs.length {
            return Err(Error::HybridFilesDiffer);
        }
        if ours.length > 0 && here.offset != there.offset {
            return Err(Error::HybridLayoutsDiffer);
        }
        ours.pieces_root = theirs.pieces_root;
    }
    if real.next().is_some() {
        return Err(Error::HybridFilesDiffer);
    }
    if ended.piece_count() != aligned.piece_count() {
        return Err(Error::HybridLayoutsDiffer);
    }
    Ok(())
}

/// The piece layers a `.torrent` file carries beside its `info`, for the files that need
/// one: those larger than a piece. A smaller file is one piece, whose hash is its root.
/// Layers for roots no file has are passed over. A layer that does not hash up to the root
/// it is filed under is somebody's lie about what the file's pieces are, and no torrent.
fn piece_layers(root: &Node<'_>, info: &Info) -> Result<BTreeMap<Sha256Digest, Vec<Sha256Digest>>, Error> {
    let mut written: HashMap<&[u8], &[u8]> = HashMap::new();
    for (pieces_root, layer) in root.get("piece layers").and_then(Node::as_dict).into_iter().flatten() {
        if let Some(layer) = layer.as_bytes() {
            written.entry(*pieces_root).or_insert(layer);
        }
    }
    let piece_length = u64::from(info.piece_length);
    let mut layers = BTreeMap::new();
    for (file, entry) in info.files.iter().enumerate() {
        let Some(pieces_root) = entry.pieces_root.filter(|_| entry.length > piece_length) else { continue };
        let layer = *written.get(&pieces_root.0[..]).ok_or(Error::NoPieceLayer { file })?;
        let expected = entry.length.div_ceil(piece_length);
        let (hashes, spare) = layer.as_chunks::<32>();
        if !spare.is_empty() || hashes.len() as u64 != expected {
            return Err(Error::WrongPieceLayer { file, expected, got: layer.len() });
        }
        if layers.contains_key(&pieces_root) {
            // The same file a second time: the same root, the same length, the same layer.
            continue;
        }
        let layer: Vec<Sha256Digest> = hashes.iter().map(|hash| Sha256Digest(*hash)).collect();
        if !merkle::verify_piece_layer(&layer, info.piece_length, &pieces_root) {
            return Err(Error::BadPieceLayer { file });
        }
        layers.insert(pieces_root, layer);
    }
    Ok(layers)
}

/// A `.torrent` file of a description and the hashes of the pieces of its files, by
/// their roots: the two that one known by a link is put together from, as whoever made
/// the torrent would have written them, for another time.
pub fn with_piece_layers(info: &[u8], layers: &BTreeMap<Sha256Digest, Vec<Sha256Digest>>) -> Vec<u8> {
    let hashes: usize = layers.values().map(|layer| 48 + 32 * layer.len()).sum();
    let mut torrent = Vec::with_capacity(info.len() + hashes + 32);
    torrent.extend_from_slice(b"d4:info");
    torrent.extend_from_slice(info);
    torrent.extend_from_slice(b"12:piece layersd");
    // In the order of their roots, which is the order a dictionary is written in.
    for (root, layer) in layers {
        torrent.extend_from_slice(b"32:");
        torrent.extend_from_slice(&root.0);
        torrent.extend_from_slice(format!("{}:", 32 * layer.len()).as_bytes());
        layer.iter().for_each(|hash| torrent.extend_from_slice(&hash.0));
    }
    torrent.extend_from_slice(b"ee");
    torrent
}

/// What every piece of a v2 torrent is to hash to, from the roots of its files and the
/// layers of those that are more than a piece. Every file begins a piece there, and
/// one that is no more than a piece is that piece, whose hash is the file's root.
fn v2_pieces(info: &Info, layers: &BTreeMap<Sha256Digest, Vec<Sha256Digest>>) -> Option<Vec<V2Piece>> {
    if info.version != Version::V2 {
        return None;
    }
    let mut pieces = Vec::with_capacity(info.piece_count() as usize);
    for (file, entry) in info.files.iter().enumerate() {
        // A file of nothing has no piece and no root.
        let Some(root) = entry.pieces_root.filter(|_| entry.length > 0) else { continue };
        let of_file = info.layout.pieces_of(file);
        if of_file.start as usize != pieces.len() {
            return None;
        }
        match of_file.len() {
            1 => pieces.push(V2Piece { sum: root, alone: true }),
            many => {
                let layer = layers.get(&root).filter(|layer| layer.len() == many)?;
                pieces.extend(layer.iter().map(|sum| V2Piece { sum: *sum, alone: false }));
            }
        }
    }
    (pieces.len() == info.piece_count() as usize).then_some(pieces)
}

/// A string of a torrent as text. Most are UTF-8. Those of old torrents are in whatever
/// encoding their maker's computer had, which nobody wrote down. Whatever in them is not
/// UTF-8 becomes `_`, one for each broken character and always the same way, so that the
/// same torrent gives the same names every time it is opened.
fn text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            out.push('_');
        }
    }
    out
}

/// The same, for text that is only ever shown to somebody: without the characters that
/// would move a cursor or ring a bell in whatever shows it, but with its line breaks and
/// tabs, which a comment may well have.
fn shown(bytes: &[u8]) -> String {
    text(bytes).chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// The string under `utf8`, where makers who knew their own encoding was not UTF-8 put a
/// copy that is; failing that, the one under `key`.
fn string(dict: &Node<'_>, utf8: &str, key: &str) -> Option<String> {
    dict.bytes(utf8).or_else(|| dict.bytes(key)).map(text)
}

/// The same for a list of strings, which is what a path is. A list of nothing, or with
/// anything but strings in it, is no list.
fn strings(dict: &Node<'_>, utf8: &str, key: &str) -> Option<Vec<String>> {
    let list = |key: &str| {
        let parts = dict.get(key)?.as_list().filter(|parts| !parts.is_empty())?;
        parts.iter().map(|part| part.as_bytes().map(text)).collect::<Option<Vec<_>>>()
    };
    list(utf8).or_else(|| list(key))
}

/// The list [`strings`] reads, byte for byte.
fn as_they_are<'a>(dict: &Node<'a>, utf8: &str, key: &str) -> Option<Vec<&'a [u8]>> {
    let list = |key: &str| {
        let parts = dict.get(key)?.as_list().filter(|parts| !parts.is_empty())?;
        parts.iter().map(|part| part.as_bytes()).collect::<Option<Vec<_>>>()
    };
    list(utf8).or_else(|| list(key))
}

/// The longest a name of a file or folder is let be, in bytes of UTF-8. Windows allows a
/// name 255 units of UTF-16 and Linux, Android and macOS 255 bytes of UTF-8, which for the
/// same name is never the smaller number: so this many bytes fit everywhere, with some to
/// spare for a number to tell two files apart and for the ending a file has while it is
/// not whole.
pub const MAX_NAME: usize = 240;

/// The longest ending (`.mkv`, `.tar`) kept when a name is cut short, its dot included.
const MAX_ENDING: usize = 16;

/// Makes one part of a path safe to be a name of a file or folder, on every system alike.
///
/// Characters that say which way text runs (U+061C, U+200E, U+200F, U+202A to U+202E,
/// U+2066 to U+2069, U+206A to U+206F) are taken out: they are how `exe.gpj` is made to
/// read `jpg.exe`. So are those that take no room and do nothing else (U+200B, U+2060,
/// U+FEFF). The two that take no room but join letters or keep them apart (U+200C, U+200D)
/// stay: Persian and the scripts of India are spelt with them, and so are the emoji made
/// of several. `/` and `\`, control
/// characters and line separators, and what Windows and Android will not have in a name
/// (`" * : < > ? |`) each become `_`. Dots and spaces at the end go, as Windows would
/// drop them unasked. A name of nothing after that is `_`, which is what becomes of `.` and
/// `..`. The names Windows keeps for devices (`CON`, `NUL`, `COM1`, `LPT1` and the like,
/// with any ending) get a `_` before them. And a name longer than [`MAX_NAME`] is cut to
/// it, keeping its ending.
///
/// So no part can be a way up, a way to the root or a drive, and joining the parts of a
/// path under a folder stays under that folder.
pub fn sanitise(part: &str) -> String {
    let mut name = String::with_capacity(part.len());
    for c in part.chars() {
        match c {
            '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2060}' | '\u{FEFF}' => {}
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{206A}'..='\u{206F}' => {}
            '/' | '\\' | '"' | '*' | ':' | '<' | '>' | '?' | '|' | '\u{2028}' | '\u{2029}' => name.push('_'),
            c if c.is_control() => name.push('_'),
            c => name.push(c),
        }
    }
    name.truncate(name.trim_end_matches(['.', ' ']).len());
    if name.is_empty() {
        name.push('_');
    }
    if is_device(&name) {
        name.insert(0, '_');
    }
    if name.len() > MAX_NAME {
        let (stem, ending) = name.split_at(ending_at(&name).unwrap_or(name.len()));
        let mut short = stem.to_owned();
        short.truncate(stem.floor_char_boundary(MAX_NAME - ending.len()));
        if ending.is_empty() {
            short.truncate(short.trim_end_matches(['.', ' ']).len());
        }
        if short.is_empty() {
            short.push('_');
        }
        name = short + ending;
    }
    name
}

/// Whether Windows would open a device and not a file by this name. It goes by what is
/// before the first dot, whatever the case and whatever spaces follow it.
pub fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let is = |device: &str| stem.eq_ignore_ascii_case(device);
    let numbered = || match (stem.get(..3), stem.get(3..)) {
        (Some(port), Some(number)) => {
            let mut number = number.chars();
            (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
                && matches!((number.next(), number.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
        }
        _ => false,
    };
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].into_iter().any(is) || numbered()
}

/// Where the ending of a name starts (the dot of `.mkv`), if it has one: something short
/// after a last dot that is not also the first character, with no blank in it.
fn ending_at(name: &str) -> Option<usize> {
    let dot = name.rfind('.').filter(|dot| *dot > 0)?;
    let ending = name.get(dot..)?;
    (ending.len() <= MAX_ENDING && !ending.contains(char::is_whitespace)).then_some(dot)
}

/// A name as the systems that take `Readme` and `README` for one file see it, and as
/// those do to which an `é` is the same written as one character or as an `e` and its
/// accent (a Mac's, and it is a Mac that would write the second file over the first).
/// Taken apart into letters and accents, then capitals and then small letters of each
/// character on its own, which also makes one of the two small sigmas of Greek and of the
/// dotted and dotless `i` of Turkish. Systems differ at such edges; where this errs it is
/// in taking two names for the same, which costs a number after one of them and nothing
/// else.
///
/// Only what names are compared by: the names themselves stay as their torrent wrote them,
/// which is how every other client has them on disk.
fn folded(name: &str) -> String {
    name.nfd().flat_map(char::to_uppercase).flat_map(char::to_lowercase).nfd().collect()
}

/// The names taken so far in a torrent's folder, by which no two files are given one
/// place: not by the same name, not by names that differ in case only, and not by a file
/// being where another file needs a folder. Of two that would collide, the first keeps its
/// name and the later one gets a number, `name (1).txt`.
///
/// Folders go by numbers, the torrent's own being nothing, and a name is looked up by the
/// number of the folder it is in. Looked up by the whole path before it, a path a thousand
/// folders deep would be kept a thousand times over, each time a folder longer: a torrent
/// of a few hundred kilobytes would be gigabytes of this.
#[derive(Default)]
struct Names {
    /// By the folder a name is in and the name, folded.
    taken: HashMap<(u32, String), Taken>,
    /// For a name that was taken, the number to try next: a thousand files of one name do
    /// not each try all the numbers before their own.
    tried: HashMap<(u32, String), u64>,
    /// Folders that had to be numbered, so that all their files go to the same one.
    moved: HashMap<(u32, String), (String, u32)>,
    /// How many folders have been given a number.
    folders: u32,
}

enum Taken {
    File,
    Folder {
        number: u32,
        /// How it was spelt by the first file in it: `Dir/a` and `dir/b` go into one
        /// folder on some systems and into two on others, unless both are spelt alike.
        spelt: String,
    },
}

impl Names {
    /// Finds a place for a file, changing its path if somebody is there already.
    fn place(&mut self, path: &mut [String]) {
        let Some(last) = path.len().checked_sub(1) else { return };
        let mut within = 0;
        for (depth, part) in path.iter_mut().enumerate() {
            if depth == last {
                *part = self.file(within, part);
            } else {
                (*part, within) = self.folder(within, part);
            }
        }
    }

    fn file(&mut self, within: u32, name: &str) -> String {
        let key = (within, folded(name));
        let name = if self.taken.contains_key(&key) { self.free(key, name, true) } else { name.to_owned() };
        self.taken.insert((within, folded(&name)), Taken::File);
        name
    }

    /// The folder of this name in folder `within`, as it is spelt and by its number.
    fn folder(&mut self, within: u32, name: &str) -> (String, u32) {
        let key = (within, folded(name));
        match self.taken.get(&key) {
            None => {
                let number = self.another_folder();
                self.taken.insert(key, Taken::Folder { number, spelt: name.to_owned() });
                (name.to_owned(), number)
            }
            Some(Taken::Folder { number, spelt }) => (spelt.clone(), *number),
            Some(Taken::File) => match self.moved.get(&key) {
                Some(moved) => moved.clone(),
                None => {
                    let free = self.free(key.clone(), name, false);
                    let number = self.another_folder();
                    self.taken.insert((within, folded(&free)), Taken::Folder { number, spelt: free.clone() });
                    self.moved.insert(key, (free.clone(), number));
                    (free, number)
                }
            },
        }
    }

    fn another_folder(&mut self) -> u32 {
        self.folders += 1;
        self.folders
    }

    /// `name` with the first number after it that nobody in the folder has.
    fn free(&mut self, key: (u32, String), name: &str, is_file: bool) -> String {
        let within = key.0;
        let number = self.tried.entry(key).or_insert(1);
        loop {
            // The number goes before a file's ending, so that it stays the kind of file it was.
            let (stem, ending) = name.split_at(ending_at(name).filter(|_| is_file).unwrap_or(name.len()));
            let numbered = format!("{stem} ({number}){ending}");
            *number += 1;
            if !self.taken.contains_key(&(within, folded(&numbered))) {
                return numbered;
            }
        }
    }
}

/// Each of `items` once, in the order they came.
fn unique<T: Clone + Eq + Hash>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|item| seen.insert(item.clone())).collect()
}

/// An address somebody will be connected to, without the blanks around it. One that is
/// not text, or has a line break or the like inside, is nothing anybody meant, and would
/// be trouble for whoever writes it into a request.
fn address(node: &Node<'_>) -> Option<String> {
    let address = node.as_str()?.trim();
    (!address.is_empty() && !address.chars().any(char::is_control)).then(|| address.to_owned())
}

fn trackers(root: &Node<'_>) -> Vec<Vec<String>> {
    let mut seen = HashSet::new();
    let mut tiers = Vec::new();
    for tier in root.get("announce-list").and_then(Node::as_list).into_iter().flatten() {
        // A tier is a list of addresses. Some makers wrote the addresses with no lists
        // around them, and such an address is a tier of its own.
        let written = tier.as_list().unwrap_or(std::slice::from_ref(tier));
        let tier: Vec<String> =
            written.iter().filter_map(address).filter(|tracker| seen.insert(tracker.clone())).collect();
        if !tier.is_empty() {
            tiers.push(tier);
        }
    }
    if tiers.is_empty() {
        tiers.extend(root.get("announce").and_then(address).map(|tracker| vec![tracker]));
    }
    tiers
}

/// The addresses under `key`, which is a list of them or just one, that are of one of
/// `schemes`.
fn seeds(root: &Node<'_>, key: &str, schemes: &[&str]) -> Vec<String> {
    let Some(written) = root.get(key) else { return Vec::new() };
    let written = written.as_list().unwrap_or(std::slice::from_ref(written));
    let known = |seed: &String| {
        seed.split_once("://").is_some_and(|(scheme, rest)| {
            !rest.is_empty() && schemes.iter().any(|known| scheme.eq_ignore_ascii_case(known))
        })
    };
    unique(written.iter().filter_map(address).filter(known))
}

fn nodes(root: &Node<'_>) -> Vec<(String, u16)> {
    let node = |node: &Node<'_>| {
        let [host, port] = node.as_list()? else { return None };
        let port = u16::try_from(port.as_int()?).ok().filter(|port| *port != 0)?;
        Some((address(host)?, port))
    };
    unique(root.get("nodes").and_then(Node::as_list).into_iter().flatten().filter_map(node))
}

fn similar<'a>(dict: &'a Node<'_>) -> impl Iterator<Item = [u8; 20]> + 'a {
    let listed = dict.get("similar").and_then(Node::as_list).into_iter().flatten();
    listed.filter_map(|hash| hash.as_bytes()?.try_into().ok())
}

fn collections<'a>(dict: &'a Node<'_>) -> impl Iterator<Item = String> + 'a {
    let listed = dict.get("collections").and_then(Node::as_list).into_iter().flatten();
    listed.filter_map(|name| name.as_bytes().map(shown)).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bencode::Item;

    const PIECE: u64 = 16384;

    fn int(n: u64) -> Item {
        Item::Int(n as i64)
    }

    fn list_of(parts: &[&str]) -> Item {
        Item::list(parts.iter().map(|part| Item::from(*part)))
    }

    fn hashes(count: u64, width: usize) -> Item {
        Item::Bytes((0..count as usize * width).map(|i| i as u8).collect())
    }

    /// A v1 torrent of one file.
    fn single(name: &str, length: u64) -> Item {
        Item::dict([
            ("name", Item::from(name)),
            ("length", int(length)),
            ("piece length", int(PIECE)),
            ("pieces", hashes(length.div_ceil(PIECE), 20)),
        ])
    }

    /// A file of a v1 list, its path written with `/` between the parts.
    fn file(path: &str, length: u64) -> Item {
        Item::dict([("path", Item::list(path.split('/').map(Item::from))), ("length", int(length))])
    }

    fn padding(length: u64) -> Item {
        let mut pad = file(&format!(".pad/{length}"), length);
        pad.insert("attr", "p");
        pad
    }

    /// A v1 torrent of a folder of files.
    fn folder(name: &str, files: Vec<Item>) -> Item {
        let size: i64 = files
            .iter()
            .map(|file| {
                if let Item::Dict(file) = file
                    && let Some(Item::Int(n)) = file.get(&b"length"[..])
                {
                    *n
                } else {
                    0
                }
            })
            .sum();
        Item::dict([
            ("name", Item::from(name)),
            ("files", Item::list(files)),
            ("piece length", int(PIECE)),
            ("pieces", hashes((size as u64).div_ceil(PIECE), 20)),
        ])
    }

    fn folder_of(paths: &[&str]) -> Item {
        folder("folder", paths.iter().map(|path| file(path, 10)).collect())
    }

    /// The hashes of the pieces of a made-up file, which goes by one byte: no two files
    /// have the same, and no two pieces of one file.
    fn layer_of(file: u8, pieces: u64) -> Vec<Sha256Digest> {
        (0..pieces).map(|piece| sha256(&[file, piece as u8])).collect()
    }

    /// The pieces root such a file has. Of one larger than a piece it is what the hashes
    /// of its pieces come to, as it has to be; of a smaller one, its byte 32 times.
    fn root_of(file: u8, length: u64) -> Sha256Digest {
        if length <= PIECE {
            return Sha256Digest([file; 32]);
        }
        let height = merkle::piece_layer_height(PIECE as u32).unwrap();
        merkle::root_of_layer(&layer_of(file, length.div_ceil(PIECE)), height)
    }

    /// A file of a v2 tree, to go under its name.
    fn leaf(length: u64, file: u8) -> Item {
        let mut said = Item::dict([("length", int(length))]);
        if length > 0 {
            said.insert("pieces root", root_of(file, length).0.to_vec());
        }
        Item::dict([("", said)])
    }

    fn tree<const N: usize>(entries: [(&str, Item); N]) -> Item {
        Item::dict(entries)
    }

    /// A v2 torrent.
    fn v2_torrent(name: &str, tree: Item) -> Item {
        Item::dict([
            ("name", Item::from(name)),
            ("piece length", int(PIECE)),
            ("meta version", int(2)),
            ("file tree", tree),
        ])
    }

    /// A hybrid torrent: `a.bin` of a piece and some, padding up to the next piece, and
    /// `b.bin` of one piece exactly.
    fn hybrid() -> Item {
        hybrid_of(
            vec![file("a.bin", 20000), padding(12768), file("b.bin", PIECE)],
            tree([("a.bin", leaf(20000, 0xaa)), ("b.bin", leaf(PIECE, 0xbb))]),
        )
    }

    fn hybrid_of(files: Vec<Item>, tree: Item) -> Item {
        let mut info = folder("hybrid", files);
        info.insert("meta version", int(2));
        info.insert("file tree", tree);
        info
    }

    /// What `piece layers` has for a made-up file of `length` bytes: its root, and the
    /// hashes of `count` pieces, which are the right ones if that is how many it has.
    fn layer(file: u8, length: u64, count: u64) -> (Vec<u8>, Item) {
        let hashes: Vec<u8> = layer_of(file, count).iter().flat_map(|hash| hash.0).collect();
        (root_of(file, length).0.to_vec(), Item::Bytes(hashes))
    }

    fn layers<const N: usize>(layers: [(u8, u64, u64); N]) -> Item {
        Item::dict(layers.map(|(file, length, count)| layer(file, length, count)))
    }

    fn torrent(info: &Item) -> Item {
        Item::dict([("info", info.clone())])
    }

    fn read(torrent: &Item) -> Result<Metainfo, Error> {
        Metainfo::from_bytes(&torrent.encode(), &Limits::default())
    }

    /// Reads an `info` on its own, as it comes from peers.
    fn bare(info: &Item) -> Result<Info, Error> {
        Info::from_bytes(&info.encode(), &Limits::default()).map(|(info, _)| info)
    }

    fn error(item: &Item) -> Error {
        bare(item).unwrap_err()
    }

    fn with(mut item: Item, key: &str, value: impl Into<Item>) -> Item {
        item.insert(key, value);
        item
    }

    fn without(mut item: Item, key: &str) -> Item {
        if let Item::Dict(entries) = &mut item {
            entries.remove(key.as_bytes());
        }
        item
    }

    fn paths(info: &Info) -> Vec<String> {
        info.files.iter().map(|file| file.path.join("/")).collect()
    }

    fn placed(paths_written: &[&str]) -> Vec<String> {
        paths(&bare(&folder_of(paths_written)).unwrap())
    }

    fn offsets(info: &Info) -> Vec<u64> {
        info.layout.files().iter().map(|file| file.offset).collect()
    }

    fn sha1(bytes: &[u8]) -> Sha1Digest {
        Sha1Digest(Sha1::digest(bytes).into())
    }

    fn sha256(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest(Sha256::digest(bytes).into())
    }

    #[test]
    fn a_torrent_of_one_file() {
        let written = single("ubuntu.iso", 3 * PIECE + 5);
        let meta = read(&torrent(&written)).unwrap();
        let info = &meta.info;
        assert_eq!(meta.info_hash, InfoHash::V1(sha1(&written.encode())));
        assert_eq!(info.raw, written.encode());
        assert_eq!((info.version, info.single_file), (Version::V1, true));
        assert_eq!((info.name.as_str(), info.piece_length), ("ubuntu.iso", PIECE as u32));
        assert_eq!(paths(info), ["ubuntu.iso"]);
        assert_eq!((info.piece_count(), info.total_size()), (4, 3 * PIECE + 5));
        assert_eq!(info.layout.piece_len(3), 5);
        assert_eq!(info.piece_hash_v1(0), Some(Sha1Digest(std::array::from_fn(|i| i as u8))));
        assert_eq!(info.piece_hash_v1(3), Some(Sha1Digest(std::array::from_fn(|i| 60 + i as u8))));
        assert_eq!(info.piece_hash_v1(4), None);
        let file = &info.files[0];
        assert!(!file.padding && !file.executable && !file.hidden);
        assert_eq!((file.length, &file.symlink, file.pieces_root), (3 * PIECE + 5, &None, None));
        assert!(!info.private);
        assert_eq!((&info.source, &meta.comment, meta.creation_date), (&None, &None, None));
        assert!(
            meta.announce.is_empty()
                && meta.web_seeds.is_empty()
                && meta.nodes.is_empty()
                && meta.piece_layers.is_empty()
        );
    }

    #[test]
    fn a_torrent_of_files_in_folders() {
        let written = folder(
            "album",
            vec![
                file("cover.jpg", 100),
                file("disc 1/01.flac", 2 * PIECE),
                file("disc 1/02.flac", 7),
                file("disc 2/01.flac", PIECE),
            ],
        );
        let info = bare(&written).unwrap();
        assert_eq!((info.version, info.single_file), (Version::V1, false));
        assert_eq!(info.name, "album");
        assert_eq!(paths(&info), ["cover.jpg", "disc 1/01.flac", "disc 1/02.flac", "disc 2/01.flac"]);
        assert_eq!(info.files[1].path, ["disc 1", "01.flac"]);
        // End to end: the second file starts where the first stops, in the middle of a piece.
        assert_eq!(offsets(&info), [0, 100, 100 + 2 * PIECE, 107 + 2 * PIECE]);
        assert_eq!((info.piece_count(), info.total_size()), (4, 107 + 3 * PIECE));
        assert!(info.layout.is_shared(0));
    }

    #[test]
    fn the_hash_is_of_the_info_as_it_was_written() {
        // Keys out of order, and a number with a zero before it.
        let mut raw = b"d6:pieces20:".to_vec();
        raw.extend([7; 20]);
        raw.extend(b"4:name5:a.txt6:lengthi05e12:piece lengthi16384ee");
        let mut file = Item::dict([("info", Item::Raw(raw.clone())), ("comment", Item::from("odd"))]).encode();
        let meta = Metainfo::from_bytes(&file, &Limits::default()).unwrap();
        assert_eq!(meta.info_hash, InfoHash::V1(sha1(&raw)));
        assert_eq!(meta.info.raw, raw);
        assert_eq!(meta.info.files[0].length, 5);
        let tidy = Item::from(&bencode::decode(&raw, bencode::Limits::FILE).unwrap().root).encode();
        assert_ne!(sha1(&tidy), sha1(&raw), "written again it is another torrent");

        // Whatever follows the dictionary is not the torrent.
        file.extend(b"\r\n<html>");
        assert_eq!(Metainfo::from_bytes(&file, &Limits::default()).unwrap(), meta);

        // On its own, as peers give it: the same torrent, and nothing may follow it.
        assert_eq!(Info::from_bytes(&raw, &Limits::default()), Ok((meta.info.clone(), meta.info_hash)));
        raw.push(b'e');
        assert!(
            matches!(Info::from_bytes(&raw, &Limits::default()), Err(Error::Bencode(e)) if e.kind == bencode::ErrorKind::Trailing)
        );
    }

    #[test]
    fn a_v2_torrent_is_hashed_as_written_too() {
        let files = tree([("a.bin", leaf(100, 1))]).encode();
        let raw = [&b"d4:name1:x12:piece lengthi16384e12:meta versioni02e9:file tree"[..], &files, b"e"].concat();
        assert!(!bencode::decode(&raw, bencode::Limits::FILE).unwrap().canonical);
        let (info, hash) = Info::from_bytes(&raw, &Limits::default()).unwrap();
        assert_eq!(hash, InfoHash::V2(sha256(&raw)));
        assert_eq!(info.version, Version::V2);
        assert_eq!(info.raw, raw);
    }

    #[test]
    fn a_v2_torrent_starts_every_file_on_a_piece() {
        let files = tree([
            ("big.bin", leaf(40000, 0x11)),
            ("dir", tree([("empty", leaf(0, 0)), ("small.txt", leaf(100, 0x22))])),
        ]);
        let written = v2_torrent("data", files);
        let whole = with(torrent(&written), "piece layers", layers([(0x11, 40000, 3)]));
        let meta = read(&whole).unwrap();
        let info = &meta.info;
        assert_eq!(meta.info_hash, InfoHash::V2(sha256(&written.encode())));
        assert_eq!((info.version, info.single_file, info.v1_pieces.is_none()), (Version::V2, false, true));
        assert_eq!(paths(info), ["big.bin", "dir/empty", "dir/small.txt"]);
        assert_eq!(offsets(info), [0, 40000, 3 * PIECE]);
        assert_eq!((info.piece_count(), info.total_size()), (4, 40100));
        assert_eq!(
            info.layout.piece_len(2),
            40000 - 2 * PIECE as u32,
            "the piece a file ends in is as short as the file leaves it"
        );
        assert_eq!(info.layout.piece_len(3), 100);
        assert_eq!(info.files[0].pieces_root, Some(root_of(0x11, 40000)));
        assert_eq!(info.files[1].pieces_root, None, "a file of nothing has no root");
        assert_eq!(info.files[2].pieces_root, Some(Sha256Digest([0x22; 32])));
        assert_eq!(info.piece_hash_v1(0), None);

        // A layer for the file that is larger than a piece, and for that one only.
        assert_eq!(meta.piece_layers.len(), 1);
        assert_eq!(meta.piece_layers[&root_of(0x11, 40000)], layer_of(0x11, 3));
        // And with that, what every piece is to hash to: those of the file that has a
        // layer what the layer says, and the one that is all of its file, the file's
        // root. The description alone does not say as much.
        let sums: Vec<V2Piece> =
            layer_of(0x11, 3).into_iter().map(|sum| V2Piece { sum, alone: false }).collect::<Vec<_>>();
        let small = V2Piece { sum: Sha256Digest([0x22; 32]), alone: true };
        assert_eq!(info.v2_pieces, Some([&sums[..], &[small]].concat()));
        assert_eq!(Info::from_bytes(&written.encode(), &Limits::default()).unwrap().0.v2_pieces, None);
    }

    #[test]
    fn a_description_takes_what_its_pieces_are_to_hash_to_from_wherever_it_comes() {
        // Two files of three pieces that are the same file, one of less than a piece,
        // one of nothing and one of five pieces.
        let files = tree([
            ("a.bin", leaf(40000, 0x11)),
            ("b.bin", leaf(100, 0x33)),
            ("c.bin", leaf(40000, 0x11)),
            ("d.bin", leaf(0, 0)),
            ("e.bin", leaf(70000, 0x22)),
        ]);
        let written = v2_torrent("several", files).encode();
        let (mut info, _) = Info::from_bytes(&written, &Limits::default()).unwrap();
        let (three, five) = (root_of(0x11, 40000), root_of(0x22, 70000));
        assert_eq!((info.layers_wanted(), &info.v2_pieces), (Some(vec![(three, 3), (five, 5)]), &None));
        // Not without all of them, nor with one that is another file's, or has a
        // hash too few, or one too many that stands for no piece.
        let right = BTreeMap::from([(three, layer_of(0x11, 3)), (five, layer_of(0x22, 5))]);
        let with = |root: Sha256Digest, layer: Vec<Sha256Digest>| {
            let mut layers = right.clone();
            layers.insert(root, layer);
            layers
        };
        let padded = [layer_of(0x11, 3), vec![merkle::pad_hash(0)]].concat();
        assert_eq!(merkle::root_of_layer(&padded, 0), merkle::root_of_layer(&layer_of(0x11, 3), 0));
        let wrong = [
            BTreeMap::new(),
            BTreeMap::from([(three, layer_of(0x11, 3))]),
            with(three, layer_of(0x22, 3)),
            with(five, layer_of(0x22, 4)),
            with(three, padded),
        ];
        for layers in wrong {
            assert!(!info.take_layers(&layers) && info.v2_pieces.is_none());
        }
        assert!(info.take_layers(&right));
        let pieces = info.v2_pieces.clone().unwrap();
        assert_eq!(pieces.len(), 3 + 1 + 3 + 5);
        assert_eq!(
            (pieces[3], pieces[7]),
            (V2Piece { sum: root_of(0x33, 100), alone: true }, V2Piece { sum: layer_of(0x22, 5)[0], alone: false })
        );
        // And written with its description as a `.torrent` file, it is that torrent.
        let meta = Metainfo::from_bytes(&with_piece_layers(&written, &right), &Limits::default()).unwrap();
        assert_eq!((meta.info.v2_pieces, &meta.piece_layers), (Some(pieces), &right));
        assert_eq!(meta.info_hash.v2(), Some(sha256(&written)));
        // One of files of no more than a piece each wants nothing, and has it.
        let written = v2_torrent("small", tree([("a.bin", leaf(100, 1)), ("b.bin", leaf(PIECE, 2))])).encode();
        let (mut info, _) = Info::from_bytes(&written, &Limits::default()).unwrap();
        assert!(info.layers_wanted() == Some(Vec::new()) && info.take_layers(&BTreeMap::new()));
        assert_eq!(info.v2_pieces.map(|pieces| pieces.len()), Some(2));
        // And a torrent of the first version has no such thing.
        let (mut info, _) = Info::from_bytes(&hybrid().encode(), &Limits::default()).unwrap();
        assert!(info.layers_wanted().is_none() && !info.take_layers(&right));
    }

    #[test]
    fn a_piece_of_a_v2_torrent_is_right_by_the_hashes_of_its_blocks() {
        // Pieces of two blocks: a file of three pieces and a block, one of a block and
        // some, which is a piece by itself, one of nothing, and one of a hundred bytes.
        // No two pieces of a file alike: what is in it does not come round with the blocks.
        let content = |length: usize, seed: usize| (0..length).map(|at| (at * seed % 251) as u8).collect::<Vec<u8>>();
        let (big, middling, small) = (content(100_000, 3), content(20_000, 5), content(100, 7));
        let entry = |file: &[u8]| {
            let root = merkle::file_root(&merkle::leaves_of(file));
            Item::dict([(
                "",
                Item::dict([("length", int(file.len() as u64)), ("pieces root", Item::from(&root.0[..]))]),
            )])
        };
        let nothing = Item::dict([("", Item::dict([("length", int(0))]))]);
        let written = Item::dict([
            ("name", Item::from("data")),
            ("piece length", int(2 * u64::from(BLOCK))),
            ("meta version", int(2)),
            ("file tree", tree([("a", entry(&big)), ("b", entry(&middling)), ("c", nothing), ("d", entry(&small))])),
        ]);
        let leaves = merkle::leaves_of(&big);
        let layer: Vec<u8> = merkle::piece_layer(&leaves, 2).iter().flat_map(|sum| sum.0).collect();
        let layers = Item::dict([(merkle::file_root(&leaves).0.to_vec(), Item::Bytes(layer))]);
        let info = read(&with(torrent(&written), "piece layers", layers)).unwrap().info;
        assert_eq!(info.piece_count(), 6);
        // Every piece, by the blocks it has: the last of a file by as many as are left.
        let all = [&big[..], &middling[..], &small[..]];
        let pieces: Vec<&[u8]> = all.iter().flat_map(|file| file.chunks(2 * BLOCK as usize)).collect();
        let hashes = |piece: &[u8]| piece.chunks(BLOCK as usize).map(sha256).collect::<Vec<Sha256Digest>>();
        for (piece, bytes) in pieces.iter().enumerate() {
            assert_eq!(info.layout.piece_len(piece as u32) as usize, bytes.len());
            assert_eq!(info.piece_is_right_v2(piece as u32, &hashes(bytes)), Some(true), "piece {piece}");
            // Not with one byte of it another, nor as another piece, nor with a block
            // too few or none.
            let mut wrong = bytes.to_vec();
            wrong[bytes.len() / 2] ^= 1;
            assert_eq!(info.piece_is_right_v2(piece as u32, &hashes(&wrong)), Some(false));
            let other = (piece as u32 + 1) % 6;
            assert_eq!(info.piece_is_right_v2(other, &hashes(bytes)), Some(false));
            assert_eq!(info.piece_is_right_v2(piece as u32, &[]), Some(false));
        }
        assert_eq!(info.piece_is_right_v2(0, &hashes(pieces[0])[..1]), Some(false));
        // Of every block it has and no more. The root of a file of two blocks is not
        // the one block of it; and the leaf of nothing that fills up a file's last
        // piece, which its tree has there, is no block of the piece.
        let root = merkle::file_root(&merkle::leaves_of(&middling));
        assert_eq!((info.layout.blocks_in(4), info.piece_is_right_v2(4, &[root])), (2, Some(false)));
        let filled = [hashes(pieces[3])[0], Sha256Digest([0; 32])];
        assert!(merkle::verify_piece(&filled, 2, &info.v2_pieces.as_ref().unwrap()[3].sum));
        assert_eq!((info.layout.blocks_in(3), info.piece_is_right_v2(3, &filled)), (1, Some(false)));
        // No such piece; and nothing is known of one whose layers are not here.
        assert_eq!(info.piece_is_right_v2(6, &hashes(pieces[0])), None);
        let alone = Info::from_bytes(&written.encode(), &Limits::default()).unwrap().0;
        assert_eq!(alone.piece_is_right_v2(0, &hashes(pieces[0])), None);
    }

    #[test]
    fn piece_layers_must_be_there_and_of_the_right_length() {
        let written = v2_torrent(
            "data",
            tree([
                ("big.bin", leaf(40000, 0x11)),
                ("one piece", leaf(PIECE, 0x22)),
                ("other.bin", leaf(PIECE + 1, 0x33)),
            ]),
        );
        let whole = |layers: Item| read(&with(torrent(&written), "piece layers", layers));
        assert!(whole(layers([(0x11, 40000, 3), (0x33, PIECE + 1, 2)])).is_ok());
        assert_eq!(read(&torrent(&written)).unwrap_err(), Error::NoPieceLayer { file: 0 });
        assert_eq!(whole(layers([(0x11, 40000, 3)])).unwrap_err(), Error::NoPieceLayer { file: 2 });
        assert_eq!(
            whole(layers([(0x11, 40000, 2), (0x33, PIECE + 1, 2)])).unwrap_err(),
            Error::WrongPieceLayer { file: 0, expected: 3, got: 64 }
        );
        assert_eq!(
            whole(layers([(0x11, 40000, 3), (0x33, PIECE + 1, 3)])).unwrap_err(),
            Error::WrongPieceLayer { file: 2, expected: 2, got: 96 }
        );
        let big = root_of(0x11, 40000).0.to_vec();
        let ragged = Item::dict([(big.clone(), Item::Bytes(vec![0; 97])), layer(0x33, PIECE + 1, 2)]);
        assert_eq!(whole(ragged).unwrap_err(), Error::WrongPieceLayer { file: 0, expected: 3, got: 97 });
        let not_hashes = Item::dict([(big.clone(), int(3)), layer(0x33, PIECE + 1, 2)]);
        assert_eq!(whole(not_hashes).unwrap_err(), Error::NoPieceLayer { file: 0 });

        // Layers nobody needs are passed over: of a file of one piece, of no file at all.
        let more = whole(layers([(0x11, 40000, 3), (0x22, PIECE, 1), (0x33, PIECE + 1, 2), (0x44, 0, 9)])).unwrap();
        let mut kept = vec![root_of(0x11, 40000), root_of(0x33, PIECE + 1)];
        kept.sort();
        assert_eq!(more.piece_layers.keys().copied().collect::<Vec<_>>(), kept);

        // The right number of hashes that are not the file's: they are outside what the
        // torrent's hash covers, and all that says they are its pieces is that they hash
        // up to the root. One bit of one of them wrong, and they do not.
        let (root, Item::Bytes(mut hashes)) = layer(0x11, 40000, 3) else { unreachable!() };
        hashes[40] ^= 1;
        let forged = Item::dict([(root, Item::Bytes(hashes)), layer(0x33, PIECE + 1, 2)]);
        assert_eq!(whole(forged).unwrap_err(), Error::BadPieceLayer { file: 0 });
        // And another file's hashes, though good ones, are not this file's.
        let swapped = Item::dict([layer(0x11, 40000, 3), (root_of(0x33, PIECE + 1).0.to_vec(), layer(0x34, 0, 2).1)]);
        assert_eq!(whole(swapped).unwrap_err(), Error::BadPieceLayer { file: 2 });

        // From peers the `info` comes alone, and the layers are asked for afterwards.
        assert!(bare(&written).is_ok());
    }

    #[test]
    fn a_hybrid_torrent_is_both_at_once() {
        let written = hybrid();
        let meta = read(&with(torrent(&written), "piece layers", layers([(0xaa, 20000, 2)]))).unwrap();
        let info = &meta.info;
        let raw = written.encode();
        assert_eq!(meta.info_hash, InfoHash::Hybrid { v1: sha1(&raw), v2: sha256(&raw) });
        assert_eq!((info.version, info.single_file), (Version::Hybrid, false));
        // The v1 list, padding and all, end to end: which is every real file on a piece.
        assert_eq!(paths(info), ["a.bin", ".pad/12768", "b.bin"]);
        assert_eq!(info.files.iter().map(|file| file.padding).collect::<Vec<_>>(), [false, true, false]);
        assert_eq!(offsets(info), [0, 20000, 2 * PIECE]);
        assert_eq!((info.piece_count(), info.total_size()), (3, 20000 + PIECE));
        assert_eq!(info.layout.size(), 3 * PIECE);
        assert_eq!(info.files[0].pieces_root, Some(root_of(0xaa, 20000)));
        assert_eq!(info.files[1].pieces_root, None);
        assert_eq!(info.files[2].pieces_root, Some(Sha256Digest([0xbb; 32])));
        assert!(info.piece_hash_v1(2).is_some() && info.piece_hash_v1(3).is_none());
        assert_eq!(meta.piece_layers[&root_of(0xaa, 20000)].len(), 2);
        assert_eq!(read(&torrent(&written)).unwrap_err(), Error::NoPieceLayer { file: 0 });

        // One file and no folder, said twice.
        let alone = with(
            with(single("a.bin", 20000), "meta version", int(2)),
            "file tree",
            tree([("a.bin", leaf(20000, 0xaa))]),
        );
        let info = bare(&alone).unwrap();
        assert_eq!((info.version, info.single_file, paths(&info)), (Version::Hybrid, true, vec!["a.bin".to_owned()]));
        assert_eq!(info.files[0].pieces_root, Some(root_of(0xaa, 20000)));
    }

    #[test]
    fn a_hybrid_whose_halves_disagree_is_refused() {
        let files = || vec![file("a.bin", 20000), padding(12768), file("b.bin", PIECE)];
        let both = || tree([("a.bin", leaf(20000, 0xaa)), ("b.bin", leaf(PIECE, 0xbb))]);
        assert!(bare(&hybrid_of(files(), both())).is_ok());

        // Another name, another length, a file more on either side.
        let renamed = tree([("a.bin", leaf(20000, 0xaa)), ("c.bin", leaf(PIECE, 0xbb))]);
        assert_eq!(error(&hybrid_of(files(), renamed)), Error::HybridFilesDiffer);
        let shorter = tree([("a.bin", leaf(20000, 0xaa)), ("b.bin", leaf(PIECE - 1, 0xbb))]);
        assert_eq!(error(&hybrid_of(files(), shorter)), Error::HybridFilesDiffer);
        let more = tree([("a.bin", leaf(20000, 0xaa)), ("b.bin", leaf(PIECE, 0xbb)), ("c.bin", leaf(1, 0xcc))]);
        assert_eq!(error(&hybrid_of(files(), more)), Error::HybridFilesDiffer);
        let fewer = tree([("a.bin", leaf(20000, 0xaa))]);
        assert_eq!(error(&hybrid_of(files(), fewer)), Error::HybridFilesDiffer);
        let folded = tree([("a.bin", leaf(20000, 0xaa)), ("b.bin", tree([("b.bin", leaf(PIECE, 0xbb))]))]);
        assert_eq!(error(&hybrid_of(files(), folded)), Error::HybridFilesDiffer);

        // The same files in another order.
        let swapped = vec![file("b.bin", PIECE), file("a.bin", 20000)];
        assert_eq!(error(&hybrid_of(swapped, both())), Error::HybridFilesDiffer);

        // The same files in the same order, but not where v2 peers would look for them:
        // no padding, so that `b.bin` starts in the middle of a piece; and padding of a
        // whole piece too much, so that it starts a piece late.
        let unpadded = vec![file("a.bin", 20000), file("b.bin", PIECE)];
        assert_eq!(error(&hybrid_of(unpadded, both())), Error::HybridLayoutsDiffer);
        let late = vec![file("a.bin", 20000), padding(12768 + PIECE), file("b.bin", PIECE)];
        assert_eq!(error(&hybrid_of(late, both())), Error::HybridLayoutsDiffer);
        let trailing = vec![file("a.bin", 20000), padding(12768), file("b.bin", PIECE), padding(PIECE)];
        assert_eq!(error(&hybrid_of(trailing, both())), Error::HybridLayoutsDiffer);

        // One file by one name, and by another.
        let alone = with(
            with(single("a.bin", 20000), "meta version", int(2)),
            "file tree",
            tree([("z.bin", leaf(20000, 0xaa))]),
        );
        assert_eq!(error(&alone), Error::HybridFilesDiffer);
    }

    #[test]
    fn what_is_wrong_with_a_piece_length() {
        let v1 = single("x", 100);
        assert_eq!(error(&without(v1.clone(), "piece length")), Error::NoPieceLength);
        assert_eq!(error(&with(v1.clone(), "piece length", int(0))), Error::NoPieceLength);
        assert_eq!(error(&with(v1.clone(), "piece length", Item::Int(-16384))), Error::NoPieceLength);
        assert_eq!(error(&with(v1.clone(), "piece length", "16384")), Error::NoPieceLength);
        assert_eq!(error(&with(v1.clone(), "piece length", int(1 << 32))), Error::PieceLengthTooLarge(1 << 32));
        // Any length will do for v1.
        assert!(bare(&with(v1, "piece length", int(1000))).is_ok());

        let v2 = v2_torrent("x", tree([("x", leaf(100, 1))]));
        assert!(bare(&v2).is_ok());
        assert!(bare(&with(v2.clone(), "piece length", int(1 << 20))).is_ok());
        assert_eq!(error(&with(v2.clone(), "piece length", int(8192))), Error::PieceLengthNotV2(8192));
        assert_eq!(error(&with(v2.clone(), "piece length", int(3 * PIECE))), Error::PieceLengthNotV2(3 * PIECE as u32));
        assert_eq!(error(&with(v2, "piece length", int(PIECE + 1))), Error::PieceLengthNotV2(PIECE as u32 + 1));
    }

    #[test]
    fn what_is_wrong_with_piece_hashes() {
        let v1 = single("x", 3 * PIECE);
        assert_eq!(error(&without(v1.clone(), "pieces")), Error::NoPieces);
        assert_eq!(error(&with(v1.clone(), "pieces", int(3))), Error::NoPieces);
        assert_eq!(error(&with(v1.clone(), "pieces", vec![0; 59])), Error::PiecesNotHashes(59));
        assert_eq!(error(&with(v1.clone(), "pieces", vec![0; 40])), Error::WrongPieceCount { expected: 3, got: 2 });
        assert_eq!(error(&with(v1.clone(), "pieces", vec![0; 80])), Error::WrongPieceCount { expected: 3, got: 4 });
        // In a hybrid they are counted against the v1 list, padding and all.
        assert_eq!(error(&with(hybrid(), "pieces", vec![0; 40])), Error::WrongPieceCount { expected: 3, got: 2 });
        assert_eq!(error(&with(v1.clone(), "length", int(0))), Error::Empty);
        assert_eq!(error(&with(with(v1, "length", int(0)), "pieces", "")), Error::Empty);
    }

    #[test]
    fn what_is_wrong_with_a_list_of_files() {
        let one = single("x", 100);
        let many = folder("x", vec![file("a", 100)]);
        assert_eq!(error(&without(one.clone(), "length")), Error::NoFiles);
        assert_eq!(error(&with(one.clone(), "files", Item::list([file("a", 100)]))), Error::LengthAndFiles);
        assert_eq!(error(&with(one.clone(), "length", Item::Int(-1))), Error::BadLength { file: 0 });
        assert_eq!(error(&with(one.clone(), "length", "100")), Error::BadLength { file: 0 });
        assert_eq!(error(&without(one.clone(), "name")), Error::NoName);
        assert_eq!(error(&with(one, "name", int(1))), Error::NoName);
        assert_eq!(error(&with(many.clone(), "files", Item::list([]))), Error::EmptyFiles);
        assert_eq!(error(&with(many.clone(), "files", "a")), Error::NoFiles);

        let files = |second: Item| with(many.clone(), "files", Item::list([file("a", 50), second]));
        assert!(bare(&files(file("b", 50))).is_ok());
        assert_eq!(error(&files(with(file("b", 50), "path", Item::list([])))), Error::NoPath { file: 1 });
        assert_eq!(error(&files(without(file("b", 50), "path"))), Error::NoPath { file: 1 });
        assert_eq!(error(&files(with(file("b", 50), "path", "b"))), Error::NoPath { file: 1 });
        assert_eq!(error(&files(with(file("b", 50), "path", Item::list([int(1)])))), Error::NoPath { file: 1 });
        assert_eq!(error(&files(Item::from("b"))), Error::NoPath { file: 1 });
        assert_eq!(error(&files(without(file("b", 50), "length"))), Error::BadLength { file: 1 });
        assert_eq!(error(&files(with(file("b", 50), "length", Item::Int(-50)))), Error::BadLength { file: 1 });

        assert_eq!(Info::from_bytes(b"le", &Limits::default()).unwrap_err(), Error::NotADictionary);
        assert_eq!(read(&Item::list([])).unwrap_err(), Error::NotADictionary);
        assert_eq!(read(&Item::dict([("announce", Item::from("x"))])).unwrap_err(), Error::NoInfo);
        assert_eq!(read(&Item::dict([("info", Item::from("x"))])).unwrap_err(), Error::NoInfo);
        assert!(matches!(Metainfo::from_bytes(b"d4:info", &Limits::default()), Err(Error::Bencode(_))));
    }

    #[test]
    fn more_than_the_limits_allow() {
        let limits = |change: fn(&mut Limits)| {
            let mut limits = Limits::default();
            change(&mut limits);
            limits
        };
        let three_pieces = single("x", 3 * PIECE).encode();
        let within = Info::from_bytes(&three_pieces, &limits(|l| l.max_pieces = 3));
        assert!(within.is_ok());
        let pieces = Info::from_bytes(&three_pieces, &limits(|l| l.max_pieces = 2));
        assert_eq!(pieces.unwrap_err(), Error::TooManyPieces { limit: 2 });

        let two_files = folder_of(&["a", "b"]).encode();
        assert!(Info::from_bytes(&two_files, &limits(|l| l.max_files = 2)).is_ok());
        assert_eq!(
            Info::from_bytes(&two_files, &limits(|l| l.max_files = 1)).unwrap_err(),
            Error::TooManyFiles { limit: 1 }
        );
        let two_leaves = v2_torrent("x", tree([("a", leaf(1, 1)), ("b", leaf(1, 2))])).encode();
        assert!(Info::from_bytes(&two_leaves, &limits(|l| l.max_files = 2)).is_ok());
        assert_eq!(
            Info::from_bytes(&two_leaves, &limits(|l| l.max_files = 1)).unwrap_err(),
            Error::TooManyFiles { limit: 1 }
        );

        let size = three_pieces.len();
        assert_eq!(size, 119);
        assert!(Info::from_bytes(&three_pieces, &limits(|l| l.max_bytes = 119)).is_ok());
        assert_eq!(
            Info::from_bytes(&three_pieces, &limits(|l| l.max_bytes = 118)).unwrap_err(),
            Error::TooLong { size, limit: 118 }
        );
        let whole = torrent(&single("x", PIECE)).encode();
        let short = Metainfo::from_bytes(&whole, &limits(|l| l.max_bytes = 10));
        assert_eq!(short.unwrap_err(), Error::TooLong { size: whole.len(), limit: 10 });
        let shallow = Metainfo::from_bytes(&whole, &limits(|l| l.bencode.items = 3));
        assert!(matches!(shallow, Err(Error::Bencode(e)) if e.kind == bencode::ErrorKind::TooMany));

        // Sizes no hashes could be counted for, and sizes that cannot be counted at all.
        let huge = with(single("x", 1), "length", Item::Int(i64::MAX));
        assert_eq!(error(&huge), Error::TooManyPieces { limit: 0x20_0000 });
        let beyond = with(
            folder_of(&["a"]),
            "files",
            Item::list([file("a", i64::MAX as u64), file("b", i64::MAX as u64), file("c", 2)]),
        );
        assert_eq!(error(&beyond), Error::TooLarge);
    }

    #[test]
    fn a_small_tree_cannot_be_a_list_of_gigabytes() {
        // Folders fifty deep, and a hundred files at the bottom: a hundred names in the
        // tree for the files and fifty for the folders, and five thousand and a hundred
        // when every file's path is written out.
        let bottom = Item::Dict((0..100).map(|i| (format!("{i:03}").into_bytes(), leaf(1, 1))).collect());
        let deep =
            |name: &str| v2_torrent("x", (0..50).fold(bottom.clone(), |inside, _| tree([(name, inside)]))).encode();
        let limits = |items: usize, max_bytes: usize| Limits {
            bencode: bencode::Limits { depth: 100, items },
            max_bytes,
            ..Limits::default()
        };
        let short = deep("d");
        assert_eq!(Info::from_bytes(&short, &limits(5100, 1 << 20)).unwrap().0.files.len(), 100);
        assert_eq!(Info::from_bytes(&short, &limits(5099, 1 << 20)).unwrap_err(), Error::FileTreeTooLarge);
        // The same with names of some length: 50 KiB of them in the tree, 5 MiB written out.
        let long = deep(&"d".repeat(1024));
        assert!(long.len() < 64 << 10);
        assert_eq!(Info::from_bytes(&long, &limits(5100, 100 * (50 * 1024 + 3))).unwrap().0.files.len(), 100);
        assert_eq!(Info::from_bytes(&long, &limits(5100, 1 << 20)).unwrap_err(), Error::FileTreeTooLarge);
        assert_eq!(
            Info::from_bytes(&long, &limits(5100, 100 * (50 * 1024 + 3) - 1)).unwrap_err(),
            Error::FileTreeTooLarge
        );
    }

    #[test]
    fn what_is_wrong_with_a_meta_version() {
        let v2 = v2_torrent("x", tree([("x", leaf(100, 1))]));
        assert_eq!(error(&with(v2.clone(), "meta version", int(3))), Error::UnknownVersion(3));
        assert_eq!(error(&with(v2.clone(), "meta version", int(1))), Error::UnknownVersion(1));
        assert_eq!(error(&without(v2.clone(), "meta version")), Error::FileTreeWithoutVersion);
        assert_eq!(error(&without(v2, "file tree")), Error::NoFileTree);
        // A later version is refused before anything else is looked at.
        assert_eq!(error(&with(single("x", 100), "meta version", int(3))), Error::UnknownVersion(3));
        assert_eq!(error(&with(single("x", 100), "meta version", int(2))), Error::NoFileTree);
        assert_eq!(bare(&with(single("x", 100), "meta version", int(1))).unwrap().version, Version::V1);
    }

    #[test]
    fn what_is_wrong_with_a_file_tree() {
        let of = |tree: Item| v2_torrent("x", tree);
        assert_eq!(error(&of(tree([]))), Error::EmptyFiles);
        assert_eq!(error(&of(tree([("dir", tree([]))]))), Error::EmptyFiles);
        assert_eq!(error(&of(Item::from("x"))), Error::BadFileTree);
        assert_eq!(error(&of(tree([("a", int(1))]))), Error::BadFileTree);
        assert_eq!(error(&of(tree([("a", tree([("", int(1))]))]))), Error::BadFileTree);
        assert_eq!(error(&of(tree([("", tree([("length", int(1))]))]))), Error::BadFileTree, "a file with no name");
        assert_eq!(
            error(&of(tree([("a", tree([("", Item::dict([("pieces root", Item::from(vec![1; 32]))]))]))]))),
            Error::BadLength { file: 0 }
        );
        assert_eq!(
            error(&of(tree([("a", tree([("", Item::dict([("length", Item::Int(-1))]))]))]))),
            Error::BadLength { file: 0 }
        );

        let rooted = |root: Item| {
            of(tree([("a", leaf(1, 1)), ("b", tree([("", Item::dict([("length", int(1)), ("pieces root", root)]))]))]))
        };
        assert!(bare(&rooted(Item::from(vec![2; 32]))).is_ok());
        assert_eq!(error(&rooted(Item::from(vec![2; 31]))), Error::BadPiecesRoot { file: 1 });
        assert_eq!(error(&rooted(Item::from(vec![2; 33]))), Error::BadPiecesRoot { file: 1 });
        assert_eq!(error(&rooted(int(2))), Error::BadPiecesRoot { file: 1 });
        assert_eq!(
            error(&of(tree([("a", tree([("", Item::dict([("length", int(1))]))]))]))),
            Error::BadPiecesRoot { file: 0 }
        );
        // A file of nothing needs no root, and one it has all the same is not looked at.
        let empty = of(tree([
            ("a", leaf(1, 1)),
            ("e", tree([("", Item::dict([("length", int(0)), ("pieces root", Item::from("short"))]))])),
        ]));
        assert_eq!(bare(&empty).unwrap().files[1].pieces_root, None);

        // The order of the tree is the order of the pieces, so it has to be an order.
        let files = [[&b"1:a"[..], &leaf(1, 1).encode()].concat(), [&b"1:b"[..], &leaf(1, 2).encode()].concat()];
        let written = |order: [usize; 2]| of(Item::Raw([&b"d"[..], &files[order[0]], &files[order[1]], b"e"].concat()));
        assert_eq!(paths(&bare(&written([0, 1])).unwrap()), ["a", "b"]);
        assert_eq!(error(&written([1, 0])), Error::FileTreeOutOfOrder);
        assert_eq!(error(&written([0, 0])), Error::FileTreeOutOfOrder);
    }

    #[test]
    fn one_file_or_a_folder_of_one() {
        // v1 says which by having a length or a list.
        let listed = bare(&folder("name", vec![file("name", 10)])).unwrap();
        assert_eq!((listed.single_file, paths(&listed)), (false, vec!["name".to_owned()]));
        // v2 has a tree either way: one file in it called what the torrent is called is
        // that file, and anything else is a folder.
        let alone = bare(&v2_torrent("movie.mkv", tree([("movie.mkv", leaf(10, 1))]))).unwrap();
        assert_eq!(
            (alone.single_file, alone.name.as_str(), paths(&alone)),
            (true, "movie.mkv", vec!["movie.mkv".to_owned()])
        );
        let other = bare(&v2_torrent("movie", tree([("movie.mkv", leaf(10, 1))]))).unwrap();
        assert_eq!(
            (other.single_file, other.name.as_str(), paths(&other)),
            (false, "movie", vec!["movie.mkv".to_owned()])
        );
        let deeper = bare(&v2_torrent("movie", tree([("movie", tree([("movie", leaf(10, 1))]))]))).unwrap();
        assert_eq!((deeper.single_file, paths(&deeper)), (false, vec!["movie/movie".to_owned()]));
        let two = bare(&v2_torrent("movie", tree([("movie", leaf(10, 1)), ("subs", leaf(10, 2))]))).unwrap();
        assert!(!two.single_file);
    }

    #[test]
    fn files_of_nothing_are_files() {
        let v1 = bare(&folder(
            "x",
            vec![file("first", 0), file("data", PIECE + 1), file("middle", 0), file("more", 5), file("last", 0)],
        ))
        .unwrap();
        assert_eq!(paths(&v1), ["first", "data", "middle", "more", "last"]);
        assert_eq!(v1.files.iter().map(|file| file.length).collect::<Vec<_>>(), [0, PIECE + 1, 0, 5, 0]);
        assert_eq!(offsets(&v1), [0, 0, PIECE + 1, PIECE + 1, PIECE + 6]);
        assert_eq!(v1.layout.pieces_of(2), 1..1);
        let v2 = bare(&v2_torrent("x", tree([("a", leaf(0, 0)), ("b", leaf(5, 1)), ("c", leaf(0, 0))]))).unwrap();
        assert_eq!((paths(&v2), v2.piece_count()), (vec!["a".to_owned(), "b".to_owned(), "c".to_owned()], 1));
        // But a torrent of nothing but such is no torrent.
        assert_eq!(error(&with(folder("x", vec![file("a", 0), file("b", 0)]), "pieces", "")), Error::Empty);
        assert_eq!(error(&v2_torrent("x", tree([("a", leaf(0, 0))]))), Error::Empty);
    }

    #[test]
    fn padding_keeps_its_place_and_is_marked() {
        let bitcomet = "_____padding_file_0_if you see this file, please update to BitComet 0.85 or above____";
        let written = folder(
            "x",
            vec![file("a", 100), padding(PIECE - 100), file("b", 100), file(bitcomet, PIECE - 100), file("c", 1)],
        );
        let info = bare(&written).unwrap();
        assert_eq!(info.files.iter().map(|file| file.padding).collect::<Vec<_>>(), [false, true, false, true, false]);
        assert_eq!(offsets(&info), [0, 100, PIECE, PIECE + 100, 2 * PIECE]);
        assert_eq!((info.total_size(), info.layout.size()), (201, 2 * PIECE + 1));
        assert_eq!(info.files[3].path, [bitcomet]);

        // Padding files are often all called the same, and take no name from anybody.
        let same = folder(
            "x",
            vec![file("a", 100), padding(PIECE - 100), file("b", 100), padding(PIECE - 100), file(".pad/16284", 1)],
        );
        assert_eq!(paths(&bare(&same).unwrap()), ["a", ".pad/16284", "b", ".pad/16284", ".pad/16284"]);
    }

    #[test]
    fn what_is_said_of_a_file() {
        let link = Item::dict([
            ("path", list_of(&["bin", "latest"])),
            ("attr", Item::from("l")),
            ("symlink path", list_of(&["..", "bin", "tool:1"])),
        ]);
        let written = folder(
            "x",
            vec![with(file("bin/tool", 100), "attr", "x"), with(file(".config", 5), "attr", "hx?"), link.clone()],
        );
        let info = bare(&written).unwrap();
        let said = |file: &File| (file.executable, file.hidden, file.symlink.is_some());
        assert_eq!(
            info.files.iter().map(said).collect::<Vec<_>>(),
            [(true, false, false), (true, true, false), (false, false, true)]
        );
        // A link takes no bytes, and where it points is made as safe as any path: it does
        // not lead out of the folder.
        assert_eq!(info.files[2].length, 0);
        assert_eq!(
            info.files[2].symlink.as_deref(),
            Some(&["_".to_owned(), "bin".to_owned(), "tool_1".to_owned()][..])
        );
        assert_eq!(offsets(&info), [0, 100, 105]);

        let files = |last: Item| folder("x", vec![file("a", 100), last]);
        assert!(bare(&files(with(link.clone(), "length", int(0)))).is_ok());
        assert_eq!(error(&files(with(link.clone(), "length", int(7)))), Error::LinkWithLength { file: 1 });
        // A link to nowhere is a file like any other, and as such needs a length.
        assert_eq!(error(&files(without(link.clone(), "symlink path"))), Error::BadLength { file: 1 });
        let plain = bare(&files(with(without(link, "symlink path"), "length", int(7)))).unwrap();
        assert_eq!((plain.files[1].length, &plain.files[1].symlink), (7, &None));

        // In a v2 tree the same is said in the leaf.
        let leaf_link = tree([("", Item::dict([("attr", Item::from("l")), ("symlink path", list_of(&["a"]))]))]);
        let exe = tree([(
            "",
            Item::dict([("attr", Item::from("x")), ("length", int(9)), ("pieces root", Item::from(vec![1; 32]))]),
        )]);
        let v2 = bare(&v2_torrent("x", tree([("a", exe), ("b", leaf_link)]))).unwrap();
        assert_eq!(v2.files.iter().map(said).collect::<Vec<_>>(), [(true, false, false), (false, false, true)]);
        assert_eq!(v2.files[1].symlink.as_deref(), Some(&["a".to_owned()][..]));
    }

    #[test]
    fn private_and_source_are_read_inside_info() {
        let plain = single("x", 100);
        let marked = with(with(plain.clone(), "private", int(1)), "source", "TRACKER");
        let outside = with(with(torrent(&plain), "private", int(1)), "source", "TRACKER");
        let meta = read(&outside).unwrap();
        assert_eq!((meta.info.private, &meta.info.source), (false, &None), "beside the info they say nothing");
        let info = bare(&marked).unwrap();
        assert_eq!((info.private, info.source.as_deref()), (true, Some("TRACKER")));
        assert!(!bare(&with(plain.clone(), "private", int(0))).unwrap().private);
        assert!(!bare(&with(plain.clone(), "private", int(2))).unwrap().private);
        assert!(!bare(&with(plain, "private", "1")).unwrap().private);
    }

    #[test]
    fn trackers_in_tiers() {
        let of = |entries: Vec<(&str, Item)>| {
            read(
                &entries
                    .into_iter()
                    .fold(torrent(&single("x", 100)), |torrent, (key, value)| with(torrent, key, value)),
            )
            .unwrap()
            .announce
        };
        let tiers = |tiers: &[&[&str]]| Item::list(tiers.iter().map(|tier| list_of(tier)));
        assert_eq!(
            of(vec![("announce", Item::from(" http://one.example/announce\n"))]),
            [["http://one.example/announce"]]
        );
        assert!(of(vec![("announce", Item::from(""))]).is_empty());
        assert!(of(vec![("announce", int(1))]).is_empty());

        let list = tiers(&[
            &["udp://a.example:1", "udp://b.example:2"],
            &[],
            &["", "udp://a.example:1", " "],
            &["udp://c.example:3", "udp://b.example:2", "udp://c.example:3"],
        ]);
        let expected = vec![vec!["udp://a.example:1", "udp://b.example:2"], vec!["udp://c.example:3"]];
        assert_eq!(of(vec![("announce-list", list.clone())]), expected);
        // With a list, `announce` is not looked at, though it names a tracker of its own.
        assert_eq!(
            of(vec![("announce-list", list), ("announce", Item::from("http://other.example/announce"))]),
            expected
        );
        // A list with nothing in it is no list.
        assert_eq!(
            of(vec![("announce-list", tiers(&[&[], &[""]])), ("announce", Item::from("http://one.example/"))]),
            [["http://one.example/"]]
        );
        assert_eq!(
            of(vec![("announce-list", Item::from("x")), ("announce", Item::from("http://one.example/"))]),
            [["http://one.example/"]]
        );
        // Addresses with no lists around them are a tier each.
        assert_eq!(
            of(vec![("announce-list", list_of(&["udp://a.example:1", "udp://b.example:2"]))]),
            [["udp://a.example:1"], ["udp://b.example:2"]]
        );
        // What would break a request apart is not an address.
        let broken = tiers(&[&["http://a.example/\r\nHost: b.example", "http://fine.example/"]]);
        assert_eq!(of(vec![("announce-list", broken)]), [["http://fine.example/"]]);
        let not_text =
            Item::list([Item::list([Item::from(&b"http://\xff.example/"[..]), Item::from("http://fine.example/")])]);
        assert_eq!(of(vec![("announce-list", not_text)]), [["http://fine.example/"]]);
    }

    #[test]
    fn web_seeds_of_both_kinds() {
        let of = |key: &str, value: Item| {
            let meta = read(&with(torrent(&single("x", 100)), key, value)).unwrap();
            (meta.web_seeds, meta.http_seeds)
        };
        let none: Vec<String> = Vec::new();
        assert_eq!(
            of("url-list", Item::from("https://seed.example/x")),
            (vec!["https://seed.example/x".to_owned()], none.clone())
        );
        assert_eq!(of("url-list", Item::from("")), (none.clone(), none.clone()));
        let many = list_of(&[
            "http://a.example/",
            "",
            "FTP://b.example/pub/",
            "http://a.example/",
            "udp://c.example:1",
            "magnet:?x",
            "http://",
            " https://d.example/ ",
            "/etc/passwd",
        ]);
        assert_eq!(of("url-list", many.clone()).0, ["http://a.example/", "FTP://b.example/pub/", "https://d.example/"]);
        assert_eq!(of("url-list", Item::list([int(1), Item::list([])])).0, none);
        assert_eq!(of("url-list", int(1)).0, none);
        // The other kind is kept apart, and is not spoken over FTP.
        assert_eq!(
            of("httpseeds", many),
            (none.clone(), vec!["http://a.example/".to_owned(), "https://d.example/".to_owned()])
        );
    }

    #[test]
    fn what_is_written_beside_the_info() {
        let node = |host: &str, port: i64| Item::list([Item::from(host), Item::Int(port)]);
        let nodes = Item::list([
            node("router.example", 6881),
            node("2001:db8::1", 1),
            node("10.0.0.1", 65535),
            node("router.example", 6881),
            node("", 6881),
            node("zero.example", 0),
            node("far.example", 65536),
            node("minus.example", -1),
            Item::list([Item::from("alone.example")]),
            Item::list([Item::from("three.example"), int(1), int(2)]),
            Item::from("text.example:6881"),
            Item::list([int(1), int(2)]),
        ]);
        let mut whole = torrent(&single("x", 100));
        whole.insert("nodes", nodes);
        whole.insert("comment", &b"caf\xe9"[..]);
        whole.insert("comment.utf-8", "café");
        whole.insert("created by", "mktorrent 1.1");
        whole.insert("creation date", int(1_700_000_000));
        let meta = read(&whole).unwrap();
        assert_eq!(
            meta.nodes,
            [("router.example".to_owned(), 6881), ("2001:db8::1".to_owned(), 1), ("10.0.0.1".to_owned(), 65535)]
        );
        assert_eq!(meta.comment.as_deref(), Some("café"));
        assert_eq!(meta.created_by.as_deref(), Some("mktorrent 1.1"));
        assert_eq!(meta.creation_date, Some(1_700_000_000));
        assert_eq!(read(&without(whole, "comment.utf-8")).unwrap().comment.as_deref(), Some("caf_"));
    }

    #[test]
    fn similar_torrents_and_collections() {
        let similar = |hashes: &[&[u8]]| Item::list(hashes.iter().map(|hash| Item::from(*hash)));
        let inside = with(
            with(single("x", 100), "similar", similar(&[&[1; 20], &[2; 20], &[9; 19]])),
            "collections",
            list_of(&["films", ""]),
        );
        let beside = with(
            with(torrent(&inside), "similar", similar(&[&[2; 20], &[3; 20], &[1; 32]])),
            "collections",
            list_of(&["shorts", "films"]),
        );
        let meta = read(&beside).unwrap();
        assert_eq!(meta.info.similar, [[1; 20], [2; 20]]);
        assert_eq!(meta.info.collections, ["films"]);
        assert_eq!(meta.similar, [[1; 20], [2; 20], [3; 20]]);
        assert_eq!(meta.collections, ["films", "shorts"]);
        assert_ne!(
            meta.info_hash,
            read(&torrent(&single("x", 100))).unwrap().info_hash,
            "those inside make it another torrent"
        );
    }

    #[test]
    fn names_that_are_not_utf8() {
        // Latin-1, as a maker's computer of 2004 had it.
        let legacy = with(single("x", 100), "name", &b"caf\xe9 \xff\xfe.txt"[..]);
        let read = bare(&legacy).unwrap();
        assert_eq!(read.name, "caf_ __.txt", "a mark for every character that cannot be read");
        assert_eq!(paths(&read), ["caf_ __.txt"]);
        assert_eq!(bare(&legacy).unwrap(), read, "and the same every time");
        let both = with(legacy, "name.utf-8", "café.txt");
        assert_eq!(bare(&both).unwrap().name, "café.txt");
        assert_eq!(text(b"\xe2\x82"), "_", "a character cut short");
        assert_eq!(text(b"a\xc0\xafb"), "a__b");
        assert_eq!(text("€".as_bytes()), "€");

        let legacy_path = Item::dict([
            ("path", Item::list([Item::from(&b"r\xe9pertoire"[..]), Item::from(&b"\xfcber.txt"[..])])),
            ("length", int(100)),
        ]);
        assert_eq!(paths(&bare(&folder("x", vec![legacy_path.clone()])).unwrap()), ["r_pertoire/_ber.txt"]);
        let both = with(legacy_path, "path.utf-8", list_of(&["répertoire", "über.txt"]));
        assert_eq!(paths(&bare(&folder("x", vec![both.clone()])).unwrap()), ["répertoire/über.txt"]);
        // A copy that is no list of strings is no copy.
        let broken = with(both, "path.utf-8", Item::list([]));
        assert_eq!(paths(&bare(&folder("x", vec![broken])).unwrap()), ["r_pertoire/_ber.txt"]);
    }

    #[test]
    fn no_part_of_a_path_leads_anywhere() {
        assert_eq!(sanitise("."), "_");
        assert_eq!(sanitise(".."), "_");
        assert_eq!(sanitise("..."), "_");
        assert_eq!(sanitise(""), "_");
        assert_eq!(sanitise("   "), "_");
        assert_eq!(sanitise("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(sanitise("/etc/passwd"), "_etc_passwd");
        assert_eq!(sanitise("a\\b/c"), "a_b_c");
        assert_eq!(sanitise("C:"), "C_");
        assert_eq!(sanitise("C:\\Windows\\System32"), "C__Windows_System32");
        assert_eq!(sanitise("\\\\server\\share"), "__server_share");
        assert_eq!(
            sanitise("..\u{200B}"),
            "_",
            "what is left after the unseen is taken out is looked at, not what was written"
        );
        assert_eq!(sanitise(".\u{202E}."), "_");

        assert_eq!(
            placed(&["../../../etc/passwd", "/etc/shadow", "a/../b", "./c", "C:/Windows/x", "//server/share"]),
            ["_/_/_/etc/passwd", "_/etc/shadow", "a/_/b", "_/c", "C_/Windows/x", "_/_/server/share",]
        );
        // What was written is kept beside what is safe, where the two are not the same:
        // it is what somebody else who has the files knows them by.
        let info = bare(&folder("a: b", vec![file("x/y?.txt", 1), file("x/z.txt", 1), file("x/Z.TXT", 1)])).unwrap();
        let written = |file: &File| file.as_written().join(&b'/');
        assert_eq!((info.name.as_str(), info.name_as_written()), ("a_ b", &b"a: b"[..]));
        assert_eq!(
            (info.files[0].path.join("/").as_str(), written(&info.files[0])),
            ("x/y_.txt", b"x/y?.txt".to_vec())
        );
        assert_eq!((info.files[1].written.as_ref(), written(&info.files[1])), (None, b"x/z.txt".to_vec()));
        assert_ne!(info.files[2].path.join("/"), "x/Z.TXT");
        assert_eq!(written(&info.files[2]), b"x/Z.TXT");
        let info = bare(&single("plain.bin", 100)).unwrap();
        assert_eq!((info.written_name.as_ref(), info.files[0].written.as_ref()), (None, None));
        // Byte for byte, where what was written is not text at all.
        let old = Item::dict([
            ("path", Item::list([Item::from(&b"r\xe9p"[..]), Item::from(&b"\xfcber.txt"[..])])),
            ("length", int(1)),
        ]);
        let info = bare(&folder("caf\u{e9}", vec![old])).unwrap();
        assert_eq!(
            (info.files[0].path.join("/").as_str(), written(&info.files[0])),
            ("r_p/_ber.txt", b"r\xe9p/\xfcber.txt".to_vec())
        );
        let info = bare(&with(single("x", 100), "name", &b"caf\xe9.txt"[..])).unwrap();
        assert_eq!((info.name.as_str(), info.name_as_written()), ("caf_.txt", &b"caf\xe9.txt"[..]));
        assert_eq!(written(&info.files[0]), b"caf\xe9.txt");

        let named = |name: &str| bare(&single(name, 100)).unwrap().name;
        assert_eq!(named(".."), "_");
        assert_eq!(named("../../x"), ".._.._x");
        assert_eq!(named("/abs"), "_abs");
        assert_eq!(named(""), "_");
        assert_eq!(bare(&with(folder_of(&["a"]), "name", "..")).unwrap().name, "_");
    }

    #[test]
    fn characters_no_name_should_have() {
        assert_eq!(sanitise("a\0b\nc\td\x7fe\u{85}f"), "a_b_c_d_e_f", "control characters");
        assert_eq!(sanitise("line\u{2028}break\u{2029}s"), "line_break_s");
        assert_eq!(sanitise("a\"b*c:d<e>f?g|h"), "a_b_c_d_e_f_g_h", "what Windows and Android refuse");
        // Made to read `evilgpj.exe` backwards from the dot: `evilexe.jpg`.
        assert_eq!(sanitise("evil\u{202E}gpj.exe"), "evilgpj.exe");
        assert_eq!(sanitise("a\u{200B}b\u{200E}c\u{200F}d\u{061C}e\u{2060}f"), "abcdef");
        assert_eq!(sanitise("\u{206A}a\u{206B}b\u{206C}c\u{206D}d\u{206E}e\u{206F}f"), "abcdef");
        // The two that join letters and keep them apart are spelling, not disguise:
        // Persian (`می‌خواهم`) and the emoji made of several are written with them.
        assert_eq!(sanitise("می\u{200C}خواهم"), "می\u{200C}خواهم");
        assert_eq!(sanitise("👩\u{200D}🚀.jpg"), "👩\u{200D}🚀.jpg");
        assert_eq!(sanitise("\u{202A}a\u{202B}b\u{202C}c\u{202D}d\u{202E}"), "abcd");
        assert_eq!(sanitise("\u{2066}a\u{2067}b\u{2068}c\u{2069}d\u{FEFF}"), "abcd");
        assert_eq!(sanitise("\u{200B}\u{FEFF}"), "_");
        // What is an ordinary name stays one.
        for fine in [
            "Ünïcödé – 日本語 🎬.mkv",
            ".hidden",
            "  leading",
            "a.b.c",
            "semi;colon, comma & (parens) [1] {2} #3 'q' ~",
            "a…b",
        ] {
            assert_eq!(sanitise(fine), fine);
        }
    }

    #[test]
    fn dots_and_spaces_at_the_end_go() {
        assert_eq!(sanitise("name."), "name");
        assert_eq!(sanitise("name "), "name");
        assert_eq!(sanitise("name . . "), "name");
        assert_eq!(sanitise("name.txt.. "), "name.txt");
        assert_eq!(sanitise(" . "), "_");
        assert_eq!(sanitise("a?."), "a_");
        assert_eq!(sanitise("a.\u{200B}"), "a");
    }

    #[test]
    fn names_windows_keeps_for_devices() {
        for device in
            ["CON", "prn", "Aux", "NUL", "COM1", "com9", "LPT1", "lpt9", "COM0", "CONIN$", "conout$", "COM¹", "lpt³"]
        {
            assert_eq!(sanitise(device), format!("_{device}"));
        }
        assert_eq!(sanitise("con.txt"), "_con.txt");
        assert_eq!(sanitise("NUL.tar.gz"), "_NUL.tar.gz");
        assert_eq!(sanitise("aux .h"), "_aux .h");
        assert_eq!(sanitise("nul "), "_nul");
        assert_eq!(sanitise("nul."), "_nul");
        assert_eq!(sanitise("COM1:"), "COM1_", "no longer the device once the colon is gone");
        for fine in ["console", "con1", "COM10", "COM", "LPT", "com1x", "a.con", "_nul", "nulls.txt", "COMé"] {
            assert_eq!(sanitise(fine), fine);
        }
        assert_eq!(placed(&["con/nul.txt", "CON/NUL.TXT"]), ["_con/_nul.txt", "_con/_NUL (1).TXT"]);
    }

    #[test]
    fn names_too_long_are_cut_and_keep_their_ending() {
        let cut = sanitise(&format!("{}.mkv", "a".repeat(300)));
        assert_eq!(cut, format!("{}.mkv", "a".repeat(MAX_NAME - 4)));
        let fits = format!("{}.mkv", "a".repeat(MAX_NAME - 4));
        assert_eq!(sanitise(&fits), fits);
        assert_eq!(sanitise(&"a".repeat(1000)), "a".repeat(MAX_NAME));

        // Counted in bytes, which is what Linux counts, and cut between characters.
        let accents = sanitise(&format!("{}.flac", "é".repeat(200)));
        assert_eq!(accents, format!("{}.flac", "é".repeat(117)));
        let films = sanitise(&format!("a{}.mkv", "🎬".repeat(100)));
        assert_eq!(films, format!("a{}.mkv", "🎬".repeat(58)));
        assert_eq!(films.len(), MAX_NAME - 3);
        let kanji = sanitise(&"日".repeat(100));
        assert_eq!(kanji, "日".repeat(80));
        for name in [&cut, &accents, &films, &kanji] {
            assert!(name.len() <= MAX_NAME && name.encode_utf16().count() <= MAX_NAME);
        }

        // What follows a dot is an ending only if it is short and one word.
        assert_eq!(sanitise(&format!("{}.{}", "a".repeat(300), "b".repeat(100))), "a".repeat(MAX_NAME));
        assert_eq!(sanitise(&format!("Vol. 1 {}", "a".repeat(300))), format!("Vol. 1 {}", "a".repeat(MAX_NAME - 7)));
        assert_eq!(sanitise(&format!(".{}", "a".repeat(300))), format!(".{}", "a".repeat(MAX_NAME - 1)));
        // And what the cut leaves at the end is tidied as any end is.
        assert_eq!(sanitise(&format!("{}. {}", "a".repeat(MAX_NAME - 2), "b".repeat(50))), "a".repeat(MAX_NAME - 2));
        assert_eq!(sanitise(&format!("{}x", " ".repeat(MAX_NAME))), "_");
    }

    #[test]
    fn a_name_made_safe_is_safe_as_it_is() {
        let long = format!("{} .{}", "é".repeat(150), "x".repeat(10));
        let names = [
            "..",
            "a/b",
            "con.txt",
            "nul .",
            "x\u{202E}. ",
            " . ",
            "COM1:",
            "a?.",
            ".\u{200B}.",
            "tab\tbed.txt ",
            &long,
        ];
        for name in names {
            let safe = sanitise(name);
            assert_eq!(sanitise(&safe), safe, "{name:?}");
            assert!(
                !safe.is_empty()
                    && safe != "."
                    && safe != ".."
                    && !safe.contains(['/', '\\', '\0'])
                    && safe.len() <= MAX_NAME
            );
        }
    }

    #[test]
    fn no_two_files_are_given_one_place() {
        assert_eq!(
            placed(&["Readme.txt", "README.TXT", "readme.txt", "other.txt"]),
            ["Readme.txt", "README (1).TXT", "readme (2).txt", "other.txt"]
        );
        assert_eq!(placed(&["a", "a", "a"]), ["a", "a (1)", "a (2)"]);
        assert_eq!(placed(&["x/a.tar.gz", "x/A.tar.gz", "y/a.tar.gz"]), ["x/a.tar.gz", "x/A.tar (1).gz", "y/a.tar.gz"]);
        assert_eq!(placed(&[".profile", ".PROFILE"]), [".profile", ".PROFILE (1)"]);
        // Names that were different until they were made safe.
        assert_eq!(
            placed(&["what?.txt", "what*.txt", "what.txt.", "what.txt"]),
            ["what_.txt", "what_ (1).txt", "what.txt", "what (1).txt"]
        );
        // A number somebody has already.
        assert_eq!(placed(&["a", "a (1)", "A", "A (1)"]), ["a", "a (1)", "A (2)", "A (1) (1)"]);
        // Letters whose capitals are the same letter.
        assert_eq!(placed(&["ΟΔΟΣ", "οδος", "οδοσ"]), ["ΟΔΟΣ", "οδος (1)", "οδοσ (2)"]);
        assert_eq!(
            placed(&["STRASSE", "straße", "Ünïcödé", "üNÏCÖDÉ"]),
            ["STRASSE", "straße (1)", "Ünïcödé", "üNÏCÖDÉ (1)"]
        );
        // The same in a v2 tree, whose own names are never twice the same but may differ in case only.
        let v2 = bare(&v2_torrent("x", tree([("A.txt", leaf(1, 1)), ("a.txt", leaf(1, 2))]))).unwrap();
        assert_eq!(paths(&v2), ["A.txt", "a (1).txt"]);
    }

    #[test]
    fn a_file_is_not_where_another_needs_a_folder() {
        assert_eq!(placed(&["a", "a/b", "a/c", "A/d"]), ["a", "a (1)/b", "a (1)/c", "a (1)/d"]);
        assert_eq!(placed(&["a/b", "a", "A", "a/c"]), ["a/b", "a (1)", "A (2)", "a/c"]);
        assert_eq!(placed(&["x/a.d", "x/a.d/b", "x/a.d (1)"]), ["x/a.d", "x/a.d (1)/b", "x/a.d (1) (1)"]);
        assert_eq!(placed(&["a", "a (1)/x", "a/y"]), ["a", "a (1)/x", "a (2)/y"]);
        // Folders that differ in case only are one folder, spelt as it first was.
        assert_eq!(
            placed(&["Dir/x", "dir/y", "DIR/X", "dir/Sub/z", "DIR/sub/Z"]),
            ["Dir/x", "Dir/y", "Dir/X (1)", "Dir/Sub/z", "Dir/Sub/Z (1)"]
        );
    }

    #[test]
    fn a_thousand_files_of_one_name_are_told_apart_quickly() {
        let names = vec!["same.bin"; 20_000];
        let placed = placed(&names);
        assert_eq!(placed[19_999], "same (19999).bin");
        assert_eq!(unique(placed.iter().map(|path| path.to_lowercase())).len(), 20_000);
    }

    #[test]
    fn a_path_of_many_folders_costs_no_more_than_its_length() {
        // Folders looked up by the whole path before them made this the square of its
        // depth, in time and in memory: gigabytes, for a torrent of half a megabyte.
        let deep = vec!["a"; 200_000].join("/");
        let placed = placed(&[deep.as_str(), deep.as_str()]);
        assert_eq!(placed[0], deep);
        assert_eq!(placed[1], format!("{deep} (1)"));
    }

    #[test]
    fn one_name_spelt_two_ways_is_one_name() {
        // An `é` as one character, and as an `e` with its accent after it: two names to
        // Linux and Windows, one file to a Mac, which would write the second over the first.
        assert_eq!(
            placed(&["caf\u{e9}.txt", "cafe\u{301}.txt", "CAFE\u{301}.TXT", "cafe.txt"]),
            ["caf\u{e9}.txt", "cafe\u{301} (1).txt", "CAFE\u{301} (2).TXT", "cafe.txt"]
        );
        assert_eq!(placed(&["\u{e9}/a", "e\u{301}/b", "E\u{301}/A"]), ["\u{e9}/a", "\u{e9}/b", "\u{e9}/A (1)"]);
        // Korean, which a Mac takes apart into three letters a syllable.
        assert_eq!(placed(&["\u{d55c}", "\u{1112}\u{1161}\u{11ab}"]), ["\u{d55c}", "\u{1112}\u{1161}\u{11ab} (1)"]);
    }

    #[test]
    fn a_file_of_a_tree_is_not_also_a_folder() {
        let Item::Dict(mut both) = leaf(100, 1) else { unreachable!() };
        both.insert(b"inside".to_vec(), leaf(100, 2));
        assert_eq!(error(&v2_torrent("x", tree([("a", Item::Dict(both))]))), Error::BadFileTree);
    }

    #[test]
    fn a_tree_has_no_padding() {
        let said =
            Item::dict([("attr", Item::from("p")), ("length", int(9)), ("pieces root", Item::from(vec![1; 32]))]);
        let named = |name: &str| (name.to_owned(), Item::dict([("", said.clone())]));
        let files = Item::dict([named("_____padding_file_0_"), named("a")]);
        let info = bare(&v2_torrent("x", files)).unwrap();
        assert_eq!(info.files.iter().map(|file| file.padding).collect::<Vec<_>>(), [false, false]);
        assert_eq!(info.total_size(), 18);
    }

    #[test]
    fn pieces_larger_than_anybody_would_hold() {
        let of = |piece: u64| bare(&with(single("x", 100), "piece length", int(piece)));
        assert!(of(1 << 29).is_ok());
        assert_eq!(of((1 << 29) + 1).unwrap_err(), Error::PieceTooLong { length: (1 << 29) + 1, limit: 1 << 29 });
        assert_eq!(of(1 << 31).unwrap_err(), Error::PieceTooLong { length: 1 << 31, limit: 1 << 29 });
    }

    #[test]
    fn what_is_only_shown_cannot_move_the_cursor() {
        let said = with(torrent(&single("x", 100)), "comment", "two\nlines\x1b[2J\r\tand a tab\0");
        let meta = read(&with(said, "created by", "me\x07")).unwrap();
        assert_eq!(meta.comment.as_deref(), Some("two\nlines[2J\tand a tab"));
        assert_eq!(meta.created_by.as_deref(), Some("me"));
    }
}
