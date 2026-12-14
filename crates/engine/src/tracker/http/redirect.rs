//! Redirect target resolution.
//!
//! A `Location` may be an absolute `http`/`https` URL or an absolute path on
//! the current host. Every target is parsed into a [`TrackerUrl`] before it
//! is used, so diagnostics stay redacted. The redirect policy and the
//! no-downgrade rule are applied before a second request is made, and the
//! caller never sees the raw header value in an error.

use crate::tracker::{RedirectPolicy, Scheme, TrackerError, TrackerUrl};

/// Resolves one `Location` value against the URL that produced it.
///
/// Returns [`TrackerError::InvalidUrl`] for a malformed or unsupported
/// relative form and [`TrackerError::Redirect`] for a target the policy
/// rejects, a downgrade, or a scheme other than `http`/`https`.
pub(crate) fn resolve(
    from: &TrackerUrl,
    location: &[u8],
    policy: RedirectPolicy,
) -> Result<TrackerUrl, TrackerError> {
    let text = std::str::from_utf8(location).map_err(|_| TrackerError::InvalidUrl)?;

    let target = match text.strip_prefix('/') {
        Some(rest) => {
            // `//host/path` is a scheme-relative reference, not a path.
            if rest.starts_with('/') {
                return Err(TrackerError::InvalidUrl);
            }
            let mut absolute = String::with_capacity(text.len() + 64);
            absolute.push_str(from.scheme().as_str());
            absolute.push_str("://");
            absolute.push_str(&from.host().to_string());
            if from.scheme().default_port() != Some(from.port()) {
                absolute.push(':');
                absolute.push_str(&from.port().to_string());
            }
            absolute.push_str(text);
            TrackerUrl::parse(&absolute)?
        }
        None => TrackerUrl::parse(text).map_err(|error| match error {
            TrackerError::UnsupportedScheme => TrackerError::Redirect,
            other => other,
        })?,
    };

    if !matches!(target.scheme(), Scheme::Http | Scheme::Https) {
        return Err(TrackerError::Redirect);
    }
    if from.scheme() == Scheme::Https && target.scheme() == Scheme::Http {
        return Err(TrackerError::Redirect);
    }
    if !policy.allows(from, &target) {
        return Err(TrackerError::Redirect);
    }
    Ok(target)
}

#[cfg(test)]
mod tests;
