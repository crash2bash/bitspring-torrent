# BitSpring Torrent

A BitTorrent client for Mac, Windows, Linux and Android, built to hand files to the BitSpring
players while they are still downloading.

## Status

Early. What is there today. The engine has been run for real on the Mac through the
command-line client (a magnet link to a finished download, a restart, a stream read from the
middle of a file as it arrived); the app's windows have so far been exercised on stand-in data.

- Adding a torrent from a magnet link, the address of a .torrent file, an info hash, or a
  .torrent file (chosen, or dropped on the window); a look at what is in it before it is added,
  with the files to download and the folder to save into. The files are shown as a tree of
  their folders, chosen a folder at a time if need be, and can be looked for by name; the
  folders torrents were saved into of late are offered beside "Change". The same tree is
  in a torrent's details, where a folder's files can be given a priority together. A
  right click on a file there (a long press on a phone) opens a menu: watch it or copy
  its stream address, open it or show it in its folder, download it or not, its priority,
  its name or its whole path copied; on a folder, the same for all its files
- A torrent is not added over files of its names that are already in the folder until that
  is asked for: they are continued, which is right for a download left half done and the
  end of anything else that only shares a name
- Opening what the system hands over: a magnet link clicked in a browser, a .torrent file
  opened from a file manager, whether the app is running or is started for it. The app
  declares itself able to open both and never asks the system to make it the default. On a
  Mac where no default has been chosen for magnet links, the system picks one by itself, and
  it picks this app once it is in /Applications. Of the trackers a magnet link that comes
  this way names, only those plainly on the internet are kept: a link on a page is a
  stranger's, and may not send requests to this machine or the network around it
- No tracker on this machine or the local network is asked, whatever names it: a torrent's
  trackers are chosen by whoever made it. That is decided by the address a request would
  go to at the moment it goes, so a name that points home, or a tracker on the internet
  that sends the request on there, gets nowhere. A switch in the settings is for those who
  run a tracker at home
- DHT, trackers (HTTP and UDP), peer exchange, local peer discovery, uTP next to TCP, UPnP port
  forwarding (TCP and UDP), IPv6, a SOCKS5 proxy
- Holepunching (BEP 55), for peers that cannot be connected to, which behind a provider's
  NAT is every peer and oneself: a peer connected to both introduces the two, and they
  connect to each other over uTP at the same moment. The app asks to be introduced,
  connects when told to, and introduces its own peers to each other
- The app does not connect to itself. Trackers and the DHT give our own address back
  among a torrent's peers; it is known for ours from the machine's network, the router,
  trackers and peers that say where they see us, and any connection that reaches the
  app itself. Where the world sees us is shown in the status bar, and so is a router
  behind a provider's NAT, where no forwarded port lets anybody connect to us
- Protocol encryption: tried first with every peer, with a connection in the open for those
  that do not do it; peers that connect to us are taken either way
- Pause, resume, remove (with or without the files); choosing files after adding
- A menu on a right click on a torrent, or on several chosen ones (a long press on a
  phone): start and stop, priority, downloading in order, checking its files, its limits
  and files, its folder, copying its magnet link, name or info hash, removing
- The list of torrents and their state survive a restart; files already on disk are checked
  and continued, not downloaded again
- Speed limits over all torrents and for each torrent, set on a scale that shows the speed
  it is limiting, and applied at once; the ones over all torrents also from the status bar
- Making a torrent of a file or a folder: with trackers in tiers, web seeds, a comment,
  the private flag and the source word private trackers ask for, a piece size that
  follows the size or is chosen. The files are hashed on several threads, with how far
  that has got shown and a way to call it off, and go into the torrent in the order of
  their names, so the same folder is the same torrent wherever it is made. It can be
  seeded at once from where the files are
- Watched folders: a .torrent file put in one (or a .magnet file, a text file of magnet
  links) is added by itself, in the category chosen for the folder. The file is kept,
  marked as added or as failed, and what came of it is said. A torrent whose files are
  already where it would be saved is not added this way: nobody was asked whether to
  write over them
- Feeds of torrents (RSS 2.0 and Atom, in whatever encoding they declare), asked every so
  many minutes, their entries shown newest first and added by hand with the add dialog.
  Rules download what comes by themselves: words a title must and must not have (or a
  regular expression), the feeds they look at, a category, a folder, added stopped or
  not, and each episode of a series once (S01E05, 1x05 and S1E5 are one episode; when a
  release of it cannot be added, the next one is tried). A rule takes what comes after it
  is made; what is there already it shows, to be added by hand
- Categories and tags. A torrent is in one category at the most and has as many tags
  as are wanted; the list is narrowed to a category or a tag from the side panel, beside
  the states. A category can have a folder of its own, where a torrent added in it is
  saved. They are set from a torrent's menu (for several torrents at once), in its
  panel, and when it is added
- A second set of speed limits, for the hours the line is wanted for something else, or
  is free. It is switched to by hand, where the speeds are shown, or by the clock: in
  stretches of the day (over midnight too), each on the days of the week chosen for it,
  as many of them as are wanted. A switch made by hand holds until the clock next has
  something to say, and the app says when that is
- A priority for each torrent (low, normal, high). A speed limit shared by several torrents
  is divided between them by it, two parts to one from each level to the next, and what a
  torrent does not use goes to the others. With no limit set and torrents of different
  priority, what the line has been seen to carry is divided the same way, so a low torrent
  gives way when a higher one can use the room
- A queue: only so many torrents download at once, the rest wait their turn, the higher
  priorities first; a torrent can be started past the queue, and one that is played is
- What a torrent has given, its ratio and how long it has seeded are counted over every
  run, not from each start anew. Seeding stops by itself at a ratio or after a time, set
  for all torrents and, where wanted, for one (its own limits, or none); a torrent started
  again after it stopped at its limit seeds until it is stopped by hand
- A torrent's trackers, each with where it stands: whether it answered, how many peers it
  gave and how many seeds and leeches it knows of, when it is asked next, and what went
  wrong with one that failed, in its own words. Trackers can be added to a torrent and
  taken off it while it runs, and asked by hand, which each honours as soon as it allows
  (a tracker says how often it will be asked at most). They are told when a torrent
  finishes, at once, and when it stops, so that they stop giving its address to others
- Tiers of trackers, as a torrent's maker put them (BEP 12): the trackers of a tier are as
  a rule one tracker at several addresses, so one of them is asked and the others are
  kept in reserve; when it fails they are all tried at once, and the first to answer is
  the one asked from then on. Every tier is asked, or, as the specification has it, only
  the first with a tracker answering, the others in reserve; either can be switched in
  the settings (every tracker of a tier, every tier). A tracker can be put in another
  tier, and trackers added in tiers of their own
- Web seeds (BEP 19): the servers a .torrent file or a magnet link names as having the
  torrent's files are asked for pieces beside the peers, by the same rules and within
  the same speed limits, and what they give is checked like anything else. A torrent
  with web seeds downloads with no peer anywhere. Each is shown with where it stands
  (what it has given, or what its server answered), and they can be added to a torrent
  and taken off it while it runs. Like trackers, none on this machine or the local
  network is asked unless that is switched on
- The last pieces of a torrent do not wait for whoever happens to have them: once every
  piece still wanted is with some peer, a peer with nothing to do takes over the one
  that has been with another the longest, and asks only for what the other did not
  bring, so nothing is downloaded twice
- Moving a torrent's files to another folder, where it goes on from where it was, with
  nothing downloaded or checked again. On the same disk that is at once; to another disk
  the files are copied, as they are (a half-downloaded file does not grow to its full
  size on the way), with how far it has got shown and a way to call it off. Nothing is
  lost if the move fails or is called off, and no file that is in the new folder already
  is written over. Files of the torrent's names found there, with its own gone from
  where they were (moved by hand, or somebody's that only share a name), are taken as
  its own only when that is said, and checked then. Nothing is copied to a disk without
  room for it, counted as that disk will hold the files (a thumb drive's FAT or exFAT
  fills a half-downloaded file's holes in); and when there is room for the files but not
  for the rest of the download, that is said
- A priority for each file of a torrent: the higher are downloaded first
- The pieces the fewest peers have are downloaded first, which is what gets a torrent few
  are sharing finished before the one peer with its last piece leaves. A torrent can be
  switched to downloading in order instead, from each file's start to its end, so that a
  file can be opened before it is all there; a file that is being played gets the pieces
  under the player first either way
- Checking a torrent's files against its hashes again, when asked to: on several threads
  (as fast as the disk and a few cores allow), going on from where it stopped if it is paused,
  and ending with what it found, which other clients do not say: how many pieces that were
  downloaded are damaged or gone, in which files, and what was on disk that was not known
  of. The same is said when the engine finds on its own, at start, that the files do not
  match what it remembered. What was lost is downloaded again
- The port, peers per torrent
- Every torrent drawn as its piece map: which parts of it are on disk. In the list that
  is a map of the files chosen for download, full when all of them are there; a torrent's
  panel has the map of the whole torrent, with what was not chosen drawn as a thin line
- Lists as long as they get: only the rows in sight are drawn, so five thousand torrents,
  or a torrent of twenty thousand files with every folder open, scroll and update as a
  few dozen do
- The list's columns are as wide as they are dragged to be (by the edge between two heads;
  a double click puts a column back), and stay so after a restart
- A stream of any file over HTTP on this machine, with range requests: a player opens the
  address and seeks in a file that is still downloading, and the pieces at the read position
  are fetched first
- "Watch" on a video: BitSpring Video is started on the stream and plays the file while it
  downloads (on a computer; the player is found where it is installed, or chosen in the
  settings). For any other player, the stream's address is copied instead
- The download speed without the window: on the app's icon in the Dock on a Mac, in the
  window's title on Windows and Linux
- On Android: torrents are saved in the phone's Downloads, where its files app and
  players find them (on Android 11 and later; on 9 and 10 in the app's own folder). A
  folder is chosen among the places an app may save in (Downloads, Documents, the app's
  own) with a folder inside if wanted, the system's own picker giving addresses no file
  can be written at. Back closes what is open, as Escape does on a computer, and with
  nothing open puts the app behind the others, downloads going on
- Downloads go on on Android with the app not on screen, the screen off, or the app
  swiped away from the recent ones: a service says so in a notification (what is
  downloading, and how fast), and the processor is kept awake while it runs. Seeding goes
  on unseen too when that is switched on (it spends the battery and the data on others).
  Opened again, the app is as it was; swiped away, it ends by itself when nothing is left
  to do, saving where everything is
- English and Russian

Not there yet, next to qBittorrent: a switch to require encryption or turn it off,
BitTorrent v2, a queue that passes over torrents nobody is seeding, search,
an IP filter in the interface, a remote (web) interface, a switch to make the app the
default for magnet links.

## Layout

- `crates/engine`: the engine (`torrent-engine`). Everything the apps know about BitTorrent
  goes through its `Engine`; [librqbit](https://github.com/ikatson/rqbit) does the protocol
  work underneath and does not appear in the crate's interface
- `vendor/`: librqbit and three of its crates with what the published ones do not have:
  protocol encryption, speed limits and a file order that can be changed while a torrent
  runs, the rarest pieces first, a check of the files that can be asked for and says what
  it found, holepunching, a UDP port forwarded on the router, trackers kept off the local
  network, each tracker's state, with a list that can be changed while a torrent runs,
  tiers of trackers, a torrent's files moved to another folder, web seeds, an endgame,
  and no connections to itself (what was changed
  is in `vendor/README.md`)
- `crates/cli`: `bst`, the engine from a terminal, for testing it without the app
- `apps/desktop`: the app (Tauri 2 + Svelte 5) for Linux and Android, and the interface the
  native apps' words come from
- `apps/apple`: the Mac app (SwiftUI), over the engine's C door
- `apps/windows`: the Windows app (WinUI 3), over the same door built as a DLL; the Tauri app
  is not built for Windows
- `crates/door`: that door, the engine's commands as JSON through four C functions

## Building

Needs Rust and Node.js. From `apps/desktop`:

```
npm ci
npx tauri dev                 # run the desktop app
npx tauri build               # installer for Linux (the Mac and Windows have their own apps)
npx tauri android build       # Android (needs ANDROID_HOME, NDK_HOME and a JDK; see below)
npm run dev                   # the interface alone in a browser, on stand-in data
```

Android, a debug build for an emulator or a phone of 64-bit ARM:

```
ANDROID_HOME=~/Library/Android/sdk NDK_HOME=~/Library/Android/sdk/ndk/27.2.12479018 \
    npx tauri android build --debug --apk --target aarch64
```

Windows has its own app: `apps\windows\build.ps1 -Run` (see `apps/windows/README.md`).

The engine alone:

```
cargo test -p torrent-engine
cargo run -p torrent-cli -- "magnet:?xt=urn:btih:..."   # prints a stream address to play
cargo run -p torrent-cli -- --limit 2000 --priority high "magnet:..." --priority low "magnet:..."
```

The second line is the limits at work: 2000 KiB/s over both torrents, divided four parts to
one. `--active N` is the queue, `--own-limit KIB` one torrent's own limit. `--trackers`
prints each torrent's trackers as they answer or fail, `--tracker URL` adds one (several in a row are a tier, `--tier` between
them begins the next; `--every-tracker on` and `--every-tier off` are the two switches),
`--move-to DIR` moves a torrent's files, `--files 0,2` chooses which of them to download,
`--map` prints the piece maps, `--web-seed URL` adds a web seed, `--web-seeds` prints them,
`--category NAME` and `--tag NAME` put a torrent in a category and a tag on it.
`--out FILE.torrent --create PATH` makes a torrent of a file or a folder (`--seed` to seed it).
`--watch DIR` has a folder watched for torrents to add. `--feed URL` adds a feed, and `--rule WORDS` a rule that downloads from feeds. `--alt-limit KIB` is the second set of limits, `--alt on`
switches to it, `--alt-at 23:00-07:00` has the clock do that. Where the world sees us is
printed whenever that changes.

## For players

In the same process, `Engine::open_stream(id, file)` gives a file as `AsyncRead + AsyncSeek`.
From another process, `Engine::stream_url(id, file)` gives an address on the loopback
interface that answers range requests; it carries a key made at start, so nothing else on the
machine can guess it.

## License

MIT. Third-party libraries keep their own licenses (librqbit is Apache-2.0).
