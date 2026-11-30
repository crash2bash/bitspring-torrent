# vendor

Code that is not ours, kept here because it had to be changed.

Four crates of [rqbit](https://github.com/ikatson/rqbit) 9.1.0, as published on crates.io
(Apache-2.0): `librqbit`, `librqbit-peer-protocol`, `librqbit-upnp` and
`librqbit-tracker-comms`. The workspace's
`Cargo.toml` puts these copies in place of the crates (`[patch.crates-io]`) and keeps them
out of the workspace, so our own lints and test runs leave them alone.

## librqbit

[librqbit](https://github.com/ikatson/rqbit) 9.1.0 as published on crates.io (Apache-2.0),
with protocol encryption added, with speed limits and the order of files made something
that can be changed while a torrent runs, with the rarest pieces downloaded first, and with
a check of the files that can be asked for. The published crate has no encryption, and on
some trackers most peers accept nothing else: a torrent there finds peers and downloads
nothing.

What differs from the published crate:

- `src/mse.rs` (new): Message Stream Encryption. The key agreement, RC4, and the reader
  and writer that put a connection through it. Its tests are in the same file
- `src/peer_connection.rs`, `manage_peer_outgoing`: a connection to a peer is encrypted
  first; if the peer will not have that, it is made again in the open
- `src/session.rs`, `check_incoming_connection`: a connection from a peer is taken either
  way, encrypted or in the open
- `src/lib.rs`: the module is declared
- `src/limits.rs`: the limiter is ours (a bucket that fills at the limit's rate). The
  published one could not let through a block larger than a second's worth of the limit,
  so a limit under 16 KiB/s stopped a torrent instead of slowing it, and it started a full
  bucket on every change of the limit. Its tests are in the same file
- `src/torrent_state/mod.rs`, `src/torrent_state/live/mod.rs`, `src/session.rs`: a
  torrent's own limits live in `ManagedTorrentShared::ratelimits` (they were fixed when the
  torrent was added, and made anew on every resume), and `ManagedTorrent::set_file_order`
  sets the order its files are fetched in (it was by name, always)
- `src/torrent_state/live/holepunch.rs` (new): holepunching (BEP 55). Asking a peer to
  introduce us to one that does not answer, connecting when told to, introducing two of
  our own peers. Hooked in from `live/mod.rs`: the peer's handshake (does it do
  holepunch), peer exchange (who told us of whom), `on_peer_died` (no answer: ask), and
  the message itself
- `src/stream_connect.rs`: a peer being connected to through a punched hole is connected to
  over uTP at once, with no TCP attempt first
- `src/torrent_state/live/peer/mod.rs`, `incoming_connection`, and `on_peer_died` in
  `live/mod.rs`: a peer that connects to us while we are connecting to it was turned away;
  now one of the two connections is kept, the same one on both sides (the one begun by the
  smaller peer id), and a connection buries only the state that is its own
- `src/torrent_state/live/mod.rs`, `update_my_extended_handshake`: the port we listen on is
  said in the handshake (`p`)
- `src/tests/e2e_holepunch.rs` (new): two sessions introduced to each other by a third
- `src/torrent_state/live/peers/availability.rs` (new), `src/piece_tracker.rs`: which piece
  a peer is asked for next. The published crate gives the first one in the order of the
  files, so a torrent is always downloaded from its beginning to its end. Now the piece
  the fewest connected peers have goes first (the count is kept in `peers/mod.rs`,
  `peer/mod.rs` and `on_have`, wherever a live peer's bitfield changes or the peer stops
  being live), any of them when several are as rare, and in order only when asked to
  (`ManagedTorrent::set_in_order`). The order of files is now tiers
  (`ManagedTorrent::set_file_order` takes `Vec<Vec<usize>>`): nothing of a tier is asked
  for while a peer has something of an earlier one, and within a tier the rarest piece goes
  first whichever file it is in. Pieces a stream waits for still come before everything.
  Tests are in `piece_tracker.rs` and `availability.rs`
- `src/file_ops.rs`, `check_pieces` (in place of `initial_check`): the check of a torrent's
  files against its hashes runs on up to four threads that take pieces one after another,
  and stops at a pause with where it got to, instead of reading on one thread and starting
  over after a pause
- `src/torrent_state/initializing.rs`: `CheckReport`, what a check came to (the pieces that
  were thought to be there and are not, the files they are in, the pieces found that were
  not known of), kept as `ManagedTorrent::last_check`. A check that was paused goes on
  from where it stopped. A check somebody asked for leaves what was remembered on disk
  until it has ended, so that the program closing in the middle of it loses nothing
- `src/torrent_state/mod.rs`, `begin_recheck`, and `src/session.rs`, `Session::recheck`: a
  check that can be asked for, of a torrent in any state; the torrent then goes on as it
  was. And in `start`: when a check ends, the torrent is started or left paused by what is
  wanted then, not by what was wanted when the check began (a paused torrent started
  during its check was left paused and said to be running)
- `src/torrent_state/stats.rs`: `TorrentStatsState::Initializing` says whether the files
  are being read right now (`running`)
- `src/tests/e2e_recheck.rs` (new): a check asked for of files whole, damaged, cut short
  and put back; of a paused torrent; paused and gone on with; of a torrent started during it
- `src/torrent_state/mod.rs`: `ManagedTorrentShared::trackers` is a board (see
  librqbit-tracker-comms below) where it was a set of addresses fixed when the torrent
  was added. `ManagedTorrent::trackers` gives each tracker's state and
  `ManagedTorrent::announce` asks them now; `Session::add_trackers` and
  `Session::remove_trackers` change the list of a torrent in any state and save it
- `src/session.rs`, `make_peer_rx`: every torrent has the stream of its trackers' peers,
  with or without trackers, since they can be added while it lives. All the trackers of a
  private torrent are asked (the published crate asked one, whichever came first out of
  a set). `PeerRxTorrentInfo` holds the session weakly: held strongly from a stream the
  session's own torrent owns, a session let go of never ended
- `src/session.rs`, `AddTorrentOptions::only_trackers`, and `src/session_persistence/`: a
  torrent is put back with the trackers it was saved with, in their order, and not with
  those of its .torrent file plus the saved ones
- `src/session.rs`: a torrent's trackers in the tiers of its .torrent file's announce-list
  (the published crate made one list of them), those of a magnet link and those asked
  for besides each a tier of its own; `AddTorrentOptions::only_tracker_tiers`, the tiers
  saved with a torrent (`tracker_tiers` in the JSON, beside `trackers`; a torrent saved
  before has each tracker a tier of its own); `SessionOptions::tracker_tiers` and
  `Session::set_tracker_tiers`, what of the tiers is asked; `Session::add_tracker_tiers`
  and `Session::set_tracker_tier`. The .torrent file made for a magnet link keeps the
  tiers
- `src/torrent_state/live/mod.rs`, `on_piece_completed`: the trackers are told that the
  torrent has finished when it does, not when each is next due
- `src/tests/e2e_trackers.rs` (new): a torrent that finds nobody is given a tracker while
  it runs, finds the seeder through it and downloads; what the tracker is told of both
- `src/web_seeds.rs` (new): a torrent's web seeds (BEP 19) and what is known of each,
  kept like its trackers; the `url-list` of a .torrent file and the `ws=` of a magnet
  link read; a file's address made of a web seed's. Its tests are in the same file
- `src/torrent_state/live/web_seed.rs` (new): the web seeds asked for pieces while the
  torrent runs, each as a peer that has everything, given pieces by the same rules and
  held to the same speed limits, but taking a piece from a peer only when none is free
  (`PieceTracker::acquire_piece_politely`). A piece is asked for as byte ranges of the
  files it lies in; one that fails is left alone for longer each time, one that gives
  what is not the torrent's is dropped. Asked with the trackers' client, so none on the
  local network unless the session says so
- `src/torrent_state/live/mod.rs`: `write_to_disk`, which takes in a received chunk,
  moved out of the peer's handler it was nested in and made to say what became of the
  chunk (`Accepted`), so that a web seed hands its chunks in the same way. A peer asks
  only for the chunks of a piece that are not written yet
  (`ChunkTracker::is_chunk_downloaded`): a piece taken over from another peer is not
  downloaded again from its start
- `src/piece_tracker.rs`: the endgame. With every piece still wanted in somebody's
  hands, a peer with nothing to do takes over the one that has been with another the
  longest, if that is longer than a piece takes it (a peer that has not finished one
  waits 5 s, and nobody less than 2 s)
- `src/session.rs`: `AddTorrentOptions::web_seeds` and `only_web_seeds`,
  `Session::add_web_seeds` and `remove_web_seeds`, `ListOnlyResponse::web_seeds`;
  `session_persistence`: the web seeds saved with a torrent (JSON; not in Postgres)
- `src/tests/e2e_web_seeds.rs` (new): a torrent downloaded whole from a web server with
  no peer; a server that gives other bytes, one without the files, one that does not
  give parts of a file, one on the local network; the list over a restart
- `src/make_torrent.rs` (new): making a .torrent file of a file or a folder, beside
  rqbit's `create_torrent`, which stays for its own tests: the files in the order of
  their names, the pieces hashed on several threads, a piece length that follows the
  size, tiers of trackers, web seeds, a comment, the private flag, a source, with how
  far it has got and a way to call it off. Written out by hand, the published types
  having no place for half of it. Its tests are in the same file
- `src/move_files.rs` (new): moving a torrent's files from one folder to another. Renamed
  where that can be done (the same disk), with the renames undone if one fails; copied
  otherwise, holes kept as holes, and the originals removed only when every copy is
  whole and the new folder has been saved. Nothing in the new folder is written over;
  files found there where the torrent's own are missing stop the move (`FoundFiles`)
  unless the caller says to take them, which is asked before the torrent's files are
  closed. `MoveProgress` says how far it has got and calls it off. Its tests are in the
  same file
- `src/torrent_state/mod.rs`: the folder a torrent's files are in is read through
  `ManagedTorrentShared::output_folder()` everywhere (it was a field fixed when the
  torrent was added; `moved_to` holds where the files went). `ManagedTorrent::move_files`
  closes the files of a stopped torrent, moves them, and opens them where they are; a
  torrent whose files are being moved is neither started nor checked
- `src/session.rs`, `Session::move_files`: stops a running torrent for the move, saves
  the new folder, clears away what is left at the old one, and starts the torrent again
- `src/move_files.rs`: nothing is copied to another disk without room for the files
  there ([`NoRoom`], with a little to spare): what they take is what they take now where
  that disk keeps holes, and their length where it does not (HFS+, FAT, exFAT); the
  report says what is left there after them and how much the chosen files will grow by
  as they are filled in (`room_left`, `to_grow`). `disk`: which disk a file is on, what
  it takes, what a disk has free and whether it keeps holes, on macOS, Linux and Android
  (statvfs, statfs) and Windows (GetDiskFreeSpaceEx, GetVolumeInformation)
- `src/tests/e2e_move.rs` (new): a running torrent moved and still seeding with nothing
  checked again; a stopped one; a folder with a file of its name in it; a file moved
  by hand, refused and then taken; after a restart

Not connecting to ourselves. rqbit told only by a handshake that came back with our own
peer id, and the side connected to closed without its handshake, so the side that
connected took the address for a peer gone and kept trying it:

- `src/own_addresses.rs` (new): `OwnAddresses`, what is known of our addresses: the
  machine's network interfaces, the router's outside address (UPnP), what trackers (BEP
  24) and peers (`yourip`, believed when two agree) say they see us at, and addresses
  whose connection was answered as us. A peer is ours at one of those addresses and our
  port, or at an address that answered as us, at any port. What is not heard again in an
  hour is forgotten. Its tests are in the same file
- `src/session.rs`: a connection that reaches us from ourselves is answered with our
  handshake before it is closed, so the side that connected learns whom it reached; the
  router and trackers are told where to say our address; `Session::own_addresses`,
  `peers_passed_over_as_own`, `router_hides_its_address`
- `src/torrent_state/live/mod.rs`: a peer at one of our addresses is not connected to;
  one that turns out to be us is not tried again, and its address is ours for every
  torrent; what a peer says it sees us at is passed on
- `src/tests/e2e_own_addresses.rs` (new): a session given itself as a peer, at its own
  port and behind a port that leads to it

Feeds of torrents (RSS):

- `src/session.rs`, `Session::http_client`: the client for what a person asks for by its
  address, through the proxy if one is set; the engine asks feeds with it

Its tests, the published ones and the new ones:

```
cargo test --manifest-path vendor/librqbit/Cargo.toml --target-dir target/librqbit \
    --no-default-features --features rust-tls --lib
```

To move to a newer librqbit: replace the folder with the new crate, bring the changes
above over, and run those tests. Two of them (`test_e2e_download_*`) pass whole torrents
between sessions over TCP and uTP, through the encryption in both directions.

## librqbit-peer-protocol

The messages peers send each other. Added: the holepunch message.

- `src/extended/ut_holepunch.rs` (new): the message, written as the specification has it and
  read as libtorrent writes it too (it leaves the error code out where there is no error).
  Its tests are in the same file
- `src/extended/mod.rs`, `src/lib.rs`: `ut_holepunch` in the handshake's list of extensions
  and among the extended messages

```
cargo test --manifest-path vendor/librqbit-peer-protocol/Cargo.toml --target-dir target/peer-protocol
```

(The crate's benchmark and its `criterion` dependency were left out.)

## librqbit-upnp

Asks the router to forward a port. Changed: `forward_port` in `src/lib.rs` is called for UDP
as well as TCP. The published crate forwarded TCP alone, which leaves uTP unreachable from
outside. Added: the router is asked for its outside address every five minutes
(`UpnpPortForwarder::on_external_ip`, GetExternalIPAddress). miniupnpd, on most routers,
answers with none when that address is not of the internet (a provider's NAT), and that
is passed on as `None`. Its test is in the same file. (Its two examples were left out.)

```
cargo test --manifest-path vendor/librqbit-upnp/Cargo.toml --target-dir target/upnp
```

## librqbit-tracker-comms

Asks trackers for peers. Added: no tracker on this machine or the local network is asked,
unless that is asked for. A torrent names its trackers, so one "at" 127.0.0.1 or
192.168.1.1 is a stranger's way to what only this machine can reach. And: what is known
of each tracker is kept and can be read, the list can be changed and the trackers asked
by hand while they are being asked, and they are told what a tracker is owed word of.
And tiers (BEP 12): the published crate asked every tracker of a torrent, whatever
tier it was in.

- `src/board.rs` (new): `Board`, a torrent's trackers in their order, each with its state
  (`TrackerRow`: answered or failed and how, the peers, seeds and leeches of its last
  answer, when it is asked next). `add`, `remove`, `announce` (by hand: not sooner than
  the tracker's own shortest interval, or a minute after it was last asked) and
  `announce_now` (the torrent finished). The moment each tracker is due is the board's,
  and whoever asks it waits on the board. The trackers are in tiers (`tiered`,
  `add_tiers`, `set_tier`, `tiers`), and the board decides which are asked and which
  wait in reserve (`TrackerState::Standby`): of a tier, the one in use (the first, until
  another answers in its place) or all of them, all at once when the one in use fails;
  every tier, or the first with one answering (`Tiers`, `set_tiers`, changed while they
  are asked). One in reserve asked for by name is asked once. Its tests are in the same
  file
- `src/tracker_comms.rs`: `TrackerComms::start` takes a board in place of a set of
  addresses and always gives a stream. The published crate's two loops (HTTP and UDP,
  each with its own way of trying again) are one, `ask_tracker`, which writes on the
  board. What is told is right now: "started" with the first request answered,
  "completed" once, when the torrent became whole while it ran (over UDP the published
  crate said "completed" with every request of a torrent that had everything, and over
  HTTP never), "stopped" when the stream is dropped, to the trackers that had answered.
  While the size of a torrent is not known (a magnet link being resolved) 16 KiB is said
  to be left and not nothing, which is the word of a seed. A request is given 30
  seconds, a failed tracker is asked again after 10 seconds and then twice as long each
  time up to 10 minutes, and what went wrong is kept without the request's address

- `src/reach.rs` (new): which addresses are local (`is_local`, `is_local_host`), and
  `internet_only`, which makes an HTTP client that looks names up without the local
  addresses they point to and is not sent on (redirected) to a local one. The check is of
  the address the request goes to, when it goes: a name looked up beforehand may point
  elsewhere by then. Its tests are in the same file
- `src/tracker_comms.rs`: `TrackerComms::start` takes `local_trackers`; without it,
  trackers local by their look are not asked (the board says so of each), and the
  address a UDP tracker's name points to is checked each time it is looked up
- in `librqbit`, `src/session.rs`: `SessionOptions::local_trackers`, and an HTTP client for
  trackers apart from the one that fetches what the person asked for by its address
- `src/tracker_comms_http.rs`, `src/tracker_comms.rs`: the address an HTTP tracker says it
  saw us at (`external ip`, BEP 24) is read and passed to `TrackerComms::start`'s `seen_at`

Through a proxy the proxy looks names up, so only addresses written out and names that
are local by their look are refused.

```
cargo test --manifest-path vendor/librqbit-tracker-comms/Cargo.toml --target-dir target/tracker-comms
```

(The `backon` dependency went with the loops that used it.)
