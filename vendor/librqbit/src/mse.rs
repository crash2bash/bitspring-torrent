//! Message Stream Encryption, what clients call "protocol encryption": the peers agree on a
//! key (Diffie-Hellman over a fixed 768-bit prime), prove they mean the same torrent, and
//! from then on every byte in both directions goes through RC4.
//!
//! It hides the protocol from equipment that throttles BitTorrent by its plain handshake,
//! and that is all it is good for: nobody is authenticated, and RC4 is not a cipher to keep
//! secrets with. Many peers accept nothing else all the same.
//!
//! Not part of the published librqbit: added in this copy (see vendor/README.md).
//!
//! The exchange, for the side that connects (A) and the side that listens (B):
//!
//! ```text
//! A -> B  Ya, PadA
//! B -> A  Yb, PadB
//! A -> B  HASH('req1', S), HASH('req2', SKEY) xor HASH('req3', S),
//!         ENCRYPT(VC, crypto_provide, len(PadC), PadC, len(IA)), ENCRYPT(IA)
//! B -> A  ENCRYPT(VC, crypto_select, len(PadD), PadD)
//! ```
//!
//! S is the shared secret, SKEY the torrent's info hash, VC eight zero bytes, the pads random
//! bytes of random length up to 512. A's stream is keyed with HASH('keyA', S, SKEY), B's with
//! HASH('keyB', S, SKEY), and the first 1024 bytes of each keystream are thrown away.

// Limbs and cipher bytes are cut out of wider numbers on purpose, all through this file.
#![allow(clippy::cast_possible_truncation)]

use std::{
    io::{self, IoSliceMut},
    pin::Pin,
    sync::OnceLock,
    task::{Context, Poll, ready},
};

use anyhow::{Context as _, bail, ensure};
use librqbit_core::hash_id::Id20;
use sha1w::ISha1;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use crate::{
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
    vectored_traits::AsyncReadVectored,
};

/// What every unencrypted connection begins with.
const PLAIN_START: &[u8; 20] = b"\x13BitTorrent protocol";
/// The longest run of random bytes either side may put between the parts of the exchange.
const MOST_PADDING: usize = 512;
/// `crypto_provide` / `crypto_select`: the whole stream in RC4. (1 is "the exchange only,
/// then in the open", which hides nothing worth hiding and is not offered here.)
const RC4: u32 = 2;

// ---------------------------------------------------------------------------------------
// Arithmetic modulo the prime: twelve 64-bit limbs, least significant first.

type Num = [u64; 12];

/// The prime every client uses, big-endian.
const PRIME: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
                     020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
                     4FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563";

fn num(bytes: &[u8; 96]) -> Num {
    let mut n = [0u64; 12];
    for (limb, chunk) in n.iter_mut().zip(bytes.rchunks(8)) {
        *limb = u64::from_be_bytes(chunk.try_into().unwrap());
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
        let (d, b2) = d.overflowing_sub(borrow as u64);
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
            let mut raw = [0u8; 96];
            for (byte, pair) in raw.iter_mut().zip(PRIME.as_bytes().chunks(2)) {
                *byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
            }
            let p = num(&raw);

            // 1/p modulo 2^64: p is its own inverse modulo 8, and each step doubles the
            // number of correct bits.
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
                let v = t[j] as u128 + a[j] as u128 * bi as u128 + carry;
                t[j] = v as u64;
                carry = v >> 64;
            }
            let v = t[12] as u128 + carry;
            t[12] = v as u64;
            t[13] = (v >> 64) as u64;

            let m = t[0].wrapping_mul(self.n0);
            let mut carry = (t[0] as u128 + m as u128 * self.p[0] as u128) >> 64;
            for j in 1..12 {
                let v = t[j] as u128 + m as u128 * self.p[j] as u128 + carry;
                t[j - 1] = v as u64;
                carry = v >> 64;
            }
            let v = t[12] as u128 + carry;
            t[11] = v as u64;
            t[12] = t[13] + (v >> 64) as u64;
        }
        let mut r: Num = t[..12].try_into().unwrap();
        if t[12] != 0 || !less(&r, &self.p) {
            subtract(&mut r, &self.p);
        }
        r
    }

    /// base ^ exponent modulo p; the exponent big-endian.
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

/// Our half of the key agreement.
struct Secret([u8; 20]);

impl Secret {
    fn new() -> Self {
        Secret(rand::random())
    }

    /// What goes to the peer: 2 to the power of the secret.
    fn public(&self) -> [u8; 96] {
        let mut two: Num = [0; 12];
        two[0] = 2;
        bytes(&Field::get().power(&two, &self.0))
    }

    /// What both sides arrive at: the peer's number to the power of the secret.
    fn shared(&self, theirs: &[u8]) -> anyhow::Result<[u8; 96]> {
        let field = Field::get();
        let theirs = num(theirs.try_into().context("the peer's key is not 96 bytes")?);
        let mut most = field.p;
        most[0] -= 1;
        // 0, 1 and p-1 make a "secret" anyone can work out.
        ensure!(theirs[0] > 1 || theirs[1..].iter().any(|&l| l != 0), "the peer's key is degenerate");
        ensure!(less(&theirs, &most), "the peer's key is degenerate");
        Ok(bytes(&field.power(&theirs, &self.0)))
    }
}

// ---------------------------------------------------------------------------------------
// The cipher and the hashes.

struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    /// Keyed, and past the first 1024 bytes of its keystream.
    fn new(key: &[u8]) -> Self {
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
    fn apply(&mut self, data: &mut [u8]) {
        for byte in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[self.i as usize].wrapping_add(self.s[self.j as usize]);
            *byte ^= self.s[k as usize];
        }
    }
}

fn hash(parts: &[&[u8]]) -> [u8; 20] {
    let mut h = sha1w::Sha1::new();
    for part in parts {
        h.update(part);
    }
    h.finish()
}

fn xor(mut a: [u8; 20], b: &[u8; 20]) -> [u8; 20] {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
    a
}

fn padding() -> Vec<u8> {
    use rand::RngExt;
    let mut rng = rand::rng();
    let mut pad = vec![0u8; rng.random_range(0..=MOST_PADDING)];
    rng.fill(&mut pad[..]);
    pad
}

// ---------------------------------------------------------------------------------------
// The exchange.

/// What has been read from the peer and not used yet. The exchange has parts of unknown
/// length, so reading runs ahead of it; what is left at the end is the first of the stream.
#[derive(Default)]
struct Inbox {
    buf: Vec<u8>,
    pos: usize,
}

impl Inbox {
    async fn more(&mut self, read: &mut BoxAsyncReadVectored) -> anyhow::Result<()> {
        let mut chunk = [0u8; 1024];
        let n = read.read(&mut chunk).await?;
        ensure!(n > 0, "the peer closed the connection");
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    async fn take(&mut self, read: &mut BoxAsyncReadVectored, n: usize) -> anyhow::Result<Vec<u8>> {
        while self.buf.len() - self.pos < n {
            self.more(read).await?;
        }
        self.pos += n;
        Ok(self.buf[self.pos - n..self.pos].to_vec())
    }

    /// Moves past `mark`, which comes after some padding.
    async fn skip_to(&mut self, read: &mut BoxAsyncReadVectored, mark: &[u8]) -> anyhow::Result<()> {
        loop {
            let unread = &self.buf[self.pos..];
            if let Some(at) = unread.windows(mark.len()).position(|w| w == mark) {
                ensure!(at <= MOST_PADDING, "more padding than there may be");
                self.pos += at + mark.len();
                return Ok(());
            }
            ensure!(unread.len() < MOST_PADDING + mark.len(), "this is not an encrypted handshake");
            self.more(read).await?;
        }
    }

    fn rest(self) -> Vec<u8> {
        self.buf[self.pos..].to_vec()
    }
}

/// The connecting side: makes an open connection to a peer into an encrypted one.
///
/// An error means the peer does not do encryption, or does not have the torrent; the
/// connection is of no more use either way.
pub(crate) async fn initiate(
    mut read: BoxAsyncReadVectored,
    mut write: BoxAsyncWrite,
    info_hash: &Id20,
) -> anyhow::Result<(BoxAsyncReadVectored, BoxAsyncWrite)> {
    let secret = Secret::new();
    let mut hello = secret.public().to_vec();
    hello.extend(padding());
    write.write_all(&hello).await?;

    let mut inbox = Inbox::default();
    let theirs = inbox.take(&mut read, 96).await?;
    let s = secret.shared(&theirs)?;
    let mut outgoing = Rc4::new(&hash(&[b"keyA", &s, &info_hash.0]));
    let mut incoming = Rc4::new(&hash(&[b"keyB", &s, &info_hash.0]));

    let mut message = Vec::with_capacity(56);
    message.extend(hash(&[b"req1", &s]));
    message.extend(xor(hash(&[b"req2", &info_hash.0]), &hash(&[b"req3", &s])));
    // VC, crypto_provide, no PadC, no IA: our handshake follows as the stream's first bytes.
    let mut offer = [0u8; 16];
    offer[8..12].copy_from_slice(&RC4.to_be_bytes());
    outgoing.apply(&mut offer);
    message.extend(offer);
    write.write_all(&message).await?;

    // The answer starts with VC encrypted: eight zeroes, so the start of their keystream.
    let mut mark = [0u8; 8];
    incoming.apply(&mut mark);
    inbox.skip_to(&mut read, &mark).await?;
    let mut head = inbox.take(&mut read, 6).await?;
    incoming.apply(&mut head);
    let select = u32::from_be_bytes(head[..4].try_into().unwrap());
    let pad = u16::from_be_bytes(head[4..].try_into().unwrap()) as usize;
    ensure!(select == RC4, "the peer chose encryption {select}, which was not offered");
    ensure!(pad <= MOST_PADDING, "more padding than there may be");
    let mut pad = inbox.take(&mut read, pad).await?;
    incoming.apply(&mut pad);

    let mut first = inbox.rest();
    incoming.apply(&mut first);
    Ok((Box::new(Reader::new(read, Some(incoming), first)), Box::new(Writer::new(write, outgoing))))
}

/// The listening side: takes a connection as it comes, encrypted or in the open.
///
/// `torrents` is asked for the info hashes we have: an encrypted peer names the torrent it
/// wants before anything else, and one that wants none of ours is turned away.
pub(crate) async fn accept(
    mut read: BoxAsyncReadVectored,
    write: BoxAsyncWrite,
    torrents: impl FnOnce() -> Vec<Id20>,
) -> anyhow::Result<(BoxAsyncReadVectored, BoxAsyncWrite)> {
    let mut inbox = Inbox::default();
    loop {
        inbox.more(&mut read).await?;
        let seen = inbox.buf.len().min(PLAIN_START.len());
        if inbox.buf[..seen] != PLAIN_START[..seen] {
            return respond(inbox, read, write, torrents).await;
        }
        if seen == PLAIN_START.len() {
            return Ok((Box::new(Reader::new(read, None, inbox.rest())), write));
        }
    }
}

async fn respond(
    mut inbox: Inbox,
    mut read: BoxAsyncReadVectored,
    mut write: BoxAsyncWrite,
    torrents: impl FnOnce() -> Vec<Id20>,
) -> anyhow::Result<(BoxAsyncReadVectored, BoxAsyncWrite)> {
    let theirs = inbox.take(&mut read, 96).await?;
    let secret = Secret::new();
    let s = secret.shared(&theirs)?;
    let mut hello = secret.public().to_vec();
    hello.extend(padding());
    write.write_all(&hello).await?;

    inbox.skip_to(&mut read, &hash(&[b"req1", &s])).await?;
    let wanted = inbox.take(&mut read, 20).await?;
    let req3 = hash(&[b"req3", &s]);
    let info_hash = torrents()
        .into_iter()
        .find(|t| xor(hash(&[b"req2", &t.0]), &req3)[..] == wanted[..])
        .context("the peer wants a torrent that is not here")?;
    let mut incoming = Rc4::new(&hash(&[b"keyA", &s, &info_hash.0]));
    let mut outgoing = Rc4::new(&hash(&[b"keyB", &s, &info_hash.0]));

    let mut head = inbox.take(&mut read, 14).await?;
    incoming.apply(&mut head);
    ensure!(head[..8] == [0; 8], "the peer's key does not match ours");
    let provide = u32::from_be_bytes(head[8..12].try_into().unwrap());
    if provide & RC4 == 0 {
        bail!("the peer offers encryption {provide}, and not the one we do");
    }
    let pad = u16::from_be_bytes(head[12..].try_into().unwrap()) as usize;
    ensure!(pad <= MOST_PADDING, "more padding than there may be");
    let mut pad = inbox.take(&mut read, pad + 2).await?;
    incoming.apply(&mut pad);
    let initial = u16::from_be_bytes(pad[pad.len() - 2..].try_into().unwrap()) as usize;
    // IA, what the peer sends without waiting for our answer (its handshake, usually), is
    // simply the first of its stream.
    let mut first = inbox.take(&mut read, initial).await?;
    first.extend(inbox.rest());
    incoming.apply(&mut first);

    // VC, crypto_select, no PadD.
    let mut answer = [0u8; 14];
    answer[8..12].copy_from_slice(&RC4.to_be_bytes());
    outgoing.apply(&mut answer);
    write.write_all(&answer).await?;

    Ok((Box::new(Reader::new(read, Some(incoming), first)), Box::new(Writer::new(write, outgoing))))
}

// ---------------------------------------------------------------------------------------
// The stream after the exchange.

/// The peer's stream: first what was read ahead during the exchange, then the connection,
/// decrypted if it is an encrypted one.
struct Reader {
    inner: BoxAsyncReadVectored,
    cipher: Option<Rc4>,
    /// Read ahead, and in the clear already.
    first: Vec<u8>,
    pos: usize,
}

impl Reader {
    fn new(inner: BoxAsyncReadVectored, cipher: Option<Rc4>, first: Vec<u8>) -> Self {
        Reader { inner, cipher, first, pos: 0 }
    }

    fn take_first(&mut self, into: &mut [u8]) -> usize {
        let n = into.len().min(self.first.len() - self.pos);
        into[..n].copy_from_slice(&self.first[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos == self.first.len() {
            self.first = Vec::new();
            self.pos = 0;
        }
        n
    }
}

impl AsyncRead for Reader {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.first.is_empty() {
            let n = this.take_first(buf.initialize_unfilled());
            buf.advance(n);
            return Poll::Ready(Ok(()));
        }
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.inner).poll_read(cx, buf))?;
        if let Some(cipher) = this.cipher.as_mut() {
            cipher.apply(&mut buf.filled_mut()[before..]);
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncReadVectored for Reader {
    fn poll_read_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, vec: &mut [IoSliceMut<'_>]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !this.first.is_empty() {
            let mut n = 0;
            for slice in vec.iter_mut() {
                if this.first.is_empty() {
                    break;
                }
                n += this.take_first(slice);
            }
            return Poll::Ready(Ok(n));
        }
        let Some(cipher) = this.cipher.as_mut() else {
            return Pin::new(&mut this.inner).poll_read_vectored(cx, vec);
        };
        // The connection is given slices of its own over the same memory: a reader may move
        // the ones it is handed past what it filled (the uTP one does), and ours must still
        // start where the bytes are. Two at most, which is what the read buffer passes;
        // filling fewer than were offered is any reader's right.
        let n = match vec {
            [] => return Poll::Ready(Ok(0)),
            [one] => ready!(Pin::new(&mut this.inner).poll_read_vectored(cx, &mut [IoSliceMut::new(one)]))?,
            [one, two, ..] => {
                ready!(Pin::new(&mut this.inner).poll_read_vectored(cx, &mut [IoSliceMut::new(one), IoSliceMut::new(two)]))?
            }
        };
        {
            let mut left = n;
            for slice in vec.iter_mut() {
                let here = left.min(slice.len());
                cipher.apply(&mut slice[..here]);
                left -= here;
                if left == 0 {
                    break;
                }
            }
        }
        Poll::Ready(Ok(n))
    }
}

/// Our stream to the peer, encrypted.
///
/// The cipher moves on with every byte, so what has been encrypted must go out, all of it
/// and in order. A write therefore takes its bytes once, and is not done until the
/// connection has taken every one of them: a caller that is told to wait and comes back
/// (as `write_all` does) is given the count then.
struct Writer {
    inner: BoxAsyncWrite,
    cipher: Rc4,
    /// Encrypted and not yet all sent.
    taken: Vec<u8>,
    sent: usize,
}

impl Writer {
    /// As much as is encrypted at a time: a block of a piece with its header fits.
    const AT_A_TIME: usize = 32 * 1024;

    fn new(inner: BoxAsyncWrite, cipher: Rc4) -> Self {
        Writer { inner, cipher, taken: Vec::new(), sent: 0 }
    }

    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        while self.sent < self.taken.len() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.taken[self.sent..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.sent += n;
        }
        let all = self.taken.len();
        self.taken.clear();
        self.sent = 0;
        Poll::Ready(Ok(all))
    }
}

impl AsyncWrite for Writer {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.taken.is_empty() {
            if buf.is_empty() {
                return Poll::Ready(Ok(0));
            }
            this.taken.extend_from_slice(&buf[..buf.len().min(Self::AT_A_TIME)]);
            this.cipher.apply(&mut this.taken);
        }
        this.poll_send(cx)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_send(cx))?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_send(cx))?;
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::vectored_traits::{AsyncReadVectoredExt, AsyncReadVectoredIntoCompat};

    fn unhex(s: &str) -> Vec<u8> {
        s.as_bytes().chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()).collect()
    }

    /// Two ends of a connection, each as the library holds one.
    fn connection(buffer: usize) -> ((BoxAsyncReadVectored, BoxAsyncWrite), (BoxAsyncReadVectored, BoxAsyncWrite)) {
        let (a, b) = tokio::io::duplex(buffer);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        ((Box::new(ar.into_vectored_compat()), Box::new(aw)), (Box::new(br.into_vectored_compat()), Box::new(bw)))
    }

    fn id(byte: u8) -> Id20 {
        Id20::new([byte; 20])
    }

    #[test]
    fn powers_modulo_the_prime() {
        // Checked against Python's pow(base, exponent, p).
        let field = Field::get();
        let mut two: Num = [0; 12];
        two[0] = 2;
        let exponent = unhex("0123456789abcdef0123456789abcdef01234567");
        let public = bytes(&field.power(&two, &exponent));
        assert_eq!(public.to_vec(), unhex(PUBLIC_OF_TEST_EXPONENT));
        let other = unhex("fedcba9876543210fedcba9876543210fedcba98");
        let shared = bytes(&field.power(&num(&public), &other));
        assert_eq!(shared.to_vec(), unhex(SHARED_OF_TEST_EXPONENTS));
    }

    const PUBLIC_OF_TEST_EXPONENT: &str = "6fd4bc7aa649593205ec30348a3ccc737b61fa01e9e1762c2c53eb69033afecbdf7c13b8ac3643af78d0760b0f42db009f2b96c970f009d060faf617f117d0f1c221cea0561b9a86e852fc70a6f09ad0f82378603aa5e56b811deb3f534bf276";
    const SHARED_OF_TEST_EXPONENTS: &str = "0bf59f468e43b9f22a5fd0ccbc9bd7825a7495f6e670c31533db364b536ee297a737d565ff7829d4c397de16aec19f893e3d28eaa14eaf7e17e1026697089fdff81c7dc7e4c65e6211443d9dd3e5d8b0c0e8b2888af39637af18a75cc1b17685";

    #[test]
    fn both_sides_arrive_at_one_secret() {
        for _ in 0..20 {
            let (a, b) = (Secret::new(), Secret::new());
            assert_eq!(a.shared(&b.public()).unwrap(), b.shared(&a.public()).unwrap());
        }
        let a = Secret::new();
        let mut one = [0u8; 96];
        assert!(a.shared(&one).is_err());
        one[95] = 1;
        assert!(a.shared(&one).is_err());
        assert!(a.shared(&[0xff; 96]).is_err());
        assert!(a.shared(&[1, 2, 3]).is_err());
    }

    #[test]
    fn the_cipher() {
        // Checked against an independent RC4: the keystream for the key "Key" from its
        // 1025th byte on, which is where ours starts.
        let mut data = [0u8; 16];
        Rc4::new(b"Key").apply(&mut data);
        assert_eq!(data.to_vec(), unhex("ca88075fe00acd8a8119914d76c04993"));
    }

    #[tokio::test]
    async fn two_of_us_talk() {
        let ((ar, aw), (br, bw)) = connection(4096);
        let torrents = vec![id(1), id(2), id(3)];
        let (a, b) = tokio::join!(initiate(ar, aw, &torrents[1]), accept(br, bw, || torrents.clone()));
        let ((mut ar, mut aw), (mut br, mut bw)) = (a.unwrap(), b.unwrap());

        // More than the connection holds at once, so writes wait and come back; and read
        // both ways, plain and vectored.
        let there: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let back: Vec<u8> = (0..100_000u32).map(|i| (i * 13 + i / 17) as u8).collect();
        let (there2, back2) = (there.clone(), back.clone());
        let a = tokio::spawn(async move {
            aw.write_all(&there2).await.unwrap();
            let mut got = vec![0u8; back2.len()];
            ar.read_exact(&mut got).await.unwrap();
            assert!(got == back2);
        });
        let mut got = vec![0u8; there.len()];
        let mut at = 0;
        while at < got.len() {
            let half = ((got.len() - at) / 2).min(700);
            let (one, two) = got[at..].split_at_mut(half);
            let n = br.read_vectored(&mut [IoSliceMut::new(one), IoSliceMut::new(two)]).await.unwrap();
            assert!(n > 0);
            at += n;
        }
        assert!(got == there);
        bw.write_all(&back).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), a).await.unwrap().unwrap();
    }

    /// A connection that reads the way the uTP one does: it moves the slices it is given
    /// past what it put in them.
    struct MovesItsSlices(Vec<u8>);

    impl AsyncRead for MovesItsSlices {
        fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            unreachable!("only read vectored here")
        }
    }

    impl AsyncReadVectored for MovesItsSlices {
        fn poll_read_vectored(self: Pin<&mut Self>, _: &mut Context<'_>, vec: &mut [IoSliceMut<'_>]) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            let mut n = 0;
            for slice in vec.iter_mut() {
                let here = slice.len().min(this.0.len());
                slice[..here].copy_from_slice(&this.0[..here]);
                slice.advance(here);
                this.0.drain(..here);
                n += here;
            }
            Poll::Ready(Ok(n))
        }
    }

    #[tokio::test]
    async fn a_connection_that_moves_the_slices_it_fills() {
        let plain: Vec<u8> = (0..5000u32).map(|i| (i * 31) as u8).collect();
        let mut wire = plain.clone();
        Rc4::new(b"a key").apply(&mut wire);
        let mut reader = Reader::new(Box::new(MovesItsSlices(wire)), Some(Rc4::new(b"a key")), Vec::new());

        let mut got = vec![0u8; plain.len()];
        let mut at = 0;
        while at < got.len() {
            let end = (at + 1300).min(got.len());
            let (one, two) = got[at..end].split_at_mut((end - at) / 3);
            let n = reader.read_vectored(&mut [IoSliceMut::new(one), IoSliceMut::new(two)]).await.unwrap();
            assert!(n > 0);
            at += n;
        }
        assert!(got == plain);
    }

    #[tokio::test]
    async fn what_is_on_the_wire_is_not_the_protocol() {
        let (a, mut b) = tokio::io::duplex(4096);
        let (ar, aw) = tokio::io::split(a);
        let sent = tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_millis(200), initiate(Box::new(ar.into_vectored_compat()), Box::new(aw), &id(7))).await;
        });
        let mut seen = vec![0u8; 96];
        b.read_exact(&mut seen).await.unwrap();
        assert_ne!(&seen[..20], PLAIN_START);
        sent.await.unwrap();
    }

    #[tokio::test]
    async fn a_torrent_that_is_not_here() {
        let ((ar, aw), (br, bw)) = connection(4096);
        let (a, b) = tokio::join!(
            async { tokio::time::timeout(Duration::from_secs(2), initiate(ar, aw, &id(9))).await },
            accept(br, bw, || vec![id(1), id(2)])
        );
        assert!(b.err().unwrap().to_string().contains("not here"));
        assert!(!matches!(a, Ok(Ok(_))));
    }

    #[tokio::test]
    async fn an_open_connection_is_taken_as_it_is() {
        let ((_ar, mut aw), (br, bw)) = connection(4096);
        let mut handshake = PLAIN_START.to_vec();
        handshake.extend([0u8; 8]);
        handshake.extend([5u8; 40]);
        let all = handshake.clone();
        let writer = tokio::spawn(async move {
            // In pieces, the way a slow link or a proxy delivers it.
            for part in [&all[..1], &all[1..7], &all[7..33], &all[33..]] {
                aw.write_all(part).await.unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            aw
        });
        let (mut read, _write) = accept(br, bw, Vec::new).await.unwrap();
        let mut got = vec![0u8; handshake.len()];
        read.read_exact(&mut got).await.unwrap();
        assert_eq!(got, handshake);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn a_peer_that_sends_its_handshake_with_the_exchange() {
        // The connecting side written out by hand, with padding and an initial payload,
        // the way other clients do it.
        let ((mut ar, mut aw), (br, bw)) = connection(4096);
        let torrent = id(4);
        let accepting = tokio::spawn(accept(br, bw, move || vec![id(3), torrent]));

        let secret = Secret::new();
        aw.write_all(&secret.public()).await.unwrap();
        aw.write_all(&[0xAB; 100]).await.unwrap();
        let mut inbox = Inbox::default();
        let theirs = inbox.take(&mut ar, 96).await.unwrap();
        let s = secret.shared(&theirs).unwrap();
        let mut outgoing = Rc4::new(&hash(&[b"keyA", &s, &torrent.0]));
        let mut incoming = Rc4::new(&hash(&[b"keyB", &s, &torrent.0]));

        let mut message = hash(&[b"req1", &s]).to_vec();
        message.extend(xor(hash(&[b"req2", &torrent.0]), &hash(&[b"req3", &s])));
        let mut tail = vec![0u8; 8];
        tail.extend(3u32.to_be_bytes()); // plain or RC4
        tail.extend(5u16.to_be_bytes());
        tail.extend([9u8; 5]); // PadC
        tail.extend(11u16.to_be_bytes());
        tail.extend(b"hello there"); // IA
        tail.extend(b", and more");
        outgoing.apply(&mut tail);
        message.extend(tail);
        aw.write_all(&message).await.unwrap();

        let (mut read, mut write) = accepting.await.unwrap().unwrap();
        let mut got = vec![0u8; 21];
        read.read_exact(&mut got).await.unwrap();
        assert_eq!(got, b"hello there, and more");

        let mut mark = [0u8; 8];
        incoming.apply(&mut mark);
        inbox.skip_to(&mut ar, &mark).await.unwrap();
        let mut head = inbox.take(&mut ar, 6).await.unwrap();
        incoming.apply(&mut head);
        assert_eq!(head, [0, 0, 0, 2, 0, 0]);
        write.write_all(b"general").await.unwrap();
        let mut answer = inbox.take(&mut ar, 7).await.unwrap();
        incoming.apply(&mut answer);
        assert_eq!(answer, b"general");
    }
}
