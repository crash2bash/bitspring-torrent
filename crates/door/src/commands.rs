//! The commands, by the names the web interface called them through Tauri
//! (apps/desktop/src-tauri/src/lib.rs), with the same arguments and the same answers.
//!
//! Arguments come as one JSON object with the Rust parameter names (`delete_files`, not
//! Tauri's `deleteFiles`): the Swift and C# sides are written against this file, not api.ts.
//! What only the system can do (open a file, show it in Finder, start a player, pick a
//! folder) is done by the app itself and is not here.

use std::sync::Arc;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use torrent_engine::{
    AddOptions, AddSource, Engine, FeedRule, NewTorrent, Priority, SeedRule, Settings,
};

/// A .torrent file is a list of names and hashes: a few megabytes for the largest there are.
const LARGEST_TORRENT_FILE: u64 = 64 * 1024 * 1024;

/// Errors cross as text with their causes, as the web interface had them: "adding the
/// torrent: ...".
fn text(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

fn answer<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(text)
}

fn args<T: DeserializeOwned>(command: &str, value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| format!("{command}: the arguments don't fit: {e}"))
}

/// Where a torrent comes from, as the add sheet says it.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
enum Source {
    /// A magnet link, the address of a .torrent file, or an info hash.
    Link(String),
    /// A .torrent file on this Mac.
    Path(String),
    /// A torrent open in the add sheet, by id.
    Previewed(String),
}

impl Source {
    fn read(self) -> Result<AddSource, String> {
        Ok(match self {
            Source::Link(l) => AddSource::Link(l),
            Source::Previewed(id) => AddSource::Previewed(id),
            Source::Path(p) => {
                let file = std::path::Path::new(&p);
                let size = std::fs::metadata(file)
                    .map_err(|e| format!("{p}: {e}"))?
                    .len();
                if size > LARGEST_TORRENT_FILE {
                    return Err(format!("{p}: too large to be a .torrent file"));
                }
                AddSource::File(std::fs::read(file).map_err(|e| format!("{p}: {e}"))?)
            }
        })
    }
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Ids {
    ids: Vec<String>,
}

#[derive(serde::Serialize)]
struct SettingsView {
    settings: Settings,
    /// Changes saved earlier are waiting for the app to be started again.
    restart_pending: bool,
}

/// Runs one command. `rt` is where the engine's own tasks run; the async calls are driven
/// from the calling thread (never one of the runtime's), which waits for them.
pub fn run(
    engine: &Arc<Engine>,
    rt: &tokio::runtime::Runtime,
    command: &str,
    a: Value,
) -> Result<Value, String> {
    let e = engine;
    match command {
        "snapshot" => answer(e.snapshot()),
        "details" => {
            let Id { id } = args(command, a)?;
            answer(rt.block_on(e.details(&id)).map_err(text)?)
        }
        "preview" => {
            #[derive(Deserialize)]
            struct A {
                source: Source,
            }
            let A { source } = args(command, a)?;
            let source = source.read()?;
            answer(rt.block_on(e.preview(source)).map_err(text)?)
        }
        "existing_files" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                folder: Option<String>,
            }
            let A { id, folder } = args(command, a)?;
            answer(e.existing_files(&id, folder.as_deref()).map_err(text)?)
        }
        "cancel_pending" => {
            e.cancel_pending();
            answer(())
        }
        "add" => {
            #[derive(Deserialize)]
            struct A {
                source: Source,
                #[serde(default)]
                options: AddOptions,
            }
            let A { source, options } = args(command, a)?;
            let source = source.read()?;
            answer(rt.block_on(e.add(source, options)).map_err(text)?)
        }
        "pause" | "resume" | "start_now" => {
            let Ids { ids } = args(command, a)?;
            for id in ids {
                let done = match command {
                    "pause" => rt.block_on(e.pause(&id)),
                    "resume" => rt.block_on(e.resume(&id)),
                    _ => rt.block_on(e.start_now(&id)),
                };
                done.map_err(text)?;
            }
            answer(())
        }
        "remove" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                delete_files: bool,
            }
            let A { ids, delete_files } = args(command, a)?;
            for id in ids {
                rt.block_on(e.remove(&id, delete_files)).map_err(text)?;
            }
            answer(())
        }
        "set_files" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                files: Vec<usize>,
            }
            let A { id, files } = args(command, a)?;
            answer(rt.block_on(e.set_files(&id, files)).map_err(text)?)
        }
        "set_torrent_limits" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                download: Option<u32>,
                upload: Option<u32>,
            }
            let A {
                id,
                download,
                upload,
            } = args(command, a)?;
            answer(e.set_torrent_limits(&id, download, upload).map_err(text)?)
        }
        "set_priority" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                priority: Priority,
            }
            let A { ids, priority } = args(command, a)?;
            for id in ids {
                e.set_priority(&id, priority).map_err(text)?;
            }
            answer(())
        }
        "set_file_priority" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                files: Vec<usize>,
                priority: Priority,
            }
            let A {
                id,
                files,
                priority,
            } = args(command, a)?;
            answer(rt.block_on(e.set_file_priority(&id, &files, priority)).map_err(text)?)
        }
        "recheck" => {
            // One that cannot be checked (it is being checked already) does not keep the
            // rest from it.
            let Ids { ids } = args(command, a)?;
            let mut failed = Ok(());
            for id in ids {
                if let Err(err) = rt.block_on(e.recheck(&id)) {
                    failed = Err(text(err));
                }
            }
            failed.and_then(|()| answer(()))
        }
        "move_files" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                folder: String,
                #[serde(default)]
                take_found: bool,
            }
            let A {
                id,
                folder,
                take_found,
            } = args(command, a)?;
            answer(
                rt.block_on(e.move_files(&id, &folder, take_found))
                    .map_err(text)?,
            )
        }
        "cancel_move" => {
            let Id { id } = args(command, a)?;
            e.cancel_move(&id);
            answer(())
        }
        "add_trackers" | "remove_trackers" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                trackers: Vec<String>,
            }
            let A { id, trackers } = args(command, a)?;
            let n = if command == "add_trackers" {
                rt.block_on(e.add_trackers(&id, &trackers))
            } else {
                rt.block_on(e.remove_trackers(&id, &trackers))
            };
            answer(n.map_err(text)?)
        }
        "set_tracker_tier" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                tracker: String,
                tier: u32,
            }
            let A { id, tracker, tier } = args(command, a)?;
            answer(
                rt.block_on(e.set_tracker_tier(&id, &tracker, tier))
                    .map_err(text)?,
            )
        }
        "add_web_seeds" | "remove_web_seeds" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                web_seeds: Vec<String>,
            }
            let A { id, web_seeds } = args(command, a)?;
            let n = if command == "add_web_seeds" {
                rt.block_on(e.add_web_seeds(&id, &web_seeds))
            } else {
                rt.block_on(e.remove_web_seeds(&id, &web_seeds))
            };
            answer(n.map_err(text)?)
        }
        "announce" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                tracker: Option<String>,
            }
            let A { ids, tracker } = args(command, a)?;
            let mut asked = 0;
            for id in ids {
                asked += rt.block_on(e.announce(&id, tracker.as_deref())).map_err(text)?;
            }
            answer(asked)
        }
        "set_seeding" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                rule: SeedRule,
            }
            let A { ids, rule } = args(command, a)?;
            for id in ids {
                e.set_seeding(&id, rule).map_err(text)?;
            }
            answer(())
        }
        "set_super_seed" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                on: bool,
            }
            let A { ids, on } = args(command, a)?;
            for id in ids {
                rt.block_on(e.set_super_seed(&id, on)).map_err(text)?;
            }
            answer(())
        }
        "set_in_order" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                in_order: bool,
            }
            let A { ids, in_order } = args(command, a)?;
            for id in ids {
                e.set_in_order(&id, in_order).map_err(text)?;
            }
            answer(())
        }
        "set_speed_limits" => {
            #[derive(Deserialize)]
            struct A {
                download: Option<u32>,
                upload: Option<u32>,
            }
            let A { download, upload } = args(command, a)?;
            answer(e.set_speed_limits(download, upload).map_err(text)?)
        }
        "set_alt_limits" => {
            #[derive(Deserialize)]
            struct A {
                second: bool,
            }
            let A { second } = args(command, a)?;
            answer(e.set_alt_limits(second).map_err(text)?)
        }
        "take_notices" => answer(e.take_notices()),
        "feeds" => answer(e.feeds()),
        "add_feed" => {
            #[derive(Deserialize)]
            struct A {
                url: String,
            }
            let A { url } = args(command, a)?;
            answer(rt.block_on(e.add_feed(&url)).map_err(text)?)
        }
        "remove_feed" => {
            #[derive(Deserialize)]
            struct A {
                url: String,
            }
            let A { url } = args(command, a)?;
            answer(e.remove_feed(&url).map_err(text)?)
        }
        "rename_feed" => {
            #[derive(Deserialize)]
            struct A {
                url: String,
                name: Option<String>,
            }
            let A { url, name } = args(command, a)?;
            answer(e.rename_feed(&url, name.as_deref()).map_err(text)?)
        }
        "refresh_feeds" => {
            #[derive(Deserialize)]
            struct A {
                url: Option<String>,
            }
            let A { url } = args(command, a)?;
            rt.block_on(e.refresh_feeds(url.as_deref()));
            answer(())
        }
        "mark_read" => {
            #[derive(Deserialize)]
            struct A {
                url: Option<String>,
                #[serde(default)]
                ids: Vec<String>,
            }
            let A { url, ids } = args(command, a)?;
            answer(e.mark_read(url.as_deref(), &ids).map_err(text)?)
        }
        "feed_item_added" => {
            #[derive(Deserialize)]
            struct A {
                url: String,
                id: String,
            }
            let A { url, id } = args(command, a)?;
            answer(e.feed_item_added(&url, &id).map_err(text)?)
        }
        "set_feed_options" => {
            #[derive(Deserialize)]
            struct A {
                every_minutes: u32,
                auto: bool,
            }
            let A {
                every_minutes,
                auto,
            } = args(command, a)?;
            answer(e.set_feed_options(every_minutes, auto).map_err(text)?)
        }
        "save_rule" => {
            #[derive(Deserialize)]
            struct A {
                rule: FeedRule,
                was: Option<String>,
            }
            let A { rule, was } = args(command, a)?;
            answer(e.save_rule(rule, was.as_deref()).map_err(text)?)
        }
        "remove_rule" => {
            #[derive(Deserialize)]
            struct A {
                name: String,
            }
            let A { name } = args(command, a)?;
            answer(e.remove_rule(&name).map_err(text)?)
        }
        "match_rule" => {
            #[derive(Deserialize)]
            struct A {
                rule: FeedRule,
            }
            let A { rule } = args(command, a)?;
            answer(e.match_rule(&rule).map_err(text)?)
        }
        "measure_source" => {
            #[derive(Deserialize)]
            struct A {
                path: String,
            }
            let A { path } = args(command, a)?;
            answer(e.measure_source(&path).map_err(text)?)
        }
        "create_torrent" => {
            #[derive(Deserialize)]
            struct A {
                new: NewTorrent,
            }
            let A { new } = args(command, a)?;
            answer(rt.block_on(e.create_torrent(new)).map_err(text)?)
        }
        "creating" => answer(e.creating()),
        "cancel_create" => {
            e.cancel_create();
            answer(())
        }
        "set_category" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                category: Option<String>,
            }
            let A { ids, category } = args(command, a)?;
            answer(e.set_category(&ids, category.as_deref()).map_err(text)?)
        }
        "set_tags" => {
            #[derive(Deserialize)]
            struct A {
                ids: Vec<String>,
                #[serde(default)]
                add: Vec<String>,
                #[serde(default)]
                remove: Vec<String>,
            }
            let A { ids, add, remove } = args(command, a)?;
            answer(e.set_tags(&ids, &add, &remove).map_err(text)?)
        }
        "save_category" => {
            #[derive(Deserialize)]
            struct A {
                name: String,
                folder: Option<String>,
            }
            let A { name, folder } = args(command, a)?;
            answer(e.save_category(&name, folder.as_deref()).map_err(text)?)
        }
        "rename_category" => {
            #[derive(Deserialize)]
            struct A {
                from: String,
                to: String,
            }
            let A { from, to } = args(command, a)?;
            answer(e.rename_category(&from, &to).map_err(text)?)
        }
        "remove_category" => {
            #[derive(Deserialize)]
            struct A {
                name: String,
            }
            let A { name } = args(command, a)?;
            answer(e.remove_category(&name).map_err(text)?)
        }
        "forget_folders" => {
            #[derive(Deserialize)]
            struct A {
                folder: Option<String>,
            }
            let A { folder } = args(command, a)?;
            answer(e.forget_folders(folder.as_deref()).map_err(text)?)
        }
        "stream_url" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                file: usize,
            }
            let A { id, file } = args(command, a)?;
            answer(
                e.stream_url(&id, file)
                    .map_err(text)?
                    .ok_or("the stream endpoint is not running")?,
            )
        }
        "place_of" => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                #[serde(default)]
                path: String,
            }
            let A { id, path } = args(command, a)?;
            answer(
                e.place_of(&id, &path)
                    .map_err(text)?
                    .to_string_lossy()
                    .into_owned(),
            )
        }
        "outside_link" => {
            // A link the system handed over (a browser's magnet link): without the trackers
            // and web seeds a stranger may not make this machine ask (outside.rs).
            #[derive(Deserialize)]
            struct A {
                link: String,
            }
            let A { link } = args(command, a)?;
            let lower = link.trim().to_ascii_lowercase();
            answer(if lower.starts_with("magnet:") { torrent_engine::outside::without_local_trackers(link.trim()) } else { link })
        }
        "to_open" => {
            // What "Open" hands the system for a file or folder of a torrent: only the
            // torrent's own, once on disk, only what is looked at, listened to or read, never
            // a link elsewhere (may_open.rs, as the Tauri app's open_place); null for nothing.
            #[derive(Deserialize)]
            struct A {
                id: String,
                path: String,
            }
            let A { id, path } = args(command, a)?;
            let place = e.place_of(&id, &path).map_err(text)?;
            if !place.exists() {
                return Err("it is not on disk yet".to_owned());
            }
            let plain = path.split('/').all(torrent_engine::may_open::plain);
            let target = plain.then(|| torrent_engine::may_open::to_open(&place)).flatten();
            // Inside the torrent's own folder as the disk has it: a folder of it swapped for a
            // link to elsewhere does not take "Open" there.
            let root = e.place_of(&id, "").ok().and_then(|r| std::fs::canonicalize(r).ok());
            let inside = |p: &std::path::Path| root.as_ref().is_some_and(|r| p.starts_with(r));
            answer(target.filter(|p| inside(p)).map(|p| p.to_string_lossy().into_owned()))
        }
        "incoming" => {
            /// What the system handed the app (its arguments, an "open" event), and the folder
            /// it was started in, for paths that do not start at the root. The answer is what of
            /// it to open, in order, a stranger's magnet link without its local trackers.
            #[derive(Deserialize)]
            struct A {
                items: Vec<String>,
                folder: Option<String>,
            }
            let a: A = args(command, a)?;
            let folder = a.folder.map(std::path::PathBuf::from);
            answer(
                a.items
                    .iter()
                    .filter_map(|item| torrent_engine::incoming::source_of(item, folder.as_deref()))
                    .collect::<Vec<_>>(),
            )
        }
        "open_place" => {
            /// What of a torrent may be opened (a file or a folder, by its path in the
            /// torrent; "" for its own), as the Tauri app's open_place: only once it is on
            /// disk, and only what is looked at, listened to or read (torrent_engine::may_open).
            /// The answer is the path to hand to the system; anything else is an error saying
            /// to show it in its folder.
            #[derive(Deserialize)]
            struct A {
                id: String,
                path: String,
            }
            let A { id, path } = args(command, a)?;
            let place = e.place_of(&id, &path).map_err(text)?;
            if !place.exists() {
                return Err("it is not on disk yet".to_owned());
            }
            let plain = path.split('/').filter(|p| !p.is_empty()).all(torrent_engine::may_open::plain);
            let target = plain.then(|| torrent_engine::may_open::to_open(&place)).flatten();
            // Inside the torrent's own folder as the disk has it, as with to_open above.
            let root = e.place_of(&id, "").ok().and_then(|r| std::fs::canonicalize(r).ok());
            let to_open = target
                .filter(|p| root.as_ref().is_some_and(|r| p.starts_with(r)))
                .ok_or("it is not of a kind that is opened from here (it may be a program): show it in its folder")?;
            answer(to_open.to_string_lossy())
        }
        "get_settings" => answer(SettingsView {
            settings: e.settings(),
            restart_pending: e.restart_pending(),
        }),
        // The settings as the app has them: one it does not know of, having been made
        // before it was, stays as it is.
        "update_settings" => {
            #[derive(Deserialize)]
            struct A {
                settings: serde_json::Value,
            }
            let A { settings } = args(command, a)?;
            answer(e.update_settings_given(settings).map_err(text)?)
        }
        // Addresses kept out by hand: an address, a range or a network each.
        "ban" | "unban" => {
            #[derive(Deserialize)]
            struct A {
                addresses: Vec<String>,
            }
            let A { addresses } = args(command, a)?;
            let done = if command == "ban" { e.ban(&addresses) } else { e.unban(&addresses) };
            answer(done.map_err(text)?)
        }
        "read_ip_filter_again" => {
            e.read_ip_filter_again();
            answer(())
        }
        _ => Err(format!("no such command: {command}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source as the apps write it.
    #[test]
    fn a_source_as_swift_writes_it() {
        let s: Source = serde_json::from_value(serde_json::json!({"kind": "link", "value": "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10"})).unwrap();
        assert!(matches!(s, Source::Link(l) if l.starts_with("magnet:")));
        let s: Source =
            serde_json::from_value(serde_json::json!({"kind": "previewed", "value": "abc"}))
                .unwrap();
        assert!(matches!(s, Source::Previewed(id) if id == "abc"));
    }

    #[test]
    fn a_torrent_file_that_is_not_there_says_where() {
        let e = Source::Path("/nowhere/x.torrent".into())
            .read()
            .unwrap_err();
        assert!(e.starts_with("/nowhere/x.torrent: "), "{e}");
    }
}
