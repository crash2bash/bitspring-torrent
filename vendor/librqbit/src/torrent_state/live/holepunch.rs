//! Holepunching (BEP 55): connecting to peers that cannot be connected to, through a peer
//! that is connected to both of us.
//!
//! A peer behind a NAT or a firewall is reached by nobody, and two such peers never meet,
//! though each talks to the rest of the swarm. A third peer, connected to both, can
//! introduce them: asked by one (a "rendezvous"), it tells both to connect to each other
//! now, over uTP. Each one's first packet opens its own NAT for the other's answer, and one
//! of the two connections gets through.
//!
//! We play all three parts: we ask for a rendezvous when a peer does not answer, we connect
//! when told to, and we introduce two of our own peers to each other when one of them asks.
//!
//! (Not in the published crate: added for BitSpring Torrent.)

use std::{
    net::SocketAddr,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use dashmap::DashMap;
use parking_lot::Mutex;
use peer_binary_protocol::{
    Message,
    extended::{
        ExtendedMessage,
        ut_holepunch::{HolepunchError, HolepunchKind, UtHolepunch},
    },
};
use tracing::{debug, debug_span};

use super::{PeerHandler, TorrentStateLive, peer::PeerState};
use crate::{
    peer_connection::WriterRequest, stream_connect::ConnectionKind, torrent_state::live::peer::PeerTx,
    type_aliases::PeerHandle,
};

/// Peers remembered as having told us of a peer: the likeliest to be connected to it.
const INTRODUCERS_KEPT: usize = 4;
/// Relays asked about one target at a time. Any of them may know it; one answer is enough.
const RELAYS_ASKED: usize = 3;
/// A target is asked about this many times in all...
const ATTEMPTS: u32 = 3;
/// ...and no sooner than this after the last time: long enough for a connection to be made
/// or given up on.
const RETRY: Duration = Duration::from_secs(45);
/// Between two rounds of asking, for any targets: a swarm has hundreds of peers that do not
/// answer, and the relays are not to be flooded on their account.
const PACE: Duration = Duration::from_millis(250);
/// With this many peers connected there is no need to go looking for the hard ones.
const ENOUGH_PEERS: u32 = 40;
/// With fewer than this, any peer that does holepunch is asked, not only one that told us
/// of the target: in a small swarm everybody is likely to be connected to everybody, and
/// in a large one a peer picked at random hardly ever is.
const FEW_PEERS: u32 = 10;
/// In what peer exchange says of a peer: it does holepunch.
const PEX_HOLEPUNCH: u8 = 0x08;
/// The same peer is not connected to at a relay's word more often than this. (A relay is a
/// stranger; what it can make us do is kept small.)
const TOLD_AGAIN: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct Holepunch {
    /// Who told us of whom, by peer exchange, and what they said of it (the flags).
    introducers: DashMap<SocketAddr, (Vec<PeerHandle>, u8)>,
    /// When each target was last asked about, and how many times in all.
    asked: DashMap<SocketAddr, (Instant, u32)>,
    /// When each peer was last connected to at a relay's word.
    told: DashMap<SocketAddr, Instant>,
    last_round: Mutex<Option<Instant>>,
    pub stats: HolepunchStats,
}

/// What came of it, for whoever wants to know if it is of any use.
#[derive(Default, Debug)]
pub struct HolepunchStats {
    /// Rendezvous asked for (targets, not messages).
    pub asked: AtomicU64,
    /// Times a relay told us to connect (whether or not there was still a need to: the
    /// peer's own connection, made at the same word, may have come in first).
    pub told: AtomicU64,
    /// Connections made that way.
    pub connected: AtomicU64,
    /// Rendezvous done for others.
    pub relayed: AtomicU64,
}

/// An IPv4 address is one thing, whether it comes written as IPv4 or wrapped in IPv6.
fn plain(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

fn message(m: UtHolepunch) -> WriterRequest {
    WriterRequest::Message(Message::Extended(ExtendedMessage::UtHolepunch(m)))
}

impl TorrentStateLive {
    fn can_punch(&self) -> bool {
        self.shared.connector.can_punch()
    }

    pub fn holepunch_stats(&self) -> &HolepunchStats {
        &self.holepunch.stats
    }

    #[cfg(test)]
    pub(crate) fn is_talking_to(&self, peer: SocketAddr) -> bool {
        self.peers.with_live(peer, |_| ()).is_some()
    }

    /// A peer told us of another one (peer exchange).
    pub(super) fn holepunch_introduced(&self, target: SocketAddr, by: PeerHandle, flags: u8) {
        let mut known = self.holepunch.introducers.entry(target).or_default();
        known.1 |= flags;
        let by_whom = &mut known.0;
        if !by_whom.contains(&by) {
            if by_whom.len() == INTRODUCERS_KEPT {
                by_whom.remove(0);
            }
            by_whom.push(by);
        }
    }

    /// We could not connect to this peer: ask the peers that may be connected to it to
    /// introduce us.
    pub(crate) fn ask_for_rendezvous(&self, target: SocketAddr) {
        let live = self.peers.stats().live;
        if !self.can_punch() || live >= ENOUGH_PEERS {
            return;
        }
        let now = Instant::now();
        {
            let mut last = self.holepunch.last_round.lock();
            if last.is_some_and(|l| now.duration_since(l) < PACE) {
                return;
            }
            match self.holepunch.asked.get(&target).map(|a| *a) {
                Some((at, times)) if times >= ATTEMPTS || now.duration_since(at) < RETRY => return,
                _ => {}
            }
            *last = Some(now);
        }

        let (introducers, flags) = self.holepunch.introducers.get(&target).map(|i| i.clone()).unwrap_or_default();
        // Said, by those who know it, to do other things and not this one.
        if flags != 0 && flags & PEX_HOLEPUNCH == 0 {
            return;
        }
        // (introduced it, is on uTP, where to write to it). On uTP the relay knows us by the
        // address our UDP socket is seen at, which is the one the target has to reach.
        let mut relays: Vec<(bool, bool, PeerHandle, PeerTx)> = self
            .peers
            .states
            .iter()
            .filter(|p| *p.key() != target && (live < FEW_PEERS || introducers.contains(p.key())))
            .filter_map(|p| {
                let live = p.value().get_live().filter(|l| l.holepunch)?;
                Some((
                    introducers.contains(p.key()),
                    matches!(live.connection_kind, ConnectionKind::Utp),
                    *p.key(),
                    live.tx.clone(),
                ))
            })
            .collect();
        if relays.is_empty() {
            return;
        }
        relays.sort_by_key(|(introduced, utp, ..)| (!introduced, !utp));
        relays.truncate(RELAYS_ASKED);

        let mut asked = self.holepunch.asked.entry(target).or_insert((now, 0));
        *asked = (now, asked.1 + 1);
        self.holepunch.stats.asked.fetch_add(1, Ordering::Relaxed);
        debug!(
            target: "librqbit::holepunch",
            %target,
            relays = ?relays.iter().map(|r| r.2).collect::<Vec<_>>(),
            told_of_it = relays.iter().filter(|r| r.0).count(),
            "no answer from the peer, asking for a rendezvous"
        );
        for (.., tx) in relays {
            let _ = tx.send(message(UtHolepunch::rendezvous(target)));
        }
    }

    /// A relay tells us to connect to this peer, now: the peer is being told the same about
    /// us. Whether we asked for it or the peer did makes no difference.
    fn punch(self: &Arc<Self>, addr: SocketAddr, relay: PeerHandle) {
        if !self.can_punch() || addr.port() == 0 {
            return;
        }
        self.holepunch.stats.told.fetch_add(1, Ordering::Relaxed);
        // On a private torrent peers come from the tracker and from nowhere else.
        if self.metadata.info.info().private && !self.peers.states.contains_key(&addr) {
            return;
        }
        let now = Instant::now();
        if self.holepunch.told.get(&addr).is_some_and(|at| now.duration_since(*at) < TOLD_AGAIN) {
            return;
        }

        self.peers.add_if_not_seen(addr);
        // Already talking to it, or about to on this very word: nothing to do. One that is
        // waiting out a failure waits no longer.
        let free = self
            .peers
            .with_peer_mut(addr, "holepunch", |peer| match peer.get_state() {
                PeerState::Live(_) | PeerState::Connecting(_) => false,
                PeerState::Dead => {
                    peer.set_state(PeerState::Queued, &self.peers);
                    true
                }
                PeerState::Queued | PeerState::NotNeeded => true,
            })
            .unwrap_or(false);
        if !free {
            return;
        }
        let Ok(permit) = self.peer_semaphore.clone().try_acquire_owned() else {
            return;
        };

        self.holepunch.told.insert(addr, now);
        debug!(target: "librqbit::holepunch", peer = %addr, %relay, "told to connect, connecting over uTP");
        // uTP and nothing else: it is our UDP port the peer's packets are coming to.
        self.shared.connector.punch(addr);
        let state = self.clone();
        self.spawn(
            debug_span!(parent: self.shared.span.clone(), "manage_peer", peer = ?addr, holepunch = true),
            format!("[{}][addr={addr}]manage_peer_holepunch", self.shared.id),
            async move {
                let done = state.clone().task_manage_outgoing_peer(addr, permit).await;
                state.shared.connector.unpunch(addr);
                done
            },
        );
    }

    /// A connection was made with a peer we were punching towards, by us or by them.
    pub(super) fn holepunch_connected(&self, addr: SocketAddr, kind: ConnectionKind) {
        if matches!(kind, ConnectionKind::Utp) && self.shared.connector.is_punching(addr) {
            self.holepunch.stats.connected.fetch_add(1, Ordering::Relaxed);
            debug!(target: "librqbit::holepunch", peer = %addr, "connected through the hole");
        }
    }

    /// The address a peer of ours is to be reached at over UDP, as well as we know it, with
    /// where to write to it; `None` if we are not talking to it.
    fn udp_address(&self, peer: PeerHandle) -> Option<(SocketAddr, PeerTx, bool)> {
        self.peers.with_peer(peer, |p| {
            let live = p.get_live()?;
            // A peer on uTP is seen at its UDP address itself. For one on TCP the port it
            // says it listens on is the best guess (one that connected to us came from a
            // port of the moment).
            let addr = match live.connection_kind {
                ConnectionKind::Utp => peer,
                _ => p.outgoing_address.unwrap_or(peer),
            };
            Some((addr, live.tx.clone(), live.holepunch))
        })?
    }
}

impl PeerHandler {
    pub(super) fn on_holepunch(&self, m: UtHolepunch) {
        let addr = plain(m.addr);
        match m.kind {
            HolepunchKind::Rendezvous => self.introduce(addr),
            HolepunchKind::Connect => self.state.punch(addr, self.addr),
            HolepunchKind::Error(error) => {
                debug!(target: "librqbit::holepunch", %addr, relay = %self.addr, ?error, "the relay could not introduce us");
            }
        }
    }

    /// This peer asks to be introduced to another of our peers.
    fn introduce(&self, target: SocketAddr) {
        let state = &self.state;
        // Telling peers of each other is peer exchange, which a private torrent does not do.
        if state.metadata.info.info().private {
            return;
        }
        // "If the initiating peer does not indicate support ... ignore silently."
        let Some((initiator, tx, true)) = state.udp_address(self.addr) else {
            return;
        };
        let refuse = |why| {
            let _ = tx.send(message(UtHolepunch::error(target, why)));
        };
        if target == self.addr || target == initiator {
            return refuse(HolepunchError::NoSuchPeer);
        }
        // The target is named as the swarm knows it: by the address we see it at, or by the
        // one it listens on.
        let handle = if state.peers.states.contains_key(&target) {
            Some(target)
        } else {
            state
                .peers
                .states
                .iter()
                .find(|p| p.value().outgoing_address == Some(target) && p.value().get_live().is_some())
                .map(|p| *p.key())
        };
        let Some((target_at, target_tx, does_holepunch)) = handle.and_then(|h| state.udp_address(h)) else {
            return refuse(HolepunchError::NotConnected);
        };
        if !does_holepunch {
            return refuse(HolepunchError::NoSupport);
        }
        state.holepunch.stats.relayed.fetch_add(1, Ordering::Relaxed);
        debug!(target: "librqbit::holepunch", %initiator, target = %target_at, "introducing two peers to each other");
        let _ = target_tx.send(message(UtHolepunch::connect(initiator)));
        let _ = tx.send(message(UtHolepunch::connect(target_at)));
    }
}
