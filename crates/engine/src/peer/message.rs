//! BEP 3 peer wire messages.
//!
//! A frame is a four-byte big-endian length followed by that many payload
//! bytes. The payload starts with one type byte and is empty for a keep-alive.
//! Decoding returns one message plus the number of bytes it consumed, so a
//! caller can keep pipelined frames in its own buffer.
//!
//! Nothing is allocated from the wire until the declared length has passed
//! [`MAX_FRAME_BYTES`], and a payload that does not match the size required by
//! its type is rejected instead of being truncated.

use thiserror::Error;

/// Maximum declared payload length of one frame.
///
/// The wire length field counts the payload only, so a frame of this size
/// occupies `MAX_FRAME_BYTES + 4` bytes on the socket.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Maximum length of a request block or a piece block.
pub const MAX_BLOCK_BYTES: usize = 16 * 1024;

/// Message type ID: choke.
const CHOKE: u8 = 0;
/// Message type ID: unchoke.
const UNCHOKE: u8 = 1;
/// Message type ID: interested.
const INTERESTED: u8 = 2;
/// Message type ID: not interested.
const NOT_INTERESTED: u8 = 3;
/// Message type ID: have.
const HAVE: u8 = 4;
/// Message type ID: bitfield.
const BITFIELD: u8 = 5;
/// Message type ID: request.
const REQUEST: u8 = 6;
/// Message type ID: piece.
const PIECE: u8 = 7;
/// Message type ID: cancel.
const CANCEL: u8 = 8;

/// Width of the frame length prefix.
const PREFIX_LENGTH: usize = 4;

/// Payload bytes after the type byte for a `have` message.
const HAVE_BODY_LENGTH: usize = 4;

/// Payload bytes after the type byte for a `request` or `cancel` message.
const BLOCK_REQUEST_LENGTH: usize = 12;

/// Payload bytes for the fixed part of a `piece` message: piece index and
/// begin offset. The block itself follows.
const PIECE_HEADER_LENGTH: usize = 8;

const _: () = assert!(MAX_BLOCK_BYTES < MAX_FRAME_BYTES);
const _: () = assert!(MAX_FRAME_BYTES <= u32::MAX as usize);

/// Errors returned when encoding or decoding a peer message.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MessageError {
    /// The bytes do not yet contain a complete frame.
    #[error("frame is incomplete: {needed} bytes are required")]
    Incomplete {
        /// Total size of the frame, including its length prefix.
        needed: usize,
    },
    /// The length field is larger than [`MAX_FRAME_BYTES`].
    #[error(
        "declared frame length {length} exceeds the cap of {} bytes",
        MAX_FRAME_BYTES
    )]
    FrameTooLong {
        /// Declared payload length, as read from the wire.
        length: u32,
    },
    /// The type byte is not one of the BEP 3 message IDs.
    #[error("message id {id} is not known")]
    UnknownMessage {
        /// Unknown type byte.
        id: u8,
    },
    /// The payload does not have the size required by its type.
    ///
    /// `found` and `expected` count the whole payload, including the type
    /// byte. For a variable-length payload, `expected` is its minimum.
    #[error("message id {id} has a {found}-byte payload, expected {expected}")]
    WrongPayloadLength {
        /// Message type.
        id: u8,
        /// Payload length found, including the type byte.
        found: usize,
        /// Payload length required, including the type byte.
        expected: usize,
    },
    /// A request or piece length is zero or above [`MAX_BLOCK_BYTES`].
    #[error("block length {length} is outside 1..={}", MAX_BLOCK_BYTES)]
    BlockLength {
        /// Requested or received length.
        length: u32,
    },
    /// `begin + length` would overflow a `u32`.
    #[error("block range {begin} + {length} overflows")]
    BlockRange {
        /// Byte offset of the block inside the piece.
        begin: u32,
        /// Block length.
        length: u32,
    },
}

/// One BEP 3 peer wire message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// A zero-length frame, sent periodically to keep the connection alive.
    KeepAlive,
    /// The sender will not serve requests until it unchokes.
    Choke,
    /// The sender will serve requests.
    Unchoke,
    /// The sender wants data from this peer.
    Interested,
    /// The sender does not want data from this peer right now.
    NotInterested,
    /// The sender completed and verified one piece.
    Have {
        /// Piece index.
        piece: u32,
    },
    /// The sender's complete piece set, as raw bits.
    ///
    /// The bitfield payload is not validated here: the peer state checks its
    /// length against the torrent and rejects set trailing bits.
    Bitfield {
        /// Raw bitfield bytes, high bit of the first byte is piece 0.
        bytes: Vec<u8>,
    },
    /// The sender asks for one block.
    Request {
        /// Piece index.
        piece: u32,
        /// Byte offset of the block inside the piece.
        begin: u32,
        /// Block length in bytes.
        length: u32,
    },
    /// The sender serves one block.
    Piece {
        /// Piece index.
        piece: u32,
        /// Byte offset of the block inside the piece.
        begin: u32,
        /// Block contents.
        block: Vec<u8>,
    },
    /// The sender withdraws a request.
    Cancel {
        /// Piece index.
        piece: u32,
        /// Byte offset of the block inside the piece.
        begin: u32,
        /// Block length in bytes.
        length: u32,
    },
}

impl Message {
    /// Encodes one complete frame: length prefix, type byte, and payload.
    ///
    /// The encoder enforces the same limits as [`Message::decode`], so it
    /// cannot emit a frame that this crate would reject.
    pub fn encode(&self) -> Result<Vec<u8>, MessageError> {
        let mut frame = Vec::with_capacity(PREFIX_LENGTH + 16);
        frame.extend_from_slice(&[0; PREFIX_LENGTH]);

        match self {
            Self::KeepAlive => {}
            Self::Choke => frame.push(CHOKE),
            Self::Unchoke => frame.push(UNCHOKE),
            Self::Interested => frame.push(INTERESTED),
            Self::NotInterested => frame.push(NOT_INTERESTED),
            Self::Have { piece } => {
                frame.push(HAVE);
                frame.extend_from_slice(&piece.to_be_bytes());
            }
            Self::Bitfield { bytes } => {
                frame.push(BITFIELD);
                frame.extend_from_slice(bytes);
            }
            Self::Request {
                piece,
                begin,
                length,
            } => {
                check_block(*begin, *length)?;
                frame.push(REQUEST);
                frame.extend_from_slice(&piece.to_be_bytes());
                frame.extend_from_slice(&begin.to_be_bytes());
                frame.extend_from_slice(&length.to_be_bytes());
            }
            Self::Piece {
                piece,
                begin,
                block,
            } => {
                let length = block_length(block.len())?;
                check_block(*begin, length)?;
                frame.push(PIECE);
                frame.extend_from_slice(&piece.to_be_bytes());
                frame.extend_from_slice(&begin.to_be_bytes());
                frame.extend_from_slice(block);
            }
            Self::Cancel {
                piece,
                begin,
                length,
            } => {
                check_block(*begin, *length)?;
                frame.push(CANCEL);
                frame.extend_from_slice(&piece.to_be_bytes());
                frame.extend_from_slice(&begin.to_be_bytes());
                frame.extend_from_slice(&length.to_be_bytes());
            }
        }

        let payload_length = frame.len() - PREFIX_LENGTH;
        let length = u32::try_from(payload_length)
            .map_err(|_| MessageError::FrameTooLong { length: u32::MAX })?;
        if payload_length > MAX_FRAME_BYTES {
            return Err(MessageError::FrameTooLong { length });
        }
        frame[..PREFIX_LENGTH].copy_from_slice(&length.to_be_bytes());
        Ok(frame)
    }

    /// Decodes one frame from the front of `bytes`.
    ///
    /// Returns the message and the number of bytes it consumed. Bytes after
    /// the frame are left untouched, so several frames can share a buffer.
    pub fn decode(bytes: &[u8]) -> Result<(Self, usize), MessageError> {
        let prefix: [u8; PREFIX_LENGTH] = bytes
            .get(..PREFIX_LENGTH)
            .and_then(|slice| slice.try_into().ok())
            .ok_or(MessageError::Incomplete {
                needed: PREFIX_LENGTH,
            })?;
        let declared = u32::from_be_bytes(prefix);
        if declared > MAX_FRAME_BYTES as u32 {
            return Err(MessageError::FrameTooLong { length: declared });
        }

        let needed = PREFIX_LENGTH + declared as usize;
        let payload = bytes
            .get(PREFIX_LENGTH..needed)
            .ok_or(MessageError::Incomplete { needed })?;

        let Some((&id, body)) = payload.split_first() else {
            return Ok((Self::KeepAlive, needed));
        };

        let message = match id {
            CHOKE => {
                expect_body::<0>(id, body)?;
                Self::Choke
            }
            UNCHOKE => {
                expect_body::<0>(id, body)?;
                Self::Unchoke
            }
            INTERESTED => {
                expect_body::<0>(id, body)?;
                Self::Interested
            }
            NOT_INTERESTED => {
                expect_body::<0>(id, body)?;
                Self::NotInterested
            }
            HAVE => {
                let piece = expect_body::<HAVE_BODY_LENGTH>(id, body)?;
                Self::Have {
                    piece: u32::from_be_bytes(piece),
                }
            }
            BITFIELD => Self::Bitfield {
                bytes: body.to_vec(),
            },
            REQUEST | CANCEL => {
                let fields = expect_body::<BLOCK_REQUEST_LENGTH>(id, body)?;
                let piece = u32::from_be_bytes([fields[0], fields[1], fields[2], fields[3]]);
                let begin = u32::from_be_bytes([fields[4], fields[5], fields[6], fields[7]]);
                let length = u32::from_be_bytes([fields[8], fields[9], fields[10], fields[11]]);
                check_block(begin, length)?;
                if id == REQUEST {
                    Self::Request {
                        piece,
                        begin,
                        length,
                    }
                } else {
                    Self::Cancel {
                        piece,
                        begin,
                        length,
                    }
                }
            }
            PIECE => {
                let (header, block) = body.split_at_checked(PIECE_HEADER_LENGTH).ok_or(
                    MessageError::WrongPayloadLength {
                        id,
                        found: 1 + body.len(),
                        expected: 1 + PIECE_HEADER_LENGTH,
                    },
                )?;
                let piece = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
                let begin = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
                let length = block_length(block.len())?;
                check_block(begin, length)?;
                Self::Piece {
                    piece,
                    begin,
                    block: block.to_vec(),
                }
            }
            other => return Err(MessageError::UnknownMessage { id: other }),
        };

        Ok((message, needed))
    }
}

/// Reads a fixed-size body, or reports the payload length mismatch.
fn expect_body<const N: usize>(id: u8, body: &[u8]) -> Result<[u8; N], MessageError> {
    body.try_into()
        .map_err(|_| MessageError::WrongPayloadLength {
            id,
            found: 1 + body.len(),
            expected: 1 + N,
        })
}

/// Converts a block length from the local `usize` to the wire `u32`,
/// rejecting zero, oversized, and unrepresentable lengths.
fn block_length(length: usize) -> Result<u32, MessageError> {
    if !(1..=MAX_BLOCK_BYTES).contains(&length) {
        return Err(MessageError::BlockLength {
            length: u32::try_from(length).unwrap_or(u32::MAX),
        });
    }
    u32::try_from(length).map_err(|_| MessageError::BlockLength { length: u32::MAX })
}

/// Rejects a block range that is empty, too long, or would overflow.
fn check_block(begin: u32, length: u32) -> Result<(), MessageError> {
    if length == 0 || usize::try_from(length).map_or(true, |value| value > MAX_BLOCK_BYTES) {
        return Err(MessageError::BlockLength { length });
    }
    if begin.checked_add(length).is_none() {
        return Err(MessageError::BlockRange { begin, length });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
