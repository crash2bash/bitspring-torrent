//! `bst`: the engine from a terminal, for testing it without the app.
//!
//!     bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]
//!         [[--priority low|normal|high] [--own-limit KIB] MAGNET | URL | FILE.torrent]...
//!
//! Starts the engine, adds the torrents given, and prints the list every second until Ctrl-C.
//! The address printed for a playable file can be opened in a player while it downloads.
//! `--limit`, `--up-limit` and `--active` are the settings over all torrents (speeds in KiB/s,
//! 0 for none; they are saved, as in the app); `--priority` and `--own-limit` are for the
//! torrent that follows them.

use std::{path::PathBuf, time::Duration};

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
    let mut sources: Vec<(String, Priority, Option<u32>)> = Vec::new();
    let (mut priority, mut own_limit) = (Priority::Normal, None);
    let (mut limit, mut up_limit, mut active) = (None, None, None);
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
                    "bst [--state DIR] [--downloads DIR] [--limit KIB] [--up-limit KIB] [--active N]\n    [[--priority low|normal|high] [--own-limit KIB] MAGNET | URL | FILE.torrent]..."
                );
                return Ok(());
            }
            _ => sources.push((a, std::mem::take(&mut priority), own_limit.take())),
        }
    }

    let engine = Engine::start(Paths { state, default_downloads: downloads }).await?;
    let mut settings = engine.settings();
    println!("saving to {}", settings.download_folder.display());
    if limit.is_some() || up_limit.is_some() || active.is_some() {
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

    for (s, priority, own_limit) in sources {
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
        let added = engine.add(AddSource::Previewed(preview.id), AddOptions { over_existing: true, ..Default::default() }).await?;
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
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = tokio::signal::ctrl_c() => break,
        }
        let snap = engine.snapshot();
        for t in &snap.torrents {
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
                "{state:<11} {percent:5.1}%  ↓ {:>10}/s  {held}  ↑ {:>10}/s  peers {:>3}/{:<4} {:<6} {}{}",
                size(t.download_speed),
                size(t.upload_speed),
                t.peers_connected,
                t.peers_seen,
                format!("{:?}", t.priority).to_lowercase(),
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
