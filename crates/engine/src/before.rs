//! What the engine before this one left of a session.
//!
//! It kept, in a folder of its own inside the state folder (`session`), a list of its
//! torrents (`session.json`), and beside it, by each torrent's hash, the torrent's file
//! (`<hash>.torrent`) and which of its pieces were here (`<hash>.bitv`): a bit for each,
//! the first piece the highest bit of the first byte, as peers are told it.
//!
//! This reads that, and changes nothing of it. What is made of what it says is not
//! decided here: the bits above all are another engine's word, written some time
//! after the pieces and never made safe with them, and are no more than that.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::Deserialize;

/// The most that is read of the list, of a torrent's file, and of its bits: more is
/// not what that engine wrote. (Bits for a hundred million pieces are 12 MiB.)
const LIST_LARGEST: u64 = 64 << 20;
const TORRENT_LARGEST: u64 = 64 << 20;
const BITS_LARGEST: u64 = 16 << 20;

/// A torrent as it was left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Left {
    /// Its number in the list, which is the order the torrents were added in.
    pub order: usize,
    pub info_hash: [u8; 20],
    /// The folder its files are straight in, whatever it is called: of a torrent of
    /// many files a folder of its own, of one file the folder that file is in.
    pub folder: PathBuf,
    pub paused: bool,
    /// Its trackers as they were when it was left, in their tiers.
    pub trackers: Vec<Vec<String>>,
    /// Its web seeds as they were; where that was not written down, they are those its
    /// file names.
    pub web_seeds: Option<Vec<String>>,
    /// The files that are wanted, by their numbers, if not all of them are.
    pub only_files: Option<Vec<usize>>,
}

impl Left {
    /// Its file, if one was kept beside the list in `session`: of a link whose
    /// description never came there is none. Read when it is asked for, and not kept
    /// with the list: the files of a thousand torrents are more than is to be held at
    /// once. One that is there and cannot be read is an error, and not one that is
    /// not there: it is no link's.
    pub fn torrent(&self, session: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(self.beside(session, "torrent", TORRENT_LARGEST)?.filter(|bytes| !bytes.is_empty()))
    }

    /// The bits of which pieces were here, as they were written, if they were; see
    /// [`had`].
    pub fn bits(&self, session: &Path) -> io::Result<Option<Vec<u8>>> {
        self.beside(session, "bitv", BITS_LARGEST)
    }

    /// What is kept beside the list by the torrent's hash, as that engine wrote it,
    /// in the small letters of sixteen: nothing a name could lead anywhere with.
    fn beside(&self, session: &Path, ending: &str, most: u64) -> io::Result<Option<Vec<u8>>> {
        let hash: String = self.info_hash.iter().map(|byte| format!("{byte:02x}")).collect();
        read_at_most(&session.join(format!("{hash}.{ending}")), most)
    }
}

/// What was left: the torrents in the order they were added in, and how many more the
/// list has that could not be made out.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Before {
    pub torrents: Vec<Left>,
    pub unread: usize,
}

/// The list, which is one only with its torrents in it, however few.
#[derive(Deserialize)]
struct List {
    torrents: BTreeMap<String, serde_json::Value>,
}

/// A torrent of the list, with all that engine always wrote of one: an entry
/// without some of it is not one of its, and is not guessed at. One it stopped is
/// not to be started for want of a word.
#[derive(Deserialize)]
struct Entry {
    info_hash: String,
    trackers: Vec<String>,
    #[serde(default)]
    tracker_tiers: Vec<u32>,
    #[serde(default)]
    web_seeds: Option<Vec<String>>,
    output_folder: PathBuf,
    only_files: Option<Vec<usize>>,
    is_paused: bool,
}

/// Reads what was left in `session`, the folder that engine kept its list in. Where
/// there is no list there was no session, and nothing is left; a list that cannot be
/// read, or is not one, is an error, and whoever asked decides what becomes of it.
pub(crate) fn read(session: &Path) -> io::Result<Before> {
    let Some(list) = read_at_most(&session.join("session.json"), LIST_LARGEST)? else {
        return Ok(Before::default());
    };
    let list: List = serde_json::from_slice(&list).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut before = Before::default();
    for (number, entry) in list.torrents {
        // One that cannot be made out does not take the others with it.
        let read = number.parse::<usize>().ok().zip(serde_json::from_value::<Entry>(entry).ok());
        let Some((order, entry, info_hash)) = read.and_then(|(order, entry)| {
            let info_hash = from_hex(&entry.info_hash)?;
            Some((order, entry, info_hash))
        }) else {
            before.unread += 1;
            continue;
        };
        before.torrents.push(Left {
            order,
            info_hash,
            folder: entry.output_folder,
            paused: entry.is_paused,
            trackers: tiers(entry.trackers, &entry.tracker_tiers),
            web_seeds: entry.web_seeds,
            only_files: entry.only_files,
        });
    }
    before.torrents.sort_by_key(|left| left.order);
    Ok(before)
}

/// Which pieces the bits say were here, of a torrent of so many: nothing if they are
/// not the bits of so many, which is so of another torrent's, and of a file cut short.
pub(crate) fn had(bits: &[u8], pieces: u32) -> Option<Vec<bool>> {
    let pieces = pieces as usize;
    if bits.len() != pieces.div_ceil(8) {
        return None;
    }
    Some((0..pieces).map(|piece| bits[piece / 8] & (0x80 >> (piece % 8)) != 0).collect())
}

/// The trackers in their tiers. Each has the number of its tier beside it, from 0; what
/// was written before there were tiers has none, and each tracker is a tier of its own.
fn tiers(trackers: Vec<String>, of: &[u32]) -> Vec<Vec<String>> {
    if of.len() != trackers.len() {
        return trackers.into_iter().map(|tracker| vec![tracker]).collect();
    }
    let mut tiers: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for (tracker, tier) in trackers.into_iter().zip(of) {
        tiers.entry(*tier).or_default().push(tracker);
    }
    tiers.into_values().collect()
}

fn from_hex(hex: &str) -> Option<[u8; 20]> {
    let hex = hex.as_bytes();
    if hex.len() != 40 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut hash = [0; 20];
    for (byte, pair) in hash.iter_mut().zip(hex.chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

/// A file's bytes if it is there, and an error if it is longer than it may be.
fn read_at_most(path: &Path, most: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is longer than it may be", path.display())));
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use librqbit::{
        AddTorrent, AddTorrentOptions, MakeProgress, MakeTorrentOptions, Session, SessionOptions,
        SessionPersistenceConfig, make_torrent,
    };

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-engine-before-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hex(hash: &[u8; 20]) -> String {
        hash.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// That engine itself is had to leave a session, with nobody to talk to, and what
    /// it left is read: so what is read is what it writes, and not what is thought of it.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_the_engine_before_this_one_leaves_is_read_as_it_left_it() {
        let dir = scratch("left");
        let (source, files, session_in) =
            (dir.join("source/named"), dir.join("files/as it is called"), dir.join("session"));
        fs::create_dir_all(source.join("b")).unwrap();
        fs::write(source.join("a.bin"), vec![7; 40_000]).unwrap();
        fs::write(source.join("b/c.bin"), vec![9; 5_000]).unwrap();
        let tiers = vec![
            vec!["http://127.0.0.1:1/first".to_owned(), "http://127.0.0.1:1/second".to_owned()],
            vec!["http://127.0.0.1:1/third".to_owned()],
        ];
        let options =
            MakeTorrentOptions { piece_length: Some(16 * 1024), trackers: tiers.clone(), ..Default::default() };
        let made = make_torrent(&source, &options, &MakeProgress::default()).unwrap();
        // Of its two files the first is where the torrent is added, and the second is
        // not: two pieces of the three are here, the last having something of both.
        fs::create_dir_all(&files).unwrap();
        fs::copy(source.join("a.bin"), files.join("a.bin")).unwrap();

        let options = SessionOptions {
            dht: None,
            listen: None,
            disable_local_service_discovery: true,
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json { folder: Some(session_in.clone()) }),
            ..Default::default()
        };
        let session = Session::new_with_opts(dir.join("files"), options).await.unwrap();
        let add = AddTorrentOptions {
            paused: true,
            overwrite: true,
            output_folder: Some(files.to_string_lossy().into_owned()),
            ..Default::default()
        };
        session.add_torrent(AddTorrent::from_bytes(made.bytes.clone()), Some(add)).await.unwrap();
        let bits = session_in.join(format!("{}.bitv", hex(&made.info_hash.0)));
        for _ in 0..600 {
            if bits.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        session.stop().await;

        let before = read(&session_in).unwrap();
        assert_eq!(before.unread, 0);
        let [left] = &before.torrents[..] else { panic!("one torrent was left: {before:?}") };
        assert_eq!((left.order, left.info_hash, left.paused), (0, made.info_hash.0, true));
        assert_eq!(left.folder, files);
        assert_eq!(left.trackers, tiers);
        assert_eq!(left.web_seeds, Some(Vec::new()));
        assert_eq!(left.only_files, None);
        assert_eq!(left.torrent(&session_in).unwrap().as_deref(), Some(&made.bytes[..]));
        assert_eq!(had(&left.bits(&session_in).unwrap().unwrap(), made.pieces), Some(vec![true, true, false]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn of_a_list_written_by_hand_what_can_be_made_out_is_and_the_rest_is_counted() {
        let dir = scratch("by-hand");
        // No list: no session was there, and nothing is left.
        assert_eq!(read(&dir).unwrap(), Before::default());
        // A list that is not one is said to be none.
        fs::write(dir.join("session.json"), b"{\"torrents\": [").unwrap();
        assert_eq!(read(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        // So is one that has no torrents in it, few or many: of none, it says so.
        fs::write(dir.join("session.json"), b"{}").unwrap();
        assert_eq!(read(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        fs::write(dir.join("session.json"), b"{\"torrents\": {}}").unwrap();
        assert_eq!(read(&dir).unwrap(), Before::default());

        let (first, second) = ([0x1a; 20], [0x2b; 20]);
        let list = format!(
            r#"{{"torrents": {{
                "7": {{"info_hash": "{}", "trackers": ["udp://a", "udp://b"], "output_folder": "/where/one is",
                       "only_files": [0, 2], "is_paused": false}},
                "2": {{"info_hash": "{}", "trackers": ["udp://a", "udp://b", "udp://c"], "tracker_tiers": [1, 0, 1],
                       "web_seeds": ["http://seed/"], "output_folder": "/where/two is", "only_files": null,
                       "is_paused": true, "something": "said later"}},
                "3": {{"info_hash": "not a hash", "trackers": [], "output_folder": "/", "only_files": null, "is_paused": true}},
                "4": {{"info_hash": "{}", "trackers": [], "output_folder": "/", "only_files": null}},
                "five": {{"info_hash": "{}", "trackers": [], "output_folder": "/", "only_files": null, "is_paused": true}}
            }}}}"#,
            hex(&first),
            hex(&second),
            hex(&first),
            hex(&first),
        );
        fs::write(dir.join("session.json"), list).unwrap();
        fs::write(dir.join(format!("{}.torrent", hex(&second))), b"d4:infod4:name1:xee").unwrap();
        fs::write(dir.join(format!("{}.bitv", hex(&second))), [0b1010_0000, 0b1000_0000]).unwrap();
        // A file of nothing is no torrent's file.
        fs::write(dir.join(format!("{}.torrent", hex(&first))), b"").unwrap();

        let before = read(&dir).unwrap();
        assert_eq!(before.unread, 3);
        let [two, seven] = &before.torrents[..] else { panic!("two of them can be made out: {before:?}") };
        assert_eq!(
            (two.order, two.info_hash, two.paused, &two.folder),
            (2, second, true, &PathBuf::from("/where/two is"))
        );
        // In their tiers, by the number beside each; and each a tier of its own
        // where there are no numbers.
        assert_eq!(two.trackers, vec![vec!["udp://b".to_owned()], vec!["udp://a".to_owned(), "udp://c".to_owned()]]);
        assert_eq!(two.web_seeds, Some(vec!["http://seed/".to_owned()]));
        assert_eq!(two.torrent(&dir).unwrap().as_deref(), Some(&b"d4:infod4:name1:xee"[..]));
        assert_eq!((seven.order, seven.info_hash, seven.paused), (7, first, false));
        assert_eq!(seven.trackers, vec![vec!["udp://a".to_owned()], vec!["udp://b".to_owned()]]);
        assert_eq!((&seven.web_seeds, &seven.only_files), (&None, &Some(vec![0, 2])));
        assert_eq!((seven.torrent(&dir).unwrap(), seven.bits(&dir).unwrap()), (None, None));
        // What is there and cannot be read is not what is not there.
        fs::remove_file(dir.join(format!("{}.torrent", hex(&first)))).unwrap();
        fs::create_dir(dir.join(format!("{}.torrent", hex(&first)))).unwrap();
        assert!(seven.torrent(&dir).is_err());

        // The bits, the first piece the highest of the first byte; and only of a
        // torrent of as many pieces as they are of.
        let bits = &two.bits(&dir).unwrap().unwrap();
        assert_eq!(had(bits, 9), Some(vec![true, false, true, false, false, false, false, false, true]));
        assert_eq!(had(bits, 16).map(|had| had.iter().filter(|here| **here).count()), Some(3));
        assert_eq!((had(bits, 8), had(bits, 17), had(&[], 0)), (None, None, Some(Vec::new())));
        fs::remove_dir_all(dir).unwrap();
    }
}
