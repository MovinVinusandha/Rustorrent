use crate::metainfo::InfoHash;
use crate::tracker::{
    AnnounceEvent, AnnounceRequest, AnnounceStats, RedirectPolicy, TrackerId, TrackerUrl,
};

use super::encode;

fn url(text: &str) -> TrackerUrl {
    TrackerUrl::parse(text).expect("test URL parses")
}

fn hash() -> InfoHash {
    let mut bytes = [0u8; 20];
    bytes[..7].copy_from_slice(&[0x00, 0x20, 0x25, 0x2B, 0x41, 0x7E, 0xFF]);
    bytes[7..].fill(0x01);
    InfoHash::from_bytes(bytes)
}

fn announce(text: &str, event: AnnounceEvent) -> AnnounceRequest {
    AnnounceRequest::new(
        url(text),
        hash(),
        [b'p'; 20],
        51413,
        AnnounceStats {
            uploaded: 1,
            downloaded: 2,
            left: 3,
        },
        event,
        0xDEAD_BEEF,
        Some(TrackerId::new(b"tid").expect("short tracker id")),
        RedirectPolicy::Public,
    )
}

fn request(text: &str, event: AnnounceEvent) -> String {
    String::from_utf8(encode(&announce(text, event))).expect("request is ASCII")
}

/// Returns the request target from the request line.
fn target(request: &str) -> &str {
    request
        .split_once(' ')
        .and_then(|(_, rest)| rest.split_once(' '))
        .map(|(target, _)| target)
        .expect("request line has a target")
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().find_map(|line| {
        let (candidate, value) = line.split_once(':')?;
        candidate
            .eq_ignore_ascii_case(name)
            .then_some(value.trim_start())
    })
}

#[test]
fn a_full_request_has_the_documented_line_and_headers() {
    let request = request(
        "http://tracker.example:6969/announce?passkey=abc",
        AnnounceEvent::Started,
    );

    assert_eq!(
        request,
        concat!(
            "GET /announce?passkey=abc&info_hash=%00%20%25%2BA~%FF%01%01%01%01%01%01%01%01%01%01%01%01%01",
            "&peer_id=pppppppppppppppppppp",
            "&port=51413&uploaded=1&downloaded=2&left=3&compact=1&event=started",
            "&numwant=50&key=3735928559&trackerid=tid HTTP/1.1\r\n",
            "Host: tracker.example:6969\r\n",
            "User-Agent: bt-app/0.1\r\n",
            "Accept: */*\r\n",
            "Accept-Encoding: identity\r\n",
            "Connection: close\r\n",
            "\r\n",
        )
    );
}

#[test]
fn a_url_ending_in_a_question_mark_appends_the_first_pair_directly() {
    let request = request("http://tracker.example/announce?", AnnounceEvent::None);
    let target = target(&request);

    assert_eq!(target.matches('?').count(), 1, "exactly one question mark");
    assert!(!target.contains("?&"), "no empty parameter before ours");
    assert!(
        target.starts_with("/announce?info_hash="),
        "the first pair follows the question mark directly: {target}"
    );
}

#[test]
fn duplicate_and_case_variant_parameters_are_removed() {
    let request = request(
        concat!(
            "http://tracker.example/announce?",
            "left=0&trackerid=abc&%69nfo_hash=x&INFO%5Fhash=y&info%5Fhash=z",
            "&a=1&COMPACT=0&event=started&numwant=99&key=7",
            "&ip=1.2.3.4&ipv4=1.2.3.4&ipv6=::1",
            "&peer_id=q&port=1&uploaded=2&downloaded=3",
        ),
        AnnounceEvent::Completed,
    );
    let target = target(&request);

    assert!(
        target.starts_with("/announce?a=1&info_hash="),
        "only the unrelated parameter survives: {target}"
    );
    for removed in [
        "left=0",
        "trackerid=abc",
        "%69nfo_hash",
        "INFO%5Fhash",
        "info%5Fhash",
        "COMPACT=",
        "event=started",
        "numwant=99",
        "key=7",
        "ip=",
        "ipv4=",
        "ipv6=",
        "peer_id=q",
        "port=1",
        "uploaded=2",
        "downloaded=3",
    ] {
        assert!(
            !target.contains(removed),
            "removed parameter {removed} survived"
        );
    }
    assert_eq!(target.matches("event=").count(), 1, "one event value");
    assert!(target.contains("event=completed"));
    assert!(target.contains("key=3735928559"));
    assert!(target.contains("trackerid=tid"));
}

#[test]
fn the_fragment_is_never_sent() {
    let request = request(
        "http://tracker.example/announce?x=1#fragment",
        AnnounceEvent::None,
    );
    assert_eq!(
        target(&request),
        "/announce?x=1&info_hash=%00%20%25%2BA~%FF%01%01%01%01%01%01%01%01%01%01%01%01%01&peer_id=pppppppppppppppppppp&port=51413&uploaded=1&downloaded=2&left=3&compact=1&numwant=50&key=3735928559&trackerid=tid"
    );
    assert!(!request.contains("fragment"));
}

#[test]
fn the_host_header_omits_the_default_port_and_brackets_ipv6() {
    let default = |text: &str| {
        let request = request(text, AnnounceEvent::None);
        header(&request, "Host").expect("host header").to_string()
    };

    assert_eq!(
        default("http://tracker.example/announce"),
        "tracker.example"
    );
    assert_eq!(
        default("http://tracker.example:80/announce"),
        "tracker.example"
    );
    assert_eq!(
        default("https://tracker.example/announce"),
        "tracker.example"
    );
    assert_eq!(default("https://tracker.example:443/a"), "tracker.example");
    assert_eq!(
        default("https://tracker.example:8443/a"),
        "tracker.example:8443"
    );
    assert_eq!(default("http://[::1]:6969/announce"), "[::1]:6969");
}

#[test]
fn a_periodic_announce_omits_the_event_and_a_stopped_announce_asks_for_no_peers() {
    let periodic = request("http://tracker.example/announce", AnnounceEvent::None);
    let periodic = target(&periodic);
    assert!(!periodic.contains("event="));
    assert!(periodic.contains("&numwant=50"));

    let stopped = request("http://tracker.example/announce", AnnounceEvent::Stopped);
    let stopped = target(&stopped);
    assert!(stopped.contains("&event=stopped"));
    assert!(stopped.contains("&numwant=0"));
}

#[test]
fn the_tracker_id_is_percent_encoded() {
    let request = AnnounceRequest::new(
        url("http://tracker.example/announce"),
        hash(),
        [b'p'; 20],
        51413,
        AnnounceStats::default(),
        AnnounceEvent::None,
        1,
        Some(TrackerId::new(b"a&b%c\n").expect("short tracker id")),
        RedirectPolicy::Public,
    );
    let request = String::from_utf8(encode(&request)).expect("request is ASCII");
    assert!(target(&request).ends_with("&trackerid=a%26b%25c%0A"));
}

#[test]
fn a_url_without_a_query_uses_one_question_mark() {
    let request = request("http://tracker.example/announce", AnnounceEvent::None);
    let target = target(&request);

    assert_eq!(target.matches('?').count(), 1);
    assert!(target.contains("/announce?info_hash="));
}

#[test]
fn an_empty_unrelated_parameter_is_dropped() {
    let request = request(
        "http://tracker.example/a?&&passkey=abc&&",
        AnnounceEvent::None,
    );
    let target = target(&request);

    assert!(target.starts_with("/a?passkey=abc&info_hash="), "{target}");
    assert!(!target.contains("&&"), "{target}");
}
