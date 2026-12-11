//! What peers say to each other, as bytes: the handshake a connection opens with, the
//! messages that follow it, and the extension messages carried inside those.
//!
//! Nothing here touches a socket. Bytes that have arrived are handed in and messages come
//! out; messages are handed in and the bytes to send come out. Whoever owns the connection
//! reads into one buffer and asks [`Decoder::decode`] what is at the front of it. What
//! comes back borrows from that buffer, so a block of a piece goes from the network to the
//! piece it belongs in with one copy, made by the caller, and the messages that come by the
//! thousand (blocks, requests, haves) cost no allocation at all.
//!
//! What a peer sends is read strictly where being lenient would cost us: a length that no
//! message of its kind can have, or one larger than anything we would accept, ends the
//! connection as soon as it is seen, before the bytes it promises have been waited for.
//! That is also what tells an encrypted or otherwise foreign stream from a BitTorrent one
//! within its first few bytes. It is read tolerantly where the world is known to be untidy:
//! a message with an id nobody has heard of is handed over as [`Message::Unknown`], and an
//! extended handshake with odd fields is still a handshake.
//!
//! Whether a piece exists or a block lies inside its piece is not asked here. That takes
//! the torrent's layout, which the caller has.

mod compact;
mod extended;
mod handshake;
mod message;

pub use compact::{normalised, parse_compact_v4, parse_compact_v6, push_compact};
pub use extended::{
    DontHave, EXTENDED_HANDSHAKE, ExtendedError, ExtendedHandshake, HolepunchMessage, LT_DONTHAVE, LT_UPLOAD_ONLY,
    MetadataMessage, PexFlags, PexMessage, UT_HOLEPUNCH, UT_METADATA, UT_PEX,
};
pub use handshake::{HANDSHAKE_LEN, Handshake, HandshakeError, Reserved};
pub use message::{BlockRequest, DecodeError, Decoder, HashRequest, Message, PIECE_HEADER_LEN, encode_piece_header};

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;
    use crate::ids::PeerId;

    /// Numbers that look like chance and are the same every time.
    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, limit: usize) -> usize {
            (self.next() % limit as u64) as usize
        }

        fn bytes(&mut self, len: usize) -> Vec<u8> {
            (0..len).map(|_| (self.next() >> 24) as u8).collect()
        }
    }

    /// Hands `bytes` to everything that reads what a stranger sent. Nothing is asked of
    /// the answers but that they come.
    fn read_as_everything(bytes: &[u8]) {
        let _ = Handshake::decode(bytes);
        let _ = ExtendedHandshake::decode(bytes);
        let _ = MetadataMessage::decode(bytes);
        let _ = PexMessage::decode(bytes);
        let _ = HolepunchMessage::decode(bytes);
        let _ = DontHave::decode(bytes);
        let _ = parse_compact_v4(bytes).count();
        let _ = parse_compact_v6(bytes).count();
        read_as_messages(&Decoder::default(), bytes);
        read_as_messages(&Decoder::new(64), bytes);
    }

    /// Reads messages off the front of `bytes` until there are no more or one is bad, as a
    /// connection would, and checks that the decoder never claims bytes it was not given.
    fn read_as_messages(decoder: &Decoder, bytes: &[u8]) {
        let mut rest = bytes;
        loop {
            let needed = decoder.needed(rest);
            match decoder.decode(rest) {
                Ok(Some((message, used))) => {
                    assert!((4..=rest.len()).contains(&used));
                    assert_eq!(needed, Ok(Some(used)));
                    assert_eq!(message.encoded_len(), used);
                    let mut again = Vec::new();
                    message.encode(&mut again);
                    assert_eq!(again, &rest[..used], "what was read is written as it was");
                    if let Message::Extended { payload, .. } = message {
                        let _ = ExtendedHandshake::decode(payload);
                        let _ = MetadataMessage::decode(payload);
                        let _ = PexMessage::decode(payload);
                        let _ = HolepunchMessage::decode(payload);
                        let _ = DontHave::decode(payload);
                    }
                    rest = &rest[used..];
                }
                Ok(None) => {
                    assert!(needed.is_ok_and(|needed| needed.is_none_or(|needed| needed > rest.len())));
                    break;
                }
                Err(error) => {
                    assert_eq!(needed, Err(error), "refused as early by one as by the other");
                    break;
                }
            }
        }
    }

    /// One of each thing we send, as bytes: something for chance to spoil.
    fn samples() -> Vec<Vec<u8>> {
        let v4: SocketAddr = "10.0.0.1:6881".parse().unwrap();
        let v6: SocketAddr = "[2001:db8::42]:51413".parse().unwrap();
        let handshake = ExtendedHandshake {
            m: vec![(UT_METADATA.to_owned(), 1), (UT_PEX.to_owned(), 2)],
            client: Some("BitSpring Torrent".to_owned()),
            listen_port: Some(6881),
            your_ip: Some(v4.ip()),
            ipv6: Some("2001:db8::42".parse().unwrap()),
            request_queue: Some(500),
            metadata_size: Some(40_000),
            upload_only: true,
            encryption_preferred: Some(true),
            ..Default::default()
        };
        let pex = PexMessage { added: vec![(v4, PexFlags(3)), (v6, PexFlags(0x10))], dropped: vec![v4, v6] };
        let payloads = vec![
            handshake.encode(),
            pex.encode(),
            MetadataMessage::Request { piece: 2 }.encode(),
            MetadataMessage::Data { piece: 1, total_size: 40_000, data: &[0x61; 200] }.encode(),
            MetadataMessage::Reject { piece: 2 }.encode(),
            HolepunchMessage::Rendezvous(v4).encode(),
            HolepunchMessage::Error { addr: v6, code: 2 }.encode(),
            DontHave(7).encode(),
        ];
        let request = BlockRequest { piece: 1, begin: 16384, length: 16384 };
        let hashes = HashRequest { pieces_root: [0xab; 32], base_layer: 0, index: 0, length: 2, proof_layers: 3 };
        let mut stream = Vec::new();
        for message in [
            Message::KeepAlive,
            Message::Bitfield(&[0xff, 0xf0]),
            Message::Have(3),
            Message::Unchoke,
            Message::Request(request),
            Message::Piece { piece: 1, begin: 0, data: &[0x55; 300] },
            Message::Port(6881),
            Message::HaveAll,
            Message::AllowedFast(9),
            Message::RejectRequest(request),
            Message::HashRequest(hashes),
            Message::Hashes { request: hashes, hashes: &[0xcd; 160] },
            Message::Extended { id: 0, payload: &payloads[0] },
            Message::Extended { id: 2, payload: &payloads[1] },
            Message::Extended { id: 1, payload: &payloads[3] },
            Message::Unknown { id: 77, payload: &[1, 2, 3] },
        ] {
            message.encode(&mut stream);
        }
        let mut opening = Vec::new();
        Handshake { reserved: Reserved::ours(true, true), info_hash: [0x11; 20], peer_id: PeerId([0x2d; 20]) }
            .encode(&mut opening);
        let mut samples = payloads;
        samples.push(stream);
        samples.push(opening);
        samples
    }

    #[test]
    fn bytes_of_pure_chance_break_nothing() {
        let mut chance = Xorshift(0x9e37_79b9_7f4a_7c15);
        for len in 0..300 {
            for _ in 0..40 {
                read_as_everything(&chance.bytes(len));
            }
        }
    }

    #[test]
    fn messages_of_likely_lengths_and_unlikely_contents_break_nothing() {
        // Bytes of pure chance say a length of gigabytes and are refused at once. These
        // get further: a length that could be, an id that could be, and then anything.
        let mut chance = Xorshift(0x2545_f491_4f6c_dd1d);
        for _ in 0..20_000 {
            let mut stream = Vec::new();
            for _ in 0..1 + chance.below(4) {
                let said = chance.below(80) as u32;
                let sent = if chance.below(4) == 0 { chance.below(80) } else { said as usize };
                stream.extend_from_slice(&said.to_be_bytes());
                let mut body = chance.bytes(sent);
                if let Some(id) = body.first_mut()
                    && chance.below(8) != 0
                {
                    *id %= 26;
                }
                stream.extend_from_slice(&body);
            }
            read_as_messages(&Decoder::default(), &stream);
            read_as_messages(&Decoder::new(50), &stream);
        }
    }

    #[test]
    fn what_we_send_spoiled_by_chance_breaks_nothing() {
        let mut chance = Xorshift(0xdead_beef_cafe_f00d);
        let samples = samples();
        for sample in &samples {
            read_as_everything(sample);
        }
        for _ in 0..30_000 {
            let mut bytes = samples[chance.below(samples.len())].clone();
            for _ in 0..1 + chance.below(3) {
                let at = chance.below(bytes.len());
                match chance.below(4) {
                    0 => bytes[at] = chance.next() as u8,
                    1 => bytes[at] ^= 1 << chance.below(8),
                    2 => bytes.truncate(at),
                    _ => bytes.insert(at, chance.next() as u8),
                }
                if bytes.is_empty() {
                    break;
                }
            }
            read_as_everything(&bytes);
        }
    }

    #[test]
    fn a_connection_from_its_first_byte_to_its_last() {
        // What the one who owns the socket does: the handshake, then message after message
        // off the front of one buffer, in whatever pieces the network delivers them.
        let samples = samples();
        let (stream, opening) = (&samples[samples.len() - 2], &samples[samples.len() - 1]);
        let wire = [&opening[..], &stream[..]].concat();
        let decoder = Decoder::default();
        for step in [1, 3, 7, 64, 1000] {
            let (mut buffer, mut arrived, mut shaken, mut messages) = (Vec::new(), 0, false, 0);
            while arrived < wire.len() {
                let more = step.min(wire.len() - arrived);
                buffer.extend_from_slice(&wire[arrived..arrived + more]);
                arrived += more;
                if !shaken {
                    let Some(handshake) = Handshake::decode(&buffer).unwrap() else { continue };
                    assert!(handshake.reserved.v2());
                    buffer.drain(..HANDSHAKE_LEN);
                    shaken = true;
                }
                while let Some((_, used)) = decoder.decode(&buffer).unwrap() {
                    buffer.drain(..used);
                    messages += 1;
                }
            }
            assert!(buffer.is_empty());
            assert_eq!(messages, 16, "in steps of {step}");
        }
    }
}
