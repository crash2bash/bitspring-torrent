//! `bst`: the engine from a terminal, for testing it without the app.
//!
//!     bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]
//!         [--seed-ratio R] [--seed-minutes M]
//!         [[--priority low|normal|high] [--own-limit KIB] [--in-order] [--check]
//!          MAGNET | URL | FILE.torrent]...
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

use std::{collections::HashMap, path::PathBuf, time::Duration};

use anyhow::Context;
use torrent_engine::{AddOptions, AddSource, Engine, Paths, Priority, TorrentState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();

    let mut state = std::env::temp_dir().join("bst-state");
    let mut downloads = std::env::temp_dir().join("bst-downloads");
    let mut sources: Vec<(String, Priority, Option<u32>, bool, bool)> = Vec::new();
    let (mut priority, mut own_limit, mut in_order, mut check) = (Priority::Normal, None, false, false);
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
                    "bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]\n    [--seed-ratio R] [--seed-minutes M]\n    [[--priority low|normal|high] [--own-limit KIB] [--in-order] [--check]\n     MAGNET | URL | FILE.torrent]..."
                );
                return Ok(());
            }
            _ => sources.push((a, std::mem::take(&mut priority), own_limit.take(), std::mem::take(&mut in_order), std::mem::take(&mut check))),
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

    for (s, priority, own_limit, in_order, check) in sources {
        // One that is in the list is not looked for again: it is checked, or left as it is.
        if let Some(id) = listed(&engine, &s) {
            engine.set_priority(&id, priority)?;
            engine.set_in_order(&id, in_order)?;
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
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = tokio::signal::ctrl_c() => break,
        }
        let snap = engine.snapshot();
        for t in &snap.torrents {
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
