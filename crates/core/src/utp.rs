//! uTP: a connection over UDP that gives way to everything else on the line (BEP 29).
//!
//! A peer behind a router that lets nothing in can still be reached over UDP, where two
//! such peers can each send to the other and so open the way for one another; and most
//! of the peers there are speak this. So what TCP does is done again here, over
//! datagrams: what is sent is numbered, what arrives is said to have arrived, and what
//! is not said to have arrived in time is sent again.
//!
//! What is not done as TCP does it is how much is sent at once. TCP sends more until
//! something is lost, which is when the line's queue is full, and a full queue is a
//! second's wait for everything else that goes by that line: the page somebody is
//! opening, the call they are on. Here each packet says when it was sent and how long
//! the last one heard took to come, so each end knows how much longer its packets take
//! than the quickest of them did, which is how long they stand in a queue. More is sent
//! while that is under a tenth of a second and less when it is over (LEDBAT). A torrent
//! then takes what the line has to spare, and gives it back when something else wants
//! it.
//!
//! Nothing here sends or waits. A [`Connection`] is told what was heard and what time
//! it is, and says what datagram to send next and when to ask it again.

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use crate::time::Time;

/// What every packet starts with.
pub const HEADER: usize = 20;
/// The longest datagram written. No way between two machines is asked which packets it
/// can carry whole, so none is longer than what every way must: the least IPv6 may be
/// cut to, less what IPv6 and UDP put before it.
pub const DATAGRAM: usize = 1232;
/// The most of what is being said that goes in one packet: what is left when it also
/// says which packets have come, at the longest that is said.
const MOST: usize = DATAGRAM - HEADER - 2 - MASK;

/// How much is kept that has come and has not been read. What is said of it to the
/// other end is how much more it may send.
const RECEIVE: usize = 1 << 20;
/// How much is kept that was given to be sent and is in no packet yet.
const UNSENT: usize = 256 << 10;
/// How far past the next packet due one may be and still be kept for when the ones
/// before it come.
const MOST_AHEAD: u16 = MASK as u16 * 8;
/// The bytes it takes to say which of those have come.
const MASK: usize = 32;
/// How far behind the oldest packet not known to have arrived word of one may be and
/// be taken for the other end's: packets pass one another on the way, and not by more.
const LONG_AGO: usize = 512;
/// The most packets that are sent and not known to have arrived: far fewer than half
/// the numbers there are, so that which of two came first is never in doubt.
const MOST_SENT: usize = 8192;

/// How long packets may stand in a queue on the way: the delay that is aimed for.
const TARGET: u32 = 100_000;
/// The most the window grows by in one round trip once it is no longer doubling, bytes.
const GAIN: i128 = 3000;
const LEAST_WINDOW: usize = MOST;
const MOST_WINDOW: usize = 4 << 20;
const FIRST_WINDOW: usize = 4 * MOST;
/// The window grows only while it is what holds sending back: this long since it did.
const HELD_BACK_WITHIN: Duration = Duration::from_secs(1);

/// How long is waited for word of a packet before it is sent again: this at first,
/// then by how long word has been taking, and never less or more than these.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const SHORTEST_WAIT: Duration = Duration::from_millis(500);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// How many times in a row nothing is heard in that time before the other end is taken
/// to be gone: of one that was there, and of one that never answered.
const MOST_SILENT: u8 = 5;
const SYN_AGAIN: u8 = 2;
/// One with no room is knocked at this often, in case its saying it has room was lost.
const KNOCK: Duration = Duration::from_secs(5);
/// Something is said this often though there is nothing to say, so that the routers on
/// the way do not forget the two are talking.
const STILL_HERE: Duration = Duration::from_secs(29);
/// How long is waited, once the other end knows we are done, for it to say it is too:
/// from when it last said anything new.
const LINGER: Duration = Duration::from_secs(20);
/// How long a connection both ends are done with is kept, to say once more that the
/// other's last word came, should it not have heard so and say it again: this at the
/// least, and longer where word takes long to come, as it would be longer in saying so.
const LAST_WORD: Duration = Duration::from_secs(2);
/// How long after the one who asked said it has the answer it says so again, having
/// heard nothing to show that was heard: twice as long each time, a few times.
const HEARD_AGAIN: Duration = Duration::from_secs(1);
const HEARD_AGAINS: u8 = 3;
/// How long one who asked for a connection has to show it has the answer.
const UNMET: Duration = Duration::from_secs(10);

/// What a packet is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Some of what is being said.
    Data = 0,
    /// The last of it: nothing comes after.
    Fin = 1,
    /// Nothing but what has arrived.
    State = 2,
    /// There is no such connection here.
    Reset = 3,
    /// The first: asks for a connection.
    Syn = 4,
}

/// One datagram of uTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    pub kind: Kind,
    /// Which connection between the two machines it is of.
    pub conn: u16,
    /// When it was sent, microseconds by the sender's clock.
    pub sent: u32,
    /// How long the last packet the sender heard took to come to it: its clock then,
    /// less ours when we sent. Our clocks are not the same, so it says nothing by
    /// itself, and everything beside the least it has ever been.
    pub delay: u32,
    /// How many more bytes the sender has room for.
    pub window: u32,
    /// Its number.
    pub seq: u16,
    /// The number of the last packet the sender has, with every one before it.
    pub ack: u16,
    /// Which packets past the next one it has as well, a bit each: the first for the
    /// one two after `ack`. Empty where it says nothing of them.
    pub also: &'a [u8],
    pub data: &'a [u8],
}

impl<'a> Packet<'a> {
    /// Reads a datagram, if a packet of uTP is what it is.
    pub fn read(bytes: &'a [u8]) -> Option<Packet<'a>> {
        let (head, mut rest) = bytes.split_at_checked(HEADER)?;
        if head[0] & 0x0f != 1 {
            return None;
        }
        let kind = match head[0] >> 4 {
            0 => Kind::Data,
            1 => Kind::Fin,
            2 => Kind::State,
            3 => Kind::Reset,
            4 => Kind::Syn,
            _ => return None,
        };
        // What comes between the head and what is said: each thing says what the next
        // is, and takes two bytes at least, so there are no more than fit.
        let mut extension = head[1];
        let mut also: &[u8] = &[];
        while extension != 0 {
            let [next, length, after @ ..] = rest else { return None };
            let (inside, after) = after.split_at_checked(usize::from(*length))?;
            if extension == 1 {
                also = inside;
            }
            extension = *next;
            rest = after;
        }
        let two = |at: usize| u16::from_be_bytes([head[at], head[at + 1]]);
        let four = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        Some(Packet {
            kind,
            conn: two(2),
            sent: four(4),
            delay: four(8),
            window: four(12),
            seq: two(16),
            ack: two(18),
            also,
            data: rest,
        })
    }

    pub fn write(&self, into: &mut Vec<u8>) {
        // As many as can be said to be there, in fours as they are to be.
        let also = &self.also[..self.also.len().min(252) / 4 * 4];
        into.push((self.kind as u8) << 4 | 1);
        into.push(u8::from(!also.is_empty()));
        into.extend_from_slice(&self.conn.to_be_bytes());
        into.extend_from_slice(&self.sent.to_be_bytes());
        into.extend_from_slice(&self.delay.to_be_bytes());
        into.extend_from_slice(&self.window.to_be_bytes());
        into.extend_from_slice(&self.seq.to_be_bytes());
        into.extend_from_slice(&self.ack.to_be_bytes());
        if !also.is_empty() {
            into.extend_from_slice(&[0, also.len() as u8]);
            into.extend_from_slice(also);
        }
        into.extend_from_slice(self.data);
    }

    /// Which connection from the machine it came from it is for, by the number that
    /// connection goes by here ([`Connection::id`]). The first packet of a connection is
    /// marked with the number the one who asks will go by, and whoever answers goes by
    /// the one after it. A [`Kind::Reset`] may be marked with either end's number.
    pub fn to(&self) -> u16 {
        match self.kind {
            Kind::Syn => self.conn.wrapping_add(1),
            _ => self.conn,
        }
    }
}

/// What to answer a packet that is for no connection here, so that whoever sent it
/// stops: nothing, to one that says the same itself.
pub fn refusal(of: &Packet, now: Time) -> Option<Vec<u8>> {
    if of.kind == Kind::Reset {
        return None;
    }
    let mut refusal = Vec::with_capacity(HEADER);
    let sent = micros(now);
    Packet {
        kind: Kind::Reset,
        conn: of.conn,
        sent,
        delay: sent.wrapping_sub(of.sent),
        window: 0,
        seq: of.ack.wrapping_add(1),
        ack: of.seq,
        also: &[],
        data: &[],
    }
    .write(&mut refusal);
    Some(refusal)
}

/// Why a connection is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Each end said all it had and that it was done.
    Done,
    /// The other end says there is no such connection.
    Reset,
    /// The other end stopped answering, or never did.
    Silent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Asked for, and not answered yet.
    Opening,
    Open,
    Closed(Why),
}

/// A packet that was sent, or is to be, and is not known to have arrived.
struct Sent {
    kind: Kind,
    seq: u16,
    data: Vec<u8>,
    /// When it last went. Not yet, or not since it was found to be lost: it is to go.
    at: Option<Time>,
    /// How many times it has gone.
    times: u8,
    /// The other end says it has it, though not all before it.
    got: bool,
    /// It was sent again once already because later ones arrived and it had not.
    fast: bool,
}

/// How long our packets take to come to the other end, by what it says of them.
struct Delays {
    /// The least it was in each of the last minutes: the quickest of all is what the
    /// way takes with nothing queued on it. A way may change, and a clock run a little
    /// fast, so the quickest is not remembered for ever.
    least: [u32; 13],
    minute: usize,
    since: Time,
    /// The last few: the least of them is what it is now, with what one packet's luck
    /// added to it left out.
    lately: [u32; 3],
    count: usize,
}

/// Which of two readings of a clock that goes round is the earlier.
fn less(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

impl Delays {
    fn add(&mut self, delay: u32, now: Time) {
        if self.count == 0 {
            self.least = [delay; 13];
            self.lately = [delay; 3];
            self.since = now;
        }
        // A minute's least for each minute gone by: after a long while of nothing, all
        // that was known of the way is as old as that, and is let go of.
        let minutes = now.since(self.since).as_secs() / 60;
        if minutes > 0 {
            for _ in 0..minutes.min(self.least.len() as u64) {
                self.minute = (self.minute + 1) % self.least.len();
                self.least[self.minute] = delay;
            }
            self.since = now;
        } else if less(delay, self.least[self.minute]) {
            self.least[self.minute] = delay;
        }
        self.lately[self.count % self.lately.len()] = delay;
        self.count += 1;
    }

    /// How much longer packets take now than the quickest did, microseconds.
    fn queued(&self) -> u32 {
        if self.count == 0 {
            return 0;
        }
        let least =
            |of: &[u32]| of.iter().copied().fold(of[0], |least, one| if less(one, least) { one } else { least });
        let over = least(&self.lately).wrapping_sub(least(&self.least));
        if (over as i32) < 0 { 0 } else { over }
    }
}

fn micros(now: Time) -> u32 {
    now.micros() as u32
}

/// Whether the packet numbered `a` comes after the one numbered `b`: the numbers go
/// round, and the two are never half of them apart.
fn after(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) > 0
}

/// One connection, at one end.
pub struct Connection {
    state: State,
    /// The number packets for this end are marked with, and the one the other end's are.
    ours: u16,
    theirs: u16,
    /// This end asked for it.
    began: bool,
    /// The one who asked has been heard to know it was answered. Until then the one who
    /// answered says nothing of its own: its answer may be lost and given again, and the
    /// answer says which packet its first will be, which must then still be so.
    met: bool,

    /// The number the next new packet will have.
    seq: u16,
    /// What was put in packets and is not known to have arrived, in order.
    sent: VecDeque<Sent>,
    /// What was given to be sent and is in no packet yet.
    unsent: VecDeque<u8>,
    /// How many of `sent` are to go, and how many bytes of it are on the way.
    waiting: usize,
    flying: usize,
    /// How many bytes may be on the way at once, in 65536ths of a byte: it grows by
    /// less than a byte for each packet that arrives, when it is large.
    window: u64,
    /// While true the window doubles each round trip: until packets begin to queue, or
    /// it is as large as it was when they last did.
    starting: bool,
    threshold: usize,
    /// When the window last held back something there was to send.
    held_back: Option<Time>,
    /// When it was last halved for a packet lost.
    cut: Option<Time>,
    /// How many more bytes the other end said it has room for, and which packet said
    /// so, by what it said had arrived and when it was sent: packets pass one another
    /// on the way, and what an older one says of room is no longer so.
    their_window: usize,
    room_as_of: (u16, u32),
    /// How many numbers packets of ours have been given: word of one from before the
    /// first is not word of ours.
    used: u32,
    /// The one who asked: the number its question had, and when it says again that the
    /// answer came, and for which time, until something shows that was heard.
    asked: u16,
    heard_again: Option<(Time, u8)>,
    /// It has no room: when to knock next.
    shut: Option<Time>,
    /// How many times running the other end said only what it had said before.
    again: u8,
    /// How many times running nothing was heard in the time waited.
    silent: u8,
    wait: Duration,
    /// When the oldest of what is on the way is late.
    late: Option<Time>,
    /// How long word of a packet takes to come back, and how much that sways.
    trip: Option<(u64, u64)>,
    delays: Delays,
    /// Whoever uses it said it is done; the packet that says so is made; and the other
    /// end has it, since when.
    closing: bool,
    fin: bool,
    over: Option<Time>,
    /// Both ends are done, since when.
    both: Option<Time>,
    /// When it began, and when anything new last came of the other end.
    born: Time,
    fresh: Time,

    /// The number of the last packet that came with every one before it.
    ack: u16,
    /// Packets that came before others due before them.
    ahead: BTreeMap<u16, Vec<u8>>,
    ahead_bytes: usize,
    /// What came, in order, and has not been read.
    got: VecDeque<u8>,
    /// The number of the other end's last packet, once it said which it is, and whether
    /// everything up to it has come.
    their_fin: Option<u16>,
    ended: bool,
    /// Something came that the other end is to be told of.
    owe: bool,
    /// How much room it was last told there is.
    told: usize,
    /// How long the last packet heard took to come, to be said back.
    reply: u32,
    /// When anything was last sent.
    said: Time,
}

impl Connection {
    fn new(state: State, ours: u16, theirs: u16, seq: u16, now: Time) -> Connection {
        Connection {
            state,
            ours,
            theirs,
            began: state == State::Opening,
            met: false,
            seq,
            sent: VecDeque::new(),
            unsent: VecDeque::new(),
            waiting: 0,
            flying: 0,
            window: (FIRST_WINDOW as u64) << 16,
            starting: true,
            threshold: MOST_WINDOW,
            held_back: None,
            cut: None,
            their_window: 0,
            room_as_of: (seq.wrapping_sub(1), 0),
            used: 0,
            asked: seq,
            heard_again: None,
            shut: None,
            again: 0,
            silent: 0,
            wait: FIRST_WAIT,
            late: None,
            trip: None,
            delays: Delays { least: [0; 13], minute: 0, since: now, lately: [0; 3], count: 0 },
            closing: false,
            fin: false,
            over: None,
            both: None,
            born: now,
            fresh: now,
            ack: 0,
            ahead: BTreeMap::new(),
            ahead_bytes: 0,
            got: VecDeque::new(),
            their_fin: None,
            ended: false,
            owe: false,
            told: RECEIVE,
            reply: 0,
            said: now,
        }
    }

    /// Asks for a connection. `id` is what this end of it will go by and `seq` the
    /// number of its first packet: both are to be what nobody could guess.
    pub fn to(id: u16, seq: u16, now: Time) -> Connection {
        let mut connection = Connection::new(State::Opening, id, id.wrapping_add(1), seq, now);
        connection.queue(Kind::Syn, Vec::new());
        connection
    }

    /// Answers one that asks for a connection, if that is what `syn` does. `seq` is the
    /// number of the first packet this end will send: what nobody could guess.
    pub fn from(syn: &Packet, seq: u16, now: Time) -> Option<Connection> {
        if syn.kind != Kind::Syn {
            return None;
        }
        let mut connection = Connection::new(State::Open, syn.conn.wrapping_add(1), syn.conn, seq, now);
        connection.ack = syn.seq;
        connection.their_window = syn.window as usize;
        connection.room_as_of.1 = syn.sent;
        connection.reply = micros(now).wrapping_sub(syn.sent);
        connection.owe = true;
        Some(connection)
    }

    /// What packets for this end are marked with ([`Packet::to`]).
    pub fn id(&self) -> u16 {
        self.ours
    }

    /// What this end marks its packets with: a [`Kind::Reset`] in answer to one of them
    /// may be marked the same.
    pub fn theirs(&self) -> u16 {
        self.theirs
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The other end said it is done, and all it said has come: once what there is has
    /// been read, there is no more.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// The one who asked for it is known to have been answered: by the one who asked,
    /// when the answer came; by the one who answered, when the other said so. Until
    /// then nothing shows that whoever asked is where the question said it came from.
    pub fn met(&self) -> bool {
        self.met
    }

    /// Whether there is something to tell the other end though it has sent nothing
    /// new: that something of its came, or that there is room again.
    pub fn owes(&self) -> bool {
        self.owe
    }

    /// How much has come and has not been read.
    pub fn unread(&self) -> usize {
        self.got.len()
    }

    /// How much more it would take to send.
    pub fn takes(&self) -> usize {
        match self.state {
            State::Closed(_) => 0,
            _ if self.closing => 0,
            _ => UNSENT - self.unsent.len(),
        }
    }

    /// Whether all that was given to be sent has arrived.
    pub fn all_arrived(&self) -> bool {
        self.unsent.is_empty() && self.sent.is_empty()
    }

    /// Takes what is to be sent: as much of it as there is room for, which is how much.
    pub fn give(&mut self, bytes: &[u8]) -> usize {
        let taken = bytes.len().min(self.takes());
        self.unsent.extend(&bytes[..taken]);
        taken
    }

    /// Reads what has come: how much.
    pub fn read(&mut self, into: &mut [u8]) -> usize {
        let read = into.len().min(self.got.len());
        for (to, from) in into.iter_mut().zip(self.got.drain(..read)) {
            *to = from;
        }
        // It was told there was no room for a packet, and now there is.
        if read > 0 && self.told < MOST && self.room() >= MOST {
            self.owe = true;
        }
        read
    }

    /// Whoever uses it has no more to say. What was given is still sent, and then the
    /// other end is told that was all.
    pub fn close(&mut self) {
        self.closing = true;
    }

    /// A packet that tells the other end there is no such connection any more: for a
    /// connection that is dropped without waiting for it to close.
    pub fn reset(&self, now: Time) -> Vec<u8> {
        let mut reset = Vec::with_capacity(HEADER);
        Packet {
            kind: Kind::Reset,
            conn: self.theirs,
            sent: micros(now),
            delay: self.reply,
            window: 0,
            seq: self.seq,
            ack: self.ack,
            also: &[],
            data: &[],
        }
        .write(&mut reset);
        reset
    }

    fn room(&self) -> usize {
        RECEIVE.saturating_sub(self.got.len() + self.ahead_bytes)
    }

    fn queue(&mut self, kind: Kind, data: Vec<u8>) {
        self.sent.push_back(Sent { kind, seq: self.seq, data, at: None, times: 0, got: false, fast: false });
        self.seq = self.seq.wrapping_add(1);
        self.used = self.used.saturating_add(1);
        self.waiting += 1;
    }

    fn last_word(&self) -> Duration {
        (self.wait * 4).clamp(LAST_WORD, LONGEST_WAIT)
    }

    /// When it is to be asked again what it has to say, though nothing was heard.
    pub fn next(&self) -> Option<Time> {
        if matches!(self.state, State::Closed(_)) {
            return None;
        }
        let mut next = self.late;
        let mut by = |at: Time| next = Some(next.map_or(at, |next| next.min(at)));
        if self.state == State::Open {
            by(self.said + STILL_HERE);
        }
        match (self.over, self.both) {
            (_, Some(both)) => by(both + self.last_word()),
            (Some(over), None) => by(over.max(self.fresh) + LINGER),
            (None, None) => {}
        }
        if !self.met && !self.began {
            by(self.born + UNMET);
        }
        if let Some((again, _)) = self.heard_again {
            by(again);
        }
        if let Some(shut) = self.shut
            && self.flying == 0
            && (self.waiting > 0 || !self.unsent.is_empty())
        {
            by(shut);
        }
        next
    }

    /// What is to be sent now, if anything: one datagram, written over `into`. It is
    /// asked until it has no more, after anything is heard, given, read or closed, and
    /// when the time it gave has come ([`Connection::next`]). What time has done to it
    /// is seen here too: ask how it is ([`Connection::state`]) afterwards.
    pub fn say(&mut self, now: Time, into: &mut Vec<u8>) -> bool {
        self.passed(now);
        if matches!(self.state, State::Closed(_)) {
            return false;
        }
        into.clear();
        if let Some(at) = self.goes_next(now) {
            let one = &self.sent[at];
            self.packet(one.kind, one.seq, &one.data, now, into);
            let one = &mut self.sent[at];
            one.at = Some(now);
            one.times = one.times.saturating_add(1);
            self.flying += one.data.len();
            self.waiting = self.waiting.saturating_sub(1);
            if self.late.is_none() {
                self.late = Some(now + self.wait);
            }
            self.spoke(now);
            return true;
        }
        if self.owe || (self.state == State::Open && now.since(self.said) >= STILL_HERE) {
            self.packet(Kind::State, self.seq, &[], now, into);
            self.spoke(now);
            return true;
        }
        false
    }

    fn packet(&self, kind: Kind, seq: u16, data: &[u8], now: Time, into: &mut Vec<u8>) {
        let first = kind == Kind::Syn;
        let (mask, length) = self.mask();
        Packet {
            kind,
            conn: if first { self.ours } else { self.theirs },
            sent: micros(now),
            delay: self.reply,
            window: self.room() as u32,
            seq,
            ack: if first { 0 } else { self.ack },
            also: if first { &[] } else { &mask[..length] },
            data,
        }
        .write(into);
    }

    fn spoke(&mut self, now: Time) {
        self.owe = false;
        self.said = now;
        self.told = self.room();
    }

    /// Which packets past the next one due have come, a bit each.
    fn mask(&self) -> ([u8; MASK], usize) {
        let mut mask = [0; MASK];
        let mut bits = 0;
        for seq in self.ahead.keys() {
            let at = usize::from(seq.wrapping_sub(self.ack).wrapping_sub(2));
            if at < MASK * 8 {
                mask[at / 8] |= 1 << (at % 8);
                bits = bits.max(at + 1);
            }
        }
        (mask, bits.div_ceil(32) * 4)
    }

    /// Which of `sent` is to go now: one that is waiting to, or a new one made of what
    /// was given, if the way and the other end have room for it.
    fn goes_next(&mut self, now: Time) -> Option<usize> {
        if self.waiting > 0 {
            let at = self.sent.iter().position(|one| one.at.is_none() && !one.got)?;
            return self.may(self.sent[at].data.len(), now).then_some(at);
        }
        if self.state != State::Open || !self.met || self.sent.len() >= MOST_SENT {
            return None;
        }
        if !self.unsent.is_empty() {
            // No more than the other end has room for; and where it has none, a byte
            // to knock with, which it can take as soon as it has room for anything.
            let fits = self.their_window.saturating_sub(self.flying).max(1);
            let length = self.unsent.len().min(MOST).min(fits);
            if !self.may(length, now) {
                return None;
            }
            let data = self.unsent.drain(..length).collect();
            self.queue(Kind::Data, data);
            return Some(self.sent.len() - 1);
        }
        if self.closing && !self.fin {
            self.fin = true;
            self.queue(Kind::Fin, Vec::new());
            return Some(self.sent.len() - 1);
        }
        None
    }

    /// Whether `length` more bytes may be on the way.
    fn may(&mut self, length: usize, now: Time) -> bool {
        // One packet may always be, or nothing would ever be heard of the way again.
        if self.flying > 0 && self.flying + length > (self.window >> 16) as usize {
            self.held_back = Some(now);
            return false;
        }
        if self.flying + length <= self.their_window {
            self.shut = None;
            return true;
        }
        if self.flying > 0 {
            return false;
        }
        // The other end has no room, and nothing is on the way that it would answer
        // with word that it has. It says so when it does, and that may be lost: so it
        // is sent a packet once in a while, which it answers either way.
        match self.shut {
            Some(at) if now >= at => {
                self.shut = Some(now + KNOCK);
                true
            }
            Some(_) => false,
            None => {
                self.shut = Some(now + KNOCK);
                false
            }
        }
    }

    /// What time has done: the oldest packet on the way is late, or the other end has
    /// had long enough to say it is done too.
    fn passed(&mut self, now: Time) {
        if matches!(self.state, State::Closed(_)) {
            return;
        }
        self.finish(now);
        // That the answer came was said, and nothing shows it was heard: the one who
        // answered says nothing until it is, and is not kept waiting for long.
        if let Some((again, times)) = self.heard_again
            && now >= again
        {
            self.owe = true;
            let times = times + 1;
            self.heard_again = (times < HEARD_AGAINS).then(|| (now + HEARD_AGAIN * (1 << times), times));
        }
        let Some(late) = self.late else { return };
        if now < late || matches!(self.state, State::Closed(_)) {
            return;
        }
        self.late = None;
        if self.sent.iter().all(|one| one.got) {
            return;
        }
        self.silent += 1;
        if self.silent > if self.state == State::Opening { SYN_AGAIN } else { MOST_SILENT } {
            self.state = State::Closed(Why::Silent);
            return;
        }
        // What was sent to knock at one with no room was not lost on the way: it had
        // no room. It waits to knock again, and the way is taken to be as it was.
        if self.shut.is_some() {
            for one in &mut self.sent {
                if !one.got && one.at.is_some() {
                    one.at = None;
                    self.flying = self.flying.saturating_sub(one.data.len());
                    self.waiting += 1;
                }
            }
            return;
        }
        // Nothing was heard for so long that whatever was on the way is taken to be
        // lost, and the way to be other than it was: it is felt out again from the
        // start, a packet at a time, and waited on for twice as long.
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
        self.threshold = ((self.window >> 16) as usize / 2).max(LEAST_WINDOW);
        self.window = (LEAST_WINDOW as u64) << 16;
        self.starting = true;
        self.again = 0;
        for one in &mut self.sent {
            if !one.got && one.at.is_some() {
                one.at = None;
                one.fast = false;
                self.flying = self.flying.saturating_sub(one.data.len());
                self.waiting += 1;
            }
        }
    }

    fn finish(&mut self, now: Time) {
        // One who asked and was answered, and of whom no more was heard: nothing shows
        // it was ever where it said it was.
        if !self.met && !self.began && now.since(self.born) >= UNMET {
            self.state = State::Closed(Why::Silent);
            return;
        }
        // The other end knows we are done. It may have more to say, and is heard out
        // for as long as it goes on saying it.
        let Some(over) = self.over else { return };
        if !self.ended {
            if now.since(over.max(self.fresh)) >= LINGER {
                self.state = State::Closed(Why::Silent);
            }
            return;
        }
        // It is done too. It is told so, and for a while told again if it asks again:
        // what told it may have been lost, and it would go on asking nobody.
        let both = *self.both.get_or_insert(now);
        if !self.owe && now.since(both) >= self.last_word() {
            self.state = State::Closed(Why::Done);
        }
    }

    /// Takes a packet that came from the other end.
    pub fn heard(&mut self, packet: &Packet, now: Time) {
        if matches!(self.state, State::Closed(_)) {
            return;
        }
        let ours = match packet.kind {
            Kind::Syn => !self.began && packet.conn == self.theirs,
            Kind::Reset => packet.conn == self.ours || packet.conn == self.theirs,
            _ => packet.conn == self.ours,
        };
        if !ours {
            return;
        }
        match (self.state, packet.kind) {
            // It answers something we sent, and says which: what was sent of late, or
            // the next there would be, where what it answers carried nothing. One that
            // answers what this connection never said is of another that went by the
            // same number, or is nobody's.
            (_, Kind::Reset) => {
                let behind = usize::from(self.seq.wrapping_sub(packet.ack));
                let long_ago = (self.sent.len() + LONG_AGO).min(self.used as usize) + 1;
                if !after(packet.ack, self.seq) && behind <= long_ago {
                    self.state = State::Closed(Why::Reset);
                }
                return;
            }
            // Asked again: the answer did not arrive.
            (_, Kind::Syn) => {
                self.owe |= !self.met && packet.seq == self.ack;
                return;
            }
            // The answer. Its number is the one its first packet will have. That it
            // came is said at once, though there is nothing else to say: the one who
            // answered waits to hear so before it says anything of its own.
            (State::Opening, Kind::State) if self.sent.front().is_some_and(|syn| syn.seq == packet.ack) => {
                self.ack = packet.seq.wrapping_sub(1);
                self.state = State::Open;
                self.owe = true;
                self.heard_again = Some((now + HEARD_AGAIN, 0));
                self.room_as_of = (packet.ack, packet.sent);
            }
            (State::Opening, _) => return,
            _ => {}
        }
        // Word of a packet that was never sent is not the other end's, and nor is word
        // of one from long ago: what it says has arrived is where we are, or near it.
        let last = self.seq.wrapping_sub(1);
        let long_ago = (self.sent.len() + LONG_AGO).min(self.used as usize);
        if after(packet.ack, last) || usize::from(last.wrapping_sub(packet.ack)) > long_ago {
            return;
        }
        // And the first thing the one who asked says is that it has the answer.
        if !self.met && packet.ack != last {
            return;
        }
        self.met = true;
        // The one who answered has heard: it says something of its own, or says more
        // of ours came than the question.
        if matches!(packet.kind, Kind::Data | Kind::Fin) || packet.ack != self.asked {
            self.heard_again = None;
        }
        self.reply = micros(now).wrapping_sub(packet.sent);
        let (as_of, sent) = self.room_as_of;
        if after(packet.ack, as_of) || (packet.ack == as_of && !less(packet.sent, sent)) {
            self.their_window = packet.window as usize;
            self.room_as_of = (packet.ack, packet.sent);
        }
        // Nothing was heard of how long ours take until one of ours was heard.
        if packet.delay != 0 {
            self.delays.add(packet.delay, now);
        }
        let arrived = self.arrived(packet, now);
        // It is there if it has what was sent it: or, having no room, answers a knock.
        // That it says something is not enough, where what is said to it may not come.
        if arrived > 0 || self.shut.is_some() {
            self.silent = 0;
        }
        self.grow(arrived, now);
        if matches!(packet.kind, Kind::Data | Kind::Fin) {
            self.came(packet, now);
        }
        self.finish(now);
    }

    /// Takes what a packet says has arrived: how many bytes that it had not said before.
    fn arrived(&mut self, packet: &Packet, now: Time) -> usize {
        let Some(first) = self.sent.front().map(|one| one.seq) else { return 0 };
        let mut bytes = 0;
        // Every one up to the one it names.
        let whole = usize::from(packet.ack.wrapping_sub(first).wrapping_add(1));
        let whole = if whole <= self.sent.len() { whole } else { 0 };
        for _ in 0..whole {
            let Some(one) = self.sent.pop_front() else { break };
            if !one.got {
                bytes += self.settled(one.at, one.times, one.data.len(), now);
            }
            if one.kind == Kind::Fin {
                self.over = Some(now);
            }
        }
        // And those past it that it says it has as well.
        let mut more = false;
        if let Some(first) = self.sent.front().map(|one| one.seq) {
            for (byte, bits) in packet.also.iter().enumerate() {
                for bit in (0..8).filter(|bit| bits >> bit & 1 == 1) {
                    let seq = packet.ack.wrapping_add(2).wrapping_add((byte * 8 + bit) as u16);
                    let Some(one) = self.sent.get_mut(usize::from(seq.wrapping_sub(first))) else { continue };
                    if !one.got {
                        one.got = true;
                        let (at, times, length) = (one.at, one.times, one.data.len());
                        bytes += self.settled(at, times, length, now);
                        more = true;
                    }
                }
            }
        }
        // A packet that three sent after it arrived before is lost, not late.
        let mut lost = false;
        if more {
            let mut past = 0;
            for one in self.sent.iter_mut().rev() {
                if one.got {
                    past += 1;
                } else if past >= 3 && !one.fast && one.at.is_some() {
                    one.fast = true;
                    one.at = None;
                    self.flying = self.flying.saturating_sub(one.data.len());
                    self.waiting += 1;
                    lost = true;
                }
            }
        }
        if whole > 0 {
            self.again = 0;
            if let Some((trip, sway)) = self.trip {
                self.wait = Duration::from_micros(trip + 4 * sway).clamp(SHORTEST_WAIT, LONGEST_WAIT);
            }
            self.late = (!self.sent.is_empty()).then(|| now + self.wait);
        } else if !more && packet.kind == Kind::State && packet.ack == first.wrapping_sub(1) && self.shut.is_none() {
            // And so is one the other end keeps saying it is still waiting for: unless
            // it is what it answers when knocked at, having no room.
            self.again = self.again.saturating_add(1);
            if self.again == 3
                && let Some(one) = self.sent.front_mut()
                && !one.got
                && !one.fast
                && one.at.is_some()
            {
                one.fast = true;
                one.at = None;
                self.flying = self.flying.saturating_sub(one.data.len());
                self.waiting += 1;
                lost = true;
            }
        }
        if lost {
            self.halve(now);
        }
        bytes
    }

    /// One of `sent` has arrived that was not known to have: it is counted no longer.
    /// How much arrived with it: something, though it carried nothing.
    fn settled(&mut self, at: Option<Time>, times: u8, length: usize, now: Time) -> usize {
        match at {
            Some(at) => {
                self.flying = self.flying.saturating_sub(length);
                // Only of one sent once is it known which sending is answered.
                if times == 1 {
                    self.timed(now.since(at));
                }
            }
            None => self.waiting = self.waiting.saturating_sub(1),
        }
        length.max(1)
    }

    /// Takes how long word of one packet took to come back.
    fn timed(&mut self, sample: Duration) {
        let sample = u64::try_from(sample.as_micros()).unwrap_or(u64::MAX).min(60_000_000);
        self.trip = Some(match self.trip {
            None => (sample, sample / 2),
            Some((trip, sway)) => {
                let sway = (sway * 3 + trip.abs_diff(sample)) / 4;
                ((trip * 7 + sample) / 8, sway)
            }
        });
    }

    /// A packet was lost on the way, which is what a way does when its queue is full:
    /// half as much is sent. Once for all that were lost of one round trip.
    fn halve(&mut self, now: Time) {
        let trip = self.trip.map_or(self.wait, |(trip, _)| Duration::from_micros(trip));
        if self.cut.is_none_or(|at| now.since(at) >= trip) {
            self.cut = Some(now);
            self.window = (self.window / 2).max((LEAST_WINDOW as u64) << 16);
            self.threshold = (self.window >> 16) as usize;
            self.starting = false;
        }
    }

    /// Makes the window what it is to be now that `arrived` more bytes have arrived.
    fn grow(&mut self, arrived: usize, now: Time) {
        if arrived == 0 {
            return;
        }
        let queued = self.delays.queued();
        let window = ((self.window >> 16) as usize).max(1);
        // More is not allowed while what is allowed is not used: or a window nothing
        // tests would grow without end, and all of it be sent at once some day.
        let held_back = self.held_back.is_some_and(|at| now.since(at) <= HELD_BACK_WITHIN);
        if self.starting {
            if queued > TARGET / 4 * 3 {
                self.starting = false;
                self.threshold = window;
            } else if held_back {
                let grown = (window + arrived).min(MOST_WINDOW);
                self.starting = grown < self.threshold;
                self.window = (grown as u64) << 16;
            }
            return;
        }
        // By how far the delay is from what is aimed for, and by how much of a window
        // this is word of: a whole window arriving with no delay at all adds `GAIN`.
        let off = i128::from(TARGET) - i128::from(queued.min(2 * TARGET));
        let mut gain = (GAIN << 16) * off * arrived.min(window) as i128 / (i128::from(TARGET) * window as i128);
        if gain > 0 && !held_back {
            gain = 0;
        }
        let least = (LEAST_WINDOW as i128) << 16;
        let most = (MOST_WINDOW as i128) << 16;
        self.window = (i128::from(self.window) + gain).clamp(least, most) as u64;
    }

    /// Takes what a packet carries of what the other end is saying.
    fn came(&mut self, packet: &Packet, now: Time) {
        // Whatever it is, the other end is told what there is here now.
        self.owe = true;
        let ahead = packet.seq.wrapping_sub(self.ack).wrapping_sub(1);
        // Here already; or so far on that it is not kept.
        if ahead >= 0x8000 || ahead >= MOST_AHEAD {
            return;
        }
        if self.their_fin.is_some_and(|last| after(packet.seq, last)) {
            return;
        }
        let last = packet.kind == Kind::Fin;
        if last && self.their_fin.is_none() {
            // Nothing comes after the last: whatever said it did is not kept.
            self.their_fin = Some(packet.seq);
            let (ahead, bytes) = (&mut self.ahead, &mut self.ahead_bytes);
            ahead.retain(|seq, data| {
                let kept = !after(*seq, packet.seq);
                if !kept {
                    *bytes = bytes.saturating_sub(data.len());
                }
                kept
            });
        }
        // The last may carry something too.
        let data = packet.data;
        // What there is no room for is as good as lost: it will be sent again. That it
        // is sent shows the other end is there, saying it as far as it is let.
        if data.len() > self.room() {
            self.fresh = now;
            return;
        }
        if ahead == 0 {
            self.fresh = now;
            self.got.extend(data);
            self.ack = packet.seq;
            while let Some(next) = self.ahead.remove(&self.ack.wrapping_add(1)) {
                self.ahead_bytes = self.ahead_bytes.saturating_sub(next.len());
                self.got.extend(next);
                self.ack = self.ack.wrapping_add(1);
            }
        } else if !self.ahead.contains_key(&packet.seq) {
            self.ahead_bytes += data.len();
            self.ahead.insert(packet.seq, data.to_vec());
        }
        self.ended = self.their_fin == Some(self.ack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chance that is the same every time (xorshift64*).
    struct Chance(u64);

    impl Chance {
        fn below(&mut self, limit: u64) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % limit.max(1)
        }

        fn bytes(&mut self, length: usize) -> Vec<u8> {
            (0..length).map(|_| self.below(256) as u8).collect()
        }

        /// Some bytes: fewer than `most` times `each`.
        fn some(&mut self, most: u64, each: usize) -> Vec<u8> {
            let length = self.below(most) as usize * each;
            self.bytes(length)
        }
    }

    /// The way from one end to the other.
    struct Way {
        /// How many of a thousand packets are lost on it, and how many arrive twice.
        lost: u64,
        twice: u64,
        /// How long each takes at the least, and how much longer one may: so that they
        /// pass one another.
        takes: Duration,
        sways: Duration,
        /// How many bytes a second it carries, if it is narrow: the rest stand in line,
        /// and what would stand longer than `line` is dropped.
        carries: Option<u64>,
        line: Duration,
        free: Time,
        going: Vec<(Time, Vec<u8>)>,
        /// When each packet came to the line and how long it stood in it.
        stood: Vec<(Time, Duration)>,
        packets: usize,
    }

    impl Way {
        fn clear(takes: Duration) -> Way {
            Way {
                lost: 0,
                twice: 0,
                takes,
                sways: Duration::ZERO,
                carries: None,
                line: Duration::ZERO,
                free: Time::START,
                going: Vec::new(),
                stood: Vec::new(),
                packets: 0,
            }
        }

        fn rough(takes: Duration, lost: u64) -> Way {
            Way { lost, twice: 20, sways: takes * 2, ..Way::clear(takes) }
        }

        fn send(&mut self, now: Time, bytes: &[u8], chance: &mut Chance) {
            assert!(bytes.len() <= DATAGRAM);
            self.packets += 1;
            if chance.below(1000) < self.lost {
                return;
            }
            let mut leaves = now;
            if let Some(carries) = self.carries {
                let starts = self.free.max(now);
                if starts.since(now) > self.line {
                    return;
                }
                self.stood.push((now, starts.since(now)));
                self.free = starts + Duration::from_micros(bytes.len() as u64 * 1_000_000 / carries);
                leaves = self.free;
            }
            for _ in 0..if chance.below(1000) < self.twice { 2 } else { 1 } {
                let sway = Duration::from_micros(chance.below(self.sways.as_micros() as u64 + 1));
                self.going.push((leaves + self.takes + sway, bytes.to_vec()));
            }
        }

        fn next(&self) -> Option<Time> {
            self.going.iter().map(|(at, _)| *at).min()
        }

        fn arrived(&mut self, now: Time) -> Vec<Vec<u8>> {
            let mut arrived: Vec<(Time, Vec<u8>)> = Vec::new();
            let mut at = 0;
            while at < self.going.len() {
                if self.going[at].0 <= now {
                    arrived.push(self.going.remove(at));
                } else {
                    at += 1;
                }
            }
            arrived.sort_by_key(|(at, _)| *at);
            arrived.into_iter().map(|(_, bytes)| bytes).collect()
        }
    }

    impl Connection {
        /// What it counts is what there is.
        fn sound(&self) {
            let on_the_way = |one: &&Sent| one.at.is_some() && !one.got;
            assert_eq!(self.flying, self.sent.iter().filter(on_the_way).map(|one| one.data.len()).sum::<usize>());
            assert_eq!(self.waiting, self.sent.iter().filter(|one| one.at.is_none() && !one.got).count());
            assert_eq!(self.ahead_bytes, self.ahead.values().map(Vec::len).sum::<usize>());
            assert!(self.got.len() + self.ahead_bytes <= RECEIVE);
            assert!(self.ahead.len() < usize::from(MOST_AHEAD) && self.unsent.len() <= UNSENT);
            assert!(self.sent.len() <= MOST_SENT + 1);
            assert!((LEAST_WINDOW..=MOST_WINDOW).contains(&((self.window >> 16) as usize)));
            for (at, one) in self.sent.iter().enumerate() {
                assert_eq!(one.seq, self.sent[0].seq.wrapping_add(at as u16));
            }
        }
    }

    /// Two ends, the ways between them, and the time.
    struct Pair {
        a: Connection,
        b: Option<Connection>,
        there: Way,
        back: Way,
        now: Time,
        chance: Chance,
    }

    impl Pair {
        /// `a` asks; `b` is there once what `a` asked has come to it.
        fn new(there: Way, back: Way, seed: u64) -> Pair {
            Pair::at(Time::START, there, back, seed)
        }

        fn at(now: Time, there: Way, back: Way, seed: u64) -> Pair {
            let a = Connection::to(7000, 65_530, now);
            Pair { a, b: None, there, back, now, chance: Chance(seed | 1) }
        }

        fn b(&mut self) -> &mut Connection {
            self.b.as_mut().expect("asked by now")
        }

        /// Each says all it has to.
        fn talk(&mut self) {
            let mut datagram = Vec::new();
            while self.a.say(self.now, &mut datagram) {
                self.there.send(self.now, &datagram, &mut self.chance);
            }
            if let Some(b) = &mut self.b {
                while b.say(self.now, &mut datagram) {
                    self.back.send(self.now, &datagram, &mut self.chance);
                }
            }
        }

        /// Each says all it has to, and then it is the next moment anything happens.
        /// Whether anything ever will.
        fn step(&mut self) -> bool {
            self.talk();
            let waits =
                [self.a.next(), self.b.as_ref().and_then(Connection::next), self.there.next(), self.back.next()];
            let Some(next) = waits.into_iter().flatten().min() else { return false };
            self.now = self.now.max(next);
            for bytes in self.there.arrived(self.now) {
                let packet = Packet::read(&bytes).expect("a packet");
                match &mut self.b {
                    // One that is gone says so, as whoever drives it would.
                    Some(b) if matches!(b.state(), State::Closed(_)) => {
                        if let Some(refusal) = refusal(&packet, self.now) {
                            self.back.send(self.now, &refusal, &mut self.chance);
                        }
                    }
                    Some(b) => b.heard(&packet, self.now),
                    None => self.b = Connection::from(&packet, 65_000, self.now),
                }
            }
            for bytes in self.back.arrived(self.now) {
                let packet = Packet::read(&bytes).expect("a packet");
                if matches!(self.a.state(), State::Closed(_)) {
                    if let Some(refusal) = refusal(&packet, self.now) {
                        self.there.send(self.now, &refusal, &mut self.chance);
                    }
                } else {
                    self.a.heard(&packet, self.now);
                }
            }
            self.a.sound();
            if let Some(b) = &self.b {
                b.sound();
            }
            true
        }

        fn until(&mut self, what: &str, mut done: impl FnMut(&mut Pair) -> bool) {
            for _ in 0..2_000_000 {
                if done(self) {
                    return;
                }
                if !self.step() {
                    assert!(done(self), "nothing more will happen, and not yet: {what}");
                    return;
                }
            }
            panic!("never: {what}");
        }

        fn open(&mut self) {
            self.until("open", |pair| pair.a.state() == State::Open && pair.b.is_some());
        }

        /// Open, and the one who answered knows the one who asked has the answer.
        fn met(&mut self) {
            self.until("met", |pair| pair.b.as_ref().is_some_and(Connection::met));
        }

        /// What `b` would send `a` now, were it to send this.
        fn as_b<'a>(&mut self, kind: Kind, seq_past: u16, also: &'a [u8], data: &'a [u8], window: u32) -> Packet<'a> {
            let (conn, ack, seq) = (self.a.id(), self.a.seq.wrapping_sub(1), self.b().seq.wrapping_add(seq_past));
            Packet { kind, conn, sent: micros(self.now), delay: 0, window, seq, ack, also, data }
        }
    }

    fn all_read(connection: &mut Connection, into: &mut Vec<u8>) {
        let mut some = [0; 4096];
        loop {
            let read = connection.read(&mut some);
            if read == 0 {
                break;
            }
            into.extend_from_slice(&some[..read]);
        }
    }

    /// Each end says what it has for the other and reads what the other says, and says
    /// it is done when it has said and read it all. What each read.
    fn exchange(pair: &mut Pair, from_a: &[u8], from_b: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let (mut to_a, mut to_b) = (Vec::new(), Vec::new());
        let (mut said_a, mut said_b) = (0, 0);
        pair.until("both done", |pair| {
            said_a += pair.a.give(&from_a[said_a..]);
            all_read(&mut pair.a, &mut to_a);
            if said_a == from_a.len() && to_a.len() >= from_b.len() {
                pair.a.close();
            }
            if let Some(b) = &mut pair.b {
                said_b += b.give(&from_b[said_b..]);
                all_read(b, &mut to_b);
                if said_b == from_b.len() && to_b.len() >= from_a.len() {
                    b.close();
                }
            }
            // Both are over: or the one, and the other never heard of it.
            let closed = |connection: &Connection| matches!(connection.state(), State::Closed(_));
            closed(&pair.a) && pair.b.as_ref().is_none_or(closed)
        });
        (to_a, to_b)
    }

    const MS: Duration = Duration::from_millis(1);

    /// How many times over a thing is tried: more, where more were asked for.
    fn rounds(usual: u64) -> u64 {
        std::env::var("TORRENT_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(usual)
    }

    #[test]
    fn a_packet_is_read_as_it_was_written_and_what_is_no_packet_is_not_read() {
        let packet = Packet {
            kind: Kind::Data,
            conn: 0xabcd,
            sent: 0x0102_0304,
            delay: 0x0506_0708,
            window: 0x0010_0000,
            seq: 0xfffe,
            ack: 0x0001,
            also: &[0b101, 0, 0, 0x80],
            data: b"what is being said",
        };
        let mut written = Vec::new();
        packet.write(&mut written);
        assert_eq!(&written[..2], [0x01, 1]);
        assert_eq!(&written[2..20], [0xab, 0xcd, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0x10, 0, 0, 0xff, 0xfe, 0, 1]);
        assert_eq!(&written[20..26], [0, 4, 0b101, 0, 0, 0x80]);
        assert_eq!(Packet::read(&written), Some(packet));
        assert_eq!(packet.to(), 0xabcd);

        // The first of a connection is for the number after the one it is marked with.
        let first = Packet { kind: Kind::Syn, conn: 0xffff, also: &[], data: &[], ..packet };
        let mut written = Vec::new();
        first.write(&mut written);
        assert_eq!(written.len(), HEADER);
        assert_eq!(written[..2], [0x41, 0]);
        assert_eq!(Packet::read(&written), Some(first));
        assert_eq!(first.to(), 0);

        // What comes before what is said is passed over where it is not known, however
        // much of it there is; and is read where it is, wherever among it it is.
        let mut other = written[..HEADER].to_vec();
        other[1] = 2;
        other.extend_from_slice(&[9, 3, 1, 2, 3, 1, 0, 0, 4, 0xf0, 0, 0, 0]);
        other.extend_from_slice(b"said");
        let read = Packet::read(&other).unwrap();
        assert_eq!((read.also, read.data), (&[0xf0, 0, 0, 0][..], &b"said"[..]));

        // No packet: too short, of another version or kind, or saying more comes
        // before what is said than there is of it.
        assert_eq!(Packet::read(&written[..HEADER - 1]), None);
        assert_eq!(Packet::read(&[]), None);
        for first in [0x02, 0x40, 0x51, 0xf1, b'd'] {
            let mut not = written.clone();
            not[0] = first;
            assert_eq!(Packet::read(&not), None, "{first:#x}");
        }
        for tail in [&[][..], &[0], &[0, 5, 1, 2, 3, 4], &[1, 0]] {
            let mut not = written.clone();
            not[1] = 1;
            not.extend_from_slice(tail);
            assert_eq!(Packet::read(&not), None, "{tail:?}");
        }
        // And whatever a stranger sends is read or not, and nothing else.
        let mut chance = Chance(0x5eed);
        for _ in 0..20_000 {
            let mut bytes = chance.some(64, 1);
            if !bytes.is_empty() && chance.below(2) == 0 {
                bytes[0] = (chance.below(5) as u8) << 4 | 1;
            }
            if let Some(packet) = Packet::read(&bytes) {
                assert!(HEADER + packet.also.len() + packet.data.len() <= bytes.len());
            }
        }

        // What is for nobody is answered so that it stops, and such an answer is not.
        let refusal = refusal(&packet, Time::from_micros(0x0102_0304 + 5)).unwrap();
        let refusal = Packet::read(&refusal).unwrap();
        assert_eq!((refusal.kind, refusal.conn, refusal.ack, refusal.delay), (Kind::Reset, 0xabcd, 0xfffe, 5));
        assert_eq!(super::refusal(&refusal, Time::START), None);
    }

    #[test]
    fn two_ends_open_say_all_they_have_both_ways_and_close() {
        let mut pair = Pair::new(Way::clear(20 * MS), Way::clear(20 * MS), 1);
        assert_eq!(pair.a.state(), State::Opening);
        pair.open();
        // One question and one answer: a round trip, and no more packets than that.
        assert_eq!(pair.now, Time::START + 40 * MS);
        assert_eq!((pair.there.packets, pair.back.packets), (1, 1));
        assert_eq!((pair.a.id(), pair.a.theirs(), pair.b().id(), pair.b().theirs()), (7000, 7001, 7001, 7000));

        let mut chance = Chance(7);
        let (from_a, from_b) = (chance.bytes(300_000), chance.bytes(70_001));
        let (to_a, to_b) = exchange(&mut pair, &from_a, &from_b);
        assert!(to_a == from_b && to_b == from_a);
        assert_eq!((pair.a.state(), pair.b().state()), (State::Closed(Why::Done), State::Closed(Why::Done)));
        assert!(pair.a.ended() && pair.b().ended() && pair.a.all_arrived() && pair.b().all_arrived());
        // On a clear way nothing is sent twice: the packets it takes to carry it, with
        // the first and the last, and word of them.
        let carrying = 300_000_usize.div_ceil(MOST) + 2;
        assert!((carrying..carrying + 70).contains(&pair.there.packets), "{}", pair.there.packets);
        // And it does not take long: the window doubles each round trip.
        // Then each keeps the connection a while, to say again that it has the last.
        assert!(pair.now < Time::START + Duration::from_secs(1) + LAST_WORD, "{:?}", pair.now);
        // One that is over says nothing, takes nothing, and is not to be asked again.
        let mut datagram = Vec::new();
        assert!(!pair.a.say(pair.now + Duration::from_secs(60), &mut datagram));
        assert_eq!((pair.a.give(b"more"), pair.a.takes(), pair.a.next()), (0, 0, None));

        // The one who answers may be the only one with anything to say, and says
        // nothing until it hears that its answer came. Where that is lost on the way,
        // it is said again, and soon.
        let mut pair = Pair::new(Way::clear(20 * MS), Way::clear(20 * MS), 1);
        pair.open();
        pair.there.lost = 1000;
        pair.talk();
        pair.there.lost = 0;
        assert!(!pair.b().met());
        let from_b = chance.bytes(50_000);
        let (mut to_a, mut said) = (Vec::new(), 0);
        pair.until("all of it", |pair| {
            said += pair.b().give(&from_b[said..]);
            all_read(&mut pair.a, &mut to_a);
            to_a.len() == from_b.len()
        });
        assert!(to_a == from_b);
        let took = pair.now.since(Time::START);
        assert!(took > HEARD_AGAIN && took < HEARD_AGAIN * 2, "{took:?}");
        // Once it shows it has heard, it is told no more.
        assert_eq!(pair.a.heard_again, None);
    }

    #[test]
    fn what_is_lost_late_or_said_twice_on_the_way_arrives_all_the_same() {
        let rounds = rounds(12);
        let mut whole = 0;
        for seed in 1..=rounds {
            let lost = [10, 50, 100, 200, 50, 100][seed as usize % 6];
            let mut pair = Pair::new(Way::rough(15 * MS, lost), Way::rough(25 * MS, lost), seed);
            let mut chance = Chance(seed * 77);
            // Enough for the numbers packets go by to go round: they start near the end.
            let (from_a, from_b) = (chance.bytes(400_000), chance.bytes(150_000));
            let (to_a, to_b) = exchange(&mut pair, &from_a, &from_b);
            // Whatever came is what was said, from the start and in order, as far as
            // it came.
            assert!(from_b.starts_with(&to_a) && from_a.starts_with(&to_b), "seed {seed}");
            // On a way that loses one packet of five, six may be lost one after
            // another, and then the other end is taken to be gone: which is rare.
            // Otherwise all of it came, and each said it was done and knows the other
            // has that. Whether it heard the other know the same is the luck of the
            // last packet.
            let states = [pair.a.state(), pair.b.as_ref().map_or(State::Closed(Why::Silent), Connection::state)];
            if states.contains(&State::Closed(Why::Silent)) {
                continue;
            }
            assert!(to_a == from_b && to_b == from_a, "seed {seed}");
            assert!(
                states.iter().all(|state| matches!(state, State::Closed(Why::Done | Why::Reset))),
                "{seed}: {states:?}"
            );
            whole += 1;
        }
        assert!(whole * 50 >= rounds * 49, "{whole} of {rounds}");
    }

    #[test]
    fn a_clear_way_is_filled_and_a_narrow_one_is_not_kept_waiting() {
        // A megabit a second, and room in its queue for two seconds of that: what a
        // home line is like on the way out.
        let narrow = Way { carries: Some(125_000), line: Duration::from_secs(2), ..Way::clear(20 * MS) };
        // The clock packets are marked by goes round every seventy minutes: here it
        // does on the way.
        let start = Time::from_micros(u64::from(u32::MAX) - 12_000_000);
        let mut pair = Pair::at(start, narrow, Way::clear(20 * MS), 3);
        let from_a = Chance(11).bytes(3 << 20);
        let (_, to_b) = exchange(&mut pair, &from_a, &[]);
        assert!(to_b == from_a);
        // It took what the line could carry and little longer.
        let took = pair.now.since(start).as_secs_f64();
        let least = (3 << 20) as f64 / 125_000.0;
        assert!(took < least * 1.25, "{took:.1} s for what takes {least:.1} s at the least");
        // And once it had felt the line out, nothing else that went by that line
        // waited long behind it: about the tenth of a second that is aimed for, and
        // never the two seconds the queue has room for.
        let settled: Vec<Duration> = pair
            .there
            .stood
            .iter()
            .filter(|(at, _)| at.since(start) > Duration::from_secs(5))
            .map(|(_, stood)| *stood)
            .collect();
        let longest = settled.iter().max().unwrap();
        let usual = settled.iter().sum::<Duration>() / settled.len() as u32;
        assert!(*longest < 250 * MS, "{longest:?}");
        assert!((40 * MS..150 * MS).contains(&usual), "{usual:?}");
    }

    #[test]
    fn one_that_does_not_read_is_sent_no_more_than_it_has_room_for_and_is_not_given_up() {
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 5);
        pair.open();
        let from_a = Chance(13).bytes(RECEIVE + 300_000);
        let mut said = 0;
        // Nobody reads at the other end for two minutes.
        let until = pair.now + Duration::from_secs(120);
        pair.until("two minutes on", |pair| {
            said += pair.a.give(&from_a[said..]);
            pair.now >= until
        });
        assert_eq!((pair.a.state(), pair.b().state()), (State::Open, State::Open));
        let kept = pair.b().unread();
        assert!(kept <= RECEIVE && kept > RECEIVE - 2 * MOST, "{kept}");
        // It was knocked at once in a while, and not sent the rest over and over.
        let knocks = pair.there.packets;
        assert!(knocks < RECEIVE.div_ceil(MOST) + 120, "{knocks}");
        // When it reads, it says there is room, and the rest comes.
        let mut to_b = Vec::new();
        pair.until("all of it", |pair| {
            said += pair.a.give(&from_a[said..]);
            all_read(pair.b(), &mut to_b);
            to_b.len() == from_a.len()
        });
        assert!(to_b == from_a);
        assert!(pair.now < until + Duration::from_secs(10), "{:?}", pair.now.since(until));
    }

    #[test]
    fn nobody_there_is_given_up_and_so_is_one_that_falls_silent() {
        // Nobody answers: asked three times, twice as long waited each time.
        let nowhere = Way { lost: 1000, ..Way::clear(10 * MS) };
        let mut pair = Pair::new(nowhere, Way::clear(10 * MS), 9);
        pair.until("given up", |pair| matches!(pair.a.state(), State::Closed(_)));
        assert_eq!(pair.a.state(), State::Closed(Why::Silent));
        assert_eq!((pair.there.packets, pair.now), (3, Time::START + Duration::from_secs(7)));

        // One that was there and is not: what was on the way is sent again, a packet at
        // a time and ever less often, and then no more.
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.met();
        let before = pair.there.packets;
        pair.there.lost = 1000;
        pair.a.give(&[7; 5000]);
        let from = pair.now;
        pair.until("given up", |pair| matches!(pair.a.state(), State::Closed(_)));
        assert_eq!(pair.a.state(), State::Closed(Why::Silent));
        let gone = pair.there.packets - before;
        assert!((6..20).contains(&gone), "{gone}");
        let took = pair.now.since(from);
        assert!(took > Duration::from_secs(15) && took < Duration::from_secs(60), "{took:?}");
        // The one that heard nothing more of it has nothing to be late with, and waits.
        assert_eq!(pair.b().state(), State::Open);
    }

    #[test]
    fn the_last_packet_may_carry_something_and_one_who_is_done_hears_the_other_out() {
        // The last carries the end of what is said: come in its turn, or before one
        // that was due before it.
        for early in [false, true] {
            let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
            pair.met();
            let now = pair.now;
            let first = pair.as_b(Kind::Data, 0, &[], b"all but ", 1 << 20);
            let last = pair.as_b(Kind::Fin, 1, &[], b"the last", 1 << 20);
            for packet in if early { [last, first] } else { [first, last] } {
                assert!(!pair.a.ended());
                pair.a.heard(&packet, now);
            }
            let mut read = Vec::new();
            all_read(&mut pair.a, &mut read);
            assert_eq!(read, b"all but the last");
            assert!(pair.a.ended());
            // And nothing after the last is taken for more of it.
            let more = pair.as_b(Kind::Data, 2, &[], b" and more", 1 << 20);
            pair.a.heard(&more, now);
            assert_eq!(pair.a.unread(), 0);
        }

        // One end is done at once. The other has half a megabyte to say over a line
        // that takes six seconds to carry it: all of it is heard, and then both are
        // done.
        let slow = Way { carries: Some(100_000), line: Duration::from_secs(2), ..Way::clear(10 * MS) };
        let mut pair = Pair::new(Way::clear(10 * MS), slow, 9);
        pair.a.close();
        let from_b = Chance(17).bytes(600_000);
        let (mut to_a, mut said) = (Vec::new(), 0);
        pair.until("both done", |pair| {
            all_read(&mut pair.a, &mut to_a);
            let Some(b) = &mut pair.b else { return false };
            said += b.give(&from_b[said..]);
            if said == from_b.len() {
                b.close();
            }
            matches!((pair.a.state(), b.state()), (State::Closed(_), State::Closed(_)))
        });
        assert!(to_a == from_b);
        assert!(pair.now > Time::START + Duration::from_secs(6));
        assert_eq!((pair.a.state(), pair.b().state()), (State::Closed(Why::Done), State::Closed(Why::Done)));

        // Nor is the other given up for what this end does: one that is done saying
        // and does not read for a minute has no room, and the other, knocking, is
        // there all the while. When it reads, the rest comes.
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.a.close();
        let from_b = Chance(19).bytes(RECEIVE + 200_000);
        let (mut to_a, mut said) = (Vec::new(), 0);
        let until = Time::START + Duration::from_secs(60);
        pair.until("both done", |pair| {
            if pair.now >= until {
                all_read(&mut pair.a, &mut to_a);
            }
            let Some(b) = &mut pair.b else { return false };
            said += b.give(&from_b[said..]);
            if said == from_b.len() {
                b.close();
            }
            matches!((pair.a.state(), b.state()), (State::Closed(_), State::Closed(_)))
        });
        assert!(to_a == from_b);
        assert_eq!((pair.a.state(), pair.b().state()), (State::Closed(Why::Done), State::Closed(Why::Done)));

        // One whose other end knows it is done and says nothing more, not even that it
        // is done too, is not waited on for ever.
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.met();
        pair.a.close();
        pair.until("given up", |pair| {
            pair.talk();
            matches!(pair.a.state(), State::Closed(_))
        });
        assert_eq!(pair.a.state(), State::Closed(Why::Silent));
        assert_eq!(pair.b().state(), State::Open);
        assert!(pair.b().ended());
        let waited = pair.now.since(Time::START);
        assert!(waited > LINGER && waited < LINGER + Duration::from_secs(1), "{waited:?}");
    }

    #[test]
    fn one_who_asks_and_is_not_heard_of_again_is_not_kept() {
        // Anybody can say they are anywhere and ask: nothing is kept for long of one
        // who does not show that the answer reached it.
        let mut asking = Connection::to(100, 1, Time::START);
        let mut datagram = Vec::new();
        assert!(asking.say(Time::START, &mut datagram));
        let mut answering = Connection::from(&Packet::read(&datagram).unwrap(), 9000, Time::START).unwrap();
        assert!(!answering.met());
        // It is answered, with a packet no longer than its own; and again if it asks again.
        let asked = datagram.clone();
        for _ in 0..2 {
            answering.heard(&Packet::read(&asked).unwrap(), Time::START);
            assert!(answering.say(Time::START, &mut datagram));
            assert_eq!((datagram.len(), Packet::read(&datagram).unwrap().kind), (HEADER, Kind::State));
            assert!(!answering.say(Time::START, &mut datagram));
        }
        // Nothing of ours is said to it meanwhile, nor that we are done.
        assert_eq!(answering.give(b"something"), 9);
        answering.close();
        assert!(!answering.say(Time::START + Duration::from_secs(5), &mut datagram));
        assert_eq!(answering.state(), State::Open);
        assert_eq!(answering.next(), Some(Time::START + UNMET));
        assert!(!answering.say(Time::START + UNMET, &mut datagram));
        assert_eq!((answering.state(), answering.next()), (State::Closed(Why::Silent), None));
    }

    #[test]
    fn what_the_other_end_says_of_its_room_and_of_what_came_is_gone_by() {
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.met();
        // The other end has said something of its own by now, as far as this one knows.
        pair.a.heard_again = None;
        let mut datagram = Vec::new();
        // It has no room. Nothing is sent it but, once in a while, a byte to knock with.
        let no_room = pair.as_b(Kind::State, 0, &[], &[], 0);
        let now = pair.now;
        pair.a.heard(&no_room, now);
        assert_eq!(pair.a.give(&[7; 5000]), 5000);
        assert!(!pair.a.say(now, &mut datagram));
        assert_eq!(pair.a.next(), Some(now + KNOCK));
        assert!(pair.a.say(now + KNOCK, &mut datagram));
        let knock = Packet::read(&datagram).unwrap();
        assert_eq!((knock.kind, knock.data), (Kind::Data, &[7][..]));
        assert!(!pair.a.say(now + KNOCK, &mut datagram));
        // Then it has room for a little, less than a packet's worth: that much is sent.
        pair.now = now + KNOCK;
        let a_little = pair.as_b(Kind::State, 0, &[], &[], 500);
        pair.a.heard(&a_little, pair.now);
        let mut sent = 0;
        while pair.a.say(pair.now, &mut datagram) {
            sent += Packet::read(&datagram).unwrap().data.len();
        }
        assert_eq!(sent, 500);
        pair.a.sound();

        // What it says of its room is taken from the last it said, not the last to
        // come: one sent before, that comes after, says what is no longer so.
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.met();
        let now = pair.now;
        let said = |pair: &mut Pair, sent: u32, window: u32| {
            let packet = Packet { sent, ..pair.as_b(Kind::State, 0, &[], &[], window) };
            pair.a.heard(&packet, now);
            pair.a.their_window
        };
        let at = micros(now);
        assert_eq!(said(&mut pair, at.wrapping_add(2000), 0), 0);
        assert_eq!(said(&mut pair, at.wrapping_add(1000), 1 << 20), 0);
        assert_eq!(said(&mut pair, at.wrapping_add(3000), 70_000), 70_000);
        // Nor one that says less of ours came than another did.
        pair.a.give(&[7; 3000]);
        while pair.a.say(now, &mut datagram) {}
        let came = Packet { ack: pair.a.seq.wrapping_sub(1), ..pair.as_b(Kind::State, 0, &[], &[], 50_000) };
        pair.a.heard(&Packet { sent: at.wrapping_add(4000), ..came }, now);
        assert_eq!((pair.a.their_window, pair.a.sent.len()), (50_000, 0));
        let before = Packet { ack: came.ack.wrapping_sub(2), window: 90_000, sent: at.wrapping_add(5000), ..came };
        pair.a.heard(&before, now);
        assert_eq!(pair.a.their_window, 50_000);

        // It says which packets came, far past the one it waits for: farther than is
        // ever said from here. All it says came is taken to have come.
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.met();
        pair.a.window = (MOST_WINDOW as u64) << 16;
        let (mut given, mut packets) = (0, 0);
        for _ in 0..3 {
            given += pair.a.give(&[7; UNSENT]);
            while pair.a.say(pair.now, &mut datagram) {
                packets += 1;
            }
        }
        assert_eq!((packets, pair.a.flying), (3 * UNSENT.div_ceil(MOST), given));
        let mut came = [0u8; 64];
        // The one two after the one it waits for is the first bit: so this is the
        // packet four hundred after the first on the way.
        came[399 / 8] = 1 << (399 % 8);
        let says = pair.as_b(Kind::State, 0, &came, &[], 1 << 20);
        let first = pair.a.sent[0].seq;
        let says = Packet { ack: first.wrapping_sub(1), ..says };
        pair.a.heard(&says, pair.now);
        let got: Vec<usize> = (0..pair.a.sent.len()).filter(|at| pair.a.sent[*at].got).collect();
        assert_eq!(got, [400]);
        assert_eq!(pair.a.flying, given - MOST);
        pair.a.sound();
    }

    #[test]
    fn how_long_the_way_takes_is_forgotten_when_it_is_long_since_it_was_known() {
        let mut delays = Delays { least: [0; 13], minute: 0, since: Time::START, lately: [0; 3], count: 0 };
        let at = |seconds: u64| Time::START + Duration::from_secs(seconds);
        // Clocks at the two ends are not the same: what is said is far from nothing,
        // and may go round.
        let base = u32::MAX - 20_000;
        delays.add(base, at(0));
        assert_eq!(delays.queued(), 0);
        for (second, more) in [(1, 30_000), (2, 50_000), (3, 40_000)] {
            delays.add(base.wrapping_add(more), at(second));
        }
        assert_eq!(delays.queued(), 30_000);
        // The quickest is remembered across the minutes there are of them.
        for minute in 1..12 {
            delays.add(base.wrapping_add(60_000), at(minute * 60));
        }
        assert_eq!(delays.queued(), 60_000);
        // And no longer: by then the way may be another, and what it takes is what it
        // takes now.
        delays.add(base.wrapping_add(60_000), at(13 * 60 + 30));
        assert_eq!(delays.queued(), 0);
        // After a long while with nothing heard, the same: all that was known is old.
        delays.add(base.wrapping_add(200_000), at(3 * 60 * 60));
        delays.add(base.wrapping_add(200_000), at(3 * 60 * 60 + 1));
        delays.add(base.wrapping_add(200_000), at(3 * 60 * 60 + 2));
        assert_eq!(delays.queued(), 0);
    }

    #[test]
    fn one_that_says_there_is_no_such_connection_ends_it() {
        // Nobody listens there, and says so.
        let mut a = Connection::to(100, 1, Time::START);
        let mut datagram = Vec::new();
        assert!(a.say(Time::START, &mut datagram));
        let syn = Packet::read(&datagram).unwrap();
        assert_eq!((syn.kind, syn.conn, syn.seq, syn.to()), (Kind::Syn, 100, 1, 101));
        let refused = refusal(&syn, Time::START).unwrap();
        let refused = Packet::read(&refused).unwrap();
        // One that answers what was never asked, by a connection of another time
        // that went by the same number, is not this one's.
        for before in [2, 5, 300] {
            a.heard(&Packet { ack: syn.seq.wrapping_sub(before), ..refused }, Time::START);
            assert_eq!(a.state(), State::Opening, "{before}");
        }
        a.heard(&refused, Time::START);
        assert_eq!(a.state(), State::Closed(Why::Reset));

        // One end is dropped, and says so on its way.
        let mut pair = Pair::new(Way::clear(10 * MS), Way::clear(10 * MS), 9);
        pair.open();
        let now = pair.now;
        let reset = pair.b().reset(now);
        let reset = Packet::read(&reset).unwrap();
        assert_eq!(reset.conn, pair.a.id());
        // It is for this connection and no other: not for one a number away.
        let mut other = Connection::to(7002, 1, Time::START);
        other.heard(&reset, pair.now);
        assert_eq!(other.state(), State::Opening);
        // Nor is one that answers what this connection never said: of another, from
        // another time, that went by the same number.
        let of_another = Packet { ack: pair.a.seq.wrapping_add(0x2000), ..reset };
        pair.a.heard(&of_another, pair.now);
        let long_ago = Packet { ack: pair.a.seq.wrapping_sub(0x2000), ..reset };
        pair.a.heard(&long_ago, pair.now);
        assert_eq!(pair.a.state(), State::Open);
        pair.a.heard(&reset, pair.now);
        assert_eq!(pair.a.state(), State::Closed(Why::Reset));
    }

    /// What somebody says who knows which connection it is: whatever comes to mind,
    /// with numbers near `seq` and `ack`.
    fn stranger<'a>(
        end: &Connection,
        seq: u16,
        ack: u16,
        also: &'a [u8],
        data: &'a [u8],
        chance: &mut Chance,
    ) -> Packet<'a> {
        let mut near = |of: u16| of.wrapping_add(chance.below(700) as u16).wrapping_sub(350);
        let (seq, ack) = (near(seq), near(ack));
        Packet {
            kind: [Kind::Data, Kind::Fin, Kind::State, Kind::Syn, Kind::Data][chance.below(5) as usize],
            conn: if chance.below(8) == 0 { end.theirs() } else { end.id() },
            sent: chance.below(u64::from(u32::MAX)) as u32,
            delay: chance.below(u64::from(u32::MAX)) as u32,
            window: chance.below(2 << 20) as u32,
            seq,
            ack,
            also,
            data,
        }
    }

    #[test]
    fn whatever_is_said_to_it_it_keeps_its_count_and_what_it_was_given() {
        // The two are brought together over a way that loses nothing, and then it
        // loses what it will: that they may not come together at all, where what
        // each asks and answers is lost three times running, is another test's.
        let together = |seed: u64| {
            let mut pair = Pair::new(Way::rough(10 * MS, 30), Way::rough(10 * MS, 30), seed);
            let lost = std::mem::take(&mut pair.there.lost);
            pair.back.lost = 0;
            pair.open();
            (pair.there.lost, pair.back.lost) = (lost, lost);
            pair
        };
        for seed in 1..=rounds(8) {
            let mut pair = together(seed);
            let mut chance = Chance(seed * 1001);
            let (from_a, from_b) = (chance.bytes(200_000), chance.bytes(200_000));
            let (mut to_a, mut to_b) = (Vec::new(), Vec::new());
            let (mut said_a, mut said_b) = (0, 0);
            pair.until("all of it", |pair| {
                said_a += pair.a.give(&from_a[said_a..]);
                all_read(&mut pair.a, &mut to_a);
                let now = pair.now;
                let Some(b) = &mut pair.b else { return false };
                said_b += b.give(&from_b[said_b..]);
                all_read(b, &mut to_b);
                // And meanwhile somebody who knows which connection it is, and not
                // where it has got to, says whatever comes to mind to both ends: far
                // from where it is, or it would be believed, as anybody is who can see
                // what the two say to one another.
                for end in [&mut pair.a, &mut *b] {
                    let (also, data) = (chance.some(9, 4), chance.some(40, 1));
                    let (seq, ack) = (end.ack.wrapping_add(0x4000), end.seq.wrapping_add(0x4000));
                    let said = stranger(end, seq, ack, &also, &data, &mut chance);
                    end.heard(&said, now);
                    end.sound();
                }
                to_a.len() == from_b.len() && to_b.len() == from_a.len()
            });
            assert!(to_a == from_b && to_b == from_a, "seed {seed}");

            // One who can see it is believed: what it says is taken for the other
            // end's, and what is read is no longer what was said. But nothing falls,
            // and no more is kept than may be.
            let mut pair = together(seed);
            let mut read = Vec::new();
            for round in 0..3000 {
                pair.a.give(&from_a[..1 + round % 3000]);
                pair.b().give(&from_b[..1 + round % 2000]);
                if round % 7 == 0 {
                    all_read(&mut pair.a, &mut read);
                    all_read(pair.b(), &mut read);
                    read.clear();
                }
                let now = pair.now;
                for end in [&mut pair.a, pair.b.as_mut().unwrap()] {
                    let (also, data) = (chance.some(9, 4), chance.some(1300, 1));
                    let said = stranger(end, end.ack, end.seq, &also, &data, &mut chance);
                    end.heard(&said, now);
                    end.sound();
                }
                if !pair.step() {
                    break;
                }
            }
        }
    }
}
