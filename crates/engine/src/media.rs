//! Which files of a torrent a player can open, and which one "play" means.

use std::cmp::Ordering;

use crate::model::{FileEntry, MediaKind};

const VIDEO: &[&str] = &[
    "mkv", "mp4", "m4v", "mov", "avi", "webm", "ts", "m2ts", "mpg", "mpeg", "wmv", "flv", "ogv",
];
const AUDIO: &[&str] = &[
    "flac", "mp3", "m4a", "aac", "ogg", "opus", "wav", "aiff", "aif", "alac", "ape", "wv", "dsf", "dff", "mka", "tta",
];

fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then(|| ext.to_ascii_lowercase())
}

pub fn is_video(path: &str) -> bool {
    extension(path).is_some_and(|e| VIDEO.contains(&e.as_str()))
}

pub fn is_audio(path: &str) -> bool {
    extension(path).is_some_and(|e| AUDIO.contains(&e.as_str()))
}

/// A video or a sound file.
pub fn is_playable(path: &str) -> bool {
    kind(path).is_some()
}

/// What a player would make of the file, going by its name.
pub fn kind(path: &str) -> Option<MediaKind> {
    if is_video(path) {
        Some(MediaKind::Video)
    } else if is_audio(path) {
        Some(MediaKind::Audio)
    } else {
        None
    }
}

/// The file the "play" button of a whole torrent opens: `files[i].index` of it, or `None` when
/// there is nothing to play. (A person can always pick another file from the list of files.)
///
/// The rules, as decided:
///   - Only files chosen for download. A file left out is never played from here, not even
///     when nothing else can be: leaving it out meant "do not fetch this".
///   - Video before sound. Sound files next to a video are its dubbing or its soundtrack, and
///     the video player finds a dubbing beside the film by itself.
///   - Of those, the first one in the order a person reads names ([`reading_order`]): the
///     first episode of a season, the first track of an album.
///   - Nothing is passed over for its name or its size: a `sample.mkv` is a video like any
///     other. What keeps a film ahead of its `Extras/` is the order alone, which puts the
///     files of a folder before the files of its subfolders.
pub fn pick_playable_file(files: &[FileEntry]) -> Option<usize> {
    let first = |kind: fn(&str) -> bool| {
        files
            .iter()
            .filter(|f| f.included && kind(&f.path))
            .min_by(|a, b| reading_order(&a.path, &b.path).then(a.index.cmp(&b.index)))
            .map(|f| f.index)
    };
    first(is_video).or_else(|| first(is_audio))
}

/// The order a person reads the paths of a torrent in: folder by folder, a folder's own files
/// before its subfolders, names compared without regard to case and with the numbers in them
/// as numbers (`E2` before `E10`). The same idea as the video player's order of a folder.
pub fn reading_order(a: &str, b: &str) -> Ordering {
    let mut a = a.split('/').peekable();
    let mut b = b.split('/').peekable();
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) => {
                // A name with more of the path after it is a folder.
                let by_kind = a.peek().is_some().cmp(&b.peek().is_some());
                let order = by_kind.then_with(|| natural(x, y));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (x, y) => return x.is_some().cmp(&y.is_some()),
        }
    }
}

/// Two names, with runs of digits compared as the numbers they write.
fn natural(a: &str, b: &str) -> Ordering {
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(d) = it.next_if(|c| c.is_ascii_digit()) {
                        digits.push(d);
                    }
                    digits.trim_start_matches('0').to_owned()
                };
                let (x, y) = (number(&mut a), number(&mut b));
                // Without leading zeros the longer number is the larger one.
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(&y));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                a.next();
                b.next();
            }
            (x, y) => return x.is_some().cmp(&y.is_some()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(index: usize, path: &str) -> FileEntry {
        FileEntry { index, path: path.into(), length: 1000, progress_bytes: 0, included: true, priority: Default::default(), kind: kind(path) }
    }

    fn files(paths: &[&str]) -> Vec<FileEntry> {
        paths.iter().enumerate().map(|(i, p)| file(i, p)).collect()
    }

    fn picked<'a>(paths: &[&'a str]) -> Option<&'a str> {
        pick_playable_file(&files(paths)).map(|i| paths[i])
    }

    #[test]
    fn kinds_by_extension() {
        assert!(is_video("Film (2019)/Film.MKV"));
        assert!(is_audio("Album/01 - Intro.flac"));
        assert!(!is_playable("Film (2019)/Film.nfo"));
        assert!(!is_playable("Film (2019)/.mkv"));
        assert!(!is_playable("README"));
    }

    #[test]
    fn nothing_to_play() {
        assert_eq!(picked(&["book.pdf", "cover.jpg"]), None);
        assert_eq!(picked(&[]), None);
    }

    #[test]
    fn a_season_starts_at_its_first_episode() {
        // As the torrent lists them, which is rarely the order to watch them in.
        assert_eq!(picked(&["Show.S01E10.mkv", "Show.S01E2.mkv", "Show.S01E1.mkv", "Show.S01E11.mkv"]), Some("Show.S01E1.mkv"));
        assert_eq!(picked(&["Show - 10.mkv", "Show - 9.mkv", "Show - 11.mkv"]), Some("Show - 9.mkv"));
        // Seasons in folders: the first episode of the first season.
        assert_eq!(picked(&["Season 2/E01.mkv", "Season 10/E01.mkv", "Season 1/E02.mkv", "Season 1/E01.mkv"]), Some("Season 1/E01.mkv"));
    }

    #[test]
    fn an_album_starts_at_its_first_track() {
        assert_eq!(picked(&["cover.jpg", "10 - Outro.flac", "02 - Second.flac", "1 - Intro.flac"]), Some("1 - Intro.flac"));
        assert_eq!(picked(&["CD2/01.flac", "CD1/02.flac", "CD1/01.flac"]), Some("CD1/01.flac"));
    }

    #[test]
    fn a_film_before_what_lies_in_its_subfolders() {
        assert_eq!(picked(&["Extras/Making of.mp4", "Featurettes/Cast.mkv", "Film.mkv", "Film.srt"]), Some("Film.mkv"));
        assert_eq!(picked(&["Film/Extras/Making of.mp4", "Film/Film.mkv"]), Some("Film/Film.mkv"));
    }

    #[test]
    fn nothing_is_passed_over_for_its_name() {
        // Next to each other, a sample and a trailer are videos like the film: the order decides.
        assert_eq!(picked(&["Film.mkv", "sample.mkv"]), Some("Film.mkv"));
        assert_eq!(picked(&["The Film.mkv", "Sample.mkv"]), Some("Sample.mkv"));
        assert_eq!(picked(&["sample.mkv"]), Some("sample.mkv"));
    }

    #[test]
    fn video_before_sound() {
        assert_eq!(picked(&["01 - Theme.flac", "Film.mkv", "Film.rus.mka"]), Some("Film.mkv"));
        // Even a video deeper in the torrent than the sound files.
        assert_eq!(picked(&["01 - Theme.flac", "Video/Clip.mp4"]), Some("Video/Clip.mp4"));
    }

    #[test]
    fn files_left_out_are_never_played() {
        let mut season = files(&["E01.mkv", "E02.mkv", "E03.mkv"]);
        season[0].included = false;
        assert_eq!(pick_playable_file(&season), Some(1));

        // The only video is left out: the sound is what there is to play.
        let mut film = files(&["Film.mkv", "Soundtrack/01.flac"]);
        film[0].included = false;
        assert_eq!(pick_playable_file(&film), Some(1));

        // Everything playable is left out: nothing, rather than a file nobody asked for.
        film[1].included = false;
        assert_eq!(pick_playable_file(&film), None);
    }

    #[test]
    fn names_as_a_person_reads_them() {
        use Ordering::*;
        assert_eq!(natural("E2", "E10"), Less);
        assert_eq!(natural("E02", "E2"), Equal);
        assert_eq!(natural("track 100", "track 99"), Greater);
        assert_eq!(natural("a", "B"), Less);
        assert_eq!(natural("Серия 2", "серия 10"), Less);
        assert_eq!(natural("Film", "Film 2"), Less);
        // Longer than any integer type: still a number.
        assert_eq!(natural("9".repeat(40).as_str(), format!("1{}", "0".repeat(40)).as_str()), Less);
        assert_eq!(reading_order("b.mkv", "a/a.mkv"), Less);
        assert_eq!(reading_order("a/b.mkv", "a/a/a.mkv"), Less);
        assert_eq!(reading_order("a/x.mkv", "b/a.mkv"), Less);
    }
}
