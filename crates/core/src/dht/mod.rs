//! The DHT (BEP 5): finding the peers of a torrent with no tracker to ask.
//!
//! Every node has a number of 160 bits, and so has every torrent: its hash. A node keeps
//! the addresses of nodes whose numbers are near its own in most detail, and of others
//! less and less ([`table`]). To find who has a torrent it asks the nodes it knows nearest
//! the torrent's number who they know nearer still, and so on, until nobody nearer is
//! told of; the nearest are the ones that are told who has the torrent, and that tell
//! ([`node`]). What nodes say to one another is in [`krpc`]; and the number a node goes
//! by is made from the address it is seen at, when that is known ([`number`]).
//!
//! Like the rest of the crate it sends nothing and waits for nothing itself: it is given
//! the packets that came and the time, and says which packets to send.

pub mod krpc;
pub mod node;
pub mod number;
pub mod table;

pub use krpc::NodeId;
pub use node::{Config, Dht, Output};
