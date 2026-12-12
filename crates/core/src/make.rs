//! Making a torrent of files of one's own.
//!
//! A torrent is made of what its files are called, how long each is, and the hash of
//! every piece of them laid end to end. Whoever makes one says the first two, and then
//! feeds the bytes of the files, in their order, as it reads them: nothing here reads a
//! disk, and no more of the files is held than the hashes of their pieces.
//!
//! What is made is read again as any torrent is ([`Metainfo::from_bytes`]) before it is
//! given out, and before a byte is hashed: a name the reader would have to make safe,
//! and so would not take as it stands, is refused here, by the reader's own rules and
//! not by a copy of them. So a torrent made here is one that is read here as it was
//! meant, and what is read here is what others read.
//!
//! It is a torrent of the first version, or of the second only where that is asked
//! for ([`Plan::second_version`]): which has no hash of a piece, but for each file a
//! tree of the hashes of its blocks, the root in the description and the hashes of
//! the file's pieces beside it. Or of both at once ([`Plan::both_versions`]), which
//! those that know either can read. Trackers are in tiers, as they are tried.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::{
    BLOCK,
    bencode::Item,
    hash::PieceHasher,
    ids::{Sha1Digest, Sha256Digest},
    merkle,
    metainfo::{self, Limits, Metainfo},
    tracker,
};

/// The longest pieces chosen when nobody says how long: sixteen megabytes.
pub const LONGEST_CHOSEN: u32 = 16 << 20;
/// As many pieces as are aimed at, at the most, when nobody says how long they are.
const PIECES_AIMED_AT: u64 = 2048;

/// What the torrent is to be.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// What it is called: the file, if it is one file, and the folder if not.
    pub name: String,
    /// Its files in the order their bytes are fed: where each goes in the folder, part
    /// by part, and how long it is. For a torrent of one file, not in a folder
    /// (`single_file`), the one file, whose place is not looked at.
    pub files: Vec<(Vec<String>, u64)>,
    pub single_file: bool,
    /// It is to be of the second version only (BEP 52): each file begins a piece and
    /// has a tree of hashes of its own, so that the same file is the same in every
    /// torrent that has it. Its files are fed in the order their names are in, part
    /// by part and byte by byte, which is the order such a torrent has them in. Those
    /// that know only the first version cannot read it.
    pub second_version: bool,
    /// It is to be of both versions at once: its files said twice in one description,
    /// as a list for those that know the first and as trees for those that know the
    /// second, with the hashes of both. In the list filler stands after a file that
    /// does not end a piece (BEP 47), so that the next begins one as it does in the
    /// trees, and a piece is the same bytes to both. Fed as one of the second
    /// version is; whatever `second_version` says.
    pub both_versions: bool,
    /// Bytes in a piece: a power of two and no less than a block. Nought is for it to
    /// be chosen by how much there is ([`piece_length_for`]).
    pub piece_length: u32,
    /// Peers are to be looked for at its trackers and nowhere else.
    pub private: bool,
    /// A word some trackers have put in, to make their copy a torrent of its own.
    pub source: Option<String>,
    /// Trackers in tiers, in the order to try them.
    pub trackers: Vec<Vec<String>>,
    /// Web servers that have the files.
    pub web_seeds: Vec<String>,
    pub comment: Option<String>,
    pub created_by: Option<String>,
    /// Seconds since 1970.
    pub creation_date: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("pieces of {0} bytes, where they are a power of two and no less than 16 KiB")]
    PieceLength(u32),
    #[error("a torrent of one file is of one file, and {0} were named")]
    NotOneFile(usize),
    #[error("files too long to be counted together")]
    TooLarge,
    #[error("{0:?} is no name for a torrent or a file of one: it would not be read as it is written")]
    Name(String),
    #[error("{0:?} is no address of a tracker or of a web server that would be read as one")]
    Address(String),
    #[error("a torrent whose peers are to be looked for at its trackers alone, and no tracker is named")]
    PrivateWithoutTracker,
    #[error("what was made would not be read: {0}")]
    Unreadable(#[from] metainfo::Error),
    #[error("more bytes than the files were said to have: {of}")]
    TooMuch { of: u64 },
    #[error("{fed} bytes of the {of} the files were said to have")]
    NotAll { fed: u64, of: u64 },
    #[error("the hash of a piece of which {0} bytes were fed already")]
    PartFed(u32),
    #[error("a torrent with trees of hashes for its files takes no hash of a piece: its files are fed")]
    NoPieceHashes,
    #[error(
        "{0:?} comes after a file whose name comes after it: one of the second version has its files by their names"
    )]
    Order(String),
}

/// How long pieces are, for so many bytes, when nobody says: the shortest that makes no
/// more than some two thousand of them, from 16 KiB to [`LONGEST_CHOSEN`]. Few pieces
/// are little to check with and a great deal to fetch again for one wrong byte; many
/// are a long description, and a bit for each in everything every peer says it has.
pub fn piece_length_for(size: u64) -> u32 {
    let mut length = BLOCK;
    while length < LONGEST_CHOSEN && size.div_ceil(u64::from(length)) > PIECES_AIMED_AT {
        length *= 2;
    }
    length
}

/// A torrent being made: fed the bytes of its files, it hashes their pieces.
#[derive(Debug, Clone)]
pub struct Maker {
    plan: Plan,
    limits: Limits,
    size: u64,
    fed: u64,
    piece: PieceHasher,
    /// The hashes of the pieces that are whole, twenty bytes each.
    pieces: Vec<u8>,
    /// Of one of both versions, which file the list of the first is at, and how far
    /// into it: filler goes into its pieces before a file that would not begin one.
    listed_at: (usize, u64),
    /// The trees of the files, of one of the second version.
    trees: Option<Trees>,
}

/// The roots of the files of a torrent, in their order, and the hashes of the pieces
/// of each that is more than a piece.
type Grown<'a> = (&'a [Option<Sha256Digest>], &'a BTreeMap<Sha256Digest, Vec<Sha256Digest>>);

/// The trees of the files of a torrent of the second version, as far as they are fed.
#[derive(Debug, Clone, Default)]
struct Trees {
    /// The file whose bytes come next, and how many of it have come.
    file: usize,
    within: u64,
    /// The block that is being fed, and how much of it has been.
    block: Sha256,
    block_fed: u32,
    /// The hashes of the blocks of the piece that is being fed.
    blocks: Vec<Sha256Digest>,
    /// The hashes of the pieces of the file that is being fed.
    layer: Vec<Sha256Digest>,
    /// The root of every file that is over, in their order: none for a file of nothing.
    roots: Vec<Option<Sha256Digest>>,
    /// The hashes of the pieces of every file of more than a piece, by its root.
    layers: BTreeMap<Sha256Digest, Vec<Sha256Digest>>,
}

/// The folder filler is said to be in, in the list of a torrent of both versions: as
/// others call it. It is nowhere on a disk.
const FILLER: &str = ".pad";

/// What filler is: noughts.
static NOUGHTS: [u8; BLOCK as usize] = [0; BLOCK as usize];

impl Plan {
    /// Whether it has trees of hashes for its files, and whether a list of them with
    /// the hashes of pieces.
    fn has_trees(&self) -> bool {
        self.second_version || self.both_versions
    }

    fn has_list(&self) -> bool {
        self.both_versions || !self.second_version
    }
}

impl Maker {
    /// Begins. The plan is looked at as the torrent it would be will be: what would
    /// not be read as it is written is refused now, before anything is hashed.
    pub fn new(mut plan: Plan, limits: &Limits) -> Result<Maker, Error> {
        if plan.single_file && plan.files.len() != 1 {
            return Err(Error::NotOneFile(plan.files.len()));
        }
        let size = plan.files.iter().try_fold(0u64, |size, (_, length)| size.checked_add(*length));
        let size = size.ok_or(Error::TooLarge)?;
        if plan.piece_length == 0 {
            plan.piece_length = piece_length_for(size);
            // Of the second version each file begins a piece, and many files that
            // are a little more than a piece are twice the pieces: longer ones, if
            // those are few enough, and as by the bytes if none are.
            let pieces = |length: u32| {
                plan.files.iter().fold(0u64, |sum, (_, of)| sum.saturating_add(of.div_ceil(u64::from(length))))
            };
            let mut longer = plan.piece_length;
            while plan.has_trees() && longer < LONGEST_CHOSEN && pieces(longer) > PIECES_AIMED_AT {
                longer *= 2;
            }
            if plan.has_trees() && pieces(longer) <= PIECES_AIMED_AT {
                plan.piece_length = longer;
            }
        }
        if !plan.piece_length.is_power_of_two() || plan.piece_length < BLOCK {
            return Err(Error::PieceLength(plan.piece_length));
        }
        // A tracker is asked over HTTP or UDP, and anything else is nobody to ask.
        let trackers = || plan.trackers.iter().flatten();
        // By the reading of whoever asks them: one that has no port to ask over UDP
        // at, say, is written like a tracker and is none.
        let asked =
            |tracker: &&String| tracker::udp_host(tracker).is_some() || tracker::HttpUrl::parse(tracker).is_some();
        if let Some(tracker) = trackers().find(|tracker| !asked(tracker)) {
            return Err(Error::Address(tracker.clone()));
        }
        if plan.private && trackers().next().is_none() {
            return Err(Error::PrivateWithoutTracker);
        }
        // One of the second version has its files in the order of their names, which
        // is the order their bytes are fed in: fed in another, every file would be
        // given another's hashes.
        // And each in no more folders than a torrent is read through: it is a tree
        // of them that is written, as deep as the deepest.
        let too_deep = |(path, _): &&(Vec<String>, u64)| path.len() > limits.bencode.depth;
        let in_a_tree = plan.has_trees() && !plan.single_file;
        if let Some((path, _)) = plan.files.iter().filter(|_| in_a_tree).find(too_deep) {
            return Err(Error::Name(path.join("/")));
        }
        // One file in a folder, called what the folder is, is in a tree what a file
        // in no folder is: whoever reads the trees alone would have it elsewhere
        // than whoever reads the list, in a torrent of both.
        if let [(path, _)] = &plan.files[..]
            && in_a_tree
            && path[..] == [plan.name.clone()]
        {
            return Err(Error::Name(plan.name.clone()));
        }
        // And in one of both, the filler that is put in the list is called by where
        // a file of its own might be: to one that does not know filler for what it
        // is, two things would be one file. No file of the plan is there.
        let where_filler_is = |(path, _): &&(Vec<String>, u64)| path.first().is_some_and(|first| first == FILLER);
        if let Some((path, _)) =
            plan.files.iter().filter(|_| plan.both_versions && !plan.single_file).find(where_filler_is)
        {
            return Err(Error::Name(path.join("/")));
        }
        for pair in plan.files.windows(2).filter(|_| in_a_tree) {
            let [(one, _), (other, _)] = pair else { continue };
            match one.cmp(other) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => return Err(Error::Name(other.join("/"))),
                std::cmp::Ordering::Greater => return Err(Error::Order(other.join("/"))),
            }
        }
        // More pieces than are read, or more of their hashes than a torrent is long,
        // is said before room is made for them, and not by trying. Of the second
        // version each file begins a piece.
        let pieces_of = |length: u64| length.div_ceil(u64::from(plan.piece_length));
        let pieces = match plan.has_trees() {
            true => plan.files.iter().try_fold(0u64, |pieces, (_, length)| pieces.checked_add(pieces_of(*length))),
            false => Some(pieces_of(size)),
        };
        let pieces = pieces.ok_or(Error::TooLarge)?;
        if pieces > u64::from(limits.max_pieces) {
            return Err(metainfo::Error::TooManyPieces { limit: limits.max_pieces }.into());
        }
        let each = match (plan.has_list(), plan.has_trees()) {
            (true, true) => 52,
            (false, _) => 32,
            (true, false) => 20,
        };
        let pieces = usize::try_from(pieces).map_err(|_| Error::TooLarge)?;
        let hashes = pieces.checked_mul(each).ok_or(Error::TooLarge)?;
        if hashes > limits.max_bytes {
            return Err(metainfo::Error::TooLong { size: hashes, limit: limits.max_bytes }.into());
        }
        let trees = plan.has_trees().then(Trees::default);
        let (piece, pieces_made) = (PieceHasher::new(), Vec::new());
        let maker = Maker { plan, limits: *limits, size, fed: 0, piece, pieces: pieces_made, listed_at: (0, 0), trees };
        // As it will be, but for the hashes: of the right number, and all noughts.
        let noughts = maker.plan.has_list().then(|| vec![0; 20 * pieces]);
        let stand_ins = maker.plan.has_trees().then(|| maker.stand_ins());
        let trees = stand_ins.as_ref().map(|(roots, layers)| (&roots[..], layers));
        maker.read_back(&maker.written(noughts.as_deref(), trees))?;
        Ok(maker)
    }

    /// Roots and hashes of pieces that are nobody's, for a torrent of the second
    /// version as long as this one: the hashes of each file's pieces all the same,
    /// those of no two files alike, and the roots what they come to, as whoever
    /// reads it will see to. No two files are one here, as no two that differ are
    /// when they are hashed: what is read is as long as the torrent can come to be.
    fn stand_ins(&self) -> (Vec<Option<Sha256Digest>>, BTreeMap<Sha256Digest, Vec<Sha256Digest>>) {
        let levels = merkle::piece_layer_height(self.plan.piece_length).unwrap_or(0);
        let mut layers = BTreeMap::new();
        let root = |(at, (_, length)): (usize, &(Vec<String>, u64))| {
            // Which file it is, and never what stands where a tree has nothing:
            // that is noughts, at the height of a piece of one block.
            let mut its_own = [0xff; 32];
            its_own[..8].copy_from_slice(&(at as u64).to_be_bytes());
            match length.div_ceil(u64::from(self.plan.piece_length)) {
                0 => None,
                1 => Some(Sha256Digest(its_own)),
                pieces => {
                    let layer = vec![Sha256Digest(its_own); usize::try_from(pieces).unwrap_or(usize::MAX)];
                    let root = merkle::root_of_layer(&layer, levels);
                    layers.insert(root, layer);
                    Some(root)
                }
            }
        };
        let roots = self.plan.files.iter().enumerate().map(root).collect();
        (roots, layers)
    }

    /// Bytes of all the files together, and of those how many have been fed.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn fed(&self) -> u64 {
        self.fed
    }

    /// How long its pieces are: as was said, or as was chosen.
    pub fn piece_length(&self) -> u32 {
        self.plan.piece_length
    }

    /// The bytes that come next: of the files in their order, each from its beginning
    /// to its end, in whatever lengths they are read.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() as u64 > self.size - self.fed {
            return Err(Error::TooMuch { of: self.size });
        }
        self.fed += bytes.len() as u64;
        if let Some(trees) = &mut self.trees {
            trees.feed(&self.plan, bytes);
        }
        match (self.plan.has_list(), self.plan.has_trees()) {
            (false, _) => {}
            (true, false) => self.hash(bytes),
            (true, true) => self.feed_listed(bytes),
        }
        Ok(())
    }

    /// Into the pieces of the first version, end to end.
    fn hash(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let room = (self.plan.piece_length - self.piece.fed()) as usize;
            let (now, later) = bytes.split_at(room.min(bytes.len()));
            self.piece.feed(self.piece.fed(), now);
            bytes = later;
            if self.piece.fed() == self.plan.piece_length {
                self.pieces.extend(std::mem::take(&mut self.piece).finish().0);
            }
        }
    }

    /// Into the pieces of the first version, of a torrent of both: with filler before
    /// the first byte of a file that would not begin a piece, and none after the
    /// last that has anything in it.
    fn feed_listed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let (file, within) = self.listed_at;
            let Some(length) = self.plan.files.get(file).map(|(_, length)| *length) else { return };
            if within == length {
                self.listed_at = (file + 1, 0);
                continue;
            }
            while within == 0 && self.piece.fed() > 0 {
                let room = (self.plan.piece_length - self.piece.fed()) as usize;
                self.hash(&NOUGHTS[..room.min(NOUGHTS.len())]);
            }
            let left = usize::try_from(length - within).unwrap_or(usize::MAX);
            let (now, later) = bytes.split_at(left.min(bytes.len()));
            self.hash(now);
            self.listed_at.1 += now.len() as u64;
            bytes = later;
        }
    }

    /// The hash of the piece that comes next, all of whose bytes were hashed somewhere
    /// else: of as many as its pieces have, or as are left of the files where that is
    /// fewer. For whoever reads on one thread and hashes on others, which a piece that
    /// is fed here cannot be; in the order the pieces are in all the same, and not of
    /// a piece some of which was fed.
    pub fn hashed(&mut self, piece: Sha1Digest) -> Result<(), Error> {
        if self.trees.is_some() {
            return Err(Error::NoPieceHashes);
        }
        if self.piece.fed() > 0 {
            return Err(Error::PartFed(self.piece.fed()));
        }
        let length = (self.size - self.fed).min(u64::from(self.plan.piece_length));
        if length == 0 {
            return Err(Error::TooMuch { of: self.size });
        }
        self.pieces.extend(piece.0);
        self.fed += length;
        Ok(())
    }

    /// The torrent, as the bytes of its file and as it is read from them. Only when all
    /// that the files were said to have has been fed.
    pub fn finish(mut self) -> Result<(Vec<u8>, Metainfo), Error> {
        if self.fed != self.size {
            return Err(Error::NotAll { fed: self.fed, of: self.size });
        }
        // The last piece is as long as what is left over, if anything is.
        if self.plan.has_list() && self.piece.fed() > 0 {
            self.pieces.extend(std::mem::take(&mut self.piece).finish().0);
        }
        // Files of nothing after the last that has something have no root either.
        let mut trees = self.trees.take();
        if let Some(trees) = &mut trees {
            trees.roots.resize(self.plan.files.len(), None);
        }
        let pieces = self.plan.has_list().then_some(&self.pieces[..]);
        let bytes = self.written(pieces, trees.as_ref().map(|trees| (&trees.roots[..], &trees.layers)));
        let torrent = self.read_back(&bytes)?;
        Ok((bytes, torrent))
    }

    /// The file of the torrent: with these for the hashes of its pieces, if it has a
    /// list of its files; and if it has trees for them, with these for their roots,
    /// in the order of the files, and these for the hashes of their pieces.
    fn written(&self, pieces: Option<&[u8]>, trees: Option<Grown>) -> Vec<u8> {
        let plan = &self.plan;
        let mut info =
            Item::dict([("name", Item::from(plan.name.as_str())), ("piece length", Item::from(plan.piece_length))]);
        if let Some(pieces) = pieces {
            info.insert("pieces", Item::from(pieces));
        }
        if pieces.is_some() && plan.single_file {
            info.insert("length", count(plan.files.first().map_or(0, |(_, length)| *length)));
        } else if pieces.is_some() {
            // Where there are trees as well, filler after each file that does not
            // end a piece, but for the last that has anything in it: as long as
            // brings the next to the beginning of one, and called as others call it.
            let last = plan.files.iter().rposition(|(_, length)| *length > 0).filter(|_| trees.is_some());
            let mut files = Vec::new();
            for (at, (path, length)) in plan.files.iter().enumerate() {
                let path = Item::list(path.iter().map(|part| Item::from(part.as_str())));
                files.push(Item::dict([("length", count(*length)), ("path", path)]));
                let over = length % u64::from(plan.piece_length);
                if over > 0 && last.is_some_and(|last| at < last) {
                    let filler = u64::from(plan.piece_length) - over;
                    let path = Item::list([Item::from(FILLER), Item::from(filler.to_string().as_str())]);
                    files.push(Item::dict([("attr", Item::from("p")), ("length", count(filler)), ("path", path)]));
                }
            }
            info.insert("files", Item::list(files));
        }
        let Some((roots, layers)) = trees else { return self.around(info, None) };
        // Folders in folders down to each file, which is what is under no name in
        // the folder that is called as the file is.
        let mut tree = Item::Dict(BTreeMap::new());
        for ((path, length), root) in plan.files.iter().zip(roots) {
            let mut said = Item::dict([("length", count(*length))]);
            if let Some(root) = root {
                said.insert("pieces root", &root.0[..]);
            }
            let path = if plan.single_file { std::slice::from_ref(&plan.name) } else { &path[..] };
            let mut at = &mut tree;
            for part in path {
                let Item::Dict(under) = at else { break };
                at = under.entry(part.as_bytes().to_vec()).or_insert_with(|| Item::Dict(BTreeMap::new()));
            }
            at.insert("", said);
        }
        info.insert("file tree", tree);
        info.insert("meta version", 2u32);
        let hashes = |layer: &Vec<Sha256Digest>| Item::from(layer.iter().flat_map(|hash| hash.0).collect::<Vec<u8>>());
        let layers = Item::dict(layers.iter().map(|(root, layer)| (root.0.to_vec(), hashes(layer))));
        self.around(info, Some(layers))
    }

    /// The file of the torrent around its description, which is of either version.
    fn around(&self, mut info: Item, layers: Option<Item>) -> Vec<u8> {
        let plan = &self.plan;
        if plan.private {
            info.insert("private", 1u32);
        }
        if let Some(source) = &plan.source {
            info.insert("source", source.as_str());
        }
        let mut torrent = Item::dict([("info", info)]);
        if let Some(layers) = layers {
            torrent.insert("piece layers", layers);
        }
        let tiers: Vec<&Vec<String>> = plan.trackers.iter().filter(|tier| !tier.is_empty()).collect();
        if let Some(first) = tiers.first().and_then(|tier| tier.first()) {
            torrent.insert("announce", first.as_str());
        }
        // One tracker is said the one way everything reads; more are said in tiers too.
        if tiers.iter().map(|tier| tier.len()).sum::<usize>() > 1 {
            let tier = |tier: &&Vec<String>| Item::list(tier.iter().map(|url| Item::from(url.as_str())));
            torrent.insert("announce-list", Item::list(tiers.iter().map(tier)));
        }
        match plan.web_seeds.as_slice() {
            [] => {}
            [one] => torrent.insert("url-list", one.as_str()),
            many => torrent.insert("url-list", Item::list(many.iter().map(|url| Item::from(url.as_str())))),
        }
        if let Some(comment) = &plan.comment {
            torrent.insert("comment", comment.as_str());
        }
        if let Some(by) = &plan.created_by {
            torrent.insert("created by", by.as_str());
        }
        if let Some(date) = plan.creation_date {
            torrent.insert("creation date", date);
        }
        torrent.encode()
    }

    /// Reads what was written as anybody would, and says whether it says what was meant.
    fn read_back(&self, bytes: &[u8]) -> Result<Metainfo, Error> {
        let torrent = Metainfo::from_bytes(bytes, &self.limits)?;
        let (info, plan) = (&torrent.info, &self.plan);
        // One file in a folder, called what the folder is, is in a tree what a file
        // that is in no folder is: read as that, it is not where it was said to be.
        if info.name != plan.name || info.written_name.is_some() || info.single_file != plan.single_file {
            return Err(Error::Name(plan.name.clone()));
        }
        // A file by a name that filler has been given is read as filler, which is
        // nowhere on anybody's disk: what is in it would be hashed and never given.
        // But for one of both versions, where the filler is what was put there: a
        // file of the plan read as filler is then one file fewer than its trees say.
        if let Some(filler) = info.files.iter().find(|file| file.padding).filter(|_| !plan.both_versions) {
            return Err(Error::Name(filler.path.join("/")));
        }
        // Every tracker and every web server that was named is one when it is read:
        // none is left out for not being an address, with nobody the wiser.
        // Each as what it was named as: a tracker that is read is no web server for that.
        let announced = |tracker: &&String| torrent.announce.iter().flatten().any(|read| read == *tracker);
        let unread = plan.trackers.iter().flatten().find(|tracker| !announced(tracker));
        let unread = unread.or_else(|| plan.web_seeds.iter().find(|seed| !torrent.web_seeds.contains(seed)));
        if let Some(address) = unread {
            return Err(Error::Address(address.clone()));
        }
        if !plan.single_file {
            // Each where it was said to go, by the name it was said to have: one that
            // was made safe, or moved out of another's way, is not what was meant.
            let said = plan.files.iter().map(|(path, _)| path);
            let read = || info.files.iter().filter(|file| !file.padding);
            let unlike = read().zip(said).find(|(read, said)| read.path != **said || read.written.is_some());
            if let Some((_, said)) = unlike {
                return Err(Error::Name(said.join("/")));
            }
            // And as many as were said: two of one name, or one under another that is
            // no folder, are fewer files in a tree than they were in the saying.
            if read().count() != plan.files.len() {
                let said = plan.files.get(read().count()).map_or(plan.name.clone(), |(path, _)| path.join("/"));
                return Err(Error::Name(said));
            }
        }
        Ok(torrent)
    }
}

impl Trees {
    /// The bytes that come next, of the files of the plan in their order.
    fn feed(&mut self, plan: &Plan, mut bytes: &[u8]) {
        let per_piece = plan.piece_length / BLOCK;
        let levels = merkle::piece_layer_height(plan.piece_length).unwrap_or(0);
        while !bytes.is_empty() {
            // A file of nothing has no block, no piece and no root.
            let Some((_, length)) = plan.files.get(self.file) else { return };
            if *length == 0 {
                self.roots.push(None);
                self.file += 1;
                continue;
            }
            let room = u64::from(BLOCK - self.block_fed).min(length - self.within);
            let (now, later) = bytes.split_at(usize::try_from(room).unwrap_or(usize::MAX).min(bytes.len()));
            self.block.update(now);
            self.block_fed += now.len() as u32;
            self.within += now.len() as u64;
            bytes = later;
            // A block is as long as blocks are, or as what is left of its file: each
            // file begins a block, and a piece.
            let over = self.within == *length;
            if self.block_fed == BLOCK || over {
                self.blocks.push(Sha256Digest(std::mem::take(&mut self.block).finalize().into()));
                self.block_fed = 0;
            }
            let whole = self.blocks.len() == per_piece as usize || (over && !self.blocks.is_empty());
            // A file of no more than a piece is that piece, and its tree is as tall
            // as its own blocks make it: no hash of a piece is kept of it.
            let alone = (over && self.layer.is_empty()).then(|| merkle::file_root(&self.blocks));
            // Hashed when the piece is whole, and not at every block of it.
            if whole
                && alone.is_none()
                && let Some(piece) = merkle::piece_root(&self.blocks, per_piece)
            {
                self.layer.push(piece);
            }
            if whole {
                self.blocks.clear();
            }
            if over {
                let root = alone.unwrap_or_else(|| merkle::root_of_layer(&self.layer, levels));
                if alone.is_none() {
                    self.layers.insert(root, std::mem::take(&mut self.layer));
                }
                self.roots.push(Some(root));
                (self.file, self.within) = (self.file + 1, 0);
            }
        }
    }
}

/// A length as a number of the encoding: none is longer than can be said in it, being
/// part of a sum that could be counted.
fn count(length: u64) -> Item {
    Item::Int(i64::try_from(length).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash;

    fn plan(files: &[(&[&str], u64)]) -> Plan {
        let files = files.iter().map(|(path, length)| (path.iter().map(|part| (*part).to_owned()).collect(), *length));
        Plan { name: "things".to_owned(), files: files.collect(), piece_length: BLOCK, ..Plan::default() }
    }

    fn bytes(length: usize) -> Vec<u8> {
        (0..length).map(|at| (at * 31 % 251) as u8).collect()
    }

    #[test]
    fn a_torrent_is_made_of_the_names_and_lengths_of_files_and_the_hashes_of_their_pieces() {
        let all = bytes(40_000);
        let what = Plan {
            trackers: vec![
                vec!["http://one.example/announce".to_owned()],
                vec![],
                vec!["udp://two.example:6969".to_owned()],
            ],
            web_seeds: vec!["https://seed.example/".to_owned()],
            comment: Some("of things".to_owned()),
            created_by: Some("us".to_owned()),
            creation_date: Some(1_800_000_000),
            private: true,
            source: Some("here".to_owned()),
            ..plan(&[(&["a.bin"], 10_000), (&["sub", "b.bin"], 0), (&["sub", "c.bin"], 30_000)])
        };
        let mut maker = Maker::new(what, &Limits::default()).unwrap();
        assert_eq!((maker.size(), maker.fed(), maker.piece_length()), (40_000, 0, BLOCK));
        // In whatever lengths it is read: a byte, most of it, the rest.
        for part in [&all[..1], &all[1..39_000], &all[39_000..39_000], &all[39_000..]] {
            maker.feed(part).unwrap();
        }
        assert_eq!(maker.feed(&[0]), Err(Error::TooMuch { of: 40_000 }));
        let (file, torrent) = maker.finish().unwrap();
        assert_eq!(Metainfo::from_bytes(&file, &Limits::default()).unwrap(), torrent);
        let info = &torrent.info;
        assert_eq!(
            (info.name.as_str(), info.piece_length, info.private, info.single_file),
            ("things", BLOCK, true, false)
        );
        assert_eq!(info.source.as_deref(), Some("here"));
        let files: Vec<(String, u64)> = info.files.iter().map(|file| (file.path.join("/"), file.length)).collect();
        assert_eq!(
            files,
            [("a.bin".to_owned(), 10_000), ("sub/b.bin".to_owned(), 0), ("sub/c.bin".to_owned(), 30_000)]
        );
        let hashes: Vec<u8> = all.chunks(BLOCK as usize).flat_map(|piece| hash::sha1(piece).0).collect();
        assert_eq!((info.v1_pieces.as_deref(), hashes.len()), (Some(&hashes[..]), 60));
        assert_eq!(torrent.announce, [["http://one.example/announce"], ["udp://two.example:6969"]]);
        assert_eq!(torrent.web_seeds, ["https://seed.example/"]);
        assert_eq!((torrent.comment.as_deref(), torrent.created_by.as_deref()), (Some("of things"), Some("us")));
        assert_eq!(torrent.creation_date, Some(1_800_000_000));
    }

    #[test]
    fn a_torrent_of_the_second_version_is_made_of_a_tree_of_hashes_for_every_file() {
        use crate::{ids::InfoHash, metainfo::Version};
        // Pieces of two blocks. A file of less than a piece; one of nothing; one of
        // three pieces and some; one of a piece to the byte; one of two; one of
        // nothing, last.
        let said: [(&[&str], u64); 6] = [
            (&["a.bin"], 10_000),
            (&["b", "empty"], 0),
            (&["b", "long.bin"], 100_000),
            (&["c.bin"], 32_768),
            (&["d.bin"], 65_536),
            (&["e nothing"], 0),
        ];
        let all = bytes(208_304);
        let what = Plan {
            second_version: true,
            piece_length: 2 * BLOCK,
            trackers: vec![vec!["http://one.example/announce".to_owned()]],
            private: true,
            source: Some("here".to_owned()),
            ..plan(&said)
        };
        let mut maker = Maker::new(what.clone(), &Limits::default()).unwrap();
        assert_eq!(maker.hashed(Sha1Digest([0; 20])), Err(Error::NoPieceHashes));
        // In whatever lengths it is read, across blocks, pieces and files.
        for part in all.chunks(7919) {
            maker.feed(part).unwrap();
        }
        assert_eq!((maker.fed(), maker.feed(&[0])), (208_304, Err(Error::TooMuch { of: 208_304 })));
        let (file, torrent) = maker.finish().unwrap();
        assert_eq!(Metainfo::from_bytes(&file, &Limits::default()).unwrap(), torrent);
        let info = &torrent.info;
        assert_eq!((info.version, info.v1_pieces.is_none(), info.single_file), (Version::V2, true, false));
        assert_eq!(torrent.info_hash, InfoHash::V2(hash::sha256(&info.raw)));
        assert_eq!((info.private, info.source.as_deref(), info.piece_count()), (true, Some("here"), 8));
        assert_eq!(torrent.announce, [["http://one.example/announce"]]);
        // Every file by its name, with the root of the tree of its own blocks; and
        // every piece is what the hashes of its blocks say, by what is beside the
        // description for the files of more than a piece.
        let mut from = 0;
        for ((path, length), (at, read)) in said.iter().zip(info.files.iter().enumerate()) {
            let content = &all[from..from + *length as usize];
            from += content.len();
            let root = (!content.is_empty()).then(|| merkle::file_root(&merkle::leaves_of(content)));
            assert_eq!((read.path.join("/"), read.length, read.pieces_root), (path.join("/"), *length, root));
            let pieces = info.layout.pieces_of(at);
            assert_eq!(pieces.len(), content.chunks(2 * BLOCK as usize).count());
            for (piece, bytes) in pieces.zip(content.chunks(2 * BLOCK as usize)) {
                assert_eq!(info.piece_is_right_v2(piece, &merkle::leaves_of(bytes)), Some(true), "{piece}");
            }
        }
        // The same torrent, read all at once.
        let mut at_once = Maker::new(what.clone(), &Limits::default()).unwrap();
        at_once.feed(&all).unwrap();
        assert_eq!(at_once.finish().unwrap().0, file);

        // One file in no folder: a tree of the one file, called what the torrent is.
        let alone = Plan { single_file: true, ..plan(&[(&[], 50_000)]) };
        let mut maker = Maker::new(Plan { second_version: true, ..alone }, &Limits::default()).unwrap();
        maker.feed(&all[..50_000]).unwrap();
        let (_, torrent) = maker.finish().unwrap();
        let info = &torrent.info;
        assert_eq!((info.version, info.single_file, info.files.len()), (Version::V2, true, 1));
        let root = merkle::file_root(&merkle::leaves_of(&all[..50_000]));
        assert_eq!((info.files[0].path.join("/"), info.files[0].pieces_root), ("things".to_owned(), Some(root)));
        // Nothing at all in it is no torrent of this version either.
        let nothing = Plan { second_version: true, ..plan(&[(&["a"], 0), (&["b"], 0)]) };
        let unread = Maker::new(nothing, &Limits::default()).map(|_| ());
        assert_eq!(unread, Err(Error::Unreadable(metainfo::Error::Empty)));

        // Its files are by their names, each once, and none under another; and one
        // file in a folder is not called what the folder is, which would be read as
        // the file in no folder.
        let made = |files: &[(&[&str], u64)]| {
            Maker::new(Plan { second_version: true, ..plan(files) }, &Limits::default()).map(|_| ())
        };
        assert_eq!(made(&[(&["b"], 1), (&["a"], 1)]), Err(Error::Order("a".to_owned())));
        assert_eq!(made(&[(&["a", "b"], 1), (&["a", "b"], 1)]), Err(Error::Name("a/b".to_owned())));
        assert!(made(&[(&["a"], 1), (&["a", "b"], 1)]).is_err());
        assert_eq!(made(&[(&["things"], 1)]), Err(Error::Name("things".to_owned())));
        assert_eq!(made(&[(&["a"], 1), (&["a.b"], 1), (&["b", "a"], 1)]), Ok(()));
        // Pieces of one block, where a file of three pieces and one of four are told
        // apart before anything is hashed as they are after; and two files of as
        // many pieces are not one file.
        let blocks = BLOCK as usize;
        let of_blocks: [(&[&str], u64); 3] =
            [(&["a"], 3 * BLOCK as u64), (&["b"], 4 * BLOCK as u64), (&["c"], 3 * BLOCK as u64)];
        let mut maker = Maker::new(Plan { second_version: true, ..plan(&of_blocks) }, &Limits::default()).unwrap();
        maker.feed(&all[..10 * blocks]).unwrap();
        let (_, torrent) = maker.finish().unwrap();
        let roots: Vec<_> = torrent.info.files.iter().map(|file| file.pieces_root).collect();
        let root =
            |from: usize, to: usize| Some(merkle::file_root(&merkle::leaves_of(&all[from * blocks..to * blocks])));
        assert_eq!(roots, [root(0, 3), root(3, 7), root(7, 10)]);
        assert_eq!(torrent.info.v2_pieces.as_ref().map(Vec::len), Some(10));
        // A file so far down in folders that it would not be read is not written.
        let deep: Vec<&str> = vec!["d"; 200];
        assert_eq!(made(&[(&deep, 1)]), Err(Error::Name(deep.join("/"))));
        // Where one file is all there is, in no folder, where it was is not looked at.
        let alone = Plan { single_file: true, second_version: true, ..plan(&[(&deep, 1)]) };
        assert!(Maker::new(alone, &Limits::default()).is_ok());
        // Nobody saying how long pieces are, they are as long as makes few enough of
        // them with every file beginning one: and as by the bytes where none does.
        let names: Vec<String> = (0..3000).map(|at| format!("{at:04}")).collect();
        let of = |length: u64| Plan {
            second_version: true,
            piece_length: 0,
            files: names.iter().map(|name| (vec![name.clone()], length)).collect(),
            ..plan(&[])
        };
        let chosen = |plan: Plan| Maker::new(plan, &Limits::default()).unwrap().piece_length();
        assert_eq!(
            (piece_length_for(1600 * 17_000), chosen(Plan { files: of(17_000).files[..1600].to_vec(), ..of(0) })),
            (BLOCK, 2 * BLOCK)
        );
        assert_eq!(chosen(of(1000)), BLOCK);
        // As many pieces as its files have, each of which begins one.
        let limits = Limits { max_pieces: 2, ..Limits::default() };
        let many = Plan { second_version: true, ..plan(&[(&["a"], 1), (&["b"], 1), (&["c"], 1)]) };
        assert!(matches!(Maker::new(many, &limits), Err(Error::Unreadable(metainfo::Error::TooManyPieces { .. }))));
    }

    #[test]
    fn a_torrent_of_both_versions_says_its_files_twice_and_a_piece_is_the_same_bytes_to_both() {
        use crate::{ids::InfoHash, metainfo::Version};
        // Pieces of two blocks. A file of less than a piece; one of nothing; one of
        // three pieces and some; one of a piece to the byte; one of two; one of five
        // bytes, the last that has anything; and one of nothing after it.
        let said: [(&[&str], u64); 7] = [
            (&["a.bin"], 10_000),
            (&["b", "empty"], 0),
            (&["b", "long.bin"], 100_000),
            (&["c.bin"], 32_768),
            (&["d.bin"], 65_536),
            (&["e.bin"], 5),
            (&["f nothing"], 0),
        ];
        let all = bytes(208_309);
        let what = Plan { both_versions: true, piece_length: 2 * BLOCK, ..plan(&said) };
        let mut maker = Maker::new(what.clone(), &Limits::default()).unwrap();
        assert_eq!(maker.hashed(Sha1Digest([0; 20])), Err(Error::NoPieceHashes));
        for part in all.chunks(7919) {
            maker.feed(part).unwrap();
        }
        let (file, torrent) = maker.finish().unwrap();
        assert_eq!(Metainfo::from_bytes(&file, &Limits::default()).unwrap(), torrent);
        let info = &torrent.info;
        assert_eq!((info.version, info.single_file, info.piece_count()), (Version::Hybrid, false, 9));
        assert_eq!(torrent.info_hash, InfoHash::Hybrid { v1: hash::sha1(&info.raw), v2: hash::sha256(&info.raw) });
        // The list of the first version: the files, and filler after each that does
        // not end a piece, but for the last. Its pieces are of all that end to end.
        let listed: Vec<(String, u64, bool)> =
            info.files.iter().map(|file| (file.path.join("/"), file.length, file.padding)).collect();
        let named = |name: &str, length: u64, filler: bool| (name.to_owned(), length, filler);
        let expected = [
            named("a.bin", 10_000, false),
            named(".pad/22768", 22_768, true),
            named("b/empty", 0, false),
            named("b/long.bin", 100_000, false),
            named(".pad/31072", 31_072, true),
            named("c.bin", 32_768, false),
            named("d.bin", 65_536, false),
            named("e.bin", 5, false),
            named("f nothing", 0, false),
        ];
        assert_eq!(listed, expected);
        let (mut end_to_end, mut from) = (Vec::new(), 0);
        for (_, length, filler) in &expected {
            match filler {
                true => end_to_end.extend(vec![0; *length as usize]),
                false => {
                    end_to_end.extend(&all[from..from + *length as usize]);
                    from += *length as usize;
                }
            }
        }
        let hashes: Vec<u8> = end_to_end.chunks(2 * BLOCK as usize).flat_map(|piece| hash::sha1(piece).0).collect();
        assert_eq!((info.v1_pieces.as_deref(), hashes.len()), (Some(&hashes[..]), 9 * 20));
        // The trees of the second: every file with the root of its own blocks, and
        // every piece what the hashes of its blocks say. They are the same pieces.
        let mut from = 0;
        for (at, read) in info.files.iter().enumerate().filter(|(_, file)| !file.padding) {
            let content = &all[from..from + read.length as usize];
            from += content.len();
            let root = (!content.is_empty()).then(|| merkle::file_root(&merkle::leaves_of(content)));
            assert_eq!(read.pieces_root, root, "{}", read.path.join("/"));
            let pieces: Vec<&[u8]> = content.chunks(2 * BLOCK as usize).collect();
            assert_eq!(info.layout.pieces_of(at).len(), pieces.len());
            // Of a file of more than a piece, the hashes of its pieces are beside
            // the description, and each is what the blocks of its piece come to.
            let layer = root.and_then(|root| torrent.piece_layers.get(&root));
            assert_eq!(layer.map(Vec::len), (pieces.len() > 1).then_some(pieces.len()));
            for (sum, bytes) in layer.into_iter().flatten().zip(pieces) {
                assert!(merkle::verify_piece(&merkle::leaves_of(bytes), 2, sum));
            }
        }
        // The same torrent, read all at once.
        let mut at_once = Maker::new(what, &Limits::default()).unwrap();
        at_once.feed(&all).unwrap();
        assert_eq!(at_once.finish().unwrap().0, file);

        // One file in no folder is said as one both ways, with no filler anywhere.
        let alone = Plan { single_file: true, both_versions: true, ..plan(&[(&[], 50_000)]) };
        let mut maker = Maker::new(alone, &Limits::default()).unwrap();
        maker.feed(&all[..50_000]).unwrap();
        let (_, torrent) = maker.finish().unwrap();
        let info = &torrent.info;
        assert_eq!((info.version, info.single_file, info.files.len()), (Version::Hybrid, true, 1));
        let hashes: Vec<u8> = all[..50_000].chunks(BLOCK as usize).flat_map(|piece| hash::sha1(piece).0).collect();
        let root = merkle::file_root(&merkle::leaves_of(&all[..50_000]));
        assert_eq!((info.v1_pieces.as_deref(), info.files[0].pieces_root), (Some(&hashes[..]), Some(root)));

        // Its files are by their names as those of the second version are; and one
        // by a name that is read as filler is not taken for the filler that is put.
        let made = |files: &[(&[&str], u64)]| {
            Maker::new(Plan { both_versions: true, ..plan(files) }, &Limits::default()).map(|_| ())
        };
        assert_eq!(made(&[(&["b"], 1), (&["a"], 1)]), Err(Error::Order("a".to_owned())));
        let filler = "_____padding_file_0_if you see this file, please update to BitComet 0.85 or above____";
        assert!(made(&[(&[filler], 6), (&["a"], 5)]).is_err());
        // Nor is a file of its own where the filler is said to be; nor one file in a
        // folder called as the folder is, which its trees would say is in none.
        let in_its_way = made(&[(&[".pad", "16379"], 6), (&["a"], 5), (&["b"], 5)]);
        assert_eq!(in_its_way, Err(Error::Name(".pad/16379".to_owned())));
        assert_eq!(made(&[(&["things"], 5)]), Err(Error::Name("things".to_owned())));
        assert_eq!(made(&[(&[".padded"], 6), (&["a", ".pad"], 5), (&["things"], 5)]), Ok(()));
    }

    #[test]
    fn the_hash_of_a_piece_that_was_hashed_elsewhere_is_taken_as_its_bytes_are() {
        let all = bytes(40_000);
        let what = || plan(&[(&["a.bin"], 10_000), (&["sub", "b.bin"], 0), (&["sub", "c.bin"], 30_000)]);
        let begun = || Maker::new(what(), &Limits::default()).unwrap();
        let mut fed = begun();
        fed.feed(&all).unwrap();
        let fed = fed.finish().unwrap();
        // Every piece of it, the last being as long as what is left.
        let pieces: Vec<&[u8]> = all.chunks(BLOCK as usize).collect();
        let mut hashed = begun();
        for (at, piece) in pieces.iter().enumerate() {
            hashed.hashed(hash::sha1(piece)).unwrap();
            assert_eq!(hashed.fed(), [16_384, 32_768, 40_000][at]);
        }
        assert_eq!(hashed.hashed(hash::sha1(&[])), Err(Error::TooMuch { of: 40_000 }));
        assert_eq!(hashed.finish().unwrap(), fed);
        // And some pieces the one way and some the other.
        let mut both = begun();
        both.feed(pieces[0]).unwrap();
        both.hashed(hash::sha1(pieces[1])).unwrap();
        both.feed(&pieces[2][..1]).unwrap();
        // Not of a piece some of which was fed: it is another piece that would be hashed.
        assert_eq!(both.hashed(hash::sha1(pieces[2])), Err(Error::PartFed(1)));
        both.feed(&pieces[2][1..]).unwrap();
        assert_eq!(both.finish().unwrap(), fed);
        // Fewer than there are is not all of it.
        let mut some = begun();
        some.hashed(hash::sha1(pieces[0])).unwrap();
        assert_eq!(some.finish(), Err(Error::NotAll { fed: u64::from(BLOCK), of: 40_000 }));
    }

    #[test]
    fn a_torrent_of_one_file_is_the_file_and_one_tracker_is_said_the_one_way() {
        let all = bytes(BLOCK as usize * 2);
        let what = Plan {
            name: "film.mkv".to_owned(),
            single_file: true,
            trackers: vec![vec!["http://one.example/announce".to_owned()]],
            ..plan(&[(&["whatever"], u64::from(BLOCK) * 2)])
        };
        let mut maker = Maker::new(what.clone(), &Limits::default()).unwrap();
        assert_eq!(maker.clone().finish().map(|_| ()), Err(Error::NotAll { fed: 0, of: u64::from(BLOCK) * 2 }));
        maker.feed(&all).unwrap();
        let (file, torrent) = maker.finish().unwrap();
        // Nothing left over, and no piece of nothing for it.
        assert_eq!(torrent.info.v1_pieces.as_ref().map(Vec::len), Some(40));
        assert!(torrent.info.single_file && torrent.info.name == "film.mkv" && torrent.info.files[0].length == 32_768);
        assert_eq!(torrent.announce, [["http://one.example/announce"]]);
        // Byte for byte what anybody would write for it: the keys in their order.
        let hashes: Vec<u8> = all.chunks(BLOCK as usize).flat_map(|piece| hash::sha1(piece).0).collect();
        let mut by_hand = b"d8:announce27:http://one.example/announce4:infod6:lengthi32768e4:name8:film.mkv".to_vec();
        by_hand.extend_from_slice(b"12:piece lengthi16384e6:pieces40:");
        by_hand.extend_from_slice(&hashes);
        by_hand.extend_from_slice(b"ee");
        assert_eq!(file, by_hand);
        // Two files are not one.
        let two = Plan { files: vec![(vec![], 1), (vec![], 1)], ..what };
        assert_eq!(Maker::new(two, &Limits::default()).map(|_| ()), Err(Error::NotOneFile(2)));
    }

    #[test]
    fn what_would_not_be_read_as_it_is_written_is_not_made() {
        let made = |plan: Plan| Maker::new(plan, &Limits::default()).map(|_| ());
        assert_eq!(made(plan(&[(&["a"], 5)])), Ok(()));
        // Names that would be made safe, and so are not what was said.
        for name in ["..", "", "a/b", "con.txt\0"] {
            let bad = Plan { name: name.to_owned(), ..plan(&[(&["a"], 5)]) };
            assert_eq!(made(bad), Err(Error::Name(name.to_owned())), "{name:?}");
        }
        assert_eq!(made(plan(&[(&["..", "a"], 5)])), Err(Error::Name("../a".to_owned())));
        assert_eq!(made(plan(&[(&["a", "b/c"], 5)])), Err(Error::Name("a/b/c".to_owned())));
        // Two files in one place: one of them would be moved out of the other's way.
        assert_eq!(made(plan(&[(&["a"], 5), (&["a"], 6)])), Err(Error::Name("a".to_owned())));
        // Pieces of no length that pieces have.
        for length in [1, 1000, BLOCK / 2, BLOCK * 3] {
            let bad = Plan { piece_length: length, ..plan(&[(&["a"], 5)]) };
            assert_eq!(made(bad), Err(Error::PieceLength(length)));
        }
        // A file by a name that is read as filler between files, in a folder or alone.
        let filler = "_____padding_file_0_if you see this file, please update to BitComet 0.85 or above____";
        assert_eq!(made(plan(&[(&["a"], 5), (&[filler], 6)])), Err(Error::Name(filler.to_owned())));
        // Addresses that are none: of a tracker, which is asked over HTTP or UDP, and
        // of a web server, which the reader would leave out and say nothing.
        let none = [
            "tracker.example",
            "ftp://tracker.example/announce",
            "udp://",
            "udp://tracker.example",
            " http://tracker.example",
        ];
        for tracker in none {
            let bad = Plan {
                trackers: vec![vec!["udp://good.example:1".to_owned()], vec![tracker.to_owned()]],
                ..plan(&[(&["a"], 5)])
            };
            assert_eq!(made(bad), Err(Error::Address(tracker.to_owned())), "{tracker:?}");
        }
        let bad = Plan {
            web_seeds: vec!["https://seed.example/".to_owned(), "seed.example".to_owned()],
            ..plan(&[(&["a"], 5)])
        };
        assert_eq!(made(bad), Err(Error::Address("seed.example".to_owned())));
        // A tracker is not a web server for being a tracker as well.
        let both = "udp://tracker.example:6969".to_owned();
        let bad = Plan { trackers: vec![vec![both.clone()]], web_seeds: vec![both.clone()], ..plan(&[(&["a"], 5)]) };
        assert_eq!(made(bad), Err(Error::Address(both)));
        // One whose peers are looked for at its trackers alone, with no tracker.
        let alone = Plan { private: true, trackers: vec![vec![]], ..plan(&[(&["a"], 5)]) };
        assert_eq!(made(alone), Err(Error::PrivateWithoutTracker));
        // More pieces than are read is said without making room for their hashes:
        // a tebibyte in pieces of sixteen thousand bytes would be a gigabyte of them.
        let many = plan(&[(&["a"], 1 << 40)]);
        assert!(matches!(
            Maker::new(many, &Limits::default()),
            Err(Error::Unreadable(metainfo::Error::TooManyPieces { .. }))
        ));
        let short = Limits { max_bytes: 1000, ..Limits::default() };
        let long = plan(&[(&["a"], 100 * u64::from(BLOCK))]);
        assert!(matches!(
            Maker::new(long, &short),
            Err(Error::Unreadable(metainfo::Error::TooLong { size: 2000, limit: 1000 }))
        ));
        // More than can be counted, and more pieces than are taken.
        assert_eq!(made(plan(&[(&["a"], u64::MAX), (&["b"], 1)])), Err(Error::TooLarge));
        let few = Limits { max_pieces: 2, ..Limits::default() };
        let long = plan(&[(&["a"], 3 * u64::from(BLOCK))]);
        assert!(matches!(Maker::new(long, &few), Err(Error::Unreadable(metainfo::Error::TooManyPieces { limit: 2 }))));
        // And nothing at all is no torrent.
        assert!(matches!(made(plan(&[])), Err(Error::Unreadable(_))));
    }

    #[test]
    fn pieces_are_as_long_as_makes_some_two_thousand_of_them() {
        assert_eq!(piece_length_for(0), BLOCK);
        assert_eq!(piece_length_for(2048 * u64::from(BLOCK)), BLOCK);
        assert_eq!(piece_length_for(2048 * u64::from(BLOCK) + 1), 2 * BLOCK);
        assert_eq!(piece_length_for(1 << 30), 512 << 10);
        assert_eq!(piece_length_for(4 << 30), 2 << 20);
        assert_eq!(piece_length_for(1 << 40), LONGEST_CHOSEN);
        assert_eq!(piece_length_for(u64::MAX), LONGEST_CHOSEN);
        // Chosen when nobody says.
        let chosen = Plan { piece_length: 0, ..plan(&[(&["a"], 1 << 30)]) };
        assert_eq!(Maker::new(chosen, &Limits::default()).unwrap().piece_length(), 512 << 10);
    }
}
