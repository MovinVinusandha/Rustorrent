//! BEP 3 handshake codec.
//!
//! The handshake is exactly [`HANDSHAKE_LENGTH`] bytes: a protocol prefix, an
//! eight-byte reserved field, the info-hash, and our peer ID. Decoding is
//! strict and keeps the reserved field intact, so extension bits survive even
//! though this crate does not interpret them.

use thiserror::Error;

use crate::metainfo::{InfoHash, PIECE_HASH_LENGTH};

/// Protocol prefix length byte: the length of [`PROTOCOL_STRING`].
pub const PROTOCOL_PREFIX: u8 = 19;

/// Length of the protocol string in bytes.
const PROTOCOL_LENGTH: usize = 19;

/// Protocol string sent after the prefix byte.
pub const PROTOCOL_STRING: &[u8; PROTOCOL_LENGTH] = b"BitTorrent protocol";

const _: () = assert!(PROTOCOL_PREFIX as usize == PROTOCOL_LENGTH);

/// Length of the reserved extension field.
pub const RESERVED_LENGTH: usize = 8;

/// Length of a peer ID in bytes.
pub const PEER_ID_LENGTH: usize = 20;

/// Total handshake length in bytes.
pub const HANDSHAKE_LENGTH: usize =
    1 + PROTOCOL_STRING.len() + RESERVED_LENGTH + PIECE_HASH_LENGTH + PEER_ID_LENGTH;

// Byte offsets inside the handshake. The last one is pinned to the public
// length so a change to any part fails compilation instead of shifting fields.
const PROTOCOL_END: usize = 1 + PROTOCOL_LENGTH;
const RESERVED_END: usize = PROTOCOL_END + RESERVED_LENGTH;
const INFO_HASH_END: usize = RESERVED_END + PIECE_HASH_LENGTH;
const PEER_ID_END: usize = INFO_HASH_END + PEER_ID_LENGTH;

const _: () = assert!(PEER_ID_END == HANDSHAKE_LENGTH);

/// Errors returned when decoding a handshake.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum HandshakeError {
    /// The input is not exactly [`HANDSHAKE_LENGTH`] bytes.
    #[error("handshake is {found} bytes, expected {expected}")]
    WrongLength {
        /// Number of bytes supplied.
        found: usize,
        /// Required number of bytes.
        expected: usize,
    },
    /// The protocol prefix or string does not match BEP 3.
    #[error("handshake protocol string is not \"BitTorrent protocol\"")]
    WrongProtocol,
    /// The handshake belongs to another torrent.
    #[error("handshake is for info-hash {found}, expected {expected}")]
    InfoHashMismatch {
        /// Info-hash found in the handshake.
        found: InfoHash,
        /// Info-hash of the torrent we are downloading.
        expected: InfoHash,
    },
}

/// A decoded BEP 3 handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handshake {
    /// Reserved bytes, kept verbatim. Bit 20 selects BEP 10.
    pub reserved: [u8; RESERVED_LENGTH],
    /// Info-hash the peer wants to transfer.
    pub info_hash: InfoHash,
    /// Peer ID of the sender.
    pub peer_id: [u8; PEER_ID_LENGTH],
}

impl Handshake {
    /// Builds a handshake.
    pub fn new(
        reserved: [u8; RESERVED_LENGTH],
        info_hash: InfoHash,
        peer_id: [u8; PEER_ID_LENGTH],
    ) -> Self {
        Self {
            reserved,
            info_hash,
            peer_id,
        }
    }

    /// Encodes the handshake as exactly [`HANDSHAKE_LENGTH`] bytes.
    pub fn encode(&self) -> [u8; HANDSHAKE_LENGTH] {
        let mut bytes = [0u8; HANDSHAKE_LENGTH];
        bytes[0] = PROTOCOL_PREFIX;
        bytes[1..PROTOCOL_END].copy_from_slice(PROTOCOL_STRING);
        bytes[PROTOCOL_END..RESERVED_END].copy_from_slice(&self.reserved);
        bytes[RESERVED_END..INFO_HASH_END].copy_from_slice(self.info_hash.as_bytes());
        bytes[INFO_HASH_END..PEER_ID_END].copy_from_slice(&self.peer_id);
        bytes
    }

    /// Decodes exactly one handshake.
    pub fn decode(input: &[u8]) -> Result<Self, HandshakeError> {
        let bytes: &[u8; HANDSHAKE_LENGTH] =
            input.try_into().map_err(|_| HandshakeError::WrongLength {
                found: input.len(),
                expected: HANDSHAKE_LENGTH,
            })?;

        if bytes[0] != PROTOCOL_PREFIX || bytes[1..PROTOCOL_END] != PROTOCOL_STRING[..] {
            return Err(HandshakeError::WrongProtocol);
        }

        let mut reserved = [0u8; RESERVED_LENGTH];
        reserved.copy_from_slice(&bytes[PROTOCOL_END..RESERVED_END]);
        let mut info_hash = [0u8; PIECE_HASH_LENGTH];
        info_hash.copy_from_slice(&bytes[RESERVED_END..INFO_HASH_END]);
        let mut peer_id = [0u8; PEER_ID_LENGTH];
        peer_id.copy_from_slice(&bytes[INFO_HASH_END..PEER_ID_END]);

        Ok(Self {
            reserved,
            info_hash: InfoHash::from_bytes(info_hash),
            peer_id,
        })
    }

    /// Decodes exactly one handshake and requires the expected info-hash.
    ///
    /// Outbound connections know the torrent, so a peer that answers with
    /// another info-hash is rejected before any message is exchanged.
    pub fn decode_for(input: &[u8], expected: InfoHash) -> Result<Self, HandshakeError> {
        let handshake = Self::decode(input)?;
        if handshake.info_hash != expected {
            return Err(HandshakeError::InfoHashMismatch {
                found: handshake.info_hash,
                expected,
            });
        }
        Ok(handshake)
    }
}

#[cfg(test)]
mod tests;
