# vendor

Code that is not ours, kept here because it had to be changed.

Four crates of [rqbit](https://github.com/ikatson/rqbit) 9.1.0, as published on crates.io
(Apache-2.0): `librqbit`, `librqbit-peer-protocol`, `librqbit-upnp` and
`librqbit-tracker-comms`. The workspace's
`Cargo.toml` puts these copies in place of the crates (`[patch.crates-io]`) and keeps them
out of the workspace, so our own lints and test runs leave them alone.

## librqbit

[librqbit](https://github.com/ikatson/rqbit) 9.1.0 as published on crates.io (Apache-2.0),
with protocol encryption added, and with speed limits and the order of files made something
that can be changed while a torrent runs. The published crate has no encryption, and on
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
outside. (Its two examples were left out.)

## librqbit-tracker-comms

Asks trackers for peers. Added: no tracker on this machine or the local network is asked,
unless that is asked for. A torrent names its trackers, so one "at" 127.0.0.1 or
192.168.1.1 is a stranger's way to what only this machine can reach.

- `src/reach.rs` (new): which addresses are local (`is_local`, `is_local_host`), and
  `internet_only`, which makes an HTTP client that looks names up without the local
  addresses they point to and is not sent on (redirected) to a local one. The check is of
  the address the request goes to, when it goes: a name looked up beforehand may point
  elsewhere by then. Its tests are in the same file
- `src/tracker_comms.rs`: `TrackerComms::start` takes `local_trackers`; without it,
  trackers local by their look are not started, and the address a UDP tracker's name
  points to is checked each time it is looked up
- in `librqbit`, `src/session.rs`: `SessionOptions::local_trackers`, and an HTTP client for
  trackers apart from the one that fetches what the person asked for by its address

Through a proxy the proxy looks names up, so only addresses written out and names that
are local by their look are refused.

```
cargo test --manifest-path vendor/librqbit-tracker-comms/Cargo.toml --target-dir target/tracker-comms
```
