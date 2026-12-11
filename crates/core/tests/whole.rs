//! The parts together: a torrent read, its blocks picked, asked for and sent through the
//! encoding peers use, hashed as they arrive, checked and put where they belong.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use torrent_core::{
    BLOCK, Bitfield, Block, InfoHash, Layout,
    bencode::Item,
    hash, magnet, merkle,
    metainfo::{Error, Limits, Metainfo, Version},
    pace::{Pace, Tuning},
    picker::{Order, PeerKey, Picker},
    time::Time,
    wire::{BlockRequest, Decoder, Message, encode_piece_header},
};

/// Bytes that look like nothing in particular and are the same every time.
fn noise(length: usize, mut seed: u64) -> Vec<u8> {
    (0..length)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect()
}

fn piece_bytes(layout: &Layout, files: &[Vec<u8>], piece: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    for slice in layout.slices(piece, 0, layout.piece_len(piece)) {
        bytes.extend_from_slice(&files[slice.file][slice.offset as usize..][..slice.length as usize]);
    }
    bytes
}

#[test]
fn a_real_torrent() {
    let bytes = include_bytes!("data/ubuntu-21.04-live-server-amd64.iso.torrent");
    let torrent = Metainfo::from_bytes(bytes, &Limits::default()).unwrap();
    // The hash every other client knows this torrent by (and Python's hashlib agrees).
    let InfoHash::V1(hash) = torrent.info_hash else { panic!("a v1 torrent") };
    assert_eq!(hash.to_string(), "cab507494d02ebb1178b38f2e9d7be299c86b862");
    assert_eq!(torrent.info.version, Version::V1);
    assert!(torrent.info.single_file);
    assert_eq!(torrent.info.name, "ubuntu-21.04-live-server-amd64.iso");
    assert_eq!(torrent.info.files.len(), 1);
    assert_eq!(torrent.info.files[0].path, ["ubuntu-21.04-live-server-amd64.iso"]);
    assert_eq!(torrent.info.total_size(), 1_174_243_328);
    assert_eq!(torrent.info.piece_length, 262_144);
    assert_eq!(torrent.info.piece_count(), 4480);
    assert_eq!(torrent.info.layout.piece_len(4479), 1_174_243_328 - 4479 * 262_144);
    assert!(torrent.announce.iter().flatten().any(|url| url.contains("torrent.ubuntu.com")), "{:?}", torrent.announce);
    assert!(!torrent.info.private);

    let link = magnet::Magnet::bare(torrent.info_hash).to_link();
    assert_eq!(link, "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862");
    assert_eq!(magnet::parse_any(&link).unwrap().info_hash, torrent.info_hash);
    assert_eq!(magnet::parse_any(" CAB507494D02EBB1178B38F2E9D7BE299C86B862\n").unwrap().info_hash, torrent.info_hash);
}

#[test]
fn a_v1_torrent_downloaded_from_two_peers_one_of_them_lying() {
    // Four files end to end, one of them empty, in pieces of two blocks.
    let piece_length = 2 * BLOCK;
    let files = vec![noise(50_000, 1), Vec::new(), noise(100_000, 2), noise(7, 3)];
    let paths: [&[&str]; 4] = [&["a.bin"], &["empty"], &["dir", "c.bin"], &["dir", "d.txt"]];
    let made = Layout::end_to_end(piece_length, files.iter().map(|f| f.len() as u64)).unwrap();
    let hashes: Vec<u8> = (0..made.piece_count()).flat_map(|p| hash::sha1(&piece_bytes(&made, &files, p)).0).collect();
    let info = Item::dict([
        ("name", Item::from("set")),
        ("piece length", Item::from(piece_length)),
        ("pieces", Item::from(hashes)),
        (
            "files",
            Item::list(files.iter().zip(paths).map(|(file, path)| {
                Item::dict([
                    ("length", Item::Int(file.len() as i64)),
                    ("path", Item::list(path.iter().map(|part| Item::from(*part)))),
                ])
            })),
        ),
    ]);
    let written =
        Item::dict([("announce", Item::from("http://tracker.example/announce")), ("info", info.clone())]).encode();

    let torrent = Metainfo::from_bytes(&written, &Limits::default()).unwrap();
    assert_eq!(torrent.info_hash, InfoHash::V1(hash::sha1(&info.encode())));
    assert_eq!(torrent.announce, [["http://tracker.example/announce"]]);
    assert_eq!(
        torrent.info.files.iter().map(|f| f.path.join("/")).collect::<Vec<_>>(),
        ["a.bin", "empty", "dir/c.bin", "dir/d.txt"]
    );
    assert_eq!(torrent.info.layout, made);

    let layout = Arc::new(torrent.info.layout.clone());
    let pieces = layout.piece_count();
    let everything = Bitfield::full(pieces);
    let mut picker = Picker::new(layout.clone(), &Bitfield::new(pieces), 42);

    const HONEST: usize = 0;
    const LIAR: usize = 1;
    picker.seed_joined();
    picker.peer_joined(&everything);
    let mut paces = [Pace::new(Some(8), Tuning::default()), Pace::new(Some(8), Tuning::default())];
    let mut owed = [VecDeque::<Block>::new(), VecDeque::new()];
    let mut liar_is_here = true;
    let mut lies = 0;
    let mut failures = 0;

    let decoder = Decoder::default();
    let mut arriving: BTreeMap<u32, BTreeMap<u32, Vec<u8>>> = BTreeMap::new();
    let mut disk: Vec<Vec<u8>> = files.iter().map(|f| vec![0; f.len()]).collect();
    let mut now = Time::START;

    let mut rounds = 0;
    while !picker.is_finished() {
        rounds += 1;
        assert!(rounds < 10_000, "it does not end");
        now = now + Duration::from_millis(10);
        if rounds % 100 == 0 {
            paces.iter_mut().for_each(|pace| pace.tick(now));
        }
        for peer in [HONEST, LIAR] {
            if peer == LIAR && !liar_is_here {
                continue;
            }
            let key = PeerKey(peer as u32);
            let mut asked = Vec::new();
            picker.pick(key, &everything, paces[peer].room(now) as usize, Order::Rarest, &mut asked);
            paces[peer].asked(now, asked.len() as u32);
            owed[peer].extend(asked);

            // The peer answers the request it has had longest. Both ways through the
            // bytes peers really exchange.
            let Some(block) = owed[peer].pop_front() else { continue };
            let request = Message::Request(BlockRequest {
                piece: block.piece,
                begin: block.begin(),
                length: layout.block_len(block),
            });
            let mut sent = Vec::new();
            request.encode(&mut sent);
            let Ok(Some((Message::Request(wanted), used))) = decoder.decode(&sent) else { panic!("a request") };
            assert_eq!(used, sent.len());
            assert!(layout.holds(wanted.piece, wanted.begin, wanted.length));
            let mut data =
                piece_bytes(&layout, &files, wanted.piece)[wanted.begin as usize..][..wanted.length as usize].to_vec();
            if peer == LIAR && lies == 0 {
                data[0] ^= 0xff;
                lies += 1;
            }
            let mut reply = Vec::new();
            encode_piece_header(wanted.piece, wanted.begin, data.len() as u32, &mut reply);
            reply.extend_from_slice(&data);

            let Ok(Some((Message::Piece { piece, begin, data }, _))) = decoder.decode(&reply) else {
                panic!("a piece")
            };
            let block = Block { piece, index: begin / BLOCK };
            paces[peer].arrived(now, data.len() as u32);
            let arrival = picker.received(block, key);
            assert!(arrival.fresh, "nothing was asked for twice");
            assert_eq!(arrival.cancel, [None, None]);
            arriving.entry(piece).or_default().insert(block.index, data.to_vec());
            if !arrival.piece_complete {
                continue;
            }

            let blocks = arriving.remove(&piece).unwrap();
            let length = layout.piece_len(piece);
            let digest =
                hash::sha1_of_blocks(length, blocks.iter().map(|(index, data)| (index * BLOCK, data.as_slice())));
            if digest.is_some() && digest == torrent.info.piece_hash_v1(piece) {
                let whole: Vec<u8> = blocks.into_values().flatten().collect();
                let mut at = 0;
                for slice in layout.slices(piece, 0, length) {
                    let bytes = &whole[at..at + slice.length as usize];
                    disk[slice.file][slice.offset as usize..][..bytes.len()].copy_from_slice(bytes);
                    at += bytes.len();
                }
                picker.piece_passed(piece);
            } else {
                // One of those its blocks came from lied, and the liar is among them.
                failures += 1;
                assert!(picker.piece_failed(piece).contains(&PeerKey(LIAR as u32)));
                liar_is_here = false;
                let given_up: Vec<Block> = owed[LIAR].drain(..).collect();
                paces[LIAR].dropped(given_up.len() as u32);
                given_up.into_iter().for_each(|block| picker.gave_up(block, PeerKey(LIAR as u32)));
                picker.peer_left(&everything);
            }
        }
    }

    assert_eq!((lies, failures), (1, 1));
    assert!(picker.have().all());
    assert_eq!(disk, files, "every byte where it belongs");
    assert_eq!(picker.availability(0), 1, "the one who told the truth is still here");
}

#[test]
fn a_v2_torrent_made_and_checked() {
    let piece_length = 2 * BLOCK;
    // Three pieces and a hash for each; less than a piece; exactly a piece.
    let files = [
        ("a.bin", noise(5 * BLOCK as usize + 100, 4)),
        ("b.txt", noise(1000, 5)),
        ("c.bin", noise(piece_length as usize, 6)),
    ];
    let roots: Vec<_> = files.iter().map(|(_, data)| merkle::file_root(&merkle::leaves_of(data))).collect();
    let tree = Item::dict(files.iter().zip(&roots).map(|((name, data), root)| {
        let file = Item::dict([("length", Item::Int(data.len() as i64)), ("pieces root", Item::from(&root.0[..]))]);
        (*name, Item::dict([("", file)]))
    }));
    let info = Item::dict([
        ("file tree", tree),
        ("meta version", Item::Int(2)),
        ("name", Item::from("v2")),
        ("piece length", Item::from(piece_length)),
    ]);
    let layer_of_a: Vec<u8> =
        merkle::piece_layer(&merkle::leaves_of(&files[0].1), 2).iter().flat_map(|hash| hash.0).collect();
    assert_eq!(layer_of_a.len(), 3 * 32);
    let with_layers = |layers: Item| Item::dict([("info", info.clone()), ("piece layers", layers)]).encode();

    let torrent = Metainfo::from_bytes(
        &with_layers(Item::dict([(roots[0].0.to_vec(), Item::from(layer_of_a))])),
        &Limits::default(),
    );
    let torrent = torrent.unwrap();
    assert_eq!(torrent.info.version, Version::V2);
    assert_eq!(torrent.info_hash, InfoHash::V2(hash::sha256(&info.encode())));
    assert!(!torrent.info.single_file);
    // Every file starts a piece: three pieces, one and one.
    let layout = &torrent.info.layout;
    assert_eq!(layout.piece_count(), 5);
    assert_eq!(
        (0..5).map(|p| layout.piece_len(p)).collect::<Vec<_>>(),
        [piece_length, piece_length, BLOCK + 100, 1000, piece_length]
    );

    let data: Vec<Vec<u8>> = files.iter().map(|(_, data)| data.clone()).collect();
    for (number, file) in torrent.info.files.iter().enumerate() {
        assert_eq!(file.path, [files[number].0]);
        let root = file.pieces_root.unwrap();
        assert_eq!(root, roots[number]);
        for (nth, piece) in layout.pieces_of(number).enumerate() {
            let bytes = piece_bytes(layout, &data, piece);
            let blocks = merkle::leaves_of(&bytes);
            let mut spoiled = bytes.clone();
            spoiled[bytes.len() / 2] ^= 1;
            match torrent.piece_layers.get(&root) {
                Some(layer) => {
                    assert!(merkle::verify_piece_layer(layer, piece_length, &root));
                    assert!(merkle::verify_piece(&blocks, 2, &layer[nth]));
                    assert!(!merkle::verify_piece(&merkle::leaves_of(&spoiled), 2, &layer[nth]));
                }
                // A file of one piece or less is checked against its root itself.
                None => {
                    assert_eq!(merkle::file_root(&blocks), root);
                    assert_ne!(merkle::file_root(&merkle::leaves_of(&spoiled)), root);
                }
            }
        }
    }
    assert_eq!(torrent.piece_layers.len(), 1, "only the file of more than a piece has a layer");

    // Without the hashes of a's pieces the file is of no use: they cannot be had from
    // the description, only from a peer.
    let without = Metainfo::from_bytes(&with_layers(Item::dict::<Vec<u8>>([])), &Limits::default());
    assert!(matches!(without, Err(Error::NoPieceLayer { .. })), "{without:?}");

    let link = magnet::Magnet::bare(torrent.info_hash).to_link();
    assert!(link.starts_with("magnet:?xt=urn:btmh:1220"), "{link}");
    assert_eq!(magnet::Magnet::parse(&link).unwrap().info_hash, torrent.info_hash);
}
