//! `bst own`: a torrent on the engine of our own (`torrent-core` driven by
//! `torrent-drive`) and nothing over it; the rest of `bst` and the apps go through
//! `torrent-engine`, which is on the same.
//!
//!     bst own [--downloads DIR] [--state DIR] [--port N] [--check] [--peer ADDR]... FILE.torrent
//!     bst own [the same] 'magnet:?xt=urn:btih:...'
//!     bst own [the same] [--no-dht] [--router HOST:PORT]... [--this-machine] ...
//!     bst own [the same] [--encryption off|preferred|required] [--no-lsd] [--nearby-web-seeds] ...
//!     bst own [the same] [--no-port-forwarding] [--no-utp] [--down KIB] [--up KIB] [--local-trackers] ...
//!     bst own [the same] [--every-tracker] [--one-tier] [--no-ipv6] ...
//!     bst own [the same] [--files 0,2] [--proxy socks5://[NAME:PASSWORD@]HOST:PORT | --proxy http://... | --proxy-file FILE] ...
//!     bst own [the same] [--tracker-proxy socks5://... | --tracker-proxy http://... | --tracker-proxy direct] ...
//!     bst own make [--out FILE] [--piece KIB] [--tracker URL]... [--tier] [--web-seed URL]...
//!                  [--private] [--source WORD] [--comment TEXT] [--hidden] [--v2 | --hybrid] FILE-OR-FOLDER
//!
//! A torrent named by a magnet link, or by its hash alone, is asked of peers first: what
//! it is, is kept in `--state`, and is asked for once.
//!
//! Peers are looked for in the DHT as well as asked of trackers, unless `--no-dht` or the
//! torrent is private: a node of it is kept at the port peers come to, begun from the
//! routers everybody begins from, or from those `--router` names and no others. The nodes
//! it comes to know are kept in `--state` for another time. `--this-machine` is for
//! trying things out with everything on one machine: peers and nodes at this machine's
//! own address are then believed about one another, as otherwise they are not.
//!
//! What goes between a peer and us is hidden from whoever is between them where the
//! peer will have it so (`preferred`, as it is unless said otherwise), always
//! (`required`: a peer that will not is no peer), or never (`off`).
//!
//! A torrent's web seeds, the web servers its file or link says have its files, are asked
//! for them as peers are, and believed no more than peers are: one on a network of
//! somebody's own only with `--nearby-web-seeds`, and with `--encryption required` only
//! one that is asked over `https`.
//!
//! A torrent's trackers are asked wherever anybody can reach them, and on this machine
//! or a network of somebody's own only with `--local-trackers`: a torrent names its
//! trackers, and such a one is a stranger's way to what only this machine can reach.
//!
//! Its trackers are in tiers, those of a tier each other's stand-ins: every tier is
//! asked, and one tracker of each at a time, unless `--every-tracker` (all of each
//! tier) or `--one-tier` (only the first tier with a tracker that answers).
//!
//! The router is asked to let peers in at the port they come to, by NAT-PMP or UPnP,
//! unless `--no-port-forwarding`; it is told when we are done.
//!
//! Where we are seen from outside is said when it is learnt: by the router, by a
//! tracker, by two peers, or by finding ourselves at the far end of a connection. A
//! peer said to be where the router says we are, at the port peers come to, or at
//! the very place we found ourselves, is ourselves and is not gone to.
//!
//! A peer is gone to over TCP, and over uTP where TCP does not get there, and is taken
//! whichever way it comes, unless `--no-utp`: then there is TCP and nothing else.
//! Peers come over IPv6 as over IPv4, at the same port, unless `--no-ipv6` or this
//! machine has none.
//!
//! `--down` and `--up` say how fast it may come and go at the most, in KiB a second:
//! nothing, or 0, is as fast as it will.
//!
//! `--tracker-proxy` has trackers asked another way than peers are gone to: through
//! a proxy of their own, written as `--proxy` is, or with `direct` from here though
//! `--proxy` is set. For where trackers cannot be reached from here and peers can.
//!
//! `--proxy` names a proxy (SOCKS5) that everything gone to is gone to through: peers,
//! trackers over HTTP, web seeds. `socks5h://` has the proxy look names up, so that
//! nobody here is asked whose they are; a web seed is then asked by an address only,
//! where a name leads being the proxy's to know. `--proxy-file` reads the same from
//! the first line of a file, for a password that is not to be read off the command. What cannot go through it is not gone to: no
//! peer over uTP, no tracker over UDP. The DHT, the network here and the router are
//! asked as ever, and are for `--no-dht`, `--no-lsd` and `--no-port-forwarding`.
//!
//! `--files` names the files to have, by their numbers in the torrent from 0, and no
//! others are fetched or made: as the `so` of a magnet link does, which is heeded unless
//! `--files` says otherwise. A number the torrent has no file for chooses nothing.
//!
//! The network this machine is on is told that the torrent is here, and listened to for
//! who else on it has the torrent, unless `--no-lsd` or the torrent is private.
//!
//! `bst own make` makes a torrent of a file, or of all the files in a folder by their
//! names (those that begin with a dot only with `--hidden`; nothing a link leads to), and
//! writes it beside where we are as `NAME.torrent`, or to `--out`: never over a file
//! that is there. Pieces are as long as `--piece` says, in KiB and a power of two, or as
//! suits how much there is. The trackers named with `--tracker` stand in for one another;
//! after `--tier` come others, which are asked as well as those before it. With `--v2` it
//! is a torrent of the second version only (BEP 52), which those that know the first
//! alone cannot read; with `--hybrid`, one of both versions at once, which either can.
//!
//! Downloads the torrent into `--downloads` (the folder we are in, if not given; the journal
//! goes in `--state`, or a folder of the user's own that the system keeps for programs), printing how it stands every second, and goes
//! on seeding it until Ctrl-C, when its trackers are told it is leaving. `--check` reads
//! what is in the folder already and takes what is right, where otherwise only the journal
//! in `--state` is believed. `--peer` names a peer to go to besides those trackers give.
//! When nothing is coming, the one reason why is printed.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::Context;
use torrent_core::{
    magnet,
    metainfo::{Limits, Metainfo},
    torrent::Holdup,
};
use torrent_drive::{
    Add, By, Client, Config, DhtConfig, Encryption, Failure, ForwardConfig, LsdConfig, Making, Proxy, ROUTERS, Start,
    Stats, TrackerState, TrackersBy, Transport, Wanted,
};

fn why(holdup: Holdup) -> String {
    match holdup {
        Holdup::NoPeers => "nobody to ask".to_owned(),
        Holdup::NobodyHasIt { pieces } => format!("{pieces} pieces that nobody connected has"),
        Holdup::AllChoking { peers } => format!("{peers} peers have it and none lets us ask"),
        Holdup::PeersSilent { peers } => format!("{peers} peers were asked and have stopped answering"),
        Holdup::Checking { pieces } => format!("{pieces} pieces are being checked"),
    }
}

fn line(stats: &Stats) -> String {
    if !stats.described {
        let how_far = match stats.describing {
            Some((here, of)) => format!("{here} of {of} pieces of it here"),
            None => "nobody has said how long it is".to_owned(),
        };
        return format!("asking what the torrent is: {how_far}  {} peers, {} more known", stats.peers, stats.known);
    }
    // Of what is wanted of it, which is all of it unless files were chosen.
    let here = stats.wanted.saturating_sub(stats.left);
    let percent = if stats.wanted == 0 { 100.0 } else { 100.0 * here as f64 / stats.wanted as f64 };
    let mib = |bytes: f64| bytes / (1024.0 * 1024.0);
    let mut line = format!(
        "{:5.1}%  {}/{} pieces  down {:.2} MiB/s  up {:.2} MiB/s  {} peers ({} hidden, {} over uTP), {} more known",
        percent,
        stats.have,
        stats.pieces,
        mib(stats.down_rate),
        mib(stats.up_rate),
        stats.peers,
        stats.hidden,
        stats.utp,
        stats.known,
    );
    if stats.web_seeds > 0 {
        line.push_str(&format!(", {} web seeds", stats.web_seeds));
    }
    if stats.wasted > 0 {
        line.push_str(&format!("  {:.1} MiB for nothing", mib(stats.wasted as f64)));
    }
    if let Some(holdup) = stats.holdup.filter(|_| !stats.finished) {
        line.push_str(&format!("  nothing comes: {}", why(holdup)));
    }
    line
}

/// `bst own make`: a torrent of what is on the disk.
async fn make(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut making = Making { created_by: Some("BitSpring".to_owned()), ..Making::default() };
    let (mut out, mut path) = (None, None);
    while let Some(arg) = args.next() {
        let mut said = |what: &str| args.next().with_context(|| format!("{arg} needs {what}"));
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(said("a file to write")?)),
            "--piece" => {
                let kib: u32 = said("a number of KiB")?.parse().context("--piece needs a number of KiB")?;
                making.piece_length = kib.checked_mul(1024).context("--piece is more than a piece can be")?;
            }
            // Those named one after another stand in for one another; `--tier`
            // begins others, that are asked as well as those before.
            "--tracker" => {
                let tracker = said("a tracker's address")?;
                match making.trackers.last_mut() {
                    Some(tier) => tier.push(tracker),
                    None => making.trackers.push(vec![tracker]),
                }
            }
            "--tier" => making.trackers.push(Vec::new()),
            "--web-seed" => making.web_seeds.push(said("a web server's address")?),
            "--source" => making.source = Some(said("a word")?),
            "--comment" => making.comment = Some(said("something to say")?),
            "--private" => making.private = true,
            "--hidden" => making.hidden = true,
            "--v2" => making.second_version = true,
            "--hybrid" => making.both_versions = true,
            other if other.starts_with("--") => anyhow::bail!("bst own make does not know {other}"),
            other if path.is_some() => {
                anyhow::bail!("bst own make makes a torrent of one file or folder, and {other} is another")
            }
            other => path = Some(PathBuf::from(other)),
        }
    }
    let path = std::path::absolute(path.context("bst own make needs a file or a folder")?)?;
    // Where it will be written is looked at before everything is read for nothing.
    let named = path.file_name().map(|name| PathBuf::from(format!("{}.torrent", name.to_string_lossy())));
    let out = out.or(named).context("bst own make needs a file or a folder that has a name")?;
    anyhow::ensure!(!out.exists(), "{} is there already, and is not written over", out.display());
    let since_1970 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    making.creation_date = since_1970.ok().and_then(|since| i64::try_from(since.as_secs()).ok());
    // Reading it all may take long: on a thread that may, and said as it goes.
    let reading = tokio::task::spawn_blocking(move || {
        let mut tenth = 0;
        torrent_drive::make(&path, making, |done, of| {
            let now = (done * 10).checked_div(of).unwrap_or(10);
            if now > tenth {
                tenth = now;
                println!("{}% read", now * 10);
            }
            true
        })
    });
    let (bytes, torrent) = reading.await?.context("making the torrent")?;
    let info = &torrent.info;
    // Written whole and made safe beside where it is to be, and then given its name:
    // never over what is there, which is not ours to take the place of, and never
    // half of it under that name.
    let named = out.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let beside = out.with_file_name(format!(".{named}.{}.part", std::process::id()));
    let write = |to: &std::path::Path| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
        std::io::Write::write_all(&mut file, &bytes).and_then(|()| file.sync_all())
    };
    let written = write(&beside).and_then(|()| match std::fs::hard_link(&beside, &out) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            // A disk that gives a file no second name: written where it is to be,
            // and taken away again if not all of it could be.
            write(&out).inspect_err(|error| {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = std::fs::remove_file(&out);
                }
            })
        }
        named => named,
    });
    let _ = std::fs::remove_file(&beside);
    written.with_context(|| format!("writing {}", out.display()))?;
    // Of the files, and not of the filler between them that a torrent of both
    // versions has in its list.
    let mib = info.total_size() as f64 / (1024.0 * 1024.0);
    let files = info.files.iter().filter(|file| !file.padding).count();
    println!(
        "{}: {files} files, {mib:.1} MiB in {} pieces of {} KiB",
        info.name,
        info.piece_count(),
        info.piece_length / 1024
    );
    if let Some(hash) = torrent.info_hash.v1() {
        println!("its hash is {}", torrent_core::ids::to_hex(&hash.0));
    }
    if let Some(hash) = torrent.info_hash.v2() {
        println!("its hash of the second version is {}", torrent_core::ids::to_hex(&hash.0));
    }
    println!("written to {}", out.display());
    Ok(())
}

pub async fn run(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut args = args.by_ref().peekable();
    if args.peek().map(String::as_str) == Some("make") {
        return make(args.skip(1)).await;
    }
    // Where we are, and not a folder of a known name where everybody may write: somebody
    // else's link waiting there would be written through.
    let mut downloads = PathBuf::from(".");
    let mut state = None;
    let mut config = Config::default();
    let (mut start, mut peers, mut file) = (Start::Journal, Vec::<SocketAddr>::new(), None);
    let (mut dht, mut routers) = (true, Vec::new());
    let mut only = None;
    config.lsd = Some(LsdConfig::default());
    config.forward = Some(ForwardConfig::default());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--downloads" => downloads = PathBuf::from(args.next().context("--downloads needs a folder")?),
            "--state" => state = Some(PathBuf::from(args.next().context("--state needs a folder")?)),
            "--port" => {
                let port: u16 =
                    args.next().context("--port needs a number")?.parse().context("--port needs a number")?;
                config.listen.set_port(port);
            }
            "--check" => start = Start::Check,
            "--no-dht" => dht = false,
            "--no-lsd" => config.lsd = None,
            "--no-port-forwarding" => config.forward = None,
            "--no-utp" => config.transport = Transport::Tcp,
            "--no-ipv6" => config.listen6 = None,
            "--down" | "--up" => {
                let kib: u32 = args
                    .next()
                    .and_then(|kib| kib.parse().ok())
                    .with_context(|| format!("{arg} needs a number of KiB a second, or 0 for no limit"))?;
                let rate = torrent_core::limit::Rate::new(kib.saturating_mul(1024));
                if arg == "--down" { config.limits.download = rate } else { config.limits.upload = rate }
            }
            "--files" => {
                let numbers = args.next().context("--files needs the numbers of the files to have, as 0,2")?;
                let numbers: Result<Vec<u32>, _> = numbers.split(',').map(|number| number.trim().parse()).collect();
                only = Some(numbers.context("--files needs the numbers of the files to have, as 0,2")?);
            }
            "--nearby-web-seeds" => config.nearby_web_seeds = true,
            "--local-trackers" => config.local_trackers = true,
            "--every-tracker" => config.tracker_tiers.every_tracker = true,
            "--one-tier" => config.tracker_tiers.every_tier = false,
            "--proxy" | "--proxy-file" => {
                let mut said = args.next().with_context(|| format!("{arg} needs a proxy, as socks5://host:port or http://host:port"))?;
                if arg == "--proxy-file" {
                    let read = std::fs::read_to_string(&said).with_context(|| format!("reading {said}"))?;
                    said = read.lines().next().unwrap_or_default().to_owned();
                }
                let proxy = Proxy::parse(&said).map_err(|error| anyhow::anyhow!("{arg}: {error}"))?;
                config.proxy = Some(proxy);
            }
            "--tracker-proxy" => {
                let said = args.next().context("--tracker-proxy needs a proxy, as socks5://host:port or http://host:port, or direct")?;
                config.trackers_by = match said.as_str() {
                    "direct" => TrackersBy::Directly,
                    proxy => TrackersBy::Proxy(Proxy::parse(proxy).map_err(|error| anyhow::anyhow!("{arg}: {error}"))?),
                };
            }
            "--router" => routers.push(args.next().context("--router needs a node to begin from, as host:port")?),
            "--this-machine" => config.torrent.trust.this_machine = true,
            "--encryption" => {
                config.encryption = match args.next().as_deref() {
                    Some("off") => Encryption::Off,
                    Some("preferred") => Encryption::Preferred,
                    Some("required") => Encryption::Required,
                    _ => anyhow::bail!("--encryption needs one of: off, preferred, required"),
                }
            }
            "--peer" => peers.push(
                args.next()
                    .context("--peer needs an address")?
                    .parse()
                    .context("--peer needs an address, as 10.0.0.1:6881")?,
            ),
            other if other.starts_with("--") => anyhow::bail!("bst own does not know {other}"),
            other => file = Some(other.to_owned()),
        }
    }
    let file = file.context("bst own needs a .torrent file or a magnet link")?;
    // Not among the downloads: a torrent names its own files, and what is kept about it is
    // not to be something it can name.
    let state = match state {
        Some(state) => state,
        None => dirs::data_local_dir()
            .context("no folder of the user's to keep journals in: name one with --state")?
            .join("bitspring")
            .join("own"),
    };
    let (files, state) = (std::path::absolute(&downloads)?, std::path::absolute(state)?);
    let nodes = state.join("dht.nodes");
    // A file that is there is a file, whatever it is called; what is not is a link, or a hash.
    let mut add = if std::path::Path::new(&file).is_file() {
        let bytes = std::fs::read(&file).with_context(|| format!("reading {file}"))?;
        let torrent =
            Metainfo::from_bytes(&bytes, &Limits::default()).with_context(|| format!("{file} is not a torrent"))?;
        Add::new(torrent, files, state)
    } else {
        let magnet = magnet::parse_any(&file)
            .map_err(|error| anyhow::anyhow!("{file} is no file that is there, and no magnet link: {error}"))?;
        Add::magnet(&magnet, files, state)
    };
    if let Some(only) = only {
        add.files = Wanted::Only(only);
    }
    add.start = start;
    add.peers.extend(peers);

    if dht {
        if routers.is_empty() {
            routers = ROUTERS.map(str::to_owned).to_vec();
        }
        let one_per_address = !config.torrent.trust.this_machine;
        config.dht = Some(DhtConfig { routers, state: Some(nodes), one_per_address, ..DhtConfig::default() });
    }
    let (asked, over_ipv6) = (config.lsd.is_some(), config.listen6.is_some());
    let client = Client::start(config).await.context("opening the port peers come to")?;
    println!("peers come to port {}; files go to {}", client.port(), downloads.display());
    if over_ipv6 && !client.ipv6() {
        println!("that port cannot be had over IPv6 here: peers come over IPv4 alone");
    }
    if asked && !client.local_discovery() {
        println!("the network here cannot be told or listened to: peers on it are not found that way");
    }
    // Adding may be as long as reading all the files takes, and the router may have been
    // asked to let peers in by now: whoever stops it then has the router told.
    let added = tokio::select! {
        added = client.add(add) => Some(added),
        _ = tokio::signal::ctrl_c() => None,
    };
    let Some(added) = added else {
        client.close().await;
        return Ok(());
    };
    let handle = match added {
        Ok(handle) => handle,
        // The router may have been asked to let peers in by now: it is told not to.
        Err(error) => {
            client.close().await;
            return Err(error.into());
        }
    };

    let mut trackers = Vec::new();
    let mut searched = None;
    let (mut was_described, mut was_whole) = (false, handle.stats().finished);
    let mut read = false;
    let mut let_in = None;
    let mut seen_at = Vec::new();
    let mut second = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = second.tick() => {}
        }
        let stats = handle.stats();
        // Once: of a torrent named by a link, when what it is has come and its files
        // have been read, which is after it was added.
        if let Some(check) = stats.check.as_ref().filter(|_| !read) {
            read = true;
            let seconds = check.took.as_secs_f64();
            println!("the files were read in {seconds:.1} s: {} of {} pieces are here", check.good, check.pieces);
            if check.lost > 0 {
                let (lost, files) = (check.lost, check.lost_files.len());
                println!(
                    "{lost} pieces that were here are not, in {files} files: those that are wanted are fetched again"
                );
            }
        }
        if client.forwarded() != let_in {
            let_in = client.forwarded();
            match let_in {
                Some(forwarded) => {
                    let how = if forwarded.by == By::NatPmp { "NAT-PMP" } else { "UPnP" };
                    let at = forwarded.address.map_or("its own address".to_owned(), |address| address.to_string());
                    println!("the router lets peers in ({how}): they come to {at}, port {}", forwarded.port);
                }
                None => println!("the router no longer lets peers in"),
            }
            if client.router_hides_its_address() {
                println!(
                    "the router has not said its address: if it is behind another, that one must let the port in too"
                );
            }
        }
        let own = client.own_addresses();
        // Said again when who says it changes, and not each time another peer does.
        let said = |own: &torrent_drive::OwnAddress| (own.ip, own.router, own.tracker, own.itself, own.peers > 0);
        if own.iter().map(said).ne(seen_at.iter().copied()) {
            seen_at = own.iter().map(said).collect();
            for own in &own {
                let peers = match own.peers {
                    0 => None,
                    1 => Some("a peer".to_owned()),
                    peers => Some(format!("{peers} peers")),
                };
                let who = [
                    own.router.then(|| "the router".to_owned()),
                    own.tracker.then(|| "a tracker".to_owned()),
                    peers,
                    own.itself.then(|| "a connection that came back to us".to_owned()),
                ];
                let who: Vec<String> = who.into_iter().flatten().collect();
                let inner = if own.outer() { "" } else { "; not an address of the internet" };
                println!("we are seen at {} (by {}){inner}", own.ip, who.join(", "));
            }
        }
        if let Some(error) = &stats.error {
            println!("stopped: {error}");
            break;
        }
        // When each is asked next is said with how it went, and is no news by itself:
        // but that it is known when, where it was not when how it went was said.
        let how_each_went = |trackers: &[torrent_drive::Tracker]| {
            let said =
                |tracker: &torrent_drive::Tracker| (tracker.url.clone(), tracker.state.clone(), tracker.next.is_some());
            trackers.iter().map(said).collect::<Vec<_>>()
        };
        if how_each_went(&stats.trackers) != how_each_went(&trackers) {
            for tracker in &stats.trackers {
                let again = tracker.next.map(|next| next.saturating_duration_since(std::time::Instant::now()));
                let again = again.map_or(String::new(), |again| format!("; asked again in {} s", again.as_secs()));
                match &tracker.state {
                    TrackerState::NotAsked | TrackerState::Asking => {}
                    TrackerState::Answered { peers, seeders, leechers, warning } => {
                        let count = |count: &Option<u32>| count.map_or("?".to_owned(), |count| count.to_string());
                        println!(
                            "  {} gave {peers} peers ({} seeding, {} downloading){again}",
                            tracker.url,
                            count(seeders),
                            count(leechers)
                        );
                        if let Some(warning) = warning {
                            println!("    and says: {warning}");
                        }
                    }
                    TrackerState::Failed(how, why) => {
                        let how = match how {
                            Failure::NotFound => "was not found",
                            Failure::NotAsked => "was not asked",
                            Failure::Refused => "said no",
                            Failure::Unreached => "did not answer",
                            Failure::NotUnderstood => "answered what no tracker does",
                        };
                        println!("  {} {how}: {why}{again}", tracker.url)
                    }
                }
            }
            trackers = stats.trackers.clone();
        }
        if stats.dht != searched {
            searched = stats.dht;
            if let Some((asked, told)) = searched {
                let known = client.dht_nodes().unwrap_or(0);
                println!("  the DHT: {asked} nodes asked who has it, {told} told that we have; {known} nodes known");
            }
        }
        if stats.described && !was_described {
            was_described = true;
            let name = stats.name.as_deref().unwrap_or("it");
            println!("{name}: {} pieces, {:.1} MiB", stats.pieces, stats.size as f64 / (1024.0 * 1024.0));
            if stats.wanted == 0 && stats.size > 0 {
                println!("none of its files is one of those named: nothing of it is wanted, and nothing is fetched");
            } else if stats.wanted < stats.size {
                println!("of which {:.1} MiB are wanted", stats.wanted as f64 / (1024.0 * 1024.0));
            }
            if was_whole {
                println!(
                    "{}",
                    if stats.have == stats.pieces { "all of it is here" } else { "all that is wanted is here" }
                );
            }
        }
        println!("{}", line(&stats));
        if stats.finished && !was_whole {
            was_whole = true;
            match stats.have == stats.pieces {
                true => println!("all of it is here; seeding until Ctrl-C"),
                false => println!("all that is wanted of it is here; giving what is here until Ctrl-C"),
            }
        }
    }
    println!("telling the trackers, and making what was written safe");
    handle.stop().await;
    client.close().await;
    Ok(())
}
