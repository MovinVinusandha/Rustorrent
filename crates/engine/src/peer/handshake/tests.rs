use proptest::prelude::*;

use crate::metainfo::InfoHash;

use super::{
    HANDSHAKE_LENGTH, Handshake, HandshakeError, PEER_ID_LENGTH, PROTOCOL_PREFIX, PROTOCOL_STRING,
    RESERVED_LENGTH,
};

/// Builds a handshake whose fields are easy to tell apart in an assertion.
fn sample() -> Handshake {
    Handshake::new(
        [1, 2, 3, 4, 5, 6, 7, 8],
        InfoHash::from_bytes([0xAA; 20]),
        [0xBB; PEER_ID_LENGTH],
    )
}

#[test]
fn the_handshake_is_68_bytes_starting_with_the_protocol() {
    let encoded = sample().encode();

    assert_eq!(HANDSHAKE_LENGTH, 68);
    assert_eq!(PROTOCOL_PREFIX, 19);
    assert_eq!(PROTOCOL_STRING.len(), usize::from(PROTOCOL_PREFIX));
    assert_eq!(RESERVED_LENGTH, 8);
    assert_eq!(encoded.len(), HANDSHAKE_LENGTH);
    assert_eq!(encoded[0], PROTOCOL_PREFIX);
    assert_eq!(&encoded[1..20], b"BitTorrent protocol");
}

#[test]
fn fields_land_at_the_spec_offsets() {
    let encoded = sample().encode();

    assert_eq!(&encoded[20..28], &[1u8, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(&encoded[28..48], &[0xAA; 20]);
    assert_eq!(&encoded[48..68], &[0xBB; PEER_ID_LENGTH]);
}

#[test]
fn decode_round_trips_every_field() {
    let decoded = Handshake::decode(&sample().encode()).expect("valid handshake");

    assert_eq!(decoded, sample());
}

#[test]
fn decode_rejects_every_wrong_length() {
    for length in [0usize, 1, 4, 67, 69, 134] {
        let bytes = vec![0u8; length];
        assert_eq!(
            Handshake::decode(&bytes),
            Err(HandshakeError::WrongLength {
                found: length,
                expected: HANDSHAKE_LENGTH,
            }),
            "length {length}"
        );
    }
}

#[test]
fn decode_rejects_a_wrong_protocol_length_byte() {
    let valid = sample().encode();
    for wrong in [0u8, 1, 18, 20, 0xFF] {
        let mut bytes = valid;
        bytes[0] = wrong;
        assert_eq!(
            Handshake::decode(&bytes),
            Err(HandshakeError::WrongProtocol),
            "length byte {wrong}"
        );
    }
}

#[test]
fn decode_rejects_a_corruption_at_every_protocol_byte() {
    let valid = sample().encode();
    for index in 1..=usize::from(PROTOCOL_PREFIX) {
        let mut bytes = valid;
        bytes[index] ^= 0x20;
        assert_eq!(
            Handshake::decode(&bytes),
            Err(HandshakeError::WrongProtocol),
            "protocol byte {index}"
        );
    }
}

#[test]
fn decode_rejects_a_protocol_string_of_the_right_shape_but_wrong_case() {
    let mut bytes = sample().encode();
    bytes[1..20].copy_from_slice(b"bittorrent protocol");
    assert_eq!(
        Handshake::decode(&bytes),
        Err(HandshakeError::WrongProtocol)
    );
}

#[test]
fn nonzero_reserved_bytes_are_preserved() {
    // `reserved[5] & 0x10` is the BEP 10 extension-protocol bit. Unsupported
    // extension bits must survive a round trip instead of failing the decode.
    let reserved = [0, 0, 0, 0, 0, 0x10, 0, 0];
    let encoded = Handshake::new(
        reserved,
        InfoHash::from_bytes([0x11; 20]),
        [0x22; PEER_ID_LENGTH],
    )
    .encode();

    let decoded = Handshake::decode(&encoded).expect("extension bits are not an error");
    assert_eq!(decoded.reserved, reserved);
}

#[test]
fn the_peer_id_is_opaque_bytes() {
    // A peer ID that contains NUL, high bytes and a hyphen must not be treated
    // as text or as a C string.
    let mut peer_id = [0u8; PEER_ID_LENGTH];
    peer_id[0] = 0x00;
    peer_id[1] = 0xFF;
    peer_id[2] = b'-';
    for (index, slot) in peer_id.iter_mut().enumerate().skip(3) {
        *slot = index as u8;
    }

    let encoded =
        Handshake::new([0; RESERVED_LENGTH], InfoHash::from_bytes([0; 20]), peer_id).encode();
    let decoded = Handshake::decode(&encoded).expect("valid handshake");

    assert_eq!(decoded.peer_id, peer_id);
}

#[test]
fn decode_for_accepts_the_expected_hash() {
    let expected = InfoHash::from_bytes([0x33; 20]);
    let encoded = Handshake::new([0; RESERVED_LENGTH], expected, [0x44; PEER_ID_LENGTH]).encode();

    assert_eq!(
        Handshake::decode_for(&encoded, expected).expect("matching hash"),
        Handshake::new([0; RESERVED_LENGTH], expected, [0x44; PEER_ID_LENGTH])
    );
}

#[test]
fn decode_for_rejects_another_hash_and_reports_both() {
    let found = InfoHash::from_bytes([0x55; 20]);
    let expected = InfoHash::from_bytes([0x66; 20]);
    let encoded = Handshake::new([0; RESERVED_LENGTH], found, [0x77; PEER_ID_LENGTH]).encode();

    assert_eq!(
        Handshake::decode_for(&encoded, expected),
        Err(HandshakeError::InfoHashMismatch { found, expected })
    );
}

#[test]
fn a_wrong_length_is_reported_before_the_protocol_is_checked() {
    let bytes = vec![0xFF; HANDSHAKE_LENGTH - 1];
    assert_eq!(
        Handshake::decode(&bytes),
        Err(HandshakeError::WrongLength {
            found: HANDSHAKE_LENGTH - 1,
            expected: HANDSHAKE_LENGTH,
        })
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn round_trip_preserves_arbitrary_fields(
        reserved in any::<[u8; RESERVED_LENGTH]>(),
        info_hash in any::<[u8; 20]>(),
        peer_id in any::<[u8; PEER_ID_LENGTH]>(),
    ) {
        let handshake = Handshake::new(reserved, InfoHash::from_bytes(info_hash), peer_id);
        let decoded = Handshake::decode(&handshake.encode()).expect("round trip");
        prop_assert_eq!(decoded, handshake);
    }

    #[test]
    fn decode_accepts_exactly_the_encoded_prefix(
        bytes in prop::collection::vec(any::<u8>(), HANDSHAKE_LENGTH..=HANDSHAKE_LENGTH),
    ) {
        match Handshake::decode(&bytes) {
            Ok(decoded) => {
                let encoded = decoded.encode();
                prop_assert_eq!(encoded.as_slice(), bytes.as_slice());
            }
            Err(_) => {
                prop_assert!(bytes[0] != PROTOCOL_PREFIX || &bytes[1..20] != PROTOCOL_STRING);
            }
        }
    }

    #[test]
    fn any_other_length_is_rejected(mut bytes in prop::collection::vec(any::<u8>(), 0..=200)) {
        prop_assume!(bytes.len() != HANDSHAKE_LENGTH);
        let length = bytes.len();
        if length > 0 {
            bytes[0] = PROTOCOL_PREFIX;
        }
        prop_assert_eq!(
            Handshake::decode(&bytes),
            Err(HandshakeError::WrongLength {
                found: length,
                expected: HANDSHAKE_LENGTH,
            })
        );
    }
}
