//! A file of a torrent, read while the torrent is still coming.
//!
//! Whatever plays a film reads its file from where it is, forward, and goes elsewhere
//! in it when whoever watches does. A [`FileStream`] is such a reader: what it asks
//! for and is here is read from the disk, and what is not here is waited for, and
//! fetched before anything else the torrent wants (`torrent_core::stream`). It reads
//! through the torrent's own disk thread, which is the one place that knows what of
//! a piece has been written; and it takes no part in what peers are asked beyond
//! saying where it is.

use std::{
    future::Future,
    io::{self, SeekFrom},
    pin::Pin,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use tokio::{
    io::{AsyncRead, AsyncSeek, ReadBuf},
    sync::{mpsc, oneshot},
};
use torrent_core::{
    bitfield::Bitfield,
    layout::Layout,
    stream::{self, Ahead},
};

use crate::{client::Event, disk::Job};

/// The most read of the disk at once for a reader: it is held in memory until taken.
const AT_ONCE: u32 = 256 * 1024;
/// The most readers of one torrent's files at once.
const MOST_READERS: usize = 64;

/// Where a reader is, for the torrent to see without being told: a reader that reads
/// what it holds already says nothing to anybody.
pub(crate) struct Reader {
    file: usize,
    at: AtomicU64,
    /// The torrent has stopped where it stands, and says so to every reader.
    stopped: AtomicBool,
}

type Given = oneshot::Sender<io::Result<Vec<u8>>>;

/// What one that reads a file is told when the file is not wanted, and what it reads
/// of it is not here and will not come.
pub(crate) const NOT_WANTED: &str = "the file is not one of those that are wanted";
/// Why nothing comes of a torrent that has to do with nobody but what is here.
pub(crate) const NOT_COMING: &str = "the torrent has to do with nobody as it stands, and no more of it comes";

/// What a reader asks of its torrent.
pub(crate) enum Ask {
    /// To read a file: the answer is where it is to say it is, and how long the file is.
    Open { file: usize, answer: oneshot::Sender<Result<(Arc<Reader>, u64), String>> },
    /// Bytes of its file from `at`: as many as there are in the piece that byte is in,
    /// and no more than [`AT_ONCE`]; none, at the end of the file.
    Read { reader: Arc<Reader>, at: u64, answer: Given },
}

/// Bytes a reader waits for, of a piece that is not here yet.
struct Waiting {
    piece: u32,
    begin: u32,
    length: u32,
    answer: Given,
}

/// The readers of one torrent's files, as the torrent keeps them.
#[derive(Default)]
pub(crate) struct Readers {
    readers: Vec<Weak<Reader>>,
    waiting: Vec<Waiting>,
    /// What the torrent was last told is pressing.
    urgent: Vec<u32>,
}

impl Readers {
    pub(crate) fn open(&mut self, layout: &Layout, file: usize) -> Result<(Arc<Reader>, u64), String> {
        let Some(extent) = layout.files().get(file) else { return Err("the torrent has no such file".to_owned()) };
        self.readers.retain(|reader| reader.strong_count() > 0);
        if self.readers.len() >= MOST_READERS {
            return Err("too many are reading this torrent's files".to_owned());
        }
        let reader = Arc::new(Reader { file, at: AtomicU64::new(0), stopped: AtomicBool::new(false) });
        self.readers.push(Arc::downgrade(&reader));
        Ok((reader, extent.length))
    }

    /// Bytes of a reader's file are asked for. Where their piece is here, what the disk
    /// is to be asked; where it is not, they wait for it ([`Readers::saved`]), unless
    /// it does not come, which `comes` says with why.
    pub(crate) fn read(
        &mut self,
        layout: &Layout,
        have: &Bitfield,
        reader: &Reader,
        at: u64,
        comes: impl Fn(u32) -> Result<(), &'static str>,
        answer: Given,
    ) -> Option<Job> {
        // Whoever went elsewhere in its file, or went away, waits for nothing.
        self.waiting.retain(|waiting| !waiting.answer.is_closed());
        let place = layout.place_of(reader.file, at).zip(layout.files().get(reader.file));
        let Some(((piece, begin), file)) = place else {
            let _ = answer.send(Ok(Vec::new()));
            return None;
        };
        let in_file = u32::try_from(file.length - at).unwrap_or(u32::MAX);
        let length = (layout.piece_len(piece) - begin).min(in_file).min(AT_ONCE);
        if have.get(piece) {
            return Some(Job::Give { piece, begin, length, answer });
        }
        if let Err(why) = comes(piece) {
            let _ = answer.send(Err(io::Error::other(why)));
            return None;
        }
        self.waiting.push(Waiting { piece, begin, length, answer });
        None
    }

    /// Which files are wanted has changed: whoever waits for a piece that will not
    /// come now is told so, and waits no longer.
    pub(crate) fn chosen(&mut self, comes: impl Fn(u32) -> bool) {
        for waiting in std::mem::take(&mut self.waiting) {
            if comes(waiting.piece) {
                self.waiting.push(waiting);
            } else {
                let _ = waiting.answer.send(Err(io::Error::other(NOT_WANTED)));
            }
        }
    }

    /// A piece is here, and is being written: what the disk is to be asked for those
    /// that waited for it, after it has been asked to write.
    pub(crate) fn saved(&mut self, piece: u32) -> Vec<Job> {
        let (now, still): (Vec<Waiting>, Vec<Waiting>) =
            std::mem::take(&mut self.waiting).into_iter().partition(|waiting| waiting.piece == piece);
        self.waiting = still;
        now.into_iter()
            .map(|Waiting { piece, begin, length, answer }| Job::Give { piece, begin, length, answer })
            .collect()
    }

    /// The pieces the readers wait for, the most pressing first, if they are not what
    /// the torrent was last told: readers move, and go, and pieces come.
    pub(crate) fn pressing(&mut self, layout: &Layout, have: &Bitfield) -> Option<&[u32]> {
        if self.readers.is_empty() && self.urgent.is_empty() {
            return None;
        }
        self.readers.retain(|reader| reader.strong_count() > 0);
        let readers: Vec<stream::Reader> = self
            .readers
            .iter()
            .filter_map(Weak::upgrade)
            .map(|reader| stream::Reader { file: reader.file, at: reader.at.load(Ordering::Relaxed) })
            .collect();
        let urgent = stream::urgent(layout, have, &readers, Ahead::default());
        (urgent != self.urgent).then(|| {
            self.urgent = urgent;
            &self.urgent[..]
        })
    }

    /// Nothing more will come, and nothing more can be read: those that wait are told
    /// so by there being nobody to answer them, and the others when they next read.
    pub(crate) fn let_go(&mut self) {
        self.waiting.clear();
        for reader in self.readers.iter().filter_map(Weak::upgrade) {
            reader.stopped.store(true, Ordering::Relaxed);
        }
    }
}

type Coming = Pin<Box<dyn Future<Output = io::Result<Vec<u8>>> + Send>>;

/// A file of a torrent, to be read from anywhere in it while the torrent comes
/// ([`crate::Handle::stream`]). Reading what is not here yet waits until it is, and
/// what is waited for is fetched before anything else; the torrent stopped, reading
/// fails. Dropped, it presses for nothing more.
pub struct FileStream {
    events: mpsc::Sender<Event>,
    reader: Arc<Reader>,
    length: u64,
    at: u64,
    /// What was read of the disk and has not all been taken: the bytes from `held_at`.
    held: Vec<u8>,
    held_at: u64,
    /// What has been asked for and has not come: the bytes from there.
    coming: Option<(u64, Coming)>,
}

impl FileStream {
    pub(crate) fn new(events: mpsc::Sender<Event>, reader: Arc<Reader>, length: u64) -> FileStream {
        FileStream { events, reader, length, at: 0, held: Vec::new(), held_at: 0, coming: None }
    }

    /// How long the file is.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u64 {
        self.length
    }

    /// Where in the file it is.
    pub fn position(&self) -> u64 {
        self.at
    }

    fn ask(&self) -> Coming {
        let (events, reader, at) = (self.events.clone(), self.reader.clone(), self.at);
        Box::pin(async move {
            let stopped = || io::Error::new(io::ErrorKind::BrokenPipe, "the torrent was stopped");
            let (answer, given) = oneshot::channel();
            events.send(Event::Stream(Ask::Read { reader, at, answer })).await.map_err(|_| stopped())?;
            given.await.map_err(|_| stopped())?
        })
    }
}

impl AsyncRead for FileStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        // The torrent stopped, nothing more is read: not what is held of it either,
        // which whoever reads would take for a file that is still coming.
        if this.events.is_closed() || this.reader.stopped.load(Ordering::Relaxed) {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "the torrent was stopped")));
        }
        loop {
            if this.at >= this.length || buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            let held = this.at.checked_sub(this.held_at).filter(|from| *from < this.held.len() as u64);
            if let Some(from) = held {
                let from = from as usize;
                let taken = (this.held.len() - from).min(buf.remaining());
                buf.put_slice(&this.held[from..from + taken]);
                this.at += taken as u64;
                this.reader.at.store(this.at, Ordering::Relaxed);
                return Poll::Ready(Ok(()));
            }
            match &mut this.coming {
                Some((from, coming)) if *from == this.at => {
                    let Poll::Ready(given) = coming.as_mut().poll(cx) else { return Poll::Pending };
                    this.coming = None;
                    let bytes = given?;
                    if bytes.is_empty() {
                        return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
                    }
                    (this.held, this.held_at) = (bytes, this.at);
                }
                // Nothing is asked for yet, or what is was asked for from somewhere
                // it has since gone from: that is waited for no more.
                _ => this.coming = Some((this.at, this.ask())),
            }
        }
    }
}

impl AsyncSeek for FileStream {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let to = match position {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.length.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        let Some(to) = to else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "before the beginning of the file"));
        };
        // What was asked for from where it was is waited for no more, and is not read
        // of the disk for nobody.
        if self.coming.as_ref().is_some_and(|(from, _)| *from != to) {
            self.coming = None;
        }
        // Past the end is somewhere to be, as it is in any file: there is nothing there.
        self.at = to;
        self.reader.at.store(to, Ordering::Relaxed);
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout::end_to_end(1000, [2500, 600_000]).unwrap()
    }

    #[test]
    fn what_is_here_is_read_and_what_is_not_waits_for_its_piece() {
        let layout = layout();
        let mut have = Bitfield::new(layout.piece_count());
        have.set(1, true);
        let mut readers = Readers::default();
        assert!(readers.open(&layout, 2).is_err());
        let (reader, length) = readers.open(&layout, 0).unwrap();
        assert_eq!(length, 2500);
        let ask = || oneshot::channel::<io::Result<Vec<u8>>>();
        let job = |job: Option<Job>| match job {
            Some(Job::Give { piece, begin, length, .. }) => Some((piece, begin, length)),
            _ => None,
        };

        // A piece that is here is read to its end, or to the file's, and no further.
        let (answer, _given) = ask();
        assert_eq!(job(readers.read(&layout, &have, &reader, 1200, |_| Ok(()), answer)), Some((1, 200, 800)));
        // One that is not here is waited for, and read when it is.
        let (answer, mut given) = ask();
        assert_eq!(job(readers.read(&layout, &have, &reader, 2100, |_| Ok(()), answer)), None);
        assert!(given.try_recv().is_err());
        assert!(readers.saved(1).is_empty());
        assert_eq!(readers.saved(2).into_iter().map(|give| job(Some(give))).collect::<Vec<_>>(), [Some((2, 100, 400))]);
        assert!(readers.saved(2).is_empty());
        // One that is not here and will not come, its file being wanted no more, is not
        // waited for; and whoever waits when that is said is told, and waits no more.
        let (answer, mut given) = ask();
        assert_eq!(job(readers.read(&layout, &have, &reader, 2100, |_| Err(NOT_WANTED), answer)), None);
        assert_eq!(given.try_recv().unwrap().unwrap_err().to_string(), NOT_WANTED);
        let (answer, mut given) = ask();
        assert_eq!(job(readers.read(&layout, &have, &reader, 2100, |_| Ok(()), answer)), None);
        readers.chosen(|piece| piece == 2);
        assert!(given.try_recv().is_err() && readers.waiting.len() == 1);
        readers.chosen(|piece| piece != 2);
        assert_eq!(given.try_recv().unwrap().unwrap_err().to_string(), NOT_WANTED);
        assert!(readers.waiting.is_empty());
        // At the end of the file there is nothing, and that is the answer.
        let (answer, mut given) = ask();
        assert_eq!(job(readers.read(&layout, &have, &reader, 2500, |_| Ok(()), answer)), None);
        assert_eq!(given.try_recv().unwrap().unwrap(), []);
        // Of a long piece, so much at once and no more.
        let long = Layout::end_to_end(1 << 20, [3 << 20]).unwrap();
        let mut all = Bitfield::new(3);
        all.set(1, true);
        let (reader, _) = readers.open(&long, 0).unwrap();
        let (answer, _given) = ask();
        assert_eq!(job(readers.read(&long, &all, &reader, (1 << 20) + 5, |_| Ok(()), answer)), Some((1, 5, AT_ONCE)));
    }

    #[test]
    fn the_torrent_is_told_what_is_pressing_when_that_changes_and_one_that_went_waits_for_nothing() {
        let layout = layout();
        let mut have = Bitfield::new(layout.piece_count());
        let mut readers = Readers::default();
        assert_eq!(readers.pressing(&layout, &have), None);
        let (first, _) = readers.open(&layout, 0).unwrap();
        assert_eq!(readers.pressing(&layout, &have), Some(&[0, 1, 2][..]));
        assert_eq!(readers.pressing(&layout, &have), None);
        // It reads on, a piece comes, another begins to read: each is something to tell.
        first.at.store(1500, Ordering::Relaxed);
        assert_eq!(readers.pressing(&layout, &have), Some(&[1, 2][..]));
        have.set(1, true);
        assert_eq!(readers.pressing(&layout, &have), Some(&[2][..]));
        let (second, _) = readers.open(&layout, 1).unwrap();
        second.at.store(597_400, Ordering::Relaxed);
        assert_eq!(readers.pressing(&layout, &have), Some(&[599, 2, 600, 601, 602][..]));
        // One that waited and went away waits no more, and presses for nothing.
        let (answer, given) = oneshot::channel();
        assert!(readers.read(&layout, &have, &second, 597_400, |_| Ok(()), answer).is_none());
        drop((second, given));
        assert_eq!(readers.pressing(&layout, &have), Some(&[2][..]));
        let (answer, _given) = oneshot::channel();
        assert!(readers.read(&layout, &have, &first, 2000, |_| Ok(()), answer).is_none());
        assert_eq!(readers.waiting.len(), 1);
        // And no more than so many read at once.
        let many: Vec<_> = (1..MOST_READERS).map(|_| readers.open(&layout, 0).unwrap()).collect();
        assert!(readers.open(&layout, 0).is_err());
        drop(many);
        assert!(readers.open(&layout, 0).is_ok());
        // The torrent stopped where it stands, every reader there is knows of it.
        assert!(!first.stopped.load(Ordering::Relaxed));
        readers.let_go();
        assert!(first.stopped.load(Ordering::Relaxed) && readers.waiting.is_empty());
        drop(first);
        assert_eq!(readers.pressing(&layout, &have), Some(&[][..]));
        assert_eq!(readers.pressing(&layout, &have), None);
    }
}
