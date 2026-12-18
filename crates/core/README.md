# torrent-core

BitSpring Torrent's own BitTorrent, written to take the place of librqbit, which it has:
the engine the apps run on (`crates/engine`) is on it, and takes over the torrents
librqbit left the first time it starts where that ran.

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
| `limit` | How fast, at the most: what is to go is counted and told how long to wait, in turn and never refused; how much may be owing under a limit, and how long a peer may then be kept waiting by us |
| `metainfo` | Reading a `.torrent` file: v1, v2 and hybrid, with everything old torrents do; and what every piece of a v2 one is to hash to, whether its blocks come to that |
| `magnet` | Magnet links: hex and base32 hashes, v2 hashes, trackers, web seeds, chosen files |
| `make` | Making a torrent, of the first version, of the second only or of both: of what its files are called and how long they are, and the bytes of them fed in their order, whose pieces it hashes, or the hashes of its pieces in theirs, from whoever hashed them elsewhere. What it makes it reads again as any torrent is read, and gives out only what says what was meant |
| `hash`, `merkle` | SHA-1 and SHA-256 of pieces as their blocks arrive; the hash trees of v2 |
| `wire` | The messages peers exchange, read in place from the buffer they arrived in |
| `picker` | Which block to ask which peer for |
| `own` | Where we are, as others see us: what the router, a tracker (BEP 24), peers (`yourip`) and a connection that came back to us say of our address, who is believed and for what (a peer only with a second on another network; and a peer is passed over as ourselves only on the router's word or where a connection truly came back, never on a tracker's or peers'), for how long, and with how much kept |
| `kept_out` | Those kept out: ranges of addresses nobody is gone to at and nobody is taken from, read from the lists people keep of them (`Name:1.2.3.4-1.2.3.255` as PeerGuardian wrote them, `001.002.003.004 - 001.002.003.255 , 000 , Name` as eMule did, or a range, an address or a network to a line, of IPv6 as of IPv4), and whether an address is in one, which is a search among ranges put in order |
| `pace` | How much to ask of each peer by its own measured speed; when a block is late; when to ask a second peer for it |
| `time` | The moment, as whoever drives the crate says it is |
| `torrent` | One torrent among its peers: told what happened, it says what to send, upload, hash and save, whom to upload to, whom to drop, and why nothing is coming when nothing is |
| `mse` | What goes between two peers hidden from whoever is between them (Message Stream Encryption): a key agreed on, the torrent shown to be the same one, and RC4 from there, as either side of the exchange |
| `lsd` | Who on this network has a torrent, asked of the network itself (Local Service Discovery, BEP 14): what is said to everybody there, how often, and what is made of what they say |
| `metadata` | A torrent's description asked of peers, for one known only by a magnet link (BEP 9): asked in pieces of whoever has it, believed only with the hash the link has, and whoever gave what was not it is not asked again |
| `layers` | What the pieces of a v2 torrent's files are to hash to, asked of peers after its description (BEP 52): in runs with the hashes above them, each held against the root of its file, which the description has |
| `exchange` | Peers telling one another of their peers (BEP 11): what each has been told, what has changed since, and a peer heard no more often than it may speak |
| `portmap` | A port of the router's, asked for so that peers can come: NAT-PMP (RFC 6886) and UPnP, the bytes to send and the reading of what comes back, and whether what answers is somewhere a router of ours could be |
| `punch` | Two peers behind routers, brought together by one that both are connected to (holepunching, BEP 55): who told of whom, what was asked of whom, and how often anything is done at one peer's word. The torrent does the rest, since it knows its peers |
| `reach` | How far an address reaches, and whether one a stranger tells of is somewhere to go: anybody's to go to, or on the stranger's own small network; never this machine, the wire it is on, or a port of the system's. An IPv4 address written as IPv6 is the address it would be gone to as |
| `dht` | The DHT (BEP 5), and the one there is over IPv6 beside it (BEP 32: a node is of one of the two, `Config::newer`, and says where nodes are as `nodes6`): the messages nodes send (`krpc`), the nodes known, by how near (`table`), the number a node goes by, made from its address (`number`, BEP 42), and the node itself (`node`), which looks for who has a torrent, says that we have it, and answers what others ask. Given the packets that came and the time, it says which packets to send |
| `webseed` | A torrent's files asked of a web server that has them (BEP 19): where a file is there, which bytes of which files a run of the torrent is, what is sent to ask, and what is made of the answer, a body in chunks included |
| `tracker` | What a tracker is asked and what it answers, over HTTP and UDP: the bytes to send and the reading of what came, with nothing sent from here. And what it is asked to be told how a swarm stands and nothing else (a "scrape", BEP 48), where its address says it can be |
| `utp` | A connection over UDP that gives way to everything else on the line (uTP, BEP 29): the packets, and one end of a connection, which is told what was heard and what time it is and says what datagram to send next. What is lost is sent again; how much is sent at once goes by how long packets stand in a queue on the way (LEDBAT) |
| `socks` | Going somewhere through a proxy (SOCKS5, RFC 1928 and 1929; or one of the web asked to `CONNECT`, `socks::connect`): where the proxy is and who we are to it, read from an address as it is written; what is said to it, and what is made of what it says. The password is in nothing that is printed |
| `sim` | A swarm in memory: whole torrents talking over a made-up network, on made-up disks, by a clock that goes as fast as there is work |
| `choice` | How much a piece is wanted, from how much the files with a byte in it are: as much as the most wanted of them; and how much of a file is here |
| `stream` | Which pieces those that read a file while it comes are waiting for: what each reads now, then what each reads next, turn about, a little way on and never past the end of its file |

On a torrent of a million pieces (`cargo test -p torrent-core --release a_million_pieces --
--ignored --nocapture`, an M4 Max): a peer's `have` takes 18 ns, choosing sixteen blocks for
a peer 0.4 µs, a block arriving 36 ns. None of these depends on how many pieces there are.

`utp` is tried on ways made up in its tests, by a clock the test turns: over a line of a
megabit a second with two seconds of queue, three megabytes take 25.7 s of the 25.2 the
line needs, and once the line is felt out nothing waits in its queue behind them longer
than 98 ms (91 ms as a rule: a tenth of a second is what is aimed for); over ways that
lose one packet in five each way, pass packets by one another and give some twice, what
arrives is what was sent; one that does not read is sent no more than it has room for
and knocked at with a byte every five seconds; one that is done hears the other out for
as long as it has more to say; and whatever is said into a connection by one who
cannot see it changes nothing (`TORRENT_ROUNDS=3000` for three thousand such ways). It
does not yet ask a way how long a packet it carries (none is over 1232 bytes), wait to
say several things at once, or allow for a clock that runs fast.

Two sets of tests are of the parts together. `tests/whole.rs` reads a real torrent, downloads
one from two peers of whom one lies, and makes and checks a v2 torrent. `tests/hostile.rs`
gives everything that reads a stranger's bytes thousands of torrents, links and messages
broken on purpose, and asks only that nothing panics, hangs or takes memory on a stranger's
word, and that what is taken for good is safe to use. `HOSTILE_ROUNDS=400000 cargo test -p
torrent-core --release --test hostile` is the thorough run.

`tests/dht.rs` is three hundred nodes of the DHT on a network that is made up, where
packets take a while and one in fifty is lost. Each begins from one router, and a minute
on knows at least a bucket's worth of others and none knows all. One says it has a
torrent, to the eight nodes nearest it, asking under forty on the way; seven others, from
wherever, each find it by asking under forty. Then a third of the nodes die and five of
the rest answer every search with nodes ever nearer that are not there: it is found all
the same, each search ends, and twenty minutes on no living node knows a dead one. Twenty-three
minutes of that network take five seconds.

**What a node of the DHT is told is weighed.** An answer is taken only from the address
that was asked, saying back a transaction nobody could guess; a node is counted as known
only once it has answered; that somebody has a torrent is believed only with a token that
was given to the address it speaks from, in the last ten minutes; one address is one peer
of a torrent whatever ports it names, and a peer of five hundred torrents at most, so
nobody fills what is kept by itself; where nodes and peers are said to be is weighed by
`reach`; a search ends after two hundred nodes or a minute, whatever it is told; a node
told that we have a torrent is counted when it has said it heard; and no more than 16 kB
of answers are sent in a second, whoever asks. What tokens and transactions are made from
is given by whoever makes the node: there is none it would make do with. Told where it
is seen from outside, it goes by a number made from that address (`dht::number`, BEP 42):
one address has eight beginnings of a number to choose from, and cannot choose to stand
next to a torrent. It does so no sooner than ten minutes after the first time and twice
as long after each, a day at the most, whoever says where it is seen. What others go by
is not held against them yet.

**Encryption hides, and keeps no secret.** `mse` is what every client calls protocol
encryption: it hides what this is from equipment that slows BitTorrent down by the look of
its handshake, and many peers will have nothing else. Nobody is shown to be who they say,
and RC4 is no cipher to trust: whoever means to read what is said, can. It is here as the
rest is: each side is given the bytes that came and says which to send, with the twenty
bytes of chance it starts from given by whoever drives it. The peer's key is not taken if
it is one that makes a secret anybody could work out; a peer that does not go on as the
exchange has it is given up after as many bytes as the exchange allows, and no more are
kept; and the exchange in whatever pieces, with bytes changed on the way, ends one way or
the other.

**The network is told little, and believed about itself alone.** `lsd` says which torrents
are here to an address every client on the network listens at: each torrent once in five
minutes, and no packet sooner than a minute after the last, however many torrents there
are. What is heard there is anybody's to say, so it is taken for this much: that whoever
sent it, where it came from and at the port it names, has those of the torrents named
that are here too. An address written in the packet is not read; a port of the system's
is not gone to; a packet from an address anybody could reach is not one from this
network, and one who sends it is asking which torrents are here, so it is not heard; a
packet of our own is known by what we put in it; and no more than ten packets a second
are read at all.

**A router is asked; a gateway is believed about itself alone.** NAT-PMP is said to the
router, and its answer is the router's if it comes from there. UPnP is said to
everybody on the network, and anybody on it may answer: so `portmap` takes an answer
only from a network of somebody's own, only where it says its description is at the
machine it came from, and only if what the description says to write to is at that
machine still. What a stranger on the network can then have us do is what it could
have had anyway: be asked something by the machine beside it. What goes in a letter to
a gateway is written only if it will be read as it is, a gateway's own name for
itself included; what a gateway says is read up to a limit, by what each thing in it
is called and not by how it is spelt out; that it did as asked is its answer to
what was asked, not anything said with a `200`; and a port is ours to give back only
if the gateway says it is sent on to us (`sent_on_to`).

**What is being watched comes first.** Whatever plays a file reads it from where it
is, and goes elsewhere in it when whoever watches does. The pieces under each reader
and for a little way on (eight megabytes, two pieces at the least) are asked for
before anything else, however common they are (`stream`, and the picker's urgent
pieces); with several readers the first piece of each comes before the second of
any. A block of theirs that is slow to come is asked of a second peer sooner than
anything new is asked of anybody. Nothing past the end of the file is pressed for,
and a reader that has gone presses for nothing.

**One file means one file.** A file is wanted or it is not, and a piece is wanted as
much as the most wanted file that has a byte in it (`choice`): the piece that ends
one file begins the next, and is not whole without what it has of that. When what is
wanted changes (`Torrent::set_priorities`), every peer is told again whether it has
anything we want; it is finished when all that is wanted is here, and not finished
when more is wanted after all. Those who were told that we want nothing of anybody
(BEP 21) are told that we do, lest they take us for a seed: in a handshake said
again, which says it either way, and under the number of its own that clients made
with libtorrent have for it (`upload_only`), who take nothing back for a second
handshake; and a peer that says so of itself that way is heard. They are told the
same when the last of what is wanted comes, which they could not tell from what we
have. A block already asked for of a piece that is wanted no more is taken if it
comes, and asked of nobody again; and once none of the rest of such a piece is owed
by anybody, what is here of it is let go, not kept for as long as the torrent is.

**What is made is read before it is given out.** A torrent made here (`make`) is read
again by the same reader that reads everybody's, before a byte of the files is
hashed and again when all of them are: a name that the reader would have to make
safe, or move out of another's way, is not what was meant, and is refused by the
reader's own rules and not by a copy of them. So is a file by a name the reader
takes for filler, a tracker or web server whose address it would leave out, and a
torrent that is its trackers' affair alone and names none. One of the second version
only is made where that is asked for: of each file a tree of the hashes of its
blocks, grown as the bytes are fed and no more of it held than a piece's worth of
blocks and the file's pieces, and read back as any other, which is where what is
beside the description is held against the roots in it. Its files are in the order
of their names, and are refused in another. Each begins a piece, and where nobody
says how long pieces are that is counted. One of both versions at once is made the
same way, with a list of its files besides and the hashes of pieces as the first
version has them: over the files end to end with filler after each that does not
end a piece, but the last, which is what the reader holds the two halves to. A
file of its own where the filler is said to be (`.pad`) is refused, and so is one
file in a folder called as the folder is, which the trees alone would say is in no
folder. Pieces are a power of two and no
less than a block, and when nobody says how long, the shortest that makes no more
than some two thousand of them, up to sixteen megabytes.

**A limit slows a torrent, and stops nothing.** What comes and goes is counted against
a limit before it does, and is told how long to wait (`limit`): never that it may not
go. A block is sixteen thousand bytes, and under a limit of a thousand a second it
goes, and the next waits sixteen seconds; a limit that let nothing through larger
than a second of itself would stop where it was asked to slow. Those that wait go in
the order they came. A limit that changes changes how long is waited, by those that
wait already as by those that come after, and not how much is owed: taken off and
put back, it gives nothing away. And under a limit on what comes, no more is asked of
all the peers together than comes in a few seconds at that speed, and a peer whose
block waits to be read is not taken for late, nor for gone: what keeps it is us, for
as long as everything owing takes to read, which is longer when the limit came down
on what was asked for already. What a peer that has stopped answering owes takes
none of that room, or one such peer could hold all there is under a small limit. And
what was counted and is not to go after all, its turn not having come, gives the
turn back.

**A hole in a router is made at a third peer's word.** Two peers each behind a router
reach one another only if each sends to the other at the one moment, and a peer both
are connected to says when (`punch`). Every part of that is somebody's word for
something. One that could not be reached is asked for only of a peer that told of it
and said it knows how, once in ten minutes, and what that peer answers is what was
asked for half a minute and once, whether it says to go or that it cannot; a peer
that says it is with that one no more is not the one to ask. One that says to go
somewhere nobody asked for is
the peer in the middle of somebody else's asking, or says it is: it is heard ten times
a minute, sends us nowhere we would not go on a peer's word anyway, and what is sent
there is a few packets that ask for a connection. In the middle, two are told to go to
one another only if both are connected here and both know how, neither is told of
what is on a network the other is not on, and one peer is heard ten times a minute;
one that may not be told of is, to whoever asks, not there, whatever else is so of
it. A peer that came over uTP is, for this, where it was seen to come from: it has
one socket for that, and where it says it listens is for those that go to it over
TCP, and is what other peers are told (where it came from, if it does not say). So
the one that asked may be told to go to another port than it asked for, and that is
its answer all the same. Peers are told of a peer once it has said what it knows:
how it is reached is part of what is told, and is told once. A torrent that is its
tracker's affair alone takes no part: this tells peers of peers.

**A connection over UDP is anybody's to speak into.** There is no handshake under uTP
that only the two ends could have made: whoever knows the two addresses and the
connection's number can send what looks like the other end's. So `utp` takes word of
what has arrived only if it is of something that was sent and is not long past, takes
a packet only if it is near the next one due, and keeps no more of what is ahead or
unread than it said it had room for. One who can see what the two say can still say
it for them, as with TCP: what is said over it is checked by the torrent's hashes, and
hidden by `mse` where it is to be. The first packet of a connection is answered with
one no longer than it, so nobody is sent more than they sent by giving another's
address; and the one who answers says nothing of its own until the one who asked is
heard to have the answer, and is not kept if that is not heard in ten seconds. One
that says there is no such connection is believed only if it answers something this
connection said.

**A web server is a stranger the torrent named.** `webseed` asks for a file by the name
the torrent has for it, byte for byte and each part written as an address has it, and
not by the name it was made safe to write under here: the server has the files as
whoever made the torrent had them, so `metainfo` keeps the one beside the other where
they differ. A name that is the way out of a folder (`..`) is no file's, and nothing
is asked for by it. What a seed asks with, a word that lets one in, is asked with for
every file. What the server says before the body is read up to sixteen kibibytes and no
further, and need not be text where it is not looked at; the body is the part asked for
only if the server says so, or the start of the whole file where its start was what was
asked for; a body in chunks is put together with a limit on every line of it. A file
that has moved is where the server says, from where it was asked (`moved`), if that is
a web server at all. And since a torrent is anybody's to write and its seed is asked
with whatever path the torrent likes, `somewhere_to_ask` says where that may be: a
server anybody can reach; one on somebody's own network, where things are that do as
they are asked, only where whoever drives this said so; this machine only where it is
believed about itself; the wire, never.

`tests/swarm.rs` lives through whole swarms in `sim`: ten of them, of up to twenty-one
peers and minutes long, in a tenth of a second together, and the same way every time. What
it holds the torrent to, with peers of 1 MiB a second:

| Swarm | What comes of it |
|---|---|
| One seed, one peer, 64 MiB | 64.35 s, where 64 s is the uplink itself; nothing fetched twice |
| One seed, twenty peers at once, 32 MiB | All done in 41 to 44 s, the seed having given 43 MiB of the 640; under half a percent fetched for nothing |
| A seed of 4 MiB/s and one of 64 KiB/s | 16.2 s of the 15.75 the two could do at best: the slow one does not hold the last blocks |
| A peer that stops sending near the end | 34.6 s, where knowing at once would have made it 34.3; the fixed half minute of silence others wait is gone |
| A peer of three that spoils one block in forty | Named and dropped, and only it; twelve pieces at most fetched again |
| One seed with four turns, twelve peers that cannot help each other | The uplink never idle: the last is done at 96 s of the 96 it takes |

A piece that hashes wrong and came from several peers names nobody. It is fetched again
from peers that had no part in it, and when it comes right, the blocks that differ from what
they were say who sent the wrong ones: nobody is dropped on suspicion. If none of those can
give it, one that had a part fetches it alone, and what anybody else sent of it is let go, so
that a peer cannot lie, go quiet, and be found beside another again. Only a block that was
asked of a peer is taken from it: one that nobody asked for would let a single peer spoil any
piece it liked. And a turn to be uploaded to is for a peer that wants something: saying it
wants nothing gives the turn back at once, so there are never more turns than were set.
`torrent`'s own tests are conversations written out, and one that says anything to it in any order
(`TORRENT_ROUNDS=20000 cargo test -p torrent-core --release --lib whatever_is_said`).

## What comes next, in order

1. ~~A torrent that downloads, in simulation.~~ Here: `torrent` and `sim`. Left for when
   there is something to drive them: the hashes of the blocks of a piece asked of peers
   (those of pieces are asked for, `layers`, and given to those that ask,
   `Torrent::give_hashes`), and what `suggest` says acted on.
2. ~~The same torrent on a real network.~~ Here: `torrent-drive` (`crates/drive`), which
   has the sockets, the disk and the clock: TCP, HTTP and UDP trackers, pieces hashed in
   memory and written in one go, and a journal of what was written so that a torrent taken
   up again is checked not at all. `bst own FILE.torrent` downloads and seeds with it. Its
   README says what it does not do yet.
3. **Everything librqbit did for us.** Here: trackers over HTTPS, magnet links
   (`metadata`), peer exchange (`exchange`), the DHT (`dht`), encryption (`mse`), local
   discovery (`lsd`), web seeds (`webseed`), port forwarding (`portmap`), uTP
   (`utp`), holepunching (`punch`), speed limits (`limit`), streams (`stream`), choosing files (`choice`), making torrents (`make`), reading the files again when asked and saying what that came to, moving them and giving that up, taking a torrent away with its files, trackers and web seeds given and taken away while a torrent runs, how it stands with each peer, a proxy everything is gone to through (`socks`), trackers on this machine or a network of somebody's own asked only where that is said, of their tiers what is said to be asked, where we are seen from outside, with a peer that is ourselves not gone to (`own`), a port for peers over IPv6, peers held back while the disk is behind, one that has everything going to those it hears of, no more peers at one address than may be, peers a link names by a name looked up, one that would not hide not asked to again for a day, when each tracker is asked next,
a tracker told `paused` by one that has all it wants and not all there is, one that
said what a torrent is kept as its peer, pieces hashed on threads of their own, and the
end of a file that is read while it comes fetched with its beginning, how a tracker
did not answer told one way from another, a node of the DHT going by a number made
from the address it is seen at, a tracker told when more is wanted after all, one tracker asked by hand by its name, and the
pieces of a torrent that is made hashed on threads of their own, and a torrent of the
second version only fetched and given from its file, with what its pieces are to
hash to given to peers that ask, the hashes of blocks with it, which say which block of a wrong piece is the wrong one, and asked of them for one known by a link
(`layers`).
4. **The engine changes over.** Done: `torrent-engine` runs on this crate, its
   list of torrents kept by itself (`session.rs`), and the files of torrents read by
   players through it (`stream.rs`). At its first start where librqbit ran it takes
   that one's torrents into its list (`takeover.rs`, from `session.json`, `.torrent`,
   `.bitv`): each as it was left, its files read once before they are believed, one
   torrent's at a time, and given the names this engine keeps them by where that one
   kept them by others. librqbit is in the tree no more, nor the copies of it that
   were in `vendor/`.
5. **What no other engine does** (below). Here so far, of what the engine did not have
   already: a disk that went away is a state (`session.rs` in `crates/engine`). A
   torrent that had something, and has nothing where its files are kept (its folder
   gone, or left with nothing in it where a disk was; or its file, of a torrent of
   one) is away, not broken, and not stopped for it: it keeps what it had, nothing of
   it is read as nothing or fetched anew to wherever a folder of that name can be
   made, and when its files are there again it is as it was by itself. The driver
   asks the same of each of its files at the moment its disk is opened (`Add::had`),
   which may be long after it was added, if it waits its turn to be read. And why
   nothing is coming to a torrent, when nothing is, is said in its row (`holdup` in
   `model.rs`): the apps say it where a speed of nothing would be, and say of a disk
   that is away that it is not connected, in the person's language.

   Everything goes by one network, where one is named (`network` in the settings,
   `Config::only_by` in the driver; `net.rs`): every socket of the driver is made by
   one rule and held to that network as its system holds one (by the device's name on
   Linux and Android, by its number on Apple's systems, by an address of it on
   Windows), the engine's own asking of the web with them. While the network is away
   no socket is made, no name is asked after and nothing is asked of the web; the
   sockets peers come to are let go, and made anew at the same port when it is back.
   The wire this machine is on is told nothing under the rule (no local discovery).
   What is not held to the network yet: a name is asked after by the system, of
   whoever it asks, which with a tunnel up is whoever the tunnel had it ask.

   What is here already is not fetched (`Config::here_already` in the driver;
   `disk.rs`): a torrent that has nothing yet, when its disk is first opened (added by
   its file, or by a link when a peer has said what it is), asks the other torrents of
   the client which files they have whole that are as long as its own. One that is the
   same bytes by the torrent's own hashes, of the first and the last piece that is all
   in the file, is put where the torrent's file goes: as another name for the same
   bytes where the disk can do that (APFS, Btrfs, XFS), which takes no time and no
   room, and written anew where it cannot. The files are then read against the hashes
   as files found there are, so nothing is taken on the word of two pieces; what is
   right is here, the rest is fetched, and the file is the torrent's own from then.
   That they are to be read is written down beside the journal before the first is
   put there, and until they have been: a run that ends in between reads them.
   Not yet: files that are no torrent's, lying somewhere on the disk.

   Files that are not where they are kept are looked for before they are taken for
   gone (`found_again` in the driver, `Session::put_there` and `come_back` in the
   engine): of a torrent that had them, each one with pieces written down that is
   not there by its name. A file given another name, or put in another folder under
   the one the torrent's files are in, is known by how long it is and by the
   torrent's own hashes of the first and last piece of it that are here; and where not one of them is
   there, the folders beside it are looked at for the torrent's folder by another
   name. A file that did not all come is as long as what came of it, and is looked
   for by that. What is found is gone by to be read, and no more (`<hash>.found`):
   it is the torrent's from when it has been read and every piece that was written
   down of it is in it, those it has with the files beside it too where they are
   there to say, and is then gone by from then on (`<hash>.names`, and the
   folder in the list). Until then nothing is written to it, and nothing of it is
   taken away with the torrent. A file that is like the torrent's at both ends and
   is not it is left as it is, and a folder with one such is not the torrent's:
   the torrent is kept where it was, and what was found is not found again
   (`<hash>.not`); for as long as it is kept in such a folder, across runs too,
   nothing is opened there or taken away. The torrent goes on, with nothing fetched again.
   A torrent that stands still for its files is looked for so now and then, and one
   whose files are asked to be read is looked for first. No file that is another
   torrent's own is taken, whatever name its folder is come to by; no name that
   leads to a folder somewhere else is gone through; and nothing is looked at outside the
   folder the files were in and the one it is in. Not yet: a file with no piece to
   itself; files taken somewhere else altogether, which the system could say by the
   number it knows a file by; and the reading is of all of it, where the file being
   the very one it was would do.

   A phone's system stops what it will when it will, and has it all started again:
   so a stop and a start are quick. A torrent that stops makes what was written safe
   first, and tells its trackers meanwhile; they are waited for after. One that has
   no time says how long it has (`Engine::shutdown_soon`, `Client::hurry`): from
   then nothing of the network is waited for past that, by any torrent that stops
   or is stopping already, nor is the router; they are told all the same, and
   a tracker left hearing it is silent if the torrent is here again and asks it
   first. The
   torrents of a session are stopped all at once, where they were stopped one
   after another, each for as long as its trackers took. And a journal that says just what is here is taken up as it was
   left when a torrent's disk is opened (`Journal::as_left`), where it was written
   anew and made safe each time, which was most of what a start cost: three hundred
   torrents start in a twentieth of a second where they took near two (the measure
   is a test that is not run with the others, `a_stop_and_a_start_of_many_torrents_are_timed`).
   And what can wait is done together, where that is asked for (`Engine::spare`,
   `Client::spare`): a radio is awake for some seconds after anything is sent, and
   it is those seconds that cost, so that a hundred small things each said when it
   happens to be due keep it awake all day, and the same hundred said in one breath
   wake it once. There is one beat for everything, counted from when the client
   began, so that nothing has to agree with anything else on when it is. On it: a
   torrent that fetches no more asks its trackers again and is looked for in the
   DHT again, never sooner than it was to be; the node of the DHT asks who is still
   there and who else there is, for a while from each beat, and rests between
   them (`Dht::rest`); the router is asked again for what it gave, on the beat
   before, since that is not to run out. A torrent that is still fetching waits for
   nothing, by what it has and wants now and not by what a tracker was last told of
   it; one that fetches again is asked for when it was to be. What a tracker is
   told when a torrent starts, is whole or stops is told then. And what can wait
   cannot wait for ever: those told in the DHT that we have a torrent are told
   again before they forget it, on the beat before if the next is too far off. Not on it yet: what is said to peers there is nothing to say to
   (`keep_alive`) and of one another, and the neighbours being told what is here;
   and what others say is theirs to say when they will, which for a node of the
   DHT that answers is all day (`DhtConfig::read_only`).
   And the folder a person chose is written to from the first piece, where it is
   one this process may not open by its path (`Storage`, `mount`): the app opens
   the files there, as the system lets it, and the folder is known here by a name
   of the app's own, under which there is nothing. A torrent kept in a folder under
   that name has each of its files opened, measured and taken away by the app, and
   is written, read through, given to peers and watched there as any is; what is
   kept of it besides its files is kept where that always is, and for as long as
   it is kept there no other storage is known by the name. Nothing is fetched
   somewhere else and copied out when it is whole, which is twice the room and
   twice the writing. The files it is given are to be read and written at any place
   in them, as those on the phone's own storage and its card are. What is done by
   names alone is not done there, and says so: files are not taken to or from such
   a folder, nor looked for under other names, nor put there from another
   torrent's. Not yet: the app that opens them, of which there is none here.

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
