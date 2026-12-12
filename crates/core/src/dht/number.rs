//! The number a node goes by, made from the address it is seen at (BEP 42).
//!
//! A node that goes by any number it likes can go by one next to a torrent's, and be
//! the one that is asked who has it and is told who does: it has only to say so. With
//! the beginning of its number made from its address, one address has eight
//! beginnings to choose from and no others, and whoever would stand next to a torrent
//! needs an address that happens to lead there. The beginning is 21 bits; the rest is
//! chance, but for the last byte, of which three bits say which of the eight it is.
//!
//! What is made here is the number, and whether a number is one that an address may go
//! by. An address that is not of the internet makes no number: nobody outside sees a
//! node at it, and whoever is on its network is not kept out by a number.

use std::net::IpAddr;

use super::krpc::NodeId;

/// What of an address the number is made from: of one over IPv4, so that a network
/// of 256 has as many beginnings as one address; of one over IPv6, its first half, a
/// machine being given the whole of the second.
const OF_V4: [u8; 4] = [0x03, 0x0f, 0x3f, 0xff];
const OF_V6: [u8; 8] = [0x01, 0x03, 0x07, 0x0f, 0x1f, 0x3f, 0x7f, 0xff];

/// CRC-32C (Castagnoli), a bit at a time: it is eight bytes at the most that are
/// summed, and seldom.
fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82F6_3B78 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// The 21 bits a number begins with, of one at `ip` whose number ends in `last`: in
/// three bytes, the last five bits of them nought.
fn beginning(ip: IpAddr, last: u8) -> [u8; 3] {
    let mut from = [0u8; 8];
    let length = match ip.to_canonical() {
        IpAddr::V4(ip) => {
            from.iter_mut().zip(ip.octets()).zip(OF_V4).for_each(|((from, byte), of)| *from = byte & of);
            4
        }
        IpAddr::V6(ip) => {
            from.iter_mut().zip(ip.octets()).zip(OF_V6).for_each(|((from, byte), of)| *from = byte & of);
            8
        }
    };
    from[0] |= (last & 7) << 5;
    let [first, second, third, _] = crc32c(&from[..length]).to_be_bytes();
    [first, second, third & 0xF8]
}

/// A number for one seen at `ip` to go by: `chance` with its beginning made from the
/// address.
pub fn number_for(ip: IpAddr, chance: NodeId) -> NodeId {
    let mut id = chance;
    let [first, second, third] = beginning(ip, id[19]);
    (id[0], id[1], id[2]) = (first, second, third | (id[2] & 7));
    id
}

/// Whether `id` is a number one seen at `ip` may go by.
pub fn goes_by(id: &NodeId, ip: IpAddr) -> bool {
    let [first, second, third] = beginning(ip, id[19]);
    (id[0], id[1], id[2] & 0xF8) == (first, second, third)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sum_is_the_one_everybody_makes() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn a_number_is_made_from_an_address_as_the_specification_has_it() {
        // The addresses BEP 42 gives, the chance it took for each, and how the number
        // begins and ends.
        let written: [([u8; 4], u8, [u8; 3]); 5] = [
            ([124, 31, 75, 21], 1, [0x5f, 0xbf, 0xbf]),
            ([21, 75, 31, 124], 86, [0x5a, 0x3c, 0xe9]),
            ([65, 23, 51, 170], 22, [0xa5, 0xd4, 0x32]),
            ([84, 124, 73, 14], 65, [0x1b, 0x03, 0x21]),
            ([43, 213, 53, 83], 90, [0xe5, 0x6f, 0x6c]),
        ];
        for (ip, last, begins) in written {
            let ip = IpAddr::from(ip);
            let mut theirs = [0x77; 20];
            theirs[..3].copy_from_slice(&begins);
            theirs[19] = last;
            assert!(goes_by(&theirs, ip), "{ip}");
            // Ours for the same chance begins as theirs does, as far as it is made
            // from the address, and is otherwise the chance it was given.
            let mut chance = [0x77; 20];
            (chance[2], chance[19]) = (begins[2], last);
            assert_eq!(number_for(ip, chance), theirs, "{ip}");
            let ours = number_for(ip, [last; 20]);
            assert!(goes_by(&ours, ip) && ours[3..] == [last; 17] && ours[2] & 7 == last & 7, "{ip}");
            // One bit of the 21 another, and it is no number of that address; nor is
            // theirs the number of the next address but one in the list.
            for bit in 0..21 {
                let mut other = theirs;
                other[bit / 8] ^= 0x80 >> (bit % 8);
                assert!(!goes_by(&other, ip), "{ip}: bit {bit}");
            }
        }
        assert!(!goes_by(&number_for([124, 31, 75, 21].into(), [1; 20]), [21, 75, 31, 124].into()));
    }

    #[test]
    fn what_of_an_address_makes_no_difference_makes_none_and_an_address_written_two_ways_is_one() {
        // The last byte of an address over IPv4 is all in it; of the first, two bits.
        let id = number_for([84, 124, 73, 14].into(), [9; 20]);
        assert!(!goes_by(&id, [84, 124, 73, 15].into()));
        assert!(goes_by(&id, [0x54 | 0xFC, 124 | 0xF0, 73 | 0xC0, 14].into()));
        // Over IPv6 it is the first half, and of that less and less towards its beginning.
        let v6: IpAddr = "2001:db8:1:2:3:4:5:6".parse().unwrap();
        let id = number_for(v6, [9; 20]);
        assert!(goes_by(&id, v6) && goes_by(&id, "2001:db8:1:2:ffff::1".parse().unwrap()));
        assert!(!goes_by(&id, "2001:db8:1:3:3:4:5:6".parse().unwrap()));
        // An address over IPv4 written as one over IPv6 is the address it is.
        let id = number_for([84, 124, 73, 14].into(), [9; 20]);
        assert!(goes_by(&id, "::ffff:84.124.73.14".parse().unwrap()));
        assert_eq!(number_for("::ffff:84.124.73.14".parse().unwrap(), [9; 20]), id);
    }
}
