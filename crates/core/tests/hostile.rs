//! What strangers send, as badly as it can be sent: torrents, links and messages that are
//! broken on purpose, thousands of each. Nothing here says what the right answer is, only
//! that there is one: no panic, no hang, no memory taken on a stranger's word, and that
//! whatever is taken for good holds to what the rest of the engine relies on.
//!
//! The breaking is by chance but the same chance every time, so a failure can be run again.
//! `HOSTILE_ROUNDS` in the environment makes it more thorough than a build has patience for.

use torrent_core::{
    BLOCK, InfoHash, Sha256Digest,
    bencode::{self, Item},
    hash,
    magnet::{self, Magnet},
    merkle,
    metainfo::{self, Info, Limits, MAX_NAME, Metainfo},
    wire::{
        Decoder, DontHave, ExtendedHandshake, HANDSHAKE_LEN, Handshake, HolepunchMessage, Message, MetadataMessage,
        PexMessage, parse_compact_v4, parse_compact_v6,
    },
};

/// How many times each thing is tried, to a scale: some are a hundred times dearer than
/// others.
fn rounds(usual: usize) -> usize {
    std::env::var("HOSTILE_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(usual)
}

/// Chance that is the same every time.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number below `limit`, or nothing below nothing.
    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 { 0 } else { (self.next() % limit as u64) as usize }
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn bytes(&mut self, length: usize) -> Vec<u8> {
        (0..length).map(|_| self.next() as u8).collect()
    }

    /// Bytes, fewer than `limit` of them.
    fn some(&mut self, limit: usize) -> Vec<u8> {
        let length = self.below(limit);
        self.bytes(length)
    }

    fn of<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// The bytes that mean something in bencode, which do more harm than any others.
const BENCODE: &[u8] = b"dlie:0123456789-";

/// Something done to `bytes` that a careless or a malicious maker might have done.
fn spoil(bytes: &mut Vec<u8>, chance: &mut Chance, alphabet: &[u8]) {
    if bytes.is_empty() {
        bytes.push(*chance.of(alphabet));
        return;
    }
    for _ in 0..1 + chance.below(4) {
        let at = chance.below(bytes.len());
        match chance.below(8) {
            0 => bytes[at] ^= 1 << chance.below(8),
            1 => bytes[at] = chance.next() as u8,
            2 | 3 => bytes[at] = *chance.of(alphabet),
            4 => bytes.insert(at, *chance.of(alphabet)),
            5 => {
                bytes.remove(at);
            }
            6 => bytes.truncate(at),
            _ => {
                // A part of it said twice, or put where another was.
                let length = 1 + chance.below((bytes.len() - at).min(64));
                let part = bytes[at..at + length].to_vec();
                let to = chance.below(bytes.len());
                bytes.splice(to..to, part);
            }
        }
        if bytes.is_empty() {
            return;
        }
    }
}

/// What everything after the reading takes for granted about a torrent that was read.
fn holds(torrent: &Metainfo, limits: &Limits) {
    let info = &torrent.info;
    assert!(info.piece_count() <= limits.max_pieces);
    assert!(info.files.len() <= limits.max_files);
    assert!(!info.files.is_empty());
    assert_eq!(info.layout.piece_count(), info.piece_count());
    assert_eq!(info.layout.files().len(), info.files.len());
    let mut places = std::collections::HashSet::new();
    for file in &info.files {
        assert!(!file.path.is_empty());
        for part in &file.path {
            // A name is as long as a name may be, or that and the number that tells it from
            // another of the same name: ` (999999)` at the most, with a million files.
            if part.len() <= MAX_NAME {
                assert_eq!(&metainfo::sanitise(part), part, "a name that is not safe as it stands");
            }
            assert!(!part.is_empty() && part != "." && part != ".." && part.len() <= MAX_NAME + 9, "{part:?}");
            assert!(
                !part.contains(['/', '\\', ':', '\0', '\n', '\u{202e}']) && !part.ends_with(['.', ' ']),
                "{part:?}"
            );
        }
        if !file.padding {
            assert!(places.insert(file.path.join("/").to_ascii_lowercase()), "two files in one place: {:?}", file.path);
        }
    }
    // And it can be told to somebody else and understood the same.
    let link = Magnet::bare(torrent.info_hash).to_link();
    assert_eq!(Magnet::parse(&link).map(|magnet| magnet.info_hash), Ok(torrent.info_hash));
}

/// Reads `torrent` spoilt `rounds` different ways. Says how many of them were still read.
fn spoilt_torrents(torrent: &[u8], rounds: usize, seed: u64) -> usize {
    let limits = Limits::default();
    let whole = Metainfo::from_bytes(torrent, &limits).expect("the torrent to spoil is a good one");
    holds(&whole, &limits);
    // Limits a real torrent is over: the same reading has to stop, not go on regardless.
    let tight = Limits {
        bencode: bencode::Limits { depth: 6, items: 40 },
        max_pieces: 3,
        max_files: 2,
        max_bytes: 4096,
        max_piece_length: BLOCK,
    };
    let mut chance = Chance(seed);
    let mut read = 0;
    for _ in 0..rounds {
        let mut spoilt = torrent.to_vec();
        spoil(&mut spoilt, &mut chance, BENCODE);
        if let Ok(torrent) = Metainfo::from_bytes(&spoilt, &limits) {
            holds(&torrent, &limits);
            read += 1;
            // What a peer would send for a magnet link is the `info` alone, and it has to
            // come to the same torrent.
            let (info, hash) = Info::from_bytes(torrent.info.raw.as_ref(), &limits).expect("its own info");
            assert_eq!(hash, torrent.info_hash);
            assert_eq!(info.files, torrent.info.files);
        }
        if let Ok(torrent) = Metainfo::from_bytes(&spoilt, &tight) {
            holds(&torrent, &tight);
        }
    }
    read
}

#[test]
fn a_real_torrent_spoilt() {
    let torrent = include_bytes!("data/ubuntu-21.04-live-server-amd64.iso.torrent");
    // Nearly all of it is hashes of pieces, where a change is no change to how it reads.
    let read = spoilt_torrents(torrent, rounds(300), 1);
    assert!(read > 0, "none of them read: nothing was tried but the way out");
}

/// The pieces root of a file there is no need to make, and the hashes of its pieces if it
/// is larger than one: any hashes will do, so long as the root is what they come to. A
/// file goes by one byte. Where pieces are of a length v2 cannot have, the root is that
/// byte 32 times and nothing is behind it.
fn made_up(file: u8, length: usize, piece: usize) -> (Vec<u8>, Option<Vec<u8>>) {
    let height = u32::try_from(piece).ok().and_then(merkle::piece_layer_height);
    match height {
        Some(height) if length > piece => {
            let layer: Vec<_> = (0..length.div_ceil(piece)).map(|piece| hash::sha256(&[file, piece as u8])).collect();
            let root = merkle::root_of_layer(&layer, height);
            (root.0.to_vec(), Some(layer.iter().flat_map(|hash| hash.0).collect()))
        }
        _ => (vec![file; 32], None),
    }
}

fn file(length: usize, root: u8) -> Item {
    Item::dict([("", Item::dict([("length", Item::Int(length as i64)), ("pieces root", Item::from(vec![root; 32]))]))])
}

fn v1_file(length: usize, path: &[&str], padding: bool) -> Item {
    let path = Item::list(path.iter().map(|part| Item::from(*part)));
    let mut file = Item::dict([("length", Item::Int(length as i64)), ("path", path)]);
    if padding {
        file.insert("attr", Item::from("p"));
    }
    file
}

/// A torrent of both kinds with folders in it, names that collide and names no system
/// would take: every part of the reading has something to do. Its hashes are of nothing,
/// which reading does not look into.
fn hybrid() -> Vec<u8> {
    let piece = 2 * BLOCK as usize;
    let lengths = [5 * BLOCK as usize + 100, 1000, piece, 7];
    let (root, layer) = made_up(1, lengths[0], piece);
    let tree = Item::dict([
        (
            "CON.txt",
            Item::dict([(
                "",
                Item::dict([("length", Item::Int(lengths[0] as i64)), ("pieces root", Item::from(root.clone()))]),
            )]),
        ),
        ("dir", Item::dict([("Readme", file(lengths[1], 2)), ("readme", file(lengths[2], 3))])),
        ("up..", file(lengths[3], 4)),
    ]);
    let pad = |length: usize| (piece - length % piece) % piece;
    let files = Item::list([
        v1_file(lengths[0], &["CON.txt"], false),
        v1_file(pad(lengths[0]), &[".pad", "a"], true),
        v1_file(lengths[1], &["dir", "Readme"], false),
        v1_file(pad(lengths[1]), &[".pad", "b"], true),
        v1_file(lengths[2], &["dir", "readme"], false),
        v1_file(lengths[3], &["up.."], false),
    ]);
    let pieces = 3 + 1 + 1 + 1;
    let info = Item::dict([
        ("file tree", tree),
        ("files", files),
        ("meta version", Item::Int(2)),
        ("name", Item::from("both")),
        ("piece length", Item::Int(piece as i64)),
        ("pieces", Item::from(vec![7u8; pieces * 20])),
        ("private", Item::Int(1)),
    ]);
    let layers = Item::dict([(root, Item::from(layer.expect("a file of three pieces")))]);
    let trackers = Item::list([Item::list([Item::from("http://a/announce"), Item::from("udp://b:1/announce")])]);
    Item::dict([
        ("announce", Item::from("http://a/announce")),
        ("announce-list", trackers),
        ("info", info),
        ("nodes", Item::list([Item::list([Item::from("router.example"), Item::Int(6881)])])),
        ("piece layers", layers),
        ("url-list", Item::list([Item::from("https://seed.example/both/")])),
    ])
    .encode()
}

#[test]
fn a_torrent_of_both_kinds_spoilt() {
    let read = spoilt_torrents(&hybrid(), rounds(6000), 2);
    assert!(read > 0, "none of them read: nothing was tried but the way out");
}

/// Bencode that is well made and says anything at all under the names that are looked for.
fn anything(chance: &mut Chance, depth: usize) -> Item {
    const KEYS: &[&str] = &[
        "m",
        "p",
        "v",
        "reqq",
        "yourip",
        "ipv4",
        "ipv6",
        "metadata_size",
        "upload_only",
        "e",
        "msg_type",
        "piece",
        "total_size",
        "added",
        "added.f",
        "added6",
        "added6.f",
        "dropped",
        "dropped6",
        "ut_metadata",
        "ut_pex",
        "ut_holepunch",
        "lt_donthave",
        "",
    ];
    match chance.below(if depth == 0 { 2 } else { 4 }) {
        0 => Item::Int(match chance.below(5) {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => -1,
            3 => chance.below(300) as i64,
            _ => chance.next() as i64,
        }),
        1 => {
            let length = *chance.of(&[0, 1, 4, 5, 6, 7, 16, 17, 18, 19, 36, 300]);
            Item::from(chance.bytes(length))
        }
        2 => Item::list((0..chance.below(4)).map(|_| anything(chance, depth - 1)).collect::<Vec<_>>()),
        _ => {
            let entries: Vec<_> =
                (0..chance.below(6)).map(|_| (*chance.of(KEYS), anything(chance, depth - 1))).collect();
            Item::dict(entries)
        }
    }
}

#[test]
fn messages_that_are_not_messages() {
    let mut chance = Chance(3);
    let decoder = Decoder::new(4096);
    for _ in 0..rounds(20_000) {
        // Noise, and noise that starts like a message: a length that is nearly right
        // before a number that nearly means something.
        let mut stream = Vec::new();
        for _ in 0..1 + chance.below(4) {
            if chance.one_in(4) {
                stream.extend(chance.some(40));
            } else {
                let body = chance.below(70);
                let said = if chance.one_in(5) { chance.next() as u32 } else { (body + chance.below(3)) as u32 };
                stream.extend(said.to_be_bytes());
                stream.push(chance.below(26) as u8);
                stream.extend(chance.bytes(body.saturating_sub(1)));
            }
        }
        let mut rest = &stream[..];
        loop {
            let needed = decoder.needed(rest);
            match decoder.decode(rest) {
                Ok(Some((message, used))) => {
                    assert!(used >= 4 && used <= rest.len());
                    assert_eq!(needed, Ok(Some(used)), "what it said it needed and what it took");
                    // Said again it is the same bytes: nothing is read that is not there
                    // and nothing there is lost.
                    let mut again = Vec::new();
                    message.encode(&mut again);
                    assert_eq!(again, &rest[..used], "{message:?}");
                    assert_eq!(message.encoded_len(), used);
                    let _ = message.name();
                    if let Message::Extended { payload, .. } = message {
                        extensions(payload);
                    }
                    rest = &rest[used..];
                }
                Ok(None) => break,
                Err(error) => {
                    assert_eq!(needed, Err(error));
                    break;
                }
            }
        }
    }
}

/// Every reading of what an extension message carries, given the same bytes: each must
/// make up its own mind without falling over.
fn extensions(payload: &[u8]) {
    if let Ok(handshake) = ExtendedHandshake::decode(payload) {
        let _ = (handshake.id_of("ut_metadata"), handshake.id_of("ut_pex"), handshake.id_of(""));
        assert_eq!(ExtendedHandshake::decode(&handshake.encode()), Ok(handshake));
    }
    if let Ok(message) = MetadataMessage::decode(payload) {
        assert_eq!(MetadataMessage::decode(&message.encode()), Ok(message));
    }
    if let Ok(message) = PexMessage::decode(payload) {
        assert_eq!(PexMessage::decode(&message.encode()), Ok(message));
    }
    if let Ok(message) = HolepunchMessage::decode(payload) {
        assert_eq!(HolepunchMessage::decode(&message.encode()), Ok(message));
    }
    if let Ok(message) = DontHave::decode(payload) {
        assert_eq!(DontHave::decode(&message.encode()), Ok(message));
    }
    assert!(parse_compact_v4(payload).count() <= payload.len() / 6);
    assert!(parse_compact_v6(payload).count() <= payload.len() / 18);
}

#[test]
fn extension_messages_that_say_anything() {
    let mut chance = Chance(4);
    for _ in 0..rounds(20_000) {
        let mut payload = anything(&mut chance, 3).encode();
        // Half of them as they are, which is bencode of the wrong shape; half spoilt, with
        // something after them as the metadata and holepunch messages have.
        if chance.one_in(2) {
            spoil(&mut payload, &mut chance, BENCODE);
            payload.extend(chance.some(24));
        }
        extensions(&payload);
        let _ = bencode::decode(&payload, bencode::Limits::MESSAGE);
        let _ = bencode::decode_prefix(&payload, bencode::Limits::MESSAGE);
    }
    // And what is no bencode at all, where a holepunch message is at home.
    for _ in 0..rounds(20_000) {
        let payload = chance.some(40);
        extensions(&payload);
    }
}

#[test]
fn greetings_that_are_not_greetings() {
    let mut chance = Chance(5);
    let mut good = Vec::new();
    Handshake {
        reserved: torrent_core::wire::Reserved::ours(true, true),
        info_hash: [3; 20],
        peer_id: torrent_core::PeerId::ours(*b"BS", *b"0200", [5; 12]),
    }
    .encode(&mut good);
    assert_eq!(good.len(), HANDSHAKE_LEN);
    for _ in 0..rounds(20_000) {
        let mut greeting = if chance.one_in(3) { chance.some(80) } else { good.clone() };
        spoil(&mut greeting, &mut chance, b"\x13BitTorrent protocol");
        if let Ok(Some(handshake)) = Handshake::decode(&greeting) {
            let mut again = Vec::new();
            handshake.encode(&mut again);
            assert_eq!(again, &greeting[..HANDSHAKE_LEN]);
        }
    }
}

#[test]
fn links_that_are_not_links() {
    const LINK: &[u8] = b"magnet:?xt=urn:bt&ih:mh1220.%+=,-0123456789abcdefABCDEFZ234567trxpewsdnso/@[]#";
    let v1 = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=a+name%20here&tr=udp%3A%2F%2Ft.example%3A6969\
              &tr=http://t.example/announce&ws=https://seed.example/&x.pe=10.0.0.1:6881&x.pe=[::1]:6881&so=0,2,4-6&xs=http://x/";
    let both =
        Magnet::bare(InfoHash::Hybrid { v1: torrent_core::Sha1Digest([1; 20]), v2: Sha256Digest([2; 32]) }).to_link();
    let base32 = "magnet:?xt=urn:btih:ZOKQOSKNALV3CF4LHDZOTV56FGOINODC";
    let mut chance = Chance(6);
    let mut read = 0;
    for _ in 0..rounds(40_000) {
        let mut link = match chance.below(5) {
            0 => chance.some(60),
            1 => (0..chance.below(120)).map(|_| *chance.of(LINK)).collect(),
            2 => both.clone().into_bytes(),
            3 => base32.as_bytes().to_vec(),
            _ => v1.as_bytes().to_vec(),
        };
        spoil(&mut link, &mut chance, LINK);
        // A link is text by the time it gets here; what is not text is made text the way
        // an app would make it.
        let link = String::from_utf8_lossy(&link);
        for parsed in [Magnet::parse(&link), magnet::parse_any(&link)].into_iter().flatten() {
            read += 1;
            assert!(parsed.select_only.as_ref().is_none_or(|files| files.len() <= magnet::MAX_SELECTED));
            // Written out and read back it is the same torrent from the same places.
            let again = Magnet::parse(&parsed.to_link()).expect("a link of our own writing");
            assert_eq!(again, parsed, "{link}");
        }
    }
    assert!(read > 0);
}

#[test]
fn a_file_list_as_long_as_a_link_can_say() {
    // Ten characters that ask for four thousand million files.
    for link in [
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&so=0-4294967295",
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&so=0-99999999999999999999",
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&so=4294967295-0,5-,-5,,7",
    ] {
        if let Ok(magnet) = Magnet::parse(link) {
            assert!(magnet.select_only.is_none_or(|files| files.len() <= magnet::MAX_SELECTED), "{link}");
        }
    }
}

#[test]
fn hashes_that_prove_nothing() {
    let mut chance = Chance(7);
    let digest = |chance: &mut Chance| Sha256Digest(chance.bytes(32).try_into().unwrap());
    let leaves: Vec<_> = (0..37).map(|_| digest(&mut chance)).collect();
    let tree = merkle::FileTree::new(leaves.clone());
    let root = tree.root();
    let small = |chance: &mut Chance| match chance.below(4) {
        0 => chance.next() as u32,
        1 => 1 << chance.below(32),
        _ => chance.below(70) as u32,
    };
    let mut proved = 0;
    for _ in 0..rounds(40_000) {
        let (base, index, length, layers) =
            (small(&mut chance) % 80, small(&mut chance), small(&mut chance), small(&mut chance));
        // An honest answer to whatever was asked proves itself when it goes to the root.
        if let Some((hashes, proof)) = tree.prove(base, index, length, layers) {
            assert!(hashes.len() as u32 == length && length <= merkle::MAX_HASHES);
            assert_eq!(merkle::prove(&leaves, base, index, length, layers), Some((hashes.clone(), proof.clone())));
            let whole = layers + 1 == tree.height() - base;
            assert_eq!(merkle::verify_hashes(&root, tree.height(), base, index, &hashes, &proof), whole);
            proved += usize::from(whole);
            // And a dishonest one does not, whichever hash was the lie.
            if whole {
                let mut hashes = hashes.clone();
                let mut proof = proof.clone();
                let lie = chance.below(hashes.len() + proof.len());
                match hashes.get_mut(lie) {
                    Some(hash) => hash.0[chance.below(32)] ^= 1,
                    None => proof[lie - hashes.len()].0[chance.below(32)] ^= 1,
                }
                assert!(!merkle::verify_hashes(&root, tree.height(), base, index, &hashes, &proof));
            }
        }
        // And an answer that is noise, to a question that is noise.
        let hashes: Vec<_> = (0..chance.below(9)).map(|_| digest(&mut chance)).collect();
        let proof: Vec<_> = (0..chance.below(9)).map(|_| digest(&mut chance)).collect();
        let height = small(&mut chance);
        assert!(!merkle::verify_hashes(&root, height, base, index, &hashes, &proof));
        let _ = tree.node(base, u64::from(index) << chance.below(33));
        let _ = merkle::pad_hash(height);
        let _ = merkle::height_of(chance.next() >> chance.below(64));
        let _ = merkle::piece_layer_height(length);
        assert!(!merkle::verify_piece_layer(&hashes, length, &root) || hashes.is_empty());
        assert!(!merkle::verify_piece(&hashes, length, &root));
        let _ = merkle::piece_layer(&hashes, length);
        if let Some(mut piece) = merkle::PieceTree::new(length, index % 5000) {
            assert!(piece.blocks() == index % 5000);
            let _ = piece.set_block(base, hashes.first().copied().unwrap_or(root));
            piece.clear_block(index);
            let _ = (piece.block(base), piece.is_complete(), piece.root(), piece.missing().count());
            let _ = piece.differing(&hashes).count();
        }
    }
    assert!(proved > 0, "nothing was proved: only the ways out were tried");
}

/// Names a file might be given by somebody who wishes its receiver ill, or has another
/// system, or another alphabet.
fn a_name(chance: &mut Chance) -> Item {
    const NAMES: &[&[u8]] = &[
        b"",
        b".",
        b"..",
        b"a",
        b"A",
        b"a.txt",
        b"A.TXT",
        b"a (1).txt",
        b"con",
        b"COM1.txt",
        b"nul.tar.gz",
        b"x/y",
        b"x\\y",
        b"..\\..",
        b"/etc/passwd",
        b"C:",
        b"a:b",
        b" ",
        b"a. ",
        b"...",
        b".pad",
        b"\0",
        b"a\nb",
        "\u{e9}".as_bytes(),
        "e\u{301}".as_bytes(),
        "\u{c9}".as_bytes(),
        "name\u{202e}gpj.exe".as_bytes(),
        "\u{3c3}\u{3c2}\u{3a3}".as_bytes(),
        b"\xff\xfe",
        b"\xc3",
    ];
    match chance.below(12) {
        0 => Item::from(vec![b'a' + chance.below(3) as u8; 200 + chance.below(200)]),
        1 => Item::from(["\u{1F980}".repeat(60 + chance.below(10)), ".mkv".to_owned()].concat()),
        2 => Item::Int(chance.below(3) as i64),
        _ => Item::from(*chance.of(NAMES)),
    }
}

/// A size a file might be said to have.
fn a_length(chance: &mut Chance, honest: bool) -> i64 {
    if honest {
        return *chance.of(&[0, 1, 7, 1000, 16384, 16385, 32768, 70000]);
    }
    *chance.of(&[0, 1, -1, 1000, 1 << 40, 1 << 62, i64::MAX, i64::MIN, u32::MAX as i64, u32::MAX as i64 + 1])
}

/// A torrent that is well made as bencode and says what it likes: sizes that add up to
/// more than there are numbers for, names that are ways out of the folder, files in each
/// other's places, parts of the wrong kind. An honest one says sizes that agree with
/// each other, so that it is read and its names are what is tried.
fn a_torrent(chance: &mut Chance) -> Vec<u8> {
    let honest = !chance.one_in(3);
    let piece: i64 = if honest {
        *chance.of(&[16384, 32768, 65536])
    } else {
        *chance.of(&[0, 1, 3, 16384, 16385, 1 << 20, 1 << 31, 1 << 32, -16384, i64::MAX])
    };
    let mut info = Item::dict([("piece length", Item::Int(piece))]);
    if !chance.one_in(20) {
        info.insert("name", a_name(chance));
    }
    if chance.one_in(8) {
        info.insert("private", Item::Int(chance.below(3) as i64 - 1));
    }
    let v2 = chance.one_in(3);
    let v1 = !v2 || chance.one_in(2);
    let lengths: Vec<i64> = (0..1 + chance.below(6)).map(|_| a_length(chance, honest)).collect();
    let paths: Vec<Vec<Item>> = lengths
        .iter()
        .map(|_| (0..chance.below(4).max(usize::from(honest))).map(|_| a_name(chance)).collect())
        .collect();
    if v1 {
        let total: i64 = lengths.iter().fold(0, |sum: i64, length| sum.saturating_add(*length));
        let pieces = if honest { (total as usize).div_ceil(piece as usize) * 20 } else { chance.below(90) };
        info.insert("pieces", vec![5u8; pieces]);
        if lengths.len() == 1 && chance.one_in(2) {
            info.insert("length", Item::Int(lengths[0]));
        } else {
            let files = lengths.iter().zip(&paths).map(|(length, path)| {
                let mut file = Item::dict([("length", Item::Int(*length)), ("path", Item::list(path.clone()))]);
                if chance.one_in(6) {
                    file.insert("attr", Item::from(*chance.of(&["p", "x", "h", "l", "px", ""])));
                }
                if chance.one_in(10) {
                    file.insert("path.utf-8", Item::list([a_name(chance)]));
                }
                if chance.one_in(10) {
                    file.insert("symlink path", Item::list([a_name(chance), a_name(chance)]));
                }
                file
            });
            info.insert("files", Item::list(files.collect::<Vec<_>>()));
        }
    }
    let mut layers = Vec::new();
    if v2 {
        info.insert("meta version", Item::Int(if chance.one_in(10) { chance.below(4) as i64 } else { 2 }));
        // A tree as deep as the paths are long; a name used twice is a folder shared, or a
        // file where a folder is.
        let mut tree = Item::dict::<Vec<u8>>([]);
        for (number, (length, path)) in lengths.iter().zip(&paths).enumerate() {
            // Only an honest size has hashes made for it: the others are sizes no machine
            // has room for the hashes of.
            let sized = if honest { *length as usize } else { 0 };
            let (mut root, layer) = made_up(number as u8 + 1, sized, piece.max(1) as usize);
            if chance.one_in(12) {
                root.truncate(chance.below(40));
            }
            let mut leaf = Item::dict([("length", Item::Int(*length))]);
            if *length > 0 || chance.one_in(4) {
                leaf.insert("pieces root", root.clone());
            }
            if let Some(mut layer) = layer.filter(|_| !chance.one_in(10)) {
                // Now and then a layer of the right length with one bit wrong in it.
                if chance.one_in(10) {
                    let at = chance.below(layer.len());
                    layer[at] ^= 1;
                }
                layers.push((root, Item::from(layer)));
            } else if chance.one_in(10) {
                layers.push((root, Item::from(chance.some(100))));
            }
            let mut node = Item::dict([("", leaf)]);
            for part in path.iter().rev() {
                let key = match part {
                    Item::Bytes(name) => name.clone(),
                    _ => b"7".to_vec(),
                };
                node = Item::dict([(key, node)]);
            }
            // Later files of the same folder take the place of earlier ones: enough of
            // them are alone in theirs.
            if let (Item::Dict(tree), Item::Dict(node)) = (&mut tree, node) {
                tree.extend(node);
            }
        }
        info.insert("file tree", if chance.one_in(15) { anything(chance, 2) } else { tree });
    }
    let mut torrent = Item::dict([("info", info)]);
    if !layers.is_empty() {
        torrent.insert("piece layers", Item::dict(layers));
    }
    for key in ["announce", "announce-list", "url-list", "httpseeds", "nodes", "comment", "creation date", "similar"] {
        if chance.one_in(4) {
            torrent.insert(key, anything(chance, 3));
        }
    }
    torrent.encode()
}

#[test]
fn torrents_that_say_anything() {
    let limits = Limits::default();
    let mut chance = Chance(8);
    let mut read = 0;
    let rounds = rounds(30_000);
    for _ in 0..rounds {
        let torrent = a_torrent(&mut chance);
        if let Ok(torrent) = Metainfo::from_bytes(&torrent, &limits) {
            holds(&torrent, &limits);
            read += 1;
        }
    }
    assert!(read * 20 > rounds, "{read} of {rounds} read: too few for their names to have been tried");
}

/// A torrent of one file of nothing, in `depth` folders, one inside the other.
fn deep(depth: usize, name: &str) -> Vec<u8> {
    let path = Item::list((0..depth).map(|_| Item::from(name)).collect::<Vec<_>>());
    let files = Item::list([Item::dict([("length", Item::Int(1)), ("path", path)])]);
    let info = Item::dict([
        ("files", files),
        ("name", Item::from("deep")),
        ("piece length", Item::Int(16384)),
        ("pieces", Item::from(vec![1u8; 20])),
    ]);
    Item::dict([("info", info)]).encode()
}

#[test]
fn folders_inside_folders_without_end() {
    // Three megabytes of torrent, which is nothing, for a file a million folders down. It
    // was the square of that to read, in time and in memory, and is its length now. A
    // debug build is given a tenth of it, to be as quick about it.
    let depth = if cfg!(debug_assertions) { 100_000 } else { 1_000_000 };
    for name in ["a", "A", "..", "con"] {
        let torrent = Metainfo::from_bytes(&deep(depth, name), &Limits::default()).expect("a torrent, if a silly one");
        assert_eq!(torrent.info.files[0].path.len(), depth);
        holds(&torrent, &Limits::default());
    }
}
