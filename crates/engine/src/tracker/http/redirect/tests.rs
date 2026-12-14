use crate::tracker::{RedirectPolicy, Scheme, TrackerError, TrackerUrl};

use super::resolve;

fn url(text: &str) -> TrackerUrl {
    TrackerUrl::parse(text).expect("test URL parses")
}

fn resolve_from(
    from: &str,
    location: &str,
    policy: RedirectPolicy,
) -> Result<TrackerUrl, TrackerError> {
    resolve(&url(from), location.as_bytes(), policy)
}

#[test]
fn an_absolute_url_is_parsed_and_kept() {
    let target = resolve_from(
        "http://tracker.example/announce",
        "https://other.example:8443/second?passkey=abc#frag",
        RedirectPolicy::Public,
    )
    .expect("absolute target");

    assert_eq!(target.scheme(), Scheme::Https);
    assert_eq!(target.host(), url("https://other.example").host());
    assert_eq!(target.port(), 8443);
    assert_eq!(target.path(), "/second");
    assert_eq!(target.query(), Some("passkey=abc"));
    assert_eq!(target.fragment(), Some("frag"));
}

#[test]
fn an_absolute_path_keeps_scheme_host_and_port() {
    let target = resolve_from(
        "http://tracker.example:6969/announce?passkey=abc",
        "/next?x=1",
        RedirectPolicy::Public,
    )
    .expect("absolute path");

    assert_eq!(target.scheme(), Scheme::Http);
    assert_eq!(&target.host().to_string(), "tracker.example");
    assert_eq!(target.port(), 6969);
    assert_eq!(target.path(), "/next");
    assert_eq!(target.query(), Some("x=1"));
}

#[test]
fn an_absolute_path_omits_the_default_port_in_the_rebuilt_url() {
    let target = resolve_from(
        "https://tracker.example/announce",
        "/next",
        RedirectPolicy::Public,
    )
    .expect("absolute path");

    assert_eq!(target.port(), 443);
    assert_eq!(target.to_string(), "https://tracker.example/…");
}

#[test]
fn other_relative_forms_are_rejected() {
    for location in ["", "next", "?x=1", "#frag", "//other.example/path", "../up"] {
        assert_eq!(
            resolve_from(
                "http://tracker.example/announce",
                location,
                RedirectPolicy::Public
            )
            .unwrap_err(),
            TrackerError::InvalidUrl,
            "location {location:?}"
        );
    }
}

#[test]
fn a_non_ascii_or_malformed_location_is_invalid() {
    assert_eq!(
        resolve(
            &url("http://tracker.example/announce"),
            b"/\xff",
            RedirectPolicy::Public
        )
        .unwrap_err(),
        TrackerError::InvalidUrl
    );
    assert_eq!(
        resolve_from(
            "http://tracker.example/announce",
            "/bad%zz",
            RedirectPolicy::Public
        )
        .unwrap_err(),
        TrackerError::InvalidUrl
    );
}

#[test]
fn other_schemes_are_rejected() {
    for location in [
        "udp://tracker.example:6969/announce",
        "ftp://tracker.example/announce",
    ] {
        assert_eq!(
            resolve_from(
                "http://tracker.example/announce",
                location,
                RedirectPolicy::Public
            )
            .unwrap_err(),
            TrackerError::Redirect,
            "location {location:?}"
        );
    }
}

#[test]
fn an_https_to_http_downgrade_is_rejected() {
    assert_eq!(
        resolve_from(
            "https://tracker.example/announce",
            "http://tracker.example/announce",
            RedirectPolicy::Public,
        )
        .unwrap_err(),
        TrackerError::Redirect
    );
}

#[test]
fn an_http_to_https_upgrade_is_allowed() {
    assert_eq!(
        resolve_from(
            "http://tracker.example/announce",
            "https://tracker.example/announce",
            RedirectPolicy::SameHostOnly,
        )
        .expect("upgrade")
        .scheme(),
        Scheme::Https
    );
}

#[test]
fn the_same_host_policy_rejects_a_cross_host_target() {
    assert_eq!(
        resolve_from(
            "http://tracker.example/announce",
            "http://other.example/announce",
            RedirectPolicy::SameHostOnly,
        )
        .unwrap_err(),
        TrackerError::Redirect
    );
    assert!(
        resolve_from(
            "http://tracker.example/announce",
            "http://other.example/announce",
            RedirectPolicy::Public,
        )
        .is_ok()
    );
}

#[test]
fn the_same_host_policy_compares_effective_ports() {
    assert_eq!(
        resolve_from(
            "http://tracker.example:80/announce",
            "http://tracker.example:8080/announce",
            RedirectPolicy::SameHostOnly,
        )
        .unwrap_err(),
        TrackerError::Redirect
    );
    assert!(
        resolve_from(
            "http://tracker.example/announce",
            "http://tracker.example:80/next",
            RedirectPolicy::SameHostOnly,
        )
        .is_ok()
    );
}

#[test]
fn an_upgrade_to_the_default_https_port_is_allowed_for_private_torrents() {
    assert!(
        resolve_from(
            "http://tracker.example:80/announce",
            "https://tracker.example/announce",
            RedirectPolicy::SameHostOnly,
        )
        .is_ok()
    );
    assert_eq!(
        resolve_from(
            "http://tracker.example:8080/announce",
            "https://tracker.example:8443/announce",
            RedirectPolicy::SameHostOnly,
        )
        .unwrap_err(),
        TrackerError::Redirect
    );
}

#[test]
fn a_location_passkey_never_appears_in_a_diagnostic() {
    let secret = "/SECRET-PASSKEY-1234";
    let target = resolve_from(
        "http://tracker.example/announce",
        &format!("https://other.example{secret}"),
        RedirectPolicy::Public,
    )
    .expect("absolute target");
    assert!(!target.to_string().contains("SECRET"));
    assert!(!format!("{target:?}").contains("SECRET"));

    let error = resolve_from(
        "https://tracker.example/announce",
        "http://other.example/SECRET-PASSKEY-1234",
        RedirectPolicy::Public,
    )
    .unwrap_err();
    assert!(!format!("{error:?}").contains("SECRET"));
    assert!(!error.to_string().contains("SECRET"));
}

#[test]
fn a_userinfo_target_is_rejected() {
    assert_eq!(
        resolve_from(
            "http://tracker.example/announce",
            "http://user:pass@tracker.example/announce",
            RedirectPolicy::Public,
        )
        .unwrap_err(),
        TrackerError::InvalidUrl
    );
}
