//! How each torrent is to be treated: its priority, its own speed limits, the priorities of
//! its files, its place in the queue. Kept in `torrents.json` in the state folder, beside
//! the session's own list, which knows none of this.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

/// Of a torrent among torrents, and of a file among a torrent's files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

impl Priority {
    /// The parts of a divided speed limit a torrent takes: a high one twice a normal one's,
    /// a normal one twice a low one's. Nobody is left with nothing, which is what a strict
    /// order would do to the low ones for as long as a high one can use the whole limit.
    pub(crate) fn weight(self) -> f64 {
        match self {
            Priority::High => 4.,
            Priority::Normal => 2.,
            Priority::Low => 1.,
        }
    }
}

/// One torrent's page. Every field has a default, and a page of defaults is not kept.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Care {
    pub priority: Priority,
    /// Bytes per second; `None` for no limit of its own.
    pub download_limit: Option<u32>,
    pub upload_limit: Option<u32>,
    /// The files whose priority is not the normal one.
    pub files: BTreeMap<usize, Priority>,
    /// Downloaded from each file's start to its end, and not the rarest pieces first.
    pub in_order: bool,
    /// Stopped by the queue and not by a person: it starts when its turn comes.
    pub waiting: bool,
    /// Started past the queue ("start now"): it runs whatever the queue says and takes
    /// nobody's place in it.
    pub out_of_turn: bool,
}

pub(crate) struct Book {
    file: PathBuf,
    pages: Mutex<HashMap<String, Care>>,
}

impl Book {
    /// What was saved, or an empty book: a file that does not parse loses the priorities,
    /// not the torrents.
    pub fn open(file: PathBuf) -> Self {
        let pages = std::fs::read(&file)
            .ok()
            .and_then(|bytes| match serde_json::from_slice(&bytes) {
                Ok(pages) => Some(pages),
                Err(e) => {
                    tracing::warn!("{}: {e}; every torrent starts with no limits and normal priority", file.display());
                    None
                }
            })
            .unwrap_or_default();
        Self { file, pages: Mutex::new(pages) }
    }

    pub fn get(&self, id: &str) -> Care {
        self.pages.lock().unwrap().get(id).cloned().unwrap_or_default()
    }

    /// Changes a torrent's page and saves the book if that changed anything. Returns the page.
    pub fn change(&self, id: &str, change: impl FnOnce(&mut Care)) -> Care {
        let mut pages = self.pages.lock().unwrap();
        let before = pages.get(id).cloned().unwrap_or_default();
        let mut after = before.clone();
        change(&mut after);
        if after != before {
            if after == Care::default() {
                pages.remove(id);
            } else {
                pages.insert(id.to_owned(), after.clone());
            }
            self.save(&pages);
        }
        after
    }

    pub fn forget(&self, id: &str) {
        let mut pages = self.pages.lock().unwrap();
        if pages.remove(id).is_some() {
            self.save(&pages);
        }
    }

    fn save(&self, pages: &HashMap<String, Care>) {
        // Sorted, so the file reads the same from one save to the next.
        let sorted: BTreeMap<&String, &Care> = pages.iter().collect();
        let tmp = self.file.with_extension("json.tmp");
        let written = serde_json::to_vec_pretty(&sorted)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&tmp, bytes))
            .and_then(|()| std::fs::rename(&tmp, &self.file));
        // The change holds for this run either way; it is the next start that would not know.
        if let Err(e) = written {
            tracing::error!("saving {}: {e}", self.file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_book_remembers() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-book", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("torrents.json");

        let book = Book::open(file.clone());
        assert_eq!(book.get("a"), Care::default());
        book.change("a", |c| {
            c.priority = Priority::High;
            c.download_limit = Some(512 * 1024);
            c.files.insert(3, Priority::Low);
        });
        book.change("b", |c| c.waiting = true);

        let again = Book::open(file.clone());
        let a = again.get("a");
        assert_eq!((a.priority, a.download_limit, a.upload_limit), (Priority::High, Some(512 * 1024), None));
        assert_eq!(a.files.get(&3), Some(&Priority::Low));
        assert!(again.get("b").waiting);

        // A page back at its defaults is torn out, and a forgotten torrent's with it.
        again.change("b", |c| c.waiting = false);
        again.forget("a");
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "{}");

        // A file that is not a book is an empty one.
        std::fs::write(&file, b"not json").unwrap();
        assert_eq!(Book::open(file).get("a"), Care::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn priorities_as_the_interface_writes_them() {
        assert_eq!(serde_json::to_string(&Priority::High).unwrap(), r#""high""#);
        assert_eq!(serde_json::from_str::<Priority>(r#""low""#).unwrap(), Priority::Low);
        assert!(Priority::High > Priority::Normal && Priority::Normal > Priority::Low);
    }
}
