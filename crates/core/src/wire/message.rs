//! The messages of a connection after its handshake: four bytes of length, a byte saying
//! which message it is, and what that message carries.
//!
//! A decoded message borrows what it carries from the buffer it was read from. Blocks
//! arrive by the thousand every second on a fast connection; each is copied once, by
//! whoever asked for it, into the piece it belongs to, and never here.

use std::fmt;

use crate::ids::to_hex;

const CHOKE: u8 = 0;
const UNCHOKE: u8 = 1;
const INTERESTED: u8 = 2;
const NOT_INTERESTED: u8 = 3;
const HAVE: u8 = 4;
const BITFIELD: u8 = 5;
const REQUEST: u8 = 6;
const PIECE: u8 = 7;
const CANCEL: u8 = 8;
const PORT: u8 = 9;
const SUGGEST_PIECE: u8 = 0x0d;
const HAVE_ALL: u8 = 0x0e;
const HAVE_NONE: u8 = 0x0f;
const REJECT_REQUEST: u8 = 0x10;
const ALLOWED_FAST: u8 = 0x11;
const EXTENDED: u8 = 20;
const HASH_REQUEST: u8 = 21;
const HASHES: u8 = 22;
const HASH_REJECT: u8 = 23;

/// The bytes of a `piece` message that come before its block: length, id, piece, begin.
pub const PIECE_HEADER_LEN: usize = 13;

/// The bytes of a hash request: the root, and four numbers.
const HASH_REQUEST_LEN: u32 = 48;

/// Some bytes of a piece: what is asked for, taken back, or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockRequest {
    pub piece: u32,
    /// The byte of the piece they start at.
    pub begin: u32,
    pub length: u32,
}

impl BlockRequest {
    fn read(payload: &[u8]) -> Option<BlockRequest> {
        let ([piece, begin, length], []) = payload.as_chunks::<4>() else { return None };
        Some(BlockRequest {
            piece: u32::from_be_bytes(*piece),
            begin: u32::from_be_bytes(*begin),
            length: u32::from_be_bytes(*length),
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.piece.to_be_bytes());
        out.extend_from_slice(&self.begin.to_be_bytes());
        out.extend_from_slice(&self.length.to_be_bytes());
    }
}

/// Which hashes of a v2 file's tree are asked for (BEP 52). The tree has the hashes of the
/// file's blocks at the bottom and the file's root at the top; a peer gives a run of one
/// layer, and with it the hashes that prove the run belongs under the root.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct HashRequest {
    /// The root of the file's tree, which is how the file is named.
    pub pieces_root: [u8; 32],
    /// The layer the hashes are of, counted from the bottom: zero is the blocks' own.
    pub base_layer: u32,
    /// The first hash wanted, counted along that layer.
    pub index: u32,
    /// How many hashes of that layer.
    pub length: u32,
    /// How many layers above them to prove the run with.
    pub proof_layers: u32,
}

impl HashRequest {
    /// The request `payload` begins with, and what follows it.
    fn read(payload: &[u8]) -> Option<(HashRequest, &[u8])> {
        let (pieces_root, rest) = payload.split_first_chunk::<32>()?;
        let (numbers, rest) = rest.split_first_chunk::<16>()?;
        let ([base_layer, index, length, proof_layers], []) = numbers.as_chunks::<4>() else { return None };
        let request = HashRequest {
            pieces_root: *pieces_root,
            base_layer: u32::from_be_bytes(*base_layer),
            index: u32::from_be_bytes(*index),
            length: u32::from_be_bytes(*length),
            proof_layers: u32::from_be_bytes(*proof_layers),
        };
        Some((request, rest))
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.pieces_root);
        out.extend_from_slice(&self.base_layer.to_be_bytes());
        out.extend_from_slice(&self.index.to_be_bytes());
        out.extend_from_slice(&self.length.to_be_bytes());
        out.extend_from_slice(&self.proof_layers.to_be_bytes());
    }
}

impl fmt::Debug for HashRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HashRequest")
            .field("pieces_root", &format_args!("{}", to_hex(&self.pieces_root)))
            .field("base_layer", &self.base_layer)
            .field("index", &self.index)
            .field("length", &self.length)
            .field("proof_layers", &self.proof_layers)
            .finish()
    }
}

/// What a peer says. Whatever a message carries is borrowed from the bytes it was read
/// from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Message<'a> {
    /// Nothing, said so the connection is not taken for dead.
    KeepAlive,
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    /// The peer has this piece now.
    Have(u32),
    /// The pieces the peer has, a bit each, as [`crate::Bitfield::from_wire`] reads them.
    Bitfield(&'a [u8]),
    Request(BlockRequest),
    /// A block: bytes of `piece` from `begin` on.
    Piece {
        piece: u32,
        begin: u32,
        data: &'a [u8],
    },
    Cancel(BlockRequest),
    /// The UDP port the peer's DHT node listens on (BEP 5).
    Port(u16),
    /// A piece the peer would like us to ask it for, having it ready (BEP 6).
    SuggestPiece(u32),
    /// The peer has every piece (BEP 6).
    HaveAll,
    /// The peer has no piece (BEP 6).
    HaveNone,
    /// A request of ours the peer will not answer (BEP 6).
    RejectRequest(BlockRequest),
    /// A piece the peer will give us even while it chokes us (BEP 6).
    AllowedFast(u32),
    /// An extension message (BEP 10). `id` zero is the extended handshake; any other is
    /// whatever number the one receiving it gave an extension in its own handshake.
    Extended {
        id: u8,
        payload: &'a [u8],
    },
    /// Hashes of a v2 file's tree, asked for (BEP 52).
    HashRequest(HashRequest),
    /// Hashes of a v2 file's tree: thirty-two bytes each, those asked for first and after
    /// them the ones that prove them, from the lowest layer up (BEP 52).
    Hashes {
        request: HashRequest,
        hashes: &'a [u8],
    },
    /// A request for hashes the peer will not answer (BEP 52).
    HashReject(HashRequest),
    /// A message that came into being after this was written. Passed over, not an error:
    /// that is how the protocol has grown without breaking what was there.
    Unknown {
        id: u8,
        payload: &'a [u8],
    },
}

/// Bytes that are not a message, or not one we will take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("a message of {length} bytes, where the most taken is {limit}")]
    TooLarge { length: u32, limit: u32 },
    #[error("a `{message}` message carrying {payload} bytes, which is not what one carries")]
    WrongLength { message: &'static str, payload: u32 },
}

/// What a message with this id is called.
fn name_of(id: u8) -> &'static str {
    match id {
        CHOKE => "choke",
        UNCHOKE => "unchoke",
        INTERESTED => "interested",
        NOT_INTERESTED => "not interested",
        HAVE => "have",
        BITFIELD => "bitfield",
        REQUEST => "request",
        PIECE => "piece",
        CANCEL => "cancel",
        PORT => "port",
        SUGGEST_PIECE => "suggest piece",
        HAVE_ALL => "have all",
        HAVE_NONE => "have none",
        REJECT_REQUEST => "reject request",
        ALLOWED_FAST => "allowed fast",
        EXTENDED => "extended",
        HASH_REQUEST => "hash request",
        HASHES => "hashes",
        HASH_REJECT => "hash reject",
        _ => "unknown",
    }
}

/// Whether a message with this id can carry `payload` bytes after its id. Known from the
/// first five bytes of a message, before the rest of it has come.
fn fits(id: u8, payload: u32) -> bool {
    match id {
        CHOKE | UNCHOKE | INTERESTED | NOT_INTERESTED | HAVE_ALL | HAVE_NONE => payload == 0,
        HAVE | SUGGEST_PIECE | ALLOWED_FAST => payload == 4,
        REQUEST | CANCEL | REJECT_REQUEST => payload == 12,
        // A piece, where it begins, and at least a byte of it.
        PIECE => payload > 8,
        PORT => payload == 2,
        // The extension's own id, at least.
        EXTENDED => payload >= 1,
        HASH_REQUEST | HASH_REJECT => payload == HASH_REQUEST_LEN,
        // What was asked for, and at least one hash.
        HASHES => payload > HASH_REQUEST_LEN && (payload - HASH_REQUEST_LEN).is_multiple_of(32),
        // A bitfield is as long as the torrent has pieces, which is not known here, and a
        // message we do not know is as long as it likes.
        _ => true,
    }
}

impl<'a> Message<'a> {
    /// The message with this id that `payload` is, if it is of a length such a message has.
    fn parse(id: u8, payload: &'a [u8]) -> Option<Message<'a>> {
        let number = |bytes: &[u8]| <[u8; 4]>::try_from(bytes).ok().map(u32::from_be_bytes);
        let alone = |message: Message<'a>| payload.is_empty().then_some(message);
        match id {
            CHOKE => alone(Message::Choke),
            UNCHOKE => alone(Message::Unchoke),
            INTERESTED => alone(Message::Interested),
            NOT_INTERESTED => alone(Message::NotInterested),
            HAVE => number(payload).map(Message::Have),
            BITFIELD => Some(Message::Bitfield(payload)),
            REQUEST => BlockRequest::read(payload).map(Message::Request),
            PIECE => {
                let (piece, rest) = payload.split_first_chunk::<4>()?;
                let (begin, data) = rest.split_first_chunk::<4>()?;
                let (piece, begin) = (u32::from_be_bytes(*piece), u32::from_be_bytes(*begin));
                (!data.is_empty()).then_some(Message::Piece { piece, begin, data })
            }
            CANCEL => BlockRequest::read(payload).map(Message::Cancel),
            PORT => <[u8; 2]>::try_from(payload).ok().map(|port| Message::Port(u16::from_be_bytes(port))),
            SUGGEST_PIECE => number(payload).map(Message::SuggestPiece),
            HAVE_ALL => alone(Message::HaveAll),
            HAVE_NONE => alone(Message::HaveNone),
            REJECT_REQUEST => BlockRequest::read(payload).map(Message::RejectRequest),
            ALLOWED_FAST => number(payload).map(Message::AllowedFast),
            EXTENDED => payload.split_first().map(|(id, payload)| Message::Extended { id: *id, payload }),
            HASH_REQUEST => match HashRequest::read(payload)? {
                (request, []) => Some(Message::HashRequest(request)),
                _ => None,
            },
            HASHES => {
                let (request, hashes) = HashRequest::read(payload)?;
                (!hashes.is_empty() && hashes.len().is_multiple_of(32)).then_some(Message::Hashes { request, hashes })
            }
            HASH_REJECT => match HashRequest::read(payload)? {
                (request, []) => Some(Message::HashReject(request)),
                _ => None,
            },
            _ => Some(Message::Unknown { id, payload }),
        }
    }

    /// The byte that says which message this is. A keep-alive has none.
    fn id(&self) -> Option<u8> {
        Some(match self {
            Message::KeepAlive => return None,
            Message::Choke => CHOKE,
            Message::Unchoke => UNCHOKE,
            Message::Interested => INTERESTED,
            Message::NotInterested => NOT_INTERESTED,
            Message::Have(_) => HAVE,
            Message::Bitfield(_) => BITFIELD,
            Message::Request(_) => REQUEST,
            Message::Piece { .. } => PIECE,
            Message::Cancel(_) => CANCEL,
            Message::Port(_) => PORT,
            Message::SuggestPiece(_) => SUGGEST_PIECE,
            Message::HaveAll => HAVE_ALL,
            Message::HaveNone => HAVE_NONE,
            Message::RejectRequest(_) => REJECT_REQUEST,
            Message::AllowedFast(_) => ALLOWED_FAST,
            Message::Extended { .. } => EXTENDED,
            Message::HashRequest(_) => HASH_REQUEST,
            Message::Hashes { .. } => HASHES,
            Message::HashReject(_) => HASH_REJECT,
            Message::Unknown { id, .. } => *id,
        })
    }

    /// The bytes after the id.
    fn payload_len(&self) -> usize {
        match self {
            Message::KeepAlive
            | Message::Choke
            | Message::Unchoke
            | Message::Interested
            | Message::NotInterested
            | Message::HaveAll
            | Message::HaveNone => 0,
            Message::Have(_) | Message::SuggestPiece(_) | Message::AllowedFast(_) => 4,
            Message::Request(_) | Message::Cancel(_) | Message::RejectRequest(_) => 12,
            Message::Bitfield(bits) => bits.len(),
            Message::Piece { data, .. } => 8 + data.len(),
            Message::Port(_) => 2,
            Message::Extended { payload, .. } => 1 + payload.len(),
            Message::HashRequest(_) | Message::HashReject(_) => HASH_REQUEST_LEN as usize,
            Message::Hashes { hashes, .. } => HASH_REQUEST_LEN as usize + hashes.len(),
            Message::Unknown { payload, .. } => payload.len(),
        }
    }

    /// What the message is called, for a log or an error.
    pub fn name(&self) -> &'static str {
        match self {
            Message::KeepAlive => "keep-alive",
            Message::Unknown { .. } => "unknown",
            known => known.id().map_or("unknown", name_of),
        }
    }

    /// The bytes [`Message::encode`] appends.
    pub fn encoded_len(&self) -> usize {
        match self.id() {
            None => 4,
            Some(_) => 5 + self.payload_len(),
        }
    }

    /// Appends the message as it goes over the connection, its length first. A block is
    /// copied by this; to send one without copying it there is [`encode_piece_header`].
    pub fn encode(&self, out: &mut Vec<u8>) {
        let Some(id) = self.id() else {
            out.extend_from_slice(&[0; 4]);
            return;
        };
        let payload = self.payload_len();
        out.reserve(5 + payload);
        out.extend_from_slice(&length_prefix(1 + payload));
        out.push(id);
        match self {
            Message::KeepAlive
            | Message::Choke
            | Message::Unchoke
            | Message::Interested
            | Message::NotInterested
            | Message::HaveAll
            | Message::HaveNone => {}
            Message::Have(piece) | Message::SuggestPiece(piece) | Message::AllowedFast(piece) => {
                out.extend_from_slice(&piece.to_be_bytes());
            }
            Message::Request(request) | Message::Cancel(request) | Message::RejectRequest(request) => {
                request.write(out)
            }
            Message::Bitfield(bytes) | Message::Unknown { payload: bytes, .. } => out.extend_from_slice(bytes),
            Message::Piece { piece, begin, data } => {
                out.extend_from_slice(&piece.to_be_bytes());
                out.extend_from_slice(&begin.to_be_bytes());
                out.extend_from_slice(data);
            }
            Message::Port(port) => out.extend_from_slice(&port.to_be_bytes()),
            Message::Extended { id, payload } => {
                out.push(*id);
                out.extend_from_slice(payload);
            }
            Message::HashRequest(request) | Message::HashReject(request) => request.write(out),
            Message::Hashes { request, hashes } => {
                request.write(out);
                out.extend_from_slice(hashes);
            }
        }
    }
}

/// A length as the four bytes a message begins with. Nothing we send is four gibibytes
/// long; a length that were would be written as the largest there is, which no peer takes.
fn length_prefix(length: usize) -> [u8; 4] {
    u32::try_from(length).unwrap_or(u32::MAX).to_be_bytes()
}

/// Appends what comes before the block in a `piece` message, [`PIECE_HEADER_LEN`] bytes:
/// whoever sends can then write these and the block where it lies in one go, with no copy
/// of the block made.
pub fn encode_piece_header(piece: u32, begin: u32, data_len: u32, out: &mut Vec<u8>) {
    out.reserve(PIECE_HEADER_LEN);
    out.extend_from_slice(&data_len.saturating_add(9).to_be_bytes());
    out.push(PIECE);
    out.extend_from_slice(&piece.to_be_bytes());
    out.extend_from_slice(&begin.to_be_bytes());
}

/// Shows what a message carries by its length, not byte by byte: a block in a log is
/// sixteen thousand numbers nobody reads.
impl fmt::Debug for Message<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Message::KeepAlive => f.write_str("KeepAlive"),
            Message::Choke => f.write_str("Choke"),
            Message::Unchoke => f.write_str("Unchoke"),
            Message::Interested => f.write_str("Interested"),
            Message::NotInterested => f.write_str("NotInterested"),
            Message::Have(piece) => write!(f, "Have({piece})"),
            Message::Bitfield(bits) => write!(f, "Bitfield({} bytes)", bits.len()),
            Message::Request(request) => write!(f, "Request({request:?})"),
            Message::Piece { piece, begin, data } => {
                write!(f, "Piece {{ piece: {piece}, begin: {begin}, data: {} bytes }}", data.len())
            }
            Message::Cancel(request) => write!(f, "Cancel({request:?})"),
            Message::Port(port) => write!(f, "Port({port})"),
            Message::SuggestPiece(piece) => write!(f, "SuggestPiece({piece})"),
            Message::HaveAll => f.write_str("HaveAll"),
            Message::HaveNone => f.write_str("HaveNone"),
            Message::RejectRequest(request) => write!(f, "RejectRequest({request:?})"),
            Message::AllowedFast(piece) => write!(f, "AllowedFast({piece})"),
            Message::Extended { id, payload } => write!(f, "Extended {{ id: {id}, payload: {} bytes }}", payload.len()),
            Message::HashRequest(request) => write!(f, "HashRequest({request:?})"),
            Message::Hashes { request, hashes } => {
                write!(f, "Hashes {{ request: {request:?}, hashes: {} }}", hashes.len() / 32)
            }
            Message::HashReject(request) => write!(f, "HashReject({request:?})"),
            Message::Unknown { id, payload } => write!(f, "Unknown {{ id: {id}, payload: {} bytes }}", payload.len()),
        }
    }
}

/// Finds the messages in what has been received. It keeps nothing between calls: the bytes
/// stay in the caller's buffer until a whole message is there, and the message borrows
/// from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decoder {
    max_message: u32,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder::new(Decoder::DEFAULT_MAX_MESSAGE)
    }
}

impl Decoder {
    /// The most a message may be when nothing is known of the torrent yet: a mebibyte,
    /// which is the bitfield of a torrent of eight million pieces and far more than any
    /// other message is.
    pub const DEFAULT_MAX_MESSAGE: u32 = 1 << 20;

    /// What every message but a bitfield fits in with room to spare: a block of 16 KiB and
    /// where it goes, a piece of a torrent's description with the dictionary before it,
    /// five hundred hashes and their proof, a first peer exchange of some hundreds of peers.
    pub const SMALL_MESSAGES: u32 = 64 * 1024;

    /// A decoder that takes no message longer than `max_message`, counted as the length
    /// that precedes a message counts it: the id and all that follows.
    pub fn new(max_message: u32) -> Decoder {
        Decoder { max_message }
    }

    /// A decoder for a torrent of this many pieces: its bitfield fits, and nothing much
    /// larger than the largest message such a torrent has a use for.
    pub fn for_pieces(pieces: u32) -> Decoder {
        Decoder::new((pieces.div_ceil(8) + 1).max(Decoder::SMALL_MESSAGES))
    }

    pub fn max_message(&self) -> u32 {
        self.max_message
    }

    /// The length a message says it has, and its id if that has come, refused if no
    /// message we take is like that. `None` until the four bytes of length are there.
    fn header(&self, buf: &[u8]) -> Result<Option<(u32, Option<u8>)>, DecodeError> {
        let Some((length, rest)) = buf.split_first_chunk::<4>() else { return Ok(None) };
        let length = u32::from_be_bytes(*length);
        if length > self.max_message {
            return Err(DecodeError::TooLarge { length, limit: self.max_message });
        }
        if length == 0 {
            return Ok(Some((0, None)));
        }
        let id = rest.first().copied();
        if let Some(id) = id
            && !fits(id, length - 1)
        {
            return Err(DecodeError::WrongLength { message: name_of(id), payload: length - 1 });
        }
        Ok(Some((length, id)))
    }

    /// The message `buf` begins with, and how many bytes of `buf` it is. `None` is "not
    /// all here yet".
    ///
    /// A length over the limit is refused when its four bytes arrive, and a length a
    /// message of its kind cannot have when the fifth does: a peer that sends rubbish, or
    /// an encrypted stream taken for a plain one, is found out at once and not after a
    /// mebibyte of it has been waited for. Whether a piece or a block is one the torrent
    /// has is not looked at; that is for whoever knows the torrent.
    pub fn decode<'a>(&self, buf: &'a [u8]) -> Result<Option<(Message<'a>, usize)>, DecodeError> {
        let (length, id) = match self.header(buf)? {
            None | Some((1.., None)) => return Ok(None),
            Some((0, _)) => return Ok(Some((Message::KeepAlive, 4))),
            Some((length, Some(id))) => (length, id),
        };
        let end = 4usize.saturating_add(length as usize);
        let Some(payload) = buf.get(5..end) else { return Ok(None) };
        match Message::parse(id, payload) {
            Some(message) => Ok(Some((message, end))),
            None => Err(DecodeError::WrongLength { message: name_of(id), payload: length - 1 }),
        }
    }

    /// How many bytes the message `buf` begins with takes in all, its four bytes of length
    /// included, so that whoever reads the socket knows how much to read for. `None` until
    /// those four bytes are there. Refuses what [`Decoder::decode`] would refuse, as early.
    pub fn needed(&self, buf: &[u8]) -> Result<Option<usize>, DecodeError> {
        Ok(self.header(buf)?.map(|(length, _)| 4usize.saturating_add(length as usize)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST_1: BlockRequest = BlockRequest { piece: 1, begin: 16384, length: 16384 };

    fn hash_request() -> HashRequest {
        let mut pieces_root = [0; 32];
        for (i, byte) in pieces_root.iter_mut().enumerate() {
            *byte = 0xa0 + i as u8;
        }
        HashRequest { pieces_root, base_layer: 0, index: 512, length: 512, proof_layers: 9 }
    }

    /// One of every message there is.
    fn one_of_each<'a>(block: &'a [u8], hashes: &'a [u8]) -> Vec<Message<'a>> {
        vec![
            Message::KeepAlive,
            Message::Choke,
            Message::Unchoke,
            Message::Interested,
            Message::NotInterested,
            Message::Have(5),
            Message::Bitfield(&[0xff, 0x80]),
            Message::Bitfield(&[]),
            Message::Request(REQUEST_1),
            Message::Piece { piece: 7, begin: 32768, data: block },
            Message::Piece { piece: 0, begin: 0, data: &[9] },
            Message::Cancel(REQUEST_1),
            Message::Port(6881),
            Message::SuggestPiece(u32::MAX),
            Message::HaveAll,
            Message::HaveNone,
            Message::RejectRequest(REQUEST_1),
            Message::AllowedFast(3),
            Message::Extended { id: 0, payload: b"d1:md6:ut_pexi1eee" },
            Message::Extended { id: 3, payload: &[] },
            Message::HashRequest(hash_request()),
            Message::Hashes { request: hash_request(), hashes },
            Message::HashReject(hash_request()),
            Message::Unknown { id: 99, payload: &[1, 2, 3] },
            Message::Unknown { id: 24, payload: &[] },
        ]
    }

    fn encoded(message: &Message<'_>) -> Vec<u8> {
        let mut out = Vec::new();
        message.encode(&mut out);
        out
    }

    /// A message of `id` said to carry `payload` bytes, which are all there and all zero.
    fn raw(id: u8, payload: u32) -> Vec<u8> {
        let mut bytes = (payload + 1).to_be_bytes().to_vec();
        bytes.push(id);
        bytes.resize(5 + payload as usize, 0);
        bytes
    }

    #[test]
    fn every_message_there_and_back() {
        let block = vec![0x5a; 16384];
        let hashes = vec![0x11; 32 * 3];
        let decoder = Decoder::default();
        for message in one_of_each(&block, &hashes) {
            let bytes = encoded(&message);
            assert_eq!(bytes.len(), message.encoded_len(), "{message:?}");
            assert_eq!(decoder.needed(&bytes), Ok(Some(bytes.len())), "{message:?}");
            assert_eq!(decoder.decode(&bytes), Ok(Some((message, bytes.len()))), "{message:?}");
        }
    }

    #[test]
    fn appending_to_what_is_already_written() {
        let mut out = vec![0xee];
        Message::Unchoke.encode(&mut out);
        Message::Have(1).encode(&mut out);
        assert_eq!(out, [0xee, 0, 0, 0, 1, 1, 0, 0, 0, 5, 4, 0, 0, 0, 1]);
    }

    #[test]
    fn the_bytes_of_a_keep_alive() {
        assert_eq!(encoded(&Message::KeepAlive), [0, 0, 0, 0]);
        assert_eq!(Decoder::default().decode(&[0, 0, 0, 0]), Ok(Some((Message::KeepAlive, 4))));
    }

    #[test]
    fn the_bytes_of_the_messages_that_carry_nothing() {
        assert_eq!(encoded(&Message::Choke), [0, 0, 0, 1, 0]);
        assert_eq!(encoded(&Message::Unchoke), [0, 0, 0, 1, 1]);
        assert_eq!(encoded(&Message::Interested), [0, 0, 0, 1, 2]);
        assert_eq!(encoded(&Message::NotInterested), [0, 0, 0, 1, 3]);
        assert_eq!(encoded(&Message::HaveAll), [0, 0, 0, 1, 0x0e]);
        assert_eq!(encoded(&Message::HaveNone), [0, 0, 0, 1, 0x0f]);
    }

    #[test]
    fn the_bytes_of_a_have() {
        assert_eq!(encoded(&Message::Have(5)), [0, 0, 0, 5, 4, 0, 0, 0, 5]);
        assert_eq!(encoded(&Message::SuggestPiece(5)), [0, 0, 0, 5, 0x0d, 0, 0, 0, 5]);
        assert_eq!(encoded(&Message::AllowedFast(5)), [0, 0, 0, 5, 0x11, 0, 0, 0, 5]);
    }

    #[test]
    fn the_bytes_of_a_request() {
        let bytes = [0, 0, 0, 13, 6, 0, 0, 0, 1, 0, 0, 0x40, 0, 0, 0, 0x40, 0];
        assert_eq!(encoded(&Message::Request(REQUEST_1)), bytes);
        assert_eq!(Decoder::default().decode(&bytes), Ok(Some((Message::Request(REQUEST_1), 17))));
        assert_eq!(encoded(&Message::Cancel(REQUEST_1))[..5], [0, 0, 0, 13, 8]);
        assert_eq!(encoded(&Message::RejectRequest(REQUEST_1))[..5], [0, 0, 0, 13, 0x10]);
    }

    #[test]
    fn the_bytes_of_a_piece_a_bitfield_and_a_port() {
        let piece = Message::Piece { piece: 2, begin: 0x4000, data: b"abc" };
        assert_eq!(encoded(&piece), [0, 0, 0, 12, 7, 0, 0, 0, 2, 0, 0, 0x40, 0, b'a', b'b', b'c']);
        assert_eq!(encoded(&Message::Bitfield(&[0xf0, 0x01])), [0, 0, 0, 3, 5, 0xf0, 0x01]);
        assert_eq!(encoded(&Message::Port(6881)), [0, 0, 0, 3, 9, 0x1a, 0xe1]);
    }

    #[test]
    fn the_bytes_of_an_extended_message() {
        let message = Message::Extended { id: 2, payload: b"xyz" };
        assert_eq!(encoded(&message), [0, 0, 0, 5, 20, 2, b'x', b'y', b'z']);
    }

    #[test]
    fn the_bytes_of_the_hash_messages() {
        let request = hash_request();
        let bytes = encoded(&Message::HashRequest(request));
        assert_eq!(bytes.len(), 4 + 1 + 32 + 16);
        assert_eq!(bytes[..5], [0, 0, 0, 49, 21]);
        assert_eq!(bytes[5..37], request.pieces_root);
        assert_eq!(bytes[37..], [0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 0, 9]);
        assert_eq!(encoded(&Message::HashReject(request))[..5], [0, 0, 0, 49, 23]);
        let hashes = [0x77; 64];
        let bytes = encoded(&Message::Hashes { request, hashes: &hashes });
        assert_eq!(bytes[..5], [0, 0, 0, 49 + 64, 22]);
        assert_eq!(bytes[37..53], [0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 0, 9]);
        assert_eq!(bytes[53..], hashes);
    }

    #[test]
    fn a_piece_header_and_then_the_block_is_a_piece_message() {
        let block = [0xc3; 1000];
        let mut split = Vec::new();
        encode_piece_header(4, 16384, block.len() as u32, &mut split);
        assert_eq!(split.len(), PIECE_HEADER_LEN);
        split.extend_from_slice(&block);
        assert_eq!(split, encoded(&Message::Piece { piece: 4, begin: 16384, data: &block }));
    }

    #[test]
    fn one_message_and_half_of_the_next() {
        let decoder = Decoder::default();
        let mut buf = encoded(&Message::Have(9));
        let second = encoded(&Message::Piece { piece: 1, begin: 0, data: &[7; 100] });
        buf.extend_from_slice(&second[..50]);

        let (message, used) = decoder.decode(&buf).unwrap().unwrap();
        assert_eq!((message, used), (Message::Have(9), 9));
        let rest = &buf[used..];
        assert_eq!(decoder.decode(rest), Ok(None));
        assert_eq!(decoder.needed(rest), Ok(Some(second.len())));

        // The other half comes.
        buf.extend_from_slice(&second[50..]);
        let (message, used) = decoder.decode(&buf[9..]).unwrap().unwrap();
        assert_eq!(message, Message::Piece { piece: 1, begin: 0, data: &[7; 100] });
        assert_eq!(used, second.len());
        assert_eq!(decoder.decode(&buf[9 + used..]), Ok(None));
    }

    #[test]
    fn how_much_to_read_for() {
        let decoder = Decoder::default();
        assert_eq!(decoder.needed(&[]), Ok(None));
        assert_eq!(decoder.needed(&[0, 0, 0]), Ok(None));
        assert_eq!(decoder.needed(&[0, 0, 0, 0]), Ok(Some(4)));
        assert_eq!(decoder.needed(&[0, 0, 0, 1]), Ok(Some(5)));
        assert_eq!(decoder.needed(&[0, 0, 0x40, 9]), Ok(Some(4 + 16384 + 9)));
        assert_eq!(decoder.needed(&[0, 0, 0x40, 9, 7]), Ok(Some(4 + 16384 + 9)));
        assert_eq!(decoder.needed(&[0, 0, 0, 5, 4, 0, 0, 0, 5, 0xff, 0xff]), Ok(Some(9)));
    }

    #[test]
    fn a_message_is_not_decoded_until_all_of_it_is_there() {
        let block = [1; 300];
        let hashes = [2; 64];
        let decoder = Decoder::default();
        for message in one_of_each(&block, &hashes) {
            let bytes = encoded(&message);
            for len in 0..bytes.len() {
                assert_eq!(decoder.decode(&bytes[..len]), Ok(None), "{len} bytes of {message:?}");
            }
        }
    }

    #[test]
    fn a_length_no_such_message_has_is_an_error() {
        let wrong: &[(u8, &str, &[u32])] = &[
            (0, "choke", &[1, 4]),
            (1, "unchoke", &[1]),
            (2, "interested", &[1]),
            (3, "not interested", &[2]),
            (4, "have", &[0, 3, 5]),
            (6, "request", &[0, 11, 13]),
            (7, "piece", &[0, 4, 7]),
            (8, "cancel", &[8, 11, 13, 16]),
            (9, "port", &[0, 1, 3, 4]),
            (0x0d, "suggest piece", &[0, 3, 5]),
            (0x0e, "have all", &[1]),
            (0x0f, "have none", &[1]),
            (0x10, "reject request", &[0, 11, 13]),
            (0x11, "allowed fast", &[0, 3, 5]),
            (20, "extended", &[0]),
            (21, "hash request", &[0, 32, 47, 49, 80]),
            (22, "hashes", &[0, 47, 49, 79, 81]),
            (23, "hash reject", &[0, 47, 49]),
        ];
        let decoder = Decoder::default();
        for &(id, message, lengths) in wrong {
            for &payload in lengths {
                let error = DecodeError::WrongLength { message, payload };
                assert_eq!(decoder.decode(&raw(id, payload)), Err(error), "{message} carrying {payload}");
                assert_eq!(decoder.needed(&raw(id, payload)), Err(error), "{message} carrying {payload}");
            }
        }
        let text = DecodeError::WrongLength { message: "have", payload: 5 }.to_string();
        assert_eq!(text, "a `have` message carrying 5 bytes, which is not what one carries");
    }

    #[test]
    fn a_piece_of_no_bytes_is_an_error() {
        let error = DecodeError::WrongLength { message: "piece", payload: 8 };
        assert_eq!(Decoder::default().decode(&raw(7, 8)), Err(error));
        assert!(Decoder::default().decode(&raw(7, 9)).unwrap().is_some());
    }

    #[test]
    fn hashes_with_no_hash_or_part_of_one_are_an_error() {
        let error = |payload| Err(DecodeError::WrongLength { message: "hashes", payload });
        assert_eq!(Decoder::default().decode(&raw(22, 48)), error(48));
        assert_eq!(Decoder::default().decode(&raw(22, 48 + 31)), error(48 + 31));
        assert_eq!(Decoder::default().decode(&raw(22, 48 + 33)), error(48 + 33));
        assert!(Decoder::default().decode(&raw(22, 48 + 32)).unwrap().is_some());
    }

    #[test]
    fn a_wrong_length_is_an_error_before_the_message_has_come() {
        let decoder = Decoder::default();
        // A `have` said to carry a hundred thousand bytes, of which none are here.
        let bytes = [0, 1, 0x86, 0xa1, 4];
        let error = DecodeError::WrongLength { message: "have", payload: 100_000 };
        assert_eq!(decoder.decode(&bytes), Err(error));
        assert_eq!(decoder.needed(&bytes), Err(error));
        // Until its id is here there is nothing to say against it.
        assert_eq!(decoder.decode(&bytes[..4]), Ok(None));
        assert_eq!(decoder.needed(&bytes[..4]), Ok(Some(100_005)));
    }

    #[test]
    fn a_length_over_the_limit_is_an_error_before_the_message_has_come() {
        let decoder = Decoder::new(1000);
        assert_eq!(decoder.max_message(), 1000);
        assert_eq!(decoder.decode(&[0, 0, 3, 0xe8]), Ok(None));
        assert_eq!(decoder.needed(&[0, 0, 3, 0xe8]), Ok(Some(1004)));
        let error = DecodeError::TooLarge { length: 1001, limit: 1000 };
        assert_eq!(decoder.decode(&[0, 0, 3, 0xe9]), Err(error));
        assert_eq!(decoder.needed(&[0, 0, 3, 0xe9]), Err(error));
        assert_eq!(error.to_string(), "a message of 1001 bytes, where the most taken is 1000");
        // What an encrypted stream or a web page looks like, read as a length.
        let error = DecodeError::TooLarge { length: 0x4854_5450, limit: Decoder::DEFAULT_MAX_MESSAGE };
        assert_eq!(Decoder::default().decode(b"HTTP/1.1 400 Bad Request"), Err(error));
        // The limit is over all messages, the ones not known too.
        assert!(matches!(decoder.decode(&raw(200, 1000)), Err(DecodeError::TooLarge { .. })));
        assert!(decoder.decode(&raw(200, 999)).unwrap().is_some());
    }

    #[test]
    fn a_message_we_do_not_know_is_passed_on_as_unknown() {
        let decoder = Decoder::default();
        let bytes = [0, 0, 0, 4, 99, 1, 2, 3, 0xff];
        let (message, used) = decoder.decode(&bytes).unwrap().unwrap();
        assert_eq!(message, Message::Unknown { id: 99, payload: &[1, 2, 3] });
        assert_eq!(used, 8);
        for id in (10..=12).chain(18..=19).chain(24..=255) {
            let bytes = raw(id, 6);
            let expected = Message::Unknown { id, payload: &[0; 6] };
            assert_eq!(decoder.decode(&bytes), Ok(Some((expected, 11))));
        }
    }

    #[test]
    fn the_limits_of_a_decoder() {
        assert_eq!(Decoder::default().max_message(), 1 << 20);
        // A small torrent has no use for a message of a mebibyte.
        assert_eq!(Decoder::for_pieces(1000).max_message(), Decoder::SMALL_MESSAGES);
        assert_eq!(Decoder::for_pieces(0).max_message(), Decoder::SMALL_MESSAGES);
        // A huge one has a bitfield that long, and its id.
        assert_eq!(Decoder::for_pieces(4_000_001).max_message(), 500_001 + 1);
        assert_eq!(Decoder::for_pieces(u32::MAX).max_message(), (1 << 29) + 1);
        let pieces = 4_000_001;
        let bitfield = vec![0; 500_001];
        let bytes = encoded(&Message::Bitfield(&bitfield));
        assert!(Decoder::for_pieces(pieces).decode(&bytes).unwrap().is_some());
        // A block and everything else we ask for fits the smallest limit.
        let block = [0; 16384];
        let piece = encoded(&Message::Piece { piece: 0, begin: 0, data: &block });
        assert!(Decoder::new(Decoder::SMALL_MESSAGES).decode(&piece).unwrap().is_some());
    }

    #[test]
    fn what_is_known_from_five_bytes_is_what_the_whole_message_shows() {
        // The early check and the reading of the message must agree on every id and length.
        for id in 0..=255u8 {
            for payload in 0..150u32 {
                let bytes = raw(id, payload);
                let whole = Message::parse(id, &bytes[5..]).is_some();
                assert_eq!(fits(id, payload), whole, "id {id} carrying {payload}");
            }
        }
    }

    #[test]
    fn a_message_is_shown_by_what_it_is_and_how_much_it_carries() {
        let block = [0; 16384];
        let piece = Message::Piece { piece: 3, begin: 0, data: &block };
        assert_eq!(format!("{piece:?}"), "Piece { piece: 3, begin: 0, data: 16384 bytes }");
        assert_eq!(format!("{:?}", Message::Have(3)), "Have(3)");
        assert_eq!(format!("{:?}", Message::Bitfield(&[0; 10])), "Bitfield(10 bytes)");
        assert_eq!(piece.name(), "piece");
        assert_eq!(Message::KeepAlive.name(), "keep-alive");
        assert_eq!(Message::RejectRequest(REQUEST_1).name(), "reject request");
        assert_eq!(Message::Unknown { id: 4, payload: &[] }.name(), "unknown");
    }
}
