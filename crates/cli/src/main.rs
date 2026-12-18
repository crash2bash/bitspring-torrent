//! `bst`: the engine from a terminal, for testing it without the app.
//!
//!     bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]
//!         [--alt-limit KIB] [--alt-up-limit KIB] [--alt on|off] [--alt-at HH:MM-HH:MM | off]...
//!         [--seed-ratio R] [--seed-minutes M] [--trackers] [--announce SECS]
//!         [--every-tracker on|off] [--every-tier on|off]
//!         [[--priority low|normal|high] [--own-limit KIB] [--in-order] [--check]
//!          [--files N,N,...] [--tracker URL]... [--web-seed URL]... [--move-to DIR [--take-found]]
//!          MAGNET | URL | FILE.torrent]... [--map] [--web-seeds]
//!
//! Starts the engine, adds the torrents given, and prints the list every second until Ctrl-C.
//! The address printed for a playable file can be opened in a player while it downloads.
//! `--limit`, `--up-limit` and `--active` are the settings over all torrents (speeds in KiB/s,
//! 0 for none; they are saved, as in the app); `--priority`, `--own-limit`, `--in-order` and
//! `--check` are for the torrent that follows them. `--in-order` downloads it from each
//! file's start to its end, where otherwise the pieces the fewest peers have come first.
//! `--super-seed on|off` is for one in the list that has everything: it shows its peers
//! what it has a piece at a time, and does not say it has it all (saved).
//! `--active-seeds N` is how many torrents that have everything seed at once, the rest
//! waiting their turn, and `--active-all N` how many run at once, downloading and seeding
//! together (0 for no such limit; saved).
//! `--alt-limit` and `--alt-up-limit` are the second set of speed limits; `--alt on` and
//! `--alt off` switch to it and back by hand; `--alt-at 23:00-07:00` has the clock switch to
//! it for that stretch of every day (several can be given; `--alt-at off` stops following
//! the clock). Which set holds is printed whenever it changes.
//! `--seed-ratio` and `--seed-minutes` are when a torrent that has everything stops seeding:
//! having given so many times its size, or seeded for so long (0 for no such limit; saved).
//! `--check` reads the files of a torrent that is in the list already and checks them
//! against its hashes again; what that came to is printed when it is done.
//! `--trackers` prints each torrent's trackers whenever something about one changes (it
//! answered, it failed and why); `--tracker URL` adds a tracker to the torrent that follows,
//! new or in the list, and those given one after another are a tier (`--tier` between two
//! begins the next one); `--announce SECS` asks every tracker by hand so long after the
//! start. Of a tier one tracker is asked and the others are in reserve until it fails,
//! unless `--every-tracker on`; every tier is asked, unless `--every-tier off`, which asks
//! only the first that has a tracker answering (both saved).
//! `--create PATH` makes a torrent of a file or a folder, with the `--tracker`s and
//! `--web-seed`s given before it (a `--tier` between trackers begins the next tier), and
//! with `--piece KIB`, `--private`, `--comment TEXT`, `--source TEXT`; `--out FILE` is where
//! the .torrent file is written, and `--seed` adds the torrent to the list to seed from
//! where its files are. With nothing else to do, bst ends when the torrent is made.
//! `--watch DIR` has a folder watched: a .torrent file put there (or a .magnet file of
//! links) is added by itself, in the `--category` given before it, if one was; saved.
//! `--feed URL` adds a feed of torrents (RSS or Atom) and asks it now and then
//! (`--feed-every MIN`, 30 by default); its entries are printed as they come. `--rule WORDS`
//! makes a rule that downloads the entries whose title has all those words (`|` between
//! groups of them is "or", `*` any letters), but none of `--rule-not WORDS` given before
//! it, each episode once with `--episodes` before it, in the `--category` given before it.
//! Feeds and rules are saved; what the rules add is printed.
//! `--category NAME` puts the torrent that follows in a category and `--tag NAME` puts a
//! tag on it; both are printed after its name.
//! `--web-seed URL` adds a web seed (a server that has the torrent's files) to the torrent
//! that follows; `--web-seeds` prints each torrent's web seeds whenever something about one
//! changes (it gave, it failed and why).
//! `--move-to DIR` moves the files of the torrent that follows into another folder, where it
//! goes on as it was; what that came to is printed when it is done. Files of its names
//! that are in that folder already, where its own are not where it had them, stop the move
//! unless `--take-found` says they are its own.
//! `--files 0,2` chooses the files to download, by their numbers in the list printed for
//! the torrent, for one being added or one in the list. `--map` prints each torrent's piece
//! maps when they change: of what is chosen (the list's), and of the whole torrent (the
//! details'), where `·` is what nobody asked for.
//! `--ip-filter FILE` names a list of addresses to have nothing to do with (a blocklist, as
//! PeerGuardian or eMule wrote them, or a range to a line), `--ip-filter off` none; `--ban
//! ADDR` keeps an address, a range (`1.2.3.4-1.2.3.9`) or a network (`1.2.3.0/24`) out by
//! hand and `--unban ADDR` lets it in again (all saved). How many ranges are kept out is
//! printed at the start. `--encryption preferred|required|off` is whether what goes
//! between peers and us is hidden (saved).
//! `--anonymous on|off` is whether the engine keeps to itself what client it is (saved).
//! `--seed-idle-minutes M` is for how long a torrent seeds with nothing going to anybody
//! before it has seeded enough (0 for no such limit), and `--seeded-then
//! stop|remove|remove-files|super-seed` what becomes of one that has seeded enough: it is
//! stopped, taken off the list, taken off the list and its files off the disk, or goes on
//! showing what it has a piece at a time (both saved).
//! `--preallocate on|off` is whether all a file will be long is set aside on its disk when
//! the first of it is written (saved).
//! `--mark-unfinished on|off` is whether a file that is not all here yet goes by its name
//! with `.!bst` after it, and by its own once the last of it is written (saved).
//! `--slow-free on|off` is whether a torrent that runs and hardly moves (under 2 KiB/s
//! for a minute) takes no place among those that download or seed at once (saved).
//! All of these hold from before the first torrent of the list has to do with anybody.
//! `--connections N` is how many peers all the torrents have together and `--upload-slots
//! N` to how many peers of one torrent pieces are given at once (0 for the engine's own
//! number of either; saved). `--upload-slots-all N` is to how many peers of all the
//! torrents together pieces are given at once (0 for no such limit; saved), and `--dscp
//! N|off` the class all that goes between us and peers is marked with, 0 to 63 (saved).
//! `--trackers-for-new URL[,URL…]|none` are trackers every torrent added from now on is
//! given besides its own, each in a tier of its own (a private torrent is given none), and
//! `--skip-names NAME[,NAME…]|none` the names of files that are not fetched unless asked
//! for, with `*` and `?` in them for any letters and any one (`*.lnk,*.url,Thumbs.db`): both saved.
//! `--proxy URL|none` is a proxy everything gone to is gone to through
//! (`socks5://[name:password@]host:port`, or `http://…` for one of the web), and
//! `--proxy-trackers URL|direct|same` how trackers, feeds and the addresses of .torrent
//! files are asked where that is another way: through a proxy of their own, from here,
//! or as the rest (both saved).
//! The addresses the world sees us at (from the router, trackers, peers, or a connection
//! that reached us ourselves) are printed whenever they change, with how many peers were
//! not connected to as they were us.
//!
//! `bst own ...` runs one torrent on the driver of our own engine alone, with none of the
//! app's layer over it: see `own.rs`.

mod own;

use std::{collections::HashMap, path::PathBuf, time::Duration};

use anyhow::Context;
use torrent_engine::{AddOptions, AddSource, Engine, NewTorrent, Paths, Priority, SeededThen, Span, TorrentState, TrackerEntry, TrackerStatus};

/// A torrent to add or to find in the list, with what was asked for it.
struct Source {
    what: String,
    priority: Priority,
    own_limit: Option<u32>,
    in_order: bool,
    super_seed: Option<bool>,
    check: bool,
    trackers: Vec<String>,
    move_to: Option<String>,
    take_found: bool,
    files: Option<Vec<usize>>,
    web_seeds: Vec<String>,
    category: Option<String>,
    tags: Vec<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();

    if std::env::args().nth(1).as_deref() == Some("own") {
        return own::run(std::env::args().skip(2)).await;
    }

    let mut state = std::env::temp_dir().join("bst-state");
    let mut downloads = std::env::temp_dir().join("bst-downloads");
    let mut sources: Vec<Source> = Vec::new();
    let (mut priority, mut own_limit, mut in_order, mut check) = (Priority::Normal, None, false, false);
    let mut super_seed = None;
    let mut trackers: Vec<String> = Vec::new();
    let mut move_to: Option<String> = None;
    let mut take_found = false;
    let mut files: Option<Vec<usize>> = None;
    let mut show_map = false;
    let mut web_seeds: Vec<String> = Vec::new();
    let mut show_web_seeds = false;
    // Torrents to make, and what was said of the one to come.
    let mut creates: Vec<NewTorrent> = Vec::new();
    let mut new = NewTorrent::default();
    let mut watch: Vec<torrent_engine::WatchFolder> = Vec::new();
    let (mut feeds, mut rules, mut feed_every, mut rule_not, mut episodes): (Vec<String>, Vec<torrent_engine::FeedRule>, Option<u32>, String, bool) = (Vec::new(), Vec::new(), None, String::new(), false);
    let mut category: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let (mut show_trackers, mut announce_after) = (false, None);
    let (mut every_tracker, mut every_tier): (Option<bool>, Option<bool>) = (None, None);
    let on_off = |v: Option<String>, what: &str| -> anyhow::Result<bool> {
        match v.as_deref() {
            Some("on") => Ok(true),
            Some("off") => Ok(false),
            _ => anyhow::bail!("{what} needs on or off"),
        }
    };
    let (mut limit, mut up_limit, mut active) = (None, None, None);
    let (mut seed_ratio, mut seed_minutes) = (None, None);
    let (mut seed_idle_minutes, mut seeded_then) = (None, None);
    let (mut ip_filter, mut ban, mut unban, mut encryption) = (None, Vec::new(), Vec::new(), None);
    let (mut connections, mut upload_slots): (Option<usize>, Option<usize>) = (None, None);
    let (mut upload_slots_all, mut dscp): (Option<usize>, Option<Option<u8>>) = (None, None);
    let (mut trackers_for_new, mut skip_names): (Option<Vec<String>>, Option<Vec<String>>) = (None, None);
    let (mut proxy, mut proxy_trackers): (Option<Option<String>>, Option<Option<String>>) = (None, None);
    let (mut active_seeds, mut active_all): (Option<usize>, Option<usize>) = (None, None);
    let mut anonymous = None;
    let mut slow_free = None;
    let mut preallocate = None;
    let mut mark_unfinished = None;
    let (mut alt_limit, mut alt_up_limit, mut alt, mut alt_at): (_, _, Option<bool>, Option<Vec<Span>>) = (None, None, None, None);
    let kib = |v: Option<String>, what: &str| -> anyhow::Result<u32> {
        Ok(v.with_context(|| format!("{what} needs a number of KiB/s"))?.parse::<u32>().with_context(|| format!("{what} needs a number of KiB/s"))? * 1024)
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--state" => state = PathBuf::from(args.next().context("--state needs a folder")?),
            "--downloads" => downloads = PathBuf::from(args.next().context("--downloads needs a folder")?),
            "--limit" => limit = Some(kib(args.next(), "--limit")?),
            "--up-limit" => up_limit = Some(kib(args.next(), "--up-limit")?),
            "--alt-limit" => alt_limit = Some(kib(args.next(), "--alt-limit")?),
            "--alt-up-limit" => alt_up_limit = Some(kib(args.next(), "--alt-up-limit")?),
            "--alt" => {
                alt = Some(match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => anyhow::bail!("--alt needs on or off"),
                })
            }
            "--alt-at" => match args.next().context("--alt-at needs a stretch of the day, as 23:00-07:00, or off")?.as_str() {
                "off" => alt_at = Some(Vec::new()),
                stretch => alt_at.get_or_insert_default().push(span(stretch)?),
            },
            "--active" => active = Some(args.next().context("--active needs a number")?.parse::<usize>().context("--active needs a number")?),
            "--own-limit" => own_limit = Some(kib(args.next(), "--own-limit")?),
            "--seed-ratio" => seed_ratio = Some(args.next().context("--seed-ratio needs a number")?.parse::<f32>().context("--seed-ratio needs a number")?),
            "--seed-idle-minutes" => seed_idle_minutes = Some(args.next().context("--seed-idle-minutes needs a number")?.parse::<u32>().context("--seed-idle-minutes needs a number")?),
            "--seeded-then" => {
                seeded_then = Some(match args.next().as_deref() {
                    Some("stop") => SeededThen::Stop,
                    Some("remove") => SeededThen::Remove,
                    Some("remove-files") => SeededThen::RemoveWithFiles,
                    Some("super-seed") => SeededThen::SuperSeed,
                    _ => anyhow::bail!("--seeded-then needs stop, remove, remove-files or super-seed"),
                })
            }
            "--seed-minutes" => seed_minutes = Some(args.next().context("--seed-minutes needs a number")?.parse::<u32>().context("--seed-minutes needs a number")?),
            "--ip-filter" => {
                let file = args.next().context("--ip-filter needs a file, or off")?;
                ip_filter = Some(if file == "off" { None } else { Some(std::path::absolute(file)?) });
            }
            "--ban" => ban.push(args.next().context("--ban needs an address, a range or a network")?),
            "--unban" => unban.push(args.next().context("--unban needs an address, a range or a network")?),
            "--encryption" => {
                encryption = Some(match args.next().as_deref() {
                    Some("preferred") => torrent_engine::Hiding::Preferred,
                    Some("required") => torrent_engine::Hiding::Required,
                    Some("off") => torrent_engine::Hiding::Off,
                    _ => anyhow::bail!("--encryption needs preferred, required or off"),
                });
            }
            "--active-seeds" => active_seeds = Some(args.next().context("--active-seeds needs a number")?.parse().context("--active-seeds needs a number")?),
            "--active-all" => active_all = Some(args.next().context("--active-all needs a number")?.parse().context("--active-all needs a number")?),
            "--anonymous" => anonymous = Some(on_off(args.next(), "--anonymous")?),
            "--preallocate" => preallocate = Some(on_off(args.next(), "--preallocate")?),
            "--mark-unfinished" => mark_unfinished = Some(on_off(args.next(), "--mark-unfinished")?),
            "--slow-free" => slow_free = Some(on_off(args.next(), "--slow-free")?),
            "--connections" => connections = Some(args.next().context("--connections needs a number")?.parse().context("--connections needs a number")?),
            "--upload-slots" => upload_slots = Some(args.next().context("--upload-slots needs a number")?.parse().context("--upload-slots needs a number")?),
            "--upload-slots-all" => upload_slots_all = Some(args.next().context("--upload-slots-all needs a number")?.parse().context("--upload-slots-all needs a number")?),
            "--dscp" => {
                let said = args.next().context("--dscp needs a class from 0 to 63, or off")?;
                dscp = Some(match said.as_str() {
                    "off" => None,
                    class => Some(class.parse().ok().filter(|class| *class <= 63).context("--dscp needs a class from 0 to 63, or off")?),
                });
            }
            "--proxy" | "--proxy-trackers" => {
                let said = args.next().with_context(|| format!("{a} needs a proxy, as socks5://host:port or http://host:port"))?;
                // Whether it is one that can be gone through is said when the engine starts.
                let said = (!matches!(said.as_str(), "none" | "same")).then_some(said);
                match a.as_str() {
                    "--proxy" => proxy = Some(said),
                    _ => proxy_trackers = Some(said),
                }
            }
            "--trackers-for-new" | "--skip-names" => {
                let said = args.next().with_context(|| format!("{a} needs a list with commas between, or none"))?;
                let list: Vec<String> = said.split(',').map(str::trim).filter(|one| !one.is_empty() && *one != "none").map(str::to_owned).collect();
                match a.as_str() {
                    // Each in a tier of its own: an empty line between them.
                    "--trackers-for-new" => trackers_for_new = Some(list.into_iter().flat_map(|url| [url, String::new()]).collect()),
                    _ => skip_names = Some(list),
                }
            }
            "--trackers" => show_trackers = true,
            "--every-tracker" => every_tracker = Some(on_off(args.next(), "--every-tracker")?),
            "--every-tier" => every_tier = Some(on_off(args.next(), "--every-tier")?),
            "--announce" => announce_after = Some(args.next().context("--announce needs a number of seconds")?.parse::<u64>().context("--announce needs a number of seconds")?),
            "--web-seed" => web_seeds.push(args.next().context("--web-seed needs an address")?),
            "--web-seeds" => show_web_seeds = true,
            "--piece" => new.piece_length = Some(kib(args.next(), "--piece")?),
            "--private" => new.private = true,
            "--comment" => new.comment = Some(args.next().context("--comment needs a text")?),
            "--source" => new.source = Some(args.next().context("--source needs a word")?),
            "--out" => new.save_to = Some(std::path::absolute(args.next().context("--out needs a file")?)?.to_string_lossy().into_owned()),
            "--seed" => new.seed = true,
            // An empty line between trackers begins the next tier.
            "--tier" => trackers.push(String::new()),
            "--create" => {
                let path = std::path::absolute(args.next().context("--create needs a file or a folder")?)?;
                creates.push(NewTorrent { path: path.to_string_lossy().into_owned(), trackers: std::mem::take(&mut trackers), web_seeds: std::mem::take(&mut web_seeds), ..std::mem::take(&mut new) });
            }
            "--watch" => watch.push(torrent_engine::WatchFolder { folder: std::path::absolute(args.next().context("--watch needs a folder")?)?, category: category.take() }),
            "--feed" => feeds.push(args.next().context("--feed needs an address")?),
            "--feed-every" => feed_every = Some(args.next().context("--feed-every needs minutes")?.parse().context("--feed-every needs minutes")?),
            "--rule-not" => rule_not = args.next().context("--rule-not needs words")?,
            "--episodes" => episodes = true,
            "--rule" => rules.push(torrent_engine::FeedRule {
                name: format!("bst {}", rules.len() + 1),
                must: args.next().context("--rule needs words")?,
                must_not: std::mem::take(&mut rule_not),
                once_per_episode: std::mem::take(&mut episodes),
                category: category.take(),
                ..Default::default()
            }),
            "--category" => category = Some(args.next().context("--category needs a name")?),
            "--tag" => tags.push(args.next().context("--tag needs a name")?),
            "--tracker" => trackers.push(args.next().context("--tracker needs an address")?),
            "--move-to" => move_to = Some(args.next().context("--move-to needs a folder")?),
            "--take-found" => take_found = true,
            "--map" => show_map = true,
            "--files" => {
                let list = args.next().context("--files needs numbers, as 0,2")?;
                files = Some(list.split(',').map(|n| n.trim().parse()).collect::<Result<_, _>>().context("--files needs numbers, as 0,2")?);
            }
            "--in-order" => in_order = true,
            "--super-seed" => super_seed = Some(on_off(args.next(), "--super-seed")?),
            "--check" => check = true,
            "--priority" => {
                priority = match args.next().as_deref() {
                    Some("low") => Priority::Low,
                    Some("normal") => Priority::Normal,
                    Some("high") => Priority::High,
                    _ => anyhow::bail!("--priority is low, normal or high"),
                }
            }
            "-h" | "--help" => {
                println!(
                    "bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]\n    [--seed-ratio R] [--seed-minutes M] [--trackers] [--announce SECS]\n    [[--priority low|normal|high] [--own-limit KIB] [--in-order] [--check]\n     [--tracker URL]... [--move-to DIR [--take-found]] MAGNET | URL | FILE.torrent]..."
                );
                return Ok(());
            }
            _ => sources.push(Source {
                what: a,
                priority: std::mem::take(&mut priority),
                own_limit: own_limit.take(),
                in_order: std::mem::take(&mut in_order),
                super_seed: super_seed.take(),
                check: std::mem::take(&mut check),
                trackers: std::mem::take(&mut trackers),
                move_to: move_to.take(),
                take_found: std::mem::take(&mut take_found),
                files: files.take(),
                web_seeds: std::mem::take(&mut web_seeds),
                category: category.take(),
                tags: std::mem::take(&mut tags),
            }),
        }
    }

    // What is to hold before the first torrent of the list has to do with anybody is
    // set before the engine starts: who is kept out, and how the engine goes about.
    for said in ban.iter().chain(&unban) {
        torrent_core::kept_out::range(said).with_context(|| format!("not an address, a range of them or a network: {said}"))?;
    }
    let engine = Engine::start_having(Paths { state, default_downloads: downloads }, |settings| {
        if let Some(file) = ip_filter {
            settings.ip_filter = file;
        }
        if let Some(hiding) = encryption {
            settings.encryption = hiding;
        }
        if let Some(minutes) = seed_idle_minutes {
            settings.seed_idle_minutes = Some(minutes).filter(|&minutes| minutes > 0);
        }
        if let Some(then) = seeded_then {
            settings.seeded_then = then;
        }
        if let Some(on) = preallocate {
            settings.preallocate = on;
        }
        if let Some(on) = mark_unfinished {
            settings.mark_unfinished = on;
        }
        if let Some(on) = slow_free {
            settings.slow = on.then(|| settings.slow.unwrap_or_default());
        }
        if let Some(on) = anonymous {
            settings.anonymous = on;
        }
        if let Some(n) = active_seeds {
            settings.active_uploads = Some(n).filter(|&n| n > 0);
        }
        if let Some(n) = active_all {
            settings.active_torrents = Some(n).filter(|&n| n > 0);
        }
        if let Some(most) = connections {
            settings.connections = Some(most).filter(|&most| most > 0);
        }
        if let Some(slots) = upload_slots {
            settings.upload_slots = Some(slots).filter(|&slots| slots > 0);
        }
        if let Some(slots) = upload_slots_all {
            settings.upload_slots_all = Some(slots).filter(|&slots| slots > 0);
        }
        if let Some(class) = dscp {
            settings.dscp = class;
        }
        if let Some(trackers) = trackers_for_new {
            settings.trackers_for_new = trackers;
        }
        if let Some(proxy) = proxy {
            settings.proxy = proxy;
        }
        if let Some(proxy) = proxy_trackers {
            settings.proxy_trackers = proxy;
        }
        if let Some(names) = skip_names {
            settings.skipped_names = names;
        }
        let range = torrent_core::kept_out::range;
        settings.banned.retain(|kept| !unban.iter().any(|said| range(said) == range(kept)));
        for said in ban {
            if !settings.banned.iter().any(|kept| range(kept) == range(&said)) {
                settings.banned.push(said);
            }
        }
    })
    .await?;
    let mut settings = engine.settings();
    println!("saving to {}", settings.download_folder.display());
    if limit.is_some() || up_limit.is_some() || active.is_some() || seed_ratio.is_some() || seed_minutes.is_some() || alt_limit.is_some() || alt_up_limit.is_some() || alt_at.is_some() || every_tracker.is_some() || every_tier.is_some() {
        if let Some(on) = every_tracker {
            settings.announce_every_tracker = on;
        }
        if let Some(on) = every_tier {
            settings.announce_every_tier = on;
        }
        if let Some(l) = alt_limit {
            settings.alt_download_limit = Some(l).filter(|&l| l > 0);
        }
        if let Some(l) = alt_up_limit {
            settings.alt_upload_limit = Some(l).filter(|&l| l > 0);
        }
        if let Some(spans) = alt_at {
            settings.alt_schedule.on = !spans.is_empty();
            if !spans.is_empty() {
                settings.alt_schedule.spans = spans;
            }
        }
        if let Some(r) = seed_ratio {
            settings.seed_ratio = Some(r).filter(|&r| r > 0.0);
        }
        if let Some(m) = seed_minutes {
            settings.seed_minutes = Some(m).filter(|&m| m > 0);
        }
        if let Some(l) = limit {
            settings.download_limit = Some(l).filter(|&l| l > 0);
        }
        if let Some(l) = up_limit {
            settings.upload_limit = Some(l).filter(|&l| l > 0);
        }
        if let Some(n) = active {
            settings.active_downloads = Some(n).filter(|&n| n > 0);
        }
        engine.update_settings(settings)?;
    }
    if let Some(second) = alt {
        engine.set_alt_limits(second)?;
    }
    let session = engine.snapshot().session;
    if session.kept_out > 0 || session.ip_filter_failed.is_some() {
        let unread = match session.ip_filter_lines_unread {
            0 => String::new(),
            lines => format!(" ({lines} line(s) of the list were not read)"),
        };
        let failed = session.ip_filter_failed.map(|why| format!("; the list: {why}")).unwrap_or_default();
        println!("{} range(s) of addresses are kept out{unread}{failed}", session.kept_out);
    }
    if !watch.is_empty() {
        let mut settings = engine.settings();
        settings.watch.extend(watch);
        engine.update_settings(settings)?;
        for w in &engine.settings().watch {
            println!("watching {}{}", w.folder.display(), w.category.as_deref().map(|c| format!(" (category {c})")).unwrap_or_default());
        }
    }

    let show_feeds = !feeds.is_empty() || !rules.is_empty();
    if let Some(every) = feed_every {
        let auto = engine.feeds().auto;
        engine.set_feed_options(every, auto)?;
    }
    for rule in rules {
        let name = rule.name.clone();
        // Made anew each run: it takes what comes from now on.
        let _ = engine.remove_rule(&name);
        engine.save_rule(rule, None)?;
        let rule = engine.feeds().rules.into_iter().find(|r| r.name == name).context("the rule just made")?;
        let now: Vec<String> = engine.match_rule(&rule)?.into_iter().map(|m| m.title).collect();
        println!("rule \"{name}\": what a title must have: \"{}\", must not: \"{}\"; it would match {} entr(y/ies) there now", rule.must, rule.must_not, now.len());
    }
    for url in feeds {
        match engine.add_feed(&url).await {
            Ok(()) => {}
            Err(e) => println!("feed {url}: {e:#}"),
        }
    }
    let mut feeds_told: HashMap<String, (usize, Option<String>)> = HashMap::new();
    let mut items_told: std::collections::HashSet<String> = std::collections::HashSet::new();

    let only_making = !creates.is_empty() && sources.is_empty() && creates.iter().all(|c| !c.seed);
    for new in creates {
        let measured = engine.measure_source(&new.path)?;
        println!("making a torrent of {} ({}, {} file(s))", measured.name, size(measured.total_bytes), measured.files);
        let started = std::time::Instant::now();
        let making = engine.create_torrent(new);
        tokio::pin!(making);
        let made = loop {
            tokio::select! {
                made = &mut making => break made?,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {
                    if let Some(p) = engine.creating() {
                        println!("  hashed {} of {}", size(p.hashed_bytes), size(p.total_bytes));
                    }
                }
            }
        };
        let secs = started.elapsed().as_secs_f64();
        println!(
            "made {} in {secs:.1} s ({}/s): {} piece(s) of {}{}{}",
            made.id,
            size((made.total_bytes as f64 / secs.max(0.001)) as u64),
            made.pieces,
            size(made.piece_length.into()),
            made.saved_to.as_deref().map(|f| format!(", written to {f}")).unwrap_or_default(),
            if made.seeding { ", seeding" } else { "" },
        );
        println!("{}", made.magnet);
    }
    if only_making {
        engine.shutdown().await;
        return Ok(());
    }

    for Source { what: s, priority, own_limit, in_order, super_seed, check, trackers, move_to, take_found, files, web_seeds, category, tags } in sources {
        // One that is in the list is not looked for again: it is checked, or left as it is.
        if let Some(id) = listed(&engine, &s) {
            engine.set_priority(&id, priority)?;
            engine.set_in_order(&id, in_order)?;
            if let Some(on) = super_seed {
                engine.set_super_seed(&id, on).await?;
            }
            if let Some(files) = files {
                engine.set_files(&id, files).await?;
            }
            if !trackers.is_empty() {
                println!("{} tracker(s) added to {id}", engine.add_trackers(&id, &trackers).await?);
            }
            if !web_seeds.is_empty() {
                println!("{} web seed(s) added to {id}", engine.add_web_seeds(&id, &web_seeds).await?);
            }
            if category.is_some() {
                engine.set_category(std::slice::from_ref(&id), category.as_deref())?;
            }
            if !tags.is_empty() {
                engine.set_tags(std::slice::from_ref(&id), &tags, &[])?;
            }
            if let Some(folder) = &move_to {
                move_files(&engine, &id, folder, take_found).await;
            }
            if check {
                // The engine may be looking at the files itself, having just started.
                while engine.snapshot().torrents.iter().any(|t| t.id == id && t.state == TorrentState::Checking) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                engine.recheck(&id).await?;
                println!("checking the files of {id}");
            } else {
                println!("{id} is in the list already");
            }
            continue;
        }
        if check {
            println!("--check: not in the list yet; its files are checked as it is added");
        }
        let source = match std::fs::read(&s) {
            Ok(bytes) => AddSource::File(bytes),
            Err(_) => AddSource::Link(s),
        };
        println!("looking for the torrent's description...");
        let preview = engine.preview(source).await?;
        println!("{} ({}, {} files)", preview.name, size(preview.total_bytes), preview.files.len());
        for f in preview.files.iter().take(20) {
            println!("  {:>3}  {:>10}  {}", f.index, size(f.length), f.path);
        }
        if preview.files.len() > 20 {
            println!("  ... and {} more", preview.files.len() - 20);
        }
        // A terminal has nobody to ask twice: files already there are continued, and said so.
        if !preview.existing_files.is_empty() {
            println!("continuing {} file(s) already in {}", preview.existing_files.len(), preview.output_folder);
        }
        let added = engine.add(AddSource::Previewed(preview.id), AddOptions { over_existing: true, in_order, only_files: files, category, tags, ..Default::default() }).await?;
        if added.already_present {
            println!("already in the list");
        }
        engine.set_priority(&added.id, priority)?;
        if !trackers.is_empty() {
            println!("{} tracker(s) added", engine.add_trackers(&added.id, &trackers).await?);
        }
        if !web_seeds.is_empty() {
            println!("{} web seed(s) added", engine.add_web_seeds(&added.id, &web_seeds).await?);
        }
        if let Some(folder) = &move_to {
            move_files(&engine, &added.id, folder, take_found).await;
        }
        if own_limit.is_some() {
            engine.set_torrent_limits(&added.id, own_limit, None)?;
        }
        if let Some(file) = preview.play_file
            && let Some(url) = engine.stream_url(&added.id, file)?
        {
            println!("play: {url}");
        }
    }

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    // The checks already told of, torrent by torrent, by when they ended.
    let mut told: HashMap<String, u64> = HashMap::new();
    // The trackers as they were last printed, torrent by torrent.
    let mut trackers_told: HashMap<String, Vec<TrackerEntry>> = HashMap::new();
    // Which set of speed limits held when that was last printed.
    let mut set_told: Option<bool> = None;
    // The web seeds as they were last printed, torrent by torrent.
    let mut web_seeds_told: HashMap<String, Vec<torrent_engine::WebSeedEntry>> = HashMap::new();
    // The maps as they were last printed.
    let mut maps_told: HashMap<String, (String, String)> = HashMap::new();
    // Our own addresses as they were last printed, and how many peers were passed over.
    let mut own_told = (String::new(), 0u64, false);
    let started = std::time::Instant::now();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = tokio::signal::ctrl_c() => break,
        }
        let snap = engine.snapshot();
        if announce_after.is_some_and(|secs| started.elapsed() >= Duration::from_secs(secs)) {
            announce_after = None;
            for t in &snap.torrents {
                println!("asked by hand: {} tracker(s) of {} will be asked", engine.announce(&t.id, None).await?, t.name);
            }
        }
        for notice in engine.take_notices() {
            match notice {
                torrent_engine::Notice::WatchAdded { file, name } => println!("from a watched folder: {file} added as {name}"),
                torrent_engine::Notice::WatchFailed { file, why } => println!("from a watched folder: {file} not added: {why}"),
                torrent_engine::Notice::FeedAdded { rule, title } => println!("rule \"{rule}\" added \"{title}\""),
                torrent_engine::Notice::FeedFailed { rule, title, why } => println!("rule \"{rule}\" could not add \"{title}\": {why}"),
            }
        }
        if show_feeds {
            for feed in engine.feeds().feeds {
                let state = (feed.items.len(), feed.error.clone());
                if feeds_told.get(&feed.url) != Some(&state) {
                    match &feed.error {
                        Some(e) => println!("feed {} ({}): {e}", feed.name, feed.url),
                        None => println!("feed {} ({}): {} entr(y/ies)", feed.name, feed.url, feed.items.len()),
                    }
                    feeds_told.insert(feed.url.clone(), state);
                }
                for item in feed.items.iter().rev().filter(|i| items_told.insert(format!("{}\n{}", feed.url, i.id))) {
                    println!(
                        "  {} {}{}{}",
                        if item.first_look { "·" } else { "+" },
                        item.title,
                        item.size.map(|n| format!(" ({})", size(n))).unwrap_or_default(),
                        item.torrent.as_deref().map(|t| format!("  {}", &t[..t.len().min(70)])).unwrap_or_else(|| "  (nothing to add)".to_owned()),
                    );
                }
            }
        }
        let s = &snap.session;
        let own = own_line(&s.own_addresses);
        if !own.is_empty() && (own.as_str(), s.peers_passed_over, s.provider_nat) != (own_told.0.as_str(), own_told.1, own_told.2) {
            println!(
                "seen from outside at {own}; {} peer(s) passed over as ourselves{}",
                s.peers_passed_over,
                if s.provider_nat { "; the router is behind another NAT (a provider's): nobody can connect to us from outside" } else { "" },
            );
            own_told = (own, s.peers_passed_over, s.provider_nat);
        }
        if (s.alt_limits || s.alt_switch_at.is_some() || set_told.is_some()) && set_told != Some(s.alt_limits) {
            set_told = Some(s.alt_limits);
            let limit = |l: Option<u32>| l.map_or("no limit".to_owned(), |l| format!("{}/s", size(l.into())));
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            println!(
                "the {} set of speed limits holds: ↓ {}, ↑ {}{}",
                if s.alt_limits { "second" } else { "usual" },
                limit(s.download_limit),
                limit(s.upload_limit),
                s.alt_switch_at.map(|at| format!("; the clock switches in {} min", at.saturating_sub(now).div_ceil(60))).unwrap_or_default(),
            );
        }
        for t in &snap.torrents {
            if show_trackers && let Ok(details) = engine.details(&t.id).await {
                // When each is asked next changes every second; that is printed, not waited for.
                let still = |rows: &[TrackerEntry]| rows.iter().cloned().map(|r| TrackerEntry { next_in_secs: None, ..r }).collect::<Vec<_>>();
                if trackers_told.get(&t.id).is_none_or(|was| still(was) != still(&details.trackers)) {
                    println!("trackers of {}{}:", t.name, if details.private { " (a private torrent)" } else { "" });
                    for r in &details.trackers {
                        println!("  {}", tracker_line(r));
                    }
                    trackers_told.insert(t.id.clone(), details.trackers);
                }
            }
            if show_web_seeds && let Ok(details) = engine.details(&t.id).await {
                // What each has given grows all the time; that is printed, not waited for.
                let still = |rows: &[torrent_engine::WebSeedEntry]| rows.iter().cloned().map(|r| torrent_engine::WebSeedEntry { downloaded_bytes: 0, ..r }).collect::<Vec<_>>();
                if web_seeds_told.get(&t.id).is_none_or(|was| still(was) != still(&details.web_seeds)) {
                    println!("web seeds of {}:{}", t.name, if details.web_seeds.is_empty() { " none" } else { "" });
                    for r in &details.web_seeds {
                        println!("  {:<12} {:>10}  {}{}", format!("{:?}", r.status).to_lowercase(), size(r.downloaded_bytes), r.url, r.message.as_deref().map(|m| format!("  ({m})")).unwrap_or_default());
                    }
                    web_seeds_told.insert(t.id.clone(), details.web_seeds);
                }
            }
            if show_map && let Ok(details) = engine.details(&t.id).await {
                let chosen = map_line(&t.pieces, &[], 1);
                let whole = map_line(&details.pieces, &details.pieces_chosen, 5);
                if maps_told.get(&t.id).is_none_or(|(a, b)| *a != chosen || *b != whole) {
                    println!("chosen {chosen}\nwhole  {whole}");
                    maps_told.insert(t.id.clone(), (chosen, whole));
                }
            }
            if let Some(c) = &t.check
                && told.insert(t.id.clone(), c.finished_at) != Some(c.finished_at)
            {
                let secs = c.took_ms as f64 / 1000.0;
                let rate = (c.checked_bytes * 1000).checked_div(c.took_ms).unwrap_or(0);
                println!(
                    "checked {} in {secs:.1} s ({}/s): {} of {} pieces are there{}{}",
                    size(c.checked_bytes),
                    size(rate),
                    c.good_pieces,
                    c.total_pieces,
                    if c.lost_pieces > 0 {
                        format!(
                            "; {} ({}) that were downloaded are damaged or gone, in {} file(s): {}{}",
                            c.lost_pieces,
                            size(c.lost_bytes),
                            c.lost_files,
                            c.lost_names.join(", "),
                            if c.lost_files > c.lost_names.len() { ", ..." } else { "" }
                        )
                    } else if c.asked {
                        "; nothing is damaged".to_owned()
                    } else {
                        String::new()
                    },
                    if c.found_pieces > 0 { format!("; {} ({}) were not known to be there", c.found_pieces, size(c.found_bytes)) } else { String::new() },
                );
            }
            let percent = if t.total_bytes > 0 { t.progress_bytes as f64 / t.total_bytes as f64 * 100.0 } else { 0.0 };
            let state = match t.state {
                TorrentState::Checking => "checking",
                TorrentState::Downloading => "downloading",
                TorrentState::Seeding => "seeding",
                TorrentState::Queued => "queued",
                TorrentState::Paused => "paused",
                TorrentState::Completed => "completed",
                TorrentState::Moving => "moving",
                TorrentState::Error => "error",
            };
            // What holds it: its part of a divided speed, or else its own limit.
            let held = match (t.download_share, t.download_limit) {
                (Some(share), _) => format!("share {:>10}/s", size(share)),
                (None, Some(own)) => format!("limit {:>10}/s", size(own.into())),
                (None, None) => " ".repeat(18),
            };
            println!(
                "{state:<11} {percent:5.1}%  ↓ {:>10}/s  {held}  ↑ {:>10}/s  given {:>10} seeded {:>5} s{}  peers {:>3}/{:<4} {:<6} {}{}{}",
                size(t.download_speed),
                size(t.upload_speed),
                size(t.uploaded_bytes),
                t.seeded_secs,
                if t.seeded_enough { " (enough)" } else { "" },
                t.peers_connected,
                t.peers_seen,
                format!("{:?}", t.priority).to_lowercase(),
                if t.in_order { "in order  " } else { "" },
                match (&t.category, t.tags.is_empty()) {
                    (None, true) => t.name.clone(),
                    (category, _) => format!("{} [{}{}{}]", t.name, category.as_deref().unwrap_or(""), if category.is_some() && !t.tags.is_empty() { "; " } else { "" }, t.tags.join(", ")),
                },
                t.error.as_deref().map(|e| format!("  ({e})")).unwrap_or_default(),
            );
        }
        if snap.torrents.is_empty() {
            println!("no torrents; port {:?}, DHT nodes {:?}", snap.session.listen_port, snap.session.dht_nodes);
        }
    }

    println!("\nstopping...");
    engine.shutdown().await;
    Ok(())
}

/// The id of the torrent a source names, if it is in the list: a magnet link's or a bare
/// info hash is read off it, a .torrent file's is not (it is looked at and then found).
fn listed(engine: &Engine, source: &str) -> Option<String> {
    let lower = source.to_ascii_lowercase();
    engine.snapshot().torrents.into_iter().map(|t| t.id).find(|id| lower.contains(id.as_str()))
}

/// Moves a torrent's files and says what came of it; a move that fails is said, not fatal.
async fn move_files(engine: &Engine, id: &str, folder: &str, take_found: bool) {
    let folder = std::path::absolute(folder).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| folder.to_owned());
    // The engine may be looking at the files itself, having just started.
    while engine.snapshot().torrents.iter().any(|t| t.id == id && t.state == TorrentState::Checking) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let started = std::time::Instant::now();
    match engine.move_files(id, &folder, take_found).await {
        Ok(m) if !m.moved && m.found_files > 0 => println!(
            "not moved: {} file(s) of its names are in {} already, and not where it had them; --take-found takes them as its own (they are checked, and what does not match is downloaded over)",
            m.found_files, m.folder
        ),
        Ok(torrent_engine::MoveOutcome { no_room: Some(room), folder, .. }) => println!(
            "not moved: there is not room for its files on the disk of {folder}: they take {}, and {} is free",
            size(room.need),
            size(room.free)
        ),
        Ok(m) if !m.moved => println!("its files are in {} already", m.folder),
        Ok(m) => println!(
            "moved {} file(s), {}, to {} in {:.1} s{}{}{}{}",
            m.moved_files,
            size(m.moved_bytes),
            m.folder,
            started.elapsed().as_secs_f64(),
            if m.copied { " (another disk: copied)" } else { "" },
            if m.found_files > 0 { format!("; {} file(s) were there already and are being checked", m.found_files) } else { String::new() },
            if m.left_behind > 0 { format!("; {} file(s) could not be removed from the old place", m.left_behind) } else { String::new() },
            m.short_by.map(|short| format!("; that disk has not room for the rest of the download: {} short", size(short))).unwrap_or_default(),
        ),
        Err(e) => println!("not moved: {e:#}"),
    }
}

/// A stretch of every day, as `23:00-07:00`.
fn span(stretch: &str) -> anyhow::Result<Span> {
    let minute = |time: &str| -> Option<u16> {
        let (h, m) = time.trim().split_once(':')?;
        let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    };
    let (from, to) = stretch.split_once('-').context("--alt-at needs a stretch of the day, as 23:00-07:00")?;
    Ok(Span { days: [true; 7], from: minute(from).context("--alt-at: not a time of the day")?, to: minute(to).context("--alt-at: not a time of the day")? })
}

/// A piece map on one line, `by` stretches to a character: all there, some, none, and a
/// dot where nothing is there and nobody asked for it.
fn map_line(pieces: &[u8], chosen: &[bool], by: usize) -> String {
    let asked = |i: usize| chosen.len() != pieces.len() || chosen[i];
    (0..pieces.len())
        .step_by(by)
        .map(|from| {
            let run = from..(from + by).min(pieces.len());
            match () {
                _ if run.clone().all(|i| pieces[i] == 255) => '█',
                _ if run.clone().any(|i| pieces[i] > 0) => '▒',
                _ if run.clone().all(|i| !asked(i)) => '·',
                _ => '░',
            }
        })
        .collect()
}

/// Our own addresses, each with what says it is ours.
fn own_line(own: &[torrent_engine::OwnAddress]) -> String {
    own.iter()
        .map(|a| {
            let mut by = Vec::new();
            if a.itself {
                by.push("ourselves".to_owned());
            }
            if a.tracker {
                by.push("a tracker".to_owned());
            }
            if a.router {
                by.push("the router".to_owned());
            }
            if a.peers > 0 {
                by.push(format!("{} peer(s)", a.peers));
            }
            let inner = if a.inner { ", not of the internet" } else { "" };
            format!("{} ({}{inner})", a.ip, by.join(", "))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn tracker_line(r: &TrackerEntry) -> String {
    let status = match r.status {
        TrackerStatus::Idle => "not asked",
        TrackerStatus::Waiting => "to be asked",
        TrackerStatus::Asking => "asking",
        TrackerStatus::Working => "working",
        TrackerStatus::Failed => "failed",
        TrackerStatus::Refused => "refused",
        TrackerStatus::Unsupported => "unsupported",
        TrackerStatus::Standby => "in reserve",
    };
    let count = |n: Option<u32>| n.map_or("-".to_owned(), |n| n.to_string());
    format!(
        "tier {:<2} {status:<11} peers {:>3}  seeds {:>5}  leeches {:>5}  fetched {:>6}  next {:>6}  {}{}",
        r.tier + 1,
        count(r.peers),
        count(r.seeders),
        count(r.leechers),
        count(r.downloaded),
        r.next_in_secs.map_or("-".to_owned(), |s| format!("{s} s")),
        r.url,
        r.message.as_deref().map(|m| format!("  ({m})")).unwrap_or_default(),
    )
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}
