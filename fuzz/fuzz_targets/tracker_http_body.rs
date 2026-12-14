#![no_main]

//! Fuzzes the HTTP response body decoder.
//!
//! Arbitrary bytes are decoded under all three framings and replayed at
//! several split points; a structured chunked body built from the same input
//! must round-trip.
//!
//! Invariants checked:
//! - no panic for any framing or split point;
//! - a decoded body never exceeds the 1 MiB cap;
//! - a split feed and a single feed produce the same outcome;
//! - only `MalformedResponse` and `TooLarge` are returned;
//! - a chunked encoding of a payload decodes back to that payload.

use libfuzzer_sys::fuzz_target;

use bt_engine::tracker::http::body::BodyDecoder;
use bt_engine::tracker::http::head::Framing;
use bt_engine::tracker::{MAX_RESPONSE_BYTES, TrackerError};

/// Decodes with one split size, including the clean EOF.
fn decode(framing: Framing, data: &[u8], split: usize) -> Result<Vec<u8>, TrackerError> {
    let mut decoder = BodyDecoder::new(framing)?;
    for piece in data.chunks(split.max(1)) {
        decoder.push(piece)?;
    }
    decoder.finish()?;
    assert!(decoder.is_complete(), "finish left the decoder incomplete");
    Ok(decoder.into_body())
}

fn check_outcome(framing: Framing, data: &[u8]) {
    let at_once = decode(framing, data, data.len().max(1));
    for split in [1, 2, 3, 7, 64] {
        let split_outcome = decode(framing, data, split);
        assert_eq!(
            at_once, split_outcome,
            "split {split} changed the outcome for {framing:?}"
        );
    }

    match at_once {
        Ok(body) => assert!(body.len() <= MAX_RESPONSE_BYTES, "body above the cap"),
        Err(error) => assert!(
            matches!(
                error,
                TrackerError::MalformedResponse | TrackerError::TooLarge
            ),
            "unexpected body error: {error:?}"
        ),
    }
}

fn check_raw(data: &[u8]) {
    let length = usize::from(data.first().copied().unwrap_or(0)) % (data.len() + 1);
    check_outcome(Framing::Length(length), data);
    check_outcome(Framing::Chunked, data);
    check_outcome(Framing::Close, data);
}

/// Encodes `payload` as a chunked body with variable chunk sizes.
fn encode_chunked(payload: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut rest = payload;
    let mut index = 0;
    while !rest.is_empty() {
        let selector = usize::from(payload[index % payload.len()]);
        let size = (selector % 13 + 1).min(rest.len());
        encoded.extend_from_slice(format!("{size:x}\r\n").as_bytes());
        encoded.extend_from_slice(rest.get(..size).unwrap_or_default());
        encoded.extend_from_slice(b"\r\n");
        rest = rest.get(size..).unwrap_or_default();
        index += 1;
    }
    encoded.extend_from_slice(b"0\r\n\r\n");
    encoded
}

fn check_round_trip(data: &[u8]) {
    let encoded = encode_chunked(data);
    let decoded = decode(Framing::Chunked, &encoded, data.len().min(7).max(1))
        .expect("structured chunked body decodes");
    assert_eq!(decoded, data, "chunked round-trip changed the payload");

    let decoded = decode(Framing::Chunked, &encoded, encoded.len().max(1))
        .expect("structured chunked body decodes at once");
    assert_eq!(decoded, data, "single-feed round-trip changed the payload");
}

fn check_caps() {
    assert_eq!(
        BodyDecoder::new(Framing::Length(MAX_RESPONSE_BYTES + 1)).unwrap_err(),
        TrackerError::TooLarge
    );
}

fuzz_target!(|data: &[u8]| {
    check_raw(data);
    check_round_trip(data);
    check_caps();
});
