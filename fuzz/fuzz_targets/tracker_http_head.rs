#![no_main]

//! Fuzzes the HTTP response head parser.
//!
//! Arbitrary bytes reach `parse` directly; a structured redirect head built
//! from the same input checks that framing, classification and location
//! retention stay bounded and that diagnostics never print the location.
//!
//! Invariants checked:
//! - a successful parse consumes at most the input and ends at `CRLF CRLF`;
//! - the status is three digits and its class matches the table;
//! - `Content-Length` never exceeds the body cap and `Location` the header cap;
//! - `Debug` prints only the location length, never its bytes.

use libfuzzer_sys::fuzz_target;

use bt_engine::tracker::http::head::{
    Framing, MAX_LOCATION_BYTES, StatusClass, parse,
};
use bt_engine::tracker::{MAX_RESPONSE_BYTES, TrackerError};

/// Marker embedded in every structured location; diagnostics must hide it.
const SECRET: &str = "SECRET-PASSKEY-1234";

fn classify(status: u16) -> StatusClass {
    match status {
        200 => StatusClass::Success,
        301 | 302 | 303 | 307 | 308 => StatusClass::Redirect,
        _ => StatusClass::Terminal,
    }
}

fn check_raw(data: &[u8]) {
    match parse(data) {
        Ok((head, consumed)) => {
            assert!(consumed <= data.len(), "consumed past the input");
            assert!(consumed >= 4, "consumed less than the terminator");
            assert!(
                data.get(consumed.saturating_sub(4)..consumed) == Some(b"\r\n\r\n"),
                "consumed does not end at the head terminator"
            );
            assert!((100..=999).contains(&head.status), "status outside 3 digits");
            assert_eq!(head.class, classify(head.status), "status class mismatch");
            if let Framing::Length(length) = head.framing {
                assert!(length <= MAX_RESPONSE_BYTES, "length above the body cap");
            }
            if let Some(location) = &head.location {
                assert!(location.len() <= MAX_LOCATION_BYTES, "location above cap");
            }
            assert!(!format!("{head:?}").contains(SECRET));
        }
        Err(error) => assert!(
            matches!(
                error,
                TrackerError::MalformedResponse | TrackerError::TooLarge
            ),
            "unexpected parser error: {error:?}"
        ),
    }
}

/// Builds a printable location of at most the cap, prefixed with the marker.
fn location(data: &[u8]) -> Vec<u8> {
    let mut location = Vec::with_capacity(MAX_LOCATION_BYTES);
    location.push(b'/');
    location.extend_from_slice(SECRET.as_bytes());
    for &byte in data {
        if location.len() >= MAX_LOCATION_BYTES {
            break;
        }
        if byte.is_ascii_graphic() {
            location.push(byte);
        }
    }
    location
}

fn check_redirect(data: &[u8]) {
    let location = location(data);
    let mut text = b"HTTP/1.1 302 Found\r\nLocation: ".to_vec();
    text.extend_from_slice(&location);
    text.extend_from_slice(b"\r\n\r\n");

    let (head, consumed) = parse(&text).expect("structured redirect parses");
    assert_eq!(consumed, text.len());
    assert_eq!(head.class, StatusClass::Redirect);
    assert_eq!(head.location.as_deref(), Some(location.as_slice()));
    let debug = format!("{head:?}");
    assert!(!debug.contains(SECRET), "Debug leaked the location");
    assert!(!debug.contains("passkey"), "Debug leaked the location");
}

fn check_framing(data: &[u8]) {
    let selector = data.first().copied().unwrap_or(0) % 4;
    let (text, expected) = match selector {
        0 => (
            b"HTTP/1.1 200 OK\r\n\r\n".to_vec(),
            StatusClass::Success,
        ),
        1 => {
            let length = u16::from(data.get(1).copied().unwrap_or(0));
            (
                format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n").into_bytes(),
                StatusClass::Success,
            )
        }
        2 => (
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            StatusClass::Success,
        ),
        _ => (
            b"HTTP/1.0 404 Missing\r\n\r\n".to_vec(),
            StatusClass::Terminal,
        ),
    };

    let (head, consumed) = parse(&text).expect("structured framing parses");
    assert_eq!(consumed, text.len());
    assert_eq!(head.class, expected);

    let framing_matches = matches!(
        (selector, head.framing),
        (0 | 3, Framing::Close)
            | (1, Framing::Length(_))
            | (2, Framing::Chunked)
    );
    assert!(framing_matches, "unexpected framing for selector {selector}");
}

fuzz_target!(|data: &[u8]| {
    check_raw(data);
    check_redirect(data);
    check_framing(data);
});
