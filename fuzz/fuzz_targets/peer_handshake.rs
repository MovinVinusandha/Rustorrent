#![no_main]

//! Fuzzes the BEP 3 handshake decoder.
//!
//! Arbitrary bytes reach `Handshake::decode`; every successful decode must be
//! reproducible byte for byte and must agree with `decode_for`.
//!
//! Invariants checked:
//! - success requires exactly 68 bytes;
//! - re-encoding a decoded handshake reproduces the input;
//! - `decode_for` accepts the handshake's own info-hash and rejects a
//!   one-bit variant;
//! - decoding never panics, and a non-68-byte input is always rejected.

use libfuzzer_sys::fuzz_target;

use bt_engine::metainfo::InfoHash;
use bt_engine::peer::handshake::{HANDSHAKE_LENGTH, Handshake, HandshakeError};

fuzz_target!(|data: &[u8]| {
    match Handshake::decode(data) {
        Ok(handshake) => {
            assert_eq!(data.len(), HANDSHAKE_LENGTH, "accepted a wrong length");
            assert_eq!(
                handshake.encode().as_slice(),
                data,
                "re-encoding does not reproduce the handshake"
            );
            assert!(
                Handshake::decode_for(data, handshake.info_hash).is_ok(),
                "decode_for rejected the handshake's own info-hash"
            );

            let mut other = *handshake.info_hash.as_bytes();
            other[0] ^= 1;
            assert!(
                Handshake::decode_for(data, InfoHash::from_bytes(other)).is_err(),
                "decode_for accepted a different info-hash"
            );
        }
        Err(error) => {
            if data.len() != HANDSHAKE_LENGTH {
                assert!(
                    matches!(error, HandshakeError::WrongLength { .. }),
                    "wrong length returned {error:?}"
                );
            }
        }
    }
});
