#![no_main]

//! Fuzzes the BEP 3 peer wire frame decoder.
//!
//! Arbitrary bytes reach `Message::decode`; a frame that decodes must be
//! canonical, within the caps, and re-encodable to the same bytes.
//!
//! Invariants checked:
//! - a successful decode consumes exactly `4 + declared length` bytes;
//! - the declared length is at most `MAX_FRAME_BYTES`;
//! - request, cancel, and piece blocks are within `1..=MAX_BLOCK_BYTES`;
//! - re-encoding a decoded message reproduces the consumed prefix;
//! - `Incomplete` always means the buffer is shorter than `needed`;
//! - decoding never panics.

use libfuzzer_sys::fuzz_target;

use bt_engine::peer::message::{MAX_BLOCK_BYTES, MAX_FRAME_BYTES, Message, MessageError};

fuzz_target!(|data: &[u8]| {
    match Message::decode(data) {
        Ok((message, consumed)) => {
            let prefix: [u8; 4] = data
                .get(..4)
                .and_then(|bytes| bytes.try_into().ok())
                .expect("a decoded frame has a prefix");
            let declared = u32::from_be_bytes(prefix);
            assert_eq!(
                consumed,
                4 + declared as usize,
                "consumed does not match the declared length"
            );
            assert!(consumed <= data.len(), "consumed past the input");
            assert!(
                declared as usize <= MAX_FRAME_BYTES,
                "declared length above the cap"
            );

            match &message {
                Message::Piece { block, .. } => assert!(
                    (1..=MAX_BLOCK_BYTES).contains(&block.len()),
                    "piece block outside 1..=MAX_BLOCK_BYTES"
                ),
                Message::Request { length, .. } | Message::Cancel { length, .. } => assert!(
                    (1..=MAX_BLOCK_BYTES as u32).contains(length),
                    "request block outside 1..=MAX_BLOCK_BYTES"
                ),
                Message::Bitfield { bytes } => {
                    assert!(bytes.len() < MAX_FRAME_BYTES, "bitfield above the cap")
                }
                _ => {}
            }

            let encoded = Message::encode(&message).expect("decoded messages encode");
            assert_eq!(
                encoded.as_slice(),
                &data[..consumed],
                "re-encoding does not reproduce the frame"
            );
        }
        Err(MessageError::Incomplete { needed }) => {
            assert!(data.len() < needed, "Incomplete for a complete buffer");
        }
        Err(MessageError::FrameTooLong { length }) => {
            assert!(
                length as usize > MAX_FRAME_BYTES,
                "FrameTooLong below the cap"
            );
        }
        Err(_) => {
            assert!(data.len() >= 4, "error without a full length prefix");
        }
    }
});
