# torrent-drive

What drives `torrent-core`: the sockets, the files and the clock that it has none of. The
core is told what happened and says what to do; this crate makes things happen and does
what it is told. Until the engine changes over (`crates/core/README.md`, "What comes
next"), the apps run on librqbit and only `bst own` and this crate's tests use it.

## What is here

| Module | What it is |
|---|---|
| `client` | The port peers come to and the torrents behind it. Each torrent is one task that owns its `Torrent` and is the only one to touch it; everything reaches it as an event, and it never waits on a socket or on the disk |
| `peer` | A peer over TCP: the handshake, a task that reads whole messages off the socket and one that writes ours. A message is read only as far as knowing that one of its kind may be that long |
| `disk` | A thread that hashes pieces, writes them and reads blocks back for peers, in the order asked; and the journal |
| `announce` | Trackers over HTTP and UDP, a task for each tier: its trackers asked in turn until one answers, none sooner than it said |

**A piece is never read back to be checked.** Its blocks stay in memory, each in the
message it came in, are hashed there when the last has come, and are written in one go if
the piece is right.

**What was written is written down.** The journal is a file beside the torrent that is only
added to: a piece goes in it once its bytes are safely in the files (`fsync`, then the
journal, about once a second). A torrent taken up again believes it and reads nothing.
What it cannot be believed about is looked at: an entry carries a check of itself, since a
crash can leave a file longer than what was written to it; and a file that is gone or
shorter than the journal has it loses the pieces past its end, and only those.

**What a peer may do to us is bounded.** A message is refused by its length and kind
before any of it is waited for, a peer that does not read what is written to it is
dropped, no more than 64 strangers at a time may be saying who they are, and where a
peer that sent wrong bytes came from is not connected to again.

## What it does, measured

`tests/loopback.rs` is two clients of ours and a tracker written for the test, on this
machine, over real sockets and a real disk; nothing outside is spoken to.

- A torrent of four files goes from one client to the other, found through an HTTP tracker
  that is told the truth (started with everything left, completed, stopped), with not a
  byte fetched for nothing. Taken up again it is all there by the journal's word. With a
  file cut short, the 33 pieces past its new end are fetched again and no others.
- A tracker that is not there, in a tier before one over UDP that is, keeps nothing waiting.
- Strangers written by hand: rubbish for a handshake, another torrent's hash, a message
  two gibibytes long, a choke with something in it, a bitfield of the wrong length. Each
  is let go, and a client that came for the torrent is not disturbed. One that asks as the
  protocol has it is given the bytes it asked for, and refused what is no block.
- `cargo test -p torrent-drive --release --test loopback -- --ignored --nocapture`: half a
  gibibyte between two clients arrives at 1180 MiB/s and is safe on the disk at 956 MiB/s
  (an M4 Max; the network being no limit, this is the clients and the disk).

## Not here yet

- Trackers over HTTPS. Peers are found by HTTP and UDP trackers, and by `--peer`.
- Everything in step 3 of the core's list: encryption, the DHT, peer exchange, magnet
  links, uTP, limits of speed.
- Torrents of the second version only: their hash trees are not asked of peers yet.
- Choosing files, and the order of pieces, from outside: the core does both, and `Handle`
  does not pass it on.
- A port for peers over IPv6. Peers over IPv6 are gone to; they cannot come.
- Waiting for a disk that is behind: blocks wait in memory with no limit but the speed of
  the network, and hashing shares the one thread with writing.
- Checking the pieces that were in the air when a crash came: they are fetched again.
