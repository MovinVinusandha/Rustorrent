use crate::tracker::http::head::Framing;
use crate::tracker::{MAX_RESPONSE_BYTES, TrackerError};

use super::{BodyDecoder, MAX_CHUNK_SIZE_LINE_BYTES, MAX_TRAILER_BYTES};

fn decoder(framing: Framing) -> BodyDecoder {
    BodyDecoder::new(framing).expect("framing is within the cap")
}

fn feed(framing: Framing, pieces: &[&[u8]], finish: bool) -> Result<Vec<u8>, TrackerError> {
    let mut decoder = decoder(framing);
    for piece in pieces {
        decoder.push(piece)?;
    }
    if finish {
        decoder.finish()?;
    }
    Ok(decoder.into_body())
}

fn chunked(body: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    for chunk in body.chunks(3) {
        encoded.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        encoded.extend_from_slice(chunk);
        encoded.extend_from_slice(b"\r\n");
    }
    encoded.extend_from_slice(b"0\r\n\r\n");
    encoded
}

#[test]
fn a_content_length_body_is_exact() {
    let mut decoder = decoder(Framing::Length(5));
    decoder.push(b"He").expect("partial body");
    assert!(!decoder.is_complete());
    assert_eq!(decoder.body(), b"He");

    decoder.push(b"lloextra").expect("rest and extra");
    assert!(decoder.is_complete());
    assert_eq!(decoder.into_body(), b"Hello");
}

#[test]
fn a_zero_length_body_is_complete_immediately() {
    let mut decoder = decoder(Framing::Length(0));
    assert!(decoder.is_complete());
    decoder.finish().expect("no body");
    assert!(decoder.body().is_empty());
}

#[test]
fn an_early_eof_with_a_content_length_is_malformed() {
    let mut decoder = decoder(Framing::Length(5));
    decoder.push(b"He").expect("partial body");
    assert_eq!(
        decoder.finish().unwrap_err(),
        TrackerError::MalformedResponse
    );
    assert!(!decoder.is_complete());
}

#[test]
fn a_close_body_finishes_only_on_a_clean_eof() {
    let mut decoder = decoder(Framing::Close);
    decoder.push(b"abc").expect("partial body");
    assert!(!decoder.is_complete());

    decoder.finish().expect("clean EOF");
    assert!(decoder.is_complete());
    assert_eq!(decoder.into_body(), b"abc");
}

#[test]
fn a_close_body_is_capped() {
    let exact = vec![b'a'; MAX_RESPONSE_BYTES];
    let mut decoder = BodyDecoder::new(Framing::Close).expect("decoder");
    decoder.push(&exact).expect("exactly the cap");
    decoder.finish().expect("clean EOF");
    assert_eq!(decoder.body().len(), MAX_RESPONSE_BYTES);

    let mut decoder = BodyDecoder::new(Framing::Close).expect("decoder");
    assert_eq!(
        decoder
            .push(&vec![b'a'; MAX_RESPONSE_BYTES + 1])
            .unwrap_err(),
        TrackerError::TooLarge
    );
}

#[test]
fn a_truncated_chunked_body_is_malformed_on_finish() {
    let mut decoder = decoder(Framing::Chunked);
    decoder
        .push(b"4\r\nWiki\r\n5\r\npe")
        .expect("partial chunks");
    assert_eq!(
        decoder.finish().unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn decodes_a_chunked_body_split_across_reads() {
    let encoded = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
    let mut decoder = decoder(Framing::Chunked);
    for byte in encoded {
        decoder.push(std::slice::from_ref(byte)).expect("one byte");
    }
    decoder.finish().expect("complete body");
    assert!(decoder.is_complete());
    assert_eq!(decoder.into_body(), b"Wikipedia");
}

#[test]
fn decodes_many_chunks_and_uppercase_hex() {
    let body = (0..=255u8).collect::<Vec<_>>();
    let mut encoded = Vec::new();
    for chunk in body.chunks(17) {
        encoded.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
        encoded.extend_from_slice(chunk);
        encoded.extend_from_slice(b"\r\n");
    }
    encoded.extend_from_slice(b"0\r\n\r\n");

    assert_eq!(feed(Framing::Chunked, &[&encoded], true), Ok(body));
}

#[test]
fn an_empty_chunked_body_is_complete() {
    assert_eq!(
        feed(Framing::Chunked, &[b"0\r\n\r\n"], true),
        Ok(Vec::new())
    );
}

#[test]
fn chunk_extensions_are_ignored() {
    let encoded = b"4;name=value;other\r\nWiki\r\n0;last\r\n\r\n";
    assert_eq!(
        feed(Framing::Chunked, &[encoded], true),
        Ok(b"Wiki".to_vec())
    );
}

#[test]
fn an_invalid_chunk_extension_is_malformed() {
    for encoded in [
        &b"4 junk\r\nWiki\r\n0\r\n\r\n"[..],
        &b"4;\x01bad\r\nWiki\r\n0\r\n\r\n"[..],
    ] {
        assert_eq!(
            feed(Framing::Chunked, &[encoded], true).unwrap_err(),
            TrackerError::MalformedResponse,
            "extension in {encoded:?}"
        );
    }
}

#[test]
fn the_chunk_size_line_is_capped() {
    let mut accepted = vec![b'0'; MAX_CHUNK_SIZE_LINE_BYTES - 1];
    accepted.push(b'1');
    accepted.extend_from_slice(b"\r\nX\r\n0\r\n\r\n");
    assert_eq!(
        feed(Framing::Chunked, &[&accepted], true),
        Ok(b"X".to_vec()),
        "1024 bytes of hex digits are accepted"
    );

    let mut rejected = vec![b'0'; MAX_CHUNK_SIZE_LINE_BYTES];
    rejected.push(b'1');
    rejected.extend_from_slice(b"\r\nX\r\n0\r\n\r\n");
    assert_eq!(
        feed(Framing::Chunked, &[&rejected], true).unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn invalid_chunk_sizes_are_malformed() {
    for encoded in [
        &b"\r\n\r\n"[..],
        &b" 4\r\nWiki\r\n0\r\n\r\n"[..],
        &b"+4\r\nWiki\r\n0\r\n\r\n"[..],
        &b"0x4\r\nWiki\r\n0\r\n\r\n"[..],
        &b"4g\r\nWiki\r\n0\r\n\r\n"[..],
    ] {
        assert_eq!(
            feed(Framing::Chunked, &[encoded], true).unwrap_err(),
            TrackerError::MalformedResponse,
            "size line in {encoded:?}"
        );
    }
}

#[test]
fn chunk_data_must_be_followed_by_crlf() {
    let encoded = b"4\r\nWikiXX0\r\n\r\n";
    assert_eq!(
        feed(Framing::Chunked, &[encoded], true).unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn a_chunked_body_over_the_cap_is_too_large() {
    let encoded = format!("{:x}\r\n", MAX_RESPONSE_BYTES + 1);
    assert_eq!(
        feed(Framing::Chunked, &[encoded.as_bytes()], true).unwrap_err(),
        TrackerError::TooLarge
    );
}

#[test]
fn a_body_that_grows_past_the_cap_is_too_large() {
    let mut input = Vec::new();
    for _ in 0..16 {
        // 0x10000 = 64 KiB, so sixteen chunks are exactly 1 MiB.
        input.extend_from_slice(b"10000\r\n");
        input.extend_from_slice(&vec![b'a'; 64 * 1024]);
        input.extend_from_slice(b"\r\n");
    }
    let mut decoder = decoder(Framing::Chunked);
    decoder.push(&input).expect("exactly 1 MiB in chunks");

    let mut extra = b"10000\r\n".to_vec();
    extra.extend_from_slice(&[b'a'; 64 * 1024]);
    extra.extend_from_slice(b"\r\n");
    assert_eq!(decoder.push(&extra).unwrap_err(), TrackerError::TooLarge);
}

#[test]
fn trailers_are_ignored() {
    let encoded = b"4\r\nWiki\r\n0\r\nX-Trailer: one\r\nX-Other: two\r\n\r\n";
    assert_eq!(
        feed(Framing::Chunked, &[encoded], true),
        Ok(b"Wiki".to_vec())
    );
}

#[test]
fn the_trailer_section_is_capped() {
    let content = MAX_TRAILER_BYTES - "X-Pad: ".len() - 4;
    let exact = format!("0\r\nX-Pad: {}\r\n\r\n", "a".repeat(content));
    assert_eq!(
        feed(Framing::Chunked, &[exact.as_bytes()], true),
        Ok(Vec::new()),
        "the cap is inclusive"
    );

    let over = format!("0\r\nX-Pad: {}\r\n\r\n", "a".repeat(content + 1));
    assert_eq!(
        feed(Framing::Chunked, &[over.as_bytes()], true).unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn feeding_patterns_agree() {
    let body = b"chunked bodies must survive arbitrary split points".repeat(20);
    let encoded = chunked(&body);

    let at_once = feed(Framing::Chunked, &[&encoded], true).expect("one feed");
    assert_eq!(at_once, body);

    for split in [1, 2, 3, 5, 7, 11, 64] {
        let pieces = encoded
            .chunks(split)
            .map(|chunk| chunk.to_vec())
            .collect::<Vec<_>>();
        let refs = pieces.iter().map(Vec::as_slice).collect::<Vec<_>>();
        assert_eq!(
            feed(Framing::Chunked, &refs, true).expect("split feed"),
            body,
            "split {split}"
        );
    }
}

#[test]
fn a_failure_is_sticky() {
    let mut decoder = decoder(Framing::Chunked);
    assert_eq!(
        decoder.push(b"nope\r\n").unwrap_err(),
        TrackerError::MalformedResponse
    );
    assert_eq!(
        decoder.push(b"0\r\n\r\n").unwrap_err(),
        TrackerError::MalformedResponse
    );
    assert_eq!(
        decoder.finish().unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn a_declared_length_above_the_cap_is_too_large() {
    assert_eq!(
        BodyDecoder::new(Framing::Length(MAX_RESPONSE_BYTES + 1)).unwrap_err(),
        TrackerError::TooLarge
    );
}
