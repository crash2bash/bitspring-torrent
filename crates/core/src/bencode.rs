//! Bencode: the encoding of `.torrent` files, of tracker answers, of the DHT's messages and
//! of the extension messages peers send each other.
//!
//! A decoded value borrows from the bytes it was read from, and every value remembers the
//! bytes it was written as ([`Node::raw`]). A torrent's identity is the hash of its `info`
//! dictionary exactly as somebody once wrote it, with whatever order of keys and whatever
//! spelling of numbers they chose: decoding it and encoding it again gives the hash of
//! another torrent. So what is in the wild is read tolerantly (keys out of order, a number
//! written as `i03e`) and only reported, in [`Document::canonical`].

use std::{collections::BTreeMap, fmt};

/// How much a decoder will do before it gives up. What is decoded comes from strangers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Lists and dictionaries inside one another.
    pub depth: usize,
    /// Values in all, keys of dictionaries included.
    pub items: usize,
}

impl Limits {
    /// For a `.torrent` file: one of a million files has some millions of values.
    pub const FILE: Limits = Limits { depth: 100, items: 3_000_000 };
    /// For a message from a peer, a tracker or a DHT node.
    pub const MESSAGE: Limits = Limits { depth: 16, items: 20_000 };
}

/// What was wrong, and at which byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{kind} at byte {at}")]
pub struct Error {
    pub kind: ErrorKind,
    pub at: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The bytes end in the middle of a value.
    Truncated,
    /// A byte that starts no value, or a number with no digits.
    Unexpected,
    /// A number that does not fit 64 bits.
    Overflow,
    /// A string said to be longer than what is left.
    LengthPastEnd,
    /// A dictionary key that is not a string.
    KeyNotString,
    /// More nesting than [`Limits::depth`].
    TooDeep,
    /// More values than [`Limits::items`].
    TooMany,
    /// Bytes after the value, where none were expected.
    Trailing,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ErrorKind::Truncated => "the data ends in the middle of a value",
            ErrorKind::Unexpected => "not a bencoded value",
            ErrorKind::Overflow => "a number too large",
            ErrorKind::LengthPastEnd => "a string longer than the data",
            ErrorKind::KeyNotString => "a dictionary key that is not a string",
            ErrorKind::TooDeep => "too many values inside one another",
            ErrorKind::TooMany => "too many values",
            ErrorKind::Trailing => "data after the value",
        })
    }
}

/// A value, and the bytes it was written as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node<'a> {
    raw: &'a [u8],
    value: Value<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Node<'a>>),
    /// In the order they were written, which is not always the sorted order it should be.
    Dict(Vec<(&'a [u8], Node<'a>)>),
}

impl<'a> Node<'a> {
    /// The bytes this value was written as, from its first to its last.
    pub fn raw(&self) -> &'a [u8] {
        self.raw
    }

    pub fn value(&self) -> &Value<'a> {
        &self.value
    }

    pub fn as_int(&self) -> Option<i64> {
        match self.value {
            Value::Int(n) => Some(n),
            _ => None,
        }
    }

    /// A number that is a size or a count: not negative.
    pub fn as_u64(&self) -> Option<u64> {
        self.as_int().and_then(|n| u64::try_from(n).ok())
    }

    pub fn as_bytes(&self) -> Option<&'a [u8]> {
        match self.value {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// A string that is UTF-8. Many are not: names of files in old torrents are in
    /// whatever encoding their maker's computer had.
    pub fn as_str(&self) -> Option<&'a str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    pub fn as_list(&self) -> Option<&[Node<'a>]> {
        match &self.value {
            Value::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&[(&'a [u8], Node<'a>)]> {
        match &self.value {
            Value::Dict(entries) => Some(entries),
            _ => None,
        }
    }

    /// The value under `key`, if this is a dictionary that has it. Of a key written twice,
    /// the first.
    pub fn get(&self, key: &str) -> Option<&Node<'a>> {
        self.as_dict()?.iter().find(|(k, _)| *k == key.as_bytes()).map(|(_, v)| v)
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.get(key)?.as_int()
    }

    pub fn u64(&self, key: &str) -> Option<u64> {
        self.get(key)?.as_u64()
    }

    pub fn bytes(&self, key: &str) -> Option<&'a [u8]> {
        self.get(key)?.as_bytes()
    }

    pub fn str(&self, key: &str) -> Option<&'a str> {
        self.get(key)?.as_str()
    }
}

/// What a run of bytes decoded to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document<'a> {
    pub root: Node<'a>,
    /// Whether it was written the one way the encoding allows: dictionary keys sorted and
    /// none twice, numbers and lengths with no zeros before them, no `-0`.
    pub canonical: bool,
}

/// Decodes one value that is all of `input`.
pub fn decode(input: &[u8], limits: Limits) -> Result<Document<'_>, Error> {
    let (document, rest) = decode_prefix(input, limits)?;
    if rest.is_empty() { Ok(document) } else { Err(Error { kind: ErrorKind::Trailing, at: input.len() - rest.len() }) }
}

/// Decodes the one value `input` begins with, and gives what follows it. A piece of a
/// torrent's description comes this way from a peer: a dictionary, then the piece.
pub fn decode_prefix(input: &[u8], limits: Limits) -> Result<(Document<'_>, &[u8]), Error> {
    let mut parser = Parser { input, pos: 0, items: 0, limits, canonical: true };
    let root = parser.node(0)?;
    Ok((Document { root, canonical: parser.canonical }, &input[parser.pos..]))
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    items: usize,
    limits: Limits,
    canonical: bool,
}

impl<'a> Parser<'a> {
    fn fail<T>(&self, kind: ErrorKind) -> Result<T, Error> {
        Err(Error { kind, at: self.pos })
    }

    fn peek(&self) -> Result<u8, Error> {
        match self.input.get(self.pos) {
            Some(b) => Ok(*b),
            None => self.fail(ErrorKind::Truncated),
        }
    }

    fn node(&mut self, depth: usize) -> Result<Node<'a>, Error> {
        if depth > self.limits.depth {
            return self.fail(ErrorKind::TooDeep);
        }
        self.items += 1;
        if self.items > self.limits.items {
            return self.fail(ErrorKind::TooMany);
        }
        let start = self.pos;
        let value = match self.peek()? {
            b'i' => {
                self.pos += 1;
                Value::Int(self.integer()?)
            }
            b'0'..=b'9' => Value::Bytes(self.string()?),
            b'l' => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    items.push(self.node(depth + 1)?);
                }
                self.pos += 1;
                Value::List(items)
            }
            b'd' => {
                self.pos += 1;
                let mut entries: Vec<(&'a [u8], Node<'a>)> = Vec::new();
                while self.peek()? != b'e' {
                    if !self.peek()?.is_ascii_digit() {
                        return self.fail(ErrorKind::KeyNotString);
                    }
                    self.items += 1;
                    let key = self.string()?;
                    if entries.last().is_some_and(|(last, _)| *last >= key) {
                        self.canonical = false;
                    }
                    entries.push((key, self.node(depth + 1)?));
                }
                self.pos += 1;
                Value::Dict(entries)
            }
            _ => return self.fail(ErrorKind::Unexpected),
        };
        Ok(Node { raw: &self.input[start..self.pos], value })
    }

    /// The digits of a number up to `end`, which is passed over too.
    fn digits(&mut self, end: u8) -> Result<u64, Error> {
        let start = self.pos;
        let mut n: u64 = 0;
        loop {
            let b = self.peek()?;
            if b == end {
                break;
            }
            if !b.is_ascii_digit() {
                return self.fail(ErrorKind::Unexpected);
            }
            n = match n.checked_mul(10).and_then(|n| n.checked_add(u64::from(b - b'0'))) {
                Some(n) => n,
                None => return self.fail(ErrorKind::Overflow),
            };
            self.pos += 1;
        }
        let written = self.pos - start;
        if written == 0 {
            return self.fail(ErrorKind::Unexpected);
        }
        if written > 1 && self.input[start] == b'0' {
            self.canonical = false;
        }
        self.pos += 1;
        Ok(n)
    }

    fn integer(&mut self) -> Result<i64, Error> {
        let negative = self.peek()? == b'-';
        if negative {
            self.pos += 1;
        }
        let at = self.pos;
        let n = self.digits(b'e')?;
        if negative && n == 0 {
            self.canonical = false;
        }
        // One more fits below zero than above it.
        let n = if negative { 0i64.checked_sub_unsigned(n) } else { i64::try_from(n).ok() };
        n.ok_or(Error { kind: ErrorKind::Overflow, at })
    }

    fn string(&mut self) -> Result<&'a [u8], Error> {
        let at = self.pos;
        let len = self.digits(b':')?;
        let left = (self.input.len() - self.pos) as u64;
        if len > left {
            return Err(Error { kind: ErrorKind::LengthPastEnd, at });
        }
        let start = self.pos;
        self.pos += len as usize;
        Ok(&self.input[start..self.pos])
    }
}

/// A value of our own making, to be encoded. A dictionary keeps its keys sorted, so what
/// comes out is canonical whatever order it was put together in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Item>),
    Dict(BTreeMap<Vec<u8>, Item>),
    /// A value already encoded, put in as it is: an `info` dictionary somebody else wrote,
    /// which must stay byte for byte what it was.
    Raw(Vec<u8>),
}

impl Item {
    /// A dictionary of these entries.
    pub fn dict<K: Into<Vec<u8>>>(entries: impl IntoIterator<Item = (K, Item)>) -> Item {
        Item::Dict(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    pub fn list(items: impl IntoIterator<Item = Item>) -> Item {
        Item::List(items.into_iter().collect())
    }

    /// Puts `value` under `key` if this is a dictionary.
    pub fn insert(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Item>) {
        if let Item::Dict(entries) = self {
            entries.insert(key.into(), value.into());
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Item::Int(n) => {
                out.push(b'i');
                out.extend_from_slice(n.to_string().as_bytes());
                out.push(b'e');
            }
            Item::Bytes(bytes) => encode_bytes(bytes, out),
            Item::List(items) => {
                out.push(b'l');
                for item in items {
                    item.encode_into(out);
                }
                out.push(b'e');
            }
            Item::Dict(entries) => {
                out.push(b'd');
                for (key, value) in entries {
                    encode_bytes(key, out);
                    value.encode_into(out);
                }
                out.push(b'e');
            }
            Item::Raw(encoded) => out.extend_from_slice(encoded),
        }
    }
}

fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

impl From<i64> for Item {
    fn from(n: i64) -> Item {
        Item::Int(n)
    }
}

impl From<u32> for Item {
    fn from(n: u32) -> Item {
        Item::Int(i64::from(n))
    }
}

impl From<&str> for Item {
    fn from(s: &str) -> Item {
        Item::Bytes(s.as_bytes().to_vec())
    }
}

impl From<String> for Item {
    fn from(s: String) -> Item {
        Item::Bytes(s.into_bytes())
    }
}

impl From<&[u8]> for Item {
    fn from(b: &[u8]) -> Item {
        Item::Bytes(b.to_vec())
    }
}

impl From<Vec<u8>> for Item {
    fn from(b: Vec<u8>) -> Item {
        Item::Bytes(b)
    }
}

/// A decoded value as one of our own, to change and encode again. Keys come out sorted, so
/// this is not for anything whose hash matters: for that there is [`Node::raw`].
impl From<&Node<'_>> for Item {
    fn from(node: &Node<'_>) -> Item {
        match &node.value {
            Value::Int(n) => Item::Int(*n),
            Value::Bytes(b) => Item::Bytes(b.to_vec()),
            Value::List(items) => Item::List(items.iter().map(Item::from).collect()),
            Value::Dict(entries) => {
                let mut dict = BTreeMap::new();
                for (key, value) in entries {
                    // Of a key written twice the first is the one `get` finds.
                    dict.entry(key.to_vec()).or_insert_with(|| Item::from(value));
                }
                Item::Dict(dict)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(input: &[u8]) -> Result<Document<'_>, Error> {
        decode(input, Limits::FILE)
    }

    #[test]
    fn values_of_every_kind() {
        let doc = file(b"d3:agei42e4:listl1:a1:be4:name5:helloe").unwrap();
        assert!(doc.canonical);
        assert_eq!(doc.root.int("age"), Some(42));
        assert_eq!(doc.root.str("name"), Some("hello"));
        let list = doc.root.get("list").unwrap().as_list().unwrap();
        assert_eq!(list.iter().map(|n| n.as_str().unwrap()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(file(b"i-7e").unwrap().root.as_int(), Some(-7));
        assert_eq!(file(b"i-7e").unwrap().root.as_u64(), None);
        assert_eq!(file(b"0:").unwrap().root.as_bytes(), Some(&b""[..]));
        assert_eq!(file(b"i-9223372036854775808e").unwrap().root.as_int(), Some(i64::MIN));
    }

    #[test]
    fn a_value_remembers_the_bytes_it_was_written_as() {
        // The keys of `info` are out of order: hashing it re-encoded would hash another torrent.
        let input = b"d4:infod4:name1:x6:lengthi5ee5:otheri1ee";
        let doc = file(input).unwrap();
        assert!(!doc.canonical);
        assert_eq!(doc.root.get("info").unwrap().raw(), b"d4:name1:x6:lengthi5ee");
        assert_eq!(doc.root.raw(), input);
        let again = Item::from(doc.root.get("info").unwrap()).encode();
        assert_eq!(again, b"d6:lengthi5e4:name1:xe");
    }

    #[test]
    fn what_is_written_oddly_is_read_and_reported() {
        for odd in [&b"i03e"[..], b"i-0e", b"03:abc", b"d1:bi1e1:ai2ee", b"d1:ai1e1:ai2ee"] {
            let doc = file(odd).unwrap();
            assert!(!doc.canonical, "{}", String::from_utf8_lossy(odd));
        }
        // Of a key written twice, the first.
        assert_eq!(file(b"d1:ai1e1:ai2ee").unwrap().root.int("a"), Some(1));
    }

    #[test]
    fn what_cannot_be_read() {
        let kind = |input: &[u8]| file(input).unwrap_err().kind;
        assert_eq!(kind(b""), ErrorKind::Truncated);
        assert_eq!(kind(b"i42"), ErrorKind::Truncated);
        assert_eq!(kind(b"l1:a"), ErrorKind::Truncated);
        assert_eq!(kind(b"5:abc"), ErrorKind::LengthPastEnd);
        assert_eq!(kind(b"99999999999999999999:"), ErrorKind::Overflow);
        assert_eq!(kind(b"i9223372036854775808e"), ErrorKind::Overflow);
        assert_eq!(kind(b"ie"), ErrorKind::Unexpected);
        assert_eq!(kind(b"i-e"), ErrorKind::Unexpected);
        assert_eq!(kind(b"i1x"), ErrorKind::Unexpected);
        assert_eq!(kind(b"x"), ErrorKind::Unexpected);
        assert_eq!(kind(b"di1ei2ee"), ErrorKind::KeyNotString);
        assert_eq!(kind(b"i1ei2e"), ErrorKind::Trailing);
        assert_eq!(file(b"i1ei2e").unwrap_err().at, 3);
    }

    #[test]
    fn a_stranger_cannot_make_it_work_without_end() {
        let deep = [vec![b'l'; 200], vec![b'e'; 200]].concat();
        assert_eq!(file(&deep).unwrap_err().kind, ErrorKind::TooDeep);
        let wide = [b"l".to_vec(), b"i1e".repeat(50), b"e".to_vec()].concat();
        assert_eq!(decode(&wide, Limits { depth: 4, items: 10 }).unwrap_err().kind, ErrorKind::TooMany);
        assert!(decode(&wide, Limits { depth: 4, items: 51 }).is_ok());
    }

    #[test]
    fn a_value_and_what_follows_it() {
        let (doc, rest) = decode_prefix(b"d5:piecei0eeRAW", Limits::MESSAGE).unwrap();
        assert_eq!(doc.root.int("piece"), Some(0));
        assert_eq!(rest, b"RAW");
    }

    #[test]
    fn what_we_write_is_canonical() {
        let mut item = Item::dict([("zeta", Item::from(1i64)), ("alpha", Item::from("x"))]);
        item.insert("mid", Item::list([Item::from(&b"\x00\xff"[..]), Item::Int(-3)]));
        item.insert("raw", Item::Raw(b"d1:ai1ee".to_vec()));
        let encoded = item.encode();
        assert_eq!(encoded, b"d5:alpha1:x3:midl2:\x00\xffi-3ee3:rawd1:ai1ee4:zetai1ee");
        assert!(file(&encoded).unwrap().canonical);
    }
}
