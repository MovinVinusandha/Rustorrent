//! BEP 3 peer wire codecs.
//!
//! The module contains pure codecs only: no sockets, no clocks, and no
//! allocation from a length read off the wire before that length is bounded.
//! The connection task and the peer state machine arrive in a later slice.
//!
//! See `docs/beps/bep_0003_peer_wire.md` for the field notes.

pub mod handshake;
pub mod message;
