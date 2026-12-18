//! The nodes a node knows: more of those near it, fewer of those far.
//!
//! How near two numbers are is their exclusive-or, read as a number: the more bits they
//! begin with alike, the nearer. Nodes are kept in buckets by how many bits they begin
//! with like our own number, eight to a bucket. Of the half of all numbers that differ
//! from ours in the first bit, eight nodes are kept; of the quarter that differ first in
//! the second, eight; and so on, until near our own number every node there is, is known.
//!
//! A node is put here only when it has answered a question of ours: what a stranger says
//! of other nodes, and what a packet says of where it is from, puts nobody here. A node
//! that has answered for long is worth more than one just met, and is not put out for it;
//! the one just met waits its turn.

use std::{
    collections::{BTreeSet, VecDeque},
    net::{IpAddr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use super::krpc::NodeId;
use crate::time::Time;

/// The nodes to a bucket, and the nodes told of in an answer.
pub const K: usize = 8;
/// How long after a node was last heard from it is asked whether it is still there.
pub const QUIET: Duration = Duration::from_secs(15 * 60);
/// How long a bucket goes with nobody looked for in it before somebody is.
const UNLOOKED: Duration = Duration::from_secs(15 * 60);
/// The times a node may fail to answer before it is put out.
const FAILS: u8 = 2;

/// What "one node to an address" counts as one: the address, or over IPv6 the network
/// it is in (its first sixty-four bits), where whoever has one address has all of them.
pub fn home(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & !u128::from(u64::MAX))),
    }
}

/// How far `a` is from `b`: less is nearer.
pub fn distance(a: &NodeId, b: &NodeId) -> NodeId {
    let mut out = [0; 20];
    for (out, (a, b)) in out.iter_mut().zip(a.iter().zip(b)) {
        *out = a ^ b;
    }
    out
}

/// The bits two numbers begin with alike.
fn alike(a: &NodeId, b: &NodeId) -> usize {
    let mut bits = 0;
    for (a, b) in a.iter().zip(b) {
        let differ = a ^ b;
        if differ != 0 {
            return bits + differ.leading_zeros() as usize;
        }
        bits += 8;
    }
    bits
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    pub id: NodeId,
    pub addr: SocketAddr,
    /// When it last answered.
    heard: Time,
    /// When it was last asked anything.
    asked: Time,
    /// The questions in a row it has not answered.
    fails: u8,
}

#[derive(Debug, Default)]
struct Bucket {
    nodes: Vec<Node>,
    /// Nodes that answered when there was no room: the newest last.
    spare: VecDeque<Node>,
    /// When somebody was last looked for here.
    looked: Time,
}

#[derive(Debug)]
pub struct Table {
    own: NodeId,
    /// The bucket at `n` has the nodes that begin with `n` bits like ours and no more; the
    /// last has those that begin with as many or more.
    buckets: Vec<Bucket>,
    /// One node to an address: one machine is not let be many nodes, and so most of what
    /// is known.
    one_per_address: bool,
    addresses: BTreeSet<IpAddr>,
}

impl Table {
    pub fn new(own: NodeId, one_per_address: bool, now: Time) -> Table {
        let first = Bucket { looked: now, ..Bucket::default() };
        Table { own, buckets: vec![first], one_per_address, addresses: BTreeSet::new() }
    }

    pub fn own(&self) -> &NodeId {
        &self.own
    }

    /// The nodes there are, spare ones not counted.
    pub fn len(&self) -> usize {
        self.buckets.iter().map(|bucket| bucket.nodes.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.buckets.iter().flat_map(|bucket| &bucket.nodes)
    }

    fn bucket_of(&self, id: &NodeId) -> usize {
        alike(&self.own, id).min(self.buckets.len() - 1)
    }

    fn find(&mut self, id: &NodeId) -> Option<&mut Node> {
        let at = self.bucket_of(id);
        self.buckets[at].nodes.iter_mut().find(|node| node.id == *id)
    }

    /// Whether a node that is not here would be put here if it answered: there is room
    /// for it, or one that is here is failing.
    pub fn has_room_for(&self, id: &NodeId, addr: SocketAddr) -> bool {
        if *id == self.own || (self.one_per_address && self.addresses.contains(&home(addr.ip()))) {
            return false;
        }
        let at = self.bucket_of(id);
        let bucket = &self.buckets[at];
        if bucket.nodes.iter().any(|node| node.id == *id) {
            return false;
        }
        let splits = at + 1 == self.buckets.len() && at < 159;
        bucket.nodes.len() < K || splits || bucket.nodes.iter().any(|node| node.fails > 0)
    }

    /// A node answered a question of ours.
    pub fn answered(&mut self, id: NodeId, addr: SocketAddr, now: Time) {
        if id == self.own {
            return;
        }
        if let Some(node) = self.find(&id) {
            // One that says it is a node we know, from somewhere else, is not believed
            // over the one we know: it is the one we know that has been answering.
            if node.addr == addr {
                (node.heard, node.fails) = (now, 0);
            }
            return;
        }
        self.place(Node { id, addr, heard: now, asked: now, fails: 0 });
    }

    /// The node goes by another number from now on. Those known are put where they
    /// belong by the new number, the ones that waited for room after the ones that
    /// had it: what is near and what is far is otherwise than it was, and of those
    /// that are far now and were not, the ones there is no room for wait for it.
    pub fn go_by(&mut self, own: NodeId, now: Time) {
        let first = Bucket { looked: now, ..Bucket::default() };
        let was = std::mem::replace(&mut self.buckets, vec![first]);
        self.own = own;
        self.addresses.clear();
        let (mut nodes, mut spare) = (Vec::new(), Vec::new());
        for bucket in was {
            nodes.extend(bucket.nodes);
            spare.extend(bucket.spare);
        }
        nodes.into_iter().chain(spare).for_each(|node| self.place(node));
    }

    /// Puts a node that is not here where it belongs, if there is room for it or one
    /// that is failing to give way to it; and has it wait for room otherwise.
    fn place(&mut self, new: Node) {
        let (id, addr) = (new.id, new.addr);
        if id == self.own || (self.one_per_address && self.addresses.contains(&home(addr.ip()))) {
            return;
        }
        // One that has room already is not given it twice: it may be waiting for it
        // as well, from before it had.
        if self.find(&id).is_some() {
            return;
        }
        loop {
            let at = self.bucket_of(&id);
            let last = at + 1 == self.buckets.len();
            let bucket = &mut self.buckets[at];
            if bucket.nodes.len() < K {
                bucket.nodes.push(new);
                self.addresses.insert(home(addr.ip()));
                return;
            }
            // The bucket our own number is in is the one that is cut in two: it is near
            // us that every node is to be known.
            if last && at < 159 {
                let looked = bucket.looked;
                let (stay, go) =
                    std::mem::take(&mut bucket.nodes).into_iter().partition(|node| alike(&self.own, &node.id) == at);
                let (stay_spare, go_spare) =
                    std::mem::take(&mut bucket.spare).into_iter().partition(|node| alike(&self.own, &node.id) == at);
                (bucket.nodes, bucket.spare) = (stay, stay_spare);
                self.buckets.push(Bucket { nodes: go, spare: go_spare, looked });
                continue;
            }
            // One that is failing gives way; otherwise the new one waits.
            if let Some(failing) = bucket.nodes.iter_mut().filter(|node| node.fails > 0).max_by_key(|node| node.fails) {
                self.addresses.remove(&home(failing.addr.ip()));
                *failing = new;
                self.addresses.insert(home(addr.ip()));
                // It waits no longer, if it did.
                bucket.spare.retain(|node| node.id != id);
                return;
            }
            bucket.spare.retain(|node| node.id != id && node.addr != addr);
            if bucket.spare.len() == K {
                bucket.spare.pop_front();
            }
            bucket.spare.push_back(new);
            return;
        }
    }

    /// A node was asked a question.
    pub fn asked(&mut self, id: &NodeId, now: Time) {
        if let Some(node) = self.find(id) {
            node.asked = now;
        }
    }

    /// A node did not answer. One that has not twice running is put out, and the newest
    /// of those waiting is put in its place.
    pub fn failed(&mut self, id: &NodeId, addr: SocketAddr) {
        let at = self.bucket_of(id);
        let bucket = &mut self.buckets[at];
        let Some(index) = bucket.nodes.iter().position(|node| node.id == *id && node.addr == addr) else { return };
        bucket.nodes[index].fails += 1;
        if bucket.nodes[index].fails >= FAILS {
            self.put_out(id, addr);
        }
    }

    /// A node is here no more: another answers at its address, or it has failed too often.
    pub fn put_out(&mut self, id: &NodeId, addr: SocketAddr) {
        let at = self.bucket_of(id);
        let bucket = &mut self.buckets[at];
        let Some(index) = bucket.nodes.iter().position(|node| node.id == *id && node.addr == addr) else { return };
        bucket.nodes.swap_remove(index);
        self.addresses.remove(&home(addr.ip()));
        while let Some(spare) = bucket.spare.pop_back() {
            if !(self.one_per_address && self.addresses.contains(&home(spare.addr.ip()))) {
                self.addresses.insert(home(spare.addr.ip()));
                bucket.nodes.push(spare);
                break;
            }
        }
    }

    /// The `most` nodes nearest to `target`, nearest first. Those that are failing come
    /// after all that are not.
    pub fn nearest(&self, target: &NodeId, most: usize) -> Vec<(NodeId, SocketAddr)> {
        let mut all: Vec<&Node> = self.nodes().collect();
        all.sort_unstable_by_key(|node| (node.fails > 0, distance(&node.id, target)));
        all.into_iter().take(most).map(|node| (node.id, node.addr)).collect()
    }

    /// A node that has been quiet for long and has not been asked since whether it is
    /// still there: the one quiet longest.
    pub fn quiet(&self, now: Time) -> Option<(NodeId, SocketAddr)> {
        let quiet = |node: &&Node| now.since(node.heard) > QUIET && now.since(node.asked) > QUIET / 30;
        self.nodes().filter(quiet).min_by_key(|node| node.heard).map(|node| (node.id, node.addr))
    }

    /// A number to look for, in a bucket nobody has been looked for in for long: looking
    /// is how the nodes of a bucket are found and the dead ones found out. `chance` is
    /// what the rest of the number is made of.
    pub fn unlooked(&mut self, chance: NodeId, now: Time) -> Option<NodeId> {
        let last = self.buckets.len() - 1;
        let (at, bucket) =
            self.buckets.iter_mut().enumerate().find(|(_, bucket)| now.since(bucket.looked) > UNLOOKED)?;
        bucket.looked = now;
        // As many bits as the bucket has like ours; then, but for the last bucket, one
        // that is not; then whatever.
        let mut target = chance;
        for bit in 0..at.min(160) {
            let mask = 0x80 >> (bit % 8);
            target[bit / 8] = (target[bit / 8] & !mask) | (self.own[bit / 8] & mask);
        }
        if at < 160 {
            let mask = 0x80 >> (at % 8);
            let ours = self.own[at / 8] & mask;
            let theirs = if at == last { chance[at / 8] & mask } else { !ours & mask };
            target[at / 8] = (target[at / 8] & !mask) | theirs;
        }
        Some(target)
    }

    /// Somebody was looked for near `target`.
    pub fn looked(&mut self, target: &NodeId, now: Time) {
        let at = self.bucket_of(target);
        self.buckets[at].looked = now;
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn at(seconds: u64) -> Time {
        Time::from_micros(seconds * 1_000_000)
    }

    /// A number that begins with `alike` bits like `own` and then differs, and is told
    /// from others like it by `which`.
    fn id(own: &NodeId, like: usize, which: u8) -> NodeId {
        let mut id = *own;
        id[like / 8] ^= 0x80 >> (like % 8);
        id[19] ^= which;
        id
    }

    fn addr(which: u8) -> SocketAddr {
        SocketAddr::new(Ipv4Addr::new(10, 0, which, 1).into(), 6881)
    }

    const OWN: NodeId = [0x55; 20];

    #[test]
    fn one_that_goes_by_another_number_knows_whom_it_knew_each_where_it_belongs_now() {
        let mut table = Table::new(OWN, true, at(0));
        // Twelve at each of five distances, none of them near: eight of each have
        // room, and four wait.
        for which in 0..60u8 {
            table.answered(id(&OWN, usize::from(which % 5), which), addr(which), at(0));
        }
        let knew: BTreeSet<NodeId> = table.nodes().map(|node| node.id).collect();
        assert_eq!(knew.len(), 40);
        // One of them has failed, and is known to have by the new number as by the old.
        let failing = id(&OWN, 4, 9);
        table.failed(&failing, addr(9));

        // The new number is next to one of the twelve that were least far: they are
        // near now, where there is room for all that are known, and the rest are as
        // far as they were.
        let near = id(&OWN, 4, 4);
        let mut other = near;
        other[19] ^= 1;
        table.go_by(other, at(9));
        assert_eq!(*table.own(), other);
        let knows: BTreeSet<NodeId> = table.nodes().map(|node| node.id).collect();
        assert!(knows.is_superset(&knew) && knows.len() == 44, "{} of {}", knows.len(), knew.len());
        assert_eq!(table.nearest(&other, 1)[0].0, near);
        assert_eq!(table.nodes().filter(|node| node.fails > 0).map(|node| node.id).collect::<Vec<_>>(), [failing]);
        // One to an address still, and nobody twice.
        let addresses: BTreeSet<IpAddr> = table.nodes().map(|node| node.addr.ip()).collect();
        assert_eq!(addresses.len(), table.len());
        assert!(!table.has_room_for(&near, addr(200)) && !table.has_room_for(&other, addr(201)));
        // The number of one that is known is gone by: that one is not known any more.
        table.go_by(near, at(10));
        assert!(table.nodes().all(|node| node.id != near) && table.len() == knows.len() - 1);
    }

    #[test]
    fn one_that_waited_and_has_room_is_one_node_by_whatever_number_we_go() {
        // Nine as far off as can be, of one address or of many: eight have room and
        // the ninth waits; one of the eight fails, and the ninth answers again.
        let mut table = Table::new(OWN, false, at(0));
        for which in 1..=9u8 {
            table.answered(id(&OWN, 0, which), addr(which), at(0));
        }
        let (failing, waited) = (id(&OWN, 0, 3), id(&OWN, 0, 9));
        assert!(table.len() == 8 && table.nodes().all(|node| node.id != waited));
        table.failed(&failing, addr(3));
        table.answered(waited, addr(9), at(1));
        assert!(table.len() == 8 && table.nodes().any(|node| node.id == waited));
        assert!(table.buckets.iter().all(|bucket| bucket.spare.iter().all(|node| node.id != waited)));
        // By a number next to theirs there is room for every one of them, and for
        // none of them twice.
        let mut near = waited;
        near[19] ^= 0x80;
        table.go_by(near, at(2));
        let known: BTreeSet<NodeId> = table.nodes().map(|node| node.id).collect();
        assert_eq!((table.len(), known.len(), known.contains(&waited)), (8, 8, true));
        // Nor is one that waits and is put where it belongs twice, there twice: as it
        // was when it had room and waited still.
        let again = Node { id: waited, addr: addr(9), heard: at(2), asked: at(2), fails: 0 };
        table.place(again);
        assert_eq!(table.nodes().filter(|node| node.id == waited).count(), 1);
    }

    #[test]
    fn how_near_numbers_are() {
        let (a, mut b) = ([0u8; 20], [0u8; 20]);
        assert_eq!((alike(&a, &b), distance(&a, &b)), (160, [0; 20]));
        b[0] = 0x80;
        assert_eq!(alike(&a, &b), 0);
        b[0] = 0x01;
        assert_eq!(alike(&a, &b), 7);
        b = [0; 20];
        b[19] = 1;
        assert_eq!(alike(&a, &b), 159);
        for like in [0, 1, 7, 8, 100, 150] {
            assert_eq!(alike(&OWN, &id(&OWN, like, 3)), like);
        }
        // Nearer is less.
        assert!(distance(&OWN, &id(&OWN, 9, 0)) < distance(&OWN, &id(&OWN, 8, 0)));
    }

    #[test]
    fn nodes_far_off_are_kept_eight_to_a_bucket_and_those_near_are_all_kept() {
        let mut table = Table::new(OWN, true, at(0));
        // Twenty that differ from us in the first bit: eight are kept, eight wait.
        for which in 0..20 {
            table.answered(id(&OWN, 0, which), addr(which), at(1));
        }
        assert_eq!(table.len(), 8);
        // Near us there is room for all that there are.
        for like in 1..40usize {
            table.answered(id(&OWN, like, 0), addr(100 + like as u8), at(2));
        }
        assert_eq!(table.len(), 8 + 39);
        // Ourselves, a node twice, a second node at an address there is a node at: not put.
        table.answered(OWN, addr(200), at(3));
        table.answered(id(&OWN, 5, 0), addr(105), at(3));
        table.answered(id(&OWN, 30, 9), addr(105), at(3));
        assert_eq!(table.len(), 47);
        assert!(!table.has_room_for(&OWN, addr(200)));
        assert!(!table.has_room_for(&id(&OWN, 30, 9), addr(105)));
        assert!(table.has_room_for(&id(&OWN, 30, 9), addr(201)));
        assert!(!table.has_room_for(&id(&OWN, 0, 77), addr(202)), "that bucket is full, and all in it answer");

        // The nearest to a number, nearest first.
        let target = id(&OWN, 20, 0);
        let nearest = table.nearest(&target, 3);
        assert_eq!(nearest[0], (id(&OWN, 20, 0), addr(120)));
        let far: Vec<NodeId> = nearest.iter().map(|(id, _)| distance(id, &target)).collect();
        assert!(far.is_sorted());
        assert_eq!(table.nearest(&OWN, 1000).len(), 47);
    }

    #[test]
    fn a_node_that_does_not_answer_twice_gives_way_to_one_that_waited() {
        let mut table = Table::new(OWN, true, at(0));
        for which in 0..10 {
            table.answered(id(&OWN, 0, which), addr(which), at(1));
        }
        // It takes a bucket near us being cut for the far one to be full: put one there.
        table.answered(id(&OWN, 3, 0), addr(50), at(1));
        let here = |table: &Table, which: u8| table.nodes().any(|node| node.id == id(&OWN, 0, which));
        assert!(here(&table, 0) && here(&table, 7) && !here(&table, 8) && !here(&table, 9));
        // Once is forgiven, and an answer makes up for it.
        table.failed(&id(&OWN, 0, 0), addr(0));
        assert!(table.has_room_for(&id(&OWN, 0, 77), addr(77)), "one that is failing would give way");
        table.answered(id(&OWN, 0, 0), addr(0), at(2));
        table.failed(&id(&OWN, 0, 0), addr(0));
        assert!(here(&table, 0));
        // Twice running is not; the newest of those that waited comes in.
        table.failed(&id(&OWN, 0, 0), addr(0));
        assert!(!here(&table, 0) && here(&table, 9) && !here(&table, 8));
        // Somebody else at the address is not the node, and what it does is not held
        // against the node.
        table.failed(&id(&OWN, 0, 1), addr(99));
        table.failed(&id(&OWN, 0, 1), addr(99));
        table.answered(id(&OWN, 0, 1), addr(99), at(3));
        assert!(here(&table, 1));
        assert_eq!(table.nodes().find(|node| node.id == id(&OWN, 0, 1)).unwrap().addr, addr(1));
        // A new one takes the place of one that is failing, there and then.
        table.failed(&id(&OWN, 0, 2), addr(2));
        table.answered(id(&OWN, 0, 60), addr(60), at(4));
        assert!(!here(&table, 2) && here(&table, 60));
        assert_eq!(table.len(), 9);
    }

    #[test]
    fn the_quiet_are_asked_after_and_the_unlooked_looked_in() {
        let mut table = Table::new(OWN, false, at(0));
        table.answered(id(&OWN, 0, 1), addr(1), at(0));
        table.answered(id(&OWN, 0, 2), addr(2), at(100));
        assert_eq!(table.quiet(at(900)), None);
        assert_eq!(table.quiet(at(901)), Some((id(&OWN, 0, 1), addr(1))));
        // Asked, it is not asked again at once; having answered, not for long.
        table.asked(&id(&OWN, 0, 1), at(901));
        assert_eq!(table.quiet(at(902)), None);
        assert_eq!(table.quiet(at(932)), Some((id(&OWN, 0, 1), addr(1))));
        table.answered(id(&OWN, 0, 1), addr(1), at(932));
        assert_eq!(table.quiet(at(1001)), Some((id(&OWN, 0, 2), addr(2))));
        table.answered(id(&OWN, 0, 2), addr(2), at(1001));
        assert_eq!(table.quiet(at(1100)), None);

        // Buckets nobody has looked in for a quarter of an hour, one at a time; what is
        // looked for is in the bucket.
        for like in 1..20usize {
            table.answered(id(&OWN, like, 0), addr(100 + like as u8), at(1001));
            table.answered(id(&OWN, like, 1), addr(150 + like as u8), at(1001));
        }
        assert!(table.buckets.len() > 3);
        assert_eq!(table.unlooked([0xAA; 20], at(900)), None);
        table.looked(&id(&OWN, 1, 0), at(600));
        let buckets = table.buckets.len();
        let mut targets = Vec::new();
        while let Some(target) = table.unlooked([0xAA; 20], at(1200)) {
            targets.push(alike(&OWN, &target));
        }
        let expected: Vec<usize> = (0..buckets).filter(|at| *at != 1).collect();
        assert_eq!(targets[..buckets - 2], expected[..buckets - 2]);
        assert!(*targets.last().unwrap() >= buckets - 1, "the last bucket is of all that are nearer");
        assert_eq!(table.unlooked([0xAA; 20], at(1500)), None);
        assert_eq!(table.unlooked([0xAA; 20], at(1501)).map(|target| alike(&OWN, &target)), Some(1));
    }
}
