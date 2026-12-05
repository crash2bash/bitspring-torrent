//! What "Open" opens of a torrent's files: only what is looked at, listened to or read.
//! Shared by the apps (the Tauri one, and the native ones through crates/door's `open_place`).
//!
//! "Open" hands a file to the system, which opens it with what is set for its kind. For a
//! program, a script, a shortcut to one or a bundle that is one, that is running it, and a
//! torrent's files are a stranger's: one called "Film.mkv.command" or a folder called
//! "Extras.app" would run on a click meant to look at it. What this app writes is not
//! marked as come from the internet (com.apple.quarantine), so Gatekeeper would not look
//! at it first.
//!
//! So a file is opened only when it is of a kind that is only looked at (video, sound,
//! pictures, subtitles, text, books, archives, disc images), the rest being shown in its
//! folder for someone who knows what it is to open there: a list of what may be opened
//! holds where a list of what may not would miss something. A name the system would read
//! otherwise than it is written is not opened either: Windows drops dots and spaces at a
//! name's end ("setup.exe." is setup.exe), and a colon names a stream of the file. A
//! folder is opened only when its name has no ending after a dot but figures ("Season.1",
//! "Movie.2010"): macOS takes a folder ending as "Extras.app" does for a program, and
//! Windows one ending as "Extras.{21EC2020-...}" does for whatever that number names.
//! Nothing that is a link to elsewhere is opened. The web interface keeps the same rules, in
//! `apps/desktop/src/lib/may-open.ts`,
//! to grey "Open" out; these are what hold.

use std::path::Path;

/// The kinds of file that are opened. Lower case, without the dot.
const PASSIVE: &[&str] = &[
    // Video.
    "3gp", "asf", "avi", "divx", "f4v", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg",
    "mpg", "mts", "ogv", "rm", "rmvb", "ts", "vob", "webm", "wmv",
    // Sound, and the lists and sheets that go with it.
    "aac", "ac3", "aif", "aiff", "alac", "ape", "cue", "dff", "dsf", "dts", "flac", "m3u",
    "m4a", "m4b", "mid", "midi", "mka", "mp3", "oga", "ogg", "opus", "wav", "wma", "wv",
    // Pictures.
    "avif", "bmp", "gif", "heic", "heif", "jpeg", "jpg", "png", "tif", "tiff", "webp",
    // Subtitles.
    "ass", "idx", "smi", "srt", "ssa", "sub", "sup", "vtt",
    // Text, books and documents that carry no macros.
    "azw3", "cb7", "cbr", "cbz", "djv", "djvu", "docx", "epub", "fb2", "log", "md", "md5",
    "mobi", "nfo", "odp", "ods", "odt", "pdf", "pptx", "rtf", "sfv", "sha1", "sha256",
    "txt", "xlsx",
    // Archives and disc images: opening them unpacks or mounts, and runs nothing.
    "7z", "bz2", "dmg", "gz", "iso", "rar", "tar", "tgz", "xz", "zip", "zst",
    // A torrent, for a torrent client.
    "torrent",
];

/// Whether `name` (a file's or folder's own name) is read by the system as it is written.
pub fn plain(name: &str) -> bool {
    !name.is_empty() && !name.contains(':') && name.trim_end_matches(|c: char| c == '.' || c.is_whitespace()) == name
}

/// Whether a file of this name is opened.
pub fn file_may_open(name: &str) -> bool {
    plain(name)
        && name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && PASSIVE.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Whether a folder of this name is opened: one with no ending after a dot, or figures.
pub fn folder_may_open(name: &str) -> bool {
    plain(name)
        && match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => ext.chars().all(|c| c.is_ascii_digit()),
            _ => true,
        }
}

/// What is handed to the system to open, if this place on disk is opened: by its name and
/// kind, not a link elsewhere, and by the path the disk itself has for it.
pub fn to_open(place: &Path) -> Option<std::path::PathBuf> {
    may_open(place).then(|| std::fs::canonicalize(place).ok()).flatten()
}

fn may_open(place: &Path) -> bool {
    let Some(name) = place.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Ok(meta) = std::fs::symlink_metadata(place) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    // The name on disk is the one asked for (a system that matches names loosely may have
    // found another).
    match std::fs::canonicalize(place) {
        Ok(real) if real.file_name().and_then(|n| n.to_str()) == Some(name) => {}
        _ => return false,
    }
    if meta.is_dir() { folder_may_open(name) } else { meta.is_file() && file_may_open(name) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_looked_at_is_opened() {
        for name in ["Sintel.mkv", "Track 01.FLAC", "cover.jpg", "subs.en.srt", "Book.pdf", "ubuntu-26.10.iso", "notes.txt", "Disc.dmg", "a.torrent"] {
            assert!(file_may_open(name), "{name}");
        }
    }

    #[test]
    fn what_would_run_or_is_not_known_is_not() {
        for name in [
            "Film.mkv.command",
            "setup.exe",
            "setup.exe.",
            "setup.exe ",
            "setup.exe . .",
            "film.mkv:evil.exe",
            "readme.lnk",
            "page.html",
            "drawing.svg",
            "macros.docm",
            "install.sh",
            "Player.AppImage",
            "README",
            ".mkv",
            "Film.mkv.",
            "something.unknownkind",
        ] {
            assert!(!file_may_open(name), "{name}");
        }
    }

    #[test]
    fn folders_unless_named_as_bundles() {
        for name in ["Extras", "Season.1", "Movie.2010", "v1.2.3", "Disc 1", "Album {Deluxe}", ".hidden"] {
            assert!(folder_may_open(name), "{name}");
        }
        for name in ["Extras.app", "Thing.prefPane", "Album.Web", "Extras.{21EC2020-3AEA-1069-A2DD-08002B30309D}", "Mix.2010a", "Folder.", "a:b"] {
            assert!(!folder_may_open(name), "{name}");
        }
    }

    #[test]
    fn on_disk_and_not_a_link() {
        let dir = std::env::temp_dir().join(format!("bitspring-may-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Extras")).unwrap();
        std::fs::create_dir_all(dir.join("Extras.app")).unwrap();
        std::fs::write(dir.join("Sintel.mkv"), b"x").unwrap();
        assert!(may_open(&dir.join("Sintel.mkv")));
        assert!(may_open(&dir.join("Extras")));
        assert!(!may_open(&dir.join("Extras.app")));
        assert!(!may_open(&dir.join("gone.mkv")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/bin/sh", dir.join("Film.mkv")).unwrap();
            assert!(!may_open(&dir.join("Film.mkv")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_interface_keeps_the_same_kinds() {
        let ts = include_str!("../../../apps/desktop/src/lib/may-open.ts");
        let list = &ts[ts.find("new Set([").unwrap()..ts.find("]);").unwrap()];
        let mut theirs: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let mut ours = PASSIVE.to_vec();
        theirs.sort_unstable();
        ours.sort_unstable();
        assert_eq!(theirs, ours);
    }
}
