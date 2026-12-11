# torrent-core

BitSpring Torrent's own BitTorrent, being written to take the place of librqbit (the copies
in `vendor/`). Until it does, the apps go on running on librqbit and nothing here is used by
them.

## What is different about it

**It does no input or output.** Nothing in this crate opens a socket, touches a file or asks
the time. It is told what happened (these bytes came from this peer, this block reached the
disk, a second passed) and answers with what to do. Whoever drives it owns the sockets, the
files and the clock. So a swarm of a hundred peers, some slow, some lying, one of them on a
disk that fills up, can be run in a test in simulated time and come out the same way every
time, and every rule below can be tried against it before a real peer sees it. An async
runtime among this crate's dependencies would be the end of that.

**A block is the unit, not a piece.** A piece's blocks go to whichever peers ask next, a
block can be asked of a second peer while the first still owes it, and in a v2 torrent
every block is checked by itself the moment it arrives. A v1 torrent is the same thing with
the check put off until the piece is whole.

**What strangers send is read as what it is.** A `.torrent` file, a magnet link and every
message from a peer is somebody else's bytes: lengths are limited before anything is
allocated, names of files are made safe for every system at once, and a torrent's hash is
taken from its bytes as they were written, never from our own rewriting of them.

## What is here

| Module | What it is |
|---|---|
| `bencode` | The encoding. Values borrow from the input and remember the bytes they were written as |
| `ids` | A torrent's hash (v1, v2 or both), a peer's id |
| `bitfield` | A bit for every piece, in words of 64 |
| `layout` | Which bytes of which files a piece is; blocks; v1 (files end to end) and v2 (every file starts a piece) |
| `metainfo` | Reading a `.torrent` file: v1, v2 and hybrid, with everything old torrents do |
| `magnet` | Magnet links: hex and base32 hashes, v2 hashes, trackers, web seeds, chosen files |
| `hash`, `merkle` | SHA-1 and SHA-256 of pieces as their blocks arrive; the hash trees of v2 |
| `wire` | The messages peers exchange, read in place from the buffer they arrived in |
| `picker` | Which block to ask which peer for |
| `pace` | How much to ask of each peer by its own measured speed; when a block is late; when to ask a second peer for it |
| `time` | The moment, as whoever drives the crate says it is |

On a torrent of a million pieces (`cargo test -p torrent-core --release a_million_pieces --
--ignored --nocapture`, an M4 Max): a peer's `have` takes 18 ns, choosing sixteen blocks for
a peer 0.4 µs, a block arriving 36 ns. None of these depends on how many pieces there are.

Two sets of tests are of the parts together. `tests/whole.rs` reads a real torrent, downloads
one from two peers of whom one lies, and makes and checks a v2 torrent. `tests/hostile.rs`
gives everything that reads a stranger's bytes thousands of torrents, links and messages
broken on purpose, and asks only that nothing panics, hangs or takes memory on a stranger's
word, and that what is taken for good is safe to use. `HOSTILE_ROUNDS=400000 cargo test -p
torrent-core --release --test hostile` is the thorough run.

## What comes next, in order

1. **A torrent that downloads, in simulation.** One peer's state and one torrent's state as
   machines that take events; a model of each peer (how fast, how late, how often it stalls)
   that sizes what is asked of it in seconds of its own speed; choking; and the simulated
   network, disk and clock to run swarms in.
2. **The same torrent on a real network.** TCP, the disk (blocks kept in memory until their
   piece is whole and hashed there, written in one go, never read back to be checked), HTTP
   and UDP trackers, and a journal of what was written so that a crash is followed by no
   check of anything. `bst` downloads a real torrent with it.
3. **Everything librqbit does for us now.** Encryption, the DHT, peer exchange, local
   discovery, magnet links, web seeds, port forwarding, uTP and holepunching, speed limits,
   streams, moving files, checking, making torrents. `vendor/README.md` is the list.
4. **The engine changes over.** `torrent-engine` runs on this crate, reads the session
   librqbit left (`session.json`, `.torrent`, `.bitv`), and `vendor/` goes.
5. **What no other engine does** (below).

## What it is for

Things users of every client complain of, that an engine can fix and none has:

- **Why is it slow?** Every time the engine cannot ask for a block it knows why (no peer has
  the piece, every peer is choking us, the disk is behind, the limit is reached, the tracker
  refused). It says the one reason, not a log.
- **Never checking again.** What was written is journaled; after a crash or a pulled plug
  only the pieces that were in the air are looked at.
- **A disk that went away is a state.** Torrents on an unplugged drive wait for it; nothing
  is downloaded again into an empty folder.
- **What you already have.** Files of another torrent, or lying on the disk, that are the
  same bytes are found by their hashes and used in place (cloned where the file system can),
  so another release of the same thing costs neither time nor room.
- **Files moved or renamed keep seeding.** Files are known by what they are, not where.
- **One file means one file.** The pieces a wanted file shares with unwanted neighbours are
  kept apart, and nothing of an unwanted file appears on disk.
- **Playing at once, from anywhere in the file.** Pieces are picked by when the player will
  need them, the parts of a video file that say where everything is are fetched first, and a
  block that is late is asked of a second peer.
- **No stall at the end.** The same asking twice, held to a small share of the bytes, in
  place of the usual end game.
- **A VPN that cannot be leaked past.** One rule owns every socket there is, including the
  ones for names and for the router; with the tunnel gone, nothing is sent.
- **A phone is not a small desktop.** Storage the user chose on Android is written to
  directly; the engine can be stopped and started in under a second because Android will
  stop it; nothing wakes the radio that can wait.

And things that are tempting and are not to be done: telling a tracker anything but the
truth, peers found by any way but the tracker on a private torrent, asking trackers more
often than they said, uploading only to whoever pays best, and any transport that does not
yield to other traffic.
