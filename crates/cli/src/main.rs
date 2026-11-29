//! `bst`: the engine from a terminal, for testing it without the app.
//!
//!     bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]
//!         [--seed-ratio R] [--seed-minutes M] [--trackers] [--announce SECS]
//!         [[--priority low|normal|high] [--own-limit KIB] [--in-order] [--check]
//!          [--tracker URL]... [--move-to DIR] MAGNET | URL | FILE.torrent]...
//!
//! Starts the engine, adds the torrents given, and prints the list every second until Ctrl-C.
//! The address printed for a playable file can be opened in a player while it downloads.
//! `--limit`, `--up-limit` and `--active` are the settings over all torrents (speeds in KiB/s,
//! 0 for none; they are saved, as in the app); `--priority`, `--own-limit`, `--in-order` and
//! `--check` are for the torrent that follows them. `--in-order` downloads it from each
//! file's start to its end, where otherwise the pieces the fewest peers have come first.
//! `--seed-ratio` and `--seed-minutes` are when a torrent that has everything stops seeding:
//! having given so many times its size, or seeded for so long (0 for no such limit; saved).
//! `--check` reads the files of a torrent that is in the list already and checks them
//! against its hashes again; what that came to is printed when it is done.
//! `--trackers` prints each torrent's trackers whenever something about one changes (it
//! answered, it failed and why); `--tracker URL` adds a tracker to the torrent that follows,
//! new or in the list; `--announce SECS` asks every tracker by hand so long after the start.
//! `--move-to DIR` moves the files of the torrent that follows into another folder, where it
//! goes on as it was; what that came to is printed when it is done.

use std::{collections::HashMap, path::PathBuf, time::Duration};

use anyhow::Context;
use torrent_engine::{AddOptions, AddSource, Engine, Paths, Priority, TorrentState, TrackerEntry, TrackerStatus};

/// A torrent to add or to find in the list, with what was asked for it.
struct Source {
    what: String,
    priority: Priority,
    own_limit: Option<u32>,
    in_order: bool,
    check: bool,
    trackers: Vec<String>,
    move_to: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();

    let mut state = std::env::temp_dir().join("bst-state");
    let mut downloads = std::env::temp_dir().join("bst-downloads");
    let mut sources: Vec<Source> = Vec::new();
    let (mut priority, mut own_limit, mut in_order, mut check) = (Priority::Normal, None, false, false);
    let mut trackers: Vec<String> = Vec::new();
    let mut move_to: Option<String> = None;
    let (mut show_trackers, mut announce_after) = (false, None);
    let (mut limit, mut up_limit, mut active) = (None, None, None);
    let (mut seed_ratio, mut seed_minutes) = (None, None);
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
            "--active" => active = Some(args.next().context("--active needs a number")?.parse::<usize>().context("--active needs a number")?),
            "--own-limit" => own_limit = Some(kib(args.next(), "--own-limit")?),
            "--seed-ratio" => seed_ratio = Some(args.next().context("--seed-ratio needs a number")?.parse::<f32>().context("--seed-ratio needs a number")?),
            "--seed-minutes" => seed_minutes = Some(args.next().context("--seed-minutes needs a number")?.parse::<u32>().context("--seed-minutes needs a number")?),
            "--trackers" => show_trackers = true,
            "--announce" => announce_after = Some(args.next().context("--announce needs a number of seconds")?.parse::<u64>().context("--announce needs a number of seconds")?),
            "--tracker" => trackers.push(args.next().context("--tracker needs an address")?),
            "--move-to" => move_to = Some(args.next().context("--move-to needs a folder")?),
            "--in-order" => in_order = true,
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
                    "bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]\n    [--seed-ratio R] [--seed-minutes M] [--trackers] [--announce SECS]\n    [[--priority low|normal|high] [--own-limit KIB] [--in-order] [--check]\n     [--tracker URL]... [--move-to DIR] MAGNET | URL | FILE.torrent]..."
                );
                return Ok(());
            }
            _ => sources.push(Source {
                what: a,
                priority: std::mem::take(&mut priority),
                own_limit: own_limit.take(),
                in_order: std::mem::take(&mut in_order),
                check: std::mem::take(&mut check),
                trackers: std::mem::take(&mut trackers),
                move_to: move_to.take(),
            }),
        }
    }

    let engine = Engine::start(Paths { state, default_downloads: downloads }).await?;
    let mut settings = engine.settings();
    println!("saving to {}", settings.download_folder.display());
    if limit.is_some() || up_limit.is_some() || active.is_some() || seed_ratio.is_some() || seed_minutes.is_some() {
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

    for Source { what: s, priority, own_limit, in_order, check, trackers, move_to } in sources {
        // One that is in the list is not looked for again: it is checked, or left as it is.
        if let Some(id) = listed(&engine, &s) {
            engine.set_priority(&id, priority)?;
            engine.set_in_order(&id, in_order)?;
            if !trackers.is_empty() {
                println!("{} tracker(s) added to {id}", engine.add_trackers(&id, &trackers).await?);
            }
            if let Some(folder) = &move_to {
                move_files(&engine, &id, folder).await;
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
        let added = engine.add(AddSource::Previewed(preview.id), AddOptions { over_existing: true, in_order, ..Default::default() }).await?;
        if added.already_present {
            println!("already in the list");
        }
        engine.set_priority(&added.id, priority)?;
        if !trackers.is_empty() {
            println!("{} tracker(s) added", engine.add_trackers(&added.id, &trackers).await?);
        }
        if let Some(folder) = &move_to {
            move_files(&engine, &added.id, folder).await;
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
                println!("asked by hand: {} tracker(s) of {} will be asked", engine.announce(&t.id, None)?, t.name);
            }
        }
        for t in &snap.torrents {
            if show_trackers && let Ok(details) = engine.details(&t.id) {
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
                t.name,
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
async fn move_files(engine: &Engine, id: &str, folder: &str) {
    let folder = std::path::absolute(folder).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| folder.to_owned());
    // The engine may be looking at the files itself, having just started.
    while engine.snapshot().torrents.iter().any(|t| t.id == id && t.state == TorrentState::Checking) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let started = std::time::Instant::now();
    match engine.move_files(id, &folder).await {
        Ok(m) => println!(
            "moved {} file(s), {}, to {} in {:.1} s{}{}{}",
            m.moved_files,
            size(m.moved_bytes),
            m.folder,
            started.elapsed().as_secs_f64(),
            if m.copied { " (another disk: copied)" } else { "" },
            if m.found_files > 0 { format!("; {} file(s) were there already and are being checked", m.found_files) } else { String::new() },
            if m.left_behind > 0 { format!("; {} file(s) could not be removed from the old place", m.left_behind) } else { String::new() },
        ),
        Err(e) => println!("not moved: {e:#}"),
    }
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
    };
    let count = |n: Option<u32>| n.map_or("-".to_owned(), |n| n.to_string());
    format!(
        "{status:<11} peers {:>3}  seeds {:>5}  leeches {:>5}  next {:>6}  {}{}",
        count(r.peers),
        count(r.seeders),
        count(r.leechers),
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
