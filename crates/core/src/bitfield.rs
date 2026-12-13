//! A bit for every piece: the pieces we have, the pieces a peer says it has.

/// Bits in the order peers send them: the first piece is the highest bit of the first byte.
/// Kept in words of 64, so counting them and finding the next one goes a word at a time; a
/// torrent of a million pieces is asked "has this peer anything we lack" all the time.
#[derive(Clone, PartialEq, Eq)]
pub struct Bitfield {
    words: Box<[u64]>,
    len: u32,
}

/// A bitfield a peer sent that is not of this torrent's number of pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a bitfield of {got} bytes for a torrent whose pieces take {expected}")]
pub struct WrongLength {
    pub expected: usize,
    pub got: usize,
}

impl Bitfield {
    /// `len` bits, none set.
    pub fn new(len: u32) -> Bitfield {
        Bitfield { words: vec![0; (len as usize).div_ceil(64)].into(), len }
    }

    /// `len` bits, all set.
    pub fn full(len: u32) -> Bitfield {
        let mut field = Bitfield { words: vec![u64::MAX; (len as usize).div_ceil(64)].into(), len };
        field.clear_spare();
        field
    }

    /// From the bytes of a peer's `bitfield` message. Bits past the last piece are spare
    /// and should be zero; some clients leave rubbish there, and it is dropped.
    pub fn from_wire(bytes: &[u8], len: u32) -> Result<Bitfield, WrongLength> {
        let expected = (len as usize).div_ceil(8);
        if bytes.len() != expected {
            return Err(WrongLength { expected, got: bytes.len() });
        }
        let mut field = Bitfield::new(len);
        for (word, chunk) in field.words.iter_mut().zip(bytes.chunks(8)) {
            let mut be = [0; 8];
            be[..chunk.len()].copy_from_slice(chunk);
            *word = u64::from_be_bytes(be);
        }
        field.clear_spare();
        Ok(field)
    }

    /// The bytes of a `bitfield` message.
    pub fn to_wire(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = self.words.iter().flat_map(|w| w.to_be_bytes()).collect();
        bytes.truncate((self.len as usize).div_ceil(8));
        bytes
    }

    fn clear_spare(&mut self) {
        let used = self.len % 64;
        if used != 0
            && let Some(last) = self.words.last_mut()
        {
            *last &= u64::MAX << (64 - used);
        }
    }

    pub fn len(&self) -> u32 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether bit `i` is set. A bit past the end is not.
    pub fn get(&self, i: u32) -> bool {
        i < self.len && self.words[(i / 64) as usize] & mask(i) != 0
    }

    /// Sets or clears bit `i`, and says whether that changed it. A bit past the end is
    /// left alone: a peer that says it has piece nine of eight has said nothing.
    pub fn set(&mut self, i: u32, on: bool) -> bool {
        if i >= self.len {
            return false;
        }
        let word = &mut self.words[(i / 64) as usize];
        let was = *word & mask(i) != 0;
        if on {
            *word |= mask(i);
        } else {
            *word &= !mask(i);
        }
        was != on
    }

    /// How many bits are set.
    pub fn count(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    pub fn all(&self) -> bool {
        self.count() == self.len
    }

    pub fn none(&self) -> bool {
        self.words.iter().all(|w| *w == 0)
    }

    /// The set bits, from the first.
    pub fn ones(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(at, word)| {
            let mut word = *word;
            std::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let bit = word.leading_zeros();
                word &= !(1 << (63 - bit));
                Some(at as u32 * 64 + bit)
            })
        })
    }

    /// Whether any bit set here is not set in `other`: whether a peer with these pieces
    /// has one that we, with `other`, lack. Both are of the same torrent.
    pub fn has_any_not_in(&self, other: &Bitfield) -> bool {
        self.words.iter().zip(other.words.iter()).any(|(mine, theirs)| mine & !theirs != 0)
    }

    /// Whether any bit is set in both: whether a peer with these pieces has one of the
    /// pieces `other` marks as wanted.
    pub fn intersects(&self, other: &Bitfield) -> bool {
        self.words.iter().zip(other.words.iter()).any(|(mine, theirs)| mine & theirs != 0)
    }
}

fn mask(i: u32) -> u64 {
    1 << (63 - i % 64)
}

impl std::fmt::Debug for Bitfield {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitfield({} of {})", self.count(), self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_in_the_order_peers_send_them() {
        let mut field = Bitfield::new(10);
        assert!(field.set(0, true));
        assert!(!field.set(0, true));
        field.set(9, true);
        assert_eq!(field.to_wire(), [0b1000_0000, 0b0100_0000]);
        assert_eq!(field.ones().collect::<Vec<_>>(), [0, 9]);
        assert_eq!(field.count(), 2);
        assert!(field.get(9) && !field.get(8) && !field.get(10));
        assert!(!field.set(10, true), "past the end");
        assert_eq!(field.count(), 2);
    }

    #[test]
    fn a_peers_bitfield() {
        let field = Bitfield::from_wire(&[0xff, 0xff], 10).unwrap();
        assert_eq!(field.count(), 10, "the spare bits are dropped");
        assert!(field.all());
        assert_eq!(field.to_wire(), [0xff, 0xc0]);
        assert_eq!(Bitfield::from_wire(&[0xff], 10), Err(WrongLength { expected: 2, got: 1 }));
        assert_eq!(Bitfield::from_wire(&[0xff; 3], 10), Err(WrongLength { expected: 2, got: 3 }));
        assert!(Bitfield::from_wire(&[], 0).unwrap().is_empty());
    }

    #[test]
    fn more_than_a_word() {
        let mut field = Bitfield::full(130);
        assert_eq!(field.count(), 130);
        assert_eq!(field.to_wire().len(), 17);
        assert_eq!(*field.to_wire().last().unwrap(), 0b1100_0000);
        field.set(64, false);
        field.set(129, false);
        assert_eq!(field.count(), 128);
        assert!(!field.all());
        assert_eq!(field.ones().filter(|i| (63..=66).contains(i)).collect::<Vec<_>>(), [63, 65, 66]);
        let again = Bitfield::from_wire(&field.to_wire(), 130).unwrap();
        assert_eq!(again, field);
    }

    #[test]
    fn has_a_peer_anything_we_lack() {
        let mut ours = Bitfield::new(100);
        let mut theirs = Bitfield::new(100);
        assert!(!theirs.has_any_not_in(&ours));
        theirs.set(70, true);
        assert!(theirs.has_any_not_in(&ours));
        ours.set(70, true);
        assert!(!theirs.has_any_not_in(&ours));
        assert!(!Bitfield::full(100).has_any_not_in(&Bitfield::full(100)));
        assert!(Bitfield::new(100).none());
    }
}
