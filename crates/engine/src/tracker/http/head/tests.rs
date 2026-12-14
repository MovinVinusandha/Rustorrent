use crate::tracker::TrackerError;

use super::{
    Framing, MAX_HEAD_BYTES, MAX_HEADER_LINE_BYTES, MAX_HEADER_LINES, MAX_LOCATION_BYTES,
    StatusClass, parse,
};

fn head(text: &str) -> Result<super::Head, TrackerError> {
    parse(text.as_bytes()).map(|(head, _)| head)
}

fn status(text: &str) -> Result<u16, TrackerError> {
    head(text).map(|head| head.status)
}

#[test]
fn parses_a_minimal_response() {
    let bytes = b"HTTP/1.1 200 OK\r\n\r\n";
    let (head, consumed) = parse(bytes).expect("minimal head");

    assert_eq!(consumed, bytes.len());
    assert_eq!(head.status, 200);
    assert_eq!(head.class, StatusClass::Success);
    assert_eq!(head.framing, Framing::Close);
    assert!(head.location.is_none());
}

#[test]
fn the_body_starts_after_the_consumed_head() {
    let bytes = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc";
    let (head, consumed) = parse(bytes).expect("head");

    assert_eq!(head.framing, Framing::Length(3));
    assert_eq!(&bytes[consumed..], b"abc");
}

#[test]
fn http_1_0_is_accepted_and_other_versions_are_rejected() {
    assert_eq!(status("HTTP/1.0 200 OK\r\n\r\n"), Ok(200));
    for version in ["HTTP/1.2", "HTTP/2", "HTTP/2.0", "http/1.1", "HTTP/1"] {
        let text = format!("{version} 200 OK\r\n\r\n");
        assert_eq!(
            status(&text),
            Err(TrackerError::MalformedResponse),
            "version {version}"
        );
    }
}

#[test]
fn the_status_line_needs_three_digits_and_a_reason_separator() {
    assert_eq!(status("HTTP/1.1 404 Not Found\r\n\r\n"), Ok(404));
    for line in [
        "HTTP/1.1 20 OK",
        "HTTP/1.1 2000 OK",
        "HTTP/1.1 2x0 OK",
        "HTTP/1.1 099 Strange",
        "HTTP/1.1 200",
        "HTTP/1.1",
        "HTTP/1.1  200 OK",
    ] {
        let text = format!("{line}\r\n\r\n");
        assert_eq!(
            status(&text),
            Err(TrackerError::MalformedResponse),
            "status line {line:?}"
        );
    }
    assert_eq!(status("HTTP/1.1 200 \r\n\r\n"), Ok(200));
}

#[test]
fn classifies_every_status() {
    let redirects = [301, 302, 303, 307, 308];
    let success = "HTTP/1.1 200 OK\r\n\r\n";
    assert_eq!(head(success).expect("head").class, StatusClass::Success);
    for code in redirects {
        let text = format!("HTTP/1.1 {code} Moved\r\nLocation: /next\r\n\r\n");
        assert_eq!(head(&text).expect("head").class, StatusClass::Redirect);
    }
    for code in [201, 204, 300, 304, 305, 306, 309, 404, 500, 999] {
        let text = format!("HTTP/1.1 {code} Other\r\n\r\n");
        assert_eq!(
            head(&text).expect("head").class,
            StatusClass::Terminal,
            "status {code}"
        );
    }
}

#[test]
fn a_redirect_without_a_location_is_malformed() {
    for code in [301, 302, 303, 307, 308] {
        let text = format!("HTTP/1.1 {code} Moved\r\n\r\n");
        assert_eq!(
            head(&text).unwrap_err(),
            TrackerError::MalformedResponse,
            "status {code}"
        );
    }
}

#[test]
fn parses_content_length() {
    let head = head("HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\n").expect("head");
    assert_eq!(head.framing, Framing::Length(1_048_576));
}

#[test]
fn duplicate_identical_content_length_is_accepted_and_differing_is_rejected() {
    let same = "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nContent-Length: 12\r\n\r\n";
    assert_eq!(
        head(same).expect("identical duplicates").framing,
        Framing::Length(12)
    );

    let different = "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nContent-Length: 13\r\n\r\n";
    assert_eq!(head(different), Err(TrackerError::MalformedResponse));

    let spelled = "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nContent-Length: 012\r\n\r\n";
    assert_eq!(
        head(spelled),
        Err(TrackerError::MalformedResponse),
        "values must be identical, not merely equal"
    );
}

#[test]
fn a_content_length_above_the_body_cap_is_too_large() {
    let text = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        crate::tracker::MAX_RESPONSE_BYTES + 1
    );
    assert_eq!(head(&text), Err(TrackerError::TooLarge));

    let overflowing = "HTTP/1.1 200 OK\r\nContent-Length: 999999999999999999999999\r\n\r\n";
    assert_eq!(head(overflowing), Err(TrackerError::TooLarge));
}

#[test]
fn rejected_content_length_forms() {
    for value in ["", "+1", "-1", "1,1", "0x10"] {
        let text = format!("HTTP/1.1 200 OK\r\nContent-Length: {value}\r\n\r\n");
        assert_eq!(
            head(&text).unwrap_err(),
            TrackerError::MalformedResponse,
            "value {value:?}"
        );
    }
}

#[test]
fn content_length_ows_is_trimmed() {
    let text = "HTTP/1.1 200 OK\r\nContent-Length: \t 12 \t\r\n\r\n";
    assert_eq!(head(text).expect("head").framing, Framing::Length(12));
}

#[test]
fn chunked_transfer_encoding_is_case_insensitive() {
    let text = "HTTP/1.1 200 OK\r\nTransfer-Encoding: CHUNKED\r\n\r\n";
    assert_eq!(head(text).expect("chunked").framing, Framing::Chunked);
}

#[test]
fn both_framing_headers_are_rejected() {
    let text = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Length: 1\r\n",
        "Transfer-Encoding: chunked\r\n\r\n"
    );
    assert_eq!(head(text), Err(TrackerError::MalformedResponse));
}

#[test]
fn a_non_chunked_transfer_coding_is_rejected() {
    for value in ["gzip", "chunked, gzip", "identity", ""] {
        let text = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: {value}\r\n\r\n");
        assert_eq!(
            head(&text).unwrap_err(),
            TrackerError::MalformedResponse,
            "coding {value:?}"
        );
    }
}

#[test]
fn duplicate_transfer_encoding_is_rejected() {
    let text = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Transfer-Encoding: chunked\r\n\r\n"
    );
    assert_eq!(head(text), Err(TrackerError::MalformedResponse));
}

#[test]
fn content_encoding_must_be_identity() {
    assert!(head("HTTP/1.1 200 OK\r\nContent-Encoding: IDENTITY\r\n\r\n").is_ok());
    for value in ["gzip", "br", "identity, gzip"] {
        let text = format!("HTTP/1.1 200 OK\r\nContent-Encoding: {value}\r\n\r\n");
        assert_eq!(
            head(&text).unwrap_err(),
            TrackerError::MalformedResponse,
            "coding {value:?}"
        );
    }
}

#[test]
fn location_is_retained_raw_and_capped() {
    let passkey = format!(
        "https://tracker.example/announce?passkey={}",
        "a".repeat(64)
    );
    let text = format!("HTTP/1.1 301 Moved\r\nLocation: {passkey}\r\n\r\n");
    let head = head(&text).expect("redirect");
    assert_eq!(head.location.as_deref(), Some(passkey.as_bytes()));

    let accepted = format!(
        "HTTP/1.1 301 Moved\r\nLocation: {}\r\n\r\n",
        "/".repeat(MAX_LOCATION_BYTES)
    );
    assert!(parse(accepted.as_bytes()).is_ok(), "cap is inclusive");

    let rejected = format!(
        "HTTP/1.1 301 Moved\r\nLocation: {}\r\n\r\n",
        "/".repeat(MAX_LOCATION_BYTES + 1)
    );
    assert_eq!(
        parse(rejected.as_bytes()).unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn duplicate_location_is_rejected() {
    let text = concat!(
        "HTTP/1.1 302 Found\r\n",
        "Location: /a\r\n",
        "Location: /b\r\n\r\n"
    );
    assert_eq!(head(text), Err(TrackerError::MalformedResponse));
}

#[test]
fn location_may_hold_non_utf8_bytes() {
    let mut text = b"HTTP/1.1 301 Moved\r\nLocation: /".to_vec();
    text.push(0xFF);
    text.extend_from_slice(b"\r\n\r\n");

    let (head, _) = parse(&text).expect("raw location");
    assert_eq!(head.location.as_deref(), Some(&b"/\xFF"[..]));
}

#[test]
fn debug_never_shows_the_location() {
    let secret = "SECRET-PASSKEY-1234";
    let text = format!("HTTP/1.1 301 Moved\r\nLocation: /announce?passkey={secret}\r\n\r\n");
    let head = head(&text).expect("redirect");
    let debug = format!("{head:?}");

    assert!(!debug.contains(secret), "{debug}");
    assert!(
        debug.contains("Some("),
        "the location length is shown: {debug}"
    );
}

#[test]
fn header_names_are_validated() {
    for line in ["Bad Name: x", ": x", "Name : x", "Na(me): x", "Na me: x"] {
        let text = format!("HTTP/1.1 200 OK\r\n{line}\r\n\r\n");
        assert_eq!(
            head(&text).unwrap_err(),
            TrackerError::MalformedResponse,
            "header line {line:?}"
        );
    }
    assert!(head("HTTP/1.1 200 OK\r\nX-Test_1: value\r\n\r\n").is_ok());
}

#[test]
fn obs_fold_nul_and_control_bytes_in_values_are_rejected() {
    for line in [" X-Folded: value", "\tX-Folded: value"] {
        let text = format!("HTTP/1.1 200 OK\r\n{line}\r\n\r\n");
        assert_eq!(
            head(&text).unwrap_err(),
            TrackerError::MalformedResponse,
            "obs-fold {line:?}"
        );
    }

    let nul = b"HTTP/1.1 200 OK\r\nX-Test: a\0b\r\n\r\n";
    assert_eq!(parse(nul).unwrap_err(), TrackerError::MalformedResponse);

    let lone_cr = b"HTTP/1.1 200 OK\r\nX-Test: a\rb\r\n\r\n";
    assert_eq!(parse(lone_cr).unwrap_err(), TrackerError::MalformedResponse);

    let lone_lf = b"HTTP/1.1 200 OK\r\nX-Test: a\nb\r\n\r\n";
    assert_eq!(parse(lone_lf).unwrap_err(), TrackerError::MalformedResponse);
}

#[test]
fn unknown_headers_are_ignored() {
    let text = b"HTTP/1.1 200 OK\r\nServer: hidden\r\nDate: Tue, 01 Jan 2030 00:00:00 GMT\r\nX-Anything: \xff\x00 is rejected\r\n\r\n";
    assert_eq!(
        parse(text).unwrap_err(),
        TrackerError::MalformedResponse,
        "the NUL is rejected even though the header is unknown"
    );

    let text = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Server: hidden\r\n",
        "Date: Tue, 01 Jan 2030 00:00:00 GMT\r\n",
        "X-Anything: value\r\n\r\n"
    );
    assert!(parse(text.as_bytes()).is_ok());
}

#[test]
fn a_bare_lf_is_not_a_line_terminator() {
    assert_eq!(
        parse(b"HTTP/1.1 200 OK\n\n").unwrap_err(),
        TrackerError::MalformedResponse
    );
    assert_eq!(
        parse(b"HTTP/1.1 200 OK\r\nContent-Length: 1\n\r\n").unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn an_oversized_head_is_too_large() {
    let mut text = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
    text.resize(MAX_HEAD_BYTES + 1, b'a');
    text.extend_from_slice(b"\r\n\r\n");
    assert_eq!(parse(&text).unwrap_err(), TrackerError::TooLarge);

    let mut unterminated = b"HTTP/1.1 200 OK\r\n".to_vec();
    unterminated.resize(MAX_HEAD_BYTES + 1, b'a');
    assert_eq!(parse(&unterminated).unwrap_err(), TrackerError::TooLarge);
}

#[test]
fn a_long_header_line_is_malformed() {
    let prefix = b"X-Pad: ";
    let exact = MAX_HEADER_LINE_BYTES - prefix.len();
    let accepted = format!("HTTP/1.1 200 OK\r\nX-Pad: {}\r\n\r\n", "a".repeat(exact));
    assert!(parse(accepted.as_bytes()).is_ok(), "8 KiB line is accepted");

    let rejected = format!(
        "HTTP/1.1 200 OK\r\nX-Pad: {}\r\n\r\n",
        "a".repeat(exact + 1)
    );
    assert_eq!(
        parse(rejected.as_bytes()).unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn the_header_line_count_is_capped() {
    let mut accepted = String::from("HTTP/1.1 200 OK\r\n");
    for index in 0..MAX_HEADER_LINES {
        accepted.push_str(&format!("X-{index}: v\r\n"));
    }
    accepted.push_str("\r\n");
    assert!(parse(accepted.as_bytes()).is_ok(), "100 header lines");

    let mut rejected = String::from("HTTP/1.1 200 OK\r\n");
    for index in 0..=MAX_HEADER_LINES {
        rejected.push_str(&format!("X-{index}: v\r\n"));
    }
    rejected.push_str("\r\n");
    assert_eq!(
        parse(rejected.as_bytes()).unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[test]
fn a_missing_terminator_is_malformed() {
    assert_eq!(
        parse(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n").unwrap_err(),
        TrackerError::MalformedResponse
    );
    assert_eq!(parse(b"").unwrap_err(), TrackerError::MalformedResponse);
}
