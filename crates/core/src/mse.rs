//! Message Stream Encryption, what clients call "protocol encryption": two peers agree on
//! a key (Diffie-Hellman over a prime of 768 bits that every client uses), show that they
//! mean the same torrent, and from then on every byte either way goes through RC4.
//!
//! It hides the protocol from equipment that slows BitTorrent down by the look of its
//! handshake, and that is all it is good for: nobody is shown to be who they say, and RC4
//! is no cipher to keep a secret with. Many peers will have nothing else all the same,
//! and on some trackers most.
//!
//! The exchange, for the side that comes (A) and the side that is come to (B):
//!
//! ```text
//! A -> B  Ya, PadA
//! B -> A  Yb, PadB
//! A -> B  HASH('req1', S), HASH('req2', SKEY) xor HASH('req3', S),
//!         ENCRYPT(VC, crypto_provide, len(PadC), PadC, len(IA)), ENCRYPT(IA)
//! B -> A  ENCRYPT(VC, crypto_select, len(PadD), PadD)
//! ```
//!
//! S is the secret the two arrive at, SKEY the torrent's hash, VC eight bytes of nothing,
//! the pads bytes of chance, up to 512 of them. What A sends is keyed with
//! HASH('keyA', S, SKEY) and what B sends with HASH('keyB', S, SKEY), and the first 1024
//! bytes of each keystream are thrown away. IA is whatever A has to say first: its
//! handshake, so that nothing in the open ever says what this is.
//!
//! Nothing is sent or waited for here: each side is given the bytes that came and says
//! which bytes to send, until both have what they need to go on.

// Limbs and bytes of keystream are cut out of wider numbers on purpose, all through.
#![allow(clippy::cast_possible_truncation)]

use std::sync::OnceLock;

use crate::hash;

/// What a connection in the open begins with.
pub const PLAIN_START: &[u8; 20] = b"\x13BitTorrent protocol";
/// The most bytes of chance either side may put between the parts of the exchange.
const MOST_PADDING: usize = 512;
/// What may be offered and chosen: the exchange hidden and the rest in the open, or all
/// of it through RC4.
const IN_THE_OPEN: u32 = 1;
const RC4: u32 = 2;

// ---------------------------------------------------------------------------------------
// Arithmetic modulo the prime: twelve limbs of 64 bits, the least first.

type Num = [u64; 12];

/// The prime every client uses, most significant byte first.
const PRIME: [u8; 96] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xC9, 0x0F, 0xDA, 0xA2, 0x21, 0x68, 0xC2, 0x34, 0xC4, 0xC6, 0x62,
    0x8B, 0x80, 0xDC, 0x1C, 0xD1, 0x29, 0x02, 0x4E, 0x08, 0x8A, 0x67, 0xCC, 0x74, 0x02, 0x0B, 0xBE, 0xA6, 0x3B, 0x13,
    0x9B, 0x22, 0x51, 0x4A, 0x08, 0x79, 0x8E, 0x34, 0x04, 0xDD, 0xEF, 0x95, 0x19, 0xB3, 0xCD, 0x3A, 0x43, 0x1B, 0x30,
    0x2B, 0x0A, 0x6D, 0xF2, 0x5F, 0x14, 0x37, 0x4F, 0xE1, 0x35, 0x6D, 0x6D, 0x51, 0xC2, 0x45, 0xE4, 0x85, 0xB5, 0x76,
    0x62, 0x5E, 0x7E, 0xC6, 0xF4, 0x4C, 0x42, 0xE9, 0xA6, 0x3A, 0x36, 0x21, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x05,
    0x63,
];

fn num(bytes: &[u8; 96]) -> Num {
    let mut n = [0u64; 12];
    for (limb, chunk) in n.iter_mut().zip(bytes.rchunks(8)) {
        *limb = chunk.iter().fold(0, |limb, byte| limb << 8 | u64::from(*byte));
    }
    n
}

fn bytes(n: &Num) -> [u8; 96] {
    let mut out = [0u8; 96];
    for (limb, chunk) in n.iter().zip(out.rchunks_mut(8)) {
        chunk.copy_from_slice(&limb.to_be_bytes());
    }
    out
}

fn less(a: &Num, b: &Num) -> bool {
    for i in (0..12).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

fn subtract(a: &mut Num, b: &Num) {
    let mut borrow = false;
    for i in 0..12 {
        let (d, b1) = a[i].overflowing_sub(b[i]);
        let (d, b2) = d.overflowing_sub(u64::from(borrow));
        a[i] = d;
        borrow = b1 || b2;
    }
}

/// Multiplication modulo the prime, in Montgomery form: numbers are kept multiplied by
/// 2^768, which turns the division after each multiplication into shifts.
struct Field {
    p: Num,
    /// -1/p modulo 2^64.
    n0: u64,
    /// 2^768 modulo p: one, in Montgomery form.
    one: Num,
    /// 2^1536 modulo p: multiplying by it puts a number into Montgomery form.
    r2: Num,
}

impl Field {
    fn get() -> &'static Field {
        static FIELD: OnceLock<Field> = OnceLock::new();
        FIELD.get_or_init(|| {
            let p = num(&PRIME);
            // 1/p modulo 2^64: p is its own inverse modulo 8, and each step doubles the
            // number of bits that are right.
            let mut inverse = p[0];
            for _ in 0..5 {
                inverse = inverse.wrapping_mul(2u64.wrapping_sub(p[0].wrapping_mul(inverse)));
            }
            // Powers of two modulo p, by doubling.
            let mut power: Num = [0; 12];
            power[0] = 1;
            let mut one = power;
            for bit in 1..=1536 {
                let carry = power[11] >> 63;
                for i in (1..12).rev() {
                    power[i] = power[i] << 1 | power[i - 1] >> 63;
                }
                power[0] <<= 1;
                if carry == 1 || !less(&power, &p) {
                    subtract(&mut power, &p);
                }
                if bit == 768 {
                    one = power;
                }
            }
            Field { p, n0: inverse.wrapping_neg(), one, r2: power }
        })
    }

    /// a * b / 2^768 modulo p.
    fn multiply(&self, a: &Num, b: &Num) -> Num {
        let mut t = [0u64; 14];
        for &bi in b {
            let mut carry = 0u128;
            for j in 0..12 {
                let v = u128::from(t[j]) + u128::from(a[j]) * u128::from(bi) + carry;
                t[j] = v as u64;
                carry = v >> 64;
            }
            let v = u128::from(t[12]) + carry;
            t[12] = v as u64;
            t[13] = (v >> 64) as u64;

            let m = t[0].wrapping_mul(self.n0);
            let mut carry = (u128::from(t[0]) + u128::from(m) * u128::from(self.p[0])) >> 64;
            for j in 1..12 {
                let v = u128::from(t[j]) + u128::from(m) * u128::from(self.p[j]) + carry;
                t[j - 1] = v as u64;
                carry = v >> 64;
            }
            let v = u128::from(t[12]) + carry;
            t[11] = v as u64;
            t[12] = t[13] + (v >> 64) as u64;
        }
        let mut r = [0u64; 12];
        r.copy_from_slice(&t[..12]);
        if t[12] != 0 || !less(&r, &self.p) {
            subtract(&mut r, &self.p);
        }
        r
    }

    /// base ^ exponent modulo p; the exponent most significant byte first.
    fn power(&self, base: &Num, exponent: &[u8]) -> Num {
        let base = self.multiply(base, &self.r2);
        let mut acc = self.one;
        for byte in exponent {
            for bit in (0..8).rev() {
                acc = self.multiply(&acc, &acc);
                if byte >> bit & 1 == 1 {
                    acc = self.multiply(&acc, &base);
                }
            }
        }
        let mut plain: Num = [0; 12];
        plain[0] = 1;
        self.multiply(&acc, &plain)
    }
}

/// Our half of the key agreement: 160 bits nobody else knows.
struct Secret([u8; 20]);

impl Secret {
    /// What goes to the peer: 2 to the power of the secret.
    fn public(&self) -> [u8; 96] {
        let mut two: Num = [0; 12];
        two[0] = 2;
        bytes(&Field::get().power(&two, &self.0))
    }

    /// What both sides arrive at: the peer's number to the power of the secret. Not from
    /// 0, 1 or p-1, which make a "secret" anybody can work out, nor from what is no number
    /// below the prime.
    fn shared(&self, theirs: &[u8; 96]) -> Option<[u8; 96]> {
        let field = Field::get();
        let theirs = num(theirs);
        let mut most = field.p;
        most[0] -= 1;
        let more_than_one = theirs[0] > 1 || theirs[1..].iter().any(|limb| *limb != 0);
        (more_than_one && less(&theirs, &most)).then(|| bytes(&field.power(&theirs, &self.0)))
    }
}

// ---------------------------------------------------------------------------------------
// The cipher, the hashes, and chance.

/// RC4, keyed and past the first 1024 bytes of its keystream.
#[derive(Clone)]
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl std::fmt::Debug for Rc4 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // What it is keyed with is nobody's to read in a log.
        f.write_str("Rc4")
    }
}

impl Rc4 {
    pub fn new(key: &[u8; 20]) -> Rc4 {
        let mut s = [0u8; 256];
        for (i, v) in s.iter_mut().enumerate() {
            *v = i as u8;
        }
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        let mut cipher = Rc4 { s, i: 0, j: 0 };
        cipher.apply(&mut [0u8; 1024]);
        cipher
    }

    /// Encrypts or decrypts: the same thing.
    pub fn apply(&mut self, data: &mut [u8]) {
        for byte in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[self.i as usize].wrapping_add(self.s[self.j as usize]);
            *byte ^= self.s[k as usize];
        }
    }
}

fn hashed(parts: &[&[u8]]) -> [u8; 20] {
    let mut all = Vec::with_capacity(parts.iter().map(|part| part.len()).sum());
    for part in parts {
        all.extend_from_slice(part);
    }
    hash::sha1(&all).0
}

fn xor(mut a: [u8; 20], b: &[u8; 20]) -> [u8; 20] {
    for (a, b) in a.iter_mut().zip(b) {
        *a ^= b;
    }
    a
}

/// What a torrent is known by to one that comes encrypted, before the secret is mixed in:
/// HASH('req2', SKEY). Whoever is come to tells its torrents apart by it.
pub fn named(skey: &[u8; 20]) -> [u8; 20] {
    hashed(&[b"req2", skey])
}

/// Bytes of chance, from twenty that whoever drives this drew: the secret, the pads and
/// how long they are.
struct Chance {
    from: [u8; 20],
    drawn: u32,
}

impl Chance {
    fn draw(&mut self) -> [u8; 20] {
        self.drawn += 1;
        hashed(&[&self.from, &self.drawn.to_le_bytes()])
    }

    fn padding(&mut self) -> Vec<u8> {
        let length = self.draw();
        let length = usize::from(u16::from_le_bytes([length[0], length[1]])) % (MOST_PADDING + 1);
        let mut padding = Vec::with_capacity(length + 20);
        while padding.len() < length {
            padding.extend_from_slice(&self.draw());
        }
        padding.truncate(length);
        padding
    }
}

// ---------------------------------------------------------------------------------------
// The exchange.

/// Why an exchange came to nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the peer's key is none that makes a secret")]
    Key,
    #[error("the peer did not go on as the exchange has it")]
    Lost,
    #[error("the peer came for a torrent that is not here")]
    NoSuchTorrent,
    #[error("the peer and we have no way of going on in common")]
    NothingInCommon,
}

/// What an exchange ends in.
#[derive(Debug)]
pub struct Agreed {
    /// The torrent it was for.
    pub skey: [u8; 20],
    /// What is read from the peer goes through this, and what is written to it through
    /// that: or through nothing, if it was agreed to go on in the open.
    pub read: Option<Rc4>,
    pub write: Option<Rc4>,
    /// What the peer sent after the exchange and came with it: the first of what it has
    /// to say, already as it is to be read.
    pub already: Vec<u8>,
}

#[derive(Debug)]
pub enum Step {
    /// More is to come from the peer.
    More,
    Done(Box<Agreed>),
}

/// What a side may go on with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ways {
    /// Everything through RC4.
    pub rc4: bool,
    /// The exchange hidden, and the rest in the open: cheaper, and hides less.
    pub open: bool,
}

impl Ways {
    pub const RC4_ONLY: Ways = Ways { rc4: true, open: false };

    fn bits(self) -> u32 {
        (u32::from(self.rc4) * RC4) | (u32::from(self.open) * IN_THE_OPEN)
    }
}

/// The bytes that came and are not dealt with yet.
#[derive(Debug, Default)]
struct Came {
    bytes: Vec<u8>,
    at: usize,
}

impl Came {
    fn left(&self) -> usize {
        self.bytes.len() - self.at
    }

    /// The next `count` bytes, if they are here, put through `cipher`.
    fn take(&mut self, count: usize, cipher: Option<&mut Rc4>) -> Option<&[u8]> {
        if self.left() < count {
            return None;
        }
        let taken = &mut self.bytes[self.at..self.at + count];
        if let Some(cipher) = cipher {
            cipher.apply(taken);
        }
        self.at += count;
        Some(taken)
    }

    /// Past the first `mark` there is in the bytes that came, if there is one among the
    /// first that could hold it after `MOST_PADDING` of padding. `None` is "not yet".
    fn past(&mut self, mark: &[u8]) -> Result<Option<()>, Error> {
        let within = &self.bytes[self.at..];
        let within = &within[..within.len().min(MOST_PADDING + mark.len())];
        match within.windows(mark.len()).position(|window| window == mark) {
            Some(at) => {
                self.at += at + mark.len();
                Ok(Some(()))
            }
            None if within.len() == MOST_PADDING + mark.len() => Err(Error::Lost),
            None => Ok(None),
        }
    }

    fn rest(self) -> Vec<u8> {
        self.bytes[self.at..].to_vec()
    }
}

fn number(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |number, byte| number << 8 | usize::from(*byte))
}

#[derive(Debug)]
enum Coming {
    /// The peer's key is awaited.
    Key,
    /// Its eight bytes of nothing, as they look through its cipher, are looked for.
    Mark {
        mark: [u8; 8],
    },
    /// What it chose, and how long its padding is.
    Choice,
    Padding {
        left: usize,
        rc4: bool,
    },
}

/// The side that comes.
pub struct Initiator {
    secret: Secret,
    chance: Chance,
    skey: [u8; 20],
    ways: Ways,
    /// What it has to say first, sent with the exchange.
    first: Vec<u8>,
    came: Came,
    state: Coming,
    read: Option<Rc4>,
    write: Option<Rc4>,
}

impl Initiator {
    /// Begins: what to send at once is put in `out`. `random` is twenty bytes nobody
    /// could guess; `first` is what we have to say first, at most 65535 bytes of it.
    pub fn new(skey: [u8; 20], ways: Ways, random: [u8; 20], first: &[u8], out: &mut Vec<u8>) -> Initiator {
        let mut chance = Chance { from: random, drawn: 0 };
        let secret = Secret(chance.draw());
        out.extend_from_slice(&secret.public());
        out.extend_from_slice(&chance.padding());
        let first = first[..first.len().min(usize::from(u16::MAX))].to_vec();
        Initiator {
            secret,
            chance,
            skey,
            ways,
            first,
            came: Came::default(),
            state: Coming::Key,
            read: None,
            write: None,
        }
    }

    /// Bytes came. What to send for them is put in `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Result<Step, Error> {
        self.came.bytes.extend_from_slice(bytes);
        loop {
            match self.state {
                Coming::Key => {
                    let Some(theirs) = self.came.take(96, None) else { return Ok(Step::More) };
                    let theirs: &[u8; 96] = theirs.try_into().map_err(|_| Error::Lost)?;
                    let shared = self.secret.shared(theirs).ok_or(Error::Key)?;
                    let mut write = Rc4::new(&hashed(&[b"keyA", &shared, &self.skey]));
                    let mut read = Rc4::new(&hashed(&[b"keyB", &shared, &self.skey]));
                    out.extend_from_slice(&hashed(&[b"req1", &shared]));
                    out.extend_from_slice(&xor(named(&self.skey), &hashed(&[b"req3", &shared])));
                    let padding = self.chance.padding();
                    let mut said = vec![0u8; 8];
                    said.extend_from_slice(&self.ways.bits().to_be_bytes());
                    said.extend_from_slice(&(padding.len() as u16).to_be_bytes());
                    said.extend_from_slice(&padding);
                    said.extend_from_slice(&(self.first.len() as u16).to_be_bytes());
                    said.extend_from_slice(&self.first);
                    write.apply(&mut said);
                    out.extend_from_slice(&said);
                    // Its padding is of a length we are not told: what follows it is
                    // found by what eight bytes of nothing look like through its cipher.
                    let mut mark = [0u8; 8];
                    read.apply(&mut mark);
                    (self.read, self.write) = (Some(read), Some(write));
                    self.state = Coming::Mark { mark };
                }
                Coming::Mark { mark } => {
                    if self.came.past(&mark)?.is_none() {
                        return Ok(Step::More);
                    }
                    self.state = Coming::Choice;
                }
                Coming::Choice => {
                    let Some(choice) = self.came.take(6, self.read.as_mut()) else { return Ok(Step::More) };
                    let (chosen, padding) = (number(&choice[..4]) as u32, number(&choice[4..]));
                    // One of what was offered, and only one.
                    let rc4 = match chosen {
                        RC4 if self.ways.rc4 => true,
                        IN_THE_OPEN if self.ways.open => false,
                        _ => return Err(Error::NothingInCommon),
                    };
                    if padding > MOST_PADDING {
                        return Err(Error::Lost);
                    }
                    self.state = Coming::Padding { left: padding, rc4 };
                }
                Coming::Padding { left, rc4 } => {
                    if self.came.take(left, self.read.as_mut()).is_none() {
                        return Ok(Step::More);
                    }
                    let (mut read, write) = (self.read.take(), self.write.take());
                    let mut already = std::mem::take(&mut self.came).rest();
                    if !rc4 {
                        return Ok(Step::Done(Box::new(Agreed { skey: self.skey, read: None, write: None, already })));
                    }
                    if let Some(read) = &mut read {
                        read.apply(&mut already);
                    }
                    return Ok(Step::Done(Box::new(Agreed { skey: self.skey, read, write, already })));
                }
            }
        }
    }
}

#[derive(Debug)]
enum Came2 {
    Key,
    /// HASH('req1', S) is looked for, past padding of a length we are not told.
    Mark {
        mark: [u8; 20],
        shared: Box<[u8; 96]>,
    },
    /// Which torrent: its name, mixed with the secret.
    Torrent {
        shared: Box<[u8; 96]>,
    },
    /// Eight bytes of nothing, what it offers, how long its padding is.
    Offer,
    Padding {
        left: usize,
        offered: u32,
    },
    /// How long what it has to say first is, and then that.
    First {
        offered: u32,
        length: Option<usize>,
    },
}

/// The side that is come to.
pub struct Responder {
    secret: Secret,
    chance: Chance,
    ways: Ways,
    came: Came,
    state: Came2,
    skey: [u8; 20],
    read: Option<Rc4>,
    write: Option<Rc4>,
}

impl Responder {
    /// `random` is twenty bytes nobody could guess.
    pub fn new(ways: Ways, random: [u8; 20]) -> Responder {
        let mut chance = Chance { from: random, drawn: 0 };
        let secret = Secret(chance.draw());
        Responder {
            secret,
            chance,
            ways,
            came: Came::default(),
            state: Came2::Key,
            skey: [0; 20],
            read: None,
            write: None,
        }
    }

    /// Bytes came. What to send for them is put in `out`. `which` says which torrent of
    /// ours goes by a name ([`named`]), if one does.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        out: &mut Vec<u8>,
        which: &mut dyn FnMut(&[u8; 20]) -> Option<[u8; 20]>,
    ) -> Result<Step, Error> {
        self.came.bytes.extend_from_slice(bytes);
        loop {
            match &mut self.state {
                Came2::Key => {
                    let Some(theirs) = self.came.take(96, None) else { return Ok(Step::More) };
                    let theirs: &[u8; 96] = theirs.try_into().map_err(|_| Error::Lost)?;
                    let shared = Box::new(self.secret.shared(theirs).ok_or(Error::Key)?);
                    out.extend_from_slice(&self.secret.public());
                    out.extend_from_slice(&self.chance.padding());
                    self.state = Came2::Mark { mark: hashed(&[b"req1", &shared[..]]), shared };
                }
                Came2::Mark { mark, shared } => {
                    let mark = *mark;
                    if self.came.past(&mark)?.is_none() {
                        return Ok(Step::More);
                    }
                    self.state = Came2::Torrent { shared: shared.clone() };
                }
                Came2::Torrent { shared } => {
                    let shared = shared.clone();
                    let Some(mixed) = self.came.take(20, None) else { return Ok(Step::More) };
                    let mixed: [u8; 20] = mixed.try_into().map_err(|_| Error::Lost)?;
                    let name = xor(mixed, &hashed(&[b"req3", &shared[..]]));
                    self.skey = which(&name).filter(|skey| named(skey) == name).ok_or(Error::NoSuchTorrent)?;
                    self.read = Some(Rc4::new(&hashed(&[b"keyA", &shared[..], &self.skey])));
                    self.write = Some(Rc4::new(&hashed(&[b"keyB", &shared[..], &self.skey])));
                    self.state = Came2::Offer;
                }
                Came2::Offer => {
                    let Some(offer) = self.came.take(14, self.read.as_mut()) else { return Ok(Step::More) };
                    if offer[..8] != [0; 8] {
                        return Err(Error::Lost);
                    }
                    let (offered, padding) = (number(&offer[8..12]) as u32, number(&offer[12..]));
                    if padding > MOST_PADDING {
                        return Err(Error::Lost);
                    }
                    self.state = Came2::Padding { left: padding, offered };
                }
                Came2::Padding { left, offered } => {
                    let (left, offered) = (*left, *offered);
                    if self.came.take(left, self.read.as_mut()).is_none() {
                        return Ok(Step::More);
                    }
                    self.state = Came2::First { offered, length: None };
                }
                Came2::First { offered, length } => {
                    let offered = *offered;
                    let Some(first) = *length else {
                        let Some(long) = self.came.take(2, self.read.as_mut()) else { return Ok(Step::More) };
                        *length = Some(number(long));
                        continue;
                    };
                    // What it has to say first comes through the cipher whatever is
                    // chosen; what comes after it, only if the cipher is.
                    if self.came.take(first, self.read.as_mut()).is_none() {
                        return Ok(Step::More);
                    }
                    let rc4 = if offered & RC4 != 0 && self.ways.rc4 {
                        true
                    } else if offered & IN_THE_OPEN != 0 && self.ways.open {
                        false
                    } else {
                        return Err(Error::NothingInCommon);
                    };
                    let padding = self.chance.padding();
                    let mut said = vec![0u8; 8];
                    said.extend_from_slice(&(if rc4 { RC4 } else { IN_THE_OPEN }).to_be_bytes());
                    said.extend_from_slice(&(padding.len() as u16).to_be_bytes());
                    said.extend_from_slice(&padding);
                    let (mut read, mut write) = (self.read.take(), self.write.take());
                    if let Some(write) = &mut write {
                        write.apply(&mut said);
                    }
                    out.extend_from_slice(&said);
                    let came = std::mem::take(&mut self.came);
                    let said_first = came.at - first;
                    let mut already = came.bytes[said_first..].to_vec();
                    if !rc4 {
                        return Ok(Step::Done(Box::new(Agreed { skey: self.skey, read: None, write: None, already })));
                    }
                    if let Some(read) = &mut read {
                        read.apply(&mut already[first..]);
                    }
                    return Ok(Step::Done(Box::new(Agreed { skey: self.skey, read, write, already })));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKEY: [u8; 20] = [0x42; 20];

    #[test]
    fn powers_modulo_the_prime() {
        let field = Field::get();
        let mut two: Num = [0; 12];
        two[0] = 2;
        // 2^1 and 2^10, and 2^768, which is past the prime by what the prime lacks of it.
        assert_eq!(field.power(&two, &[1])[0], 2);
        assert_eq!(field.power(&two, &[0, 10])[0], 1024);
        let mut exponent = [0u8; 2];
        exponent.copy_from_slice(&768u16.to_be_bytes());
        let wrapped = field.power(&two, &exponent);
        let mut expected = [0u64; 12];
        let mut p = field.p;
        // 2^768 - p, by taking p from nothing and letting it wrap.
        subtract(&mut expected, &p);
        assert_eq!(wrapped, expected);
        // Fermat: a^(p-1) is 1.
        p[0] -= 1;
        let mut one: Num = [0; 12];
        one[0] = 1;
        assert_eq!(field.power(&num(&[7; 96]), &bytes(&p)), one);
        assert_eq!(bytes(&num(&PRIME)), PRIME);
    }

    #[test]
    fn both_sides_arrive_at_one_secret_and_not_from_a_key_that_is_none() {
        let (a, b) = (Secret([1; 20]), Secret([2; 20]));
        let shared = a.shared(&b.public()).unwrap();
        assert_eq!(Some(shared), b.shared(&a.public()));
        assert_ne!(shared, [0; 96]);
        let mut one = [0u8; 96];
        assert_eq!(a.shared(&one), None, "nought");
        one[95] = 1;
        assert_eq!(a.shared(&one), None, "one");
        let mut last = PRIME;
        last[95] -= 1;
        assert_eq!(a.shared(&last), None, "the prime less one");
        assert_eq!(a.shared(&PRIME), None, "the prime");
        assert_eq!(a.shared(&[0xFF; 96]), None, "more than the prime");
        one[95] = 2;
        assert!(a.shared(&one).is_some());
    }

    #[test]
    fn the_cipher() {
        // The keystream of the key "Key", as it is written down everywhere, begins
        // EB 9F 77 81; ours is past its first 1024 bytes, so it is made here by hand.
        let mut s: Vec<u8> = (0..=255).collect();
        let key = [7u8; 20];
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % 20]);
            s.swap(i, j as usize);
        }
        let (mut i, mut j) = (0u8, 0u8);
        let mut stream = Vec::new();
        for _ in 0..1030 {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            stream.push(s[s[i as usize].wrapping_add(s[j as usize]) as usize]);
        }
        let mut ours = [0u8; 6];
        Rc4::new(&key).apply(&mut ours);
        assert_eq!(ours, stream[1024..]);
        // And twice through is as it was.
        let mut text = *b"attack at dawn";
        Rc4::new(&key).apply(&mut text);
        assert_ne!(&text, b"attack at dawn");
        Rc4::new(&key).apply(&mut text);
        assert_eq!(&text, b"attack at dawn");
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len() / 2).map(|at| u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).unwrap()).collect()
    }

    /// Numbers worked out by other arithmetic than ours (Python's own), once, and
    /// written down: what goes to the peer for a secret, what two arrive at, and the
    /// cipher's keystream past its first 1024 bytes.
    #[test]
    fn it_is_as_others_work_it_out() {
        let (a, b) = (Secret([1; 20]), Secret([2; 20]));
        let public = "d0e3956c8bb7401546dd5f47415fec488545a032debe8a9705aff32021c9ace338096db3b46ab61bd5dced30a7f7963a\
                      b0757540bd866106adbd811151f6fdbf4209b3bde658e0079aac8cd96313a29c2d63ff789e0ac4e0d60f9d1b0b387720";
        let shared = "478531421d985de779c1fd27f0fe13f8a8e15b9e171f3d1bb7d2830b0f8c94241a5fe6560179bae85b6143d1b35e936e\
                      c89d2493892249207efd26e998332ed835dd7a90481517d4c9e58175d644e232317e1e970e55b48ec7cbe8fab193d842";
        assert_eq!(a.public().to_vec(), unhex(public));
        assert_eq!(a.shared(&b.public()).unwrap().to_vec(), unhex(shared));
        let key: [u8; 20] = std::array::from_fn(|at| at as u8);
        let mut stream = [0u8; 16];
        Rc4::new(&key).apply(&mut stream);
        assert_eq!(stream.to_vec(), unhex("cb84e3c95ede7bb7651390078ae97777"));
        assert_eq!(named(&SKEY).to_vec(), unhex("54c968b6fda36f273651e1ab30add7f6f3e87982"));
    }

    /// A peer written out here step by step as the exchange is described, with none of
    /// what goes on above: no padding anywhere, nothing said with the exchange, what it
    /// has to say coming behind it as the first of its stream. Other clients are so.
    #[test]
    fn a_peer_that_does_the_least_the_exchange_asks_is_understood_either_way_round() {
        let theirs = Secret([9; 20]);
        // It comes to us.
        let mut b = Responder::new(Ways::RC4_ONLY, [2; 20]);
        let mut which = |name: &[u8; 20]| (*name == named(&SKEY)).then_some(SKEY);
        let mut to_a = Vec::new();
        assert!(matches!(b.feed(&theirs.public(), &mut to_a, &mut which), Ok(Step::More)));
        let ours: [u8; 96] = to_a[..96].try_into().unwrap();
        let shared = theirs.shared(&ours).unwrap();
        let (mut out, mut back) =
            (Rc4::new(&hashed(&[b"keyA", &shared, &SKEY])), Rc4::new(&hashed(&[b"keyB", &shared, &SKEY])));
        let mut said = hashed(&[b"req1", &shared]).to_vec();
        said.extend_from_slice(&xor(hashed(&[b"req2", &SKEY]), &hashed(&[b"req3", &shared])));
        // Eight bytes of nothing, RC4 offered, no padding, nothing said with it: and then
        // its handshake, as the first of what it says.
        let mut rest = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0].to_vec();
        rest.extend_from_slice(b"\x13BitTorrent protocol, and so on");
        out.apply(&mut rest);
        said.extend_from_slice(&rest);
        to_a.clear();
        let Ok(Step::Done(mut agreed)) = b.feed(&said, &mut to_a, &mut which) else { panic!() };
        assert_eq!(agreed.already, b"\x13BitTorrent protocol, and so on");
        // What we answer, past our padding, is nothing, RC4 chosen, and padding of ours.
        let mut mark = [0u8; 8];
        back.apply(&mut mark);
        let at = to_a.windows(8).position(|window| window == mark).unwrap();
        let mut answer = to_a[at + 8..].to_vec();
        back.apply(&mut answer);
        assert_eq!(
            (&answer[..4], answer.len() - 6),
            (&[0, 0, 0, 2][..], usize::from(answer[4]) << 8 | usize::from(answer[5]))
        );
        // And what is said after, either way, is read.
        let mut more = *b"more";
        out.apply(&mut more);
        agreed.read.as_mut().unwrap().apply(&mut more);
        agreed.write.as_mut().unwrap().apply(&mut more);
        back.apply(&mut more);
        assert_eq!(&more, b"more");

        // We come to it.
        let mut to_b = Vec::new();
        let mut a = Initiator::new(SKEY, Ways { rc4: true, open: true }, [1; 20], b"first", &mut to_b);
        let ours: [u8; 96] = to_b[..96].try_into().unwrap();
        let shared = theirs.shared(&ours).unwrap();
        to_b.clear();
        assert!(matches!(a.feed(&theirs.public(), &mut to_b), Ok(Step::More)));
        let (mut from_us, mut to_us) =
            (Rc4::new(&hashed(&[b"keyA", &shared, &SKEY])), Rc4::new(&hashed(&[b"keyB", &shared, &SKEY])));
        // It finds what we say by the hash of the secret, and reads on from there.
        let at = to_b.windows(20).position(|window| window == hashed(&[b"req1", &shared])).unwrap();
        assert_eq!(to_b[at + 20..at + 40], xor(hashed(&[b"req2", &SKEY]), &hashed(&[b"req3", &shared])));
        let mut rest = to_b[at + 40..].to_vec();
        from_us.apply(&mut rest);
        let padding = usize::from(rest[12]) << 8 | usize::from(rest[13]);
        assert_eq!(rest[..12], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3]);
        assert_eq!(rest[14 + padding..], [&[0, 5][..], b"first"].concat());
        // Nothing, RC4 chosen, no padding; and its handshake right behind.
        let mut answer = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0].to_vec();
        answer.extend_from_slice(b"theirs");
        to_us.apply(&mut answer);
        let Ok(Step::Done(agreed)) = a.feed(&answer, &mut to_b) else { panic!() };
        assert_eq!(agreed.already, b"theirs");
    }

    /// Two sides talk, a few bytes at a time, until both are done.
    fn talk(
        offered: Ways,
        taken: Ways,
        first: &[u8],
        chunk: usize,
        after: (&[u8], &[u8]),
    ) -> Result<(Agreed, Agreed), Error> {
        let mut to_b = Vec::new();
        let mut a = Initiator::new(SKEY, offered, [1; 20], first, &mut to_b);
        let mut b = Responder::new(taken, [2; 20]);
        let mut which = |name: &[u8; 20]| (*name == named(&SKEY)).then_some(SKEY);
        let (mut to_a, mut a_done, mut b_done) = (Vec::new(), None, None);
        for _ in 0..10_000 {
            if b_done.is_none() && !to_b.is_empty() {
                let part: Vec<u8> = to_b.drain(..chunk.min(to_b.len())).collect();
                if let Step::Done(agreed) = b.feed(&part, &mut to_a, &mut which)? {
                    b_done = Some(agreed);
                }
            }
            if a_done.is_none() && !to_a.is_empty() {
                let part: Vec<u8> = to_a.drain(..chunk.min(to_a.len())).collect();
                if let Step::Done(agreed) = a.feed(&part, &mut to_b)? {
                    a_done = Some(agreed);
                }
            }
            if let (Some(_), Some(_)) = (&a_done, &b_done) {
                break;
            }
        }
        let (mut a, mut b) = (*a_done.expect("the one that came is done"), *b_done.expect("the other is done"));
        // What each says next reaches the other as it was said.
        let through = |write: &mut Option<Rc4>, read: &mut Option<Rc4>, text: &[u8]| {
            let mut bytes = text.to_vec();
            if let Some(write) = write {
                write.apply(&mut bytes);
                assert_ne!(bytes, text);
            }
            if let Some(read) = read {
                read.apply(&mut bytes);
            }
            assert_eq!(bytes, text);
        };
        through(&mut a.write, &mut b.read, after.0);
        through(&mut b.write, &mut a.read, after.1);
        Ok((a, b))
    }

    #[test]
    fn two_sides_agree_whatever_the_pieces_it_comes_in() {
        let first = b"\x13BitTorrent protocol and the rest of a handshake";
        for chunk in [1, 2, 7, 96, 97, 500, 100_000] {
            let (a, b) = talk(Ways::RC4_ONLY, Ways::RC4_ONLY, first, chunk, (b"from a", b"from b")).unwrap();
            assert_eq!((a.skey, b.skey), (SKEY, SKEY));
            assert!(a.read.is_some() && a.write.is_some() && b.read.is_some() && b.write.is_some());
            // What the one that came had to say first is with the other, as it was said.
            assert_eq!((a.already.as_slice(), b.already.as_slice()), (&[][..], &first[..]));
        }
        // With nothing to say first, too.
        let (_, b) = talk(Ways::RC4_ONLY, Ways::RC4_ONLY, b"", 13, (b"x", b"y")).unwrap();
        assert!(b.already.is_empty());
    }

    #[test]
    fn what_is_gone_on_with_is_what_both_will_have() {
        let both = Ways { rc4: true, open: true };
        let open = Ways { rc4: false, open: true };
        // The cipher where both will have it, whatever else they would.
        let (a, b) = talk(both, both, b"first", 50, (b"a", b"b")).unwrap();
        assert!(a.read.is_some() && b.write.is_some());
        // In the open where that is all one of them will have: nothing goes through a
        // cipher after the exchange, and what was said first is read all the same.
        for (offered, taken) in [(both, open), (open, both), (open, open)] {
            let (a, b) = talk(offered, taken, b"first", 50, (b"a", b"b")).unwrap();
            assert!(a.read.is_none() && a.write.is_none() && b.read.is_none() && b.write.is_none());
            assert_eq!(b.already, b"first");
        }
        // And nothing where there is nothing in common.
        for (offered, taken) in [(Ways::RC4_ONLY, open), (open, Ways::RC4_ONLY)] {
            assert_eq!(talk(offered, taken, b"first", 50, (b"a", b"b")).unwrap_err(), Error::NothingInCommon);
        }
    }

    #[test]
    fn what_follows_the_exchange_at_once_is_not_lost() {
        // The one that came says more right behind the exchange, and the other answers
        // right behind its own: both arrive with the exchange and are read as they were said.
        let mut to_b = Vec::new();
        let mut a = Initiator::new(SKEY, Ways::RC4_ONLY, [3; 20], b"first", &mut to_b);
        let mut b = Responder::new(Ways::RC4_ONLY, [4; 20]);
        let mut which = |_: &[u8; 20]| Some(SKEY);
        let mut to_a = Vec::new();
        assert!(matches!(b.feed(&to_b, &mut to_a, &mut which), Ok(Step::More)));
        to_b.clear();
        assert!(matches!(a.feed(&to_a, &mut to_b), Ok(Step::More)));
        to_a.clear();
        // A cannot say more before it has B's answer, since its cipher is with the
        // exchange; but B can, and does.
        let Ok(Step::Done(mut b)) = b.feed(&to_b, &mut to_a, &mut which) else { panic!() };
        let mut more = b"and more from b".to_vec();
        b.write.as_mut().unwrap().apply(&mut more);
        to_a.extend_from_slice(&more);
        let Ok(Step::Done(a)) = a.feed(&to_a, &mut to_b) else { panic!() };
        assert_eq!((a.already.as_slice(), b.already.as_slice()), (&b"and more from b"[..], &b"first"[..]));
    }

    #[test]
    fn a_torrent_that_is_not_here_and_a_peer_that_does_not_go_on_as_it_should() {
        let mut to_b = Vec::new();
        Initiator::new(SKEY, Ways::RC4_ONLY, [1; 20], b"first", &mut to_b);
        let mut nothing_here = |_: &[u8; 20]| None;
        let mut another = |_: &[u8; 20]| Some([9; 20]);
        // The exchange as far as naming the torrent, by hand.
        let begun = |which: &mut dyn FnMut(&[u8; 20]) -> Option<[u8; 20]>| {
            let mut to_b = Vec::new();
            let mut a = Initiator::new(SKEY, Ways::RC4_ONLY, [1; 20], b"first", &mut to_b);
            let mut b = Responder::new(Ways::RC4_ONLY, [2; 20]);
            let mut to_a = Vec::new();
            b.feed(&to_b, &mut to_a, which).unwrap();
            to_b.clear();
            a.feed(&to_a, &mut to_b).unwrap();
            b.feed(&to_b, &mut Vec::new(), which).map(|_| ())
        };
        assert_eq!(begun(&mut nothing_here), Err(Error::NoSuchTorrent));
        assert_eq!(begun(&mut another), Err(Error::NoSuchTorrent), "one that is said to be it and is not");

        // A key that is none; and rubbish after a key, as long as the padding may be and
        // a mark: there the looking ends.
        let mut b = Responder::new(Ways::RC4_ONLY, [2; 20]);
        assert_eq!(b.feed(&[0; 96], &mut Vec::new(), &mut nothing_here).unwrap_err(), Error::Key);
        let mut b = Responder::new(Ways::RC4_ONLY, [2; 20]);
        let mut rubbish = vec![5u8; 96 + 531];
        assert!(matches!(b.feed(&rubbish, &mut Vec::new(), &mut nothing_here), Ok(Step::More)));
        assert_eq!(b.feed(&[5], &mut Vec::new(), &mut nothing_here).unwrap_err(), Error::Lost);
        let mut a = Initiator::new(SKEY, Ways::RC4_ONLY, [1; 20], b"", &mut Vec::new());
        rubbish.truncate(96 + 519);
        assert!(matches!(a.feed(&rubbish, &mut Vec::new()), Ok(Step::More)));
        assert_eq!(a.feed(&[5], &mut Vec::new()).unwrap_err(), Error::Lost);

        // Whatever comes, in whatever pieces: an end, and nothing kept past what may come.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut chance = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as usize % below.max(1)
        };
        for round in 0..300 {
            let mut to_b = Vec::new();
            let mut a = Initiator::new(SKEY, Ways::RC4_ONLY, [round as u8; 20], b"first", &mut to_b);
            let mut b = Responder::new(Ways::RC4_ONLY, [!(round as u8); 20]);
            let mut which = |name: &[u8; 20]| (*name == named(&SKEY)).then_some(SKEY);
            let mut to_a = Vec::new();
            let (mut a_over, mut b_over) = (false, false);
            for _ in 0..40 {
                // Now and then a byte is not as it was sent.
                if chance(3) == 0 && !to_b.is_empty() {
                    let at = chance(to_b.len());
                    to_b[at] ^= 1 << chance(8);
                }
                if chance(3) == 0 && !to_a.is_empty() {
                    let at = chance(to_a.len());
                    to_a[at] ^= 1 << chance(8);
                }
                if !b_over {
                    let part: Vec<u8> = to_b.drain(..chance(200).min(to_b.len())).collect();
                    b_over = !matches!(b.feed(&part, &mut to_a, &mut which), Ok(Step::More));
                }
                if !a_over {
                    let part: Vec<u8> = to_a.drain(..chance(200).min(to_a.len())).collect();
                    a_over = !matches!(a.feed(&part, &mut to_b), Ok(Step::More));
                }
                assert!(a.came.bytes.len() < 4096 && b.came.bytes.len() < 70_000);
            }
        }
    }
}
