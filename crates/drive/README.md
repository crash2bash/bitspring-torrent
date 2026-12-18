# torrent-drive

What drives `torrent-core`: the sockets, the files and the clock that it has none of. The
core is told what happened and says what to do; this crate makes things happen and does
what it is told. The engine the apps run on (`crates/engine`) is on it, as `bst own` is.

## What is here

| Module | What it is |
|---|---|
| `client` | The port peers come to and the torrents behind it. Each torrent is one task that owns its `Torrent` and is the only one to touch it; everything reaches it as an event, and it never waits on a socket or on the disk. One added by a magnet link is asked of peers first, and what it is, is kept beside its journal |
| `peer` | A peer over TCP or uTP, whichever gets there: the handshake, a task that reads whole messages off the connection and one that writes ours. A message is read only as far as knowing that one of its kind may be that long |
| `utp` | uTP over the UDP socket at the port peers come to, which the node of the DHT speaks by too: one task that has the socket and every connection over it (the core's `utp`), and streams that are read and written like any other |
| `disk` | A thread that writes pieces and reads blocks back for peers, in the order asked; a few threads, every torrent's, that hash them; and the journal |
| `limit` | How fast, at the most, for the client and for each torrent: the waiting that the core's `limit` says how long is, by every connection that a block comes or goes by |
| `make` | A torrent made of a file or a folder on the disk (`make`, `Making`): the folder gone through and the files read, for the core's `make` to hash |
| `stream` | A file of a torrent read while the torrent comes (`FileStream`: `AsyncRead` and `AsyncSeek`): what is here is read by the torrent's disk thread, what is not is waited for and fetched first |
| `announce` | Trackers over HTTP, HTTPS and UDP, a task for each tier: its trackers asked in turn until one answers, none sooner than it said; and a torrent's tiers together, given, taken away and asked by hand while it runs |
| `dht` | The client's node of the DHT: the UDP socket at the port peers come to, and one task that owns the core's `Dht`. It hands the peers it finds to the torrents they are of, and keeps the nodes it knows in a file between runs |

**A piece is never read back to be checked.** Its blocks stay in memory, each in the
message it came in, are hashed there when the last has come, and are written in one go if
the piece is right. It is hashed on one of a few threads that do nothing else, half as
many as the machine runs at once and four at the most, which are every torrent's: the
disk's thread writes meanwhile, and several pieces are hashed at once. A torrent's files
read against its hashes (`Start::Check`) are read by one thread, in the order they are
in, and hashed by those same few, however many torrents are read so at once: no more
than 64 MiB of them, or a piece, is in memory at once. They are begun when there is
first a piece to hash, and one that only gives has none. A reading that is called off
is over within a piece read and a twentieth of a second, whatever those that hash have
before them.

**What was written is written down.** The journal is a file beside the torrent that is only
added to: a piece goes in it once its bytes are safely in the files (`fsync`, then the
journal, about once a second). A torrent taken up again believes it and reads nothing.
What it cannot be believed about is looked at: an entry carries a check of itself, since a
crash can leave a file longer than what was written to it; and a file that is gone or
shorter than the journal has it loses the pieces past its end, and only those.

**Or all a file will be long is set aside for it, where that is asked for.** With
`Config::preallocate` a file is made as long as it will be when the first of it is
written, and its disk is asked to keep the room: in one place if there is one
(`fallocate`, `F_PREALLOCATE`), so that on a disk that turns the file is not in as many
places as its pieces came in, and a disk with no room for all of it says so at once
and not at the last piece. A disk that cannot set room aside has the file made as long
all the same. On Windows such a file is not asked to be kept thin, which is the
setting aside there; and so what is said below of zeros holds for it, as whoever asks
for this is told. A file that is there already is left as it is.

**A file that is not all here yet goes by a name that says so, where that is asked
for.** With `Config::mark_unfinished` such a file is `film.mkv.!bst` (`UNFINISHED`)
until the last of it is written, and `film.mkv` from then: whoever looks in the
folder sees which files are whole, and nothing that goes by names takes half a film
for the film. It is one of the names a file may go by, written down with those of
files that were found by other names, so what takes the torrent's files away, takes
them to another folder or looks whether they are there finds them by it, and
`named` tells whoever shows them. When the disk is opened every file that is not all
here is to go by the name, and those that are there are given it; one is given its
own when the pieces that made it whole are written down in the journal, and not
before, so a file by its own name is one the journal has all of. Nothing that is
there is written over for a name: with something by the name a file is to have, it
stays by the one it has and is tried again, as is a file that somebody else has open
on Windows, which will not be renamed. A run may end between a file being renamed and
that being written down: so one written down as not all here is looked for by its own
name as well, when the disk is opened. Files left by a torrent that was taken away
are found by that name when it is added again and its files are read. Turned off,
files that went by the name are given their own the next time the torrent is opened.
Not in a folder that is not reached by name, where no file is given another name;
nor of a file whose name would then be too long for a disk to keep (255 bytes), or
that the torrent itself names so.

**What is not written of a file takes no room, on Windows as anywhere.** A torrent's
file is written wherever a piece of it belongs, its end as likely first as its
beginning, and first of all for a film that is watched while it comes. A disk of
Windows keeps a file whole unless it is asked otherwise: written at its end, the file
is filled with zeros up to there before the write comes back, which for many gigabytes
is minutes with nothing else done and all the room the file will ever take, taken. So
each file is asked to be kept as files are elsewhere before the first that is written
to it (`windows.rs`), and one written anew on another disk likewise; a file that is
only read is left as whoever has it left it. There too a disk says how much room it
has before files are taken to it, a file is given another name on a disk that has no
second names (FAT) and not written anew for it, what is empty of a file is neither
read nor written when it is, and a journal is known again for the file it was, so
that a torrent taken up again writes nothing to begin.

**What a peer may do to us is bounded.** A message is refused by its length and kind
before any of it is waited for, a peer that does not read what is written to it is
dropped, no more than 64 strangers at a time may be saying who they are, and where a
peer that sent wrong bytes came from is not connected to again.

**Whoever has the client says who is kept out.** `Config::kept_out` and
`Client::keep_out` take ranges of addresses (the core's `kept_out`, which reads the
lists of them people keep, as PeerGuardian and eMule wrote them, and what is named by
hand): nobody is gone to at such an address, whoever told of it and by whichever way,
through a hole in a router included; one that comes from there is let go before it has
said who it is; and when those kept out are others than they were, each torrent parts
within a second from the peers it has there, holding nothing against them for it, so
that one let in again is gone to as one never met. It is peers that are kept out: a
tracker or a web server a torrent names is asked wherever it is, and the node of the
DHT speaks with whoever speaks to it.

**The peers of all the torrents together may have a most.** `Config::most_peers_in_all`
is for the router, which keeps count of every connection through it whichever
torrent's it is. With every place taken nobody new is gone to and one that comes is
let go; a torrent that then finds no place for one more is made room for by one that
has more peers than it and one to spare, which parts from the peer of its own that
nothing comes from and nothing goes to, a peer a second: the places are evened out
between the torrents that want them, and are nobody's for having been there first.

**One that has everything can show it a piece at a time.** With `Add::super_seed`
(BEP 16) a torrent all of which is here when it starts does not tell its peers so: each
is told it has nothing, and is shown a piece or two that the fewest peers have and
the fewest are being shown, and another when it says that one of those has come. It
is given what it was shown and nothing else. So what goes up goes to the pieces the
others have not, and all of it is out among them having been given little more than
once: for whoever gives something first, on a line that is slow. When that is said
to be over (`Handle::set_super_seed`), the peers are told of all the rest at once.

**The client need not say what it is.** With `Config::nameless` its name among peers
is letters and digits that are nobody's mark, peers are not told what it is called
when the two greet each other, and a tracker or a web server asked over HTTP is not
told what asks it. It is what the client says of itself that is kept back: who
watches what a client does may know it by that, and a tracker that lets in only the
clients it knows by name will not let this one in.

**Who a tracker over HTTPS is, is the system's to say.** Its certificate is checked by
the store of authorities and the rules of the system we run on, as a browser on it would,
and not by a list carried along. A tracker asked in secret that sends us on to plain HTTP
is not followed: what was asked has a passkey in it. On Android the app has to hand the
check its way into the system first (`rustls_platform_verifier::android`); until it has,
such a tracker is one that does not answer, and the others are asked as ever.

**A peer's word for where peers are is the cheapest there is.** Peers heard of from peers
(BEP 11) wait in a list of their own, a thousand at most, and are gone to when a tracker's
and the user's have been; one peer is heard twice a minute at most. A torrent marked
private tells nobody of its peers and gives nobody its description.

**There is a DHT over IPv6, and a node of it beside the one over IPv4.** The two are
two networks that know nothing of one another (BEP 32): where peers come to the client
over IPv6 there is a socket over UDP at that port, and a second node at it, in the
task the first is in (`dht.rs`). Each hears what comes over its own kind of address,
begins from the routers at such addresses, knows nodes at such addresses and tells of
them under a name of their own (`nodes6`). A torrent is looked for in both, what both
find is the torrent's, and how many were asked and told is said of both together.
Those known are kept in the one file between runs, each kind under its name. One
node to an address is, over IPv6, one to a network of somebody's (its first
sixty-four bits). A machine with no way out over IPv6 has a node there that knows
nobody and asks nobody, and costs nothing.

**The DHT is one more way to hear of peers, and off unless asked for.** `Config::dht`
is `None` until whoever makes the client says where to begin from (`ROUTERS` are the nodes
most begin from); `bst own` does, and `--no-dht` does not. A torrent is searched for when
it starts, every quarter of an hour after, every two minutes while it has nobody, and
sooner than that until some node has said it heard that we have it. That we have it is
said only of a torrent whose description is here: while only its hash is known it is
looked for and nothing is said, since it may yet turn out to be private. What the DHT
finds waits with what peers say, behind what trackers and the user gave. Peers that have
a node are told where ours is, unless ours only asks, and theirs is asked whether it is
there. A torrent marked private is neither looked for nor said to be had, and what a node
says of who has it is not heard, asked for or not; one that turns out private when its
description comes forgets what strangers said of it, calls off those it was going to on
their word, and does not go back to those it went to so, unless a tracker or the user
has told of them since. A torrent that is stopped is no longer looked for or spoken of.
The number the node goes by (`Client::dht_id`) is one kept from another time, or made by
chance; when we are known to be seen at an address of the internet over IPv4, and the
number is not one that address may go by (BEP 42), the node goes by one that is from
then on, knowing whom it knew as far as there is room by the new number, and looks for
who is near that, when there is room to look. Known by more than a stranger's word: the
router's, or a connection that came back to us, or a tracker and two peers saying the
same; not a tracker alone, a torrent bringing what trackers it likes, nor peers alone.
With a proxy set it is the proxy that trackers and peers see, and the node speaks from
here: their word is not taken at all then, the router's being as good as ever. The node
is told the address every two seconds, which is nothing to one that goes by a number of
it already, and changes its number no sooner than ten minutes after the first time,
twice as long after each time as after the one before, and a day at the most: whoever
is the tracker and the peers both can give us a number, and so seldom that it is no use.

**What goes between peers is hidden where the peer will have it so.** `Config::encryption`
is `Preferred` unless said otherwise: a peer we go to is asked to hide first
(`torrent_core::mse`), our handshake going with the exchange so that nothing in the open
says what this is, and gone to again in the open if it will not; one that was asked
and would not is gone to in the open first for a day after, by any torrent, and is
not kept waiting, each time, for as long as a peer that says nothing is given. It is
the order of the two that changes and no more: one that in the open is nobody is
asked to hide after all, having come to want nothing else, or being somebody else
by now; and one that went through the asking and chose the open is asked as ever. A peer
that comes is taken either way, told apart by its first twenty bytes. `Required` has nothing in the
open, `Off` nothing hidden. One that comes hidden names its torrent by a hash of its
hash, and must greet for the torrent the key was agreed for. `Stats::hidden` is how many
of a torrent's peers it is so with; `bst own --encryption off|preferred|required`.

**Those on the same network find one another.** With `Config::lsd`, a client tells the
network this machine is on which torrents it has (`torrent_core::lsd`), over a socket at
the port every client there listens at, shared with whoever else on this machine has it.
One that says it has a torrent of ours is gone to before anybody else, and gone to though
all of the torrent is here: having everything, we could not otherwise know that somebody
a wire away wants it. A torrent known only by its hash is listened for and not spoken
of until it is known not to be private; a private one is neither. The socket that
listens is at the address everybody is spoken to at, where the system lets one be, so
that what is sent to this machine alone does not come to it; and a client whose peers
come to it at one address speaks to that address's network and no other. Where the socket
cannot be had there is no local discovery (`Client::local_discovery`) and everything else
goes on; `bst own` has it unless `--no-lsd`.

**A web server that has the files is one more peer.** The web seeds a torrent's file or
link names (`Add::web_seeds`, BEP 19) are each made to look to the torrent like a peer
that has everything, gives to whoever asks and wants nothing: which blocks to ask it
for, how many at once, what to do when it is slow and what to make of a piece of its
that has not the hash it should are then the torrent's already, as for any peer. Blocks
asked for one after another are asked of the server as one run of bytes, over a
connection kept from one asking to the next; a file that has moved is followed, three
times and not from `https` to `http`; what a server says before its answer is passed
over; padding between files is not asked for. A server is gone to only where a torrent
may send us (`torrent_core::webseed::somewhere_to_ask`), by the address that was looked
at: one on a network of somebody's own only with `Config::nearby_web_seeds`
(`--nearby-web-seeds`). Where everything between peers and us is to be hidden
(`Encryption::Required`), only a server asked over `https` is asked: what is asked of
one says which torrent this is. One that gave what was not the torrent's is not asked
again, though it was found out after it had gone, which goes for a peer as well; one
that gave nothing the torrent kept is left alone for half a minute, and twice as long
each time after.
Four are asked at once, of sixteen at most; `Stats::web_seeds`.

**The router is asked to let peers in.** A machine behind a router goes to peers, and
none can come to it unless the router sends on what comes to a port of its own. With
`Config::forward` the router is asked for the port peers come to, and for the same
port over UDP where there is a node of the DHT or uTP is spoken (a router that will
not give that one still lets peers in over TCP): by NAT-PMP at the first address of the
network this machine is on, which is where a router usually is; and where nothing
answers there, by UPnP, searching the network for a gateway, fetching what it says of
itself and writing to it (`torrent_core::portmap` says which answers are believed). No
other port than the one asked for will do, since that one is what trackers and peers
are told of: another is given back. A client whose peers come to one address of this
machine asks for that address, and none where the two are not one network. The router
is asked again when half the time it gave has gone, a gateway that gives ports only
for ever being asked so, and whatever in a gateway lets ports through being tried in
turn; one that would not is asked again in ten minutes. `Client::close` tells it we
are done: every port that was asked for and may be ours, whenever it was asked for,
each at once. A port a gateway said was not to be had is not ours, and a gateway is
asked whom it sends a port on to before it is told to stop: it is told which port,
and not whose, and the port may be another machine's. A client that listens over
IPv6 asks no router, which would send on over IPv4 what nothing of ours might hear.
`Client::forwarded` is whether peers are let in, how, and the address the router says
the world knows it by. `bst own` asks unless `--no-port-forwarding`.

**A peer is reached over TCP, and over uTP where TCP does not get there.**
`Config::transport` says how peers are gone to: `Both` (as it is unless said otherwise),
`Tcp` or `Utp`. With both, TCP is tried, and uTP beside it if TCP has not got there in
three tenths of a second, or at once if it is refused; whichever gets there is the
connection, and what is said over it is the same, hidden or not. One behind a router
that lets nothing in may be reached so all the same, where the router lets back in what
answers something sent out; and uTP gives way to everything else on the line, which
TCP does not. One that comes over uTP is answered with a packet no longer than its
own, and is a peer that came only once it shows the answer reached it: of those that
have not there are at most 256, and the one that has waited longest gives way to the
next. What shows it is a number of sixteen bits, which is all uTP has, and one who
cannot see the answer can guess: so one that is waited for says a wrong number three
times and no more, and from one address eight that have not shown it are begun in
ten seconds and no more, at which the number is guessed for an address once in some
hours and not once in a second. (One who says they are at another's address can by
this keep that other from coming over uTP while they go on; it comes over TCP, and
is gone to, all the same.) A packet that is for no connection is answered so that whoever sent it stops,
fifty times a second at the most. A connection let go of is kept ten seconds at the
most for what was written to it to get there, and then the other end is told there
is none. uTP is at the same port as peers come to over TCP, over UDP: the router is
asked to let that through too. Where that socket cannot be had and nothing needs it,
neither a node of the DHT nor a client that goes by uTP alone, there is no uTP and the
client is none the worse (`Client::utp`). A socket of the newer kind of address that
takes the older kind too goes to both. A client that is let go of and not closed
leaves the connections of its torrents as they are, over uTP as over TCP.

**Peers come over IPv6 as they do over IPv4, at the same port.** A tracker asked
over IPv6 tells of us at the address it was asked from and the port we say, which is
one port: so over IPv6 peers come to that port too, over TCP and, where uTP is
spoken, over UDP (`Config::listen6`: any address of this machine, unless one is
said or none). The sockets for it are of IPv6 alone, whatever the system would have
them hear besides, so that what comes over IPv4 is as it was, and the node of the
DHT with it; and a peer at an address of IPv6 is gone to over uTP by the one of
them, which a socket of IPv4 does not get to. One that comes or is gone to over
IPv6 is not told there is a node of the DHT here, nor its port, the node being
spoken with over IPv4 alone. It is all of it or none: where one of
the two cannot be had, or this machine has no IPv6, there is none and the client
is none the worse (`Client::ipv6`). One who has peers come at one address over
IPv4 has them come at that and no other: for such a one there is a port over IPv6
only at an address that is said. `bst own` has it unless `--no-ipv6`.

**One behind a router that lets nothing in is reached with the help of a peer that
knows both.** Where peers are told of one another and uTP is spoken, a peer that could
not be reached is asked for of the peer that told of it; when that one says to go,
the client goes at once, over uTP and nothing else, as the other is going to it: each
gets through the other's router as the answer to what the other sent
(`torrent_core::punch` says whose word is taken for what). It waits no turn among the
peers being gone to, a hole being there for a moment, and there are eight such at once
and no more, and none to the one place twice in a minute, however many peers say to
go there and of however many torrents. It goes so whether or not it is going there in the common way as well,
which may be waiting on TCP with nothing going over UDP: whichever gets there is
kept, and the other let go. One that was not reached before anybody that could
help had told of it is asked for when somebody does; one that was there, and was
not a peer that would have us, is not asked for at all. The same is done for others: two peers of ours that both know how are
told to go to one another when one asks. Where the two then each have a connection to
the other, one is kept, as below.

**One that has everything goes to those it hears of.** A torrent with nothing left
to fetch asks its trackers who is there as well, for half as many as one that fetches
does, and goes to those they, the DHT, a peer or the user tell of: one of them may
want what is here and be unable to come for it, behind a router that lets nobody in;
and one that cannot be reached is asked for of a peer that knows both, as above. It
goes while half its places for peers are empty (`Config::most_peers`), the rest being
for those that come, who are known to want something; those on its own network that
said they have the torrent are gone to whatever. Whoever turns out to want nothing
either is parted from, whichever of the two says so first, and is not gone back to
for an hour, whoever tells of it again and however long it had waited its turn to be
gone to, unless more of the torrent is wanted by then. It is told first what was
still to be said to it, within a few seconds: that the last piece is here, without
which it would take us for one that left with something still to fetch, and come
back for nothing. One a peer says has everything is not gone to at all by one that wants nothing:
that is a stranger's word, and all it costs to be lied to is that we wait for that
one to come to us.

**One that said what a torrent is, is its peer from then.** Those met while a link's
torrent is asked of them were greeted by one that could not tell what they said they
have. What each says meanwhile is kept, all but what is of the description and up to
128 KiB and a thousand messages of it, and when the torrent's disk is open they are
its peers and hear it: what they have, whether we may ask them, what they go by.
They are greeted again with all a torrent goes by, and are not told twice that we
have nothing, the first thing said being said once. Nobody is let go to be gone to
again, which takes as long as meeting does and a place with one that may have none
left by then. Where there is something of the torrent here already, or its files are
to be read first, or it is its tracker's affair alone, they are let go and gone back
to, as is one that said more than is kept. One that goes while the disk is being
opened is gone back to as well, first of all: it may be the only one there is. One
that asks for the description meanwhile is answered when the torrent is here, four
times at the most. One from where a lie came, of what the torrent is, is not kept.

**A peer a link names by a name is looked up and gone to.** A magnet link may say
where peers are (`x.pe`), by a number or by a name. Those by a number are gone to as
they are; those by a name (`Add::named_peers`) are looked up when the torrent is
added, each by itself and for ten seconds at the most, and the first four addresses
of each of the first eight names are gone to as peers the link gave. Not where a
proxy is to look names up (`socks5h://`): whoever answers for the name would learn
from here that it was asked for, and such a peer is not gone to at all.

**No more peers of a torrent are at one address than may be.**
`Config::peers_from_one_address` is how many: four, unless it is said otherwise,
whatever their ports and whichever way they came or were gone to. Several people may
be behind one address, and all of them are welcome; but one who is there alone is
not to have every place there is by coming often enough. Over IPv6 it is a network
of somebody's that is counted, by its first sixty-four bits, an address in it being
there for the asking. One too many that comes is let go without a word; one too many
that is heard of waits, behind the others and keeping none of them waiting, until
there is room where it is, those being gone to there counted too, and through a
hole in a router as any other way; and no more wait so for one place than may be
there at all, the rest being forgotten, so that whoever names a thousand at one
address has not every place among those waiting either. And of those that have come and are still saying who they are, for whatever
torrent, eight at once are from one place and no more: one that comes and says
nothing, as often as it likes, keeps out that many of the sixty-four and not all.

**A file is read while it comes.** `Handle::stream` gives a file of the torrent as
something to read and to go about in (`FileStream`), for whatever plays it: the
engine's own address for players, or anything else. What it asks for and is here is
read from the disk, by the thread that writes it, a quarter of a megabyte at a time
at the most; what is not here is waited for, and the torrent is told where every
reader is, so that those pieces come before any others (the core's `stream`). The
last two megabytes of the file it reads come with them, after the two pieces a reader
is at and before the rest of the eight megabytes on from it: it is there, as often as
at the beginning, that a film says where everything in it is, and what plays it goes
there before it plays anything, and it comes so where the eight megabytes reach it
too. No more than eight pieces of it, however short a piece is, and those among the
sixty-four a reader may wait for, not on top of them. It is
told again when a reader has read on or gone elsewhere, and every second: a reader
that is dropped says nothing, and is seen to be gone. The torrent stopped, or its
disk failed, reading fails and does not wait.

**One file means one file.** `Add::files` says which files are wanted (`Wanted`: all
of them, some by number as the `so` of a magnet link has it, or each as much as is
said), and `Handle::set_files` says it again at any time; `Handle::files` says how
much of each is here, `Handle::have` which pieces are, of every one of them, and
`Handle::info` what the torrent is. A number the torrent
has no file for chooses nothing, and if none of them does nothing is wanted: what
was said is not taken for something else. The filler after a file goes with the
file. A file that is not
wanted is not fetched, not written to, and not made. The piece that ends a wanted
file begins the next one, and what it has of a file that is not wanted is kept beside
the journal (`<hash>.parts`, a small file for each such part, made safe before the
piece is written down as here): it is read from there when the piece is checked,
given to a peer or read by a stream, and put in the file when the file is wanted
after all: `set_files` returns when that is done, and not before. What is here of a
file that is wanted no more stays where it is. With all it wants here, a torrent
parts from those it has nothing to ask of; when more is wanted they are gone back
to, at once. One that reads a file and waits for what will not come now is told so. `Stats`
says how much is wanted and how much of that is left, and it is finished when none
is; a tracker is told what is left of all of it, and that it is complete only when
all of it is here: one that has some of the files is no seed. `Handle::set_order`
says whether pieces come rarest first or from the first to the last.

**A torrent of many files is kept in a folder of its name, or straight in the folder
given.** `Add::folder` says which (`Folder`): in a folder of the torrent's name inside
the one given, as a torrent means it, so that many torrents share one folder and none
is among another's files; or straight in the folder given, for whoever gives each
torrent a folder of its own by whatever name, or has its files so from a client that
kept them so. Its files are found there when they are read, taken with it when it is
moved, straight into the folder they are taken to, and taken away with it; the
folder itself, which was given and not made, is never taken away. A torrent that is
one file has that file in the folder given either way; one that is a folder with one
file in it is a folder. The journal does not know where the files it speaks of are:
a torrent added again in another folder, or the other way in the same one, is added
with `Start::Check`. And one that has pieces written down, and not one of its files
where they are kept, is not added by its journal at all: they are somewhere else, as
on a disk that is not there now, or were taken away, and what was written down is not
written over with nothing for it, nor anything made where they were. Whoever has the
torrent is told, to put them back or have what is there read.

**A torrent can be here and have to do with nobody.** Added so (`Add::quiet`), no
tracker is asked or told of it, nobody of the DHT or near, and no web server; no peer
is gone to, and one that comes is not answered, nor told that the torrent is here. All
else is as of any torrent: how it stands and how each of its files does is said, its
files are read again, taken to another folder, chosen among and read from, as much of
them as is here: whoever reads on is told that no more comes, and does not wait. It is what a client's stopped torrent is,
that is looked at still; to go on it is stopped and added without this, by its
journal, which is at once. Its trackers are not its own meanwhile: none are listed,
and nothing is done with them but to say so.

**A torrent that stands still costs no thread and no open file.** The work of a
torrent's disk is done by a thread of its own for as long as there is any: asked
nothing for five seconds it rests, with what it wrote safe and written down, its
files closed and its journal with them, and has a thread again when it is asked
something. One that is added and asked nothing has none from the first. The journal
is opened again where it was left only if what is opened is the file that was left,
that very one and as long, and no link is gone through to it: whatever else is in
its place is not added to, and the torrent says so and stands still. Where a file
cannot be known again for the one it was, which is anywhere but on a Unix, the
journal stays open. A file of the torrent that was written to and has been taken
away meanwhile is not made anew, to be as long as the next piece makes it with all
that was in it before taken for being there: the torrent says it is gone, and
stands still until its files are read. So it does where no thread is to be had for
its disk. A list of a thousand torrents, most of them stopped or whole and
asked for by nobody, is the threads and the open files of those that are busy.

**The files are read again when that is asked.** `Handle::recheck` reads all of a
torrent's files and takes nothing on trust of what is here: for when something else
has had its hands on them. Until it is done nobody is connected, there being nothing
known to be here to give and nowhere that what came would be known to belong; those
that were here are gone back to after, and what was found not to be here is fetched
of them. `Stats::checking` says how far the reading has come, as it does when a
torrent is added to be read (`Start::Check`) by its link, and `Handle::checked`
waits for it. What the torrent had fetched and given, it has fetched and given
still; a tracker is not told a second time that it is complete; and what the disk
it had before says after is not heard, so that a piece it found right, and that was
not written, is not taken to be here. A torrent that is stopped while its files are
read does not wait for the reading, which is given up with nothing written down of
it: it stands as it stood before. What a reading came to is said from then on
(`Stats::check`, a `Check`), of one that was asked for and of one a torrent was
begun with: how long it took, how many bytes were held against the hashes, how many pieces are here and whole, how many were
written down as here and are not (spoiled, or gone with their file), which files
those are in and how many bytes of each, and how many are here that were not
written down, as a file somebody put there is. A torrent added with
`Start::CheckInBackground` is added at once, and its files are read behind it, with
nobody connected until they have been: for whoever has many to add and somebody
watching, to whom it is said how far each has come. Files that cannot be opened are
then said by the torrent, which stands still, and not by the adding of it.

**The files are taken to another folder, whole or not at all.** `Handle::move_to`
keeps a torrent's files in another folder from now on, and takes those there are
there; the torrent goes on meanwhile, and what comes is written where they are now.
Nothing that is there already is written over or into: with something where any of
its files would be, of those still to be made as well, none is moved. Each file is
first given a second name, where it is to be, which is at once and takes nothing's
place; to another disk it is written anew, under a name nothing has, for whom the
old one was for and nobody else, and made safe, as the names in the new folders are.
Only when all of them are there are they taken away from where they were, so that
until then they are where they were, all of them, and if one will not go, what was
made of the others is unmade and it is said why. On a disk that gives a file no
second name, each is given the new name in place of the old, which the system is
asked to do as one thing with taking nothing's place, and the old back should a
later one fail; should they not all go back, the torrent stops, saying that its
files are in two places. Where the system cannot be asked so (Windows, and macOS on
a disk of another making), the file is written anew there too: looking first and
renaming after is no way to be sure. A file that could not be taken away from where
it was, or that something else has taken the name of meanwhile, is left, though it
is in the new folder as well, and named to whoever asked. Before the first file is
written anew the disk it goes to is asked whether it has room for it and those
after it, as much as they take of the disk they are on, in whole ones of what the
new disk gives itself out in, and with too little none is written (where the system
can be asked that: not on Windows). What is nothing but zeros in a file, for 64 KiB
or more of the 4 KiB at a time it is looked at, wherever that lies, is not written
anew but passed over, and reads as zeros all the same: so a file with half of it
still to come takes no more of the new disk than of the old, where the new one
keeps what is passed over as nothing. Nor is it read, where the old disk keeps it
as nothing and the system says where that is (Linux, Android, macOS), but for what
a reading of 1 MiB that began at something runs on into: so such a file is little
longer in the writing than what is in it. And how far a move has come is said while it goes (`Stats::moved`): the bytes
of the files that are there, of how many. A move that is under way is given up when
that is asked (`Handle::give_up_move`), between one file and the next and between
one reading of a file that is written anew and the next: what was made in the new
folder is unmade, as when a file will not go, and whoever asked for the move is
told that it was given up. Once all of them are there and they are being taken away
from where they were, it is not. The folders left with nothing in them are taken away, but
never the folder the torrent was kept in. The journal stays where it is, which is
not among the files: a folder the journal is under is refused. A torrent of which
only the hash is known has no files to take, and is asked again when it has.

**A torrent is taken away, with its files if that is asked.** `Handle::remove`
stops a torrent as `Handle::stop` does and keeps nothing of it for another time:
the journal, what peers gave of what it is, and what was kept apart of files that
were not wanted. Added again it is one never seen: its files are read to find
what is here if that is asked (`Start::Check`), and are otherwise taken to have
nothing in them. With its files, those the torrent names are taken away where they
are kept now, and the folders left with nothing in them, up to the folder the
torrent was added to and not that. A torrent names its files, and a name is no more
than that: what is under one may have been there before, and be somebody's. So a
file goes only if the torrent has something in it: a piece written down as here,
which was written there or read there and found right, and is not kept apart; one
of nothing goes where nothing is in it. A file by one of its names that it has no
piece of stays, or that is longer than the torrent says its file is, and is said
to be there still. So does what somebody put beside its
files, and the folder it is in with it; a folder where a file would be; and what is
under a folder that is a name for one somewhere else, which is whoever's made it
so, and a name that itself leads somewhere else, which no torrent makes. A file that would not go is named to whoever asked. Where the journals are
kept under the folder its files are in, which is where no torrent is opened, none
of its files is gone by. If its files are being taken to another folder just then,
that is waited for, and they are taken away from where they went: what the disk has
still to say when a torrent stops is heard, which is also how whoever asked for the
move hears what came of it, and not that the torrent was stopped. And a torrent
that is added while another of its hash is being taken away is refused until that
is done, as one that is here already.

What is kept of a torrent that is not running is taken away by `forget`, and its
files with it if that is asked, as of one that runs: for whoever keeps torrents that
are stopped, which are in no client.

**A tracker on this machine or a network of somebody's own is asked only where that
is said.** A torrent names its trackers, and one "at" 127.0.0.1 or 192.168.1.1 is a
stranger's way to what only this machine can reach: so such a one is not asked
unless `Config::local_trackers` (`--local-trackers`) says it may be, over HTTP or
UDP, and it is said of it why (`TrackerState::Failed`;
`torrent_core::tracker::somewhere_to_ask`). The address looked at is the one gone
to, each time a name is looked up, and each time a tracker says it has moved. One
on this machine is asked too where this machine is believed about itself
(`Trust::this_machine`), as a web seed there is. Through a proxy that looks names
up, where a name leads is the proxy's to know: an address written out is looked at
as ever, and a name is refused by its look alone, one that is local by it
(`localhost`, `nas`, `printer.local`) or that the proxy might read as an address
where we do not (`127.1`, `0x7f.0.0.1`); which keeps out what a torrent names in
passing, and nobody who has a name of their own lead there.

**The turns to be uploaded to can be for all the torrents together.** Each torrent
uploads to so many peers at once (`torrent.upload_slots`), which with fifty torrents
is two hundred, each given a trickle. With `Config::upload_slots_in_all` there are so
many turns in all: every second each torrent says how many it has a use for (the
peers that want something of it, and no more than it has by itself), and they are
shared out evenly, what one has no use for going to the others, the same way each
time so that nobody is taken from one torrent to be given to another for nothing
(`shared_out`). The core is told its part as it goes (`Torrent::set_upload_slots`)
and looks at once at who is uploaded to. Where there are fewer turns than torrents
somebody wants something of, as many of them as there are turns have one each, and
which they are moves on by one every minute.

**What goes between us and peers can be marked for a router to sort.** With
`Config::dscp`, what is sent to peers carries that class (DSCP: `net::mark`): over
TCP whichever of the two came to the other, and on the socket uTP and the node of
the DHT go by. A router that is told to can then let it wait behind calls and games,
which a limit set by hand only guesses at. Trackers and web servers are asked
unmarked. The system is asked and no more: Windows takes the asking and marks
nothing without a policy of its own, and over IPv6 it is asked on Linux and macOS.

**A tracker that answered is asked how the swarm stands.** Not every tracker says
with its answer how many have the torrent and how many have not, and none says there
how often it was fetched whole: so after a tracker has answered what it is told of us
it is asked that and nothing else (`announce::scrape`; BEP 48 over HTTP, where its
address says where, and one more thing asked under the number it gave over UDP),
behind the asking itself, which does not wait for it, and no more often than every
quarter of an hour. What it says is kept beside it (`Tracker::scraped`). It is asked
the way it is told of us and no other: through the proxy, or not at all where that
cannot be, and by no name where the client says none.

**Trackers are given and taken away while a torrent runs.** `Handle::add_trackers`
gives a torrent more of them, in tiers: the trackers of a tier are each other's
stand-ins, and each tier given is asked by itself from then on, as those the torrent
came with are. One the torrent has already is not taken twice, and what is no
address of a tracker is refused, with all that was named with it.
`Handle::remove_trackers` takes some away: they are asked no more, the one of them
that knew of us is told we are leaving it, and its tier goes on with the next, which
is told the torrent has started as the first was; a tier with none left is no tier.
`Handle::announce` asks them all now, for more peers when there are too few: each
tier at once if it may be, and otherwise when it may, which is as soon as its
tracker said, or a minute after it was last asked if it said nothing. Asking twice
is asking once. `Handle::announce_to` asks one of them so, by its address, and none
of the others: the tier it is of is asked, which is the tracker itself where it is
the one its tier uses or each is asked by itself. `Stats::trackers` says how it stands with each and which tier it is
in; and when it is asked next (`Tracker::next`): of one that answered, when it said
to ask again; where none of a tier did, of the one that is tried first, when that
is; and sooner than either if it is asked for by hand, which is said then. Of the
others of its tier nothing is said, whether they are asked at all being as that one
answers. Of one that did not answer it is said how, apart from why in words
(`Failure`): where it is could not be found, which of one that is no more is so from
then on, and ten seconds are waited to be told; it was not asked, being where a torrent may send nobody, or not in a way
that is asked from here; there was no getting to it, or it said nothing in time, or
took us in and hung up; what came back is no answer of a tracker, or sent us on
without end; or it understood and said no, in its own
words. One that has all it wants and not all there is says `paused` in place of the
regular word (BEP 21), for a tracker to count it with neither those that have it all
nor those still fetching: when it comes to be so, the first time, and no sooner than
the tracker said it may be asked, if it said; and as its first word, in place of
`started`, where it is so from the first. One that was whole is so too, if its files
are read again and some of a file that is not wanted is found gone. Over UDP, where no
number was written down for it, it is the 4 that those who say it there say. A tracker
that says no to the word is told the regular one in its place, and from then on. It
asks for as few peers as one that is whole. When more is wanted after all, a tracker
that last heard that no more is fetched is told so, with the regular word, as soon as
it may be asked by hand: at once where it was asked a minute ago or longer, which is
how it mostly is, and no sooner than it said. So is having all that is wanted again,
after the first time. What is wanted and wanted no more before it was told is no news to
it: it is asked when it was to be asked before that, and not for this.
A tracker that first hears of the torrent when it is whole is not told that it
completed, then or later: it saw nobody complete. One taken away and given again is
in a tier of its own, and nothing of the tier it was in is said to it any more.

**Where we are seen is known, and a peer that is ourselves is not gone to.** A
machine behind a router does not know the address the world sees it at, and every
tracker that lists us tells us of a peer there. So what is told of it is kept, for
every torrent of the client (`own` in the core): the router's word for its outside
address, a tracker's for where it saw us (`external ip`, BEP 24), what peers say
they see us at (`yourip`, which we tell each peer of itself too), and where a
connection of ours was answered by ourselves. The router and a tracker are taken at
their word; a peer is anybody, and is believed when a second, on another network,
says the same, and one on the internet only of an address of the internet. Not all
of it is believed for the same thing. A torrent is anybody's to write and names its
own trackers: so what a tracker and peers say is for whoever looks at how things
stand, and nobody is passed over on their word, or one torrent's tracker could hide
a peer from every other. A peer is passed over at the port peers come to at the
address the router says is its own, having let that port in and for as long as it
says so; and at the very place a connection of ours came back to us from, whatever
its port, which is how a port a router sends on is found, and that place only:
another port of the address may be another's. One gone to through a hole, over
UDP, which the router may not have let in as it did TCP, is passed over only at
such a place. The side that is
come to by ourselves says who it is before it lets go: hearing nothing, the side
that came would take it for a peer gone and come again. And one that sends our own
name back at us, nobody having come to us as ourselves at that moment, is not gone
to again itself, and that is all. What is not heard again in an hour is forgotten.
`Client::own_addresses` says them, with who says each and whether it is an address
of the internet; `Client::peers_passed_over` how many were passed over; and
`Client::router_hides_its_address` whether the router lets peers in and has not
said where, as one behind another router will not, where nobody outside can come to
us unless that other lets the port in as well.

**Of the tiers of trackers, what is said to be asked is.** As it is unless said
otherwise, every tier is asked, and of each tier one tracker at a time, the others
its stand-ins (BEP 12): `Config::tracker_tiers` (`Tiers`) has every tracker of a
tier asked, each by itself (`--every-tracker`), or only the first tier with a
tracker that answers, the rest kept in reserve (`--one-tier`), as the
specification has it. A tier in reserve asks nobody, and is asked when every tier
before it has nobody answering; when one of those answers again it stands back, and
the tracker that knew of us is told we are leaving it. Each tier is a task of its
own, and none of them is anybody's to order about: what each knows of the others is
on a board they all write on, where the tiers before it stand. `Handle::set_tracker_tier`
puts one of a torrent's trackers in another of its tiers, last, or in a tier of its
own after them: the tier it leaves tells it we are leaving if it was the one asked
there, and only when that is said does the tier it comes to ask it, at once if
nobody there answers; so the last it hears of us is not that we left. A tier that
stood back and whose turn comes again does not ask the tracker that answered it
sooner than that one said it may be asked.

**Web seeds are given and taken away while a torrent runs.** `Handle::add_web_seeds`
gives a torrent more of them, asked from then on as those it came with are, by the
same rules: each once, no more than sixteen at a time, none in the open where
everything is to be hidden, and what no web seed is asked at refused with all that
was named with it. `Handle::remove_web_seeds` takes some away, and what was being
asked of them is asked of somebody else. One that was taken away and is given again
is the one it was: one that gave what was not the torrent's is not asked again for
having been given twice. `Stats::seeds` says how it stands with each: waiting, being
asked, no use so many times in a row, or found to have lied.

**How it stands with each peer is said when it is asked.** `Handle::peers` gives,
of every peer the torrent is connected with: where it is, whether we went to it or
it came, whether that is over uTP and whether hidden; what it calls itself, or
failing that what its id is read as (`-qB46A0-` is qBittorrent 4.6.10), which is
its own word either way and for showing only; and, once it is known what the torrent
is, how fast it gives and takes, how much it has given that was needed and been
given, how many pieces it has, and what each of us wants of the other. Web servers
asked as peers are not among them: `Stats::seeds` has those.

**Trackers may be asked another way than peers are gone to.** `Config::trackers_by`
(`--tracker-proxy`) is as peers, unless it says otherwise: through a proxy of their
own, while peers and web seeds are gone to from here or through another; or from
here, while those are gone to through a proxy. The first is for where trackers
cannot be reached from here and peers can, who are then not slowed by what the
trackers are asked through. Through a proxy, whichever it is, a tracker over UDP is
not asked at all, and a tracker by a name is asked as the proxy has names looked up.
A tracker that is asked through a proxy tells peers of the proxy's address and our
port, and those it tells do not come to us: we go to them. Where either the
trackers or the peers are gone to through a proxy, what they say of our address is
not what the node of the DHT goes by.

**Everything gone to is gone to through a proxy, where one is set.** `Config::proxy`
(`--proxy socks5://[name:password@]host:port`) is a SOCKS5 proxy, or with `http://`
one of the web that is asked to `CONNECT` and takes us where it is asked to, the name
and the password said with what is asked (`httph://` for one that looks names up)
(`torrent_core::socks` has what is said to either, `proxy.rs` the socket): peers,
trackers over HTTP and HTTPS, and web seeds are gone to through it and no other
way, with a name and a password where it wants them. `socks5h://` has the proxy
look names up, so that nobody here is asked whose a tracker's name is; a web seed's
name cannot then be looked at for where it leads, which may be the proxy's own
machine or network as soon as not, and that is often this very machine: so through
such a proxy a web seed is asked by an address, as ever, and by a name not at all.
A tracker is asked by its name, there being few that are asked any other way: not
by one that is this machine's or a small network's by its look, and, since a name
that looks like anybody's may lead to where the proxy is at home, only what is
asked of a tracker, at a path one of whose parts begins with `announce`; anything
else by a name only where trackers on a network of somebody's own may be asked
(`Config::local_trackers`).
With `socks5://` a name is looked up here, and the address looked at as ever; the
next of its addresses is asked of the proxy where it could not get to the first,
and none of them where the proxy is not there or will not let us in. What cannot go through the proxy is not gone to at
all, since it would be told where we are, which is what the proxy is there to
keep: no peer over uTP or through a hole in its router, and no tracker over UDP,
which is said of it (`TrackerState::Failed`). A proxy that cannot be reached, or
will not let us in, is the same: nothing goes round it; and a client told to go to
peers over uTP alone, through a proxy, is not started. What comes to us comes as
ever, and the DHT, local discovery and the router are asked as ever: they are
their own settings, for whoever sets a proxy to be hidden to turn off.

**A torrent of the second version only is fetched and given, from its file or by a
link.** Such a
torrent (BEP 52) has no hash of a piece: every file begins a piece and has a tree of
hashes, the leaves the hashes of its blocks of 16 KiB, and its description has the
root. A `.torrent` file has beside the description the hashes of the pieces of every
file that is more than a piece, which are held against the root when it is read; a
file that is no more than a piece is checked against its root itself. A piece that
has come, or is read from the files, is right by the hashes of its blocks and what
those come to. Among peers, at trackers, in the DHT and on the local network it goes
by the first twenty bytes of its longer hash, and so do its journal and whatever is
kept of it. One that is both (a hybrid) is the torrent of the first version it also
is, as before; known by a link that has its longer hash alone, it is among those
that go by the trees, and is not held against the hashes of the first kind it turns
out to have, which are another word for what its files are and not theirs. Known by
a link, its description is asked of its peers like any other's, and then what the
pieces of its files are to hash to, of each file that is more than a piece: up to
five hundred and twelve hashes at a time, four runs of one peer at once, each with
the hashes above it that bring it to the file's root. What does not come to the root
is a lie, and whoever told it is not met again; an answer of another shape, none in
half a minute from one that gives nothing meanwhile, or a no four times in a row,
and the peer is let go as no use, having been left alone a second longer after each
no: a no to all that was asked of it at once is one, which is what one that gives
says when it is asked faster than it likes. One that knows no extensions, which
is no use for a description, is asked for hashes like any other.
Room is made for hashes as they come and are right, not for as many as a
description says there are. With all of them here the torrent is taken up with
whoever is connected, and, held against the roots once more where nothing waits
for it, is kept beside its description as its `.torrent` file would have been, so
that another time it is known with nobody to ask. One whose
files are each no more than a piece has it all in its description. One given by its
description alone, without a link, is taken up from there in the same way, if the
description is that of the hash it is given with: the rest is asked of its peers,
or was kept from when it was, and one that wants nothing more is as one given
whole. One of both versions
that is given so under its longer hash alone is not taken, and one that a link by
that hash turns out to be stands: see below. A web server that has its files is
asked for them as for those of any torrent, each by its name: where a file ends in
the middle of a piece nothing of the torrent is until the next piece begins, and
nothing is asked for there. It is asked for blocks and no more: what the blocks of
a piece are to hash to is asked of peers, a server having the files and no hashes.
A peer that asks what the pieces of a file are to hash to
(`hash request`), having no more than the description, is told, with the hashes
above them that prove it, from a tree over the file's pieces that is made when it is
first asked for and kept; nothing of it is held before that but what the torrent's
file said. The tree of a file of more than sixty-five thousand pieces is made on a
thread for such things, and those that asked meanwhile are answered when it is
there. Hashes are looked for sixty-four times a second for one peer, who is told no
after that, and go to it no faster than blocks may, in turn with them: they are as
much as a block, and are asked for by one who need not be let ask for blocks. No
more than sixteen answers wait for their turn to go to one peer, which is told no
to what it asks meanwhile. One that asks for the hashes of blocks, which nobody
keeps, is given them of pieces that are here: the pieces what it asks for is in are
read by the disk in its turn, or all of the one piece where it asks for less than
that, their blocks are hashed there, and the answer is those with what proves them,
within the piece of the blocks beside them and above it of the tree over the file's
pieces. That is as much as eight megabytes read for forty bytes of asking, or a
piece where that is more: it is done for two requests at once, of all peers
together, and for one peer one at a time, which gets no hashes of any kind for the
rest of the second it asked in; whoever asks beyond that is told no, and so is one
that would have more than sixteen megabytes read, which is any that asks of a
torrent whose pieces are longer than that. A megabyte is read at a time, and only
the hashes kept. What was read is held against what the torrent says the piece
hashes to before anything is given: of a file changed under us since it was found
whole there is no answer that would prove anything, and none is given. Of files
that are the same file, whichever has the pieces answers. It is what
one who has a piece that is wrong asks, to know which block of it is the wrong one.

And it is asked here. A piece of such a torrent that is found wrong, and did not all
come from one peer, is kept as it is, and a peer that has it is asked what its
blocks are to hash to: all of them at once, which the piece's own hash proves with
nothing above it. One that sent none of the piece is asked before one that did, and
none about two pieces at once. Hashes that come to the piece's hash are the right
ones, whoever sent them, and the blocks that hash to something else are the wrong
ones: those are let go and fetched again, whoever sent them is let go as one that
lied, and nobody else is; the disk keeps the rest of the piece meanwhile, and hashes
it again of those and of what comes. One that says no, or sends hashes that come to
something else, or says nothing for ten seconds, or goes, is asked no more about
that piece, and another is; after three, or with nobody left to ask, the piece is
wrong and that is all that is known of it, as of a piece of any other torrent. Four
pieces at once are kept so, asked about or waiting for the blocks that mend them,
and a fifth is let go whole. A piece that is kept is not the disk's to write, and
nobody is held back for it as for a disk that is behind: held back, the blocks it
waits for would never be read. A peer that owes a block is not late with its answer
while nothing is read from anybody by no doing of its own, which one that owes none
is; while a piece is asked about, no block of it is taken from anybody or let go;
and one that is wanted no more is asked about no more. What the torrent lets go
of, a piece or blocks of one, is let go before the next block that comes is kept,
though much else came at once with it: a block that comes in place of one let go
is not let go with it.

**A torrent is made of what is on the disk.** `make` takes a file, or a folder and
every file under it by the name it has, in the order of the names, so that the same
folder makes the same torrent on any disk. A link is not followed: what it leads to
is somebody else's to give out. Nor is one that is put in a file's place, or in the
place of a folder on the way to a file, while the folder is read: every file is
opened from the folder that was named and down, each name under the folder that is
open before it and as itself, so that no name is gone through that whoever can write
to the folder may by then have made lead elsewhere; and a pipe put where a file was
is not waited on. The making stops at any of these. What begins with a dot is left out unless asked
for, being what programs leave about for themselves. A file that is not as long
when it has been read as when it was listed stops the making: the lengths are in
the torrent, and one that is wrong puts every file after it in the wrong place. It
says how far it has got, a megabyte at a time, and can be called off: then, and while
a hash or a megabyte of a long piece is waited for longer than a twentieth of a
second. The thread that makes it reads, a piece at a time and in the order of the files, which is the order a
disk gives them fastest in; the pieces are hashed by the threads that hash pieces for
every torrent there is, several at once, and their hashes put in the order of the
pieces. As many as twice those threads are read and not hashed yet, and no more than
64 MiB: of pieces longer than 32 MiB one is read and hashed at a time, by the thread
that reads. Asked for one of the second version only (`Making::second_version`,
BEP 52), it makes that: every file with the root of a tree of the hashes of its own
blocks, and the hashes of the pieces of each that is more than a piece beside the
description, as whoever fetches it is to have them. Its blocks are hashed by the
thread that reads, which is some 2.4 GiB a second where the pieces of one of the
first version are hashed at ten. Asked for one of both versions
(`Making::both_versions`), it makes that, which those that know either version can
read: the files said twice in one description, as a list with the hashes of pieces
and as trees, and in the list filler after each file that does not end a piece, but
the last (BEP 47), so that every file begins a piece both ways and a piece is the
same bytes to both. The filler is nowhere on a disk. Both kinds of hashes are worked
out by the thread that reads, at some 1.3 GiB a second. `bst own make` does it from
the command line (`--v2` for the second version, `--hybrid` for both), and writes
over nothing that is there. What there is to make a torrent of at a path is said
with none of it read (`measure`): its name, how many files and how many bytes, and
how long its pieces would be.

**What comes and goes is held to a speed, if one is said.** `Config::limits` is for all
the torrents together and `Add::limits` for one, in bytes a second each way;
`Client::set_limits` and `Handle::set_limits` change them, and whoever is waiting
feels it at once. A block is counted against both, the client's and its torrent's,
and waits the longer. One that comes is counted before it is read from its
connection: what a peer sends faster than that stays unread, the peer finds the
connection full, and slows, which is the only way there is to say "slower" to a
peer, over TCP or uTP or to a web server. One that goes is counted before it is
written, and nothing else waits behind it: what is said to a peer besides blocks is
little, and some of it is what keeps blocks coming. What waits for its turn and is
let go of before it comes (its peer gone, its torrent stopped) gives the turn back,
so that nothing is waited for by the torrents that go on; and what waits under one
limit when the other is set is counted against that one then. A torrent is told how fast it
may fetch (its own limit, or its part of the client's among the torrents that are
fetching), and asks for no more than a few seconds of that. It is blocks that are
counted; the rest of what goes between peers is not, and is a little on top.

**Nothing is read faster than the disk takes it, past so much.** A piece that is
whole is given to the disk's thread to be hashed and written, and what comes
faster than that waits there, in memory: on a slow disk and a fast line, or while
the files are being taken to another disk, that was without end. What the disk has
been given and has neither written nor let go of is counted (`Stats::disk_waiting`),
and with more than 32 MiB of it, or two pieces where they are longer, the disk is
behind (`Stats::disk_behind`): no block is read from any peer or web server until
it has caught up with half, the same way a limit on speed is kept, by leaving what
comes unread. What is not a block is read as ever, up to the next block. The zeros
a web server is not asked for, between files, wait for the disk as what it sends
does. And for as long as no block is read, nobody that owes one is gone for having
said nothing, nor late with it: the silence is ours (`Torrent::not_read`), and
each is waited for from when it is over. A disk that ends, for whatever reason,
holds nobody back.

**Of two connections that cross, both sides keep the same one.** When each of two peers
goes to the other at the one moment, each sees two connections to one peer. The one kept
is the one gone on by whichever has the greater name, so neither keeps what the other
lets go; and only where both are from the one address, a name being anybody's to take.

## What it does, measured

`tests/loopback.rs` is two clients of ours and a tracker written for the test, on this
machine, over real sockets and a real disk; nothing outside is spoken to.

- A torrent of four files goes from one client to the other, found through an HTTP tracker
  that is told the truth (started with everything left, completed, stopped), with not a
  byte fetched for nothing. Taken up again it is all there by the journal's word. With a
  file cut short, the 33 pieces past its new end are fetched again and no others.
- A tracker that is not there, in a tier before one over UDP that is, keeps nothing waiting.
- A client that has peers come over IPv6 besides gives a torrent to one that goes to
  it at `::1` over TCP alone, and to one that goes over uTP alone.
- A torrent taken slowly from one client by another: each says how it stands with
  the other while it comes, who went to whom, what the other is called, how much was
  given and taken; and two that have it all are peers no more.
- A torrent taken through a proxy on this machine that wants a name and a password:
  the peer and the tracker over HTTP are gone to through it, the tracker over UDP is
  not asked at all and it is said why; and with the wrong password nothing is gone
  to, round the proxy or through it.
- A tracker says where it saw each of two clients, and each tells the other where
  it sees it: each knows the address, by a tracker and one peer. One given itself
  as a peer goes there once, finds itself, and passes the place over from then on,
  whoever tells of it; another at the same address and another port is gone to.
- Of two trackers in one tier both are asked where every tracker is to be. And
  where only the first tier that answers is: of three tiers, the first nobody, the
  second is asked and the third hears nothing; a tracker of the third put in the
  first answers there at once, and the second is told we are leaving it and stands
  back.
- A client as anybody has it, with a torrent whose trackers are on this machine:
  none is asked, over HTTP or UDP, by an address or by a name, and each says why;
  and all are where it is said that such trackers may be.
- A web seed asked through a proxy that looks names up: not by a name, of this
  machine or anybody's, nor by one the proxy might read as an address, whatever may
  be asked otherwise, none of which the proxy is given; by its address, through the
  proxy. And through one that looks no names up, a tracker and a web seed by a name
  with more addresses than they listen at: by the next where the first is not
  answered.
- A torrent nobody has and that names no web server is given one that lies, finds it
  out, and is given one that has the files, from which it takes them all; the one
  that lied, taken away and given again, is not asked again.
- A torrent that names no tracker and finds nobody is given two while it runs, finds
  the one that has it through them and takes it all; asked by hand, they are not asked
  sooner than they may be; one taken away is told the torrent is leaving it, and the
  other only when the torrent stops.
- Strangers written by hand: rubbish for a handshake, another torrent's hash, a message
  two gibibytes long, a choke with something in it, a bitfield of the wrong length. Each
  is let go, and a client that came for the torrent is not disturbed. One that asks as the
  protocol has it is given the bytes it asked for, and refused what is no block.
- A torrent known only by a magnet link: what it is (two pieces of description) is asked
  of the peer a tracker gave, the torrent is fetched with nothing in vain, and taken up
  again by its hash alone, with nobody to ask, it is known and whole. It then gives its
  description to a third that has only the hash. A description kept from before that is
  not the torrent's is not believed.
- A torrent known only by its hash, with one that has it gone to by way of something
  that counts who comes: it came once, and was asked what the torrent is and for all
  of it. Where the files were to be read first, twice.
- Peers written by hand are told of one another, each where it says it listens and none of
  itself; a client told of a peer by a peer goes to it, and has the torrent from a seed it
  heard of no other way. A private torrent's client offers neither lists nor description.
- Four clients with a node of the DHT each, three of them begun from the first: one has
  a torrent with no tracker in it, another has its hash and nothing else, and has the
  torrent a second later. The nodes the first came to know are in a file when it is closed.
  A private torrent's client asks the DHT nothing.
- A tracker over TLS on this machine is asked and answers; sent on within the same place it
  is followed, sent on to plain HTTP it is not; and with a certificate nobody vouches for
  it is not spoken to at all.
- A torrent goes between two clients through one that stands between them and keeps what
  it sees: hidden where both will, and then neither the protocol's name nor the torrent's
  own bytes are among what was seen; in the open where one of them will not hide, by a
  second connection, and then both are. One that will have nothing in the open takes
  nobody who comes so, and one that will have nothing hidden nobody who comes hidden.
- A router on this machine that knows NAT-PMP lets a client in, for peers and for its
  node of the DHT, and is told when the client closes; one that gives another port
  than was asked for is given it back; and a client that does not believe this
  machine about itself asks neither it nor anybody. Where nothing answers NAT-PMP, a
  gateway on this machine is found by searching, would give no port for a while, gives
  both for ever, and is told when the client closes; what says the gateway is at
  another address than it answers from is not gone to. A client closed while its
  router is still being asked tells it of what it had asked for all the same. And a
  gateway whose port is another machine's already is asked once, and not told to stop
  sending that port on.
- A torrent of three files that nobody has, one of them called what cannot be a file's
  name everywhere, comes whole from a web server on this machine: one that gives
  parts, one that gives them in chunks, one that says the files are at another server
  and leaves out of where what is the same. One that gives the whole of a longer file
  whatever is asked, after a word that is not its answer, plainly or in chunks, gives
  a small torrent, asked with the word its seed asks with. One that gives what is not
  the torrent's gives nothing, and is not asked again while a peer gives all of it; a
  client that does not believe this machine about itself asks no server on it; and
  one that hides everything asks none in the open.
- Three clients on a network that is this machine alone, with no tracker and nobody
  told of anybody: one with only a link says nothing and, hearing one that has the
  torrent, has it too; one that comes later is gone to by the one that has everything.
  Of a private torrent nothing is said, and nothing said of it is acted on.
- A peer the client went to comes to the client meanwhile: one connection is left, the
  same whichever side is asked, and it goes on being one.
- A torrent goes from one client to another with nothing but uTP to go by, in the open
  and hidden. Two clients say of their one peer whether it is over uTP: it is where
  either has nothing else, TCP is where both have it and it gets there, one that speaks
  only TCP is still come to by one that speaks both, and two with no way in common are
  no peers. A peer where nobody listens over TCP is reached over uTP at once. One
  that guesses at the answer is heard three times, and a ninth that asks from one
  address is not answered.
- A peer that tells of one nobody answers for, over TCP or uTP, is asked to bring the
  client and that one together; when it says to go, the client asks for a connection
  over uTP anew; told to go where it did not ask, it goes too; and between two peers
  of its own it tells each to go to the other, and one that asks for somebody who is
  not there why not. (The peers are written for the test: there is no router on one
  machine to make a hole in.)
- Of three megabytes coming at a hundred and fifty thousand bytes a second, the last
  hundred thousand and then a hundred and fifty thousand from the middle are read in
  three seconds, with nine tenths of the file still to come.
- Eight hundred thousand bytes held to two hundred thousand a second take four
  seconds, by whichever end is held and whether it is the client or the torrent; held
  to ten thousand and then to nothing, they come at once from then; and nothing comes
  twice for having been kept waiting.
- One that has a torrent whole, started after one that wants it and knows of nobody,
  is told of that one by the tracker of both and goes to it: all of it is there, and
  the two part; told of it again, the first does not go back.
- Of three that come from one address to a client that will have two from one, the
  third is let go without a word, and a fourth is taken when one of the two has gone;
  told of five at one address, the same client goes to two, and to two more when
  those turn out to be nobody; the fifth is forgotten.
- One that has only a link, which says where a peer is by the name this machine has
  for itself, has the torrent of it; through a proxy that looks names up the same
  link leads to nobody, and neither the proxy nor anybody else is asked anything.
- A peer that knows nothing of hiding is gone to twice by the first torrent told of
  it, hidden and then in the open, and once by the next, in the open from the first.
- Of a torrent's two tiers, with nobody where either tracker of the first is said to
  be: one of the two is said to be tried again in half a minute and nothing is said of
  the other; the second tier's, which answered and said half an hour, then; asked for
  by hand, it is said to be asked within the minute.
- Of three files with the middle one wanted, over HTTP and over UDP: the tracker is
  told `started`, `paused` when that file is here, with what is left of the others
  said to be left, and `stopped`; and started again with as much, `paused` first. One
  that says no to `paused` is told the regular word each time instead. And one that
  was whole, the last file not wanted, says `paused` when that file is gone and the
  rest are read again.
- `cargo test -p torrent-drive --release --lib how_fast_it -- --ignored --nocapture`: 256 MiB
  over uTP between two sockets of one machine at 99 MiB/s (an M4 Max). It is a packet
  of 1232 bytes and a call to the system each, in one task: what TCP on one machine
  does not pay.
- `cargo test -p torrent-drive --release --lib how_fast_a_torrent -- --ignored --nocapture`:
  a torrent made of a file of 512 MiB that the system has in memory, at 10,300 MiB/s
  with pieces of 256 KiB and of 4 MiB alike (an M4 Max, four threads hashing). One
  thread reading and hashing made it at 2,700 MiB/s. A disk that reads slower than
  that is what it waits for, and is not hurried by this. One of the second version,
  with pieces of 4 MiB, at 2,400 MiB/s, and one of both at 1,300: their blocks are
  hashed by the thread that reads.
- A torrent of the second version only, of six files with pieces of two blocks: a
  file of three pieces and a block, one that is a piece of a block and some, one of
  nothing, one of a hundred bytes, one of a piece to the byte and one of two. Read by
  one that has them it is whole; fetched by another, the files are as they were,
  nothing having come for nothing, and the tracker was asked by the first twenty
  bytes of its hash. With one byte of a file another and the files read again, eight
  of nine pieces are here and one piece is fetched. By a link to it, its description
  is fetched from the one that has it and then the hashes of the pieces of the two
  files that are more than a piece, and its files are as they were; with nobody to
  ask, another time, it is here whole by what was kept. Given by its description
  alone, it is fetched the same. A peer written by hand that asks the one
  that has it for the hashes of the four pieces of the first file is given them,
  and they come to the file's root; asking for the hashes of blocks, it is told no.
- A folder of seven files, three with nothing in them, made a torrent of with pieces
  of 16 KiB, of 256 KiB and of 64 MiB: the hashes are those of its bytes cut at
  every such length, whoever hashed them. A file listed a byte longer or shorter
  than it is stops the making, and so does one listed with nothing in it that has.
- `cargo test -p torrent-drive --test loopback -- --ignored one_that_wants_more`: one
  that has the one file it wants, and has said so, wants the other, which nobody has,
  and two seconds later wants it no more: the tracker hears nothing, then or when a
  minute has gone since it was asked. Wanting it then, the tracker hears the regular
  word at once; wanting it no more, `paused` a minute after that and not in the first
  three seconds. It takes over two minutes, and is run by its name.
- `cargo test -p torrent-drive --release --test loopback -- --ignored --nocapture half_a`: half a
  gibibyte between two clients arrives at 1360 MiB/s and is safe on the disk at 1140 MiB/s
  in the open, and at 643 and 588 MiB/s hidden: the cipher is a byte at a time, on each
  side (an M4 Max; the network being no limit, this is the clients and the disk). With
  the disk's own thread hashing, as it did, it was 1297 and 1087, 631 and 578 the same
  day. Read against its hashes, it is read at 9300 MiB/s; by one thread, at 2650.
- A file of eleven pieces read from its beginning, a thousand bytes to the piece: the
  two it is at, the two its last 1500 bytes are in, and then the rest of what is looked
  ahead for, in that order, and in that order where what is looked ahead for reaches
  the end; none of the end twice by one that reads near it, and none by one that has
  read to it; with four pieces a reader may wait for, the two, one of the end and one
  more.
- A node of the DHT alone on this machine, begun with a number kept from another
  time: it says that number from the first; told it is seen at 84.124.73.14 it goes
  by a number of that address, and by the same one told again; told it is seen at
  this machine, by none. The five addresses BEP 42 writes out make the numbers it
  writes for them. That a client tells its node the address was not measured between
  clients, there being no address of the internet to be seen at on one machine: what
  it would tell, of what it is believed to be seen at, was.
- A tracker that says no, one that says what no tracker says, one whose server
  answers 502, one that sends us on to itself three times, one that takes us in and
  hangs up, one at a port nobody is at, one on this machine where that is not said
  to be asked, what is no address of a tracker, one over UDP with a proxy set, and
  one behind a proxy that is not there: each is said to have not answered in its
  own way. A name that is nobody's was not looked up for it, nor one nobody would
  say anything of in ten seconds: only this machine's name is, in a test.
- Of 250 pieces, two with a bit wrong and seven cut off at the end of the file: every
  one is come to in turn, those are found not to be here and the rest to be, and what
  could not be read is not counted as hashed.

## Not here yet

- Of making torrents, on Windows: opening a file under a folder that is open. Every
  folder on the way to a file is looked at for being no link, and the file is opened
  as itself; a folder made a link of between the looking and the opening is gone
  through.
- Of moving the files: whether there is room on another disk, on Windows, and a
  file written anew there marked as one that has nothing in places, without which
  NTFS writes the zeros: both asked of the system itself and not through what Rust
  has; room asked of each disk where the files go to more than one, a folder among
  them being another disk's, and not for a file that only gets a second name there;
  room for all of a file on a disk that keeps nothing as nothing (FAT), and for each
  stretch of something apart on one that gives itself out in more at a time than the
  old; reading no further than where something ends in a file, which the system
  also says; a folder among them that is a link, which is gone through, as it is
  when the files are written; and on Windows, giving a file the new name in place
  of the old where it has no second one (exFAT), which is asked of the system
  itself there and not through what Rust has: until then such a move is a copy.
- Of taking a torrent away: the files of one whose files are in two places, a move
  having failed half way, which are taken away from the one it was last known to
  be in; a file under one of its names that somebody put in place of the one it
  wrote, no longer than that was, which is taken for it: what it wrote is known by
  its pieces and not by which file of the disk it was; a file the torrent wrote of which every piece
  was found wrong since, or was not written down before a crash, which is left as
  one it has nothing in; the files of one of the second version whose description
  is here and what its pieces hash to is not, which has written none; a folder
  among them made a name for another between the looking and the taking, which is
  gone through; and a folder a torrent was added to by a name that was one for
  another folder, and is one for a third since: its files are looked for where the
  name leads now (where they were moved to is kept as the system has it).
- Of reading the files again: reading only some of them; going on, the next time,
  from where a reading that was given up had come to; reading more files than
  one at once, where they are on disks that are not one; and what the last reading
  came to kept from one run to the next, which
  is said only of a reading since the torrent was added.

- Of limits: counting what is not blocks; moving up those that wait behind a turn
  that was given back (it goes to whoever comes next); giving a torrent that fetches little the
  part of the client's limit that another could use (each has an equal part of what
  is asked for, though what comes is first come, first read); fewer peers uploaded to
  where a limit makes each of them slow; and a limit kept between runs, which is for
  whoever keeps the rest of what the user set.
- Of holepunching: trying it through real routers, which wants two networks; asking
  again by another peer when the first that was asked says nothing at all; and going
  through a hole before a peer has failed to be reached, where it is told of as one
  that cannot be.
- Of peers at one address: how many of all the torrents together, each torrent
  counting its own; those behind one address told from one that is there alone,
  which nobody outside can; and over uTP, how many are being answered from one
  place before they are known to be where they say.
- Going to a peer over the other of TCP and uTP when whoever answers over the one is
  not the peer: the two are one port, and are taken to be one peer's.
- Of uTP: packets as long as the way takes (they are 1232 bytes, which every way
  takes); several packets to the system at a call, which is what would make it fast
  on a fast line; telling the system not to say of every packet nobody took, on
  Windows; and trying it against other clients, which wants a real network.
- Of port forwarding: PCP, which routers after NAT-PMP speak; a way in over IPv6,
  where a router lets nothing in either; reading where the router is from the system,
  where it is not at the first address of the network (UPnP finds it all the same);
  telling trackers of another port than ours, where the router gives another; a
  router behind a router; several networks at once; on Android, the lock an app must
  hold for the search to be answered; and telling the router we are done when a
  client is dropped and not closed. And a real router: it was tried against two on
  this machine, and nothing was asked of any other.
- Of web seeds: those over FTP, and those of the other, older kind (`httpseeds`,
  BEP 17); asking a server for more than a piece or so at once, since pieces are asked
  of it in the order the torrent picks them, which is not one after another; and
  the names in the tree of a torrent of the second version byte for byte, where they
  are not text. And a real server: it was tried against one on
  this machine and over plain HTTP, the way to a server over TLS being the trackers'.
- Of local discovery: a network whose machines have addresses anybody can reach (a
  campus, a host with no router before it), since which networks this machine is on is
  not asked of the system and such a packet could be from anywhere; the address
  everybody listens at over IPv6; more than the one
  network the system would choose (a machine on a wire and on Wi-Fi tells one of them);
  on Android, the lock an app must hold for what is sent to everybody to reach it at
  all, which is the app's to take. And a real network: it was tried on this machine
  alone, and not yet beside another client.
- Of peers that will not hide: remembering them when the client is closed and
  opened again; telling one that would not from one that somebody between us
  kept from it, which nobody at either end can; and remembering it of TCP and of
  uTP apart, for where what is between us lets the one hide and not the other.
- Of the DHT: telling one that asks over one kind of address of nodes of the other,
  which it may ask for (`want`, BEP 32), each of our two nodes knowing its own kind
  alone; a number for the node over IPv6 that is one of the address it is seen at
  (BEP 42), which goes by the number the other began with; trying the one over IPv6
  on a real network, which was done on this machine alone, at `::1`; whether the number another node goes by is
  one its address may go by (BEP 42), which is not looked at: such a one is known,
  asked and believed as any other; where nodes say they see us, which they say in
  every answer and is not listened to, the address being whatever the client is told
  otherwise; and the real network. Everything above was measured on this machine; no
  router outside has been asked anything yet.
- Of one that has everything going to those it hears of: that one of them wants
  nothing either is known only by going to it, once an hour, and is forgotten when
  the torrent is stopped; and what a peer said of who has everything, while there was
  nothing to fetch, is not there when more is wanted after all. Through a hole in a
  router it goes whether or not half its places are taken, there being no telling
  there one it asked for from one that asked for it; and when its files are read
  again and found whole, those that were here are gone back to once, whoever they were.
- Keeping the peers that gave a description where something of the torrent is here
  already, or its files are to be read first, or it is private: they are let go and
  gone back to, having been told that we have nothing, or that its description may be
  asked of us. And of those kept: as long a message is read from one as from one that
  is asked what a torrent is, a megabyte, before it is seen to be no message of a
  torrent of so few pieces, where one met after is held to less from the first; and
  one that let us ask and took it back before the torrent was here is asked all the
  same, as one that does both in a moment is, and says no or says nothing.
- Of peers a magnet link names by a name (`x.pe=host:port`): going to one through a
  proxy that looks names up, which would have the proxy asked to go to a name;
  looking a name up again, when where it led has gone; and letting go of a name
  that is not answered for, which the system is asked and goes on asking after
  nobody here waits for it any more, as it does of a tracker's name: a client
  that is closed meanwhile is closed when the system has given up.
- Of torrents of the second version only: giving the hashes of the blocks of pieces
  longer than sixteen megabytes, which are as much to read for one answer as the
  piece is; saying which block is the wrong one of a piece that is longer than
  eight megabytes, whose blocks' hashes are more than are asked for at once, or that
  all came from one peer, or that is of a torrent of both versions, so that all of
  such a piece is fetched again. A hybrid
  is spoken of to nobody as the second version it also is, and one that a link by
  the longer hash alone turns out to be stands. One whose description is here while
  what its pieces are to hash to is asked for, or that stands for want of it, does
  not say that it has its description: it is said to be not yet known what it is,
  its files and how long they are with it; how far the asking has come is said where
  how far the description has is. A peer that says no to hashes is asked for the
  same again when it has been left alone, and not for those of another file first,
  which it may have where it has not these: one that has what the pieces are to
  hash to has it of every file, but for one that is itself still asking. What
  peers gave of the hashes is not kept until
  all of it is here: one that is stopped meanwhile asks for its description and
  for them again. And what every piece is to hash to is held once for every file that has it,
  where files that are the same have the one tree: thirty-three bytes a piece, of
  as many pieces as a torrent may have.
- A torrent that stands still, for its disk or for anything else, is told of to its
  trackers as one that fetches for as long as it is there, to whom nobody can come.
- Of streams: fetching first just the parts of a film that say where everything in
  it is, wherever in it they are, which is for something that knows what a film is:
  the end of the file comes early whatever the file is; looking further ahead for one
  that plays faster than it comes, and less far for one that could not use it. A file
  that is not wanted is not opened: it is to be chosen first.
- Of making torrents: the blocks of one of the second version, or of both, hashed
  by more threads than the one that reads; filler between the files of one of the
  first version only, so that each begins a piece; reading on more threads than one, which a disk
  that answers many at once would give more to; and a turn for a torrent that is
  fetched before one that is made, the pieces of both being hashed by the same
  threads in the order they came to them.
- Of a proxy: a port at the proxy for those that would come to us (a tracker asked
  through the proxy is told the proxy's address, and the port we listen at here,
  which is not there: so nobody comes, and a torrent that is whole is given to those
  it goes to itself, of whom its trackers tell it, and to no others); a web seed asked by its
  name through a proxy that looks names up, for whoever says the proxy is to be
  believed about where names lead; anything over UDP through it (what SOCKS5 calls UDP ASSOCIATE, which
  few proxies have), and so trackers over UDP, uTP and the DHT through it; one proxy
  for peers and another for trackers;
  and trying it with a real one, which is somebody's to allow.
- Of peers: which country each is in, and what part of what we asked of it has
  come; and of those that have gone, anything.
- Of where we are: the addresses of this machine's own network cards, which are
  ours whoever says so, and are not asked of the system here; what a peer says
  while a torrent's description is still being fetched from it; and telling the
  trackers and the DHT the address the router says, where they would take it.
- Of trackers: when one that stands in for another, or stands back for another
  tier, is asked next, which is not known until its turn comes; what of the tiers
  is asked changed while a client runs, which is set when it is started; one in
  reserve asked once
  when it is asked for by name, where it is its tier that is asked, as it would be
  anyway (`Handle::announce_to`); and telling, through a proxy that looks names up,
  the name that is nobody's from the tracker there is no getting to, which the
  proxy does not say; nor is one that could not be found asked any less often
  for it.
- Of chosen files: telling the next tracker of a tier, asked because the first did
  not answer, that more is wanted after all, if more came to be wanted while that one
  was asked: it hears it with the next regular word; a tracker that said no to
  `paused` asked once more than it need be when more is wanted, having heard the
  regular word already;
  remembering what was chosen from one run to the next, which is for
  whoever adds the torrent to say again; and taking away what is here of a file that
  is wanted no more. What is kept apart is believed as the files are, by being there
  and as long as it should be: if somebody takes it away, and the file it is part of
  is there and long enough from a time when it was wanted, the piece is believed
  until the torrent is checked.
- Of IPv6: the router asked to let peers in over it, where it lets nothing in (PCP);
  a tracker asked over one kind of address told of the other we have; local
  discovery over it, of which more above; and a real network:
  it was tried on this machine alone, at `::1`; and an address of one wire alone
  (`fe80::`) to have peers come at, which wants the wire said with it.
- Of a disk that is behind: pieces that
  are not whole yet are not counted, and are as many as the torrent is fetching at
  once; what a peer asked us for waits its turn behind what is written; one that
  owes a block and is gone is not found to be for as long as the disk is behind,
  nor is its block asked of another; and under a limit on speed, those whose turn
  came while the disk was behind read together when it has caught up, which is
  more at once than the limit lets through, though no more in all.
- Checking the pieces that were in the air when a crash came: they are fetched again.
- Of files read behind a torrent as it is added: its trackers are told of it from the
  first, as one that has nothing, and that it has all of it not before each is next
  asked; and as many torrents' files are read at once as are added so, each by a
  thread of its own that is not there for anything else meanwhile: whoever adds
  many sees to it that they are not all added at once.
