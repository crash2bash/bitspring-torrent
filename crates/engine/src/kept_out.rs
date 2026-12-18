//! Those kept out, as the settings have them: a list in a file that somebody else keeps
//! (`ip_filter`), and the addresses a person named by hand (`banned`).
//!
//! The list is read when the engine starts, before any peer is met, and again when the
//! settings name another file or somebody asks for it to be read again: a list is a file
//! somebody replaces now and then. What it came to is kept, so that an address named by
//! hand is kept out at once and the file is not read for it.

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use torrent_core::kept_out::{self, KeptOut, Range};

/// No list is longer: those that are kept are a few megabytes, and what is given as one
/// may be any file at all.
const LONGEST_LIST: u64 = 64 << 20;

/// What the list of the settings came to when it was last read.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    file: Option<PathBuf>,
    ranges: Arc<Vec<Range>>,
    /// It could not be read: why. Nobody is kept out by it then.
    pub(crate) failed: Option<String>,
    /// How many of its lines were not a range of addresses, nor a line that says nothing.
    pub(crate) lines_unread: usize,
}

impl Listed {
    /// Reads the list, if one is named.
    pub(crate) fn read(file: Option<&Path>) -> Listed {
        let Some(file) = file else { return Listed::default() };
        // A file, and no more of it than a list is long, whatever it says of its
        // length: what is named may be anything, and one that never ends, or gives
        // nothing until somebody writes to it, would keep the engine from starting.
        let too_long = || std::io::Error::other("it is too long to be a list of addresses");
        let read = std::fs::metadata(file).and_then(|is| {
            if !is.is_file() {
                return Err(std::io::Error::other("it is not a file"));
            }
            let mut bytes = Vec::new();
            std::fs::File::open(file)?.take(LONGEST_LIST + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > LONGEST_LIST { Err(too_long()) } else { Ok(bytes) }
        });
        match read {
            Ok(bytes) => {
                let read = kept_out::read(&bytes);
                let nothing = read.ranges.is_empty() && read.not_read > 0;
                Listed {
                    file: Some(file.to_owned()),
                    failed: nothing.then(|| "no line of it is a range of addresses".to_owned()),
                    lines_unread: read.not_read,
                    ranges: Arc::new(read.ranges),
                }
            }
            Err(e) => Listed { file: Some(file.to_owned()), failed: Some(e.to_string()), ..Listed::default() },
        }
    }

    /// Whether this is what `file` came to: it is not read again for being named again.
    pub(crate) fn is_of(&self, file: Option<&Path>) -> bool {
        self.file.as_deref() == file
    }

    /// Those kept out: by the list, and by hand. What is by hand and is no address is
    /// passed over here; it is refused where it is said ([`crate::Engine::ban`]).
    pub(crate) fn with(&self, by_hand: &[String]) -> KeptOut {
        let by_hand = by_hand.iter().filter_map(|said| kept_out::range(said));
        KeptOut::of(self.ranges.iter().copied().chain(by_hand))
    }
}

/// The file of the settings, if one is named there.
pub(crate) fn file_of(named: Option<&PathBuf>) -> Option<&Path> {
    named.map(PathBuf::as_path).filter(|file| !file.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_read_once_and_what_is_named_by_hand_is_kept_out_with_it() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-kept-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("list.p2p");
        std::fs::write(&file, "Somebody:1.2.3.0-1.2.3.255\nnot a line\n").unwrap();
        let listed = Listed::read(Some(&file));
        assert!(listed.is_of(Some(&file)) && !listed.is_of(None) && listed.failed.is_none());
        assert_eq!(listed.lines_unread, 1);
        let out = listed.with(&["10.0.0.0/8".into(), "nobody".into(), "2001:db8::1".into()]);
        for (ip, is_out) in [("1.2.3.4", true), ("10.9.8.7", true), ("2001:db8::1", true), ("1.2.4.1", false)] {
            assert_eq!(out.has(ip.parse().unwrap()), is_out, "{ip}");
        }
        // A file that is no list keeps nobody out, and says so; nor does one that is not there.
        std::fs::write(&file, "<html>not found</html>\n").unwrap();
        let listed = Listed::read(Some(&file));
        assert!(listed.failed.is_some() && listed.with(&[]).is_empty());
        let gone = Listed::read(Some(&dir.join("none")));
        assert!(
            gone.failed.is_some()
                && gone.is_of(Some(&dir.join("none")))
                && gone.with(&["8.8.8.8".into()]).ranges() == 1
        );
        assert!(Listed::read(None).failed.is_none() && file_of(Some(&PathBuf::new())).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
