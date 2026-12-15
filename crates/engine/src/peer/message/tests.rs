use proptest::prelude::*;

use super::{
    BITFIELD, CANCEL, CHOKE, HAVE, INTERESTED, MAX_BLOCK_BYTES, MAX_FRAME_BYTES, Message,
    MessageError, NOT_INTERESTED, PIECE, REQUEST, UNCHOKE,
};

/// Builds a frame around an arbitrary payload.
fn frame(declared: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = declared.to_be_bytes().to_vec();
    bytes.extend_from_slice(payload);
    bytes
}

/// Encodes a message that is expected to be encodable.
fn encode(message: &Message) -> Vec<u8> {
    Message::encode(message).expect("message is encodable")
}

/// Decodes one complete frame.
fn decode(bytes: &[u8]) -> Result<(Message, usize), MessageError> {
    Message::decode(bytes)
}

/// Builds the body of a request or cancel message.
fn block_body(piece: u32, begin: u32, length: u32) -> Vec<u8> {
    let mut body = vec![REQUEST];
    body.extend_from_slice(&piece.to_be_bytes());
    body.extend_from_slice(&begin.to_be_bytes());
    body.extend_from_slice(&length.to_be_bytes());
    body
}

#[test]
fn a_keep_alive_is_an_empty_frame() {
    assert_eq!(encode(&Message::KeepAlive), vec![0, 0, 0, 0]);
    assert_eq!(decode(&[0, 0, 0, 0]), Ok((Message::KeepAlive, 4)));
}

#[test]
fn the_four_state_messages_are_one_byte_frames() {
    let cases = [
        (CHOKE, Message::Choke),
        (UNCHOKE, Message::Unchoke),
        (INTERESTED, Message::Interested),
        (NOT_INTERESTED, Message::NotInterested),
    ];
    for (id, message) in cases {
        let expected = vec![0, 0, 0, 1, id];
        assert_eq!(encode(&message), expected, "id {id}");
        assert_eq!(decode(&expected), Ok((message, 5)), "id {id}");
    }
}

#[test]
fn have_round_trips() {
    for piece in [0u32, 1, 8_388_607, u32::MAX] {
        let expected = {
            let mut bytes = vec![0, 0, 0, 5, HAVE];
            bytes.extend_from_slice(&piece.to_be_bytes());
            bytes
        };
        assert_eq!(encode(&Message::Have { piece }), expected);
        assert_eq!(
            decode(&expected),
            Ok((Message::Have { piece }, expected.len()))
        );
    }
}

#[test]
fn request_and_cancel_round_trip() {
    for message in [
        Message::Request {
            piece: 3,
            begin: 16_384,
            length: 16_384,
        },
        Message::Cancel {
            piece: u32::MAX,
            begin: 0,
            length: 1,
        },
    ] {
        let bytes = encode(&message);
        assert_eq!(decode(&bytes), Ok((message, bytes.len())));
    }
}

#[test]
fn piece_round_trips() {
    for (piece, begin, block) in [
        (0u32, 0u32, vec![0xAA]),
        (7, 65_536, vec![0u8; MAX_BLOCK_BYTES]),
    ] {
        let message = Message::Piece {
            piece,
            begin,
            block,
        };
        let bytes = encode(&message);
        assert_eq!(decode(&bytes), Ok((message, bytes.len())));
    }
}

#[test]
fn bitfield_round_trips_including_an_empty_one() {
    for bytes in [vec![], vec![0xFF, 0x01], vec![0x80; 300]] {
        let message = Message::Bitfield {
            bytes: bytes.clone(),
        };
        let encoded = encode(&message);
        assert_eq!(decode(&encoded), Ok((message, encoded.len())));
    }
}

#[test]
fn decoding_stops_at_the_end_of_one_frame() {
    let first = encode(&Message::Interested);
    let second = encode(&Message::Have { piece: 42 });
    let mut stream = first.clone();
    stream.extend_from_slice(&second);

    let (message, consumed) = decode(&stream).expect("first frame");
    assert_eq!(message, Message::Interested);
    assert_eq!(consumed, first.len());
    assert_eq!(
        decode(&stream[consumed..]),
        Ok((Message::Have { piece: 42 }, second.len()))
    );
}

#[test]
fn a_partial_prefix_is_incomplete() {
    for length in 0..4 {
        let bytes = vec![0u8; length];
        assert_eq!(
            decode(&bytes),
            Err(MessageError::Incomplete { needed: 4 }),
            "length {length}"
        );
    }
}

#[test]
fn a_partial_payload_reports_the_whole_frame_size() {
    let bytes = frame(5, &[HAVE, 0, 0]);
    assert_eq!(decode(&bytes), Err(MessageError::Incomplete { needed: 9 }));
}

#[test]
fn the_frame_cap_is_checked_before_waiting_for_bytes() {
    assert_eq!(
        decode(&frame(MAX_FRAME_BYTES as u32 + 1, &[])),
        Err(MessageError::FrameTooLong {
            length: MAX_FRAME_BYTES as u32 + 1,
        })
    );
    assert_eq!(
        decode(&frame(u32::MAX, &[])),
        Err(MessageError::FrameTooLong { length: u32::MAX })
    );
}

#[test]
fn a_frame_at_the_cap_is_incomplete_rather_than_too_long() {
    let bytes = frame(MAX_FRAME_BYTES as u32, &[]);
    assert_eq!(
        decode(&bytes),
        Err(MessageError::Incomplete {
            needed: 4 + MAX_FRAME_BYTES,
        })
    );
}

#[test]
fn a_full_cap_bitfield_decodes() {
    let mut payload = vec![BITFIELD];
    payload.resize(MAX_FRAME_BYTES, 0);
    let bytes = frame(MAX_FRAME_BYTES as u32, &payload);
    let (message, consumed) = decode(&bytes).expect("maximum bitfield frame");
    assert_eq!(consumed, bytes.len());
    match message {
        Message::Bitfield { bytes: body } => assert_eq!(body.len(), MAX_FRAME_BYTES - 1),
        other => panic!("expected a bitfield, got {other:?}"),
    }
}

#[test]
fn unknown_message_ids_are_rejected() {
    for id in [9u8, 10, 19, 20, 21, 255] {
        assert_eq!(
            decode(&frame(1, &[id])),
            Err(MessageError::UnknownMessage { id }),
            "id {id}"
        );
    }
}

#[test]
fn fixed_size_messages_reject_extra_payload() {
    for id in [CHOKE, UNCHOKE, INTERESTED, NOT_INTERESTED] {
        for extra in 1..=3usize {
            let payload = vec![id; 1 + extra];
            assert_eq!(
                decode(&frame((1 + extra) as u32, &payload)),
                Err(MessageError::WrongPayloadLength {
                    id,
                    found: 1 + extra,
                    expected: 1,
                }),
                "id {id}, extra {extra}"
            );
        }
    }
}

#[test]
fn have_rejects_extra_payload_bytes() {
    let payload = vec![HAVE; 6];
    assert_eq!(
        decode(&frame(6, &payload)),
        Err(MessageError::WrongPayloadLength {
            id: HAVE,
            found: 6,
            expected: 5,
        })
    );
}

#[test]
fn have_requires_exactly_four_payload_bytes() {
    for length in 0..=3usize {
        assert_eq!(
            decode(&frame((1 + length) as u32, &vec![HAVE; 1 + length])),
            Err(MessageError::WrongPayloadLength {
                id: HAVE,
                found: 1 + length,
                expected: 5,
            }),
            "length {length}"
        );
    }
}

#[test]
fn request_and_cancel_require_twelve_payload_bytes() {
    for id in [REQUEST, CANCEL] {
        for length in 0..=11usize {
            let mut payload = vec![id];
            payload.resize(1 + length, 0);
            assert_eq!(
                decode(&frame((1 + length) as u32, &payload)),
                Err(MessageError::WrongPayloadLength {
                    id,
                    found: 1 + length,
                    expected: 13,
                }),
                "id {id}, length {length}"
            );
        }
    }
}

#[test]
fn block_length_must_be_nonzero_and_at_most_16_kib() {
    for id in [REQUEST, CANCEL] {
        for length in [0u32, MAX_BLOCK_BYTES as u32 + 1, u32::MAX] {
            let body = block_body(1, 0, length);
            let bytes = frame(body.len() as u32, &body);
            assert_eq!(
                decode(&bytes),
                Err(MessageError::BlockLength { length }),
                "id {id}, length {length}"
            );
        }
    }
}

#[test]
fn block_lengths_do_not_need_to_be_powers_of_two() {
    for length in [1u32, 3, 1000, 12_345, MAX_BLOCK_BYTES as u32] {
        let body = block_body(2, 0, length);
        let bytes = frame(body.len() as u32, &body);
        assert_eq!(
            decode(&bytes),
            Ok((
                Message::Request {
                    piece: 2,
                    begin: 0,
                    length,
                },
                bytes.len()
            ))
        );
    }
}

#[test]
fn a_block_range_that_overflows_is_rejected() {
    for id in [REQUEST, CANCEL] {
        let body = block_body(0, u32::MAX, 1);
        let bytes = frame(body.len() as u32, &body);
        assert_eq!(
            decode(&bytes),
            Err(MessageError::BlockRange {
                begin: u32::MAX,
                length: 1,
            }),
            "id {id}"
        );
    }

    let body = block_body(0, u32::MAX - 9, 9);
    assert_eq!(
        decode(&frame(body.len() as u32, &body)),
        Ok((
            Message::Request {
                piece: 0,
                begin: u32::MAX - 9,
                length: 9,
            },
            body.len() + 4
        ))
    );
}

#[test]
fn piece_requires_the_eight_byte_header() {
    for length in 0..=7usize {
        let mut payload = vec![PIECE];
        payload.resize(1 + length, 0);
        assert_eq!(
            decode(&frame((1 + length) as u32, &payload)),
            Err(MessageError::WrongPayloadLength {
                id: PIECE,
                found: 1 + length,
                expected: 1 + 8,
            }),
            "length {length}"
        );
    }
}

#[test]
fn piece_block_length_must_be_nonzero_and_at_most_16_kib() {
    let mut body = vec![PIECE];
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        decode(&frame(body.len() as u32, &body)),
        Err(MessageError::BlockLength { length: 0 })
    );

    let mut oversized = body.clone();
    oversized.resize(9 + MAX_BLOCK_BYTES + 1, 0);
    assert_eq!(
        decode(&frame(oversized.len() as u32, &oversized)),
        Err(MessageError::BlockLength {
            length: MAX_BLOCK_BYTES as u32 + 1,
        })
    );
}

#[test]
fn piece_block_ranges_that_overflow_are_rejected() {
    let mut body = vec![PIECE];
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&u32::MAX.to_be_bytes());
    body.push(0xAA);
    assert_eq!(
        decode(&frame(body.len() as u32, &body)),
        Err(MessageError::BlockRange {
            begin: u32::MAX,
            length: 1,
        })
    );
}

#[test]
fn bitfield_bytes_are_not_length_checked_here() {
    for length in [0usize, 1, 3, 1024] {
        let mut payload = vec![BITFIELD];
        payload.resize(1 + length, 0x5A);
        let bytes = frame((1 + length) as u32, &payload);
        assert_eq!(
            decode(&bytes),
            Ok((
                Message::Bitfield {
                    bytes: vec![0x5A; length],
                },
                bytes.len()
            )),
            "length {length}"
        );
    }
}

#[test]
fn encoding_rejects_an_oversized_bitfield() {
    let message = Message::Bitfield {
        bytes: vec![0; MAX_FRAME_BYTES],
    };
    assert_eq!(
        Message::encode(&message),
        Err(MessageError::FrameTooLong {
            length: MAX_FRAME_BYTES as u32 + 1,
        })
    );

    let largest = Message::Bitfield {
        bytes: vec![0; MAX_FRAME_BYTES - 1],
    };
    assert_eq!(encode(&largest).len(), MAX_FRAME_BYTES + 4);
}

#[test]
fn encoding_rejects_invalid_blocks() {
    for block in [vec![], vec![0u8; MAX_BLOCK_BYTES + 1]] {
        let expected = block.len() as u32;
        assert_eq!(
            Message::encode(&Message::Piece {
                piece: 0,
                begin: 0,
                block,
            }),
            Err(MessageError::BlockLength { length: expected })
        );
    }

    assert_eq!(
        Message::encode(&Message::Request {
            piece: 0,
            begin: u32::MAX,
            length: 1,
        }),
        Err(MessageError::BlockRange {
            begin: u32::MAX,
            length: 1,
        })
    );
}

#[test]
fn every_message_variant_round_trips() {
    let messages = [
        Message::KeepAlive,
        Message::Choke,
        Message::Unchoke,
        Message::Interested,
        Message::NotInterested,
        Message::Have { piece: 9 },
        Message::Bitfield {
            bytes: vec![0b1000_0001],
        },
        Message::Request {
            piece: 1,
            begin: 2,
            length: 3,
        },
        Message::Piece {
            piece: 4,
            begin: 5,
            block: vec![6, 7, 8],
        },
        Message::Cancel {
            piece: 7,
            begin: 8,
            length: 9,
        },
    ];
    for message in messages {
        let bytes = encode(&message);
        assert_eq!(decode(&bytes), Ok((message, bytes.len())));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn decode_never_panics_and_consumes_the_declared_frame(
        bytes in prop::collection::vec(any::<u8>(), 0..=64),
    ) {
        match Message::decode(&bytes) {
            Ok((message, consumed)) => {
                let declared =
                    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                prop_assert_eq!(consumed, 4 + declared as usize);
                prop_assert!(consumed <= bytes.len());
                let reencoded = Message::encode(&message).expect("decoded message encodes");
                prop_assert_eq!(reencoded.as_slice(), &bytes[..consumed]);
            }
            Err(MessageError::Incomplete { needed }) => {
                prop_assert!(bytes.len() < needed);
            }
            Err(MessageError::FrameTooLong { length }) => {
                prop_assert!(length > MAX_FRAME_BYTES as u32);
            }
            Err(_) => {
                prop_assert!(bytes.len() >= 4);
            }
        }
    }

    #[test]
    fn piece_messages_round_trip(
        piece in any::<u32>(),
        begin in any::<u32>(),
        block in prop::collection::vec(any::<u8>(), 1..=64),
    ) {
        // Only blocks whose range does not overflow are encodable.
        prop_assume!(begin.checked_add(block.len() as u32).is_some());
        let message = Message::Piece { piece, begin, block };
        let bytes = Message::encode(&message).expect("encodable piece");
        prop_assert_eq!(Message::decode(&bytes), Ok((message, bytes.len())));
    }

    #[test]
    fn request_validation_matches_the_length_rules(
        piece in any::<u32>(),
        begin in any::<u32>(),
        length in any::<u32>(),
    ) {
        let body = block_body(piece, begin, length);
        let bytes = frame(body.len() as u32, &body);
        let valid = (1..=MAX_BLOCK_BYTES as u32).contains(&length)
            && begin.checked_add(length).is_some();
        match Message::decode(&bytes) {
            Ok((message, _)) => {
                prop_assert!(valid);
                prop_assert_eq!(message, Message::Request { piece, begin, length });
            }
            Err(_) => prop_assert!(!valid),
        }
    }
}
