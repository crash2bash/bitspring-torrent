//! How each torrent is to be treated: its priority, its own speed limits, the priorities of
//! its files, its place in the queue. Kept in `torrents.json` in the state folder, beside
//! the session's own list, which knows none of this.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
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

/// For how long a torrent that has everything goes on giving it to others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "lowercase")]
pub enum SeedRule {
    /// As the settings say for all torrents.
    #[default]
    Common,
    /// Until a person stops it, whatever the settings say.
    Forever,
    /// By limits of its own, in place of the settings': it stops at whichever is reached
    /// first. With neither it is `Forever`.
    Own {
        /// Bytes given over the torrent's size.
        ratio: Option<f32>,
        /// Minutes spent seeding.
        minutes: Option<u32>,
    },
}

impl SeedRule {
    /// The limits that hold for a torrent with this rule, the settings' being `common`.
    pub(crate) fn limits(self, common: (Option<f32>, Option<u32>)) -> (Option<f32>, Option<u32>) {
        match self {
            SeedRule::Common => common,
            SeedRule::Forever => (None, None),
            SeedRule::Own { ratio, minutes } => (ratio, minutes),
        }
    }
}

/// Whether a torrent has seeded enough: it has given `uploaded` bytes of a `size` it has
/// whole, and has spent `seeded_secs` seeding. A limit of nothing is no limit.
pub(crate) fn seeded_enough(uploaded: u64, size: u64, seeded_secs: u64, (ratio, minutes): (Option<f32>, Option<u32>)) -> bool {
    let by_ratio = ratio.filter(|r| *r > 0.0).is_some_and(|r| size > 0 && uploaded as f64 >= f64::from(r) * size as f64);
    let by_time = minutes.filter(|m| *m > 0).is_some_and(|m| seeded_secs >= u64::from(m) * 60);
    by_ratio || by_time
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
    /// Bytes given to others, over every run: the session counts from each start anew.
    pub uploaded: u64,
    /// Seconds spent seeding (running, with everything asked for there), over every run.
    pub seeded_secs: u64,
    /// For how long it seeds.
    pub seeding: SeedRule,
    /// Started by a person with its limit already reached: it seeds until a person stops it.
    pub seed_on: bool,
    /// The category it is in, of those in the settings; one at the most.
    pub category: Option<String>,
    /// The tags on it, as many as are wanted.
    pub tags: BTreeSet<String>,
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

    /// Writes down what several torrents have given and for how long they have seeded,
    /// saving the book once.
    pub fn count(&self, counts: &[(String, u64, u64)]) {
        let mut pages = self.pages.lock().unwrap();
        let mut changed = false;
        for (id, uploaded, seeded_secs) in counts {
            let page = pages.entry(id.clone()).or_default();
            if (page.uploaded, page.seeded_secs) != (*uploaded, *seeded_secs) {
                (page.uploaded, page.seeded_secs) = (*uploaded, *seeded_secs);
                changed = true;
            }
        }
        // (Nothing given and nothing seeded is a page of defaults, and is not kept.)
        pages.retain(|_, page| *page != Care::default());
        if changed {
            self.save(&pages);
        }
    }

    /// A category has another name now, or is no more: every torrent that was in it is
    /// in the one named, or in none. Saves the book once.
    pub fn recategorize(&self, from: &str, to: Option<&str>) {
        let mut pages = self.pages.lock().unwrap();
        let mut changed = false;
        for page in pages.values_mut().filter(|p| p.category.as_deref() == Some(from)) {
            page.category = to.map(str::to_owned);
            changed = true;
        }
        pages.retain(|_, page| *page != Care::default());
        if changed {
            self.save(&pages);
        }
    }

    /// Every tag that is on some torrent, each once, in order.
    pub fn tags(&self) -> Vec<String> {
        let pages = self.pages.lock().unwrap();
        pages.values().flat_map(|p| p.tags.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect()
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
    fn when_a_torrent_has_seeded_enough() {
        const GIB: u64 = 1 << 30;
        // No limit: never.
        assert!(!seeded_enough(100 * GIB, GIB, 1_000_000, (None, None)));
        assert!(!seeded_enough(100 * GIB, GIB, 1_000_000, (Some(0.0), Some(0))));
        // By what it gave, of its size.
        assert!(!seeded_enough(2 * GIB - 1, GIB, 0, (Some(2.0), None)));
        assert!(seeded_enough(2 * GIB, GIB, 0, (Some(2.0), None)));
        assert!(seeded_enough(GIB / 2, GIB, 0, (Some(0.5), None)));
        // By the time, in minutes.
        assert!(!seeded_enough(0, GIB, 89 * 60 + 59, (None, Some(90))));
        assert!(seeded_enough(0, GIB, 90 * 60, (None, Some(90))));
        // Whichever comes first.
        assert!(seeded_enough(0, GIB, 600, (Some(5.0), Some(10))));
        assert!(seeded_enough(5 * GIB, GIB, 0, (Some(5.0), Some(10))));
        // A torrent of nothing has no ratio.
        assert!(!seeded_enough(0, 0, 0, (Some(1.0), None)));

        // The rule of a torrent over the settings'.
        let common = (Some(2.0), Some(60));
        assert_eq!(SeedRule::Common.limits(common), common);
        assert_eq!(SeedRule::Forever.limits(common), (None, None));
        assert_eq!(SeedRule::Own { ratio: None, minutes: Some(5) }.limits(common), (None, Some(5)));
        // As the interface writes it.
        assert_eq!(serde_json::to_string(&SeedRule::Own { ratio: Some(1.5), minutes: None }).unwrap(), r#"{"rule":"own","ratio":1.5,"minutes":null}"#);
        assert_eq!(serde_json::from_str::<SeedRule>(r#"{"rule":"forever"}"#).unwrap(), SeedRule::Forever);
        assert_eq!(serde_json::from_str::<SeedRule>(r#"{"rule":"common"}"#).unwrap(), SeedRule::Common);
    }

    #[test]
    fn a_book_counts() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-count", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("torrents.json");
        let book = Book::open(file.clone());
        book.change("a", |c| c.priority = Priority::High);
        book.count(&[("a".into(), 10, 3), ("b".into(), 7, 0), ("c".into(), 0, 0)]);
        let again = Book::open(file.clone());
        assert_eq!((again.get("a").uploaded, again.get("a").seeded_secs, again.get("a").priority), (10, 3, Priority::High));
        assert_eq!(again.get("b").uploaded, 7);
        // Nothing to say of "c": no page for it.
        assert!(!std::fs::read_to_string(&file).unwrap().contains("\"c\""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn priorities_as_the_interface_writes_them() {
        assert_eq!(serde_json::to_string(&Priority::High).unwrap(), r#""high""#);
        assert_eq!(serde_json::from_str::<Priority>(r#""low""#).unwrap(), Priority::Low);
        assert!(Priority::High > Priority::Normal && Priority::Normal > Priority::Low);
    }
}
